//! The service boundary is one bounded request and one exact response.
//! Every catalog creates fresh, single-use queue handles for this chooser.
use super::{queue::*, worker};
use std::{
    io::{Read, Write},
    sync::{Arc, Mutex, OnceLock, mpsc::Receiver},
    time::{Duration, Instant},
};

#[cfg(windows)]
mod windows;

#[cfg(windows)]
pub(crate) fn stock(local: Option<Arc<dyn QueueBackend>>) -> Arc<dyn QueueBackend> {
    connected(local, Arc::new(windows::exchange))
}

type Service = Arc<dyn Fn(String, Option<Cancel>) -> Option<String> + Send + Sync>;

const MAX_TEXT: usize = 32 * 1024;
const MAX_PAGES: usize = 8;
const ROWS: usize = 48;

// PrintPage requests one numbered grant at a time. A grant gives the exact
// UTF-8 byte extent to draw. Closing stdin instead aborts that document.
pub(super) fn print_transfer(
    mut input: impl Write,
    mut output: impl Read,
    request: &str,
    cancel: &Cancel,
) -> Option<String> {
    let (_, body) = request.split_once('\n')?;
    let pages = layout(body.as_bytes())?;
    if cancel.is_cancelled() {
        return None;
    }
    input.write_all(request.as_bytes()).ok()?;
    for (index, page) in pages.iter().enumerate() {
        let mut prompt = [0];
        output.read_exact(&mut prompt).ok()?;
        if prompt[0] as usize != index + 1 || cancel.is_cancelled() {
            return None;
        }
        let length = u16::try_from(page.len()).ok()?;
        input.write_all(&length.to_le_bytes()).ok()?;
    }
    transfer(input, output, "")
}

// Even a plausible receipt cannot override a failed or incomplete pipe write.
pub(super) fn transfer(mut input: impl Write, output: impl Read, request: &str) -> Option<String> {
    input.write_all(request.as_bytes()).ok()?;
    drop(input);
    let mut reply = String::new();
    output.take(65537).read_to_string(&mut reply).ok()?;
    (reply.len() <= 65536).then_some(reply)
}

#[cfg(test)]
pub(crate) fn combined(
    local: Option<Arc<dyn QueueBackend>>,
    service: Arc<dyn Fn(String) -> Option<String> + Send + Sync>,
) -> Arc<dyn QueueBackend> {
    connected(local, Arc::new(move |request, _| service(request)))
}

pub(super) fn connected(
    local: Option<Arc<dyn QueueBackend>>,
    service: Service,
) -> Arc<dyn QueueBackend> {
    Arc::new(Combined { local, service })
}

struct Combined {
    local: Option<Arc<dyn QueueBackend>>,
    service: Service,
}

impl QueueBackend for Combined {
    fn catalog(&self) -> Catalog {
        let mut queues = self
            .local
            .as_ref()
            .map(|b| b.catalog().queues().to_vec())
            .unwrap_or_default();
        if let Some(list) = (self.service)("list\n".into(), None) {
            let first_system = queues.len();
            for key in list.lines().take(128) {
                let Some(info) = identity(key) else { continue };
                queues.push(Arc::new(SystemQueue {
                    info,
                    key: key.to_owned(),
                    service: self.service.clone(),
                    attempted: OnceLock::new(),
                    owned: OnceLock::new(),
                    watch: Mutex::default(),
                }));
            }
            // Preserve the host's virtual order; the service's enumeration
            // order is not a stable selection index.
            queues[first_system..].sort_by_cached_key(|queue| queue.info().id);
        }
        Catalog::from_queues(queues)
    }
}

fn identity(key: &str) -> Option<QueueInfo> {
    let mut fields = key.split('\t');
    let (name, port, driver) = (fields.next()?, fields.next()?, fields.next()?);
    if fields.next().is_some()
        || name.trim().is_empty()
        || name.len() > 512
        || name.contains(['\\', '/', ','])
        || name.chars().any(char::is_control)
        || port.len() != 6
        || !port
            .strip_prefix("USB")?
            .bytes()
            .all(|b| b.is_ascii_digit())
        || !matches!(
            driver,
            "HP LaserJet" | "HP Universal Printing PCL 6" | "Microsoft IPP Class Driver"
        )
    {
        return None;
    }
    Some(QueueInfo {
        id: QueueId::new(format!("win:{port}:{driver}:{name}")),
        name: name.to_owned(),
        destination: format!("Windows · {port} · {driver}"),
        max_bytes: MAX_TEXT,
    })
}

fn layout(bytes: &[u8]) -> Option<Vec<&str>> {
    if bytes.len() > MAX_TEXT {
        return None;
    }
    let bytes = bytes.strip_suffix(&[12]).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    let mut pages = Vec::new();
    let mut start = 0;
    let mut end = 0;
    for (i, row) in text.split_inclusive('\n').enumerate() {
        let line = row
            .strip_suffix("\r\n")
            .or_else(|| row.strip_suffix('\n'))
            .unwrap_or(row);
        let prefix = line.trim_start().to_ascii_uppercase();
        if i >= MAX_PAGES * ROWS
            || line.chars().count() > 72
            || !line
                .chars()
                .all(|c| matches!(c, ' '..='~' | 'А'..='я' | 'Ё' | 'ё'))
            || ["@PJL", "%!", "%PDF-", "^XA", "^XZ"]
                .iter()
                .any(|p| prefix.starts_with(p))
        {
            return None;
        }
        end += row.len();
        if (i + 1) % ROWS == 0 || end == text.len() {
            pages.push(&text[start..end]);
            start = end;
        }
    }
    Some(pages)
}

struct SystemQueue {
    info: QueueInfo,
    key: String,
    service: Service,
    attempted: OnceLock<()>,
    owned: OnceLock<(JobId, String, Instant)>,
    watch: Mutex<Option<Receiver<JobState>>>,
}

impl SystemQueue {
    fn send(&self, text: &str, cancel: &Cancel) -> Option<Receipt> {
        let n = text.len();
        let reply = (self.service)(
            format!("send\t{}\t{n}\n{text}", self.key),
            Some(cancel.clone()),
        )?;
        let (number, document) = reply
            .strip_prefix(&format!("accepted\t{}\t{n}\t", self.key))?
            .split_once('\t')?;
        let job = number.parse::<JobId>().ok()?;
        let guid = document.strip_prefix("PTSR-")?;
        if !(1..=i32::MAX as u64).contains(&job)
            || number != job.to_string()
            || guid.len() != 32
            || !guid.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        self.owned
            .set((job, document.into(), Instant::now()))
            .ok()?;
        if !cancel.commit(&self.info.id, job) {
            // Withdrawal while Windows was assigning the id: never resend.
            self.cancel(job);
            return None;
        }
        Some(Receipt::Accepted {
            queue: self.info.id.clone(),
            job,
        })
    }

    fn address(&self, job: JobId) -> Option<String> {
        let (id, name, _) = self.owned.get()?;
        (*id == job).then(|| format!("{}\t{id}\t{name}", self.key))
    }

    fn poll(&self, job: JobId) -> Option<JobState> {
        let address = self.address(job)?;
        let mut watch = self.watch.try_lock().ok()?;
        if let Some(rx) = watch.as_ref() {
            return match rx.try_recv() {
                Ok(state) => {
                    *watch = None;
                    Some(state)
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => Some(JobState::Pending),
                Err(_) => None,
            };
        }
        if self.owned.get()?.2.elapsed() >= Duration::from_secs(120) {
            return None;
        }
        let service = self.service.clone();
        *watch = Some(worker("ptsr-print-status", move || {
            std::thread::sleep(Duration::from_secs(2));
            let reply = service(format!("status\t{address}\n"), None);
            match reply.as_deref().and_then(|s| s.split_once('\t')) {
                Some(("pending", a)) if a == address => JobState::Pending,
                Some(("completed", a)) if a == address => JobState::Completed,
                Some(("failed", a)) if a == address => JobState::Failed,
                _ => JobState::Unknown,
            }
        })?);
        Some(JobState::Pending)
    }
}

impl PrintQueue for SystemQueue {
    fn info(&self) -> QueueInfo {
        self.info.clone()
    }

    fn text_only(&self) -> bool {
        true
    }

    fn supports(&self, bytes: &[u8]) -> bool {
        bytes.len() <= self.info.max_bytes && layout(bytes).is_some()
    }

    fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
        let reply = (self.service)(format!("probe\t{}\n", self.key), None);
        if reply == Some(format!("ready\t{}", self.key)) {
            Ok(self.info())
        } else {
            Err(QueueRefusal::Unavailable)
        }
    }

    fn submit(&self, bytes: &[u8], cancel: &Cancel) -> Receipt {
        if cancel.is_cancelled() || bytes.len() > self.info.max_bytes {
            return Receipt::NotSent;
        }
        let Some(pages) = layout(bytes) else {
            return Receipt::NotSent;
        };
        if self.attempted.set(()).is_err() {
            return Receipt::NotSent;
        }
        self.send(&pages.concat(), cancel)
            .unwrap_or(Receipt::Unconfirmed)
    }

    fn status(&self, job: JobId) -> Option<JobEvent> {
        Some(JobEvent {
            queue: self.info.id.clone(),
            job,
            state: self.poll(job).unwrap_or(JobState::Unknown),
        })
    }

    fn cancel(&self, job: JobId) -> CancelEvent {
        let outcome = self.address(job).and_then(|address| {
            let reply = (self.service)(format!("cancel\t{address}\n"), None)?;
            let (state, echoed) = reply.split_once('\t')?;
            match state {
                "cancelled" if echoed == address => Some(CancelOutcome::Cancelled),
                "late" if echoed == address => Some(CancelOutcome::TooLate),
                _ => None,
            }
        });
        CancelEvent {
            queue: self.info.id.clone(),
            job,
            outcome: outcome.unwrap_or(CancelOutcome::Unknown),
        }
    }
}

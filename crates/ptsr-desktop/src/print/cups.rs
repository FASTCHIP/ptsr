//! No shell, remote URI or raw print stream. The chooser talks only to the local
//! CUPS socket. Confirm the queue UUID a second time immediately before submission.
use super::{pdf, preview, queue::*, worker};
use ring::rand::{SecureRandom, SystemRandom};
use std::{
    io::{Read, Write},
    os::unix::net::UnixStream,
    sync::{Arc, Mutex, OnceLock, mpsc::Receiver},
    time::{Duration, Instant},
};
const LIST: u16 = 0x4002;
const PRINT: u16 = 2;
const CANCEL: u16 = 8;
const LOOKUP: u16 = 9;
const INFO: u16 = 11;
const LIMIT: usize = 1024 * 1024;
const PRINTER: &[&str] = &[
    "printer-name",
    "printer-uuid",
    "printer-is-accepting-jobs",
    "printer-state",
    "document-format-supported",
];
const JOB: &[&str] = &[
    "job-id",
    "job-name",
    "job-state",
    "job-printer-uri",
    "job-state-reasons",
];
fn name_ok(s: &str) -> bool {
    (1..=127).contains(&s.len())
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}
fn attr(dst: &mut Vec<u8>, tag: u8, key: &str, value: &[u8]) {
    dst.push(tag);
    for part in [key.as_bytes(), value] {
        dst.extend_from_slice(&(part.len() as u16).to_be_bytes());
        dst.extend_from_slice(part);
    }
}
struct Query<'a> {
    op: u16,
    name: &'a str,
    id: Option<u32>,
    title: Option<&'a str>,
    pdf: &'a [u8],
}
impl<'a> Query<'a> {
    fn new(op: u16, name: &'a str) -> Self {
        Self {
            op,
            name,
            id: None,
            title: None,
            pdf: &[],
        }
    }
    fn bytes(&self) -> Option<(String, Vec<u8>)> {
        let path = if self.op == LIST {
            "/".to_owned()
        } else if name_ok(self.name) {
            format!("/printers/{}", self.name)
        } else {
            return None;
        };
        let mut b = vec![1, 1];
        b.extend_from_slice(&self.op.to_be_bytes());
        b.extend_from_slice(&[0, 0, 0, 1, 1]);
        attr(&mut b, 0x47, "attributes-charset", b"utf-8");
        attr(&mut b, 0x48, "attributes-natural-language", b"en");
        if self.op != LIST {
            attr(
                &mut b,
                0x45,
                "printer-uri",
                format!("ipp://localhost{path}").as_bytes(),
            );
        }
        if let Some(id) = self.id {
            attr(&mut b, 0x21, "job-id", &id.to_be_bytes());
        }
        if let Some(s) = self.title {
            attr(&mut b, 0x42, "job-name", s.as_bytes());
            attr(&mut b, 0x49, "document-format", b"application/pdf");
        }
        let keys = match self.op {
            LIST | INFO => PRINTER,
            LOOKUP => JOB,
            _ => &[],
        };
        for (i, k) in keys.iter().enumerate() {
            attr(
                &mut b,
                0x44,
                if i == 0 { "requested-attributes" } else { "" },
                k.as_bytes(),
            );
        }
        b.push(3);
        b.extend_from_slice(self.pdf);
        Some((path, b))
    }
    fn run(&self, permit: Option<&Cancel>) -> Option<Vec<Group>> {
        let (path, body) = self.bytes()?;
        let mut s = UnixStream::connect("/run/cups/cups.sock").ok()?;
        let limit = Some(Duration::from_secs(4));
        s.set_read_timeout(limit).ok()?;
        s.set_write_timeout(limit).ok()?;
        let request = format!(
            "POST {path} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        if permit.is_some_and(Cancel::is_cancelled) {
            return None;
        }
        s.write_all(request.as_bytes()).ok()?;
        for part in body.chunks(16384) {
            if permit.is_some_and(Cancel::is_cancelled) {
                return None;
            }
            s.write_all(part).ok()?;
        }
        let mut reply = Vec::new();
        s.take((LIMIT + 1) as u64).read_to_end(&mut reply).ok()?;
        parse(&reply)
    }
}
#[derive(Default)]
struct Group {
    tag: u8,
    values: Vec<(String, u8, Vec<u8>)>,
}
impl Group {
    fn one(&self, key: &str, tag: u8) -> Option<&[u8]> {
        let mut items = self.values.iter().filter(|x| x.0 == key);
        let value = items.next()?;
        (items.next().is_none() && value.1 == tag).then_some(value.2.as_slice())
    }
    fn number(&self, k: &str, tag: u8) -> Option<u32> {
        Some(u32::from_be_bytes(self.one(k, tag)?.try_into().ok()?))
    }
    fn text(&self, k: &str, t: u8) -> Option<&str> {
        std::str::from_utf8(self.one(k, t)?).ok()
    }
    fn has(&self, k: &str, t: u8, s: &[u8]) -> bool {
        self.values.iter().any(|v| v.0 == k && v.1 == t && v.2 == s)
    }
    fn queue(&self) -> Option<QueueInfo> {
        let name = self.text("printer-name", 0x42)?;
        let uuid = self.text("printer-uuid", 0x45)?.strip_prefix("urn:uuid:")?;
        if self.tag != 4
            || !name_ok(name)
            || uuid.len() != 36
            || !uuid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
            || self.one("printer-is-accepting-jobs", 0x22)? != [1]
            || !matches!(self.number("printer-state", 0x23)?, 3 | 4)
            || !self.has("document-format-supported", 0x49, b"application/pdf")
        {
            return None;
        }
        Some(QueueInfo {
            id: QueueId::new(format!("cups:{uuid}:{name}")),
            name: name.into(),
            destination: format!("CUPS · {name} · {uuid}"),
            max_bytes: preview::MAX_TEXT,
        })
    }
}
fn field<'a>(buf: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (length, rest) = buf.split_first_chunk::<2>()?;
    let (v, end) = rest.split_at_checked(u16::from_be_bytes(*length) as usize)?;
    *buf = end;
    Some(v)
}
fn parse(reply: &[u8]) -> Option<Vec<Group>> {
    if reply.len() > LIMIT {
        return None;
    }
    let n = reply.windows(4).position(|x| x == b"\r\n\r\n")?;
    let mut headers = std::str::from_utf8(reply.get(..n)?).ok()?.lines();
    if headers.next()?.split_whitespace().nth(1)? != "200" {
        return None;
    }
    let body = reply.get(n + 4..)?;
    let mut mime = false;
    let mut length = None;
    for h in headers {
        let (name, value) = h.split_once(':')?;
        if name.eq_ignore_ascii_case("Content-Type") {
            mime = value.trim().eq_ignore_ascii_case("application/ipp");
        }
        if name.eq_ignore_ascii_case("Transfer-Encoding") {
            return None;
        }
        if name.eq_ignore_ascii_case("Content-Length")
            && length
                .replace(value.trim().parse::<usize>().ok()?)
                .is_some()
        {
            return None;
        }
    }
    let (head, mut rest) = body.split_first_chunk::<8>()?;
    if !mime
        || length.is_some_and(|n| n != body.len())
        || head[..3] != [1, 1, 0]
        || head[4..] != [0, 0, 0, 1]
        || rest.first() != Some(&1)
    {
        return None;
    }
    let mut groups = Vec::<Group>::new();
    let mut key = "";
    for _ in 0..16384 {
        let (&tag, tail) = rest.split_first()?;
        rest = tail;
        match tag {
            3 => return rest.is_empty().then_some(groups),
            1 | 2 | 4 | 5 => {
                if groups.len() >= 256 {
                    return None;
                }
                groups.push(Group {
                    tag,
                    ..Default::default()
                });
                key = "";
            }
            0x10..=0x5f => {
                let k = field(&mut rest)?;
                if !k.is_empty() {
                    key = std::str::from_utf8(k).ok()?;
                }
                if key.is_empty() || key.len() > 128 {
                    return None;
                }
                let v = field(&mut rest)?;
                groups
                    .last_mut()?
                    .values
                    .push((key.to_owned(), tag, v.to_vec()));
            }
            _ => return None,
        }
    }
    None
}
fn single(groups: &[Group], tag: u8) -> Option<&Group> {
    let mut rows = groups.iter().filter(|g| g.tag == tag);
    let row = rows.next()?;
    rows.next().is_none().then_some(row)
}
struct Local(Option<Arc<dyn QueueBackend>>);
pub(crate) fn stock(local: Option<Arc<dyn QueueBackend>>) -> Arc<dyn QueueBackend> {
    Arc::new(Local(local))
}
impl QueueBackend for Local {
    fn catalog(&self) -> Catalog {
        let mut all = self
            .0
            .as_ref()
            .map(|b| b.catalog().queues().to_vec())
            .unwrap_or_default();
        let groups = Query::new(LIST, "").run(None).unwrap_or_default();
        let queues: Vec<_> = groups.iter().filter_map(Group::queue).collect();
        for info in &queues {
            if queues
                .iter()
                .filter(|q| q.name.eq_ignore_ascii_case(&info.name))
                .count()
                != 1
            {
                continue;
            }
            all.push(Arc::new(Cups {
                info: info.clone(),
                once: OnceLock::new(),
                owned: OnceLock::new(),
                poll: Mutex::default(),
            }));
        }
        Catalog::from_queues(all)
    }
}
struct Cups {
    info: QueueInfo,
    once: OnceLock<()>,
    owned: OnceLock<(JobId, String, Instant)>,
    poll: Mutex<Option<Receiver<JobState>>>,
}
fn state(name: &str, id: JobId, title: &str) -> Option<JobState> {
    let mut q = Query::new(LOOKUP, name);
    q.id = Some(u32::try_from(id).ok()?);
    let groups = q.run(None)?;
    let g = single(&groups, 2)?;
    if g.text("job-name", 0x42)? != title
        || u64::from(g.number("job-id", 0x21)?) != id
        || g.text("job-printer-uri", 0x45)?
            .rsplit_once("/printers/")?
            .1
            != name
    {
        return None;
    }
    Some(match g.number("job-state", 0x23)? {
        3..=6 => JobState::Pending,
        7 => JobState::Cancelled,
        8 => JobState::Failed,
        9 if g.has("job-state-reasons", 0x44, b"completed-successfully") => JobState::Completed,
        _ => JobState::Unknown,
    })
}
impl PrintQueue for Cups {
    fn info(&self) -> QueueInfo {
        self.info.clone()
    }
    fn text_only(&self) -> bool {
        true
    }
    fn supports(&self, b: &[u8]) -> bool {
        b.len() <= self.info.max_bytes && preview::layout(b).is_some()
    }
    fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
        Query::new(INFO, &self.info.name)
            .run(None)
            .and_then(|groups| single(&groups, 4)?.queue())
            .filter(|q| q == &self.info)
            .ok_or(QueueRefusal::Unavailable)
    }
    fn submit(&self, bytes: &[u8], permit: &Cancel) -> Receipt {
        if permit.is_cancelled() || !self.supports(bytes) || self.once.set(()).is_err() {
            return Receipt::NotSent;
        }
        let Some(doc) = pdf::render(bytes) else {
            return Receipt::NotSent;
        };
        let mut tag = [0u8; 16];
        if SystemRandom::new().fill(&mut tag).is_err()
            || self.probe().is_err()
            || permit.is_cancelled()
        {
            return Receipt::NotSent;
        }
        let title = format!("PTSR-{:032x}", u128::from_be_bytes(tag));
        let mut q = Query::new(PRINT, &self.info.name);
        q.title = Some(&title);
        q.pdf = &doc;
        let Some(id) = q
            .run(Some(permit))
            .and_then(|groups| single(&groups, 2)?.number("job-id", 0x21))
            .filter(|n| (1..=i32::MAX as u32).contains(n))
        else {
            return Receipt::Unconfirmed;
        };
        let job = u64::from(id);
        if self.owned.set((job, title, Instant::now())).is_err() {
            return Receipt::Unconfirmed;
        }
        if !permit.commit(&self.info.id, job) {
            let _ = self.cancel(job);
            return Receipt::Unconfirmed;
        }
        Receipt::Accepted {
            queue: self.info.id.clone(),
            job,
        }
    }
    fn status(&self, job: JobId) -> Option<JobEvent> {
        let (id, title, time) = self.owned.get()?;
        if job != *id {
            return None;
        }
        let mut slot = self.poll.try_lock().ok()?;
        let result = if let Some(rx) = slot.as_ref() {
            let status = match rx.try_recv() {
                Ok(status) => status,
                Err(std::sync::mpsc::TryRecvError::Empty) => return None,
                Err(_) => JobState::Unknown,
            };
            *slot = None;
            status
        } else if time.elapsed() > Duration::from_secs(120) {
            JobState::Unknown
        } else {
            let name = self.info.name.clone();
            let title = title.clone();
            *slot = worker("ptsr-cups-status", move || {
                std::thread::sleep(Duration::from_secs(2));
                state(&name, job, &title).unwrap_or(JobState::Unknown)
            });
            if slot.is_some() {
                JobState::Pending
            } else {
                JobState::Unknown
            }
        };
        Some(JobEvent {
            queue: self.info.id.clone(),
            job,
            state: result,
        })
    }
    fn cancel(&self, job: JobId) -> CancelEvent {
        let cancel_one = || {
            let (id, title, _) = self.owned.get()?;
            if *id != job || self.probe().is_err() {
                return None;
            }
            let read = || state(&self.info.name, job, title);
            match read()? {
                JobState::Cancelled => Some(CancelOutcome::Cancelled),
                JobState::Completed | JobState::Failed => Some(CancelOutcome::TooLate),
                JobState::Pending => {
                    let mut q = Query::new(CANCEL, &self.info.name);
                    q.id = Some(u32::try_from(job).ok()?);
                    q.run(None)?;
                    (read() == Some(JobState::Cancelled)).then_some(CancelOutcome::Cancelled)
                }
                JobState::Unknown => None,
            }
        };
        CancelEvent {
            queue: self.info.id.clone(),
            job,
            outcome: cancel_one().unwrap_or(CancelOutcome::Unknown),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn response(payload: &[u8]) -> Vec<u8> {
        let mut b = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        )
        .into_bytes();
        b.extend_from_slice(payload);
        b
    }
    #[test]
    fn cups_requires_exact_queue_uuid_and_pdf_and_framing() {
        let mut b = vec![1, 1, 0, 0, 0, 0, 0, 1, 1, 4];
        attr(&mut b, 0x42, "printer-name", b"lab");
        attr(
            &mut b,
            0x45,
            "printer-uuid",
            b"urn:uuid:12345678-0000-0000-0000-000000000001",
        );
        attr(&mut b, 0x22, "printer-is-accepting-jobs", &[1]);
        attr(&mut b, 0x23, "printer-state", &3u32.to_be_bytes());
        attr(
            &mut b,
            0x49,
            "document-format-supported",
            b"application/octet-stream",
        );
        b.push(3);
        assert!(
            single(&parse(&response(&b)).unwrap(), 4)
                .unwrap()
                .queue()
                .is_none()
        );
        b.pop();
        attr(&mut b, 0x49, "", b"application/pdf");
        b.push(3);
        let groups = parse(&response(&b)).unwrap();
        let approved = single(&groups, 4).unwrap().queue().unwrap();
        assert_eq!(approved.name, "lab");
        b.pop();
        assert!(parse(&response(&b)).is_none());
        assert!(Query::new(PRINT, "../other").bytes().is_none());
        let mut q = Query::new(PRINT, &approved.name);
        let pdf = pdf::render("Строка\n".as_bytes()).unwrap();
        q.pdf = &pdf;
        q.title = Some("PTSR-local");
        let (path, packet) = q.bytes().unwrap();
        assert_eq!(path, "/printers/lab");
        assert!(packet.ends_with(&pdf));
    }
}

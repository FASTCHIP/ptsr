//! Local print-queue model for one closed PRN1 job.
//!
//! The client never enumerates the operating-system spooler, never opens a
//! socket and never talks to a physical device. The host supplies a
//! [`QueueBackend`] (the stock app uses explicitly configured virtual PRN
//! printers; tests use in-memory targets). A queue may be probed
//! without receiving a document, accepts at most one bounded job for one
//! explicit user confirmation, and reports a receipt. Only a receipt naming
//! this queue and job proves acceptance; acceptance is not proof of printing.
//! Completion and addressed cancellation are separate, explicitly reported
//! events and are never inferred from acceptance.

use super::spool::{Scheduler, Spool, Target};
use std::{
    collections::BTreeSet,
    fmt,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

/// Largest job the client hands to a queue (the RDP printer channel limit).
pub(crate) const MAX_JOB: usize = 1024 * 1024;

/// Identifier a queue gave to one accepted job. Never a printing verdict.
pub(crate) type JobId = u64;

/// Stable identity of one queue offered by the host backend. It is never the
/// display name: two queues may share a name and must remain distinguishable.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct QueueId(String);

impl QueueId {
    pub(crate) fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for QueueId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What one queue reported for one submission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Receipt {
    /// This queue took the job and named it. Acceptance, not printing.
    Accepted { queue: QueueId, job: JobId },
    /// The queue explicitly refused the job. Terminal, never retried.
    Refused,
    /// Timed out, disconnected, interrupted or otherwise unknown. Terminal.
    Unconfirmed,
    /// No queue received anything.
    NotSent,
}

/// Why a probe did not offer a queue. Kept apart so the dialog can say
/// "closed" or "full" instead of a generic failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QueueRefusal {
    Unavailable,
    Closed,
    Full,
}

/// What a queue says about itself during a probe that submits nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QueueInfo {
    /// Stable identity; the UI shows it and the sender pins it.
    pub id: QueueId,
    pub name: String,
    /// User-visible destination (for the directory adapter, its local folder).
    pub destination: String,
    pub max_bytes: usize,
}

/// Final disposition reported by a queue for one job it accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JobState {
    /// Still in the queue; no completion has been reported.
    Pending,
    /// The queue reported that it finished the job. Not proof of physical output.
    Completed,
    /// The queue reported a failure for the job.
    Failed,
    /// The queue confirmed that the job was cancelled before completion.
    Cancelled,
    /// The queue could no longer tell what happened to the job.
    Unknown,
}

/// One addressed status report. Both identifiers are checked by the delivery
/// before it changes anything: a report about another queue or job is ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct JobEvent {
    pub queue: QueueId,
    pub job: JobId,
    pub state: JobState,
}

/// Outcome of an addressed cancellation of an accepted job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CancelOutcome {
    /// The queue confirmed that the job will not be processed.
    Cancelled,
    /// The job was already in progress or finished; no cancellation happened.
    TooLate,
    /// The queue could not confirm the cancellation. Terminal for the UI.
    Unknown,
}

/// Addressed cancellation report; the delivery verifies both identifiers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CancelEvent {
    pub queue: QueueId,
    pub job: JobId,
    pub outcome: CancelOutcome,
}

/// Withdraws consent for one in-flight submission.
///
/// Once committed the receipt remains authoritative. Adapters should wake on `wait` (or
/// their own interrupt handle) instead of ignoring a withdrawn job.
#[derive(Clone, Default)]
pub(crate) struct Cancel {
    state: Arc<CancelState>,
}

#[derive(Default)]
struct CancelState {
    phase: AtomicU8,
    address: OnceLock<(QueueId, JobId)>,
    lock: Mutex<()>,
    wake: Condvar,
}

impl Cancel {
    const OPEN: u8 = 0;
    const WITHDRAWN: u8 = 1;
    const COMMITTED: u8 = 2;

    /// Linearization point immediately before the receiver publishes a job.
    pub(super) fn commit(&self, queue: &QueueId, job: JobId) -> bool {
        // Publish the cancellation address before COMMITTED becomes visible.
        // A concurrent withdrawal can still win; then the address is inert.
        if job == 0 || self.state.address.set((queue.clone(), job)).is_err() {
            return false;
        }
        self.state
            .phase
            .compare_exchange(
                Self::OPEN,
                Self::COMMITTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    pub(super) fn committed_address(&self) -> Option<&(QueueId, JobId)> {
        if self.state.phase.load(Ordering::Acquire) != Self::COMMITTED {
            return None;
        }
        self.state.address.get()
    }

    pub(crate) fn cancel(&self) {
        self.withdraw();
    }

    pub(super) fn withdraw(&self) -> bool {
        if self
            .state
            .phase
            .compare_exchange(
                Self::OPEN,
                Self::WITHDRAWN,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return self.is_cancelled();
        }
        let _guard = self.state.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.state.wake.notify_all();
        true
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.state.phase.load(Ordering::Acquire) == Self::WITHDRAWN
    }

    /// Block until cancellation or `timeout`; returns true when cancelled.
    /// Called by queue adapters that wait for an external signal.
    #[allow(dead_code)]
    pub(crate) fn wait(&self, timeout: Duration) -> bool {
        if self.is_cancelled() {
            return true;
        }
        let guard = self.state.lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.is_cancelled() {
            return true;
        }
        let (guard, _) = self
            .state
            .wake
            .wait_timeout(guard, timeout)
            .unwrap_or_else(|e| e.into_inner());
        drop(guard);
        self.is_cancelled()
    }
}

/// One explicitly offered local queue.
///
/// `info` and `status` are memory-only. `submit` sends exactly
/// one closed job and never retries; it returns `Accepted` only with this
/// queue's own id and a non-zero job id. `status` and `cancel` answer for one
/// addressed job; a report about another queue or job must be discarded by the
/// caller. Unknown outcomes are `Unconfirmed`/`JobState::Unknown`/
/// `CancelOutcome::Unknown`, never success.
pub(crate) trait PrintQueue: Send + Sync {
    /// Static identity of this queue object; no name lookup follows.
    fn info(&self) -> QueueInfo;

    /// True only for a queue that acknowledges a job without handing it to any
    /// recipient. The UI labels such a queue as synthetic.
    fn synthetic(&self) -> bool {
        false
    }

    fn virtual_printer(&self) -> bool {
        false
    }

    /// Only the exact output confirmed by this receiver, never a predicted path.
    fn output_name(&self, _job: JobId) -> Option<&str> {
        None
    }

    /// Check that the same queue instance (stable id and destination) is still
    /// present and accepting, without submitting a document.
    fn probe(&self) -> Result<QueueInfo, QueueRefusal>;

    /// Send exactly one closed job of 1..=MAX_JOB bytes. Never retry.
    fn submit(&self, job: &[u8], cancel: &Cancel) -> Receipt;

    /// Poll the disposition of a job this queue accepted. `None` means no
    /// report yet; an event for another queue/job is ignored by the caller.
    fn status(&self, job: JobId) -> Option<JobEvent>;

    /// Ask the queue to cancel one accepted job and report the outcome.
    fn cancel(&self, job: JobId) -> CancelEvent;
}

/// Why the host backend cannot offer a queue list right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UnavailableReason {
    /// No backend was connected by the host.
    NoBackend,
    /// The configured local queue root is missing or unreadable.
    RootUnavailable,
}

/// Snapshot of the queues the host backend offers in this session.
#[derive(Clone)]
pub(crate) enum Catalog {
    Unavailable(UnavailableReason),
    Ready(Vec<Arc<dyn PrintQueue>>),
}

impl Default for Catalog {
    fn default() -> Self {
        Self::Unavailable(UnavailableReason::NoBackend)
    }
}

impl Catalog {
    pub(crate) fn unavailable(reason: UnavailableReason) -> Self {
        Self::Unavailable(reason)
    }

    pub(crate) fn from_queues(queues: Vec<Arc<dyn PrintQueue>>) -> Self {
        Self::Ready(queues)
    }

    pub(crate) fn unavailable_reason(&self) -> Option<UnavailableReason> {
        match self {
            Self::Unavailable(reason) => Some(*reason),
            Self::Ready(_) => None,
        }
    }

    pub(crate) fn queues(&self) -> &[Arc<dyn PrintQueue>] {
        match self {
            Self::Unavailable(_) => &[],
            Self::Ready(queues) => queues,
        }
    }
}

/// Host-provided source of local queues. The client performs no discovery of
/// its own and never touches the OS spooler.
pub(crate) trait QueueBackend: Send + Sync {
    fn catalog(&self) -> Catalog;
}

/// A dedicated host folder with `id` and `receiver=ptsr-prn-v1` opts in to a
/// virtual raw printer. The old .job/.status bridge is not a printer. The
/// receiver owns its pending documents in memory, then emits a new .prn file.
pub(crate) struct DirectoryBackend {
    root: PathBuf,
    scheduler: Scheduler,
}

impl DirectoryBackend {
    pub(crate) fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            scheduler: Scheduler::default(),
        }
    }
}

impl QueueBackend for DirectoryBackend {
    fn catalog(&self) -> Catalog {
        if !fs::symlink_metadata(&self.root).is_ok_and(|meta| meta.is_dir()) {
            return Catalog::unavailable(UnavailableReason::RootUnavailable);
        }
        let Ok(root) = fs::canonicalize(&self.root) else {
            return Catalog::unavailable(UnavailableReason::RootUnavailable);
        };
        let Ok(meta) = fs::symlink_metadata(&root) else {
            return Catalog::unavailable(UnavailableReason::RootUnavailable);
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Catalog::unavailable(UnavailableReason::RootUnavailable);
        }
        let entries = match fs::read_dir(&root) {
            Ok(entries) => entries,
            Err(_) => return Catalog::unavailable(UnavailableReason::RootUnavailable),
        };
        let mut queues = Vec::new();
        let mut seen = BTreeSet::new();
        let mut ambiguous = BTreeSet::new();
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !kind.is_dir() || kind.is_symlink() {
                continue;
            }
            let Ok(path) = fs::canonicalize(entry.path()) else {
                continue;
            };
            if path.parent() != Some(root.as_path()) {
                continue;
            }
            let Some(id) = read_token(&path.join("id"), 64, true) else {
                continue;
            };
            if !configured(&path) {
                continue;
            }
            if !seen.insert(id.clone()) {
                ambiguous.insert(QueueId::new(id));
                continue;
            }
            let name = read_token(&path.join("name"), 100, false)
                .filter(|name| !name.chars().any(char::is_control))
                .or_else(|| {
                    entry
                        .file_name()
                        .into_string()
                        .ok()
                        .filter(|name| !name.is_empty() && !name.chars().any(char::is_control))
                });
            let Some(name) = name else {
                continue;
            };
            let info = QueueInfo {
                id: QueueId::new(id),
                name,
                destination: path.to_string_lossy().into_owned(),
                max_bytes: MAX_JOB,
            };
            let target = Arc::new(DirectoryQueue {
                info: info.clone(),
                path,
                output: Default::default(),
            });
            queues.push(Arc::new(Spool::new(
                info,
                target,
                Duration::from_secs(5),
                self.scheduler.clone(),
            )) as Arc<dyn PrintQueue>);
        }
        queues.retain(|queue| !ambiguous.contains(&queue.info().id));
        queues.sort_by(|a, b| a.info().id.cmp(&b.info().id));
        Catalog::from_queues(queues)
    }
}

fn configured(path: &Path) -> bool {
    read_token(&path.join("receiver"), 32, true).as_deref() == Some("ptsr-prn-v1")
}

/// Read a bounded UTF-8 token. `strict_id` allows only the stable-id alphabet.
fn read_token(path: &Path, limit: usize, strict_id: bool) -> Option<String> {
    if !fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > limit {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    let text = text.trim();
    if text.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    if strict_id
        && !text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(text.to_owned())
}

struct DirectoryQueue {
    info: QueueInfo,
    path: PathBuf,
    output: std::sync::OnceLock<(JobId, String)>,
}

impl DirectoryQueue {
    /// The directory, its canonical path and its `id` file must still describe
    /// this exact queue. A replacement at the same path has another id and is
    /// refused instead of inheriting consent.
    fn identity_ok(&self) -> bool {
        let Ok(meta) = fs::symlink_metadata(&self.path) else {
            return false;
        };
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return false;
        }
        let Ok(canonical) = fs::canonicalize(&self.path) else {
            return false;
        };
        if canonical != self.path || canonical.to_string_lossy() != self.info.destination {
            return false;
        }
        configured(&canonical)
            && read_token(&canonical.join("id"), 64, true).as_deref() == Some(self.info.id.as_str())
            && read_token(&canonical.join("name"), 100, false)
                .or_else(|| canonical.file_name()?.to_str().map(str::to_owned))
                .as_deref()
                == Some(self.info.name.as_str())
    }

    fn marker(&self, name: &str) -> bool {
        self.path.join(name).is_file()
    }
}

impl Target for DirectoryQueue {
    fn output_name(&self, job: JobId) -> Option<&str> {
        self.output
            .get()
            .filter(|(id, _)| *id == job)
            .map(|(_, name)| name.as_str())
    }

    fn virtual_printer(&self) -> bool {
        true
    }

    fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
        if !self.identity_ok() {
            return Err(QueueRefusal::Unavailable);
        }
        if self.marker("closed") {
            return Err(QueueRefusal::Closed);
        }
        if self.marker("full") {
            return Err(QueueRefusal::Full);
        }
        Ok(self.info.clone())
    }

    fn deliver(&self, id: JobId, bytes: &[u8]) -> Result<(), ()> {
        self.probe().map_err(|_| ())?;
        let mut file = tempfile::NamedTempFile::new_in(&self.path).map_err(|_| ())?;
        file.write_all(bytes).map_err(|_| ())?;
        file.as_file().sync_all().map_err(|_| ())?;
        let suffix = file.path().file_name().ok_or(())?.to_string_lossy();
        let name = format!("job-{id:016x}-{suffix}.prn");
        let output = self.path.join(&name);
        self.probe().map_err(|_| ())?;
        file.persist_noclobber(output).map_err(|_| ())?;
        let _ = self.output.set((id, name));
        Ok(())
    }
}

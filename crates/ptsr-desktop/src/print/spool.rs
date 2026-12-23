//! A shared, bounded FIFO per virtual printer. Catalog handles are single-use;
//! a fresh catalog never bypasses the jobs already queued by another pane.
use super::queue::{
    Cancel, CancelEvent, CancelOutcome, JobEvent, JobId, JobState, MAX_JOB, PrintQueue, QueueId,
    QueueInfo, QueueRefusal, Receipt,
};
use std::sync::{
    Arc, Mutex,
    mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel},
};
use std::time::{Duration, Instant};

pub(crate) trait Target: Send + Sync + 'static {
    fn output_name(&self, _job: JobId) -> Option<&str> {
        None
    }
    fn virtual_printer(&self) -> bool {
        false
    }
    fn probe(&self) -> Result<QueueInfo, QueueRefusal>;
    fn deliver(&self, job: JobId, bytes: &[u8]) -> Result<(), ()>;
}

fn next_job() -> Option<JobId> {
    static LAST: Mutex<JobId> = Mutex::new(0);
    let mut last = LAST.lock().ok()?;
    *last = last.checked_add(1)?;
    Some(*last)
}

enum Signal {
    Turn,
    Cancel(SyncSender<CancelOutcome>),
}

struct Entry {
    queue: QueueId,
    id: JobId,
    signal: SyncSender<Signal>,
}

/// Bound retained documents across panes, including detached jobs. The lock is
/// never held during a target call, a timed wait, or a blocking channel send.
#[derive(Default, Clone)]
pub(crate) struct Scheduler(Arc<Mutex<Vec<Entry>>>);

const CAPACITY: usize = 16;

impl Scheduler {
    fn enqueue(
        &self,
        queue: QueueId,
        signal: SyncSender<Signal>,
        grant: &Cancel,
    ) -> Option<Position> {
        let mut jobs = self.0.lock().ok()?;
        let id = next_job()?;
        if jobs.len() >= CAPACITY || !grant.commit(&queue, id) {
            return None;
        }
        if !jobs.iter().any(|job| job.queue == queue) {
            let _ = signal.try_send(Signal::Turn);
        }
        jobs.push(Entry { queue, id, signal });
        Some(Position {
            scheduler: self.clone(),
            id,
        })
    }
}

struct Position {
    scheduler: Scheduler,
    id: JobId,
}

impl Drop for Position {
    fn drop(&mut self) {
        let Ok(mut jobs) = self.scheduler.0.lock() else {
            return;
        };
        let Some(index) = jobs.iter().position(|job| job.id == self.id) else {
            return;
        };
        let finished = jobs.remove(index);
        if let Some(next) = jobs.iter().find(|job| job.queue == finished.queue)
            && next.id > finished.id
        {
            // A full mailbox already contains a cancellation for that job.
            let _ = next.signal.try_send(Signal::Turn);
        }
    }
}

enum Decision {
    Dequeue,
    Cancel(SyncSender<CancelOutcome>),
    Lost,
}

fn wait_for_turn(requests: &Receiver<Signal>, hold: Duration) -> Decision {
    let since = Instant::now();
    match requests.recv() {
        Err(_) => Decision::Lost,
        Ok(Signal::Cancel(reply)) => Decision::Cancel(reply),
        Ok(Signal::Turn) => match requests.recv_timeout(hold.saturating_sub(since.elapsed())) {
            Ok(Signal::Cancel(reply)) => Decision::Cancel(reply),
            Err(RecvTimeoutError::Timeout) => Decision::Dequeue,
            _ => Decision::Lost,
        },
    }
}

struct Ticket {
    id: JobId,
    state: JobState,
    cancel: Option<SyncSender<Signal>>,
}

pub(crate) struct Spool {
    info: QueueInfo,
    target: Arc<dyn Target>,
    hold: Duration,
    scheduler: Scheduler,
    ticket: Arc<Mutex<Option<Ticket>>>,
}

impl Spool {
    pub(crate) fn new(
        info: QueueInfo,
        target: Arc<dyn Target>,
        hold: Duration,
        scheduler: Scheduler,
    ) -> Self {
        Self {
            info,
            target,
            hold,
            scheduler,
            ticket: Arc::default(),
        }
    }

    fn result(&self, job: JobId) -> JobState {
        self.ticket
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().filter(|t| t.id == job).map(|t| t.state))
            .unwrap_or(JobState::Unknown)
    }
}

impl PrintQueue for Spool {
    fn output_name(&self, job: JobId) -> Option<&str> {
        self.target.output_name(job)
    }

    fn info(&self) -> QueueInfo {
        self.info.clone()
    }

    fn virtual_printer(&self) -> bool {
        self.target.virtual_printer()
    }

    fn synthetic(&self) -> bool {
        !self.target.virtual_printer()
    }

    fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
        if self
            .scheduler
            .0
            .lock()
            .map_err(|_| QueueRefusal::Unavailable)?
            .len()
            >= CAPACITY
        {
            return Err(QueueRefusal::Full);
        }
        match self.target.probe()? {
            info if info == self.info => Ok(info),
            _ => Err(QueueRefusal::Unavailable),
        }
    }

    fn submit(&self, job: &[u8], cancel: &Cancel) -> Receipt {
        if !(1..=self.info.max_bytes.min(MAX_JOB)).contains(&job.len()) || cancel.is_cancelled() {
            return Receipt::Refused;
        }
        let ticket = self.ticket.clone();
        let target = self.target.clone();
        let info = self.info.clone();
        let grant = cancel.clone();
        let bytes = job.to_vec();
        let hold = self.hold;
        let scheduler = self.scheduler.clone();
        let (ack, receipt) = sync_channel(1);
        let receiver = std::thread::Builder::new()
            .name("ptsr-print-receiver".into())
            .spawn(move || {
                // Prepare without publishing. A withdrawal during preparation wins.
                if target.probe().as_ref() != Ok(&info) {
                    let _ = ack.send(Receipt::Refused);
                    return;
                }
                let (request, requests) = sync_channel(1);
                let position = {
                    let Ok(mut slot) = ticket.lock() else { return };
                    if slot.is_some() {
                        let _ = ack.send(Receipt::Refused);
                        return;
                    }
                    let Some(position) =
                        scheduler.enqueue(info.id.clone(), request.clone(), &grant)
                    else {
                        let _ = ack.send(Receipt::Refused);
                        return;
                    };
                    *slot = Some(Ticket {
                        id: position.id,
                        state: JobState::Pending,
                        cancel: Some(request),
                    });
                    position
                };
                let id = position.id;
                let _ = ack.send(Receipt::Accepted {
                    queue: info.id,
                    job: id,
                });
                // Sole consumer. Once dequeued there is no cancellation or retry.
                match wait_for_turn(&requests, hold) {
                    Decision::Cancel(reply) => {
                        drop(bytes);
                        drop(position);
                        if let Ok(mut slot) = ticket.lock()
                            && let Some(t) = slot.as_mut()
                        {
                            t.state = JobState::Cancelled;
                            t.cancel = None;
                            drop(slot);
                            let _ = reply.send(CancelOutcome::Cancelled);
                        }
                    }
                    Decision::Lost => {
                        if let Ok(mut slot) = ticket.lock()
                            && let Some(t) = slot.as_mut()
                        {
                            t.state = JobState::Unknown;
                            t.cancel = None;
                        }
                    }
                    Decision::Dequeue => {
                        if let Ok(mut slot) = ticket.lock()
                            && let Some(t) = slot.as_mut()
                        {
                            t.cancel = None;
                        }
                        // Resolve a request racing the deadline before calling the target.
                        drop(requests);
                        let state = match target.deliver(id, &bytes) {
                            Ok(()) => JobState::Completed,
                            Err(()) => JobState::Failed,
                        };
                        if let Ok(mut slot) = ticket.lock()
                            && let Some(t) = slot.as_mut()
                        {
                            t.state = state;
                        }
                    }
                }
            });
        if receiver.is_err() {
            return Receipt::NotSent;
        }
        receipt.recv().unwrap_or(Receipt::Unconfirmed)
    }

    fn status(&self, job: JobId) -> Option<JobEvent> {
        // A frame must never wait for the consumer, even at dequeue.
        let slot = self.ticket.try_lock().ok()?;
        let state = slot
            .as_ref()
            .filter(|t| t.id == job)
            .map_or(JobState::Unknown, |t| t.state);
        Some(JobEvent {
            queue: self.info.id.clone(),
            job,
            state,
        })
    }

    fn cancel(&self, job: JobId) -> CancelEvent {
        let event = |outcome| CancelEvent {
            queue: self.info.id.clone(),
            job,
            outcome,
        };
        let request = self.ticket.lock().ok().and_then(|slot| {
            slot.as_ref()
                .filter(|t| t.id == job)
                .and_then(|t| t.cancel.clone())
        });
        if let Some(request) = request {
            let (reply, result) = sync_channel(1);
            if request.send(Signal::Cancel(reply)).is_ok()
                && let Ok(answer) = result.recv()
            {
                return event(answer);
            }
        }
        event(match self.result(job) {
            JobState::Cancelled => CancelOutcome::Cancelled,
            JobState::Unknown => CancelOutcome::Unknown,
            _ => CancelOutcome::TooLate,
        })
    }
}

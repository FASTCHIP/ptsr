use super::{
    Catalog, Delivery, PendingSubmit, Receipt, Selection, SelectionFailure,
    queue::{
        Cancel, CancelEvent, CancelOutcome, DirectoryBackend, JobEvent, JobId, JobState, MAX_JOB,
        PrintQueue, QueueBackend, QueueId, QueueInfo, QueueRefusal, UnavailableReason,
    },
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::sync_channel,
    },
    time::Duration,
};

type SubmitFn = Box<dyn Fn(&[u8], &Cancel, &QueueInfo) -> Receipt + Send + Sync>;
type StatusFn = Box<dyn Fn(JobId) -> Option<JobEvent> + Send + Sync>;
type CancelFn = Box<dyn Fn(JobId) -> CancelEvent + Send + Sync>;

struct Scripted {
    info: QueueInfo,
    synthetic: bool,
    probe: Mutex<Result<QueueInfo, QueueRefusal>>,
    probes: AtomicUsize,
    jobs: Mutex<Vec<Vec<u8>>>,
    submit: SubmitFn,
    status: StatusFn,
    cancel: CancelFn,
    cancel_calls: Mutex<Vec<JobId>>,
}

fn info(id: &str, name: &str, destination: &str, max_bytes: usize) -> QueueInfo {
    QueueInfo {
        id: QueueId::new(id),
        name: name.to_owned(),
        destination: destination.to_owned(),
        max_bytes,
    }
}

impl Scripted {
    fn new(
        info: QueueInfo,
        submit: impl Fn(&[u8], &Cancel, &QueueInfo) -> Receipt + Send + Sync + 'static,
        status: impl Fn(JobId) -> Option<JobEvent> + Send + Sync + 'static,
        cancel: impl Fn(JobId) -> CancelEvent + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            probe: Mutex::new(Ok(info.clone())),
            info,
            synthetic: true,
            probes: AtomicUsize::new(0),
            jobs: Mutex::new(Vec::new()),
            submit: Box::new(submit),
            status: Box::new(status),
            cancel: Box::new(cancel),
            cancel_calls: Mutex::new(Vec::new()),
        })
    }

    fn accepting(info: QueueInfo, job: JobId) -> Arc<Self> {
        let queue = info.id.clone();
        Self::new(
            info,
            move |_, _, info| Receipt::Accepted {
                queue: info.id.clone(),
                job,
            },
            |_| None,
            move |job| CancelEvent {
                queue: queue.clone(),
                job,
                outcome: CancelOutcome::Cancelled,
            },
        )
    }

    fn jobs(&self) -> Vec<Vec<u8>> {
        self.jobs.lock().unwrap().clone()
    }

    fn set_probe(&self, result: Result<QueueInfo, QueueRefusal>) {
        *self.probe.lock().unwrap() = result;
    }
}

impl PrintQueue for Scripted {
    fn info(&self) -> QueueInfo {
        self.info.clone()
    }

    fn synthetic(&self) -> bool {
        self.synthetic
    }

    fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
        self.probes.fetch_add(1, Ordering::Relaxed);
        self.probe.lock().unwrap().clone()
    }

    fn submit(&self, job: &[u8], cancel: &Cancel) -> Receipt {
        self.jobs.lock().unwrap().push(job.to_vec());
        (self.submit)(job, cancel, &self.info)
    }

    fn status(&self, job: JobId) -> Option<JobEvent> {
        (self.status)(job)
    }

    fn cancel(&self, job: JobId) -> CancelEvent {
        self.cancel_calls.lock().unwrap().push(job);
        (self.cancel)(job)
    }
}

fn scripted_queue(info: QueueInfo) -> Arc<Scripted> {
    Scripted::accepting(info, 42)
}

#[test]
fn d5_interrupt_while_receiver_prepares_or_after_commit() {
    use super::spool::{Spool, Target};
    use std::sync::mpsc::{Receiver, SyncSender};
    struct Paused {
        ready: SyncSender<()>,
        resume: Mutex<Receiver<()>>,
        output: SyncSender<Vec<u8>>,
    }
    impl Target for Paused {
        fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
            self.ready.send(()).unwrap();
            self.resume
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            Ok(info("Q2", "Desk", "memory:2", MAX_JOB))
        }
        fn deliver(&self, _: JobId, bytes: &[u8]) -> Result<(), ()> {
            self.output.send(bytes.to_vec()).map_err(|_| ())
        }
    }
    for interrupt_first in [true, false] {
        let (ready, waiting) = sync_channel(1);
        let (release, resume) = sync_channel(1);
        let (output, result) = sync_channel(1);
        let target = Arc::new(Paused {
            ready,
            resume: Mutex::new(resume),
            output,
        });
        let queue = Arc::new(Spool::new(
            info("Q2", "Desk", "memory:2", MAX_JOB),
            target,
            Duration::ZERO,
            Default::default(),
        ));
        let mut delivery = Delivery::start(queue, vec![8, 0, 7]).unwrap();
        waiting.recv_timeout(Duration::from_secs(2)).unwrap();
        delivery.poll();
        assert!(delivery.is_submitting());
        assert!(delivery.job().is_none());
        assert!(result.try_recv().is_err());
        if interrupt_first {
            delivery.interrupt();
            release.send(()).unwrap();
            assert_eq!(delivery.receipt(), &Receipt::Unconfirmed);
        } else {
            release.send(()).unwrap();
            assert_eq!(
                result.recv_timeout(Duration::from_secs(2)).unwrap(),
                vec![8, 0, 7]
            );
            // The UI has not polled the receipt yet, but publication won.
            delivery.interrupt();
            settle_all(&mut delivery, |d| {
                matches!(d.job(), Some((_, JobState::Completed)))
            });
            assert!(
                matches!(delivery.receipt(), Receipt::Accepted { queue, .. } if queue.as_str() == "Q2")
            );
        }
        drop(delivery);
        assert_eq!(
            result.recv_timeout(Duration::from_secs(2)),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
        );
    }
}

#[test]
fn d5_late_receipt_must_match_committed_job() {
    let queue = Scripted::new(
        info("Q2", "Desk", "memory:2", MAX_JOB),
        |_, grant, info| {
            assert!(grant.commit(&info.id, 45));
            Receipt::Accepted {
                queue: info.id.clone(),
                job: 46,
            }
        },
        |job| {
            Some(JobEvent {
                queue: QueueId::new("Q2"),
                job,
                state: JobState::Completed,
            })
        },
        |_| panic!("must not cancel another job"),
    );
    let mut delivery = Delivery::start(queue.clone(), vec![8, 9]).unwrap();
    settle(&mut delivery);
    assert_eq!(delivery.receipt(), &Receipt::Unconfirmed);
    assert!(delivery.job().is_none());
    assert_eq!(queue.jobs(), vec![vec![8, 9]]);
    assert!(queue.cancel_calls.lock().unwrap().is_empty());
}

#[test]
fn d5_completion_during_cancellation_is_final() {
    let (started, waiting) = sync_channel(1);
    let (release, gate) = sync_channel(1);
    let gate = Mutex::new(gate);
    let (finish, events) = sync_channel(1);
    let events = Mutex::new(events);
    let queue = Scripted::new(
        info("Q2", "Desk", "memory:2", MAX_JOB),
        |_, _, info| Receipt::Accepted {
            queue: info.id.clone(),
            job: 63,
        },
        move |_| events.lock().unwrap().try_recv().ok(),
        move |job| {
            started.send(()).unwrap();
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(2))
                .unwrap();
            CancelEvent {
                queue: QueueId::new("Q2"),
                job,
                outcome: CancelOutcome::TooLate,
            }
        },
    );
    let mut delivery = Delivery::start(queue.clone(), vec![1]).unwrap();
    settle(&mut delivery);
    delivery.request_cancel();
    waiting.recv_timeout(Duration::from_secs(2)).unwrap();
    delivery.request_cancel();
    finish
        .send(JobEvent {
            queue: QueueId::new("Q2"),
            job: 63,
            state: JobState::Completed,
        })
        .unwrap();
    delivery.poll();
    assert_eq!(delivery.job(), Some((63, JobState::Completed)));
    release.send(()).unwrap();
    delivery.poll();
    assert_eq!(delivery.job(), Some((63, JobState::Completed)));
    assert_eq!(*queue.cancel_calls.lock().unwrap(), vec![63]);
    assert_eq!(queue.jobs(), vec![vec![1]]);
}

#[test]
fn d5_grant_is_consumed_before_worker_start() {
    let first = scripted_queue(info("q1", "Desk", "memory:1", MAX_JOB));
    let second = scripted_queue(info("q2", "Desk", "memory:2", MAX_JOB));
    let mut choice = Selection::new(Catalog::from_queues(vec![first.clone(), second.clone()]));
    choice.set_checked_for_test(1, second.info());
    let bytes = vec![0, 255, 2, 0];
    let mut delivery = choice.send(bytes.clone()).unwrap();
    settle(&mut delivery);
    assert_eq!(delivery.queue_id(), &second.info.id);
    assert!(choice.start_checked(bytes.clone()).is_err());
    assert!(choice.send(bytes.clone()).is_err());
    assert!(first.jobs().is_empty());
    assert_eq!(second.jobs(), vec![bytes]);
}

fn settle(delivery: &mut Delivery) {
    for _ in 0..1000 {
        delivery.poll();
        if !delivery.is_submitting() {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("queue worker did not finish");
}

fn settle_all(delivery: &mut Delivery, done: impl Fn(&Delivery) -> bool) {
    for _ in 0..1000 {
        delivery.poll();
        if done(delivery) {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("delivery did not settle");
}

// ---------------------------------------------------------------------------
// Virtual raw printer. Only the receiver can complete a queued document.
// ---------------------------------------------------------------------------

struct QueueDir {
    _root: tempfile::TempDir,
    root: PathBuf,
    dir: PathBuf,
    info: QueueInfo,
}

fn make_queue(id: &str, name: &str) -> QueueDir {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let dir = root.join("queue-a");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("id"), id).unwrap();
    fs::write(dir.join("receiver"), "ptsr-prn-v1").unwrap();
    fs::write(dir.join("name"), name).unwrap();
    let canonical = fs::canonicalize(&dir).unwrap();
    let info = QueueInfo {
        id: QueueId::new(id),
        name: name.to_owned(),
        destination: canonical.to_string_lossy().into_owned(),
        max_bytes: MAX_JOB,
    };
    QueueDir {
        _root: temp,
        root,
        dir: canonical,
        info,
    }
}

fn catalog_queue(root: &Path, id: &str) -> Arc<dyn PrintQueue> {
    DirectoryBackend::new(root)
        .catalog()
        .queues()
        .iter()
        .find(|q| q.info().id == QueueId::new(id))
        .cloned()
        .expect("queue listed")
}

fn job_path(dir: &Path, job: JobId) -> PathBuf {
    dir.join(format!("job-{job:016x}.job"))
}

fn prn_outputs(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "prn"))
        .collect()
}

fn status_path(dir: &Path, job: JobId) -> PathBuf {
    dir.join(format!("job-{job:016x}.status"))
}

fn accepted_job(receipt: &Receipt) -> JobId {
    match receipt {
        Receipt::Accepted { job, .. } => *job,
        other => panic!("expected acceptance, got {other:?}"),
    }
}

#[test]
fn directory_backend_lists_same_named_queues_by_stable_id() {
    let root = tempfile::tempdir().unwrap();
    for (folder, id, name) in [
        ("one", "q-alpha", "Front desk"),
        ("two", "q-beta", "Front desk"),
    ] {
        let dir = root.path().join(folder);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("id"), id).unwrap();
        fs::write(dir.join("name"), name).unwrap();
        fs::write(dir.join("receiver"), "ptsr-prn-v1").unwrap();
    }
    fs::create_dir(root.path().join("legacy")).unwrap();
    fs::write(root.path().join("legacy/id"), "no-receiver").unwrap();
    // A folder without an id is not a queue, and a symlink is never followed.
    fs::create_dir(root.path().join("plain")).unwrap();
    fs::write(root.path().join("plain/name"), "Not a queue").unwrap();
    let catalog = DirectoryBackend::new(root.path()).catalog();
    assert!(catalog.unavailable_reason().is_none());
    let queues = catalog.queues();
    assert_eq!(queues.len(), 2);
    let ids: Vec<String> = queues.iter().map(|q| q.info().id.to_string()).collect();
    assert_eq!(ids, vec!["q-alpha", "q-beta"]);
    assert!(queues.iter().all(|q| q.info().name == "Front desk"));
    assert!(queues.iter().all(|q| q.info().max_bytes == MAX_JOB));
    assert!(
        queues
            .iter()
            .all(|q| Path::new(&q.info().destination).is_dir())
    );
    assert!(queues.iter().all(|q| !q.synthetic()));

    let missing = DirectoryBackend::new(root.path().join("absent")).catalog();
    assert_eq!(
        missing.unavailable_reason(),
        Some(UnavailableReason::RootUnavailable)
    );
    let file = root.path().join("plain").join("name");
    let not_dir = DirectoryBackend::new(&file).catalog();
    assert_eq!(
        not_dir.unavailable_reason(),
        Some(UnavailableReason::RootUnavailable)
    );
}

#[test]
fn directory_queue_writes_one_job_and_reports_addressed_completion() {
    let q = make_queue("q-alpha", "Front desk");
    let queue = catalog_queue(&q.root, "q-alpha");
    assert_eq!(queue.probe().unwrap(), q.info);
    let cancel = Cancel::default();
    let bytes = vec![1, 0, 255, 13, 10];
    let receipt = queue.submit(&bytes, &cancel);
    let job = accepted_job(&receipt);
    assert_eq!(
        receipt,
        Receipt::Accepted {
            queue: QueueId::new("q-alpha"),
            job
        }
    );
    assert!(!job_path(&q.dir, job).exists());
    assert!(prn_outputs(&q.dir).is_empty());
    assert_eq!(
        queue.status(job).unwrap(),
        JobEvent {
            queue: QueueId::new("q-alpha"),
            job,
            state: JobState::Pending
        }
    );

    // Neither acceptance nor an old marker can stand in for delivery.
    fs::write(status_path(&q.dir, job), "done").unwrap();
    assert_eq!(queue.status(job).unwrap().state, JobState::Pending);
    for _ in 0..800 {
        if queue.status(job).unwrap().state != JobState::Pending {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(queue.status(job).unwrap().state, JobState::Completed);
    let outputs = prn_outputs(&q.dir);
    assert_eq!(outputs.len(), 1);
    assert!(
        outputs[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(&format!("job-{job:016x}-"))
    );
    assert_eq!(fs::read(&outputs[0]).unwrap(), bytes);
    // A report requested for another job is never mistaken for this one.
    assert_eq!(queue.status(job + 1).unwrap().state, JobState::Unknown);
    assert_eq!(
        queue.cancel(job),
        CancelEvent {
            queue: QueueId::new("q-alpha"),
            job,
            outcome: CancelOutcome::TooLate,
        }
    );
}

#[test]
fn directory_cancel_is_addressed_and_has_an_outcome() {
    let q = make_queue("q-beta", "Front desk");
    let queue = catalog_queue(&q.root, "q-beta");
    let cancel = Cancel::default();
    let job = accepted_job(&queue.submit(b"document", &cancel));
    let event = queue.cancel(job);
    assert_eq!(
        event,
        CancelEvent {
            queue: QueueId::new("q-beta"),
            job,
            outcome: CancelOutcome::Cancelled,
        }
    );
    assert!(!job_path(&q.dir, job).exists());
    assert!(!status_path(&q.dir, job).exists());
    assert!(prn_outputs(&q.dir).is_empty());
    assert_eq!(queue.status(job).unwrap().state, JobState::Cancelled);
    // Another job id is not addressed by this queue and gets an unknown answer.
    assert_eq!(queue.cancel(job + 7).outcome, CancelOutcome::Unknown);
    assert_eq!(queue.status(job + 7).unwrap().state, JobState::Unknown);
}

#[test]
fn directory_queue_refuses_closed_full_and_replaced_instances() {
    let q = make_queue("q-alpha", "Front desk");
    let queue = catalog_queue(&q.root, "q-alpha");
    let cancel = Cancel::default();

    fs::write(q.dir.join("closed"), b"").unwrap();
    assert_eq!(queue.probe(), Err(QueueRefusal::Closed));
    assert_eq!(queue.submit(b"x", &cancel), Receipt::Refused);
    fs::remove_file(q.dir.join("closed")).unwrap();
    fs::write(q.dir.join("full"), b"").unwrap();
    assert_eq!(queue.probe(), Err(QueueRefusal::Full));
    assert_eq!(queue.submit(b"x", &cancel), Receipt::Refused);
    fs::remove_file(q.dir.join("full")).unwrap();

    // A different queue that takes the same folder is not the checked one.
    fs::write(q.dir.join("id"), "q-other").unwrap();
    assert_eq!(queue.probe(), Err(QueueRefusal::Unavailable));
    assert_eq!(queue.submit(b"x", &cancel), Receipt::Refused);
    let job = 9;
    assert_eq!(queue.status(job).unwrap().state, JobState::Unknown);
    assert_eq!(queue.cancel(job).outcome, CancelOutcome::Unknown);

    fs::write(q.dir.join("id"), "q-alpha").unwrap();
    fs::remove_dir_all(&q.dir).unwrap();
    assert_eq!(queue.probe(), Err(QueueRefusal::Unavailable));
    assert_eq!(queue.submit(b"x", &cancel), Receipt::Refused);
}

// ---------------------------------------------------------------------------
// Delivery contract on simulators.
// ---------------------------------------------------------------------------

#[test]
fn delivery_accepts_only_its_own_nonzero_receipt() {
    let base = info("q-a", "Front desk", "sim://a", MAX_JOB);
    let other_queue = QueueId::new("q-b");

    // Receipt about another queue.
    let foreign = Scripted::new(
        base.clone(),
        |_, _, _| Receipt::Accepted {
            queue: QueueId::new("q-b"),
            job: 42,
        },
        |_| None,
        |job| CancelEvent {
            queue: QueueId::new("q-b"),
            job,
            outcome: CancelOutcome::Cancelled,
        },
    );
    let mut delivery = Delivery::start(foreign.clone(), vec![1]).unwrap();
    settle(&mut delivery);
    assert_eq!(delivery.receipt(), &Receipt::Unconfirmed);
    assert!(delivery.job().is_none());

    // Zero job id names nothing.
    let zero = Scripted::new(
        base.clone(),
        |_, _, _| Receipt::Accepted {
            queue: QueueId::new("q-a"),
            job: 0,
        },
        |_| None,
        |job| CancelEvent {
            queue: QueueId::new("q-a"),
            job,
            outcome: CancelOutcome::Cancelled,
        },
    );
    let mut delivery = Delivery::start(zero, vec![1]).unwrap();
    settle(&mut delivery);
    assert_eq!(delivery.receipt(), &Receipt::Unconfirmed);
    assert!(delivery.job().is_none());
    assert_ne!(other_queue, base.id);

    // Correct receipt names this queue and job.
    let good = scripted_queue(base.clone());
    let mut delivery = Delivery::start(good.clone(), vec![1, 2]).unwrap();
    settle(&mut delivery);
    assert_eq!(
        delivery.receipt(),
        &Receipt::Accepted {
            queue: base.id.clone(),
            job: 42
        }
    );
    assert_eq!(delivery.job(), Some((42, JobState::Pending)));
    assert_eq!(good.jobs(), vec![vec![1, 2]]);
}

#[test]
fn delivery_ignores_foreign_receipts_and_completes_on_the_right_one() {
    let base = info("q-a", "Front desk", "sim://a", MAX_JOB);
    let script = Arc::new(Mutex::new(vec![
        JobEvent {
            queue: QueueId::new("q-a"),
            job: 777,
            state: JobState::Completed,
        },
        JobEvent {
            queue: QueueId::new("q-b"),
            job: 42,
            state: JobState::Completed,
        },
        JobEvent {
            queue: QueueId::new("q-a"),
            job: 42,
            state: JobState::Pending,
        },
        JobEvent {
            queue: QueueId::new("q-a"),
            job: 42,
            state: JobState::Completed,
        },
    ]));
    let events = script.clone();
    let queue = Scripted::new(
        base.clone(),
        |_, _, info| Receipt::Accepted {
            queue: info.id.clone(),
            job: 42,
        },
        move |_| {
            let mut events = events.lock().unwrap();
            if events.is_empty() {
                None
            } else {
                Some(events.remove(0))
            }
        },
        |job| CancelEvent {
            queue: QueueId::new("q-a"),
            job,
            outcome: CancelOutcome::Cancelled,
        },
    );
    let mut delivery = Delivery::start(queue, vec![1]).unwrap();
    settle(&mut delivery);
    assert_eq!(delivery.job(), Some((42, JobState::Pending)));
    // `settle` polled once: the first report (another job id) was ignored.
    delivery.poll();
    assert_eq!(delivery.job(), Some((42, JobState::Pending)));
    // Report for another queue is ignored too.
    delivery.poll();
    assert_eq!(delivery.job(), Some((42, JobState::Pending)));
    // Own pending report does not finish the job; the addressed completion
    // on the next poll is the only thing that finishes it.
    delivery.poll();
    assert_eq!(delivery.job(), Some((42, JobState::Completed)));
}

#[test]
fn delivery_cancel_after_acceptance_is_addressed_and_has_an_outcome() {
    let base = info("q-a", "Front desk", "sim://a", MAX_JOB);
    for (outcome, expected_state, expected) in [
        (
            CancelOutcome::Cancelled,
            JobState::Cancelled,
            Some(CancelOutcome::Cancelled),
        ),
        (
            CancelOutcome::TooLate,
            JobState::Pending,
            Some(CancelOutcome::TooLate),
        ),
        (
            CancelOutcome::Unknown,
            JobState::Unknown,
            Some(CancelOutcome::Unknown),
        ),
    ] {
        let queue = Scripted::new(
            base.clone(),
            |_, _, info| Receipt::Accepted {
                queue: info.id.clone(),
                job: 42,
            },
            |_| None,
            move |job| CancelEvent {
                queue: QueueId::new("q-a"),
                job,
                outcome,
            },
        );
        let mut delivery = Delivery::start(queue.clone(), vec![1]).unwrap();
        settle(&mut delivery);
        assert_eq!(delivery.job(), Some((42, JobState::Pending)));
        delivery.request_cancel();
        settle_all(&mut delivery, |d| d.cancel_outcome().is_some());
        assert_eq!(delivery.cancel_outcome(), expected);
        assert_eq!(delivery.job(), Some((42, expected_state)))
    }
}

#[test]
fn delivery_cancel_ignores_a_report_for_another_job() {
    let base = info("q-a", "Front desk", "sim://a", MAX_JOB);
    let queue = Scripted::new(
        base,
        |_, _, info| Receipt::Accepted {
            queue: info.id.clone(),
            job: 42,
        },
        |_| None,
        |_| CancelEvent {
            queue: QueueId::new("q-a"),
            job: 99,
            outcome: CancelOutcome::Cancelled,
        },
    );
    let mut delivery = Delivery::start(queue, vec![1]).unwrap();
    settle(&mut delivery);
    delivery.request_cancel();
    for _ in 0..20 {
        delivery.poll();
        std::thread::sleep(Duration::from_millis(2));
    }
    // The wrong addressed report changed nothing: still pending, no outcome.
    assert_eq!(delivery.job(), Some((42, JobState::Pending)));
    assert_eq!(delivery.cancel_outcome(), None);
}

#[test]
fn delivery_interrupt_wakes_a_real_waiting_worker_and_is_unconfirmed() {
    let base = info("q-a", "Front desk", "sim://a", MAX_JOB);
    let (started_tx, started_rx) = sync_channel(1);
    let (done_tx, done_rx) = sync_channel(1);
    let queue = Scripted::new(
        base.clone(),
        move |_, cancel, _| {
            let _ = started_tx.send(());
            while !cancel.is_cancelled() {
                cancel.wait(Duration::from_millis(20));
            }
            let _ = done_tx.send(());
            Receipt::Unconfirmed
        },
        |_| None,
        |job| CancelEvent {
            queue: QueueId::new("q-a"),
            job,
            outcome: CancelOutcome::Unknown,
        },
    );
    let mut delivery = Delivery::start(queue.clone(), vec![7; 3]).unwrap();
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("adapter started");
    assert!(delivery.is_submitting());
    delivery.interrupt();
    assert_eq!(delivery.receipt(), &Receipt::Unconfirmed);
    assert!(!delivery.is_submitting());
    assert!(delivery.job().is_none());
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("real worker woke after interrupt");
    assert_eq!(queue.jobs(), vec![vec![7; 3]]);
    drop(delivery);
    assert_eq!(queue.jobs().len(), 1, "interrupted submission was retried");
}

#[test]
fn dropping_a_pending_delivery_cancels_the_adapter() {
    let base = info("q-a", "Front desk", "sim://a", MAX_JOB);
    let (started_tx, started_rx) = sync_channel(1);
    let (done_tx, done_rx) = sync_channel(1);
    let queue = Scripted::new(
        base,
        move |_, cancel, _| {
            let _ = started_tx.send(());
            while !cancel.is_cancelled() {
                cancel.wait(Duration::from_millis(20));
            }
            let _ = done_tx.send(());
            Receipt::Unconfirmed
        },
        |_| None,
        |job| CancelEvent {
            queue: QueueId::new("q-a"),
            job,
            outcome: CancelOutcome::Unknown,
        },
    );
    let delivery = Delivery::start(queue.clone(), vec![1]).unwrap();
    started_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("adapter started");
    drop(delivery);
    done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("adapter woke after drop");
    assert_eq!(queue.jobs().len(), 1);
}

#[test]
fn invalid_sizes_are_returned_to_the_caller_never_sent() {
    let queue = scripted_queue(info("q-a", "Front desk", "sim://a", MAX_JOB));
    for bytes in [Vec::new(), vec![0; MAX_JOB + 1]] {
        let original = bytes.clone();
        let returned = Delivery::start(queue.clone(), bytes).unwrap_err();
        assert_eq!(returned, original);
    }
    assert!(queue.jobs().is_empty());
    let mut exact = Delivery::start(queue.clone(), vec![0; MAX_JOB]).unwrap();
    settle(&mut exact);
    assert_eq!(
        exact.receipt(),
        &Receipt::Accepted {
            queue: QueueId::new("q-a"),
            job: 42
        }
    );
}

#[test]
fn disconnected_worker_is_unconfirmed_not_accepted() {
    let (tx, rx) = sync_channel::<Receipt>(1);
    drop(tx);
    let base = info("q-a", "Front desk", "sim://a", MAX_JOB);
    let mut delivery = Delivery {
        id: base.id.clone(),
        name: base.name.clone(),
        destination: base.destination.clone(),
        limit: base.max_bytes,
        queue: Some(scripted_queue(base)),
        submit: Some(PendingSubmit {
            cancel: Cancel::default(),
            rx,
            cancelling: None,
        }),
        receipt: Receipt::NotSent,
        job: None,
    };
    delivery.poll();
    assert_eq!(delivery.receipt(), &Receipt::Unconfirmed);
    assert!(!delivery.is_submitting());
    assert!(delivery.job().is_none());
}

#[test]
fn cancel_wakes_a_waiting_adapter() {
    let cancel = Cancel::default();
    let waiting = cancel.clone();
    let (tx, rx) = sync_channel(1);
    let thread = std::thread::spawn(move || {
        let _ = tx.send(waiting.wait(Duration::from_secs(5)));
    });
    std::thread::sleep(Duration::from_millis(20));
    assert!(!cancel.is_cancelled());
    cancel.cancel();
    assert!(
        rx.recv_timeout(Duration::from_secs(2))
            .expect("wait returned")
    );
    thread.join().expect("waiter thread");
}

// ---------------------------------------------------------------------------
// Selection: compatibility, identity, and preservation of the document.
// ---------------------------------------------------------------------------

#[test]
fn selection_too_large_keeps_bytes_and_never_probes_into_a_send() {
    let target = info("q-small", "Small", "sim://small", 2);
    let queue = scripted_queue(target.clone());
    let mut selection = Selection::new(Catalog::from_queues(vec![queue.clone()]));
    assert!(selection.choose(0));
    selection.set_checked_for_test(0, target);
    let original = vec![1, 2, 3];
    let returned = selection.send(original.clone()).unwrap_err();
    assert_eq!(returned, original);
    assert_eq!(
        selection.failure(),
        Some(SelectionFailure::TooLarge { max: 2, job: 3 })
    );
    assert!(queue.jobs().is_empty());
    // A job that fits this queue is accepted after a fresh explicit check.
    selection.set_checked_for_test(0, queue.info());
    let mut ok = selection.send(vec![7, 8]).unwrap();
    settle(&mut ok);
    assert_eq!(
        ok.receipt(),
        &Receipt::Accepted {
            queue: QueueId::new("q-small"),
            job: 42
        }
    );
    assert_eq!(queue.jobs(), vec![vec![7, 8]]);
}

#[test]
fn selection_pins_the_checked_instance_and_rejects_a_changed_one() {
    let first = info("q-one", "Front desk", "sim://one", MAX_JOB);
    let second = info("q-two", "Front desk", "sim://two", MAX_JOB);
    let a = scripted_queue(first.clone());
    let b = scripted_queue(second.clone());
    let mut selection = Selection::new(Catalog::from_queues(vec![a.clone(), b.clone()]));
    assert!(selection.choose(0));
    selection.set_checked_for_test(0, first.clone());

    // The checked queue disappears or is replaced by another instance.
    a.set_probe(Err(QueueRefusal::Unavailable));
    let bytes = vec![9; 4];
    assert_eq!(selection.send(bytes.clone()).unwrap_err(), bytes);
    assert_eq!(
        selection.failure(),
        Some(SelectionFailure::Changed),
        "a vanished checked queue is a disappearance, not a generic probe failure"
    );
    assert!(a.jobs().is_empty() && b.jobs().is_empty());

    // A different queue with the same display name does not inherit consent.
    selection.set_checked_for_test(0, first);
    a.set_probe(Ok(info("q-other", "Front desk", "sim://one", MAX_JOB)));
    assert_eq!(selection.send(bytes.clone()).unwrap_err(), bytes);
    assert_eq!(selection.failure(), Some(SelectionFailure::Changed));
    assert!(a.jobs().is_empty() && b.jobs().is_empty());

    // Explicitly choosing the second queue, checking it and allowing it works.
    assert!(selection.choose(1));
    selection.set_checked_for_test(1, second);
    let mut delivery = selection.send(vec![5, 6]).unwrap();
    settle(&mut delivery);
    assert_eq!(delivery.queue_id(), &QueueId::new("q-two"));
    assert_eq!(delivery.queue_destination(), "sim://two");
    assert!(a.jobs().is_empty());
    assert_eq!(b.jobs(), vec![vec![5, 6]]);
}

#[test]
fn selection_never_sends_without_choice_probe_or_consent() {
    let base = info("q-a", "Front desk", "sim://a", MAX_JOB);
    let queue = scripted_queue(base.clone());

    // Default catalog: no backend connected.
    let mut unavailable = Selection::default();
    assert_eq!(unavailable.failure(), None);
    assert_eq!(unavailable.send(vec![1]).unwrap_err(), vec![1]);
    assert_eq!(unavailable.failure(), Some(SelectionFailure::NotConfirmed));

    // Unavailable catalog: nothing to choose or send.
    let mut catalog = Selection::new(Catalog::unavailable(UnavailableReason::NoBackend));
    assert_eq!(catalog.send(vec![1]).unwrap_err(), vec![1]);
    assert!(catalog.failure().is_some());

    // Chosen but not checked/consented.
    let mut selection = Selection::new(Catalog::from_queues(vec![queue.clone()]));
    assert!(selection.choose(0));
    assert_eq!(selection.send(vec![1]).unwrap_err(), vec![1]);
    assert_eq!(selection.failure(), Some(SelectionFailure::NotConfirmed));

    // Checked and consented, but the queue changed its identity by the time
    // preflight runs.
    selection.set_checked_for_test(0, base);
    queue.set_probe(Ok(info("q-new", "Front desk", "sim://a", MAX_JOB)));
    assert_eq!(selection.send(vec![1]).unwrap_err(), vec![1]);
    assert_eq!(selection.failure(), Some(SelectionFailure::Changed));
    assert!(queue.jobs().is_empty());
}

#[test]
fn selection_retries_after_a_failure_keep_the_same_document() {
    let base = info("q-a", "Front desk", "sim://a", MAX_JOB);
    let queue = Scripted::new(
        base.clone(),
        |_, _, info| Receipt::Accepted {
            queue: info.id.clone(),
            job: 42,
        },
        |_| None,
        |job| CancelEvent {
            queue: QueueId::new("q-a"),
            job,
            outcome: CancelOutcome::Cancelled,
        },
    );
    let mut selection = Selection::new(Catalog::from_queues(vec![queue.clone()]));
    assert!(selection.choose(0));
    selection.set_checked_for_test(0, base);
    queue.set_probe(Err(QueueRefusal::Full));
    let original = vec![1, 2, 3, 4];
    assert_eq!(selection.send(original.clone()).unwrap_err(), original);
    assert_eq!(
        selection.failure(),
        Some(SelectionFailure::Probe(QueueRefusal::Full))
    );
    // A new explicit choice and check after the queue recovers.
    queue.set_probe(Ok(queue.info()));
    selection.set_checked_for_test(0, queue.info());
    let mut delivery = selection.send(original.clone()).unwrap();
    settle(&mut delivery);
    assert_eq!(queue.jobs(), vec![original]);
}

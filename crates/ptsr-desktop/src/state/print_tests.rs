use super::{Content, RdpOnce, Workspace};
use crate::{
    print::{
        Cancel, CancelEvent, CancelOutcome, JobEvent, JobId, MAX_JOB, PrintQueue, QueueId,
        QueueInfo, QueueRefusal, Receipt,
    },
    rdp_view::PrintJob,
};
use ptsr_model::command_queue::{self, CommandReceiver, Delivery};
use ptsr_model::{Command, Event, PaneId, ProfileMeta, Protocol, Stage};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc::{SyncSender, TrySendError, sync_channel},
};

/// A queue whose real worker blocks until the delivery is dropped or
/// interrupted. It proves that losing the RDP login does not stop a local
/// delivery that is actually waiting for a queue receipt.
struct BlockingQueue {
    info: QueueInfo,
    submitted: AtomicUsize,
}

impl BlockingQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            info: QueueInfo {
                id: QueueId::new("blocking"),
                name: "Blocking".into(),
                destination: "sim://blocking".into(),
                max_bytes: MAX_JOB,
            },
            submitted: AtomicUsize::new(0),
        })
    }
}

impl PrintQueue for BlockingQueue {
    fn info(&self) -> QueueInfo {
        self.info.clone()
    }

    fn synthetic(&self) -> bool {
        true
    }

    fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
        Ok(self.info.clone())
    }

    fn submit(&self, _: &[u8], cancel: &Cancel) -> Receipt {
        self.submitted.fetch_add(1, Ordering::Relaxed);
        while !cancel.is_cancelled() {
            cancel.wait(std::time::Duration::from_millis(20));
        }
        Receipt::Unconfirmed
    }

    fn status(&self, _: JobId) -> Option<JobEvent> {
        None
    }

    fn cancel(&self, job: JobId) -> CancelEvent {
        CancelEvent {
            queue: self.info.id.clone(),
            job,
            outcome: CancelOutcome::Unknown,
        }
    }
}

const PROFILE: &str = "print-login";

/// A queue that immediately accepts one job and never reports completion.
/// Its delivery holds an accepted job without a waiting worker thread.
struct AcceptedQueue(QueueInfo);

impl AcceptedQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self(QueueInfo {
            id: QueueId::new("accepted"),
            name: "Accepted".into(),
            destination: "sim://accepted".into(),
            max_bytes: MAX_JOB,
        }))
    }
}

impl PrintQueue for AcceptedQueue {
    fn info(&self) -> QueueInfo {
        self.0.clone()
    }

    fn synthetic(&self) -> bool {
        true
    }

    fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
        Ok(self.0.clone())
    }

    fn submit(&self, _: &[u8], _: &Cancel) -> Receipt {
        Receipt::Accepted {
            queue: self.0.id.clone(),
            job: 1,
        }
    }

    fn status(&self, _: JobId) -> Option<JobEvent> {
        None
    }

    fn cancel(&self, job: JobId) -> CancelEvent {
        CancelEvent {
            queue: self.0.id.clone(),
            job,
            outcome: CancelOutcome::Cancelled,
        }
    }
}

fn profile() -> ProfileMeta {
    ProfileMeta {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        tags: Vec::new(),
        id: PROFILE.into(),
        name: "Print QA".into(),
        folder: String::new(),
        protocol: Protocol::Rdp,
        host: "fixture.invalid".into(),
        port: Protocol::Rdp.default_port(),
        username: "qa".into(),
        has_password: false,
    }
}

fn workspace() -> (Workspace, CommandReceiver) {
    let (tx, commands) = command_queue::channel(8);
    let (_events, events) = std::sync::mpsc::channel();
    let mut ws = Workspace::new(tx, events);
    ws.snapshot.profiles.push(profile());
    ws.pick(PROFILE);
    (ws, commands)
}

fn open(ws: &mut Workspace, commands: &CommandReceiver) -> (PaneId, SyncSender<Vec<u8>>) {
    let target = ws.profile().expect("selected profile").clone();
    ws.confirm_rdp_once(target, RdpOnce::Print);
    loop {
        if let Delivery::Command(Command::ConnectPrintOnce { pane, job, .. }) = commands.recv() {
            assert_eq!(ws.active, Some(pane));
            return (pane, job);
        }
    }
}

fn print(ws: &Workspace, pane: PaneId) -> Option<&PrintJob> {
    let Content::Desktop(view) = &ws.tab(pane)?.content else {
        return None;
    };
    view.print.as_ref()
}

fn disconnected(job: &SyncSender<Vec<u8>>) {
    assert_eq!(
        job.try_send(vec![7]),
        Err(TrySendError::Disconnected(vec![7]))
    );
}

#[test]
fn cancelling_a_login_drops_its_waiting_receiver() {
    let (mut ws, commands) = workspace();
    let (pane, job) = open(&mut ws, &commands);
    ws.tab_mut(pane).unwrap().stage = Stage::Authenticating;
    ws.cancel_rdp_login(pane);
    assert_eq!(ws.tab(pane).unwrap().stage, Stage::Closed);
    disconnected(&job);
    assert!(print(&ws, pane).is_none());
    assert!(matches!(
        commands.recv(),
        Delivery::Close { pane: p, .. } if p == pane
    ));
}

#[test]
fn cancellation_preserves_a_job_queued_before_consent_was_withdrawn() {
    let (mut ws, commands) = workspace();
    let (pane, job) = open(&mut ws, &commands);
    ws.tab_mut(pane).unwrap().stage = Stage::Authenticating;
    job.try_send(vec![3]).unwrap();
    ws.cancel_rdp_login(pane);
    disconnected(&job);
    assert!(matches!(
        print(&ws, pane),
        Some(PrintJob::Ready(bytes)) if bytes == &[3]
    ));
}

#[test]
fn refusing_trust_withdraws_the_waiting_printer_grant() {
    let (mut ws, commands) = workspace();
    let (pane, job) = open(&mut ws, &commands);
    ws.tab_mut(pane).unwrap().stage = Stage::Authenticating;
    assert!(ws.send(Command::AnswerTrust {
        pane,
        fingerprint: "synthetic".into(),
        accept: false,
    }));
    disconnected(&job);
    assert!(print(&ws, pane).is_none());
    assert!(matches!(
        commands.recv(),
        Delivery::Command(Command::AnswerTrust { pane: p, accept: false, .. }) if p == pane
    ));
}

#[test]
fn accepting_trust_keeps_the_waiting_receiver() {
    let (mut ws, commands) = workspace();
    let (pane, job) = open(&mut ws, &commands);
    ws.tab_mut(pane).unwrap().stage = Stage::Authenticating;
    assert!(ws.send(Command::AnswerTrust {
        pane,
        fingerprint: "synthetic".into(),
        accept: true,
    }));
    job.try_send(vec![1]).unwrap();
    assert!(matches!(print(&ws, pane), Some(PrintJob::Waiting(_))));
}

#[test]
fn a_late_refusal_after_connection_does_not_revoke_the_job() {
    let (mut ws, commands) = workspace();
    let (pane, job) = open(&mut ws, &commands);
    ws.tab_mut(pane).unwrap().stage = Stage::Connected;
    assert!(ws.send(Command::AnswerTrust {
        pane,
        fingerprint: "synthetic".into(),
        accept: false,
    }));
    assert!(matches!(print(&ws, pane), Some(PrintJob::Waiting(_))));
    ws.event(Event::State {
        pane,
        stage: Stage::Failed,
        message: String::new(),
    });
    assert!(matches!(print(&ws, pane), Some(PrintJob::Waiting(_))));
    job.try_send(vec![2]).unwrap();
}

#[test]
fn a_stale_refusal_does_not_drop_a_finished_pane_job() {
    for stage in [Stage::Closed, Stage::Failed] {
        let (mut ws, commands) = workspace();
        let (pane, job) = open(&mut ws, &commands);
        ws.tab_mut(pane).unwrap().stage = stage;
        ws.cancel_rdp_login(pane);
        assert!(ws.send(Command::AnswerTrust {
            pane,
            fingerprint: "synthetic".into(),
            accept: false,
        }));
        job.try_send(vec![2]).unwrap();
        assert!(matches!(print(&ws, pane), Some(PrintJob::Waiting(_))));
    }
}

#[test]
fn cancellation_preserves_a_collected_job_but_disconnects_the_sink() {
    let (mut ws, commands) = workspace();
    let (pane, job) = open(&mut ws, &commands);
    job.try_send(vec![3]).unwrap();
    ws.tab_mut(pane).unwrap().stage = Stage::Authenticating;
    ws.cancel_rdp_login(pane);
    disconnected(&job);
    assert!(matches!(
        print(&ws, pane),
        Some(PrintJob::Ready(bytes)) if bytes == &[3]
    ));
}

#[test]
fn cancellation_preserves_an_in_progress_delivery() {
    let (mut ws, commands) = workspace();
    let (pane, _job) = open(&mut ws, &commands);
    let queue = BlockingQueue::new();
    let (started_tx, started_rx) = sync_channel(1);
    let (done_tx, done_rx) = sync_channel(1);
    struct Wrapper(Arc<BlockingQueue>, SyncSender<()>, SyncSender<()>);
    impl PrintQueue for Wrapper {
        fn info(&self) -> QueueInfo {
            self.0.info()
        }
        fn synthetic(&self) -> bool {
            true
        }
        fn probe(&self) -> Result<QueueInfo, QueueRefusal> {
            Ok(self.0.info())
        }
        fn submit(&self, job: &[u8], cancel: &Cancel) -> Receipt {
            let _ = self.1.send(());
            let receipt = self.0.submit(job, cancel);
            let _ = self.2.send(());
            receipt
        }
        fn status(&self, job: JobId) -> Option<JobEvent> {
            self.0.status(job)
        }
        fn cancel(&self, job: JobId) -> CancelEvent {
            self.0.cancel(job)
        }
    }
    let wrapper = Arc::new(Wrapper(queue.clone(), started_tx, done_tx));
    let delivery = crate::print::Delivery::start(wrapper, vec![4]).unwrap();
    started_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("real worker is waiting");
    let Content::Desktop(view) = &mut ws.tab_mut(pane).unwrap().content else {
        panic!("expected a desktop pane");
    };
    view.print = Some(PrintJob::Delivery(delivery));
    ws.tab_mut(pane).unwrap().stage = Stage::Authenticating;
    ws.cancel_rdp_login(pane);
    let Content::Desktop(view) = &ws.tab(pane).unwrap().content else {
        panic!("expected a desktop pane");
    };
    assert!(matches!(view.print, Some(PrintJob::Delivery(_))));
    assert_eq!(queue.submitted.load(Ordering::Relaxed), 1);
    drop(ws);
    done_rx
        .recv_timeout(std::time::Duration::from_secs(2))
        .expect("waiting worker was released");
}

#[test]
fn a_delivery_result_blocks_reconnect_until_it_is_dismissed() {
    let (mut ws, commands) = workspace();
    let (pane, _job) = open(&mut ws, &commands);
    let delivery = crate::print::Delivery::start(AcceptedQueue::new(), vec![4]).unwrap();
    let Content::Desktop(view) = &mut ws.tab_mut(pane).unwrap().content else {
        panic!("expected a desktop pane");
    };
    view.print = Some(PrintJob::Delivery(delivery));
    ws.event(Event::State {
        pane,
        stage: Stage::Failed,
        message: String::new(),
    });
    ws.set_active(Some(pane));
    ws.reconnect_rdp(pane);
    assert_eq!(ws.active, Some(pane));
    assert!(
        ws.tab(pane).is_some(),
        "reconnect replaced a pane holding a result"
    );
    assert!(matches!(print(&ws, pane), Some(PrintJob::Delivery(_))));
}

#[test]
fn a_dead_session_marks_a_waiting_receiver_as_lost_but_keeps_it_local() {
    let (mut ws, commands) = workspace();
    let (pane, job) = open(&mut ws, &commands);
    ws.event(Event::State {
        pane,
        stage: Stage::Failed,
        message: "link lost".into(),
    });
    let Content::Desktop(view) = &ws.tab(pane).unwrap().content else {
        panic!("expected a desktop pane");
    };
    assert!(view.print_session_ended);
    assert!(matches!(view.print, Some(PrintJob::Waiting(_))));
    // The sender still belongs to the test; the UI will report the lost link
    // only after the real sink disconnects.
    job.try_send(vec![5]).unwrap();
}

#[test]
fn reconnect_after_a_cancelled_print_login_has_no_printer_grant() {
    let (mut ws, commands) = workspace();
    let (pane, job) = open(&mut ws, &commands);
    ws.tab_mut(pane).unwrap().stage = Stage::Authenticating;
    ws.cancel_rdp_login(pane);
    disconnected(&job);
    assert!(matches!(
        commands.recv(),
        Delivery::Close { pane: p, .. } if p == pane
    ));
    ws.set_active(Some(pane));
    ws.reconnect_rdp(pane);
    let fresh = ws.active.expect("replacement pane");
    assert_ne!(fresh, pane);
    assert!(print(&ws, fresh).is_none());
    loop {
        if let Delivery::Command(Command::ConnectChecked { pane: id, .. }) = commands.recv() {
            assert_eq!(id, fresh);
            assert_eq!(
                ws.tab(id).unwrap().stage,
                Stage::Connecting,
                "a retry starts a normal login without a print grant"
            );
            break;
        }
    }
}

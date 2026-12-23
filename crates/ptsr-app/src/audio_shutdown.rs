//! The mailbox and controller release queued audio grants on shutdown.
use super::*;
use ptsr_model::command_queue::SubmitError::{Busy, Disconnected};
use ptsr_model::rdp::audio::{State::*, once, select};
use std::task::{Context, Wake, Waker};

// Snapshot synchronously inside halt.send_replace, not when a worker next runs.
struct AtHalt<F>(F);
impl<F: Fn() + Send + Sync> Wake for AtHalt<F> {
    fn wake(self: Arc<Self>) {
        (self.0)();
    }
}

#[test]
fn priority_shutdown_releases_queued_audio() {
    check(true);
}

#[test]
fn event_receiver_gone_releases_queued_audio() {
    check(false);
}

fn check(shutdown: bool) {
    let target = ProfileMeta {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        tags: vec![],
        id: "queued".into(),
        name: "Synthetic".into(),
        folder: String::new(),
        protocol: Protocol::Rdp,
        host: "fixture.invalid".into(),
        port: 3389,
        username: String::new(),
        has_password: false,
    };
    let (tx, commands) = command_queue::channel(2);
    let (events, rx) = mpsc::sync_channel(1);
    tx.send(Command::ListRdpPins).unwrap();
    let pending = select(2, target, (80, 24), true, true).unwrap();
    tx.send(pending.command).unwrap();
    assert_eq!(tx.send(Command::ListRdpPins), Err(Busy));
    if shutdown {
        tx.shutdown();
    } else {
        drop(rx);
    }
    let output = pending.output.unwrap();
    let input = pending.input.unwrap();
    assert_eq!((output.state(), input.state()), (Waiting, Waiting));

    let rt = Builder::new_current_thread().enable_time().build().unwrap();
    let (halt, mut stop) = watch::channel(false);
    let mut observer = stop.clone();
    let (active, permit) = once();
    permit.streaming();
    let activity = permit.begin().unwrap();
    let (done, finished) = mpsc::channel();
    let task = rt.spawn(async move {
        stop.changed().await.unwrap();
        assert!(*stop.borrow());
        drop(permit);
        done.send(activity).unwrap();
    });
    let route = Route {
        ssh: false,
        graphical: true,
        stops: Arc::default(),
        tx: aq::channel(1).0,
        halt,
        ready: Arc::default(),
        gate: Arc::default(),
        task,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut app = Controller {
        importer: Default::default(),
        panes: HashMap::from([(1, route)]),
        ids: OpeningIds::new(false),
        bus: Bus(events),
        store: Arc::new(Mutex::new(Store::open(dir.path()).unwrap())),
        forwards: None,
        layout: None,
        rdp_setup: RdpSetup {
            playback: Arc::new(|_, _| panic!("unexpected playback")),
            grant: None,
            audio: None,
        },
    };
    let active = Arc::new(active);
    let live = active.clone();
    let (send, snapshot) = mpsc::channel();
    let waker = Waker::from(Arc::new(AtHalt(move || {
        let late = tx.send(Command::ListRdpPins);
        send.send((output.state(), input.state(), live.state(), late))
            .unwrap();
    })));
    let mut changed = std::pin::pin!(observer.changed());
    assert!(
        changed
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending()
    );
    drive_loop(rt, commands, &mut app).unwrap();
    assert_eq!(
        snapshot.try_recv().unwrap(),
        (Finished, Finished, Streaming, Err(Disconnected))
    );
    let activity = finished.try_recv().unwrap();
    assert_eq!(active.state(), Stopping);
    drop(activity);
    assert_eq!(active.state(), Finished);
}

#[test]
fn controller_admission_without_backend_fails_permits() {
    let target = ProfileMeta {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        tags: vec![],
        id: "queued".into(),
        name: "Synthetic".into(),
        folder: String::new(),
        protocol: Protocol::Rdp,
        host: "fixture.invalid".into(),
        port: 3389,
        username: String::new(),
        has_password: false,
    };
    let selection = select(7, target, (80, 24), true, false).unwrap();
    let output = selection.output.unwrap();
    assert!(
        crate::system_audio::admit(selection.command, None)
            .err()
            .is_some()
    );
    assert_eq!(output.state(), Failed);
}

#[test]
fn controller_dispatch_without_adapter_emits_failed_state() {
    let target = ProfileMeta {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        tags: vec![],
        id: "dispatched".into(),
        name: "Synthetic".into(),
        folder: String::new(),
        protocol: Protocol::Rdp,
        host: "fixture.invalid".into(),
        port: 3389,
        username: String::new(),
        has_password: false,
    };
    let selection = select(9, target, (80, 24), true, true).unwrap();
    let output = selection.output.unwrap();
    let input = selection.input.unwrap();
    let (events, rx) = mpsc::sync_channel(1);
    let dir = tempfile::tempdir().unwrap();
    let mut app = Controller {
        importer: Default::default(),
        panes: HashMap::new(),
        ids: OpeningIds::new(false),
        bus: Bus(events),
        store: Arc::new(Mutex::new(Store::open(dir.path()).unwrap())),
        forwards: None,
        layout: None,
        rdp_setup: RdpSetup {
            playback: Arc::new(|_, _| None),
            grant: None,
            audio: None,
        },
    };
    let rt = Builder::new_current_thread().enable_time().build().unwrap();
    app.command(&rt, selection.command).unwrap();
    let event = rx.try_recv().unwrap();
    assert!(matches!(
        event,
        Event::State {
            pane: 9,
            stage: Stage::Failed,
            ..
        }
    ));
    assert_eq!((output.state(), input.state()), (Failed, Failed));
    assert!(app.panes.is_empty());
    rt.shutdown_timeout(Duration::from_millis(10));
}

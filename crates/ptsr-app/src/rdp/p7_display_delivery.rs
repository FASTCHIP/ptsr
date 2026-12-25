//! No socket: stop each real retry at admission and inspect the worker's inbox.
use super::*;
use crate::{Bus, Controller, OpeningIds, RdpSetup};
use ptsr_model::command_queue::{self, CommandReceiver, CommandSender, Delivery};
use ptsr_model::rdp::{Button, Input};
use ptsr_model::{Command, PasswordChange, ProfileDraft};
use std::sync::atomic::Ordering;
use tokio::sync::oneshot;

pub(crate) struct Attempt {
    start: Option<oneshot::Sender<()>>,
    finish: oneshot::Sender<End>,
    inbox: Arc<Mutex<mpsc::Receiver<Op>>>,
}

pub(super) async fn attempt(
    probe: &mpsc::UnboundedSender<Attempt>,
    lane: &Lane,
    inbox: Arc<Mutex<mpsc::Receiver<Op>>>,
    policy: &mut Policy,
    stops: &Stops,
) -> Result<End> {
    let (start, go) = oneshot::channel();
    let (finish, end) = oneshot::channel();
    let attempt = Attempt {
        start: Some(start),
        finish,
        inbox,
    };
    assert!(probe.send(attempt).is_ok());
    go.await?;
    let _screen = show(lane, policy, stops, None).await?;
    Ok(end.await?)
}

fn send(tx: &CommandSender, x: u16, width: u16, height: u16) {
    for down in [true, false] {
        tx.send(Command::RdpInput {
            pane: 1,
            events: vec![Input::Button {
                which: Button::Left,
                down,
                x,
                y: 768,
            }],
        })
        .unwrap();
    }
    tx.send(Command::RdpResize {
        pane: 1,
        width,
        height,
    })
    .unwrap();
}

fn take(rx: &CommandReceiver) -> Command {
    let Delivery::Command(c) = rx.recv() else {
        panic!()
    };
    c
}

fn received(attempt: &Attempt) -> Vec<(u16, u16, u16)> {
    let mut ops = attempt.inbox.lock().unwrap();
    let mut result = vec![];
    while let Ok(op) = ops.try_recv() {
        match op {
            Op::Rdp((_, batch)) => {
                for event in batch.events {
                    let Input::Button {
                        which: Button::Left,
                        down,
                        x,
                        y,
                    } = event
                    else {
                        panic!()
                    };
                    result.push((u16::from(down), x, y));
                }
            }
            Op::RdpResize { width, height, .. } => result.push((2, width, height)),
            Op::RdpLayout((_, selection)) => {
                let layout = selection.target();
                result.push((
                    3,
                    layout.len() as u16,
                    layout.primary().map_or(0, |panel| u16::from(panel.id)),
                ));
            }
            _ => panic!(),
        }
    }
    result
}

fn exercise(before: bool) {
    let exe = std::env::current_exe().unwrap();
    let home = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
    let mut book = Store::open(home.path()).unwrap();
    let draft = ProfileDraft {
        id: None,
        name: "Display".into(),
        folder: "Synthetic".into(),
        icon: None,
        gateway: None,
        tags: vec![],
        protocol: Protocol::Rdp,
        host: "127.0.0.1".into(),
        port: 3389,
        username: "qa".into(),
        resolution: Default::default(),
        rdp_options: Default::default(),
    };
    let profile = book.save_profile(draft, PasswordChange::Clear).unwrap();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_time()
        .build()
        .unwrap();
    let (tx, rx) = command_queue::channel(8);
    tx.send(Command::ConnectChecked {
        pane: 1,
        target: profile,
        cols: 80,
        rows: 24,
    })
    .unwrap();
    let (events, ui) = std::sync::mpsc::sync_channel(32);
    let (probe, mut attempts) = mpsc::unbounded_channel();
    let dispatch = crate::Dispatch {
        runtime: &rt,
        commands: &rx,
        display_probe: Some(probe),
    };
    let mut app = Controller {
        importer: Default::default(),
        panes: Default::default(),
        ids: OpeningIds::new(false),
        bus: Bus(events),
        store: Arc::new(Mutex::new(book)),
        forwards: None,
        layout: None,
        rdp_setup: RdpSetup {
            playback: Arc::new(|_, _| None),
            grant: None,
            audio: None,
        },
    };
    app.dispatch(&dispatch, take(&rx)).unwrap();
    let screen = || loop {
        if let Event::RdpScreen { pane: 1, screen } =
            ui.recv_timeout(Duration::from_secs(8)).unwrap()
        {
            break screen;
        }
    };
    let mut next = || {
        rt.block_on(async {
            timeout(Duration::from_secs(8), attempts.recv())
                .await
                .unwrap()
                .unwrap()
        })
    };
    let mut first = next();
    first.start.take().unwrap().send(()).unwrap();
    let _old = screen();
    let deliver = |app: &mut Controller| {
        for _ in 0..3 {
            app.dispatch(&dispatch, take(&rx)).unwrap();
        }
    };
    send(&tx, 1023, 888, 644);
    deliver(&mut app);
    assert_eq!(
        received(&first),
        [(1, 1023, 768), (0, 1023, 768), (2, 888, 644)]
    );
    send(&tx, 1023, 888, 644);
    assert!(first.finish.send(End::Lost(anyhow!("synthetic"))).is_ok());
    let mut second = next();
    assert!(!app.panes[&1].ready.load(Ordering::Acquire));
    if before {
        deliver(&mut app);
    }
    second.start.take().unwrap().send(()).unwrap();
    let _new = screen();
    if !before {
        deliver(&mut app);
    }
    send(&tx, 1024, 990, 720);
    deliver(&mut app);
    let fresh = [(1, 1024, 768), (0, 1024, 768), (2, 990, 720)];
    assert_eq!(received(&second), fresh);

    // One identical batch in the inner queue and one already dequeued.
    send(&tx, 1024, 990, 720);
    deliver(&mut app);
    send(&tx, 1024, 990, 720);
    let delayed = [(); 3].map(|_| take(&rx));
    tx.send(Command::StopRdpText { pane: 1 }).unwrap();
    tx.send(Command::StopRdpDrive { pane: 1 }).unwrap();
    assert!(second.finish.send(End::Lost(anyhow!("again"))).is_ok());
    let mut third = next();
    assert!(received(&third).is_empty());
    // Stops belong to the pane, not to the screen that issued them.
    for _ in 0..2 {
        app.dispatch(&dispatch, take(&rx)).unwrap();
    }
    third.start.take().unwrap().send(()).unwrap();
    let _latest = screen();
    let stops = &app.panes[&1].stops;
    assert!(stops.text.load(Ordering::Acquire));
    assert!(stops.drive.load(Ordering::Acquire));
    for command in delayed {
        app.dispatch(&dispatch, command).unwrap();
    }
    assert!(received(&third).is_empty());
    send(&tx, 1024, 990, 720);
    deliver(&mut app);
    assert_eq!(received(&third), fresh);
    // A layout command from the screen-bound queue reaches the worker as a
    // complete topology, not as a single rectangle.
    let layout = ptsr_model::rdp::display::Layout::from_plan(
        ptsr_model::rdp::display::Plan::new(
            ptsr_model::rdp::display::Grid::Quad,
            3,
            ptsr_model::rdp::display::Scale::ALL,
        )
        .unwrap(),
    );
    tx.send(Command::RdpLayout { pane: 1, layout }).unwrap();
    app.dispatch(&dispatch, take(&rx)).unwrap();
    assert_eq!(received(&third), [(3, 4, 4)]);
    if before {
        // An actual inner overflow must still halt this route.
        for n in 0..=32 {
            tx.send(Command::RdpResize {
                pane: 1,
                width: 990,
                height: 720,
            })
            .unwrap();
            assert_eq!(app.dispatch(&dispatch, take(&rx)).is_err(), n == 32);
        }
        assert!(*app.panes[&1].halt.borrow());
    }
    assert!(third.finish.send(End::Closed).is_ok());
    rt.block_on(app.panes.remove(&1).unwrap().task).unwrap();
}

#[test]
fn after_discard_before_connected() {
    exercise(true);
}

#[test]
fn after_next_screen() {
    exercise(false);
}

#[cfg(windows)]
#[test]
fn d7_card_command_reaches_worker_but_disconnect_cannot_replay_or_downgrade() {
    use ptsr_model::rdp::card::{Grant, Slot};
    for login in [false, true] {
        let exe = std::env::current_exe().unwrap();
        let home = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
        let mut book = Store::open(home.path()).unwrap();
        let draft = ProfileDraft {
            id: None,
            name: "Display".into(),
            folder: "Synthetic".into(),
            icon: None,
            gateway: None,
            tags: vec![],
            protocol: Protocol::Rdp,
            host: "rdp.fixture.invalid".into(),
            port: 3389,
            username: "qa@fixture.invalid".into(),
            resolution: Default::default(),
            rdp_options: Default::default(),
        };
        let profile = book.save_profile(draft, PasswordChange::Clear).unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_time()
            .build()
            .unwrap();
        let (tx, rx) = command_queue::channel(8);
        let (control, grant) =
            Grant::once(login, (!login).then(|| Slot::new("A", 1).unwrap())).unwrap();
        assert_eq!(super::card::plan(Some(&grant), &profile).unwrap(), login);
        let mut fixed = profile.clone();
        fixed.rdp_options.nla = Nla::KerberosOnly { kdc_port: 88 };
        assert_eq!(super::card::plan(Some(&grant), &fixed).is_err(), login);
        tx.send(Command::ConnectWindowsCard {
            pane: 1,
            target: profile.clone(),
            cols: 80,
            rows: 24,
            grant,
        })
        .unwrap();
        let (events, ui) = std::sync::mpsc::sync_channel(32);
        let (probe, mut attempts) = mpsc::unbounded_channel();
        let dispatch = crate::Dispatch {
            runtime: &rt,
            commands: &rx,
            display_probe: Some(probe),
        };
        let mut app = Controller {
            importer: Default::default(),
            panes: Default::default(),
            ids: OpeningIds::new(false),
            bus: Bus(events),
            store: Arc::new(Mutex::new(book)),
            forwards: None,
            layout: None,
            rdp_setup: RdpSetup {
                playback: Arc::new(|_, _| None),
                grant: None,
                audio: None,
            },
        };
        app.dispatch(&dispatch, take(&rx)).unwrap();
        let screen = || loop {
            if let Event::RdpScreen { pane: 1, screen } =
                ui.recv_timeout(Duration::from_secs(8)).unwrap()
            {
                break screen;
            }
        };
        let mut next = || {
            rt.block_on(async {
                timeout(Duration::from_secs(8), attempts.recv())
                    .await
                    .unwrap()
                    .unwrap()
            })
        };
        let mut first = next();
        first.start.take().unwrap().send(()).unwrap();
        let _old = screen();
        let route = &app.panes[&1];
        assert!(
            route.stops.drive.load(Ordering::Acquire)
                && route.stops.text.load(Ordering::Acquire)
                && route.stops.printer.load(Ordering::Acquire)
        );
        assert!(control.state() == ptsr_model::rdp::card::State::Requested);
        assert!(first.finish.send(End::Lost(anyhow!("synthetic"))).is_ok());
        let owner = app.panes.remove(&1).unwrap();
        let task = owner.task;
        rt.block_on(async {
            timeout(Duration::from_secs(8), task)
                .await
                .unwrap()
                .unwrap()
        });
        assert!(attempts.try_recv().is_err());
        assert!(ui.try_iter().any(|e| matches!(
            e,
            Event::State {
                stage: Stage::Failed,
                ..
            }
        )));
        assert!(control.state() == ptsr_model::rdp::card::State::Closed);
        assert!(
            app.store
                .lock()
                .unwrap()
                .snapshot()
                .profiles
                .contains(&profile)
        );
    }
}

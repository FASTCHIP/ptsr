use super::*;
use crate::rdp::Input;

fn open(pane: PaneId) -> Command {
    Command::OpenLocal {
        pane,
        cols: 80,
        rows: 24,
    }
}

fn key(pane: PaneId, down: bool) -> Command {
    Command::RdpInput {
        pane,
        events: vec![Input::Key {
            code: 0x1e,
            extended: false,
            down,
        }],
    }
}

// Fail immediately instead of blocking if a regression loses a delivery.
fn next(rx: &CommandReceiver) -> Option<Delivery> {
    rx.0.queue.lock().unwrap().take()
}

#[test]
fn full_graphical_queue_cancels_only_its_pane_and_preserves_survivor_fifo() {
    let (tx, rx) = channel(3);
    for pane in [1, 2] {
        tx.send(open(pane)).unwrap();
        assert!(
            matches!(next(&rx), Some(Delivery::Command(Command::OpenLocal { pane: p, .. })) if p == pane)
        );
    }
    tx.send(key(2, true)).unwrap();
    tx.send(key(1, true)).unwrap();
    tx.send(key(2, false)).unwrap();
    assert_eq!(tx.send(open(3)), Err(SubmitError::Busy));
    assert_eq!(tx.send(key(1, false)), Err(SubmitError::RdpCancelled(1)));
    tx.send(Command::Close(1)).unwrap(); // cannot mask or duplicate the overflow
    assert_eq!(tx.send(key(1, false)), Err(SubmitError::PaneClosed));
    assert!(matches!(
        next(&rx),
        Some(Delivery::Close {
            pane: 1,
            input_rejected: true
        })
    ));
    for expected in [true, false] {
        assert!(
            matches!(next(&rx), Some(Delivery::Command(Command::RdpInput { pane: 2, events })) if matches!(events.as_slice(), [Input::Key { down, .. }] if *down == expected))
        );
    }
    assert!(next(&rx).is_none());
    rx.retire(1);
    assert_eq!(tx.send(key(1, false)), Err(SubmitError::PaneClosed));
}

#[test]
fn close_reservation_survives_full_fifo_and_close_before_open() {
    let (tx, rx) = channel(2);
    for pane in [1, 2] {
        tx.send(open(pane)).unwrap();
        next(&rx).unwrap();
    }
    tx.send(Command::AddFolder("fixture".into())).unwrap();
    tx.send(open(3)).unwrap();
    for _ in 0..4 {
        tx.send(Command::Close(1)).unwrap();
        tx.send(Command::Close(2)).unwrap();
        assert_eq!(tx.send(open(4)), Err(SubmitError::Busy));
    }
    tx.send(Command::Close(3)).unwrap();
    for pane in [1, 2] {
        assert!(
            matches!(next(&rx), Some(Delivery::Close { pane: p, input_rejected: false }) if p == pane)
        );
    }
    assert!(matches!(
        next(&rx),
        Some(Delivery::Command(Command::AddFolder(_)))
    ));
    assert!(next(&rx).is_none());
}

#[test]
fn packet_limits_are_checked_before_enqueue() {
    let (tx, rx) = channel(1);
    tx.send(open(1)).unwrap();
    next(&rx).unwrap();
    let event = Input::Key {
        code: 0x1e,
        extended: false,
        down: true,
    };
    let mut events = Vec::with_capacity(MAX_RDP_INPUT * 2);
    events.resize(MAX_RDP_INPUT, event);
    tx.send(Command::RdpInput { pane: 1, events }).unwrap();
    assert!(
        matches!(next(&rx), Some(Delivery::Command(Command::RdpInput { events, .. })) if events.len() == MAX_RDP_INPUT && events.capacity() == MAX_RDP_INPUT)
    );
    assert_eq!(
        tx.send(Command::RdpInput {
            pane: 1,
            events: vec![event; MAX_RDP_INPUT + 1]
        }),
        Err(SubmitError::RdpCancelled(1))
    );
    assert!(matches!(
        next(&rx),
        Some(Delivery::Close {
            pane: 1,
            input_rejected: true
        })
    ));
    assert_eq!(
        tx.send(Command::Input {
            pane: 2,
            bytes: vec![0; MAX_TERMINAL_INPUT + 1]
        }),
        Err(SubmitError::InvalidInput)
    );
    assert!(next(&rx).is_none());
}

#[test]
fn interactive_open_and_replies_are_isolated_bounded_and_redacted() {
    use crate::{Event, ProfileMeta, Protocol, SecretText};
    let (tx, rx) = channel(3);
    let open = |pane| Command::ConnectInteractive {
        pane,
        cols: 80,
        rows: 24,
        target: ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: "local".into(),
            name: "Fixture".into(),
            folder: String::new(),
            protocol: Protocol::Ssh,
            host: "localhost".into(),
            port: 22,
            username: "local".into(),
            has_password: true,
            tags: Vec::new(),
        },
    };
    let answer = |pane, n: usize| Command::AnswerInteractive {
        pane,
        round: 7,
        answers: (0..n)
            .map(|_| SecretText::new("test-only".into()))
            .collect(),
    };
    assert_eq!(format!("{:?}", answer(1, 1)), "AnswerInteractive");
    assert_eq!(
        format!(
            "{:?}",
            Event::Interactive {
                pane: 1,
                round: 7,
                title: "server data".into(),
                instructions: "untrusted".into(),
                fields: vec!["test-only".into()]
            }
        ),
        "Interactive"
    );
    tx.send(open(1)).unwrap();
    tx.send(Command::Close(1)).unwrap();
    assert!(next(&rx).is_none());
    for id in [2, 3] {
        tx.send(open(id)).unwrap();
        assert!(
            matches!(next(&rx),Some(Delivery::Command(Command::ConnectInteractive {pane,..})) if pane==id)
        );
    }
    assert_eq!(tx.send(answer(1, 1)), Err(SubmitError::PaneClosed));
    assert_eq!(tx.send(answer(2, 9)), Err(SubmitError::InvalidInput));
    assert_eq!(
        tx.send(Command::AnswerInteractive {
            pane: 2,
            round: 7,
            answers: vec![SecretText::new("x".repeat(4097))]
        }),
        Err(SubmitError::InvalidInput)
    );
    tx.send(answer(2, 1)).unwrap();
    tx.send(answer(3, 0)).unwrap();
    tx.send(Command::Close(2)).unwrap();
    assert!(matches!(
        next(&rx),
        Some(Delivery::Close {
            pane: 2,
            input_rejected: false
        })
    ));
    assert!(
        matches!(next(&rx),Some(Delivery::Command(Command::AnswerInteractive{pane:3,round:7,answers})) if answers.is_empty())
    );
    assert!(next(&rx).is_none());
}

#[test]
fn shutdown_skips_pending_work_and_disconnect_is_not_busy() {
    let (tx, rx) = channel(1);
    tx.send(open(1)).unwrap();
    next(&rx).unwrap();
    tx.send(open(2)).unwrap();
    tx.send(Command::Close(1)).unwrap();
    assert_eq!(tx.send(open(3)), Err(SubmitError::Busy));
    tx.shutdown();
    assert!(matches!(rx.recv(), Delivery::Shutdown));
    assert_eq!(tx.send(open(4)), Err(SubmitError::Disconnected));
    let (tx, rx) = channel(1);
    drop(rx);
    assert_eq!(tx.send(open(1)), Err(SubmitError::Disconnected));
    let (tx, rx) = channel(1);
    tx.send(open(1)).unwrap();
    drop(tx);
    assert!(matches!(rx.recv(), Delivery::Shutdown));
}

#[test]
fn a_resize_request_stays_addressed_to_its_own_pane() {
    let (tx, rx) = channel(3);
    tx.send(open(1)).unwrap();
    tx.send(open(2)).unwrap();
    tx.send(Command::RdpResize {
        pane: 2,
        width: 1024,
        height: 768,
    })
    .unwrap();
    assert!(matches!(
        next(&rx),
        Some(Delivery::Command(Command::OpenLocal { pane: 1, .. }))
    ));
    assert!(matches!(
        next(&rx),
        Some(Delivery::Command(Command::OpenLocal { pane: 2, .. }))
    ));
    match next(&rx) {
        Some(Delivery::Command(Command::RdpResize {
            pane,
            width,
            height,
        })) => assert_eq!((pane, width, height), (2, 1024, 768)),
        _ => panic!("expected the resize request for pane 2"),
    }
    assert_eq!(
        format!(
            "{:?}",
            Command::RdpResize {
                pane: 2,
                width: 800,
                height: 600,
            }
        ),
        "RdpResize"
    );
}

#[test]
fn number_of_reserved_close_slots_is_bounded_even_if_consumer_never_retires() {
    let (tx, rx) = channel(1);
    for pane in 1..=(MAX_PANES + 1) as PaneId {
        tx.send(open(pane)).unwrap();
        next(&rx).unwrap();
    }
    assert_eq!(tx.send(open(100)), Err(SubmitError::Busy));
    for pane in 100..200 {
        tx.send(Command::Close(pane)).unwrap();
    }
    assert!(next(&rx).is_none());
    rx.retire(1);
    tx.send(open(100)).unwrap();
}

#[test]
fn a_graphical_command_keeps_the_screen_generation_it_was_formed_for() {
    use crate::rdp::Screen;
    let (tx, rx) = channel(4);
    tx.send(open(1)).unwrap();
    next(&rx).unwrap();
    let gate = rx.register_display(1);
    let old = Screen::default();
    let new = Screen::default();
    gate.activate(old.id());
    // Bound to the screen that was attached when the window sent it.
    tx.send(key(1, true)).unwrap();
    let (delivery, bound) = rx.0.queue.lock().unwrap().take_bound().unwrap();
    assert!(matches!(
        delivery,
        Delivery::Command(Command::RdpInput { .. })
    ));
    assert!(bound == Some(old.id()));
    // A disconnect drops new input immediately and counts it; nothing is queued.
    gate.disconnect();
    tx.send(key(1, false)).unwrap();
    assert_eq!(gate.take_dropped(), 1);
    assert!(rx.0.queue.lock().unwrap().take_bound().is_none());
    // The delayed command from the old generation is not admissible to the
    // replacement login, whose screen has a different identity.
    gate.activate(new.id());
    let admitted_old = gate.admit(&bound.unwrap(), || "old");
    assert!(admitted_old.is_none());
    tx.send(key(1, true)).unwrap();
    let (delivery, bound) = rx.0.queue.lock().unwrap().take_bound().unwrap();
    assert!(matches!(
        delivery,
        Delivery::Command(Command::RdpInput { .. })
    ));
    assert!(bound == Some(new.id()));
    assert_eq!(gate.admit(&bound.unwrap(), || "new"), Some("new"));
    // An unregistered pane still behaves as before (terminal fixtures).
    tx.send(open(2)).unwrap();
    next(&rx).unwrap();
    tx.send(key(2, true)).unwrap();
    let (delivery, bound) = rx.0.queue.lock().unwrap().take_bound().unwrap();
    assert!(matches!(
        delivery,
        Delivery::Command(Command::RdpInput { .. })
    ));
    assert!(bound.is_none());
}

#[test]
fn window_attached_screen_must_match_the_current_gate_generation() {
    use crate::rdp::Screen;
    let (tx, rx) = channel(4);
    tx.send(open(1)).unwrap();
    next(&rx).unwrap();
    let gate = rx.register_display(1);
    let old = Screen::default();
    let new = Screen::default();
    gate.activate(old.id());
    // Window and route agree on the old screen: the command is bound to it.
    tx.send_attached(key(1, true), Some(old.id())).unwrap();
    let (_, bound) = rx.0.queue.lock().unwrap().take_bound().unwrap();
    assert!(bound == Some(old.id()));
    // The route reconnected, but the window still presents the old screen:
    // its command is refused now and counted, never bound to the new login.
    gate.activate(new.id());
    tx.send_attached(key(1, false), Some(old.id())).unwrap();
    assert_eq!(gate.take_dropped(), 1);
    assert!(rx.0.queue.lock().unwrap().take_bound().is_none());
    // A window with no attached screen is refused by a live gate too.
    tx.send_attached(key(1, true), None).unwrap();
    assert_eq!(gate.take_dropped(), 1);
    assert!(rx.0.queue.lock().unwrap().take_bound().is_none());
    // Once the window has the new screen its input is admitted to that one.
    tx.send_attached(key(1, true), Some(new.id())).unwrap();
    let (_, bound) = rx.0.queue.lock().unwrap().take_bound().unwrap();
    assert!(bound == Some(new.id()));
}

#[test]
fn a_full_mailbox_reclaims_commands_bound_to_the_retired_screen() {
    use crate::rdp::Screen;
    let (tx, rx) = channel(1);
    tx.send(open(1)).unwrap();
    next(&rx).unwrap();
    let gate = rx.register_display(1);
    let old = Screen::default();
    let new = Screen::default();
    gate.activate(old.id());
    tx.send(key(1, true)).unwrap();
    // Queue is full with an old-generation command. Activating the new screen
    // makes it stale; the next send must reclaim it instead of reporting Busy.
    gate.activate(new.id());
    tx.send(key(1, false)).unwrap();
    assert_eq!(gate.take_dropped(), 1);
    let (delivery, bound) = rx.0.queue.lock().unwrap().take_bound().unwrap();
    assert!(matches!(
        delivery,
        Delivery::Command(Command::RdpInput { .. })
    ));
    assert!(bound == Some(new.id()));
    assert!(rx.0.queue.lock().unwrap().take_bound().is_none());
}

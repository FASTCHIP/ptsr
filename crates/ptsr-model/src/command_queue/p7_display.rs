use super::*;
use crate::rdp::{Input, Screen};

fn bind(tx: &CommandSender, rx: &CommandReceiver, pane: PaneId, screen: &Screen) -> DisplayGate {
    tx.send(Command::Connect {
        pane,
        profile: "synthetic".into(),
        cols: 80,
        rows: 24,
    })
    .unwrap();
    assert!(matches!(
        rx.recv(),
        Delivery::Command(Command::Connect { .. })
    ));
    let gate = rx.register_display(pane);
    gate.activate(screen.id());
    gate
}

fn packet(pane: PaneId, screen: &Screen) -> Command {
    Command::RdpDisplay {
        pane,
        screen: screen.id(),
        action: DisplayAction::Input(vec![Input::Move { x: 1024, y: 768 }]),
    }
}

#[test]
fn stale_capacity_is_reclaimed_without_cancelling_fresh_input_or_neighbor() {
    let (tx, rx) = channel(2);
    let [old, new, neighbor] = std::array::from_fn(|_| Screen::default());
    let gate = bind(&tx, &rx, 1, &old);
    let _neighbor = bind(&tx, &rx, 2, &neighbor);
    tx.send(packet(1, &old)).unwrap();
    tx.send(packet(2, &neighbor)).unwrap();
    gate.disconnect();
    tx.send(Command::RdpInput {
        pane: 1,
        events: vec![Input::Move { x: 0, y: 0 }],
    })
    .unwrap();
    assert_eq!(gate.take_dropped(), 1);
    gate.activate(new.id());
    tx.send(packet(1, &new)).unwrap();
    assert_eq!(tx.send(packet(1, &old)), Err(SubmitError::PaneClosed));
    assert_eq!(tx.send(packet(1, &neighbor)), Err(SubmitError::PaneClosed));
    for (id, expected) in [(2, neighbor), (1, new)] {
        assert!(matches!(
            rx.recv(),
            Delivery::Command(Command::RdpDisplay { pane, screen, .. })
                if pane == id && screen == expected.id()
        ));
    }
}

#[test]
fn live_overflow_and_close_still_preempt_fifo() {
    for reject in [true, false] {
        let (tx, rx) = channel(2);
        let screen = Screen::default();
        let _gate = bind(&tx, &rx, 1, &screen);
        tx.send(Command::ListRdpPins).unwrap();
        tx.send(packet(1, &screen)).unwrap();
        if reject {
            assert_eq!(
                tx.send(packet(1, &screen)),
                Err(SubmitError::RdpCancelled(1))
            );
        }
        tx.send(Command::Close(1)).unwrap();
        assert_eq!(tx.send(packet(1, &screen)), Err(SubmitError::PaneClosed));
        assert!(matches!(
            rx.recv(),
            Delivery::Close { pane: 1, input_rejected } if input_rejected == reject
        ));
        assert!(matches!(rx.recv(), Delivery::Command(Command::ListRdpPins)));
        assert!(rx.0.queue.lock().unwrap().fifo.is_empty());
    }
}

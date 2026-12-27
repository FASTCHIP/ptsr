//! Independent, inert recipient. Disconnection observes actual backend drop,
//! not just a change to the grant visible in the tab.
use super::*;
use ptsr_model::rdp::card::Control;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

struct Waiting {
    events: Sender<&'static str>,
    stop: Arc<AtomicBool>,
    cancel_at: &'static str,
    current: bool,
}
impl Backend for Waiting {
    fn current(&self) -> bool {
        self.current
    }
    fn request(&mut self, _: Request, call: Call) -> Option<Frames> {
        assert!(matches!(call, Call::EstablishContextCall(_)));
        self.events.send("request").unwrap();
        self.current = self.cancel_at != "replacement";
        if self.cancel_at == "request" {
            self.stop.store(true, Ordering::Release);
        }
        Some(vec![])
    }
    fn poll(&mut self) -> Option<Frames> {
        self.events.send("poll").unwrap();
        if self.cancel_at == "poll" {
            self.stop.store(true, Ordering::Release);
        }
        Some(vec![])
    }
}

fn attempt(cancel_at: &'static str) -> (Bridge, Control, Receiver<&'static str>) {
    let (control, grant) = Grant::once(false, Slot::new("Synthetic", 7)).unwrap();
    let (events, rx) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let backend = Waiting {
        events,
        stop: stop.clone(),
        cancel_at,
        current: true,
    };
    let mut bridge = Bridge::new(grant, stop, Box::new(backend));
    assert!(bridge.announce());
    bridge.confirm(true);
    (bridge, control, rx)
}

fn establish() -> [u8; 56] {
    let mut body = [0; 56];
    body[..12].copy_from_slice(&[0, 2, 0, 0, 24, 0, 0, 0, 20, 0, 9, 0]);
    body[32..41].copy_from_slice(&[1, 16, 8, 0, 204, 204, 204, 204, 8]);
    body
}

#[test]
fn d7_replacement_during_deferred_request_retires_recipient() {
    let (mut bridge, control, rx) = attempt("replacement");
    let replies = bridge.receive(11, &establish());
    assert_eq!(rx.try_recv(), Ok("request"));
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    assert!(control.state() == State::Removed);
    assert_eq!(word(&replies[0], 12), Some(STATUS_INVALID_HANDLE));
    assert!(bridge.poll().is_empty());

    let (mut next, control, rx) = attempt("never");
    assert!(next.receive(11, &establish()).is_empty());
    assert_eq!(rx.try_recv(), Ok("request"));
    assert!(next.poll().is_empty());
    assert_eq!(rx.try_recv(), Ok("poll"));
    assert!(control.state() == State::Accepted);
}

#[test]
fn d7_cancel_during_empty_backend_result_releases_recipient() {
    for phase in ["request", "poll"] {
        let (mut bridge, control, rx) = attempt(phase);
        let replies = bridge.receive(11, &establish());
        assert_eq!(rx.try_recv(), Ok("request"));
        if phase == "poll" {
            assert!(replies.is_empty() && control.state() == State::Accepted);
            assert!(bridge.poll().is_empty());
            assert_eq!(rx.try_recv(), Ok("poll"));
        }
        assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected), "{phase}");
        assert!(control.state() != State::Accepted);
        assert!(!bridge.announce());
    }
}

#[test]
fn d7_tab_close_releases_on_next_request_without_waiting_for_poll() {
    let (mut bridge, control, rx) = attempt("never");
    assert!(bridge.receive(11, &establish()).is_empty());
    assert_eq!(rx.try_recv(), Ok("request"));
    drop(control);
    let denied = bridge.receive(12, &establish());
    assert_eq!(word(&denied[0], 12), Some(STATUS_INVALID_HANDLE));
    assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
    assert!(bridge.poll().is_empty());
    let (mut next, _control, next_rx) = attempt("never");
    assert!(next.receive(11, &establish()).is_empty());
    assert_eq!(next_rx.try_recv(), Ok("request"));
    assert!(!bridge.announce());
}

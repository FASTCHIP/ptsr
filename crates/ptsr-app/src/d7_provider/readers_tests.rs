//! No OS queries in this suite: the only launcher is a memory receiver.
use super::*;
use egui::accesskit::{Action, ActionRequest, NodeId, TreeId};
use std::sync::mpsc::{self, Receiver};

const CHECK: &str = "Check local readers";
const CANCEL: &str = "Cancel reader check";
const AGAIN: &str = "Check again";

fn click(target_node: NodeId) -> egui::Event {
    egui::Event::AccessKitActionRequest(ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node,
        data: None,
    })
}
fn node(out: &egui::FullOutput, name: &str) -> NodeId {
    out.platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes
        .iter()
        .find_map(|(id, n)| {
            (n.label() == Some(name) && n.supports_action(Action::Click) && !n.is_disabled())
                .then_some(*id)
        })
        .unwrap_or_else(|| panic!("button {name}"))
}
fn text(out: &egui::FullOutput, name: &str) -> bool {
    out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
        if t.galley.job.text.contains(name) && s.clip_rect.intersects(t.galley.rect.translate(t.pos.to_vec2()))))
}
fn profile(revision: u64) -> Target {
    Target::Profile {
        id: "local-test".into(),
        protocol: Protocol::Rdp,
        revision,
        form: 1,
    }
}
fn session(pane: u64, generation: u64) -> Target {
    Target::Session { pane, generation }
}
fn panel() -> (Panel, Receiver<Reply>) {
    let (tx, rx) = mpsc::channel();
    let launch = Box::new(move |reply| {
        tx.send(reply).unwrap();
        Ok(())
    });
    (
        Panel {
            launch: Some(launch),
            visible: None,
            drawn: false,
        },
        rx,
    )
}
#[derive(Default)]
struct Screen(egui::Context);
impl Screen {
    fn frame(&self, p: &mut Panel, target: Target, event: Option<NodeId>) -> egui::FullOutput {
        self.0.enable_accesskit();
        let input = egui::RawInput {
            events: event.into_iter().map(click).collect(),
            ..Default::default()
        };
        self.0.run_ui(input, |ui| {
            p.show(ui, Language::En, target.clone());
            p.end_pass();
        })
    }
    fn press(&self, p: &mut Panel, target: Target, name: &str) -> NodeId {
        let id = node(&self.frame(p, target.clone(), None), name);
        self.frame(p, target, Some(id));
        id
    }
}

#[test]
fn d7_local_inventory_does_not_offer_ordinary_certificate_login() {
    let (mut p, requests) = panel();
    let view = Screen::default();
    let out = view.frame(&mut p, profile(1), None);
    assert!(text(&out, "Standard certificate sign-in is unavailable"));
    assert!(text(&out, "Restricted Admin"));
    let nodes = &out.platform_output.accesskit_update.as_ref().unwrap().nodes;
    // egui also marks selectable text labels as clickable.
    let actions: Vec<_> = nodes
        .iter()
        .filter(|(_, n)| {
            n.role() != egui::accesskit::Role::Label && n.supports_action(Action::Click)
        })
        .map(|(_, n)| (n.role(), n.label()))
        .collect();
    assert_eq!(actions, [(egui::accesskit::Role::Button, Some(CHECK))]);
    assert!(requests.try_recv().is_err());
}

#[test]
fn no_implicit_scan_no_claim_about_login_or_signature() {
    let (mut p, requests) = panel();
    let view = Screen::default();
    for (target, reason) in [
        (profile(1), "Checking does not connect to the server"),
        (session(7, 0), "No card is redirected"),
    ] {
        let shown = view.frame(&mut p, target.clone(), None);
        assert!(text(&shown, reason));
        assert!(requests.try_recv().is_err());
        view.press(&mut p, target.clone(), CHECK);
        let tx = requests.try_recv().unwrap();
        tx.send(Counts {
            occupied: 1,
            empty: 2,
            unchecked: 3,
        })
        .unwrap();
        view.frame(&mut p, target.clone(), None);
        let done = view.frame(&mut p, target, None);
        assert!(text(
            &done,
            "At last check: 6 · with card: 1 · empty: 2 · not checked: 3"
        ));
        assert!(text(&done, reason));
        assert!(!text(&done, "Sign document") && !text(&done, "Provider confirmed"));
        assert!(requests.try_recv().is_err());
    }
}

#[test]
fn native_scan_is_not_offered_to_another_protocol_or_missing_profile() {
    let (mut p, requests) = panel();
    let view = Screen::default();
    let stale = node(&view.frame(&mut p, profile(1), None), CHECK);
    for (id, protocol) in [
        ("a", Protocol::Telnet),
        ("b", Protocol::Ssh),
        (" ", Protocol::Rdp),
    ] {
        let t = Target::Profile {
            id: id.into(),
            protocol,
            revision: 1,
            form: 1,
        };
        let out = view.frame(&mut p, t, Some(stale));
        assert!(!text(&out, CHECK) && p.visible.is_none());
    }
    p.launch = None;
    let out = view.frame(&mut p, profile(1), Some(stale));
    assert!(text(&out, "only available on Windows"));
    assert!(requests.try_recv().is_err());
}

#[test]
fn cancel_wins_over_queued_counts_and_does_not_cancel_next_scan() {
    let (mut p, requests) = panel();
    let view = Screen::default();
    let t = session(8, 2);
    view.press(&mut p, t.clone(), CHECK);
    let tx = requests.try_recv().unwrap();
    let stale = node(&view.frame(&mut p, t.clone(), None), CANCEL);
    tx.send(Counts::default()).unwrap();
    view.frame(&mut p, t.clone(), Some(stale));
    assert!(!text(
        &view.frame(&mut p, t.clone(), None),
        "found no readers"
    ));
    view.press(&mut p, t.clone(), CHECK);
    let tx = requests.try_recv().unwrap();
    view.frame(&mut p, t.clone(), Some(stale));
    assert!(!tx.is_closed());
    view.press(&mut p, t, CANCEL);
    assert!(tx.is_closed());
}

#[test]
fn changes_and_hidden_view_revoke_previous_scan() {
    for (old, new) in [
        (profile(1), profile(2)),
        (session(1, 1), session(1, 2)),
        (session(1, 1), session(2, 1)),
        (profile(1), session(1, 1)),
    ] {
        let (mut p, requests) = panel();
        let view = Screen::default();
        let stale = view.press(&mut p, old, CHECK);
        let reply = requests.try_recv().unwrap();
        view.frame(&mut p, new.clone(), Some(stale));
        assert!(reply.send(Counts::default()).is_err());
        assert!(requests.try_recv().is_err());
        view.press(&mut p, new.clone(), CHECK);
        let pending = requests.try_recv().unwrap();
        p.end_pass();
        assert!(pending.is_closed());
        assert!(text(&view.frame(&mut p, new, None), CHECK));
    }
}

#[test]
fn no_readers_is_not_a_query_error_or_truncated_result() {
    let (mut p, requests) = panel();
    let view = Screen::default();
    let t = profile(5);
    view.press(&mut p, t.clone(), CHECK);
    requests
        .try_recv()
        .unwrap()
        .send(Counts::default())
        .unwrap();
    view.frame(&mut p, t.clone(), None);
    assert!(text(
        &view.frame(&mut p, t.clone(), None),
        "Windows found no readers."
    ));
    for value in [
        None,
        Some(Counts {
            occupied: LIMIT,
            empty: 1,
            unchecked: 0,
        }),
        Some(Counts {
            occupied: u32::MAX,
            empty: 1,
            unchecked: 0,
        }),
    ] {
        view.press(&mut p, t.clone(), AGAIN);
        let reply = requests.try_recv().unwrap();
        if let Some(value) = value {
            reply.send(value).unwrap();
        } else {
            drop(reply);
        }
        view.frame(&mut p, t.clone(), None);
        let out = view.frame(&mut p, t.clone(), None);
        assert!(text(&out, "Card presence is unknown.") && !text(&out, "found no readers"));
    }
}

#[test]
fn expired_probe_rejects_late_answers_and_clears_counts() {
    let (mut panel, requests) = panel();
    let view = Screen::default();
    view.press(&mut panel, profile(1), CHECK);
    let tx = requests.try_recv().unwrap();
    let v = panel.visible.as_mut().unwrap();
    let Phase::Reading(start, _) = v.phase else {
        panic!()
    };
    v.advance(start + WAIT);
    assert!(matches!(v.phase, Phase::Error) && tx.is_closed());
    view.press(&mut panel, profile(1), AGAIN);
    requests
        .try_recv()
        .unwrap()
        .send(Counts::default())
        .unwrap();
    let v = panel.visible.as_mut().unwrap();
    let Phase::Reading(start, _) = v.phase else {
        panic!()
    };
    v.advance(start);
    assert!(matches!(v.phase, Phase::Snapshot(..)));
    v.advance(start + EXPIRY);
    assert!(matches!(v.phase, Phase::Expired));
}

#[test]
fn busy_retry_is_not_a_failed_windows_query() {
    let (mut p, requests) = panel();
    let v = Screen::default();
    let target = profile(9);
    v.press(&mut p, target.clone(), CHECK);
    let first = requests.try_recv().unwrap();
    v.press(&mut p, target.clone(), CANCEL);
    assert!(first.is_closed());
    // The previous worker still owns its slot, even though its UI is gone.
    let saved = p
        .launch
        .replace(Box::new(|_| Err(std::io::ErrorKind::WouldBlock.into())));
    v.press(&mut p, target.clone(), CHECK);
    let out = v.frame(&mut p, target.clone(), None);
    assert!(text(&out, "Previous check is still finishing"));
    assert!(!text(&out, "Windows check failed"));
    assert!(requests.try_recv().is_err());
    p.launch = saved;
    v.frame(&mut p, target.clone(), None);
    assert!(requests.try_recv().is_err());
    v.press(&mut p, target.clone(), AGAIN);
    let retry = requests.try_recv().unwrap();
    retry.send(Counts::default()).unwrap();
    v.frame(&mut p, target.clone(), None);
    assert!(text(
        &v.frame(&mut p, target, None),
        "Windows found no readers."
    ));
}

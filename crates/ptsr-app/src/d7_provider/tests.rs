use super::*;
use egui::accesskit::{Action, ActionRequest, NodeId, TreeId};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::mpsc::{Sender, channel};

#[path = "retry_checks.rs"]
mod retry;

// A separate recipient for each operation. No automatic replies: tests must
// inspect the address and explicitly decide what to deliver back to the view.
type Delivery = (Request, Completion);
struct Broker {
    revision: Rc<Cell<Option<u64>>>,
    login: Sender<Delivery>,
    document: Sender<Delivery>,
}
impl Provider for Broker {
    fn offer(&self, target: &Target) -> Option<Offer> {
        let label = match target {
            Target::Profile { .. } => "Method A",
            Target::Session { .. } => "Session item B",
        };
        Some(Offer {
            revision: self.revision.get()?,
            label: label.into(),
        })
    }
    fn certificate_login(&mut self, request: Request, reply: Completion) {
        self.login.send((request, reply)).unwrap();
    }
    fn session_document(&mut self, request: Request, reply: Completion) {
        self.document.send((request, reply)).unwrap();
    }
}

fn profile(id: &str) -> Target {
    Target::Profile {
        id: id.into(),
        revision: 11,
        protocol: Protocol::Rdp,
        form: 2,
    }
}
fn session(pane: u64, generation: u64) -> Target {
    Target::Session { pane, generation }
}
struct View {
    revision: Rc<Cell<Option<u64>>>,
    client: Client,
    ctx: egui::Context,
    login: Receiver<Delivery>,
    document: Receiver<Delivery>,
}
impl View {
    fn new() -> Self {
        let (login, l) = channel();
        let (document, d) = channel();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let revision = Rc::new(Cell::new(Some(3)));
        Self {
            client: Client::new(Broker {
                revision: revision.clone(),
                login,
                document,
            }),
            revision,
            ctx,
            login: l,
            document: d,
        }
    }
    fn frame(&mut self, target: &Target, click: Option<NodeId>) -> egui::FullOutput {
        let events = click
            .into_iter()
            .map(|target_node| {
                egui::Event::AccessKitActionRequest(ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node,
                    data: None,
                })
            })
            .collect();
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        self.ctx.run_ui(input, |ui| {
            if !self.client.show(ui, Language::En, target.clone()) {
                ui.label("Unavailable");
            }
            self.client.end_pass();
        })
    }
    fn button(&mut self, target: &Target, name: &str) -> NodeId {
        self.frame(target, None)
            .platform_output
            .accesskit_update
            .unwrap()
            .nodes
            .into_iter()
            .find_map(|(id, n)| {
                (n.label() == Some(name) && !n.is_disabled() && n.supports_action(Action::Click))
                    .then_some(id)
            })
            .unwrap_or_else(|| panic!("missing {name}"))
    }
    fn click(&mut self, target: &Target, name: &str) {
        let id = self.button(target, name);
        self.frame(target, Some(id));
    }
    fn text(&mut self, target: &Target, label: &str) -> bool {
        let output = self.frame(target, None);
        output
            .shapes
            .iter()
            .any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == label))
    }
    fn quiet(&self) {
        assert!(self.login.try_recv().is_err());
        assert!(self.document.try_recv().is_err());
    }
}
const LOGIN: &str = "Choose login method";
const SIGN: &str = "Choose session document";
const YES_LOGIN: &str = "Confirm certificate login";
const YES_SIGN: &str = "Confirm document signing";
const DONE_LOGIN: &str = "Provider confirmed login";
const DONE_SIGN: &str = "Provider confirmed document signing";

#[test]
fn d7_provider_sign_in_requires_explicit_choice() {
    let mut view = View::new();
    let target = profile("A");
    assert!(!view.text(&target, YES_LOGIN));
    view.click(&target, LOGIN);
    view.quiet();
    assert!(!view.text(&target, YES_SIGN));
    view.click(&target, YES_LOGIN);
    let (request, reply) = view.login.try_recv().unwrap();
    assert_eq!(request.target, target);
    assert_eq!(request.offer.label, "Method A");
    assert!(!view.text(&target, DONE_LOGIN));
    assert!(reply.finish(&request, Outcome::Completed));
    view.frame(&target, None);
    assert!(view.text(&target, DONE_LOGIN));
    view.quiet();
}

#[test]
fn d7_provider_document_independent_of_sign_in() {
    let mut view = View::new();
    let target = session(8, 4);
    view.click(&target, SIGN);
    view.quiet();
    assert!(!view.text(&target, YES_LOGIN));
    view.click(&target, YES_SIGN);
    let (request, reply) = view.document.try_recv().unwrap();
    assert_eq!(request.target, target);
    assert_eq!(request.offer.revision, 3);
    assert_eq!(request.offer.label, "Session item B");
    assert!(!view.text(&target, DONE_SIGN));
    assert!(reply.finish(&request, Outcome::Completed));
    view.frame(&target, None);
    assert!(view.text(&target, DONE_SIGN));
    view.quiet();
}

#[test]
fn d7_provider_rejects_stale_result() {
    for (a, b) in [
        (profile("A"), profile("B")),
        (session(1, 2), session(1, 3)),
        (session(1, 2), session(2, 2)),
    ] {
        let mut view = View::new();
        let login = matches!(a, Target::Profile { .. });
        view.click(&a, if login { LOGIN } else { SIGN });
        let old = view.button(&a, if login { YES_LOGIN } else { YES_SIGN });
        view.frame(&a, Some(old));
        let receiver = if login { &view.login } else { &view.document };
        let (request, reply) = receiver.try_recv().unwrap();
        view.frame(&b, Some(old));
        assert!(reply.cancelled());
        assert!(!reply.finish(&request, Outcome::Completed));
        let done = if login { DONE_LOGIN } else { DONE_SIGN };
        assert!(!view.text(&b, done));
        assert!(!view.text(&a, done));
        view.quiet();
    }
}

#[test]
fn d7_provider_cancel_or_unavailable_refuses() {
    let mut view = View::new();
    let target = profile("A");
    view.click(&target, LOGIN);
    view.click(&target, "Cancel request");
    view.quiet();
    view.click(&target, LOGIN);
    view.click(&target, YES_LOGIN);
    let (request, reply) = view.login.try_recv().unwrap();
    view.click(&target, "Cancel request");
    assert!(reply.cancelled());
    assert!(!reply.finish(&request, Outcome::Completed));
    assert!(view.text(&target, "Stopped waiting. Operation outcome unknown."));
    view.client = Client::default();
    for t in [target, session(2, 1)] {
        assert!(view.text(&t, "Unavailable"));
        assert!(!view.text(&t, YES_LOGIN));
        assert!(!view.text(&t, YES_SIGN));
    }
    view.quiet();
}

#[test]
fn d7_provider_hidden_view_revokes_pending_and_queued_completion() {
    for queued in [true, false] {
        let mut view = View::new();
        let target = session(7, 2);
        view.click(&target, SIGN);
        view.click(&target, YES_SIGN);
        let (request, reply) = view.document.try_recv().unwrap();
        if queued {
            assert!(reply.finish(&request, Outcome::Completed));
            view.client.end_pass();
        } else {
            view.client.end_pass();
            assert!(reply.cancelled());
            assert!(!reply.finish(&request, Outcome::Completed));
        }
        assert!(view.text(&target, SIGN));
        assert!(!view.text(&target, DONE_SIGN));
        view.quiet();
    }
}

#[test]
fn d7_provider_withdrawal_wins_over_queued_result_without_claiming_remote_cancel() {
    let mut view = View::new();
    let target = session(5, 1);
    view.click(&target, SIGN);
    view.click(&target, YES_SIGN);
    let (request, reply) = view.document.try_recv().unwrap();
    let cancel = view.button(&target, "Cancel request");
    assert!(reply.finish(&request, Outcome::Completed));
    view.frame(&target, Some(cancel));
    assert!(view.text(&target, "Stopped waiting. Operation outcome unknown."));
    assert!(!view.text(&target, DONE_SIGN));
    assert!(!view.text(&target, "Cancelled by provider"));
    view.click(&target, "Dismiss result");
    view.click(&target, SIGN);
    view.click(&target, YES_SIGN);
    let (retry, reply) = view.document.try_recv().unwrap();
    assert_eq!(request, retry);
    assert!(reply.finish(&retry, Outcome::Cancelled));
    view.frame(&target, None);
    assert!(view.text(&target, "Cancelled by provider"));
    assert!(!view.text(&target, DONE_SIGN));
    view.quiet();
}

#[test]
fn d7_provider_changed_owner_rejects_prior_confirmation_widget() {
    let mut view = View::new();
    let target = profile("A");
    view.click(&target, LOGIN);
    let stale = view.button(&target, YES_LOGIN);
    view.frame(&target, Some(stale));
    let (old, pending) = view.login.try_recv().unwrap();
    let replacement = View::new();
    view.client = replacement.client;
    view.login = replacement.login;
    view.document = replacement.document;
    assert!(pending.cancelled());
    assert!(!pending.finish(&old, Outcome::Completed));
    view.click(&target, LOGIN);
    view.frame(&target, Some(stale));
    view.quiet();
    view.click(&target, YES_LOGIN);
    let (current, reply) = view.login.try_recv().unwrap();
    assert_eq!(current, old);
    assert!(reply.finish(&current, Outcome::Completed));
    view.frame(&target, None);
    assert!(view.text(&target, DONE_LOGIN));
    view.quiet();
}

#[test]
fn d7_provider_replacement_requires_fresh_consent_even_for_same_label() {
    let mut view = View::new();
    let target = session(8, 1);
    view.click(&target, SIGN);
    let stale = view.button(&target, YES_SIGN);
    view.revision.set(Some(4));
    view.frame(&target, Some(stale));
    assert!(view.text(&target, SIGN));
    view.click(&target, SIGN);
    view.frame(&target, Some(stale));
    view.quiet();
    view.click(&target, YES_SIGN);
    let (request, reply) = view.document.try_recv().unwrap();
    assert_eq!(request.offer.revision, 4);
    view.revision.set(None);
    assert!(view.text(&target, "Unavailable"));
    assert!(reply.cancelled());
    view.revision.set(Some(4));
    assert!(!reply.finish(&request, Outcome::Completed));
    assert!(view.text(&target, SIGN));
    assert!(!view.text(&target, DONE_SIGN));
    view.quiet();
}

#[test]
fn d7_provider_wrong_item_and_refusal_never_report_success() {
    for wrong_item in [false, true] {
        let mut view = View::new();
        let target = session(5, 1);
        view.click(&target, SIGN);
        view.click(&target, YES_SIGN);
        let (mut request, reply) = view.document.try_recv().unwrap();
        if wrong_item {
            request.offer.revision += 1;
            assert!(!reply.finish(&request, Outcome::Completed));
        } else {
            assert!(reply.finish(&request, Outcome::Refused));
        }
        view.frame(&target, None);
        assert!(view.text(&target, "No provider confirmation"));
        assert!(!view.text(&target, DONE_SIGN));
        view.quiet();
    }
}

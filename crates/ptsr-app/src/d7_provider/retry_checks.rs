//! Drive the desktop and the actual client together. Only memory channels
//! receive commands; no runtime, transport or native window is started.
use super::*;
use ptsr_desktop::PtsrApp;
use ptsr_model::{Command, Event, ProfileMeta, Settings, Snapshot, Stage};

fn node(out: &egui::FullOutput, label: &str) -> NodeId {
    out.platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes
        .iter()
        .find_map(|(id, n)| {
            (n.label() == Some(label) && !n.is_disabled() && n.supports_action(Action::Click))
                .then_some(*id)
        })
        .unwrap_or_else(|| panic!("missing button {label}"))
}

fn activate(target_node: NodeId) -> Vec<egui::Event> {
    vec![egui::Event::AccessKitActionRequest(ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node,
        data: None,
    })]
}

fn visible(out: &egui::FullOutput, label: &str) -> bool {
    out.shapes.iter().any(|s| {
        matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == label && s.clip_rect.intersects(t.galley.rect.translate(t.pos.to_vec2())))
    })
}

#[derive(Clone, Copy)]
enum AtRetry {
    Confirming,
    Waiting,
    Queued,
}

#[test]
fn d7_provider_rdp_retry_revokes_choice_pending_and_queued_reply() {
    for phase in [AtRetry::Waiting, AtRetry::Queued, AtRetry::Confirming] {
        retry(phase);
    }
}

struct Desktop<F> {
    frame: F,
    pos: egui::Pos2,
    commands: Receiver<Command>,
    events: Sender<Event>,
    login: Receiver<Delivery>,
    document: Receiver<Delivery>,
}

fn publish(events: &Sender<Event>) {
    events
        .send(Event::Snapshot(Snapshot {
            profiles: vec![ProfileMeta {
                id: "fixture".into(),
                name: "D7 fixture".into(),
                protocol: Protocol::Rdp,
                host: "fixture.invalid".into(),
                port: Protocol::Rdp.default_port(),
                folder: String::new(),
                username: String::new(),
                has_password: false,
                icon: None,
                gateway: None,
                tags: vec![],
                resolution: Default::default(),
                rdp_options: Default::default(),
            }],
            settings: Settings {
                language: Language::En,
                ..Default::default()
            },
            ..Default::default()
        }))
        .unwrap();
}

fn desktop() -> Desktop<impl FnMut(Vec<egui::Event>) -> egui::FullOutput> {
    desktop_with(None)
}

fn desktop_with(
    stock: Option<Box<dyn ProviderPanel>>,
) -> Desktop<impl FnMut(Vec<egui::Event>) -> egui::FullOutput> {
    let View {
        client,
        ctx,
        login,
        document,
        ..
    } = View::new();
    let (tx, commands) = channel::<Command>();
    let (events, rx) = channel();
    let mut app = PtsrApp::new(tx, rx);
    app.configure_provider(stock.or_else(|| Some(Box::new(client))));
    publish(&events);
    let mut time = 0.;
    let mut frame = move |events| {
        time += 0.05;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1120., 720.),
            )),
            time: Some(time),
            events,
            ..Default::default()
        };
        ctx.run_ui(input, |ui| app.show(ui))
    };
    frame(vec![]);
    let out = frame(vec![]);
    let pos = out
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.job.text == "D7 fixture" => {
                Some(t.pos + t.galley.rect.center().to_vec2())
            }
            _ => None,
        })
        .min_by(|a, b| a.x.total_cmp(&b.x))
        .unwrap();
    frame(vec![egui::Event::PointerMoved(pos)]);
    Desktop {
        frame,
        pos,
        commands,
        events,
        login,
        document,
    }
}

#[test]
fn d7_provider_saved_profile_refresh_requires_new_consent_before_login() {
    let Desktop {
        mut frame,
        pos,
        commands,
        events,
        login,
        document,
    } = desktop();
    for button in [egui::PointerButton::Primary, egui::PointerButton::Secondary] {
        for pressed in [true, false] {
            frame(vec![egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
    }
    frame(vec![]);
    let edit = node(&frame(vec![]), "Edit");
    frame(activate(edit));
    for _ in 0..5 {
        frame(vec![]);
    }
    let pick = node(&frame(vec![]), LOGIN);
    frame(activate(pick));
    let consent = node(&frame(vec![]), YES_LOGIN);
    assert!(login.try_recv().is_err());
    frame(activate(consent));
    let (old, pending) = login.try_recv().unwrap();
    assert!(matches!(
        &old.target,
        Target::Profile { id, protocol: Protocol::Rdp, revision: 1, .. } if id == "fixture"
    ));
    assert!(!pending.cancelled());
    publish(&events);
    let refreshed = frame(activate(consent));
    assert!(pending.cancelled());
    assert!(!pending.finish(&old, Outcome::Completed));
    assert!(!visible(&refreshed, DONE_LOGIN));
    frame(activate(node(&refreshed, LOGIN)));
    frame(activate(consent));
    assert!(login.try_recv().is_err());
    let fresh = node(&frame(vec![]), YES_LOGIN);
    assert_ne!(consent, fresh);
    frame(activate(fresh));
    let (new, reply) = login.try_recv().unwrap();
    assert!(matches!(
        &new.target,
        Target::Profile { id, protocol: Protocol::Rdp, revision: 2, .. } if id == "fixture"
    ));
    assert!(!visible(&frame(vec![]), DONE_LOGIN));
    assert!(reply.finish(&new, Outcome::Completed));
    frame(vec![]);
    assert!(visible(&frame(vec![]), DONE_LOGIN));
    assert!(login.try_recv().is_err());
    assert!(document.try_recv().is_err());
    assert!(commands.try_recv().is_err());
}

fn retry(phase: AtRetry) {
    let Desktop {
        mut frame,
        pos,
        commands,
        events,
        login,
        document,
    } = desktop();
    for pressed in [true, false, true, false] {
        frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }]);
    }
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected the ordinary checked route");
    };
    let state = |stage| {
        events
            .send(Event::State {
                pane,
                stage,
                message: String::new(),
            })
            .unwrap();
    };
    state(Stage::Connected);
    frame(vec![]);
    let menu = node(&frame(vec![]), "Connected");
    frame(activate(menu));
    frame(vec![]);
    let choose = node(&frame(vec![]), SIGN);
    frame(activate(choose));
    let consent = node(&frame(vec![]), YES_SIGN);
    assert!(document.try_recv().is_err());
    let mut pending = None;
    if !matches!(phase, AtRetry::Confirming) {
        frame(activate(consent));
        let (old, reply) = document.try_recv().unwrap();
        assert_eq!(old.target, session(pane, 0));
        assert_eq!(old.offer.revision, 3);
        assert!(!reply.cancelled());
        if matches!(phase, AtRetry::Queued) {
            assert!(reply.finish(&old, Outcome::Completed));
        } else {
            pending = Some((old, reply));
        }
    }
    // No intermediate render, no explicit mutation of the pane or broker.
    state(Stage::Connecting);
    state(Stage::Connected);
    let next = frame(activate(consent));
    if let Some((old, reply)) = pending {
        assert!(reply.cancelled());
        assert!(!reply.finish(&old, Outcome::Completed));
    }
    assert!(!visible(&next, DONE_SIGN));
    let fresh_menu = node(&next, "Connected");
    assert_ne!(menu, fresh_menu);
    assert!(!visible(&frame(vec![]), DONE_SIGN));
    frame(activate(fresh_menu));
    frame(vec![]);
    let reopened = frame(vec![]);
    assert!(!visible(&reopened, DONE_SIGN));
    assert!(!visible(&reopened, YES_SIGN));
    let pick = node(&reopened, SIGN);
    frame(activate(pick));
    frame(activate(consent));
    assert!(document.try_recv().is_err());
    let confirm = node(&frame(vec![]), YES_SIGN);
    assert_ne!(consent, confirm);
    frame(activate(confirm));
    let (new, reply) = document.try_recv().unwrap();
    assert_eq!(new.target, session(pane, 1));
    assert_eq!(new.offer.revision, 3);
    assert!(!visible(&frame(vec![]), DONE_SIGN));
    assert!(reply.finish(&new, Outcome::Completed));
    frame(vec![]);
    assert!(visible(&frame(vec![]), DONE_SIGN));
    assert!(document.try_recv().is_err());
    assert!(login.try_recv().is_err());
}

#[test]
fn d7_stock_profile_has_no_login_action_and_never_opens_when_drawn() {
    // Keep the synthetic backend online; never invoke a host device query.
    let Desktop {
        mut frame,
        pos,
        commands,
        events: _events,
        ..
    } = desktop_with(Some(Box::new(super::super::readers::builtin())));
    for button in [egui::PointerButton::Primary, egui::PointerButton::Secondary] {
        for pressed in [true, false] {
            frame(vec![egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
    }
    frame(vec![]);
    let edit = node(&frame(vec![]), "Edit");
    frame(activate(edit));
    for _ in 0..5 {
        frame(vec![]);
    }
    let out = frame(vec![]);
    assert!(visible(&out, "Windows smart cards"));
    if cfg!(windows) {
        node(&out, "Check local readers");
    }
    assert!(!visible(&out, LOGIN) && !visible(&out, YES_LOGIN) && !visible(&out, DONE_LOGIN));
    assert!(commands.try_recv().is_err());
}

#[test]
fn d7_stock_connected_pane_does_not_offer_local_signing() {
    let Desktop {
        mut frame,
        pos,
        commands,
        events,
        ..
    } = desktop_with(Some(Box::new(super::super::readers::builtin())));
    for pressed in [true, false, true, false] {
        frame(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        }]);
    }
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected ordinary login")
    };
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(vec![]);
    let menu = node(&frame(vec![]), "Connected");
    frame(activate(menu));
    frame(vec![]);
    let out = frame(vec![]);
    assert!(visible(&out, "Windows smart cards"));
    if cfg!(windows) {
        node(&out, "Check local readers");
    }
    for denied in ["Sign document", SIGN, YES_SIGN, DONE_SIGN] {
        assert!(!visible(&out, denied));
    }
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::ConnectChecked { .. }))
    );
}

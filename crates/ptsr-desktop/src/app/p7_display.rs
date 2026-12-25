use super::tests::{click_at, click_text, fixture, frame, has_text, inspect, label};
use super::*;
use ptsr_model::PasswordChange;
use ptsr_model::rdp::display::{Grid, Plan, Scale};
use ptsr_model::rdp::{Options, Resolution};

mod handoff;
mod readiness;

#[test]
fn queued_ui_events_do_not_retarget_the_attached_desktop() {
    use ptsr_model::Stage;
    use ptsr_model::command_queue::{Delivery, channel};
    use ptsr_model::rdp::{DisplayAction, Input, Screen};

    let (mut source, _events, _commands) = fixture();
    frame(&mut source, &egui::Context::default(), 0., vec![]);
    let mut snapshot = source.ws.snapshot.clone();
    let profile = &mut snapshot.profiles[0];
    profile.protocol = Protocol::Rdp;
    profile.port = 3389;
    profile.has_password = false;
    profile.rdp_options = Options::default();
    let id = profile.id.clone();
    let (tx, queue) = channel(8);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.event(Event::Snapshot(snapshot));
    app.pick_profile(&id, true);
    let pane = app.ws.active.unwrap();
    assert!(matches!(
        queue.recv(),
        Delivery::Command(Command::ConnectChecked { .. })
    ));
    let gate = queue.register_display(pane);
    let state = |stage| Event::State {
        pane,
        stage,
        message: String::new(),
    };
    let old = Screen::default();
    assert!(old.update(1, 1, &[0; 4]));
    gate.activate(old.id());
    app.ws.event(state(Stage::Connected));
    app.ws.event(Event::RdpScreen { pane, screen: old });
    let move_to = Input::Move { x: 0, y: 0 };
    let new = Screen::default();
    assert!(new.update(1, 1, &[0; 4]));
    gate.disconnect();
    gate.activate(new.id());
    // The backend has advanced, but the UI hasn't pumped its events yet.
    app.ws.send_rdp(pane, vec![move_to]);
    assert!(!app.ws.send_rdp_resize(pane, 990, 720));
    app.ws.event(state(Stage::Connecting));
    app.ws.event(state(Stage::Connected));
    app.ws.send_rdp(pane, vec![move_to]);
    assert!(!app.ws.send_rdp_resize(pane, 990, 720));
    let expected = new.id();
    app.ws.event(Event::RdpScreen { pane, screen: new });
    app.ws.send_rdp(pane, vec![move_to]);
    assert!(app.ws.send_rdp_resize(pane, 990, 720));
    assert!(app.ws.send(Command::ListRdpPins));
    assert!(matches!(
        queue.recv(),
        Delivery::Command(Command::RdpDisplay {
            screen, action: DisplayAction::Input(events), ..
        }) if screen == expected && events == [move_to]
    ));
    assert!(matches!(
        queue.recv(),
        Delivery::Command(Command::RdpDisplay {
            screen, action: DisplayAction::Resize { width: 990, height: 720 }, ..
        }) if screen == expected
    ));
    assert!(matches!(
        queue.recv(),
        Delivery::Command(Command::ListRdpPins)
    ));
}

#[test]
fn quad_save_profile_reopen_and_revoke() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.settings.language = Language::En;
    let mut profile = app.ws.snapshot.profiles[0].clone();
    profile.protocol = Protocol::Rdp;
    profile.port = 3389;
    profile.has_password = false;
    let consent = "Request multiple virtual monitors";
    let quad = "2 × 2  ·  1024 × 768 px";
    let plan = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap();
    let mut time = 0.;
    for pass in 0..3 {
        // Rehydrate from the last command, never reuse the previous form.
        app.ws.snapshot.profiles[0] = profile.clone();
        app.dialog = Some(Dialog::Profile(ProfileForm::new(
            Some(profile.clone()),
            String::new(),
        )));
        time += 0.3;
        frame(&mut app, &ctx, time, vec![]);
        time += 0.3;
        click_text(&mut app, &ctx, time, "Display");
        if pass == 0 {
            let single = frame(&mut app, &ctx, time + 0.05, vec![]);
            assert!(!has_text(&single, "Primary · DPI scale"));
            for name in ["1024 × 768", "1920 × 1080", consent] {
                time += 0.3;
                click_text(&mut app, &ctx, time, name);
            }
            let pair = frame(&mut app, &ctx, time + 0.05, vec![]);
            for name in [
                "2 × 1  ·  1024 × 768 px",
                "2048 × 768   Primary · DPI scale",
                "#1 (0, 0)",
                "#2 (1024, 0)",
            ] {
                label(&pair, name);
            }
            for name in ["2 × 1  ·  1024 × 768 px", quad, "#4"] {
                time += 0.3;
                click_text(&mut app, &ctx, time, name);
            }
            for (row, scale) in [("#2", "125%"), ("#3", "150%"), ("#4", "200%")] {
                let view = frame(&mut app, &ctx, time + 0.1, vec![]);
                let y = label(&view, row).y;
                let (_, pos) = inspect(&view)
                    .0
                    .into_iter()
                    .find(|(s, p)| s == scale && (p.y - y).abs() < 5.)
                    .expect("DPI selector on the requested monitor row");
                time += 0.3;
                click_at(&mut app, &ctx, time, pos);
            }
        }
        let view = frame(&mut app, &ctx, time + 0.05, vec![]);
        for name in [
            quad,
            "2048 × 1536   Primary · DPI scale",
            "#1 (-1024, -768)",
            "#2 (0, -768)",
            "#3 (-1024, 0)",
            "#4 (0, 0)",
        ] {
            label(&view, name);
        }
        let enabled = pass != 2;
        if !enabled {
            time += 0.3;
            click_text(&mut app, &ctx, time, consent);
            let single = frame(&mut app, &ctx, time + 0.05, vec![]);
            label(&single, "1920 × 1080");
            assert!(!has_text(&single, "Primary · DPI scale"));
        }
        time += 0.3;
        click_text(&mut app, &ctx, time, "Save");
        let Command::SaveProfile {
            draft,
            password: PasswordChange::Keep,
        } = commands.try_recv().unwrap()
        else {
            panic!("expected only a profile edit");
        };
        assert!(commands.try_recv().is_err());
        assert!(app.dialog.is_none());
        assert_eq!(draft.id.as_ref(), Some(&profile.id));
        assert_eq!(draft.protocol, Protocol::Rdp);
        assert_eq!(draft.port, 3389);
        assert_eq!(draft.host, profile.host);
        assert_eq!(draft.username, profile.username);
        assert_eq!(draft.name, profile.name);
        assert_eq!(draft.resolution.single(), Resolution::FullHd);
        assert_eq!(
            draft.rdp_options,
            Options {
                dual_monitor: enabled,
                ..Default::default()
            }
        );
        if enabled {
            assert_eq!(draft.resolution.plan(), plan);
        } else {
            assert_eq!(draft.resolution, Resolution::FullHd);
        }
        profile.resolution = draft.resolution;
        profile.rdp_options = draft.rdp_options;
    }
}

#[test]
fn live_layout_control_flows_from_ui_to_screen_bound_queue() {
    use ptsr_model::Stage;
    use ptsr_model::command_queue::{Delivery, channel};
    use ptsr_model::rdp::{DisplayAction, Screen};

    let (mut source, _events, _commands) = fixture();
    frame(&mut source, &egui::Context::default(), 0., vec![]);
    let mut snapshot = source.ws.snapshot.clone();
    snapshot.settings.language = Language::En;
    let profile = &mut snapshot.profiles[0];
    profile.protocol = Protocol::Rdp;
    profile.port = 3389;
    profile.has_password = false;
    profile.rdp_options = Options {
        dual_monitor: true,
        ..Default::default()
    };
    profile.resolution =
        Resolution::FullHd.with_plan(Plan::new(Grid::Quad, 3, Scale::ALL).unwrap());
    let id = profile.id.clone();
    let (tx, queue) = channel(16);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.snapshot.settings.language = Language::En;
    app.ws.event(Event::Snapshot(snapshot));
    app.pick_profile(&id, true);
    let pane = app.ws.active.unwrap();
    assert!(matches!(
        queue.recv(),
        Delivery::Command(Command::ConnectChecked { .. })
    ));
    let gate = queue.register_display(pane);
    let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
    let screen = Screen::default();
    screen.replace_layout(quad);
    gate.activate(screen.id());
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.event(Event::RdpScreen {
        pane,
        screen: screen.clone(),
    });
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.2, vec![]);
    click_text(&mut app, &ctx, 0.4, "Swap panels");
    let expected = quad.swap_identities(1, 2).unwrap();
    let expected_screen = screen.id();
    let command = loop {
        match queue.recv() {
            Delivery::Command(Command::RdpDisplay {
                pane: got,
                screen,
                action: DisplayAction::Layout(layout),
            }) => break (got, screen, layout),
            Delivery::Command(Command::ListRdpPins) => continue,
            other => panic!("unexpected delivery {other:?}"),
        }
    };
    assert_eq!(command.0, pane);
    assert!(command.1 == expected_screen);
    assert_eq!(command.2.basis, expected);
    assert_eq!(command.2.viewport, None);
    assert_eq!(
        command.2.edit,
        Some(ptsr_model::rdp::LayoutEdit::Swap(1, 2))
    );
}

#[test]
fn d4_display_form_custom_edits_keep_hole_on_reopen() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.settings.language = Language::En;
    let mut profile = app.ws.snapshot.profiles[0].clone();
    profile.protocol = Protocol::Rdp;
    profile.port = 3389;
    profile.has_password = false;
    profile.resolution = Resolution::FullHd;
    let mut time = 0.3;
    for (step, controls) in [
        &[
            "Display",
            "Request multiple virtual monitors",
            "2 × 1  ·  1024 × 768 px",
            "2 × 2  ·  1024 × 768 px",
            "#4",
            "Remove top-left",
            "#2",
        ][..],
        &["Display", "Swap panels", "200%"],
        &["Display"][..],
    ]
    .into_iter()
    .enumerate()
    {
        app.ws.snapshot.profiles[0] = profile.clone();
        app.dialog = Some(Dialog::Profile(ProfileForm::new(
            Some(profile.clone()),
            String::new(),
        )));
        frame(&mut app, &ctx, time, vec![]);
        for control in controls {
            time += 0.3;
            click_text(&mut app, &ctx, time, control);
        }
        time += 0.3;
        let out = frame(&mut app, &ctx, time, vec![]);
        time += 0.3;
        click_text(&mut app, &ctx, time, "Save");
        let Command::SaveProfile { draft, .. } = commands.try_recv().unwrap() else {
            panic!()
        };
        let layout = draft.resolution.layout();
        assert_eq!(layout.len(), 3, "edit restored a removed display");
        assert_eq!(layout.at(50, 50), None);
        assert!(!inspect(&out).0.iter().any(|(label, _)| label == "#1"));
        let primary = layout.primary().unwrap();
        assert_eq!((primary.left, primary.top), (0, 0));
        assert_eq!(primary.id, if step == 0 { 2 } else { 3 });
        assert_eq!(primary.scale, if step == 0 { 100 } else { 200 });
        assert!(
            layout
                .panels()
                .iter()
                .filter(|p| !p.primary)
                .all(|p| p.scale == 100)
        );
        let screen = ptsr_model::rdp::Screen::default();
        screen.replace_layout(layout).unwrap();
        assert_eq!(screen.display_point(50, 50), None);
        assert_eq!(screen.display_point(1024, 0).unwrap().panel, primary.id);
        assert!(screen.update(2048, 1536, &[32, 64, 128, 255].repeat(2048 * 1536)));
        let mut view = crate::rdp_view::Desktop::default();
        view.attach_queued(screen);
        let rendered = egui::Context::default().run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1024., 768.),
                )),
                ..Default::default()
            },
            |ui| {
                view.show(ui, 1, Language::En, true);
            },
        );
        let (texture, upload) = rendered
            .textures_delta
            .set
            .iter()
            .find(|(_, delta)| delta.image.size() == [2048, 1536])
            .unwrap();
        let egui::ImageData::Color(image) = &upload.image;
        assert_eq!(image.pixels[1024].to_array(), [32, 64, 128, 255]);
        let tiles: Vec<_> = rendered
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Mesh(mesh) if mesh.texture_id == *texture => Some(mesh.calc_bounds()),
                _ => None,
            })
            .collect();
        assert_eq!(tiles.len(), 3);
        for (x, y, count) in [
            (25., 25., 0),
            (768., 192., 1),
            (256., 576., 1),
            (768., 576., 1),
        ] {
            assert_eq!(
                tiles
                    .iter()
                    .filter(|r| r.contains(egui::pos2(x, y)))
                    .count(),
                count
            );
        }
        assert!(draft.rdp_options.dual_monitor);
        profile.resolution = draft.resolution;
        profile.rdp_options = draft.rdp_options;
        time += 0.3;
    }
    // Only an explicit preset selection should fill the missing quadrant.
    app.dialog = Some(Dialog::Profile(ProfileForm::new(
        Some(profile),
        String::new(),
    )));
    frame(&mut app, &ctx, time, vec![]);
    for control in [
        "Display",
        "Custom layout · replace with grid",
        "2 × 2  ·  1024 × 768 px",
        "Save",
    ] {
        time += 0.3;
        click_text(&mut app, &ctx, time, control);
    }
    let Command::SaveProfile { draft, .. } = commands.try_recv().unwrap() else {
        panic!()
    };
    let restored = draft.resolution.layout();
    assert_eq!(restored.len(), 4);
    assert_eq!(restored.at(50, 50).unwrap().panel, 1);
    assert_eq!(restored.primary().unwrap().id, 3);
    assert_eq!(restored.primary().unwrap().scale, 200);
}

#[test]
fn form_custom_layout_remove_swap_serde_and_reopens() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.settings.language = Language::En;
    let mut profile = app.ws.snapshot.profiles[0].clone();
    profile.protocol = Protocol::Rdp;
    profile.port = 3389;
    profile.has_password = false;
    profile.resolution = Resolution::FullHd;
    app.ws.snapshot.profiles[0] = profile.clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(
        Some(profile.clone()),
        String::new(),
    )));
    let mut time = 0.3;
    frame(&mut app, &ctx, time, vec![]);
    time += 0.3;
    click_text(&mut app, &ctx, time, "Display");
    time += 0.3;
    click_text(&mut app, &ctx, time, "Request multiple virtual monitors");
    time += 0.3;
    click_text(&mut app, &ctx, time, "2 × 1  ·  1024 × 768 px");
    time += 0.3;
    click_text(&mut app, &ctx, time, "2 × 2  ·  1024 × 768 px");
    let quad = Plan::new(Grid::Quad, 0, [Scale::Native; 4])
        .unwrap()
        .layout();
    time += 0.3;
    click_text(&mut app, &ctx, time, "Remove top-left");
    time += 0.3;
    click_text(&mut app, &ctx, time, "Swap panels");
    time += 0.3;
    click_text(&mut app, &ctx, time, "Save");
    let Command::SaveProfile {
        draft,
        password: PasswordChange::Keep,
    } = commands.try_recv().unwrap()
    else {
        panic!("expected profile save");
    };
    let saved_layout = draft.resolution.layout();
    assert_eq!(saved_layout.len(), 3);
    assert_eq!(saved_layout.size(), quad.size());
    assert_eq!(
        saved_layout.at(100, 100),
        None,
        "removed quadrant is a hole"
    );
    assert_ne!(saved_layout, quad);
    assert_eq!(
        saved_layout,
        quad.remove(1).unwrap().swap_identities(2, 3).unwrap()
    );
    // The app-layer Store round-trip test covers the JSON wire format; here
    // the form must have kept the custom layout after remove + swap.
    assert!(draft.rdp_options.dual_monitor);
    assert_eq!(draft.resolution.single(), Resolution::FullHd);
}

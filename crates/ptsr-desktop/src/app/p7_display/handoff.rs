use super::*;
use egui::{Modifiers, Pos2, RawInput, Rect};
use ptsr_model::Stage;
use ptsr_model::command_queue::{Delivery, channel};
use ptsr_model::rdp::{Button, DisplayAction, Input, Screen};

fn paint(screen: &Screen, red: u8) {
    assert!(screen.update(2048, 1536, &[red, 2, 3, 255].repeat(2048 * 1536)));
}

fn image(out: &egui::FullOutput, red: u8) -> Rect {
    let id = out
        .textures_delta
        .set
        .iter()
        .find_map(|(id, delta)| {
            let egui::ImageData::Color(img) = &delta.image;
            (img.size == [2048, 1536] && img.pixels[0] == egui::Color32::from_rgb(red, 2, 3))
                .then_some(*id)
        })
        .expect("new pixels");
    out.shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Mesh(mesh) if mesh.texture_id == id => Some(mesh.calc_bounds()),
            _ => None,
        })
        .expect("new image drawn")
}

fn raw(events: Vec<egui::Event>) -> RawInput {
    RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1480., 820.))),
        events,
        ..Default::default()
    }
}

enum Timing {
    Together,
    BeforeAttach,
    BeforePixels,
    SameScreen,
    Held,
    Neighbor,
}

fn key(pressed: bool, modifiers: Modifiers) -> egui::Event {
    egui::Event::Key {
        key: egui::Key::A,
        physical_key: Some(egui::Key::A),
        pressed,
        repeat: false,
        modifiers,
    }
}

fn wheel() -> egui::Event {
    egui::Event::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(0., 1.),
        phase: egui::TouchPhase::Move,
        modifiers: Modifiers::NONE,
    }
}

fn check(timing: Timing) {
    let (mut source, _events, _commands) = fixture();
    frame(&mut source, &egui::Context::default(), 0., vec![]);
    let mut snapshot = source.ws.snapshot.clone();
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
    let (tx, queue) = channel(32);
    let (events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.event(Event::Snapshot(snapshot));
    app.pick_profile(&id, true);
    let pane = app.ws.active.unwrap();
    assert!(matches!(
        queue.recv(),
        Delivery::Command(Command::ConnectChecked { .. })
    ));
    let gate = queue.register_display(pane);
    let neighbor = if matches!(timing, Timing::Neighbor) {
        app.pick_profile(&id, true);
        let other = app.ws.active.unwrap();
        assert_ne!(other, pane);
        assert!(matches!(
            queue.recv(),
            Delivery::Command(Command::ConnectChecked { .. })
        ));
        app.ws.focus(pane);
        Some((other, queue.register_display(other)))
    } else {
        None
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
    let attach = |screen: &Screen| {
        events
            .send(Event::RdpScreen {
                pane,
                screen: screen.clone(),
            })
            .unwrap();
    };
    let drain = |app: &mut PtsrApp, owner: &Screen| {
        assert!(app.ws.send(Command::ListRdpPins));
        let mut got = Vec::new();
        loop {
            match queue.recv() {
                Delivery::Command(Command::ListRdpPins) => return got,
                Delivery::Command(Command::RdpDisplay {
                    pane: target,
                    screen,
                    action,
                }) => {
                    assert!(target == pane && screen == owner.id());
                    if let DisplayAction::Input(batch) = action {
                        got.extend(batch);
                    }
                }
                _ => panic!("unexpected delivery"),
            }
        }
    };
    let ctx = egui::Context::default();
    let run = |app: &mut PtsrApp, input| ctx.run_ui(input, |ui| app.show(ui));
    let old = Screen::default();
    paint(&old, 17);
    gate.activate(old.id());
    state(Stage::Connected);
    attach(&old);
    let rect = image(&run(&mut app, raw(vec![])), 17);
    let pos = rect.center() + egui::vec2(0.1, 0.1);
    let click = || {
        raw([true, false]
            .map(|pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            })
            .to_vec())
    };
    let pair = [true, false].map(|down| Input::Button {
        which: Button::Left,
        down,
        x: 1024,
        y: 768,
    });
    run(&mut app, click());
    assert!(drain(&mut app, &old) == pair);
    let mut pending = click();
    let new = Screen::default();
    if let Some((other, other_gate)) = neighbor {
        other_gate.activate(new.id());
        events
            .send(Event::State {
                pane: other,
                stage: Stage::Connected,
                message: String::new(),
            })
            .unwrap();
        events
            .send(Event::RdpScreen {
                pane: other,
                screen: new,
            })
            .unwrap();
        run(&mut app, pending);
        assert!(drain(&mut app, &old) == pair);
        return;
    }
    if matches!(timing, Timing::SameScreen) {
        paint(&old, 91);
        assert_eq!(image(&run(&mut app, pending), 91), rect);
        assert!(drain(&mut app, &old) == pair);
        return;
    }
    gate.disconnect();
    gate.activate(new.id());
    state(Stage::Connecting);
    state(Stage::Connected);
    if matches!(timing, Timing::BeforePixels) {
        attach(&new);
    }
    if matches!(timing, Timing::BeforeAttach | Timing::BeforePixels) {
        let gap = run(&mut app, raw(vec![]));
        assert!(has_text(&gap, "Ожидание изображения…"));
        assert!(drain(&mut app, &new).is_empty());
        pending = click();
    }
    paint(&new, 91);
    if !matches!(timing, Timing::BeforePixels) {
        attach(&new);
    }
    if matches!(timing, Timing::Held) {
        let up = pending.events.pop().unwrap();
        pending.events.push(wheel());
        pending.events.push(key(true, Modifiers::CTRL));
        pending.modifiers = Modifiers::CTRL;
        let mut passes = 0;
        let shown = ctx.run_ui(pending, |ui| {
            app.show(ui);
            passes += 1;
            if passes == 1 {
                ctx.request_discard("repeat first B layout");
            }
        });
        assert!(passes >= 2);
        assert_eq!(image(&shown, 91), rect);
        assert!(drain(&mut app, &new).is_empty());
        let mut held = raw(vec![key(true, Modifiers::CTRL)]);
        held.modifiers = Modifiers::CTRL;
        run(&mut app, held);
        assert!(drain(&mut app, &new).is_empty());
        run(&mut app, raw(vec![up, key(false, Modifiers::NONE)]));
        assert!(drain(&mut app, &new).is_empty());
        run(
            &mut app,
            raw(vec![
                wheel(),
                key(true, Modifiers::NONE),
                key(false, Modifiers::NONE),
            ]),
        );
        let expected = Input::Wheel {
            x: 1024,
            y: 768,
            delta: 120,
            horizontal: false,
        };
        let scan = |down| Input::Key {
            code: 30,
            down,
            extended: false,
        };
        assert!(drain(&mut app, &new) == [expected, scan(true), scan(false)]);
        return;
    }
    assert_eq!(image(&run(&mut app, pending), 91), rect);
    let stale = drain(&mut app, &new);
    run(&mut app, click());
    assert!(drain(&mut app, &new) == pair, "first fresh pair lost");
    assert!(stale.is_empty(), "stale pair on B: {}", stale == pair);
}

#[test]
fn switch_during_poll() {
    check(Timing::Together);
}

#[test]
fn waiting_before_attach() {
    check(Timing::BeforeAttach);
}

#[test]
fn waiting_before_pixels() {
    check(Timing::BeforePixels);
}

#[test]
fn same_screen_repaint() {
    check(Timing::SameScreen);
}

#[test]
fn held_through_discard_and_late_release() {
    check(Timing::Held);
}

#[test]
fn neighbor_attach_keeps_live_click() {
    check(Timing::Neighbor);
}

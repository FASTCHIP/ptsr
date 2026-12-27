use super::*;
use egui::{Event as Raw, Modifiers, Pos2, RawInput, Rect};
use ptsr_model::command_queue::{CommandReceiver, Delivery, DisplayGate, channel};
use ptsr_model::rdp::{Button, DisplayAction, Input, Screen};
use std::sync::mpsc;

fn key(pressed: bool) -> Raw {
    Raw::Key {
        key: egui::Key::A,
        physical_key: Some(egui::Key::A),
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn scan(down: bool) -> Input {
    Input::Key {
        code: 30,
        extended: false,
        down,
    }
}

fn scroll() -> Raw {
    Raw::MouseWheel {
        unit: egui::MouseWheelUnit::Line,
        delta: egui::vec2(1., 2.),
        phase: egui::TouchPhase::Move,
        modifiers: Modifiers::NONE,
    }
}

fn burst() -> Vec<Raw> {
    vec![key(true), scroll(), key(false)]
}

fn expected() -> [Input; 4] {
    let wheel = |horizontal, delta| Input::Wheel {
        x: 32,
        y: 24,
        horizontal,
        delta,
    };
    [
        scan(true),
        wheel(false, 240),
        wheel(true, -120),
        scan(false),
    ]
}

fn paint(screen: &Screen, red: u8) {
    assert!(screen.update(64, 48, &[red, 2, 3, 255].repeat(64 * 48)));
}

fn center(out: &egui::FullOutput, red: u8) -> Pos2 {
    let texture = out
        .textures_delta
        .set
        .iter()
        .find_map(|(id, delta)| {
            let egui::ImageData::Color(img) = &delta.image;
            (img.size == [64, 48] && img.pixels[0] == egui::Color32::from_rgb(red, 2, 3))
                .then_some(*id)
        })
        .expect("new pixels");
    out.shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Mesh(mesh) if mesh.texture_id == texture => Some(mesh.calc_bounds()),
            _ => None,
        })
        .expect("image in final pass")
        .center()
        + egui::vec2(0.1, 0.1)
}

struct View {
    app: PtsrApp,
    ctx: egui::Context,
    events: mpsc::Sender<Event>,
    queue: CommandReceiver,
    pane: PaneId,
    gate: DisplayGate,
    screen: Screen,
    pos: Pos2,
}

impl View {
    fn live() -> Self {
        let (mut source, _events, _commands) = fixture();
        source.ws.poll();
        let mut snapshot = source.ws.snapshot.clone();
        let profile = &mut snapshot.profiles[0];
        profile.protocol = Protocol::Rdp;
        profile.port = 3389;
        profile.has_password = false;
        let id = profile.id.clone();
        let (tx, queue) = channel(32);
        let (events, rx) = mpsc::channel();
        let mut app = PtsrApp::new(tx, rx);
        app.ws.event(Event::Snapshot(snapshot));
        app.pick_profile(&id, true);
        let pane = app.ws.active.unwrap();
        assert!(matches!(
            queue.recv(),
            Delivery::Command(Command::ConnectChecked { .. })
        ));
        let gate = queue.register_display(pane);
        let mut view = Self {
            app,
            ctx: egui::Context::default(),
            events,
            queue,
            pane,
            gate,
            screen: Screen::default(),
            pos: Pos2::ZERO,
        };
        view.state(pane, Stage::Connected);
        view.attach();
        paint(&view.screen, 17);
        view.pos = center(&view.run(vec![], false, &[]), 17);
        view.capture();
        view
    }

    fn state(&self, pane: PaneId, stage: Stage) {
        self.events
            .send(Event::State {
                pane,
                stage,
                message: String::new(),
            })
            .unwrap();
    }

    fn reconnect(&mut self) {
        self.gate.disconnect();
        self.screen = Screen::default();
        self.state(self.pane, Stage::Connecting);
        self.state(self.pane, Stage::Connected);
    }

    fn attach(&self) {
        self.gate.activate(self.screen.id());
        self.events
            .send(Event::RdpScreen {
                pane: self.pane,
                screen: self.screen.clone(),
            })
            .unwrap();
    }

    fn click(&self) -> [Raw; 2] {
        [true, false].map(|pressed| Raw::PointerButton {
            pos: self.pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        })
    }

    fn capture(&mut self) {
        let pair = [true, false].map(|down| Input::Button {
            which: Button::Left,
            down,
            x: 32,
            y: 24,
        });
        self.run(self.click().to_vec(), false, &pair);
    }

    #[track_caller]
    fn run(&mut self, events: Vec<Raw>, discard: bool, want: &[Input]) -> egui::FullOutput {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1480., 820.))),
            events,
            ..Default::default()
        };
        let mut passes = 0;
        let out = self.ctx.run_ui(input, |ui| {
            self.app.show(ui);
            passes += 1;
            if discard && passes == 1 {
                ui.ctx().request_discard("repeat RDP layout");
            }
        });
        assert!(!discard || passes >= 2);
        // A FIFO sentinel bounds the entire frame, including discarded passes.
        assert!(self.app.ws.send(Command::ListRdpPins));
        let mut got = Vec::new();
        loop {
            match self.queue.recv() {
                Delivery::Command(Command::ListRdpPins) => break,
                Delivery::Command(Command::RdpDisplay {
                    pane,
                    screen,
                    action,
                }) => {
                    assert!(pane == self.pane && screen == self.screen.id());
                    if let DisplayAction::Input(batch) = action {
                        got.extend(batch);
                    }
                }
                _ => panic!("unexpected delivery"),
            }
        }
        assert!(
            got == want,
            "received {} inputs, want {}",
            got.len(),
            want.len()
        );
        out
    }
}

#[test]
fn old_key_repeat_and_late_up_do_not_follow_poll() {
    let mut v = View::live();
    v.run(vec![key(true)], false, &[scan(true)]);
    v.reconnect();
    v.attach();
    paint(&v.screen, 21);
    let out = v.run(vec![key(true)], true, &[]);
    assert_eq!(center(&out, 21), v.pos);
    v.run(vec![key(true), key(false)], false, &[]);
    v.run(
        vec![key(true), key(false)],
        true,
        &[scan(true), scan(false)],
    );
}

#[test]
fn manual_retry_requires_fresh_pixels_and_recapture() {
    let mut v = View::live();
    let old = v.pane;
    v.run(vec![key(true)], false, &[scan(true)]);
    v.gate.disconnect();
    v.state(old, Stage::Closed);
    v.run(vec![], false, &[]);
    v.app.ws.reconnect_rdp(old);
    v.pane = v.app.ws.active.unwrap();
    assert_ne!(v.pane, old);
    assert!(matches!(
        v.queue.recv(),
        Delivery::Command(Command::ConnectChecked { pane, .. }) if pane == v.pane
    ));
    v.gate = v.queue.register_display(v.pane);
    v.screen = Screen::default();
    v.state(v.pane, Stage::Connected);
    v.attach();
    let blank = v.run(v.click().to_vec(), false, &[]);
    assert!(has_text(&blank, "Ожидание изображения…"));
    paint(&v.screen, 28);
    let out = v.run(v.click().to_vec(), true, &[]);
    v.pos = center(&out, 28);
    v.run(vec![scroll()], false, &[]);
    v.capture();
    v.run(vec![key(true), key(false)], false, &[]);
    v.run(burst(), true, &expected());
}

#[test]
fn closing_during_retry_cancels_queued_layout_and_input() {
    let mut v = View::live();
    let pane = v.pane;
    let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
    assert!(v.app.ws.send_rdp_layout(pane, quad.into()));
    v.app.ws.send_rdp(pane, vec![scan(true)]);
    v.gate.disconnect();
    v.state(pane, Stage::Connecting);
    v.app.ws.poll();
    assert_eq!(v.app.ws.tab(pane).unwrap().stage, Stage::Connecting);
    v.app.ws.close(pane);
    // Close has priority: check the FIFO behind it, not just the first delivery.
    assert!(v.app.ws.send(Command::ListRdpPins));
    assert!(matches!(
        v.queue.recv(),
        Delivery::Close { pane: id, input_rejected: false } if id == pane
    ));
    assert!(matches!(
        v.queue.recv(),
        Delivery::Command(Command::ListRdpPins)
    ));
}

#[test]
fn both_axes_and_key_at_consecutive_first_frames() {
    let mut v = View::live();
    for red in [22, 23] {
        v.reconnect();
        v.attach();
        paint(&v.screen, red);
        let out = v.run(burst(), true, &[]);
        assert_eq!(center(&out, red), v.pos);
        v.run(burst(), true, &expected());
        v.run(vec![], false, &[]);
    }
}

#[test]
fn no_screen_then_empty_attach_then_first_pixels() {
    let mut v = View::live();
    v.reconnect();
    for attached in [false, true] {
        if attached {
            v.attach();
        }
        let out = v.run(burst(), false, &[]);
        assert!(has_text(&out, "Ожидание изображения…"));
    }
    paint(&v.screen, 24);
    // The empty frame released capture. A pending click must not re-arm it
    // for the key and both wheel axes sampled in that same RawInput.
    let mut pending = v.click().to_vec();
    pending.extend(burst());
    let out = v.run(pending, true, &[]);
    assert_eq!(center(&out, 24), v.pos);
    v.run(burst(), false, &[]);
    v.capture();
    v.run(burst(), true, &expected());
}

#[test]
fn focus_loss_on_first_pixels_requires_recapture() {
    let mut v = View::live();
    v.run(vec![key(true)], false, &[scan(true)]);
    v.reconnect();
    v.attach();
    paint(&v.screen, 25);
    let out = v.run(
        vec![scroll(), key(false), Raw::WindowFocused(false)],
        true,
        &[],
    );
    assert_eq!(center(&out, 25), v.pos);
    v.run(vec![Raw::WindowFocused(true)], false, &[]);
    v.run(burst(), false, &[]);
    v.capture();
    v.run(burst(), true, &expected());
}

#[test]
fn repaint_keeps_live_input_once_across_discard() {
    let mut v = View::live();
    paint(&v.screen, 26);
    let out = v.run(burst(), true, &expected());
    assert_eq!(center(&out, 26), v.pos);
    v.run(vec![], false, &[]);
}

#[test]
fn neighbor_attach_does_not_consume_active_input() {
    let mut v = View::live();
    let id = v.app.ws.snapshot.profiles[0].id.clone();
    v.app.pick_profile(&id, true);
    let other = v.app.ws.active.unwrap();
    assert_ne!(other, v.pane);
    assert!(matches!(
        v.queue.recv(),
        Delivery::Command(Command::ConnectChecked { .. })
    ));
    v.app.ws.focus(v.pane);
    v.capture();
    let screen = Screen::default();
    paint(&screen, 27);
    let gate = v.queue.register_display(other);
    gate.activate(screen.id());
    v.state(other, Stage::Connected);
    v.events
        .send(Event::RdpScreen {
            pane: other,
            screen,
        })
        .unwrap();
    v.run(burst(), true, &expected());
    v.run(vec![], false, &[]);
}

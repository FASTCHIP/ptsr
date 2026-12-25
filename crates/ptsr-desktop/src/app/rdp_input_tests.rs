use super::*;
use egui::Event as E;
use ptsr_model::command_queue::{CommandReceiver, Delivery, DisplayGate, channel};

#[path = "rdp_input_matrix.rs"]
mod matrix;

const NONE: Modifiers = Modifiers::NONE;
const SHIFT: Modifiers = Modifiers::SHIFT;
const RIGHT: Key = Key::ShiftRight;
const LEFT: Key = Key::ShiftLeft;

struct Target(PaneId, Screen, DisplayGate);
struct Pair {
    app: PtsrApp,
    ctx: egui::Context,
    tx: Sender<Event>,
    queue: CommandReceiver,
    time: f64,
    rect: Rect,
}

fn pair() -> (Pair, Target, Target) {
    let (seed, _, _, _) = fixture_rdp();
    let (sink, queue) = channel(32);
    let (tx, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(sink, rx);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    tx.send(Event::Snapshot(seed.ws.snapshot.clone())).unwrap();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.settings.ui_scale_percent = 150;
    let mut p = Pair {
        app,
        ctx,
        tx,
        queue,
        time: 0.,
        rect: Rect::NOTHING,
    };
    p.app.pick_profile("rdp", true);
    let b = p.open();
    p.app.pick_profile("rdp", true);
    let a = p.open();
    assert_ne!(a.0, b.0);
    let shot = p.run(NONE, vec![]);
    assert_eq!(shot.pixels_per_point, 1.5);
    p.rect = image_rect(&shot);
    (p, a, b)
}

impl Pair {
    fn open(&mut self) -> Target {
        let id = self.app.ws.active.unwrap();
        assert!(self.app.ws.send(Command::SaveLayout("d1-open".into())));
        assert!(
            matches!(self.queue.recv(),Delivery::Command(Command::ConnectChecked{pane,..}) if pane==id)
        );
        let mut target = Target(id, Screen::default(), self.queue.register_display(id));
        self.state(&target, Stage::Connected);
        self.replace(&mut target);
        let shot = self.run(NONE, vec![]);
        self.rect = image_rect(&shot);
        self.expect(&target, &[]);
        target
    }
    fn state(&self, t: &Target, stage: Stage) {
        self.tx
            .send(Event::State {
                pane: t.0,
                stage,
                message: String::new(),
            })
            .unwrap();
    }
    fn attach(&self, t: &Target) {
        t.2.activate(t.1.id());
        self.tx
            .send(Event::RdpScreen {
                pane: t.0,
                screen: t.1.clone(),
            })
            .unwrap();
    }
    fn replace(&self, t: &mut Target) {
        let old = t.1.id();
        t.1 = Screen::default();
        assert!(t.1.id() != old);
        assert!(t.1.update(192, 108, &vec![1; 192 * 108 * 4]));
        self.attach(t);
    }
    fn run(&mut self, modifiers: Modifiers, events: Vec<E>) -> FullOutput {
        self.time += 0.1;
        self.ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100., 720.))),
                time: Some(self.time),
                modifiers,
                events,
                ..Default::default()
            },
            |ui| self.app.show(ui),
        )
    }
    // Bound every read, including a negative assertion, with a FIFO marker.
    fn marker(&mut self) {
        assert!(self.app.ws.send(Command::SaveLayout("d1-end".into())));
    }
    #[track_caller]
    fn expect(&mut self, t: &Target, expected: &[Input]) {
        self.marker();
        let mut got = Vec::new();
        loop {
            let (delivery, binding) = self.queue.recv_framed();
            let bound = binding.map(|b| b.screen);
            match delivery {
                Delivery::Command(Command::SaveLayout(s)) if s == "d1-end" => break,
                Delivery::Command(Command::SaveLayout(_)) => {}
                Delivery::Command(Command::RdpInput { pane, events }) => {
                    assert_eq!(pane, t.0);
                    assert!(bound == Some(t.1.id()));
                    got.extend(events);
                }
                Delivery::Command(Command::RdpResize { pane, .. }) => {
                    assert_eq!(pane, t.0);
                    assert!(bound == Some(t.1.id()));
                }
                other => panic!("unexpected delivery {other:?}"),
            }
        }
        assert!(
            got == expected,
            "pane {} at {}: got {} events, expected {}",
            t.0,
            self.time,
            got.len(),
            expected.len()
        );
    }
    #[track_caller]
    fn check(&mut self, t: &Target, m: Modifiers, events: Vec<E>, expected: &[Input]) {
        self.run(m, events);
        self.expect(t, expected);
    }
    fn pos(&self) -> Pos2 {
        self.rect.min + self.rect.size() * 0.501
    }
    fn click(&self, m: Modifiers) -> Vec<E> {
        [true, false]
            .map(|pressed| E::PointerButton {
                pos: self.pos(),
                button: PointerButton::Middle,
                pressed,
                modifiers: m,
            })
            .into()
    }
    #[track_caller]
    fn capture(&mut self, t: &Target, m: Modifiers) {
        self.check(t, m, self.click(m), &buttons());
    }
    fn switch(&mut self, a: &Target, b: &Target, expected: &[Input]) {
        self.app.ws.focus(b.0);
        assert_eq!(self.app.ws.active, Some(b.0));
        self.expect(a, expected);
    }
}
fn clean(a: &Target, b: &Target) {
    assert_eq!(a.2.take_dropped(), 0);
    assert_eq!(b.2.take_dropped(), 0);
}
fn middle(down: bool, x: u16, y: u16) -> Input {
    Input::Button {
        which: RdpButton::Middle,
        down,
        x,
        y,
    }
}
fn buttons() -> [Input; 2] {
    [middle(true, 96, 54), middle(false, 96, 54)]
}
fn scan(code: u8, down: bool) -> Input {
    Input::Key {
        code,
        extended: false,
        down,
    }
}
fn scans(code: u8) -> [Input; 2] {
    [scan(code, true), scan(code, false)]
}
fn down(k: Key, m: Modifiers) -> E {
    key(k, k, true, m)
}
fn up(k: Key, m: Modifiers) -> E {
    key(k, k, false, m)
}
fn tap(k: Key, m: Modifiers) -> Vec<E> {
    vec![down(k, m), up(k, m)]
}
fn repeated(k: Key, physical: Key, modifiers: Modifiers) -> E {
    E::Key {
        key: k,
        physical_key: Some(physical),
        pressed: true,
        repeat: true,
        modifiers,
    }
}

fn modified_click(p: &mut Pair, t: &Target) {
    let [press, release] = buttons();
    p.check(
        t,
        SHIFT,
        p.click(SHIFT),
        &[scan(0x2a, true), press, release],
    );
    p.check(t, NONE, vec![], &[scan(0x2a, false)]);
}
#[test]
fn d1_precapture_local_click_and_release_before_switch() {
    for switch in [false, true] {
        let (mut p, a, b) = pair();
        p.check(&a, SHIFT, vec![], &[]);
        if switch {
            p.check(&a, NONE, vec![], &[]);
            p.switch(&a, &b, &[]);
            modified_click(&mut p, &b);
        } else {
            modified_click(&mut p, &a);
        }
        clean(&a, &b);
    }
}
fn local_modal_hold(switch: bool) {
    for released in [false, true] {
        let (mut p, a, b) = pair();
        p.app.dialog = Some(Dialog::About);
        p.check(&a, NONE, vec![key(Key::W, Key::S, true, NONE)], &[]);
        if released {
            p.check(&a, NONE, vec![up(Key::S, NONE)], &[]);
        }
        p.app.dialog = None;
        let target = if switch {
            p.switch(&a, &b, &[]);
            &b
        } else {
            &a
        };
        p.check(target, NONE, vec![], &[]);
        p.capture(target, NONE);
        if !released {
            p.check(target, NONE, tap(Key::S, NONE), &[]);
        }
        p.check(target, NONE, tap(Key::S, NONE), &scans(0x1f));
        clean(&a, &b);
    }
}

fn modal_repress(switch: bool) {
    for waiting in [false, true] {
        for release_last in [false, true] {
            let (mut p, mut a, b) = pair();
            if waiting {
                p.state(&a, Stage::Connecting);
            }
            p.app.dialog = Some(Dialog::About);
            p.check(&a, NONE, vec![down(Key::S, NONE)], &[]);
            let mut events = vec![up(Key::S, NONE), key(Key::W, Key::S, true, NONE)];
            if release_last {
                events.push(key(Key::W, Key::S, false, NONE));
            }
            p.check(&a, NONE, events, &[]);
            p.app.dialog = None;
            if waiting {
                p.state(&a, Stage::Connected);
                p.replace(&mut a);
                p.check(&a, NONE, vec![], &[]);
            }
            let target = if switch {
                p.switch(&a, &b, &[]);
                &b
            } else {
                &a
            };
            p.check(target, NONE, vec![], &[]);
            p.capture(target, NONE);
            if !release_last {
                p.check(target, NONE, tap(Key::S, NONE), &[]);
            }
            p.check(target, NONE, tap(Key::S, NONE), &scans(0x1f));
            clean(&a, &b);
        }
    }
}

#[test]
fn d1_modal_up_then_down_same_frame_stays_local_after_switch() {
    modal_repress(true);
}

#[test]
fn d1_modal_up_then_down_same_frame_stays_local_after_refocus() {
    modal_repress(false);
}

#[test]
fn d1_modal_hold_cannot_cross_to_neighbor() {
    local_modal_hold(true);
}

#[test]
fn d1_modal_hold_cannot_enter_recaptured_image() {
    local_modal_hold(false);
}

#[test]
fn d1_precapture_blocked_and_hidden_do_not_start_holds() {
    let (mut p, a, b) = pair();
    p.app.dialog = Some(Dialog::About);
    p.check(&a, SHIFT, vec![], &[]);
    p.app.dialog = None;
    p.switch(&a, &b, &[]);
    modified_click(&mut p, &b);
    clean(&a, &b);
}
#[test]
fn d1_precapture_generation_with_blocked_first_paint() {
    let (mut p, mut a, b) = pair();
    p.check(&a, SHIFT, vec![], &[]);
    p.replace(&mut a);
    p.app.dialog = Some(Dialog::About);
    p.check(&a, SHIFT, vec![], &[]);
    p.app.dialog = None;
    p.capture(&a, SHIFT);
    p.check(&a, NONE, vec![], &[]);
    p.check(&a, SHIFT, vec![], &[scan(0x2a, true)]);
    p.check(&a, NONE, vec![], &[scan(0x2a, false)]);
    clean(&a, &b);
}
#[test]
fn d1_precapture_known_right_does_not_block_left() {
    let (mut p, a, b) = pair();
    p.check(&a, SHIFT, vec![down(RIGHT, SHIFT)], &[]);
    p.switch(&a, &b, &[]);
    p.capture(&b, SHIFT);
    p.check(&b, SHIFT, tap(LEFT, SHIFT), &scans(0x2a));
    p.check(&b, NONE, vec![up(RIGHT, NONE)], &[]);
    clean(&a, &b);
}

fn finished(stage: Stage, early: bool) {
    let (mut p, a, b) = pair();
    p.capture(&a, NONE);
    p.check(&a, SHIFT, vec![down(RIGHT, SHIFT)], &[scan(0x36, true)]);
    p.state(&a, stage);
    p.check(&a, SHIFT, vec![], &[]);
    assert_eq!(p.app.ws.tab(a.0).unwrap().stage, stage);
    assert_eq!(p.app.ws.active, Some(a.0));
    if early {
        p.check(&a, NONE, vec![up(RIGHT, NONE)], &[]);
    }
    p.switch(&a, &b, &[]);
    p.capture(&b, if early { NONE } else { SHIFT });
    if !early {
        p.check(&b, NONE, vec![up(RIGHT, NONE)], &[]);
    }
    p.check(
        &b,
        NONE,
        vec![down(RIGHT, SHIFT), up(RIGHT, NONE)],
        &scans(0x36),
    );
    clean(&a, &b);
}
#[test]
fn d1_handoff_failed_keeps_right_shift_silent() {
    finished(Stage::Failed, false);
}
#[test]
fn d1_handoff_closed_keeps_right_shift_silent() {
    finished(Stage::Closed, false);
}
#[test]
fn d1_handoff_release_while_finished_allows_fresh_shift() {
    for stage in [Stage::Failed, Stage::Closed] {
        finished(stage, true);
    }
}

#[test]
fn d1_handoff_failed_chord_releases_independently_on_replaced_neighbor() {
    let (mut p, a, mut b) = pair();
    p.capture(&a, NONE);
    p.check(
        &a,
        SHIFT,
        vec![down(RIGHT, SHIFT), key(Key::W, Key::S, true, SHIFT)],
        &[scan(0x36, true), scan(0x1f, true)],
    );
    a.2.disconnect();
    p.state(&a, Stage::Failed);
    p.check(&a, SHIFT, vec![], &[]);
    p.switch(&a, &b, &[]);
    p.replace(&mut b);
    p.check(&b, SHIFT, vec![repeated(Key::S, Key::S, SHIFT)], &[]);
    p.capture(&b, SHIFT);
    // Releasing Shift must not make the still-held physical S a fresh press.
    p.check(&b, NONE, vec![up(RIGHT, NONE)], &[]);
    p.check(&b, NONE, tap(Key::S, NONE), &[]);
    p.check(&b, NONE, tap(Key::S, NONE), &scans(0x1f));
    p.check(
        &b,
        NONE,
        vec![down(RIGHT, SHIFT), up(RIGHT, NONE)],
        &scans(0x36),
    );
    clean(&a, &b);
}

fn through_home(release: bool) {
    let (mut p, a, b) = pair();
    p.capture(&a, NONE);
    p.check(
        &a,
        NONE,
        vec![key(Key::W, Key::S, true, NONE)],
        &[scan(0x1f, true)],
    );
    p.app.ws.set_active(None);
    p.expect(&a, &[scan(0x1f, false)]);
    let events = if release {
        vec![up(Key::S, NONE)]
    } else {
        vec![]
    };
    p.check(&a, NONE, events, &[]);
    assert_eq!(p.app.ws.active, None);
    p.app.pick_profile("rdp", true);
    let c = p.open();
    assert!(c.0 != a.0 && c.0 != b.0);
    p.capture(&c, NONE);
    if !release {
        p.check(&c, NONE, tap(Key::S, NONE), &[]);
    }
    p.check(&c, NONE, tap(Key::S, NONE), &scans(0x1f));
    clean(&a, &b);
    assert_eq!(c.2.take_dropped(), 0);
}

#[test]
fn d1_home_new_desktop_blocks_layout_repeat() {
    through_home(false);
}

#[test]
fn d1_home_release_allows_first_fresh_pair() {
    through_home(true);
}

#[test]
fn d1_home_last_tab_closed_keeps_only_trusted_releases() {
    let (mut p, a, b) = pair();
    p.capture(&a, NONE);
    p.check(
        &a,
        SHIFT,
        vec![down(RIGHT, SHIFT), key(Key::W, Key::S, true, SHIFT)],
        &[scan(0x36, true), scan(0x1f, true)],
    );
    for t in [&b, &a] {
        p.app.ws.close(t.0);
        assert!(p.app.ws.send(Command::SaveLayout("after-close".into())));
        assert!(matches!(p.queue.recv(), Delivery::Close { pane, .. } if pane == t.0));
        p.expect(t, &[]);
    }
    assert!(p.app.ws.tabs.is_empty());
    p.check(
        &a,
        NONE,
        vec![up(Key::S, NONE), up(RIGHT, NONE), E::WindowFocused(false)],
        &[],
    );
    p.app.pick_profile("rdp", true);
    let c = p.open();
    p.capture(&c, SHIFT);
    p.check(&c, SHIFT, tap(LEFT, SHIFT), &scans(0x2a));
    p.check(&c, NONE, vec![up(RIGHT, NONE)], &[]);
    p.check(&c, NONE, tap(Key::S, NONE), &[]);
    p.check(&c, NONE, tap(Key::S, NONE), &scans(0x1f));
    clean(&a, &b);
    assert_eq!(c.2.take_dropped(), 0);
}

#[test]
fn d1_local_terminal_layout_hold_cannot_enter_an_existing_desktop() {
    for released in [false, true] {
        let (mut p, a, b) = pair();
        p.app.ws.local();
        let local = p.app.ws.active.unwrap();
        assert!(
            matches!(p.queue.recv(), Delivery::Command(Command::OpenLocal { pane, .. }) if pane == local)
        );
        p.run(NONE, vec![key(Key::W, Key::S, true, NONE)]);
        if released {
            p.run(NONE, vec![up(Key::S, NONE)]);
        }
        p.marker();
        loop {
            match p.queue.recv() {
                Delivery::Command(Command::SaveLayout(s)) if s == "d1-end" => break,
                Delivery::Command(Command::SaveLayout(_)) => {}
                Delivery::Command(Command::Resize { pane, .. } | Command::Input { pane, .. })
                    if pane == local => {}
                _ => panic!("expected only local terminal or layout commands"),
            }
        }
        p.app.ws.focus(b.0);
        p.check(&b, NONE, vec![], &[]);
        p.capture(&b, NONE);
        if !released {
            p.check(&b, NONE, tap(Key::S, NONE), &[]);
        }
        p.check(&b, NONE, tap(Key::S, NONE), &scans(0x1f));
        clean(&a, &b);
    }
}

#[test]
fn d1_home_modifier_side_stays_local_until_its_own_release() {
    for existing in [false, true] {
        let (mut p, a, b) = pair();
        p.capture(&a, NONE);
        p.app.ws.set_active(None);
        p.expect(&a, &[]);
        p.check(&a, SHIFT, vec![down(RIGHT, SHIFT)], &[]);
        let c = if existing {
            p.app.ws.focus(b.0);
            p.check(&b, SHIFT, vec![], &[]);
            None
        } else {
            p.app.pick_profile("rdp", true);
            Some(p.open())
        };
        let target = c.as_ref().unwrap_or(&b);
        p.capture(target, SHIFT);
        p.check(target, SHIFT, tap(LEFT, SHIFT), &scans(0x2a));
        p.check(target, NONE, vec![up(RIGHT, NONE)], &[]);
        p.check(
            target,
            NONE,
            vec![down(RIGHT, SHIFT), up(RIGHT, NONE)],
            &scans(0x36),
        );
        clean(&a, &b);
        if let Some(c) = c {
            assert_eq!(c.2.take_dropped(), 0);
        }
    }
}

#[test]
fn d1_home_aggregate_modifiers_cannot_modify_the_first_remote_click() {
    for (held, code) in [
        (Modifiers::CTRL, 0x1d),
        (SHIFT, 0x2a),
        (Modifiers::ALT, 0x38),
    ] {
        for early_release in [false, true] {
            let (mut p, a, b) = pair();
            p.app.ws.set_active(None);
            p.expect(&a, &[]);
            p.check(&a, held, vec![], &[]);
            if early_release {
                p.check(&a, NONE, vec![], &[]);
            }
            p.app.ws.focus(b.0);
            let m = if early_release { NONE } else { held };
            p.check(&b, m, vec![], &[]);
            p.capture(&b, m);
            p.check(&b, NONE, vec![], &[]);
            p.check(&b, held, vec![], &[scan(code, true)]);
            p.check(&b, NONE, vec![], &[scan(code, false)]);
            clean(&a, &b);
        }
    }
}

#[test]
fn d1_old_size_click_is_not_reinterpreted_by_a_new_frame() {
    for (w, h) in [(96_u16, 54_u16), (384, 216)] {
        let (mut p, a, b) = pair();
        p.capture(&a, NONE);
        let mut stale = p.click(NONE);
        let pos = p.rect.max - egui::vec2(10., 10.);
        for event in &mut stale {
            if let E::PointerButton { pos: xy, .. } = event {
                *xy = pos;
            }
        }
        stale.insert(0, E::PointerMoved(pos));
        assert!(a.1.update(w, h, &vec![9; usize::from(w) * usize::from(h) * 4]));
        let shot = p.run(NONE, stale);
        p.expect(&a, &[]);
        p.rect = image_rect(&shot);
        p.check(
            &a,
            NONE,
            p.click(NONE),
            &[middle(true, w / 2, h / 2), middle(false, w / 2, h / 2)],
        );
        clean(&a, &b);
    }
}

#[test]
fn d1_resize_only_releases_a_previously_held_button_once() {
    let (mut p, a, b) = pair();
    p.capture(&a, NONE);
    let pos = p.pos();
    p.check(
        &a,
        NONE,
        vec![mouse(pos, PointerButton::Middle, true)],
        &[middle(true, 96, 54)],
    );
    assert!(a.1.update(64, 36, &vec![9; 64 * 36 * 4]));
    p.check(
        &a,
        NONE,
        vec![
            E::PointerMoved(p.rect.min),
            mouse(p.rect.min, PointerButton::Middle, false),
        ],
        &[middle(false, 63, 35)],
    );
    p.check(
        &a,
        NONE,
        vec![mouse(pos, PointerButton::Middle, false)],
        &[],
    );
    clean(&a, &b);
}

fn simultaneous_positions(switch: bool) {
    for first_up in [false, true] {
        let (mut p, a, b) = pair();
        p.capture(&a, NONE);
        p.check(
            &a,
            NONE,
            vec![key(Key::W, Key::S, true, NONE)],
            &[scan(0x1f, true)],
        );
        let next = if switch {
            p.switch(&a, &b, &[scan(0x1f, false)]);
            p.check(&b, NONE, vec![], &[]);
            p.capture(&b, NONE);
            &b
        } else {
            &a
        };
        p.check(next, NONE, vec![down(Key::W, NONE)], &[scan(0x11, true)]);
        let old = if switch {
            vec![]
        } else {
            vec![scan(0x1f, false)]
        };
        if first_up {
            p.check(next, NONE, vec![up(Key::S, NONE)], &old);
        }
        p.check(
            next,
            NONE,
            vec![repeated(Key::W, Key::W, NONE), up(Key::W, NONE)],
            &scans(0x11),
        );
        if !first_up {
            p.check(next, NONE, vec![up(Key::S, NONE)], &old);
        }
        p.check(next, NONE, tap(Key::W, NONE), &scans(0x11));
        p.check(next, NONE, tap(Key::S, NONE), &scans(0x1f));
        clean(&a, &b);
    }
}

#[test]
fn d1_overlapping_physical_positions_with_one_logical_name() {
    simultaneous_positions(false);
}

#[test]
fn d1_foreign_hold_cannot_mask_a_different_physical_position() {
    simultaneous_positions(true);
}

#[test]
fn d1_fresh_physical_key_after_release_with_a_different_name() {
    for switch in [false, true] {
        let (mut p, a, b) = pair();
        p.capture(&a, NONE);
        p.check(
            &a,
            NONE,
            vec![key(Key::W, Key::S, true, NONE)],
            &[scan(0x1f, true)],
        );
        p.check(&a, NONE, vec![up(Key::S, NONE)], &[scan(0x1f, false)]);
        let next = if switch {
            p.switch(&a, &b, &[]);
            p.check(&b, NONE, vec![], &[]);
            p.capture(&b, NONE);
            &b
        } else {
            &a
        };
        p.check(next, NONE, tap(Key::W, NONE), &scans(0x11));
        p.check(next, NONE, tap(Key::S, NONE), &scans(0x1f));
        clean(&a, &b);
    }
}

#[test]
fn d1_intermediate_layout_repeat_cannot_block_a_fresh_press() {
    let (mut p, a, b) = pair();
    p.capture(&a, NONE);
    p.check(&a, NONE, vec![down(Key::S, NONE)], &[scan(0x1f, true)]);
    for k in [Key::W, Key::Z] {
        p.check(
            &a,
            NONE,
            vec![repeated(k, Key::S, NONE)],
            &[scan(0x1f, true)],
        );
    }
    p.check(&a, NONE, vec![up(Key::S, NONE)], &[scan(0x1f, false)]);
    for k in [Key::W, Key::Z] {
        p.check(
            &a,
            NONE,
            vec![key(k, Key::S, true, NONE), key(k, Key::S, false, NONE)],
            &scans(0x1f),
        );
    }
    clean(&a, &b);
}

#[test]
fn d1_first_wheel_after_new_size_has_an_anchor_without_a_move() {
    for fraction in [false, true] {
        let (mut p, a, b) = pair();
        p.capture(&a, NONE);
        assert!(a.1.update(96, 54, &vec![9; 96 * 54 * 4]));
        let wheel = |points: f32| E::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0., points),
            phase: egui::TouchPhase::Move,
            modifiers: NONE,
        };
        p.check(&a, NONE, vec![wheel(40.)], &[]);
        if fraction {
            p.check(&a, NONE, vec![wheel(0.2)], &[]);
        }
        p.check(
            &a,
            NONE,
            vec![wheel(if fraction { 0.2 } else { 40. })],
            &[Input::Wheel {
                horizontal: false,
                delta: if fraction { 1 } else { 120 },
                x: 48,
                y: 27,
            }],
        );
        clean(&a, &b);
    }
}

#[test]
fn d1_resize_release_obeys_the_button_modifier_snapshot() {
    for final_mask in [NONE, SHIFT] {
        let (mut p, a, b) = pair();
        p.capture(&a, NONE);
        p.check(
            &a,
            NONE,
            vec![mouse(p.pos(), PointerButton::Middle, true)],
            &[middle(true, 96, 54)],
        );
        assert!(a.1.update(64, 36, &vec![9; 64 * 36 * 4]));
        let mut want = vec![scan(0x2a, true), middle(false, 63, 35)];
        if final_mask == NONE {
            want.push(scan(0x2a, false));
        }
        p.check(
            &a,
            final_mask,
            vec![E::PointerButton {
                pos: p.pos(),
                button: PointerButton::Middle,
                pressed: false,
                modifiers: SHIFT,
            }],
            &want,
        );
        if final_mask == SHIFT {
            p.check(&a, NONE, vec![], &[scan(0x2a, false)]);
        }
        clean(&a, &b);
    }
}

#[test]
fn d1_layout_returns_after_intervening_taps_at_same_position() {
    for switch in [false, true] {
        let (mut p, a, b) = pair();
        p.capture(&a, NONE);
        let w = |pressed| key(Key::W, Key::S, pressed, NONE);
        p.check(&a, NONE, vec![w(true)], &[scan(0x1f, true)]);
        p.check(&a, NONE, vec![up(Key::S, NONE)], &[scan(0x1f, false)]);
        for _ in 0..2 {
            p.check(&a, NONE, tap(Key::S, NONE), &scans(0x1f));
        }
        let target = if switch {
            p.switch(&a, &b, &[]);
            p.check(&b, NONE, vec![], &[]);
            p.capture(&b, NONE);
            &b
        } else {
            &a
        };
        p.check(target, NONE, vec![w(true), w(false)], &scans(0x1f));
        p.check(target, NONE, tap(Key::S, NONE), &scans(0x1f));
        clean(&a, &b);
    }
}

#[test]
fn d1_owned_repeat_synchronizes_aggregate_before_the_scan() {
    for (held, code) in [
        (SHIFT, 0x2a),
        (Modifiers::CTRL, 0x1d),
        (Modifiers::ALT, 0x38),
    ] {
        let (mut p, a, b) = pair();
        p.capture(&a, NONE);
        p.check(&a, NONE, vec![down(Key::A, NONE)], &[scan(0x1e, true)]);
        p.check(
            &a,
            NONE,
            vec![repeated(Key::A, Key::A, held), up(Key::A, NONE)],
            &[
                scan(code, true),
                scan(0x1e, true),
                scan(code, false),
                scan(0x1e, false),
            ],
        );
        p.check(&a, NONE, vec![down(Key::A, NONE)], &[scan(0x1e, true)]);
        p.check(
            &a,
            held,
            vec![repeated(Key::A, Key::A, held)],
            &[scan(code, true), scan(0x1e, true)],
        );
        p.check(
            &a,
            NONE,
            vec![up(Key::A, NONE)],
            &[scan(code, false), scan(0x1e, false)],
        );
        clean(&a, &b);
    }
}

#[test]
fn d1_home_held_position_changes_logical_key_before_release() {
    for existing in [false, true] {
        for released_locally in [false, true] {
            let (mut p, a, b) = pair();
            p.capture(&a, NONE);
            let w = |pressed| key(Key::W, Key::S, pressed, NONE);
            p.check(&a, NONE, vec![w(true)], &[scan(0x1f, true)]);
            p.app.ws.set_active(None);
            p.expect(&a, &[scan(0x1f, false)]);
            p.check(&a, NONE, vec![up(Key::S, NONE)], &[]);
            p.check(&a, NONE, vec![w(true)], &[]);
            if released_locally {
                p.check(&a, NONE, vec![w(false)], &[]);
            }
            let c = if existing {
                p.app.ws.focus(b.0);
                p.check(&b, NONE, vec![], &[]);
                None
            } else {
                p.app.pick_profile("rdp", true);
                Some(p.open())
            };
            let target = c.as_ref().unwrap_or(&b);
            p.capture(target, NONE);
            if !released_locally {
                // Key::S on physical S: egui does not have to flag the repeat.
                p.check(target, NONE, tap(Key::S, NONE), &[]);
            }
            p.check(target, NONE, tap(Key::S, NONE), &scans(0x1f));
            clean(&a, &b);
            if let Some(c) = c {
                assert_eq!(c.2.take_dropped(), 0);
            }
        }
    }
}

#[test]
fn d1_home_physical_up_then_return_to_original_layout() {
    original_layout(false);
}

#[test]
fn d1_home_local_press_cannot_authorize_a_repeat_on_new_desktop() {
    original_layout(true);
}

fn original_layout(local_press: bool) {
    let (mut p, a, b) = pair();
    p.capture(&a, NONE);
    let w = |pressed| key(Key::W, Key::S, pressed, NONE);
    p.check(&a, NONE, vec![w(true)], &[scan(0x1f, true)]);
    p.app.ws.set_active(None);
    p.expect(&a, &[scan(0x1f, false)]);
    p.check(&a, NONE, vec![up(Key::S, NONE)], &[]);
    if local_press {
        p.check(&a, NONE, vec![w(true)], &[]);
    }
    p.app.pick_profile("rdp", true);
    let c = p.open();
    p.capture(&c, NONE);
    if local_press {
        p.check(
            &c,
            NONE,
            vec![repeated(Key::W, Key::S, NONE), w(false)],
            &[],
        );
    }
    p.check(&c, NONE, vec![w(true), w(false)], &scans(0x1f));
    clean(&a, &b);
    assert_eq!(c.2.take_dropped(), 0);
}

#[test]
fn d1_home_click_and_release_in_same_frame() {
    let (mut p, a, b) = pair();
    p.capture(&a, NONE);
    p.check(&a, NONE, vec![down(Key::S, NONE)], &[scan(0x1f, true)]);
    let shot = p.run(NONE, vec![]);
    let home = label(&shot, "⌂ Главная");
    p.check(&a, NONE, vec![E::PointerMoved(home)], &[]);
    p.check(
        &a,
        NONE,
        vec![
            mouse(home, PointerButton::Primary, true),
            mouse(home, PointerButton::Primary, false),
            up(Key::S, NONE),
        ],
        &[scan(0x1f, false)],
    );
    assert_eq!(p.app.ws.active, None);
    p.app.ws.focus(a.0);
    p.check(&a, NONE, vec![], &[]);
    p.capture(&a, NONE);
    p.check(&a, NONE, tap(Key::S, NONE), &scans(0x1f));
    clean(&a, &b);
}

fn layout_repeat(p: &mut Pair, t: &Target) {
    p.capture(t, NONE);
    p.check(t, NONE, tap(Key::S, NONE), &[]);
    p.check(t, NONE, tap(Key::S, NONE), &scans(0x1f));
}
#[test]
fn d1_handoff_live_before_capture_ignores_layout_repeat() {
    let (mut p, a, b) = pair();
    p.check(&a, NONE, vec![key(Key::W, Key::S, true, NONE)], &[]);
    for t in [&a, &b] {
        assert_eq!(p.app.ws.tab(t.0).unwrap().stage, Stage::Connected);
    }
    p.switch(&a, &b, &[]);
    layout_repeat(&mut p, &b);
    clean(&a, &b);
}
fn press_after_end(retry: bool) {
    for stage in [Stage::Failed, Stage::Closed] {
        for released in [false, true] {
            let (mut p, a, b) = pair();
            p.capture(&a, NONE);
            p.state(&a, stage);
            p.check(&a, NONE, vec![], &[]);
            assert_eq!(p.app.ws.tab(a.0).unwrap().stage, stage);
            // The press starts after the old receiver has gone away.
            p.check(&a, NONE, vec![key(Key::W, Key::S, true, NONE)], &[]);
            if released {
                p.check(&a, NONE, vec![up(Key::S, NONE)], &[]);
            }
            let fresh = if retry {
                p.app.ws.reconnect_rdp(a.0);
                Some(p.open())
            } else {
                p.switch(&a, &b, &[]);
                p.check(&b, NONE, vec![], &[]);
                None
            };
            let target = fresh.as_ref().unwrap_or(&b);
            assert_ne!(target.0, a.0);
            p.capture(target, NONE);
            if !released {
                p.check(target, NONE, tap(Key::S, NONE), &[]);
            }
            p.check(target, NONE, tap(Key::S, NONE), &scans(0x1f));
            clean(&a, &b);
            if let Some(fresh) = fresh {
                assert_eq!(fresh.2.take_dropped(), 0);
            }
        }
    }
}

#[test]
fn d1_after_end_neighbor_blocks_a_new_local_hold() {
    press_after_end(false);
}

#[test]
fn d1_after_end_manual_retry_blocks_a_new_local_hold() {
    press_after_end(true);
}

#[test]
fn d1_handoff_retry_cannot_replay_held_position() {
    let (mut p, a, b) = pair();
    p.capture(&a, NONE);
    p.check(
        &a,
        NONE,
        vec![key(Key::W, Key::S, true, NONE)],
        &[scan(0x1f, true)],
    );
    p.state(&a, Stage::Failed);
    p.check(&a, NONE, vec![], &[]);
    p.app.ws.reconnect_rdp(a.0);
    let fresh = p.open();
    assert_ne!(a.0, fresh.0);
    layout_repeat(&mut p, &fresh);
    clean(&a, &b);
    assert_eq!(fresh.2.take_dropped(), 0);
}
#[test]
fn d1_authenticating_local_hold_survives_the_first_image() {
    let (mut p, mut a, b) = pair();
    p.state(&a, Stage::Connecting);
    p.state(&a, Stage::Authenticating);
    p.check(&a, NONE, vec![key(Key::W, Key::S, true, NONE)], &[]);
    assert_eq!(p.app.ws.tab(a.0).unwrap().stage, Stage::Authenticating);
    p.state(&a, Stage::Connected);
    p.replace(&mut a);
    p.check(&a, NONE, vec![], &[]);
    layout_repeat(&mut p, &a);
    clean(&a, &b);
}

#[test]
fn d1_boundary_connecting_layout_repeat() {
    let (mut p, mut a, b) = pair();
    p.state(&a, Stage::Connecting);
    let blank = p.run(NONE, vec![key(Key::W, Key::S, true, NONE)]);
    assert_eq!(p.app.ws.tab(a.0).unwrap().stage, Stage::Connecting);
    assert!(node(&blank, "Удалённый рабочий стол").is_none());
    p.expect(&a, &[]);
    p.state(&a, Stage::Connected);
    p.replace(&mut a);
    p.check(&a, NONE, vec![], &[]);
    p.check(&a, NONE, tap(Key::D, NONE), &[]);
    layout_repeat(&mut p, &a);
    clean(&a, &b);
}
fn boundary(inherited: bool) {
    let (mut p, a, mut b) = pair();
    if inherited {
        p.capture(&a, NONE);
        p.check(&a, SHIFT, vec![down(RIGHT, SHIFT)], &[scan(0x36, true)]);
        p.switch(&a, &b, &[scan(0x36, false)]);
    } else {
        p.switch(&a, &b, &[]);
    }
    p.replace(&mut b);
    let first = if inherited { LEFT } else { RIGHT };
    p.check(&b, SHIFT, vec![down(first, SHIFT)], &[]);
    p.capture(&b, SHIFT);
    if inherited {
        p.check(&b, SHIFT, vec![up(RIGHT, SHIFT)], &[]);
    } else {
        p.check(&b, SHIFT, tap(LEFT, SHIFT), &scans(0x2a));
    }
    p.check(&b, NONE, vec![up(first, NONE)], &[]);
    for (side, code) in [(LEFT, 0x2a), (RIGHT, 0x36)] {
        p.check(
            &b,
            NONE,
            vec![down(side, SHIFT), up(side, NONE)],
            &scans(code),
        );
    }
    clean(&a, &b);
}
#[test]
fn d1_boundary_both_shifts_stay_silent() {
    boundary(true);
}
#[test]
fn d1_boundary_first_right_keeps_live_left_free() {
    boundary(false);
}

#[test]
fn matrix_a_b_hold_modifier_across_switch_and_ignore_repeats_around_first_show() {
    let (mut p, a, mut b) = pair();
    p.capture(&a, NONE);
    p.switch(&a, &b, &[]);
    p.capture(&b, NONE);
    p.switch(&b, &a, &[]);
    p.capture(&a, NONE);
    p.check(
        &a,
        SHIFT,
        vec![down(LEFT, SHIFT), down(Key::A, SHIFT)],
        &[scan(0x2a, true), scan(0x1e, true)],
    );
    p.switch(&a, &b, &[scan(0x1e, false), scan(0x2a, false)]);
    p.replace(&mut b);
    let repeats = || vec![repeated(LEFT, LEFT, SHIFT), repeated(Key::A, Key::A, SHIFT)];
    p.check(&b, SHIFT, repeats(), &[]);
    p.check(&b, SHIFT, repeats(), &[]);
    p.capture(&b, SHIFT);
    p.check(&b, SHIFT, repeats(), &[]);
    p.check(&b, NONE, vec![up(LEFT, NONE), up(Key::A, NONE)], &[]);
    p.check(&b, NONE, tap(Key::B, NONE), &scans(0x30));
    clean(&a, &b);
}
#[test]
fn input_from_two_connected_rdp_tabs_never_crosses_the_focused_pane() {
    let (mut p, a, b) = pair();
    for (target, k, code) in [(&a, Key::A, 0x1e), (&b, Key::S, 0x1f)] {
        p.app.ws.focus(target.0);
        p.check(target, NONE, vec![], &[]);
        let pos = p.pos();
        let events = [true, false].map(|pressed| mouse(pos, PointerButton::Primary, pressed));
        let expected = [true, false].map(|down| Input::Button {
            which: RdpButton::Left,
            down,
            x: 96,
            y: 54,
        });
        p.check(target, NONE, events.into(), &expected);
        p.check(target, NONE, tap(k, NONE), &scans(code));
    }
    clean(&a, &b);
}
fn aggregate(m: Modifiers, code: u8) {
    let (mut p, a, b) = pair();
    p.check(&a, m, vec![], &[]);
    p.switch(&a, &b, &[]);
    p.capture(&b, m);
    p.check(&b, NONE, vec![], &[]);
    p.check(&b, m, vec![], &[scan(code, true)]);
    p.check(&b, NONE, vec![], &[scan(code, false)]);
    clean(&a, &b);
}
#[test]
fn d1_precapture_shift_switch() {
    aggregate(SHIFT, 0x2a);
}
#[test]
fn d1_precapture_ctrl_switch() {
    aggregate(Modifiers::CTRL, 0x1d);
}
#[test]
fn d1_precapture_alt_switch() {
    aggregate(Modifiers::ALT, 0x38);
}

#[test]
fn d4_display_release_in_publication_gap_rearms_only_after_attach() {
    use ptsr_model::rdp::display::Layout;
    for released in [true, false] {
        let (mut p, a, b) = pair();
        p.capture(&a, NONE);
        p.check(&a, NONE, vec![down(Key::A, NONE)], &[scan(0x1e, true)]);
        let before = a.1.id();
        let layout = Layout::single(800, 600);
        a.1.replace_layout(layout).unwrap();
        assert!(a.1.id() != before);
        a.2.activate(a.1.id());
        // The worker has replaced the surface, but the window has not
        // received RdpScreen yet. A physical release is strictly local.
        p.check(
            &a,
            NONE,
            if released {
                vec![up(Key::A, NONE)]
            } else {
                vec![repeated(Key::A, Key::A, NONE)]
            },
            &[],
        );
        assert!(a.1.update(800, 600, &[2, 3, 4, 255].repeat(800 * 600)));
        p.attach(&a);
        let shot = p.run(NONE, vec![]);
        p.rect = image_rect(&shot);
        p.expect(&a, &[]);
        let click = |down| middle(down, 400, 300);
        p.check(&a, NONE, p.click(NONE), &[click(true), click(false)]);
        if !released {
            p.check(
                &a,
                NONE,
                vec![repeated(Key::A, Key::A, NONE), up(Key::A, NONE)],
                &[],
            );
        }
        p.check(&a, NONE, tap(Key::A, NONE), &scans(0x1e));
        clean(&a, &b);
    }
}

#[test]
fn d1_stale_release_and_resize_never_bind_new_screen() {
    let (mut p, mut a, b) = pair();
    p.capture(&a, NONE);
    p.check(
        &a,
        SHIFT,
        vec![key(RIGHT, RIGHT, true, SHIFT)],
        &[scan(0x36, true)],
    );
    clean(&a, &b);
    a.1 = Screen::default();
    a.2.activate(a.1.id());
    p.check(&a, NONE, vec![key(RIGHT, RIGHT, false, NONE)], &[]);
    assert!(a.2.take_dropped() > 0);
    p.app.ws.send_rdp_resize(a.0, 800, 600);
    p.marker();
    assert!(matches!(p.queue.recv(), Delivery::Command(Command::SaveLayout(s)) if s == "d1-end"));
    assert_eq!(a.2.take_dropped(), 1);
    assert!(a.1.update(192, 108, &vec![1; 192 * 108 * 4]));
    p.attach(&a);
    p.check(&a, NONE, vec![], &[]);
    assert!(p.app.ws.send_rdp_resize(a.0, 800, 600));
    p.marker();
    let (delivery, bound) = p.queue.recv_bound();
    assert!(matches!(delivery, Delivery::Command(Command::RdpResize {
        pane, width: 800, height: 600
    }) if pane == a.0));
    assert!(bound == Some(a.1.id()));
    assert!(matches!(p.queue.recv(), Delivery::Command(Command::SaveLayout(s)) if s == "d1-end"));
    p.check(
        &a,
        NONE,
        vec![key(LEFT, LEFT, true, SHIFT), key(LEFT, LEFT, false, NONE)],
        &scans(0x2a),
    );
    clean(&a, &b);
}

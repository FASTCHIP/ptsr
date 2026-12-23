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

use super::*;

fn wheel(modifiers: Modifiers) -> E {
    E::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: Vec2::splat(0.2),
        phase: egui::TouchPhase::Move,
        modifiers,
    }
}
fn scroll(x: u16, y: u16) -> [Input; 2] {
    [(false, 1), (true, -1)].map(|(horizontal, delta)| Input::Wheel {
        horizontal,
        delta,
        x,
        y,
    })
}

#[test]
fn d1_focus_edge_drag_and_layout_repeat() {
    for stage in [Stage::Failed, Stage::Closed, Stage::Connected] {
        let (mut p, a, b) = pair();
        let pos = p.pos();
        p.check(
            &a,
            NONE,
            vec![
                mouse(pos, PointerButton::Middle, true),
                down(Key::A, NONE),
                wheel(NONE),
            ],
            &[middle(true, 96, 54), scan(0x1e, true)],
        );
        let releases = [scan(0x1e, false), middle(false, 63, 47)];
        let expected: &[Input] = if stage == Stage::Connected {
            assert!(a.1.update(64, 48, &vec![0; 64 * 48 * 4]));
            &releases
        } else {
            p.state(&a, stage);
            &[]
        };
        p.check(
            &a,
            NONE,
            vec![
                key(Key::W, Key::S, true, NONE),
                up(Key::A, NONE),
                E::WindowFocused(false),
                key(Key::Z, Key::D, true, NONE),
            ],
            expected,
        );
        let fresh = if stage == Stage::Failed {
            p.app.ws.reconnect_rdp(a.0);
            Some(p.open())
        } else {
            p.switch(&a, &b, &[]);
            None
        };
        let t = fresh.as_ref().unwrap_or(&b);
        assert_ne!(t.0, a.0);
        p.check(
            t,
            NONE,
            vec![
                E::WindowFocused(true),
                mouse(pos, PointerButton::Middle, false),
            ],
            &[],
        );
        p.capture(t, NONE);
        p.check(t, NONE, vec![wheel(NONE)], &[]);
        p.check(t, NONE, vec![wheel(NONE)], &scroll(96, 54));
        p.check(t, NONE, tap(Key::A, NONE), &[]);
        p.check(t, NONE, tap(Key::S, NONE), &[]);
        p.check(t, NONE, tap(Key::D, NONE), &scans(0x20));
        p.check(t, NONE, tap(Key::S, NONE), &scans(0x1f));
        p.check(t, NONE, tap(Key::A, NONE), &scans(0x1e));
        clean(&a, &b);
        assert_eq!(t.2.take_dropped(), 0);
    }
}

#[test]
fn d1_focus_edge_local_and_modal_holds() {
    for home in [true, false] {
        let (mut p, a, b) = pair();
        if home {
            p.app.ws.set_active(None);
        } else {
            p.app.dialog = Some(Dialog::About);
        }
        p.check(
            &a,
            NONE,
            vec![
                down(RIGHT, SHIFT),
                key(Key::W, Key::S, true, SHIFT),
                E::WindowFocused(false),
            ],
            &[],
        );
        p.app.dialog = None;
        p.switch(&a, &b, &[]);
        p.check(&b, SHIFT, vec![E::WindowFocused(true)], &[]);
        p.capture(&b, SHIFT);
        p.check(&b, SHIFT, tap(Key::S, SHIFT), &[]);
        p.check(&b, SHIFT, tap(LEFT, SHIFT), &scans(0x2a));
        p.check(&b, NONE, vec![up(RIGHT, NONE)], &[]);
        p.check(&b, NONE, tap(Key::S, NONE), &scans(0x1f));
        clean(&a, &b);
    }
}

#[derive(PartialEq)]
enum Route {
    Live,
    Replace,
    Waiting,
    Aggregate,
    Close,
}
#[test]
fn d1_layout_drag_switch_to_live_neighbor() {
    drag(Route::Live);
}
#[test]
fn d1_layout_drag_switch_to_replaced_neighbor() {
    drag(Route::Replace);
    drag(Route::Waiting);
}
#[test]
fn d1_layout_drag_aggregate_switch_and_close() {
    drag(Route::Aggregate);
    drag(Route::Close);
}

fn drag(route: Route) {
    let (mut p, a, mut b) = pair();
    let aggregate = matches!(route, Route::Aggregate | Route::Close);
    let logical = if route == Route::Live { Key::A } else { Key::Q };
    let pos = p.pos();
    let mut start = vec![
        mouse(pos, PointerButton::Middle, true),
        key(logical, Key::A, true, SHIFT),
        E::Text("Ф".into()),
        E::PointerMoved(p.rect.max + Vec2::splat(20.)),
    ];
    if !aggregate {
        start.insert(1, down(RIGHT, SHIFT));
    }
    p.check(
        &a,
        SHIFT,
        start,
        &[
            middle(true, 96, 54),
            scan(if aggregate { 0x2a } else { 0x36 }, true),
            scan(0x1e, true),
            Input::Move { x: 191, y: 107 },
        ],
    );
    p.check(
        &a,
        SHIFT,
        vec![E::PointerMoved(pos), wheel(SHIFT)],
        &[Input::Move { x: 96, y: 54 }],
    );
    assert!(a.1.update(64, 48, &vec![0; 64 * 48 * 4]));
    let release = middle(false, 63, 47);
    if route == Route::Close {
        p.app.ws.close(a.0);
        assert!(p.app.ws.send(Command::SaveLayout("after-close".into())));
        assert!(matches!(p.queue.recv(),Delivery::Close{pane,input_rejected:false} if pane==a.0));
    } else if aggregate {
        p.switch(&a, &b, &[scan(0x1e, false), release, scan(0x2a, false)]);
    } else {
        p.switch(&a, &b, &[scan(0x1e, false), scan(0x36, false), release]);
    }
    assert_eq!(p.app.ws.active, Some(b.0));
    let mut stale = vec![E::PointerButton {
        pos,
        button: PointerButton::Middle,
        pressed: false,
        modifiers: SHIFT,
    }];
    let replaced = matches!(route, Route::Replace | Route::Waiting);
    if replaced {
        b.1 = Screen::default();
        p.attach(&b);
        let old = key(Key::W, Key::S, true, SHIFT);
        if route == Route::Waiting {
            let blank = p.run(SHIFT, vec![old]);
            assert!(node(&blank, "Удалённый рабочий стол").is_none());
            p.expect(&b, &[]);
        } else {
            stale.push(old);
        }
        assert!(b.1.update(192, 108, &vec![1; 192 * 108 * 4]));
        stale.extend([
            mouse(pos, PointerButton::Primary, true),
            mouse(pos, PointerButton::Primary, false),
            wheel(SHIFT),
        ]);
    }
    let shot = p.run(SHIFT, stale);
    p.expect(&b, &[]);
    p.rect = image_rect(&shot);
    let mut click = p.click(SHIFT);
    click.extend([
        repeated(Key::A, Key::A, SHIFT),
        E::Text("A".into()),
        wheel(SHIFT),
    ]);
    p.check(&b, SHIFT, click, &buttons());
    if replaced {
        p.check(
            &b,
            SHIFT,
            vec![repeated(Key::S, Key::S, SHIFT), up(Key::S, SHIFT)],
            &[],
        );
        p.check(
            &b,
            SHIFT,
            vec![
                down(Key::S, SHIFT),
                repeated(Key::Z, Key::S, SHIFT),
                key(Key::Z, Key::S, false, SHIFT),
            ],
            &[scan(0x1f, true), scan(0x1f, true), scan(0x1f, false)],
        );
        p.check(&b, SHIFT, tap(Key::S, SHIFT), &scans(0x1f));
    }
    p.check(&b, SHIFT, vec![wheel(SHIFT)], &scroll(96, 54));
    let mut releases = vec![up(Key::A, SHIFT)];
    if !aggregate {
        p.check(&b, SHIFT, tap(LEFT, SHIFT), &scans(0x2a));
        releases.push(up(RIGHT, NONE));
    }
    p.check(&b, NONE, releases, &[]);
    p.check(
        &b,
        NONE,
        vec![
            down(RIGHT, SHIFT),
            down(Key::A, SHIFT),
            E::Text("A".into()),
            up(Key::A, SHIFT),
            up(RIGHT, NONE),
        ],
        &[
            scan(0x36, true),
            scan(0x1e, true),
            scan(0x1e, false),
            scan(0x36, false),
        ],
    );
    clean(&a, &b);
}

#[test]
fn delayed_release_keeps_the_painted_size_until_dequeue() {
    let (mut p, a, b) = pair();
    assert!(a.1.update(1280, 720, &vec![1; 1280 * 720 * 4]));
    let shot = p.run(NONE, vec![]);
    let rect = image_rect(&shot);
    p.expect(&a, &[]);
    let pos = rect.min + rect.size() * Vec2::new(1100.5 / 1280., 650.5 / 720.);
    let ctrl = |down| Input::Key {
        code: 0x1d,
        extended: true,
        down,
    };
    p.check(
        &a,
        NONE,
        vec![
            mouse(pos, PointerButton::Middle, true),
            down(Key::ControlRight, Modifiers::CTRL),
        ],
        &[middle(true, 1100, 650), ctrl(true)],
    );
    p.app.ws.focus(b.0);
    assert_eq!(p.app.ws.active, Some(b.0));
    p.marker();
    assert!(a.1.update(800, 600, &vec![0; 800 * 600 * 4]));
    let (delivery, binding) = p.queue.recv_framed();
    let binding = binding.unwrap();
    assert!(binding.screen == a.1.id());
    assert_eq!(binding.source, Some((1280, 720)));
    let Delivery::Command(Command::RdpInput { pane, events }) = delivery else {
        panic!("expected release on switch");
    };
    assert_eq!(pane, a.0);
    assert!(events == [ctrl(false), middle(false, 1100, 650)]);
    assert!(matches!(
        p.queue.recv(),
        Delivery::Command(Command::SaveLayout(_))
    ));
    p.check(
        &b,
        NONE,
        vec![
            up(Key::ControlRight, NONE),
            mouse(pos, PointerButton::Middle, false),
        ],
        &[],
    );
    clean(&a, &b);
}

#[test]
fn d1_bound_queue_drag_switch_and_replace_at_scaled_dpi() {
    let (mut p, mut a, b) = pair();
    let pos = p.pos();
    let ctrl = Key::ControlRight;
    let code = |down| Input::Key {
        code: 0x1d,
        extended: true,
        down,
    };
    p.check(
        &a,
        NONE,
        vec![
            mouse(pos, PointerButton::Middle, true),
            E::PointerMoved(p.rect.max + Vec2::splat(20.)),
            down(ctrl, Modifiers::CTRL),
        ],
        &[
            middle(true, 96, 54),
            Input::Move { x: 191, y: 107 },
            code(true),
        ],
    );
    assert!(a.1.update(64, 48, &vec![0; 64 * 48 * 4]));
    p.switch(&a, &b, &[code(false), middle(false, 63, 47)]);
    p.check(
        &b,
        NONE,
        vec![up(ctrl, NONE), mouse(pos, PointerButton::Middle, false)],
        &[],
    );
    p.switch(&b, &a, &[]);
    let back = p.run(NONE, vec![]);
    p.rect = image_rect(&back);
    p.check(
        &a,
        NONE,
        p.click(NONE),
        &[middle(true, 32, 24), middle(false, 32, 24)],
    );
    p.check(&a, NONE, vec![down(ctrl, Modifiers::CTRL)], &[code(true)]);
    clean(&a, &b);
    // Route advances before the window. An old release cannot be rebound.
    a.1 = Screen::default();
    assert!(a.1.update(64, 48, &vec![1; 64 * 48 * 4]));
    a.2.activate(a.1.id());
    p.check(&a, NONE, vec![up(ctrl, NONE)], &[]);
    assert!(a.2.take_dropped() > 0);
    p.attach(&a);
    let keys = || vec![down(ctrl, Modifiers::CTRL), up(ctrl, NONE)];
    p.check(&a, NONE, keys(), &[]);
    p.check(&a, NONE, keys(), &[code(true), code(false)]);
    let shot = p.run(NONE, vec![]);
    p.rect = image_rect(&shot);
    let [v, h] = scroll(32, 24);
    p.check(
        &a,
        NONE,
        vec![E::PointerMoved(p.pos()), wheel(NONE), wheel(NONE)],
        &[Input::Move { x: 32, y: 24 }, v, h],
    );
    for text in ["ф", "a"] {
        p.check(
            &a,
            NONE,
            vec![
                down(Key::A, NONE),
                E::Text(text.into()),
                repeated(Key::A, Key::A, NONE),
                up(Key::A, NONE),
            ],
            &[scan(0x1e, true), scan(0x1e, true), scan(0x1e, false)],
        );
    }
    clean(&a, &b);
}

#[derive(Clone, Copy, PartialEq)]
enum Gap {
    Ready,
    Empty,
    Connecting,
    FocusLost,
}
#[test]
fn d1_replacement_keeps_the_other_side_free() {
    replacement(false, Gap::Ready);
}
#[test]
fn d1_replacement_consumes_first_paint_release() {
    replacement(true, Gap::Ready);
}
#[test]
fn d1_replacement_without_capture() {
    for gap in [Gap::Empty, Gap::Connecting] {
        replacement(true, gap);
        replacement(false, gap);
    }
    replacement(false, Gap::FocusLost);
}
fn replacement(release: bool, gap: Gap) {
    let wire = |(_, code, extended), down| Input::Key {
        code,
        extended,
        down,
    };
    for (held, left, right) in [
        (
            Modifiers::CTRL,
            (Key::ControlLeft, 0x1d, false),
            (Key::ControlRight, 0x1d, true),
        ),
        (SHIFT, (LEFT, 0x2a, false), (RIGHT, 0x36, false)),
        (
            Modifiers::ALT,
            (Key::AltLeft, 0x38, false),
            (Key::AltRight, 0x38, true),
        ),
    ] {
        for (old, other) in [(left, right), (right, left)] {
            let (mut p, mut a, b) = pair();
            p.capture(&a, NONE);
            p.check(&a, held, vec![down(old.0, held)], &[wire(old, true)]);
            let repeat = repeated(old.0, old.0, held);
            let rest = if release { NONE } else { held };
            let boundary = if release {
                up(old.0, NONE)
            } else {
                repeat.clone()
            };
            a.1 = Screen::default();
            let paint = |t: &Target| assert!(t.1.update(80, 60, &[10, 1, 21, 255].repeat(80 * 60)));
            let first = match gap {
                Gap::Ready => {
                    paint(&a);
                    p.attach(&a);
                    p.run(rest, vec![boundary])
                }
                Gap::Empty | Gap::Connecting => {
                    if gap == Gap::Empty {
                        p.attach(&a);
                    } else {
                        p.state(&a, Stage::Connecting);
                    }
                    let blank = p.run(rest, vec![boundary]);
                    assert!(node(&blank, "Удалённый рабочий стол").is_none());
                    p.expect(&a, &[]);
                    paint(&a);
                    if gap == Gap::Connecting {
                        p.state(&a, Stage::Connected);
                        p.attach(&a);
                    }
                    p.run(rest, vec![])
                }
                Gap::FocusLost => {
                    paint(&a);
                    p.attach(&a);
                    p.run(NONE, vec![up(old.0, NONE), E::WindowFocused(false)])
                }
            };
            p.expect(&a, &[]);
            assert_eq!(p.app.ws.active, Some(a.0));
            if gap != Gap::Ready {
                let pos = image_rect(&first).center();
                let click = [true, false].map(|pressed| E::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: rest,
                });
                let expected = [true, false].map(|down| Input::Button {
                    which: RdpButton::Left,
                    down,
                    x: 40,
                    y: 30,
                });
                p.check(&a, rest, click.into(), &expected);
            }
            if !release {
                p.check(&a, held, vec![repeat], &[]);
            }
            if gap == Gap::FocusLost {
                p.check(&a, held, vec![down(old.0, held)], &[]);
            }
            let fresh = if release { old } else { other };
            let arrow = (Key::ArrowDown, 0x50, true);
            p.check(
                &a,
                rest,
                vec![
                    down(fresh.0, held),
                    down(arrow.0, held),
                    up(arrow.0, held),
                    up(fresh.0, rest),
                ],
                &[
                    wire(fresh, true),
                    wire(arrow, true),
                    wire(arrow, false),
                    wire(fresh, false),
                ],
            );
            if !release {
                p.check(&a, NONE, vec![up(old.0, NONE)], &[]);
            }
            clean(&a, &b);
        }
    }
}

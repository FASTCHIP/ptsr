use ironrdp_core::{WriteBuf, encode_vec};
use ironrdp_pdu::input::fast_path::{FastPathInput, FastPathInputEvent, KeyboardFlags};
use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
use ironrdp_pdu::input::{InputEvent, InputEventPdu, ScanCodePdu, UnicodePdu, scan_code, unicode};
use ironrdp_pdu::rdp::headers::{ShareDataPdu, encode_share_data};
use ptsr_model::rdp::{Button, Input};

use super::Failure;

const MAX_INPUTS: usize = 256;
const MAX_WIRE_EVENTS: usize = 512;

/// State of inputs encoded for this connection. The UI sees the replacement
/// surface after activation; it cannot safely send releases for a retired ID.
/// The worker alone knows which presses actually reached its encoder.
#[derive(Default)]
pub(super) struct PointerState {
    pressed: [bool; 3],
    last: (u16, u16),
    keys: std::collections::BTreeSet<(u8, bool)>,
    units: std::collections::BTreeSet<u16>,
}

impl PointerState {
    fn remember(&mut self, inputs: &[Input]) {
        for &input in inputs {
            match input {
                Input::Key {
                    code,
                    extended,
                    down,
                } => {
                    if down {
                        self.keys.insert((code, extended));
                    } else {
                        self.keys.remove(&(code, extended));
                    }
                }
                Input::Unicode { unit, down } => {
                    if down {
                        self.units.insert(unit);
                    } else {
                        self.units.remove(&unit);
                    }
                }
                Input::Button { x, y, .. } | Input::Move { x, y } | Input::Wheel { x, y, .. } => {
                    self.last = (x, y)
                }
            }
        }
    }

    /// The socket survived a display reset. Retire only outstanding physical
    /// presses; never replay an old click, wheel delta or queued text on the
    /// new grid. New logins have their own, initially empty state.
    pub(super) fn retire_layout(
        &mut self,
        encoder: &Encoder,
        layout: ptsr_model::rdp::display::Layout,
    ) -> Result<Vec<Vec<u8>>, Failure> {
        let mut releases: Vec<_> = self
            .keys
            .iter()
            .map(|&(code, extended)| Input::Key {
                code,
                extended,
                down: false,
            })
            .collect();
        releases.extend(
            self.units
                .iter()
                .map(|&unit| Input::Unicode { unit, down: false }),
        );
        if self.pressed.contains(&true) {
            let p = layout
                .clamp_to_panel(self.last.0, self.last.1)
                .ok_or(Failure::Input)?;
            for which in [Button::Left, Button::Right, Button::Middle] {
                if self.pressed[which as usize] {
                    releases.push(Input::Button {
                        which,
                        down: false,
                        x: p.canvas_x,
                        y: p.canvas_y,
                    });
                }
            }
        }
        let mut frames = Vec::new();
        for chunk in releases.chunks(MAX_INPUTS) {
            frames.extend(encoder.frames(layout.size(), chunk)?);
        }
        *self = Self::default();
        Ok(frames)
    }

    pub(super) fn frames(
        &mut self,
        encoder: &Encoder,
        source: Option<(u16, u16)>,
        current: (u16, u16),
        inputs: &[Input],
    ) -> Result<Vec<Vec<u8>>, Failure> {
        let framed = source.is_some();
        let source = source.unwrap_or(current);
        if current.0 == 0 || current.1 == 0 || inputs.len() > MAX_INPUTS {
            return Err(Failure::Input);
        }
        if source == current && !inputs.iter().any(|e| matches!(e, Input::Button { .. })) {
            let frames = encoder.frames(current, inputs)?;
            self.remember(inputs);
            return Ok(frames);
        }
        // Validate the original batch before dropping anything. In particular a
        // grow must not legitimize bad coordinates or a filtered up hide overflow.
        events(source, inputs)?;
        let mut pressed = self.pressed;
        let mut prepared = Vec::with_capacity(inputs.len());
        for mut input in inputs.iter().copied() {
            match &mut input {
                Input::Button { which, down, x, y } => {
                    let held = &mut pressed[*which as usize];
                    if *down {
                        if *x >= current.0 || *y >= current.1 {
                            continue;
                        }
                    } else {
                        // The matching press may have been discarded in an earlier batch.
                        if framed && !*held {
                            continue;
                        }
                        *x = (*x).min(current.0 - 1);
                        *y = (*y).min(current.1 - 1);
                    }
                    *held = *down;
                }
                Input::Move { x, y } | Input::Wheel { x, y, .. }
                    if *x >= current.0 || *y >= current.1 =>
                {
                    continue;
                }
                _ => {}
            }
            prepared.push(input);
        }
        let frames = encoder.frames(current, &prepared)?;
        self.pressed = pressed;
        self.remember(&prepared);
        Ok(frames)
    }
}

pub(super) struct Encoder {
    pub(super) fast_path: bool,
    pub(super) user_channel: u16,
    pub(super) io_channel: u16,
    pub(super) share_id: u32,
}

impl Encoder {
    pub(super) fn frames(
        &self,
        size: (u16, u16),
        inputs: &[Input],
    ) -> Result<Vec<Vec<u8>>, Failure> {
        let events = events(size, inputs)?;
        let mut frames = Vec::new();
        for chunk in events.chunks(FastPathInput::MAX_EVENTS) {
            let frame = if self.fast_path {
                let pdu = FastPathInput::new(chunk.to_vec()).map_err(|_| Failure::Input)?;
                encode_vec(&pdu).map_err(|_| Failure::Input)?
            } else {
                let mut out = WriteBuf::new();
                let input = InputEventPdu(chunk.iter().copied().map(slow_path).collect());
                encode_share_data(
                    self.user_channel,
                    self.io_channel,
                    self.share_id,
                    ShareDataPdu::Input(input),
                    &mut out,
                )
                .map_err(|_| Failure::Input)?;
                out.into_inner()
            };
            frames.push(frame);
        }
        Ok(frames)
    }
}

fn events(
    (width, height): (u16, u16),
    inputs: &[Input],
) -> Result<Vec<FastPathInputEvent>, Failure> {
    use FastPathInputEvent as Event;
    if inputs.len() > MAX_INPUTS {
        return Err(Failure::Input);
    }
    let mut out = Vec::with_capacity(inputs.len());
    let within = |x, y| {
        if x < width && y < height {
            Ok(())
        } else {
            Err(Failure::Input)
        }
    };
    let mouse = |flags, units, x, y| {
        Event::MouseEvent(MousePdu {
            flags,
            number_of_wheel_rotation_units: units,
            x_position: x,
            y_position: y,
        })
    };
    for input in inputs {
        let flags = |down| {
            if down {
                KeyboardFlags::empty()
            } else {
                KeyboardFlags::RELEASE
            }
        };
        let event = match *input {
            Input::Key {
                code,
                extended,
                down,
            } => Event::KeyboardEvent(
                flags(down)
                    | if extended {
                        KeyboardFlags::EXTENDED
                    } else {
                        KeyboardFlags::empty()
                    },
                code,
            ),
            Input::Unicode { unit, down } => Event::UnicodeKeyboardEvent(flags(down), unit),
            Input::Move { x, y } => {
                within(x, y)?;
                mouse(PointerFlags::MOVE, 0, x, y)
            }
            Input::Button { which, down, x, y } => {
                within(x, y)?;
                let button = match which {
                    Button::Left => PointerFlags::LEFT_BUTTON,
                    Button::Right => PointerFlags::RIGHT_BUTTON,
                    Button::Middle => PointerFlags::MIDDLE_BUTTON_OR_WHEEL,
                };
                mouse(
                    button
                        | if down {
                            PointerFlags::DOWN
                        } else {
                            PointerFlags::empty()
                        },
                    0,
                    x,
                    y,
                )
            }
            Input::Wheel {
                horizontal,
                mut delta,
                x,
                y,
            } => {
                within(x, y)?;
                if delta == 0 {
                    continue;
                }
                // Servers ignore coordinates on a wheel PDU. Move first, even
                // if the input batch does not contain a separate pointer event.
                push(&mut out, mouse(PointerFlags::MOVE, 0, x, y))?;
                let flag = if horizontal {
                    PointerFlags::HORIZONTAL_WHEEL
                } else {
                    PointerFlags::VERTICAL_WHEEL
                };
                while delta != 0 {
                    let units = delta.clamp(
                        *MousePdu::WHEEL_ROTATION_RANGE.start(),
                        *MousePdu::WHEEL_ROTATION_RANGE.end(),
                    );
                    push(&mut out, mouse(flag, units, 0, 0))?;
                    delta -= units;
                }
                continue;
            }
        };
        push(&mut out, event)?;
    }
    Ok(out)
}

fn push(out: &mut Vec<FastPathInputEvent>, item: FastPathInputEvent) -> Result<(), Failure> {
    if out.len() >= MAX_WIRE_EVENTS {
        return Err(Failure::Input);
    }
    out.push(item);
    Ok(())
}

fn slow_path(event: FastPathInputEvent) -> InputEvent {
    match event {
        FastPathInputEvent::KeyboardEvent(flags, key_code) => {
            let mut slow = if flags.contains(KeyboardFlags::RELEASE) {
                scan_code::KeyboardFlags::RELEASE
            } else {
                scan_code::KeyboardFlags::DOWN
            };
            slow.set(
                scan_code::KeyboardFlags::EXTENDED,
                flags.contains(KeyboardFlags::EXTENDED),
            );
            InputEvent::ScanCode(ScanCodePdu {
                flags: slow,
                key_code: u16::from(key_code),
            })
        }
        FastPathInputEvent::UnicodeKeyboardEvent(flags, unicode_code) => {
            InputEvent::Unicode(UnicodePdu {
                flags: if flags.contains(KeyboardFlags::RELEASE) {
                    unicode::KeyboardFlags::RELEASE
                } else {
                    unicode::KeyboardFlags::empty()
                },
                unicode_code,
            })
        }
        FastPathInputEvent::MouseEvent(pdu) => InputEvent::Mouse(pdu),
        _ => unreachable!("only keyboard and absolute pointer events are constructed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ironrdp_core::decode;

    #[test]
    fn d4_display_activation_closes_only_encoded_holds_once() {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        let old = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        let smaller = old.resize_to(1280, 800).unwrap().remove(1).unwrap();
        let key = |down| Input::Key {
            code: 0x1d,
            extended: true,
            down,
        };
        let left = |down, x, y| Input::Button {
            which: Button::Left,
            down,
            x,
            y,
        };
        let text = |down| Input::Unicode { unit: 0x0444, down };
        for fast_path in [false, true] {
            let encoder = Encoder {
                fast_path,
                io_channel: 1003,
                user_channel: 1009,
                share_id: 0x103ea,
            };
            for layout in [old, smaller] {
                for (x, y) in [(12, 34), (2047, 1535)] {
                    let mut state = PointerState::default();
                    let pressed = [
                        key(true),
                        key(true),
                        left(true, x, y),
                        text(true),
                        text(false),
                    ];
                    state
                        .frames(&encoder, Some(old.size()), old.size(), &pressed)
                        .unwrap();
                    // A rejected batch must not consume the outstanding up.
                    assert!(
                        state
                            .frames(
                                &encoder,
                                Some(old.size()),
                                old.size(),
                                &[key(false), left(false, 2048, 0)]
                            )
                            .is_err()
                    );
                    let p = layout.clamp_to_panel(x, y).unwrap();
                    assert!(layout.at(p.canvas_x, p.canvas_y).is_some());
                    let expected = [key(false), left(false, p.canvas_x, p.canvas_y)];
                    let frames = state.retire_layout(&encoder, layout).unwrap();
                    assert!(!frames.is_empty());
                    assert_eq!(frames, encoder.frames(layout.size(), &expected).unwrap());
                    assert!(state.retire_layout(&encoder, layout).unwrap().is_empty());
                    let up = state
                        .frames(&encoder, Some(layout.size()), layout.size(), &expected[1..])
                        .unwrap();
                    assert!(up.is_empty());
                    let fresh = [key(true), key(false)];
                    assert_eq!(
                        state.frames(&encoder, None, layout.size(), &fresh).unwrap(),
                        encoder.frames(layout.size(), &fresh).unwrap()
                    );
                    assert!(state.retire_layout(&encoder, layout).unwrap().is_empty());
                }
            }
        }
    }

    #[test]
    fn delayed_release_after_decoder_shrink() {
        use ptsr_model::Command;
        use ptsr_model::command_queue::{Delivery, DisplayBinding, channel};
        use ptsr_model::rdp::Screen;

        let (tx, rx) = channel(8);
        for pane in [1, 2] {
            tx.send(Command::OpenLocal {
                pane,
                cols: 80,
                rows: 24,
            })
            .unwrap();
            assert!(matches!(
                rx.recv(),
                Delivery::Command(Command::OpenLocal { .. })
            ));
        }
        let a = Screen::default();
        let b = Screen::default();
        assert!(a.update(1280, 720, &vec![0; 1280 * 720 * 4]));
        let gate = rx.register_display(1);
        gate.activate(a.id());
        let neighbor = rx.register_display(2);
        neighbor.activate(b.id());
        let ctrl = |down| Input::Key {
            code: 0x1d,
            extended: true,
            down,
        };
        let middle = |down, x, y| Input::Button {
            which: Button::Middle,
            down,
            x,
            y,
        };
        let release = vec![ctrl(false), middle(false, 1100, 650)];
        tx.send_framed(
            Command::RdpInput {
                pane: 1,
                events: release.clone(),
            },
            Some(DisplayBinding {
                screen: a.id(),
                source: a.dimensions(),
            }),
        )
        .unwrap();
        tx.send(Command::SaveLayout("end".into())).unwrap();
        let (delivery, binding) = rx.recv_framed();
        let binding = binding.unwrap();
        let Delivery::Command(Command::RdpInput { pane: 1, events }) = delivery else {
            panic!("expected release for A");
        };
        assert!(events == release && binding.screen == a.id());
        assert_eq!(binding.source, Some((1280, 720)));
        assert!(matches!(
            rx.recv(),
            Delivery::Command(Command::SaveLayout(_))
        ));
        assert!(neighbor.admit(&a.id(), || ()).is_none());
        for fast_path in [true, false] {
            let encoder = Encoder {
                fast_path,
                io_channel: 1003,
                user_channel: 1009,
                share_id: 0x103ea,
            };
            let old = a.dimensions().unwrap();
            let down = [middle(true, 1100, 650), ctrl(true)];
            let mut pointer = PointerState::default();
            let press = pointer.frames(&encoder, Some(old), old, &down).unwrap();
            assert_eq!(press, encoder.frames(old, &down).unwrap());
            let current = (800, 600);
            assert!(matches!(
                encoder.frames(current, &events),
                Err(Failure::Input)
            ));
            let batch = gate.admit(&binding.screen, || events.as_slice()).unwrap();
            let frames = pointer
                .frames(&encoder, binding.source, current, batch)
                .unwrap();
            let expected = [ctrl(false), middle(false, 799, 599)];
            assert_eq!(frames, encoder.frames(current, &expected).unwrap());
            assert_eq!(frames.len(), 1);
            let mouse = MousePdu {
                flags: PointerFlags::MIDDLE_BUTTON_OR_WHEEL,
                number_of_wheel_rotation_units: 0,
                x_position: 799,
                y_position: 599,
            };
            if fast_path {
                let pdu = FastPathInput::new(vec![
                    FastPathInputEvent::KeyboardEvent(
                        KeyboardFlags::EXTENDED | KeyboardFlags::RELEASE,
                        0x1d,
                    ),
                    FastPathInputEvent::MouseEvent(mouse),
                ])
                .unwrap();
                assert_eq!(frames[0], encode_vec(&pdu).unwrap());
            } else {
                let pdu = InputEventPdu(vec![
                    InputEvent::ScanCode(ScanCodePdu {
                        flags: scan_code::KeyboardFlags::EXTENDED
                            | scan_code::KeyboardFlags::RELEASE,
                        key_code: 0x1d,
                    }),
                    InputEvent::Mouse(mouse),
                ]);
                assert!(frames[0].ends_with(&encode_vec(&pdu).unwrap()));
            }
        }
        gate.activate(Screen::default().id());
        assert!(gate.admit(&binding.screen, || ()).is_none());
    }

    #[test]
    fn stale_click_is_not_moved_to_the_edge_and_invalid_input_still_fails() {
        let encoder = Encoder {
            fast_path: true,
            io_channel: 1003,
            user_channel: 1009,
            share_id: 0x103ea,
        };
        let mut pointer = PointerState::default();
        let old = (1280, 720);
        let small = (800, 600);
        let button = |which, down, x| Input::Button {
            which,
            down,
            x,
            y: 42,
        };
        let left = button(Button::Left, true, 900);
        let right = button(Button::Right, true, 900);
        pointer.frames(&encoder, Some(old), old, &[left]).unwrap();
        let stale = [
            right,
            Input::Move { x: 900, y: 42 },
            Input::Wheel {
                horizontal: true,
                delta: 120,
                x: 900,
                y: 42,
            },
        ];
        let skipped = pointer.frames(&encoder, Some(old), small, &stale).unwrap();
        assert!(skipped.is_empty());
        let up = button(Button::Left, false, 900);
        let invalid = button(Button::Right, false, 1280);
        let mut overflow = vec![
            Input::Wheel {
                horizontal: false,
                delta: -768,
                x: 1,
                y: 1,
            };
            128
        ];
        assert_eq!(events(old, &overflow).unwrap().len(), MAX_WIRE_EVENTS);
        overflow.push(button(Button::Right, false, 1));
        for (source, size, batch) in [
            (Some(old), old, overflow),
            (Some(old), small, vec![up, invalid]),
            (Some(small), old, vec![up]),
            (None, small, vec![up]),
            (Some(small), small, vec![right]),
            (Some(old), small, vec![right; MAX_INPUTS + 1]),
        ] {
            assert!(matches!(
                pointer.frames(&encoder, source, size, &batch),
                Err(Failure::Input)
            ));
        }
        // A refused batch cannot consume the valid held left button. The right
        // press never arrived, so its release must not appear even after a grow.
        let release = pointer.frames(&encoder, Some(old), small, &[up]).unwrap();
        let expected = [button(Button::Left, false, 799)];
        assert_eq!(release, encoder.frames(small, &expected).unwrap());
        let stray = [button(Button::Right, false, 900), up];
        assert!(
            pointer
                .frames(&encoder, Some(old), old, &stray)
                .unwrap()
                .is_empty()
        );
        let fresh = [right, stray[0]];
        assert_eq!(
            pointer.frames(&encoder, Some(old), old, &fresh).unwrap(),
            encoder.frames(old, &fresh).unwrap()
        );
    }

    #[test]
    fn key_button_and_wheel_bytes_preserve_order_and_direction() {
        let encoder = Encoder {
            fast_path: true,
            io_channel: 1003,
            user_channel: 1009,
            share_id: 0x103ea,
        };
        let inputs = [
            Input::Key {
                code: 30,
                extended: true,
                down: true,
            },
            Input::Key {
                code: 30,
                extended: true,
                down: false,
            },
            Input::Unicode {
                unit: 0x416,
                down: false,
            },
            Input::Button {
                which: Button::Left,
                down: true,
                x: 37,
                y: 45,
            },
            Input::Button {
                which: Button::Left,
                down: false,
                x: 37,
                y: 45,
            },
            Input::Wheel {
                horizontal: false,
                delta: 120,
                x: 37,
                y: 45,
            },
            Input::Wheel {
                horizontal: true,
                delta: -120,
                x: 38,
                y: 46,
            },
        ];
        let frames = encoder.frames((1024, 768), &inputs).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(
            &frames[0][2..],
            &[
                0x02, 30, 0x03, 30, 0x81, 0x16, 0x04, 0x20, 0, 0x90, 37, 0, 45, 0, 0x20, 0, 0x10,
                37, 0, 45, 0, 0x20, 0, 8, 37, 0, 45, 0, 0x20, 0x78, 2, 0, 0, 0, 0, 0x20, 0, 8, 38,
                0, 46, 0, 0x20, 0x88, 5, 0, 0, 0, 0
            ],
        );
        decode::<FastPathInput>(&frames[0]).unwrap();
        let slow = Encoder {
            fast_path: false,
            ..encoder
        }
        .frames((1024, 768), &inputs)
        .unwrap();
        assert_eq!(slow.len(), 1);
        assert_eq!(
            ironrdp_pdu::find_size(&slow[0]).unwrap().unwrap().action,
            ironrdp_pdu::Action::X224
        );
    }

    #[test]
    fn slow_pdu_carries_the_same_events_flags_and_coordinates() {
        use ironrdp_pdu::input::mouse::{MousePdu, PointerFlags};
        use ironrdp_pdu::input::{
            InputEvent, InputEventPdu, ScanCodePdu, UnicodePdu, scan_code, unicode,
        };
        let encoder = Encoder {
            fast_path: false,
            io_channel: 1003,
            user_channel: 1009,
            share_id: 0x103ea,
        };
        let inputs = [
            Input::Key {
                code: 0x1d,
                extended: true,
                down: true,
            },
            Input::Key {
                code: 0x2a,
                extended: false,
                down: false,
            },
            Input::Unicode {
                unit: 0x416,
                down: false,
            },
            Input::Button {
                which: Button::Right,
                down: true,
                x: 7,
                y: 8,
            },
            Input::Wheel {
                horizontal: false,
                delta: -240,
                x: 7,
                y: 8,
            },
        ];
        let frames = encoder.frames((100, 100), &inputs).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(
            ironrdp_pdu::find_size(&frames[0]).unwrap().unwrap().action,
            ironrdp_pdu::Action::X224
        );
        let expected = InputEventPdu(vec![
            InputEvent::ScanCode(ScanCodePdu {
                flags: scan_code::KeyboardFlags::DOWN | scan_code::KeyboardFlags::EXTENDED,
                key_code: 0x1d,
            }),
            InputEvent::ScanCode(ScanCodePdu {
                flags: scan_code::KeyboardFlags::RELEASE,
                key_code: 0x2a,
            }),
            InputEvent::Unicode(UnicodePdu {
                flags: unicode::KeyboardFlags::RELEASE,
                unicode_code: 0x416,
            }),
            InputEvent::Mouse(MousePdu {
                flags: PointerFlags::RIGHT_BUTTON | PointerFlags::DOWN,
                number_of_wheel_rotation_units: 0,
                x_position: 7,
                y_position: 8,
            }),
            InputEvent::Mouse(MousePdu {
                flags: PointerFlags::MOVE,
                number_of_wheel_rotation_units: 0,
                x_position: 7,
                y_position: 8,
            }),
            InputEvent::Mouse(MousePdu {
                flags: PointerFlags::VERTICAL_WHEEL,
                number_of_wheel_rotation_units: -240,
                x_position: 0,
                y_position: 0,
            }),
        ]);
        let body = ironrdp_core::encode_vec(&expected).unwrap();
        assert!(
            frames[0].ends_with(&body),
            "slow Input PDU body must carry every event"
        );
        let tail = &frames[0][frames[0].len() - body.len()..];
        let decoded: InputEventPdu = decode(tail).unwrap();
        assert!(decoded.0.len() == 6);
        assert!(matches!(
            &decoded.0[0],
            InputEvent::ScanCode(sc)
                if sc.key_code == 0x1d
                    && sc.flags.contains(scan_code::KeyboardFlags::DOWN | scan_code::KeyboardFlags::EXTENDED)
        ));
        assert!(matches!(
            &decoded.0[1],
            InputEvent::ScanCode(sc)
                if sc.key_code == 0x2a
                    && sc.flags == scan_code::KeyboardFlags::RELEASE
        ));
        assert!(matches!(
            &decoded.0[2],
            InputEvent::Unicode(u)
                if u.unicode_code == 0x416
                    && u.flags == unicode::KeyboardFlags::RELEASE
        ));
        assert!(matches!(
            &decoded.0[3],
            InputEvent::Mouse(m)
                if m.x_position == 7
                    && m.y_position == 8
                    && m.flags == PointerFlags::RIGHT_BUTTON | PointerFlags::DOWN
        ));
        assert!(matches!(
            &decoded.0[4],
            InputEvent::Mouse(m)
                if m.x_position == 7 && m.y_position == 8 && m.flags == PointerFlags::MOVE
        ));
        match &decoded.0[5] {
            InputEvent::Mouse(m) => assert!(
                m.flags.contains(PointerFlags::VERTICAL_WHEEL)
                    && m.number_of_wheel_rotation_units == -240,
                "wheel flags {:?} units {}",
                m.flags,
                m.number_of_wheel_rotation_units
            ),
            other => panic!("unexpected wheel variant: {other:?}"),
        }
    }

    #[test]
    fn exact_input_and_wire_limits_are_accepted_and_one_more_is_refused() {
        let key = Input::Key {
            code: 0x1e,
            extended: false,
            down: true,
        };
        assert_eq!(events((100, 100), &[key; MAX_INPUTS]).unwrap().len(), 256);
        assert!(matches!(
            events((100, 100), &[key; MAX_INPUTS + 1]),
            Err(Failure::Input)
        ));
        let wheel = Input::Wheel {
            horizontal: false,
            delta: 1,
            x: 0,
            y: 0,
        };
        // 256 wheel inputs expand to one Move and one wheel each: exactly 512.
        let full = events((100, 100), &[wheel; MAX_INPUTS]).unwrap();
        assert_eq!(full.len(), MAX_WIRE_EVENTS);
        let mut over = [wheel; MAX_INPUTS];
        over[MAX_INPUTS - 1] = Input::Wheel {
            horizontal: false,
            delta: 257,
            x: 0,
            y: 0,
        };
        // 257 needs two wire wheel records after its Move: 511 + 3 = 514.
        assert!(matches!(events((100, 100), &over), Err(Failure::Input)));
    }

    #[test]
    fn rejects_outside_coordinates_and_excess_batches_before_encoding() {
        let pos = || Input::Move { x: 0, y: 0 };
        assert!(matches!(
            events((100, 100), &[pos(), Input::Move { x: 100, y: 0 }]),
            Err(Failure::Input)
        ));
        assert!(matches!(
            events(
                (100, 100),
                &[Input::Wheel {
                    horizontal: false,
                    delta: 0,
                    x: 1,
                    y: 100
                }]
            ),
            Err(Failure::Input)
        ));
        assert!(matches!(
            events((100, 100), &[pos(); 257]),
            Err(Failure::Input)
        ));
        let wheel = Input::Wheel {
            horizontal: false,
            delta: i16::MIN,
            x: 0,
            y: 0,
        };
        assert!(matches!(
            events((100, 100), &[wheel; 4]),
            Err(Failure::Input)
        ));
        let expanded = events((100, 100), &[wheel]).unwrap();
        assert_eq!(expanded.len(), 129);
        assert!(expanded[1..].iter().all(|e| matches!(e, FastPathInputEvent::MouseEvent(p) if p.number_of_wheel_rotation_units == -256)));
    }
}

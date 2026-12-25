use super::*;
use ptsr_model::rdp::{Options, Resolution};

fn start(flags: u8, resolution: Resolution, multi: bool) -> Result<ClientConnector, Failure> {
    let mut confirm = [3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 2, 0, 0, 0];
    confirm[12] = flags;
    connector(
        SocketAddr::from(([127, 0, 0, 1], 1234)),
        &confirm,
        resolution,
        Options {
            dual_monitor: multi,
            ..Default::default()
        },
        None,
        None,
    )
}

#[test]
fn no_silent_single_wide_fallback() {
    assert!(start(0, Resolution::Standard, false).is_ok());
    assert!(start(1, Resolution::Standard, true).is_ok());
    assert!(start(0, Resolution::Standard, true).is_err());
}

use super::super::{display, input, publish};
use ironrdp_pdu::rdp::finalization_messages::MonitorLayoutPdu;
use ptsr_model::rdp::display::{Grid, Plan, Scale};
use ptsr_model::rdp::{Input, Screen};

// In-memory receiver for the actual MCS Connect Initial. No connector decoder
// or model geometry on the receiving side. Read TS_UD_CS_MONITOR(_EX) words.
fn block(packet: &[u8], tag: u16) -> Option<&[u8]> {
    let start = packet.windows(4).position(|w| w == b"Duca")? + 4;
    let prefix = packet.get(start..start + 2)?;
    let length = usize::from(u16::from_be_bytes([prefix[0], prefix[1]]) & 0x7fff);
    if prefix[0] & 0x80 == 0 || start + 2 + length != packet.len() {
        return None;
    }
    let mut blocks = &packet[start + 2..];
    while let Some(header) = blocks.get(..4) {
        let len = usize::from(u16::from_le_bytes([header[2], header[3]]));
        let payload = blocks.get(4..len)?;
        if header[..2] == tag.to_le_bytes() {
            return Some(payload);
        }
        blocks = &blocks[len..];
    }
    None
}

fn receive(packet: &[u8], tag: u16) -> Option<Vec<i32>> {
    let (words, remainder) = block(packet, tag)?.as_chunks::<4>();
    if !remainder.is_empty() {
        return None;
    }
    Some(words.iter().map(|&w| i32::from_le_bytes(w)).collect())
}

fn initial(resolution: Resolution, multi: bool) -> Vec<u8> {
    let mut client = start(1, resolution, multi).unwrap();
    // Isolate only the post-NLA encoder, with no socket or credentials.
    client.mark_credssp_as_done();
    let mut output = WriteBuf::new();
    client.step(&[], None, &mut output).unwrap();
    output.filled().to_vec()
}

#[test]
fn custom_initial_layout_sends_removed_quadrant_and_permuted_dpi() {
    let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
    let custom = quad.remove(1).unwrap().swap_identities(2, 3).unwrap();
    let resolution = Resolution::FullHd.with_layout(custom);
    let packet = initial(resolution, true);
    let layout = receive(&packet, 0xc005).unwrap();
    let mut expected = vec![0, 3];
    for panel in custom.panels() {
        expected.extend([
            panel.left,
            panel.top,
            panel.right,
            panel.bottom,
            i32::from(panel.primary),
        ]);
    }
    assert_eq!(layout, expected);
    let ex = receive(&packet, 0xc008).unwrap();
    assert_eq!(&ex[..3], &[0, 20, 3]);
    assert_eq!([ex[6], ex[11], ex[16]], [150, 125, 200]);
}

#[test]
fn receiver_sees_signed_edges_dpi_and_revocation_on_next_login() {
    let scales = [Scale::Medium, Scale::Large, Scale::Native, Scale::Double];
    let plan = Plan::new(Grid::Down, 1, scales).unwrap();
    let resolution = Resolution::FullHd.with_plan(plan);
    for multi in [true, false, true] {
        let packet = initial(resolution, multi);
        let layout = receive(&packet, 0xc005).unwrap();
        let dpi = receive(&packet, 0xc008);
        if multi {
            assert_eq!(layout, [0, 2, 0, -768, 1023, -1, 0, 0, 0, 1023, 767, 1]);
            assert_eq!(
                dpi.unwrap(),
                [0, 20, 2, 0, 0, 0, 125, 100, 0, 0, 0, 150, 100]
            );
            let config = start(1, resolution, true).unwrap().config;
            assert_eq!(config.desktop_scale_factor, 150);
        } else {
            assert_eq!(layout, [0, 1, 0, 0, 1919, 1079, 1]);
            assert!(dpi.is_none());
        }
    }
}

#[test]
fn server_reply_must_confirm_every_activation() {
    let plan = Plan::new(Grid::Across, 1, Scale::ALL).unwrap();
    let size = (2048, 768);
    let words: [i32; 11] = [2, 0, 0, 1023, 767, 1, -1024, 0, -1, 767, 0];
    let decode = |words: [i32; 11]| {
        let bytes: Vec<_> = words.into_iter().flat_map(i32::to_le_bytes).collect();
        ironrdp_core::decode::<MonitorLayoutPdu>(&bytes).unwrap()
    };
    let reply = decode(words);
    assert_eq!(display::accept(Some(plan), size, Some(&reply)), Ok(()));
    assert_eq!(
        display::accept(Some(plan), size, None),
        Err(Failure::Display)
    );
    assert_eq!(
        display::accept(Some(Plan::default()), size, Some(&reply)),
        Err(Failure::Display)
    );
    for (index, bad) in [(5, 0), (10, 1), (6, -1023), (8, 0), (9, 766)] {
        let mut changed = words;
        changed[index] = bad;
        assert_eq!(
            display::accept(Some(plan), size, Some(&decode(changed))),
            Err(Failure::Display)
        );
    }
    for bad in [(0, 768), (2049, 768), (2048, 1537), (2047, 768)] {
        assert!(display::accept(Some(plan), bad, Some(&reply)).is_err());
    }
}

#[test]
fn frame_and_input_use_canvas_not_signed_primary_coordinates() {
    let screen = Screen::default();
    let encoder = input::Encoder {
        fast_path: true,
        user_channel: 1001,
        io_channel: 1003,
        share_id: 1,
    };
    let size = (2048, 1536);
    let mut rgba = vec![0; 2048 * 1536 * 4];
    for (x, y, marker) in [(0, 0, 1), (1024, 767, 2), (1023, 768, 3), (2047, 1535, 4)] {
        let index = (usize::from(y) * 2048 + usize::from(x)) * 4;
        rgba[index] = marker;
        assert!(publish(&screen, size, &rgba, [x, y, x, y]).unwrap());
        let frame = screen.take().unwrap();
        assert_eq!(&frame.rgba[index..index + 4], &[marker, 0, 0, 255]);
        let frames = encoder.frames(size, &[Input::Move { x, y }]).unwrap();
        let data = &frames[0];
        assert_eq!(&data[0..5], &[4, 9, 32, 0, 8]);
        assert_eq!(&data[5..7], &x.to_le_bytes());
        assert_eq!(&data[7..], &y.to_le_bytes());
    }
    for (x, y) in [(2048, 0), (0, 1536)] {
        assert!(encoder.frames(size, &[Input::Move { x, y }]).is_err());
        assert!(publish(&screen, size, &rgba, [x, y, x, y]).is_err());
    }
}

#[test]
fn isolated_peer_bitmap_reaches_both_panels_and_click_returns_to_peer() {
    use super::super::{Action, ActiveStageBuilder, ActiveStageOutput, DecodedImage, PixelFormat};
    use ptsr_model::rdp::Button;
    let mut stage = ActiveStageBuilder {
        static_channels: start(1, Resolution::Standard, true)
            .unwrap()
            .static_channels,
        user_channel_id: 1001,
        io_channel_id: 1003,
        message_channel_id: None,
        share_id: 1,
        compression_type: None,
        enable_server_pointer: false,
        pointer_software_rendering: false,
    }
    .build();
    let size = (2048, 768);
    let mut image = DecodedImage::new(PixelFormat::RgbA32, size.0, size.1);
    let screen = Screen::default();
    for (x, y, color) in [(1020u16, 767u16, 33u8), (1024, 0, 77)] {
        // Independent, uncompressed 24-bit Fast-Path Bitmap Update, one row.
        let mut bytes = vec![0, 39, 1, 34, 0, 1, 0, 1, 0];
        for field in [x, y, x + 3, y, 4, 1, 24, 0, 12] {
            bytes.extend(field.to_le_bytes());
        }
        bytes.extend([color; 12]);
        let outputs = stage
            .process(&mut image, Action::FastPath, &bytes, None)
            .unwrap();
        for output in outputs {
            if let ActiveStageOutput::GraphicsUpdate(r) = output {
                publish(
                    &screen,
                    size,
                    image.data(),
                    [r.left, r.top, r.right, r.bottom],
                )
                .unwrap();
            }
        }
        let frame = screen.take().expect("missing decoded bitmap");
        let index = (usize::from(y) * 2048 + usize::from(x)) * 4;
        assert_eq!(&frame.rgba[index..index + 4], &[color, color, color, 255]);
        for fast_path in [false, true] {
            let encoder = input::Encoder {
                fast_path,
                user_channel: 1001,
                io_channel: 1003,
                share_id: 1,
            };
            let press = Input::Button {
                which: Button::Left,
                down: true,
                x,
                y,
            };
            let packet = encoder.frames(size, &[press]).unwrap().remove(0);
            let mouse = &packet[packet.len() - 6..];
            assert_eq!(mouse[..2], [0, 0x90]);
            assert_eq!(mouse[2..4], x.to_le_bytes());
            assert_eq!(mouse[4..], y.to_le_bytes());
        }
    }
}

#[test]
fn quad_receiver_checks_core_size_primary_scale_and_both_negative_axes() {
    let plan = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap();
    let packet = initial(Resolution::FullHd.with_plan(plan), true);
    let core = block(&packet, 0xc001).unwrap();
    assert_eq!(&core[4..8], &[0, 8, 0, 6]);
    assert_eq!(&core[core.len() - 8..], &[200, 0, 0, 0, 100, 0, 0, 0]);
    let layout = receive(&packet, 0xc005).unwrap();
    assert_eq!(&layout[..2], &[0, 4]);
    assert_eq!(&layout[2..7], &[-1024, -768, -1, -1, 0]);
    assert_eq!(&layout[7..12], &[0, -768, 1023, -1, 0]);
    assert_eq!(&layout[12..17], &[-1024, 0, -1, 767, 0]);
    assert_eq!(&layout[17..], &[0, 0, 1023, 767, 1]);
    let ex = receive(&packet, 0xc008).unwrap();
    assert_eq!(&ex[..3], &[0, 20, 4]);
    assert_eq!([ex[6], ex[11], ex[16], ex[21]], [100, 125, 150, 200]);
    assert!(receive(&packet[..packet.len() - 1], 0xc005).is_none());
    // Valid envelope and block length, but an incomplete final word.
    let uneven = b"Duca\x80\x09\x05\xc0\x09\x00\x00\x00\x00\x00\x01";
    assert_eq!(block(uneven, 0xc005).unwrap().len(), 5);
    assert!(receive(uneven, 0xc005).is_none());

    // Server lists the primary first. A duplicate in place of another panel
    // must not be accepted, even when the bounds and count still match.
    let mut reply: [i32; 21] = [
        4, 0, 0, 1023, 767, 1, -1024, -768, -1, -1, 0, 0, -768, 1023, -1, 0, -1024, 0, -1, 767, 0,
    ];
    let check = |words: [i32; 21]| {
        let bytes: Vec<_> = words.into_iter().flat_map(i32::to_le_bytes).collect();
        let server = ironrdp_core::decode::<MonitorLayoutPdu>(&bytes).unwrap();
        display::accept(Some(plan), (2048, 1536), Some(&server))
    };
    assert_eq!(check(reply), Ok(()));
    reply.copy_within(6..11, 16);
    assert_eq!(check(reply), Err(Failure::Display));
}

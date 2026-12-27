use super::*;
use crate::routing::Bus;
use ptsr_desktop::{PtsrApp, egui};
use ptsr_model::rdp::peripheral::Kind;
use ptsr_model::{Command, Language, Settings, Snapshot};
use ptsr_rdp::session::urbdrc::probe;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, sync_channel};

fn locate(shape: &egui::Shape, clip: egui::Rect, name: &str) -> Option<egui::Pos2> {
    match shape {
        egui::Shape::Vec(children) => children.iter().find_map(|s| locate(s, clip, name)),
        egui::Shape::Text(t) if t.galley.job.text == name => {
            let center = t.pos + t.galley.rect.center().to_vec2();
            clip.contains(center).then_some(center)
        }
        _ => None,
    }
}

fn controls(mut app: PtsrApp) -> impl FnMut(&str) {
    let ctx = egui::Context::default();
    let mut time = 0.;
    let mut frame = move |events| {
        time += 0.08;
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1200., 800.),
                )),
                events,
                time: Some(time),
                ..Default::default()
            },
            |ui| app.show(ui),
        )
    };
    move |name| {
        let mut last = None;
        for _ in 0..8 {
            let output = frame(vec![]);
            let Some(pos) = output
                .shapes
                .iter()
                .find_map(|s| locate(&s.shape, s.clip_rect, name))
            else {
                continue;
            };
            if last == Some(pos) {
                let button = |pressed| egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                };
                frame(vec![egui::Event::PointerMoved(pos)]);
                frame(vec![
                    egui::Event::PointerMoved(pos),
                    button(true),
                    button(false),
                ]);
                return;
            }
            last = Some(pos);
        }
        panic!("missing control: {name}")
    }
}

fn data(channel: u8, words: &[u32]) -> Vec<u8> {
    let mut bytes = vec![48, channel];
    for word in words {
        bytes.extend(word.to_le_bytes());
    }
    bytes
}

#[tokio::test]
async fn d6_usb_dialog_to_shared_channel() {
    let first = exercise(false).await.unwrap();
    let neighbor = exercise(false).await.unwrap();
    assert!(exercise(true).await.is_none());
    first(false);
    neighbor(true);
}

async fn exercise(revoke_before_install: bool) -> Option<impl FnOnce(bool)> {
    use ptsr_model::rdp::peripheral::Refusal;
    use ptsr_rdp::session::peripheral::InstallTarget;

    let (_, mut setup) = crate::peripherals::desktop_adapters(None);
    let reads = Arc::new(AtomicUsize::new(0));
    setup.peripheral = Some(probe::catalog(
        setup.peripheral.take().unwrap(),
        reads.clone(),
    ));
    let (events, rx) = sync_channel(16);
    let bus = Bus(events);
    let (tx, commands) = channel();
    let mut click = controls(PtsrApp::new(tx, rx));
    let target = ProfileMeta {
        id: "usb-qa".into(),
        name: "USB QA".into(),
        folder: String::new(),
        protocol: Protocol::Rdp,
        icon: None,
        host: "fixture.invalid".into(),
        port: 3389,
        username: "qa".into(),
        has_password: false,
        tags: vec![],
        resolution: Default::default(),
        gateway: None,
        rdp_options: Default::default(),
    };
    bus.send(Event::Snapshot(Snapshot {
        profiles: vec![target.clone()],
        settings: Settings {
            language: Language::En,
            ssh_metrics: false,
            ..Default::default()
        },
        ..Default::default()
    }))
    .unwrap();
    crate::publish_peripheral_offers(&bus, &setup, None).unwrap();
    click("USB QA");
    click("PTSR  ▾");
    click("RDP: peripherals…");
    let Command::QueryPeripheralOffers { request } = commands.try_recv().unwrap() else {
        panic!("missing query")
    };
    crate::publish_peripheral_offers(&bus, &setup, Some(request)).unwrap();
    let offers = crate::peripherals::peripheral_offers(&setup);
    let wanted = offers.catalog().for_kind(Kind::Usb).next().unwrap();
    click("Allow for this login");
    click(&format!(
        "#{} · USB: PTSR EP0 fixture · 1209:0001 · class ff",
        wanted.id()
    ));
    assert!(commands.try_recv().is_err());
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    click("Allow for this login");
    let Command::ConnectPeripheralOnce {
        pane,
        target: address,
        descriptor,
        permit,
        ..
    } = commands.try_recv().unwrap()
    else {
        panic!("missing grant")
    };
    assert_eq!(address, target);
    assert_eq!(&descriptor, wanted);
    assert_eq!(permit.descriptor(), wanted);
    let mut grant = crate::OpeningIds::new(false)
        .admit_peripheral(pane, &setup, descriptor, permit, &bus, || Ok(Language::En))
        .unwrap();
    assert!(crate::denies_extras(false, grant.as_ref()));
    let (_sender, stop) = tokio::sync::watch::channel(false);
    let lane = Lane {
        id: pane,
        lang: Language::En,
        bus,
        stop,
        gate: Default::default(),
        connected_at: Arc::default(),
        ready: Arc::default(),
    };
    let admission::Peripheral::Direct(mut binding) =
        admission::Peripheral::admit(&lane, &target, &mut grant)
            .await
            .unwrap()
            .expect("USB from dialog must reach preflight")
    else {
        panic!("a direct attempt must prepare USB before connecting")
    };
    assert!(binding.take_rdpdr().is_none());
    assert!(grant.is_none());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let mut peer = probe::Receiver::shared();
    if revoke_before_install {
        click("Disconnect peripheral");
        assert_eq!(
            install_usb(Some(binding), InstallTarget::Probe(&mut peer)),
            Err(Refusal::Revoked)
        );
        let denied = peer.receive(b"\x10\x07URBDRC\0");
        assert_eq!(denied.last().unwrap(), &[16, 7, 1, 0, 0, 192]);
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        return None;
    }
    install_usb(Some(binding), InstallTarget::Probe(&mut peer)).unwrap();
    // Independent MS-RDPEUSB peer; compare the encoded output of the stage,
    // not the intermediate result returned by the endpoint.
    for id in [7, 8] {
        let mut create = *b"\x10\x07URBDRC\0";
        create[1] = id;
        let reply = peer.receive(&create);
        assert_eq!(reply.last().unwrap(), &[16, id, 0, 0, 0, 0]);
        let exchange = peer.receive(&data(id, &[0, 27, 256, 1]));
        assert!(exchange[0].ends_with(&data(id, &[0, 27, 1, 0])));
        let version = peer.receive(&data(id, &[0x40000002, 0, 256, 1, 0, 0]));
        assert_eq!(version.len(), 1);
        if id == 8 {
            let instance = format!("PTSR_505453524550403080000000{:08X}\0", wanted.id());
            let needle: Vec<_> = instance.encode_utf16().flat_map(u16::to_le_bytes).collect();
            assert!(version[0].windows(needle.len()).any(|w| w == needle));
        }
    }
    assert!(
        peer.receive(&data(8, &[0x40000004, 3, 257, 1, 9]))
            .is_empty()
    );
    let query = [0x40000004, 71, 261, 8, 0x00260008, 23, 1];
    assert!(peer.receive(&data(7, &query)).is_empty());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    let response = peer.receive(&data(8, &query));
    let mut expected = data(8, &[0x40000009, 71, 257, 23, 8, 8, 0, 0, 1]);
    expected.push(1);
    assert_eq!(response.len(), 1);
    assert!(response[0].ends_with(&expected));
    assert_eq!(reads.load(Ordering::SeqCst), 2);
    // Keep both grants alive on identical channel numbers until the first is revoked.
    Some(move |check_neighbor| {
        let _keep_alive = (setup, lane, _sender, commands);
        let mut count = 2;
        if check_neighbor {
            let next = [0x40000004, 72, 261, 8, 0x00260008, 24, 1];
            let reply = peer.receive(&data(8, &next));
            let mut addressed = data(8, &[0x40000009, 72, 257, 24, 8, 8, 0, 0, 1]);
            addressed.push(1);
            assert_eq!(reply.len(), 1);
            assert!(reply[0].ends_with(&addressed));
            count += 1;
        }
        assert_eq!(reads.load(Ordering::SeqCst), count);
        click("Disconnect peripheral");
        let close = peer.receive(&data(8, &query));
        assert_eq!(close.len(), 1);
        assert!(close[0].ends_with(&[64, 7]));
        assert!(!close[0].windows(expected.len()).any(|w| w == expected));
        assert!(peer.receive(&data(8, &query)).is_empty());
        assert_eq!(reads.load(Ordering::SeqCst), count);
    })
}

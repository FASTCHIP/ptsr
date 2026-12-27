use super::*;
use ironrdp_svc::SvcProcessor;
use ptsr_model::rdp::peripheral::Control;
use std::sync::atomic::{AtomicBool, AtomicUsize};

#[derive(Default)]
struct Probe {
    ready: AtomicBool,
    reads: AtomicUsize,
    dropped: AtomicUsize,
    changed: bool,
    no_io: bool,
}

struct Inert(Arc<Probe>);

impl Drop for Inert {
    fn drop(&mut self) {
        self.0.dropped.fetch_add(1, Ordering::Relaxed);
    }
}

impl Endpoint for Inert {
    fn active_configuration(&self) -> Option<Vec<u8>> {
        Some(vec![1])
    }

    fn read(&self, read: Read) -> Transfer {
        self.0.reads.fetch_add(1, Ordering::Relaxed);
        self.0.ready.store(false, Ordering::Release);
        let hold = Inert(self.0.clone());
        Box::pin(async move {
            std::future::poll_fn(|_| {
                if hold.0.ready.load(Ordering::Acquire) {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
            if hold.0.no_io {
                return None;
            }
            let mut data = read.expected().to_vec();
            if hold.0.changed {
                match read {
                    Read::ActiveConfiguration
                    | Read::DeviceStatus
                    | Read::InterfaceStatus
                    | Read::AlternateSetting => data[0] = 3,
                    _ => data[4] = 3,
                }
            }
            drop(hold);
            Some(data)
        })
    }
}

fn generation(current: Arc<AtomicU64>) -> Generation {
    Generation {
        current,
        selected: 1,
        container: NonZeroU128::new(42).unwrap(),
    }
}

fn grant(probe: &Arc<Probe>, current: Arc<AtomicU64>) -> (UsbDvc, Control) {
    let selected = fixture::descriptor(9).unwrap();
    let (control, permit) = selected.allow_once();
    let client = bind(
        &PeripheralPolicy::allow_all(),
        permit,
        selected,
        generation(current),
        |_| Ok(Box::new(Inert(probe.clone()))),
    )
    .unwrap();
    (client, control)
}

pub(in crate::session) fn inert_grant() -> (UsbDvc, Control) {
    grant(&Arc::default(), Arc::new(AtomicU64::new(1)))
}

struct Peer {
    usb: UsbDvc,
    dynamic: DrdynvcClient,
    probe: Arc<Probe>,
}

impl Peer {
    fn tick(&mut self) -> PduResult<Vec<SvcMessage>> {
        self.probe.ready.store(true, Ordering::Release);
        self.pump()
    }

    fn pump(&mut self) -> PduResult<Vec<SvcMessage>> {
        let batch = self.usb.tick(&mut self.dynamic)?;
        Ok(self
            .usb
            .deliver(batch.closing, || batch.messages)
            .unwrap_or_default())
    }
}

fn lab(probe: &Arc<Probe>) -> (Peer, Control, Arc<AtomicU64>) {
    let current = Arc::new(AtomicU64::new(1));
    let (usb, control) = grant(probe, current.clone());
    let mut dynamic = DrdynvcClient::new();
    usb.attach(&mut dynamic).unwrap();
    let peer = Peer {
        usb,
        dynamic,
        probe: probe.clone(),
    };
    (peer, control, current)
}

fn receive(client: &mut Peer, frame: &[u8]) -> Vec<Vec<u8>> {
    let direct = client.dynamic.process(frame).unwrap();
    let mut messages = client.pump().unwrap();
    messages.extend(direct);
    frames(messages)
}

fn frames(messages: Vec<SvcMessage>) -> Vec<Vec<u8>> {
    messages
        .into_iter()
        .map(|m| m.encode_unframed_pdu().unwrap())
        .collect()
}

#[test]
fn urbdrc_create_receiver() {
    let (mut client, _control, _) = lab(&Arc::default());
    let reply = receive(&mut client, b"\x10\x07URBDRC\0");
    assert_eq!(reply.last().unwrap(), &[0x10, 7, 0, 0, 0, 0]);
}

// Independent DRDYNVC peer: consume the actual unframed SVC output, not the
// processor's internal state. CHANNEL_CREATED from MS-RDPEUSB 4.1.1.
const CREATED: [u32; 6] = [0x40000002, 0, 256, 1, 0, 0];
const GET: [u32; 8] = [0x40000004, 55, 261, 12, 0x000b000c, 19, 256, 18];
use super::bulk::{IN, OUT};
struct Pair(Arc<Mutex<Vec<u8>>>);
impl Endpoint for Pair {
    fn active_configuration(&self) -> Option<Vec<u8>> {
        Some(vec![1])
    }
    fn read(&self, _: Read) -> Transfer {
        panic!("not EP0")
    }
    fn bulk(&self, input: bool, _: usize, data: &[u8]) -> Option<Transfer> {
        let mut queue = self.0.lock().ok()?;
        let got = if input {
            std::mem::take(&mut *queue)
        } else {
            queue.extend_from_slice(data);
            Vec::new()
        };
        Some(Box::pin(async move { Some(got) }))
    }
}
#[test]
fn usb_bulk_pair_requires_configuration_and_exact_pipe() {
    let source = Descriptor::bulk_pair(9).unwrap();
    let (control, permit) = source.allow_once();
    let current = Arc::new(AtomicU64::new(1));
    let queue = Arc::new(Mutex::new(Vec::new()));
    let usb = bind(
        &PeripheralPolicy::allow_all(),
        permit,
        source,
        generation(current.clone()),
        |_| Ok(Box::new(Pair(queue.clone()))),
    )
    .unwrap();
    let mut dynamic = DrdynvcClient::new();
    usb.attach(&mut dynamic).unwrap();
    let mut peer = Peer {
        usb,
        dynamic,
        probe: Arc::new(Probe::default()),
    };
    negotiate(&mut peer, 7);
    receive(&mut peer, &data(7, &CREATED));
    negotiate(&mut peer, 8);
    receive(&mut peer, &data(8, &CREATED));
    receive(&mut peer, &data(8, &[DEVICE_ID, 3, 0x101, 1, 9]));
    let mut cfg = data(
        8,
        &[
            DEVICE_ID, 4, 0x105, 84, 84, 20, 1, 1, 0x20024, 0, 2, 64, 16384, 0, 64, 16384, 0,
        ],
    );
    cfg.extend(fixture::BULK_CONFIG);
    cfg.extend([0; 4]);
    let a = receive(&mut peer, &cfg);
    assert_eq!(a.len(), 1);
    assert_eq!(&a[0][18..22], &72u32.to_le_bytes());
    let mut outgoing = data(8, &[DEVICE_ID, 5, 0x106, 16, 0x90010, 21, OUT, 0, 5]);
    outgoing.extend(*b"abcde");
    assert_eq!(
        receive(&mut peer, &outgoing),
        [data(8, &[PROXY | 9, 5, 0x102, 21, 8, 8, 0, 0, 5])]
    );
    let input = data(8, &[DEVICE_ID, 6, 0x105, 16, 0x90010, 22, IN, 3, 64]);
    let mut expected = data(8, &[PROXY | 9, 6, 0x101, 22, 8, 8, 0, 0, 5]);
    expected.extend(*b"abcde");
    assert_eq!(receive(&mut peer, &input), [expected]);
    outgoing[26..30].copy_from_slice(&IN.to_le_bytes());
    receive(&mut peer, &outgoing);
    assert_ne!(control.state(), State::Open);
    assert!(queue.lock().unwrap().is_empty());
}

fn data(id: u8, words: &[u32]) -> Vec<u8> {
    let mut frame = vec![0x30, id];
    for word in words {
        frame.extend_from_slice(&word.to_le_bytes());
    }
    frame
}

fn negotiate(client: &mut Peer, id: u8) {
    let mut create = *b"\x10\x07URBDRC\0";
    create[1] = id;
    let reply = receive(client, &create);
    assert_eq!(reply.last().unwrap(), &[16, id, 0, 0, 0, 0]);
    assert!(receive(client, &data(id, &CREATED)).is_empty());
    assert_eq!(
        receive(client, &data(id, &[0, 27, 256, 1])),
        [data(id, &[0, 27, 1, 0])]
    );
}

fn announce(client: &mut Peer) {
    negotiate(client, 7);
    assert_ne!(receive(client, b"\x10\x08URBDRC\0")[0][2..], [0; 4]);
    let version = [0x40000003, 0, 256, 1, 0, 0];
    assert_eq!(
        receive(client, &data(7, &CREATED)),
        [data(7, &version), data(7, &[0x40000001, 1, 256])]
    );
    negotiate(client, 8);
    let reply = receive(client, &data(8, &CREATED));
    assert_eq!(reply.len(), 2);
    assert_eq!(reply[0], data(8, &version));
    let add = data(8, &[0x40000001, 2, 257, 1, 4]);
    assert!(reply[1].starts_with(&add));
    let mut buf = &reply[1][add.len()..];
    for expected in [
        "PTSR_0000000000000000000000000000002A\0",
        "USB\\VID_1209&PID_0001&REV_0100\0USB\\VID_1209&PID_0001\0\0",
        "USB\\Class_FF&SubClass_54&Prot_01\0\0",
        "{00000000-0000-0000-0000-00000000002A}\0",
    ] {
        let n = u32::from_le_bytes(buf[..4].try_into().unwrap()) as usize;
        let text: Vec<_> = buf[4..4 + 2 * n]
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        assert_eq!(String::from_utf16(&text).unwrap(), expected);
        buf = &buf[4 + 2 * n..];
    }
    assert_eq!(buf, &data(8, &[28, 1, 1280, 272, 0, 0, 0])[2..]);
    assert_ne!(receive(client, b"\x10\x09URBDRC\0")[0][2..], [0; 4]);
    assert!(receive(client, &data(8, &GET)).is_empty());
    let register = data(8, &[0x40000004, 3, 257, 1, 9]);
    assert!(receive(client, &register).is_empty());
}

#[test]
fn d6_preflight_requires_live_io_and_consent_after_wait() {
    struct Preflight(Option<Arc<Control>>);
    impl Endpoint for Preflight {
        fn active_configuration(&self) -> Option<Vec<u8>> {
            let control = self.0.as_ref()?;
            control.finish();
            Some(vec![1])
        }
        fn read(&self, _: Read) -> Transfer {
            panic!("a descriptor read cannot substitute for preflight")
        }
    }
    for revoke in [false, true] {
        let selected = fixture::descriptor(1).unwrap();
        let (control, permit) = selected.allow_once();
        let control = Arc::new(control);
        let result = bind(
            &PeripheralPolicy::allow_all(),
            permit,
            selected,
            generation(Arc::new(AtomicU64::new(1))),
            |_| Ok(Box::new(Preflight(revoke.then(|| control.clone())))),
        );
        if revoke {
            assert!(matches!(result, Err(Refusal::Revoked)));
            assert_eq!(control.state(), State::Closed);
        } else {
            assert!(matches!(result, Err(Refusal::AdapterError)));
            assert_eq!(control.refusal(), Some(Refusal::AdapterError));
        }
    }
}

#[test]
fn d6_live_configuration_read_reaches_peer() {
    let probe = Arc::default();
    let (mut client, control, _) = lab(&probe);
    announce(&mut client);
    let query = data(8, &[0x40000004, 71, 261, 8, 0x00260008, 23, 1]);
    assert!(receive(&mut client, &query).is_empty());
    assert_eq!(probe.reads.load(Ordering::Acquire), 1);
    let mut expected = data(8, &[0x40000009, 71, 257, 23, 8, 8, 0, 0, 1]);
    expected.push(1);
    assert_eq!(frames(client.tick().unwrap()), [expected]);
    assert_eq!(control.state(), State::Open);
}

#[test]
fn d6_configuration_failure_revoke_and_late_delivery() {
    for mode in 0..5 {
        let probe = Arc::new(Probe {
            no_io: mode == 0,
            changed: mode == 1,
            ..Probe::default()
        });
        let (mut client, control, _) = lab(&probe);
        announce(&mut client);
        let query = data(8, &[0x40000004, 71, 261, 8, 0x00260008, 23, 1]);
        assert!(receive(&mut client, &query).is_empty());
        match mode {
            2 => control.finish(),
            3 => {
                probe.ready.store(true, Ordering::Release);
                let batch = client.usb.tick(&mut client.dynamic).unwrap();
                assert_eq!(frames(batch.messages).len(), 1);
                control.finish();
                assert!(client.usb.deliver(batch.closing, || ()).is_none());
            }
            4 => {
                drop(client);
                assert_eq!(control.state(), State::Closed);
                continue;
            }
            _ => {}
        }
        assert_eq!(frames(client.tick().unwrap()), [[64, 8], [64, 7]]);
        if mode < 2 {
            assert_eq!(control.refusal(), Some(Refusal::AdapterError));
        }
        assert!(client.tick().unwrap().is_empty());
    }
}

#[test]
fn two_channels_and_addressed_completion() {
    let probe = Arc::default();
    let (mut client, control, _) = lab(&probe);
    announce(&mut client);
    assert_eq!(control.state(), State::Open);
    assert!(receive(&mut client, &data(7, &GET)).is_empty());
    assert_eq!(probe.reads.load(Ordering::Relaxed), 0);
    assert!(receive(&mut client, &data(8, &GET)).is_empty());
    let wrong = data(8, &[0x40000004, 56, 256, 20]);
    assert!(receive(&mut client, &wrong).is_empty());
    let mut expected = data(8, &[0x40000009, 55, 257, 19, 8, 8, 0, 0, 18]);
    expected.extend([18, 1, 16, 1, 255, 84, 1, 8, 9, 18, 1, 0, 0, 1, 0, 0, 0, 1]);
    assert_eq!(frames(client.tick().unwrap()), [expected]);
    assert!(client.tick().unwrap().is_empty());
    assert_eq!(probe.reads.load(Ordering::Relaxed), 1);
    assert!(receive(&mut client, &data(8, &GET)).is_empty());
    let cancel = data(8, &[0x40000004, 57, 256, 19]);
    let error = [0x40000009, 55, 258, 19, 8, 8, 0xc0010000, 0x800704c7, 0];
    probe.ready.store(true, Ordering::Release);
    assert_eq!(receive(&mut client, &cancel), [data(8, &error)]);
    assert!(receive(&mut client, &cancel).is_empty());
    assert!(client.tick().unwrap().is_empty());
    assert_eq!(probe.dropped.load(Ordering::Relaxed), 2);
}

#[test]
fn cancel_waits_for_terminal_transfer_and_replacement_blocks_encoded_data() {
    let probe = Arc::default();
    let mut slot = FixtureSlot::default();
    let (usb, control) = grant(&probe, slot.replace());
    let mut dynamic = DrdynvcClient::new();
    usb.attach(&mut dynamic).unwrap();
    let mut peer = Peer {
        usb,
        dynamic,
        probe: probe.clone(),
    };
    announce(&mut peer);
    assert!(receive(&mut peer, &data(8, &GET)).is_empty());
    let cancel = data(8, &[0x40000004, 57, 256, 19]);
    assert!(receive(&mut peer, &cancel).is_empty());
    assert!(peer.pump().unwrap().is_empty());
    assert_eq!(probe.dropped.load(Ordering::Relaxed), 0);
    let error = [0x40000009, 55, 258, 19, 8, 8, 0xc0010000, 0x800704c7, 0];
    assert_eq!(frames(peer.tick().unwrap()), [data(8, &error)]);
    assert_eq!(probe.dropped.load(Ordering::Relaxed), 1);
    assert!(peer.tick().unwrap().is_empty());

    assert!(receive(&mut peer, &data(8, &GET)).is_empty());
    probe.ready.store(true, Ordering::Release);
    let batch = peer.usb.tick(&mut peer.dynamic).unwrap();
    let encoded = frames(batch.messages);
    assert_eq!(encoded.len(), 1);
    assert!(encoded[0].ends_with(&fixture::DEVICE));
    slot.replace();
    let mut writes = Vec::new();
    peer.usb.deliver(batch.closing, || writes.extend(encoded));
    assert!(writes.is_empty());
    assert_eq!(control.refusal(), Some(Refusal::Unavailable));
    assert_eq!(frames(peer.tick().unwrap()), [[64, 8], [64, 7]]);
    assert!(peer.tick().unwrap().is_empty());
}

#[test]
fn revoke_replace_disconnect_or_changed_result_suppresses_data() {
    for case in 0..5 {
        let probe = Arc::new(Probe {
            changed: case == 3,
            ..Probe::default()
        });
        let (mut client, control, current) = lab(&probe);
        announce(&mut client);
        assert!(receive(&mut client, &data(8, &GET)).is_empty());
        match case {
            0 => control.disconnect(),
            1 => current.store(2, Ordering::Release),
            2 => {
                let closed = receive(&mut client, &[0x40, 8]);
                assert_eq!(closed, [[0x40, 7], [0x40, 8]]);
            }
            4 => {
                drop(client);
                assert_eq!(control.state(), State::Closed);
                assert_eq!(probe.dropped.load(Ordering::Relaxed), 2);
                continue;
            }
            _ => {}
        }
        if case != 2 {
            assert_eq!(frames(client.tick().unwrap()), [[0x40, 8], [0x40, 7]]);
        }
        assert!(client.tick().unwrap().is_empty());
        assert!(matches!(control.state(), State::Closed | State::Denied));
        assert_eq!(probe.dropped.load(Ordering::Relaxed), 2);
        assert_eq!(probe.reads.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn refuse_before_open_and_reject_other_profiles() {
    for case in 0..4 {
        let mut policy = PeripheralPolicy::allow_all();
        let selected = fixture::descriptor(9).unwrap();
        let (control, permit) = selected.allow_once();
        let current = Arc::new(AtomicU64::new(1));
        let mut choice = selected;
        match case {
            0 => control.disconnect(),
            1 => current.store(2, Ordering::Release),
            2 => choice = fixture::descriptor(10).unwrap(),
            _ => policy.block(Kind::Usb),
        }
        let result = bind(&policy, permit, choice, generation(current), |_| {
            panic!("unexpected open")
        });
        assert!(result.is_err());
    }
    let full = Some(nusb::Speed::Full);
    assert!(fixture::matches(&fixture::DEVICE, &fixture::CONFIG, full));
    for class in [0, 2, 3, 8, 9, 10, 11, 0xe0, 0xef, 0xfe] {
        let mut config = fixture::CONFIG;
        config[14] = class;
        assert!(!fixture::matches(&fixture::DEVICE, &config, full));
    }
    let mut extra = fixture::CONFIG.to_vec();
    extra.extend([7, 5, 129, 3, 8, 0, 1]);
    assert!(!fixture::matches(&fixture::DEVICE, &extra, full));
}

#[test]
fn unsupported_version_or_request_closes_without_read() {
    let probe = Arc::default();
    let (mut client, control, _) = lab(&probe);
    negotiate(&mut client, 7);
    let newer = data(7, &[0x40000002, 0, 256, 2, 0, 0]);
    assert_eq!(receive(&mut client, &newer), [[0x40, 7]]);
    assert_eq!(control.refusal(), Some(Refusal::Unsupported));
    for (index, value) in [(2, 262), (6, 768), (7, 19)] {
        let (mut client, _control, _) = lab(&probe);
        announce(&mut client);
        let mut other = GET;
        other[index] = value;
        let reply = receive(&mut client, &data(8, &other));
        assert_eq!(reply, [[0x40, 8], [0x40, 7]]);
    }
    assert_eq!(probe.reads.load(Ordering::Relaxed), 0);
}

#[test]
fn malformed_or_unregistered_request_never_reaches_device() {
    let probe = Arc::default();
    let (mut client, _control, _) = lab(&probe);
    announce(&mut client);
    for (index, value) in [(3, 13), (4, 0x000b000d), (5, 0x80000000)] {
        let mut malformed = GET;
        malformed[index] = value;
        assert!(receive(&mut client, &data(8, &malformed)).is_empty());
    }
    assert_eq!(probe.reads.load(Ordering::Relaxed), 0);
    let mut config = GET;
    config[6] = 512;
    assert!(receive(&mut client, &data(8, &config)).is_empty());
    let unregister = data(8, &[0x40000004, 4, 257, 0]);
    assert!(receive(&mut client, &unregister).is_empty());
    assert!(client.tick().unwrap().is_empty());
    assert!(receive(&mut client, &data(8, &GET)).is_empty());
    assert_eq!(probe.reads.load(Ordering::Relaxed), 1);
    let register = data(8, &[0x40000004, 5, 257, 1, 10]);
    assert!(receive(&mut client, &register).is_empty());
    assert!(receive(&mut client, &data(8, &config)).is_empty());
    let mut expected = data(8, &[0x4000000a, 55, 257, 19, 8, 8, 0, 0, 18]);
    expected.extend([9, 2, 18, 0, 1, 1, 0, 128, 25, 9, 4, 0, 0, 0, 255, 84, 1, 0]);
    assert_eq!(frames(client.tick().unwrap()), [expected]);
}
#[test]
fn usb_enumeration_partial_descriptors_and_live_status() {
    let probe = Arc::default();
    let (mut peer, control, _) = lab(&probe);
    announce(&mut peer);
    for (i, (function, index, expected)) in [
        (11, 0x100, &[18, 1, 16, 1, 255, 84, 1, 8][..]),
        (11, 0x200, &[9, 2, 18, 0, 1, 1, 0, 128, 25]),
        (0x13, 0x9400_0000, &[0, 0]),
        (0x14, 0, &[0, 0]),
        (0x27, 0, &[0]),
    ]
    .into_iter()
    .enumerate()
    {
        let req = 80 + i as u32;
        let count = expected.len() as u32;
        let q = data(
            8,
            &[
                0x40000004,
                11,
                261,
                12,
                (function << 16) | 12,
                req,
                index,
                count,
            ],
        );
        assert!(receive(&mut peer, &q).is_empty());
        let mut a = data(8, &[0x40000009, 11, 257, req, 8, 8, 0, 0, count]);
        a.extend(expected);
        assert_eq!(frames(peer.tick().unwrap()), [a]);
        assert_eq!(control.state(), State::Open);
    }
    assert_eq!(probe.reads.load(Ordering::Acquire), 5);
}
#[test]
fn usb_status_rejects_foreign_interface_and_discards_late_data() {
    for (function, interface, length) in [
        (0x14, 1, 2),
        (0x13, 2, 2),
        (0x27, 1, 1),
        (0x27, 0, 2),
        (0x13, 0, 3),
    ] {
        let probe = Arc::default();
        let (mut peer, control, _) = lab(&probe);
        announce(&mut peer);
        let q = data(
            8,
            &[
                0x40000004,
                11,
                261,
                12,
                (function << 16) | 12,
                80,
                interface,
                length,
            ],
        );
        assert_eq!(receive(&mut peer, &q), [[0x40, 8], [0x40, 7]]);
        assert_ne!(control.state(), State::Open);
        assert_eq!(probe.reads.load(Ordering::Acquire), 0);
    }
    let probe = Arc::default();
    let (mut peer, control, epoch) = lab(&probe);
    announce(&mut peer);
    assert!(
        receive(
            &mut peer,
            &data(8, &[0x40000004, 11, 261, 12, 0x14000c, 81, 0, 2])
        )
        .is_empty()
    );
    epoch.store(2, Ordering::Release);
    assert_eq!(frames(peer.tick().unwrap()), [[0x40, 8], [0x40, 7]]);
    assert!(peer.tick().unwrap().is_empty());
    assert_ne!(control.state(), State::Open);
}

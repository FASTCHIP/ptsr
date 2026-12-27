//! Gateway admission and the one-shot adapter boundary. No host discovery.
use super::*;
use crate::rdp::{admission::Peripheral, entry_tests};
use crate::{PeripheralBackend, PeripheralSetup};
use ptsr_model::rdp::peripheral::{
    Catalog, Control, Descriptor, Kind, KindSet, Permit, Refusal, State, Support,
};
use ptsr_rdp::session::peripheral::{DesktopBinding, Link};
use std::sync::atomic::AtomicBool;

#[derive(Default)]
struct Readers {
    replaced: AtomicBool,
    unsupported: AtomicBool,
    calls: AtomicUsize,
    drops: Arc<AtomicUsize>,
    cancel_on_open: Option<watch::Sender<bool>>,
}

struct Reader(Arc<AtomicUsize>);
impl crate::ReaderSource for Reader {
    fn name(&mut self) -> &str {
        "PTSR Reader"
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl PeripheralBackend for Readers {
    fn supports_scard(&self) -> bool {
        !self.unsupported.load(Ordering::SeqCst)
    }
    fn support(&self, kind: Kind) -> Support {
        match kind {
            Kind::SmartCard => Support::Available,
            _ => Support::NoTransport,
        }
    }
    fn catalog(&self) -> Catalog {
        let id = if self.replaced.load(Ordering::SeqCst) {
            2
        } else {
            1
        };
        Catalog::new(
            KindSet::from_kinds([Kind::SmartCard]),
            vec![Descriptor::smart_card(id, "Same label", "PTSR Reader").unwrap()],
        )
    }
    fn open(&self, descriptor: &Descriptor, permit: &Permit) -> Result<Link, Refusal> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        assert_eq!(permit.descriptor(), descriptor);
        assert!(self.present(descriptor) && self.supports_scard() && permit.pending());
        if let Some(halt) = &self.cancel_on_open {
            halt.send(true).unwrap();
        }
        Ok(Link::SmartCard(Box::new(Reader(self.drops.clone()))))
    }
}

fn choose(
    lane: &Lane,
    ids: &mut OpeningIds,
    backend: Arc<dyn PeripheralBackend>,
    kind: Kind,
) -> (Control, LoginGrant) {
    let descriptor = backend.catalog().for_kind(kind).next().unwrap().clone();
    let setup = PeripheralSetup {
        peripheral: Some(backend),
        ..Default::default()
    };
    let (control, permit) = descriptor.allow_once();
    let grant = ids
        .admit_peripheral(lane.id, &setup, descriptor, permit, &lane.bus, || {
            Ok(lane.lang)
        })
        .unwrap()
        .unwrap();
    assert!(crate::denies_extras(false, Some(&grant)));
    (control, grant)
}

fn reader(lane: &Lane, backend: &Arc<Readers>) -> (Control, LoginGrant) {
    let mut ids = OpeningIds::new(false);
    choose(lane, &mut ids, backend.clone(), Kind::SmartCard)
}

async fn before_route(
    lane: &Lane,
    store: SharedStore,
    target: ProfileMeta,
    grant: LoginGrant,
) -> String {
    let (_tx, ops) = mpsc::channel(1);
    let worker = run(
        lane,
        store,
        target,
        ops,
        Arc::new(|_, _| panic!("PCM for invalid grant")),
        Some(grant),
        Arc::default(),
    );
    mstsgu::TEST_ADAPTER
        .scope(Box::new(|_| panic!("gateway setup before refusal")), worker)
        .await
        .unwrap_err()
        .to_string()
}

#[tokio::test]
async fn a4_invalid_selection_stops_before_gateway_setup() {
    let (_home, store, profile) = gateway_book();
    for reason in [
        Refusal::Revoked,
        Refusal::Mismatch,
        Refusal::Unavailable,
        Refusal::Unsupported,
    ] {
        let (lane, _halt, rx) = fixture(Language::En);
        let backend = Arc::new(Readers::default());
        let (mut control, mut grant) = reader(&lane, &backend);
        match reason {
            Refusal::Revoked => control.disconnect(),
            Refusal::Unavailable => backend.replaced.store(true, Ordering::SeqCst),
            Refusal::Unsupported => backend.unsupported.store(true, Ordering::SeqCst),
            Refusal::Mismatch => {
                let LoginGrant::Peripheral { permit, .. } = &mut grant else {
                    unreachable!()
                };
                (control, *permit) = Descriptor::smart_card(2, "Same label", "PTSR Reader")
                    .unwrap()
                    .allow_once();
            }
            _ => unreachable!(),
        }
        let error = before_route(&lane, store.clone(), profile.clone(), grant).await;
        assert_eq!(error, peripheral_error(&lane, reason).to_string());
        assert!(rx.try_recv().is_err());
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
        if reason == Refusal::Revoked {
            assert_eq!(control.state(), State::Closed);
        } else {
            assert_eq!(control.snapshot(), (State::Denied, Some(reason)));
        }
    }
}

// Exercise LiveSession for policy and negotiation failures. The scoped
// adapter rejects a second attempt, and closed() rejects any extra bytes.
async fn refused(
    lane: &Lane,
    mut rx: Receiver<Event>,
    store: SharedStore,
    target: ProfileMeta,
    grant: LoginGrant,
    flags: Option<u32>,
    cancel: Option<&watch::Sender<bool>>,
) {
    let (mut driver, mut peer) = pair();
    driver.policy.redirection_flags = flags;
    let stages = driver.stages.clone();
    let (late, wait) = oneshot::channel();
    let expected = if cancel.is_some() {
        driver.wait = Some(wait);
        Fault::Cancelled
    } else if flags.is_none() {
        peer.write_all(&[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 3, 0, 8, 0, 5, 0, 0, 0])
            .await
            .unwrap();
        Fault::Inspect(InspectFault::TargetRefused(5))
    } else {
        Fault::PolicyUnsupported
    };
    let worker = run_to_policy(lane, store, target, grant, driver);
    let consent = async {
        sign_in(lane, &mut rx, &stages, None).await;
        until(|| stages.load(Ordering::SeqCst) == 2).await;
        if let Some(halt) = cancel {
            halt.send(true).unwrap();
        }
    };
    let ((error, gate), ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(worker, consent)
    })
    .await
    .unwrap();
    assert_eq!(error.downcast_ref::<Fault>(), Some(&expected));
    assert_eq!(gate, None);
    assert!(lane.connected_at.get().is_none() && !lane.ready.load(Ordering::Acquire));
    if matches!(expected, Fault::Inspect(_)) {
        let mut hello = [0; 19];
        peer.read_exact(&mut hello).await.unwrap();
        assert_eq!(hello[..6], [3, 0, 0, 19, 14, 0xe0]);
    }
    closed(&mut peer).await;
    if cancel.is_some() {
        assert!(late.send(()).is_err());
    }
}

#[tokio::test]
async fn a4_cancel_policy_and_target_rejection_never_call_reader() {
    let (_home, store, profile) = gateway_book();
    for (flags, cancel) in [
        (Some(0x8000_0000), true),
        (Some(1), false),
        (Some(0x2000), false),
        (None, false),
    ] {
        let (lane, halt, rx) = fixture(Language::En);
        let backend = Arc::new(Readers::default());
        let (control, grant) = reader(&lane, &backend);
        refused(
            &lane,
            rx,
            store.clone(),
            profile.clone(),
            grant,
            flags,
            cancel.then_some(&halt),
        )
        .await;
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
        assert_eq!(control.state(), State::Closed);
    }
}

// Substitute only target inspection with an in-memory certificate. Exercise
// the real gateway policy, saved target, both prompts and consuming admission.
// Stop before NLA: the synthetic reply is never stored or sent to a peer.
async fn after_policy(
    lane: &Lane,
    mut rx: Receiver<Event>,
    grant: LoginGrant,
    flags: Option<u32>,
    trust_target: bool,
    at_consent: impl FnOnce(),
) -> (
    Result<(DesktopBinding, StopSocket, peer::Channel)>,
    DuplexStream,
) {
    let (_home, store, profile) = gateway_book();
    let stops = Arc::new(Stops {
        drive: true.into(),
        text: true.into(),
        printer: true.into(),
        ..Default::default()
    });
    let mut login = Login::new(&store.lock().unwrap(), profile.clone(), stops).unwrap();
    let (mut driver, peer) = pair();
    driver.policy.redirection_flags = flags;
    let stages = driver.stages.clone();
    let worker = async {
        let mut grant = Some(grant);
        let pending = Peripheral::admit(lane, &profile, &mut grant)
            .await?
            .unwrap();
        assert!(grant.is_none() && matches!(pending, Peripheral::Pending { .. }));
        let (socket, link, fp) = connect_routed(
            lane,
            &profile,
            &mut SavedTarget {
                store: &store,
                login: &mut login,
            },
            mstsgu::adapter(driver),
            |link, prior| {
                assert!(prior.is_none());
                Ok((link, fixed_cert("cd")))
            },
            |_| async { panic!("direct fallback") },
        )
        .await?
        .unwrap();
        let attempt = NlaAttempt::trusted(
            lane,
            profile.rdp_options.nla,
            trusted(lane, &*guard(&store)?, &mut login, &fp),
        )?;
        drop(credential(lane, &store, &mut login, &fp).await?);
        let binding = pending
            .activate(&attempt, &socket, &store, &mut login, &fp)
            .await?;
        Ok((binding, socket, link))
    };
    let consent = async {
        sign_in(lane, &mut rx, &stages, None).await;
        let target = await_prompt(&mut rx, &mut vec![]).await;
        assert!(
            matches!(&target, Event::GatewayTrust { pane, name_mismatch: Some(false), host, .. } if *pane == lane.id && host == &profile.host)
        );
        answer_trust(lane, &target, trust_target);
        if trust_target {
            let prompt = await_prompt(&mut rx, &mut vec![]).await;
            assert!(matches!(prompt, Event::Password { pane, .. } if pane == lane.id));
            at_consent();
            answer(
                &lane.gate,
                Reply::Password(SecretText::new("memory-only".into())),
            )
            .unwrap();
        }
    };
    let (result, ()) = timeout(Duration::from_secs(5), async {
        tokio::join!(worker, consent)
    })
    .await
    .unwrap();
    assert!(lane.gate.lock().unwrap().is_none() && lane.connected_at.get().is_none());
    (result, peer)
}

#[tokio::test]
async fn a4_target_decline_or_withdrawal_during_consent_is_terminal() {
    for action in ["decline", "revoke", "replace", "unsupported", "cancel"] {
        let (lane, halt, rx) = fixture(Language::En);
        let backend = Arc::new(Readers::default());
        let (control, grant) = reader(&lane, &backend);
        let (result, mut peer) = after_policy(&lane, rx, grant, None, action != "decline", || {
            assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
            match action {
                "revoke" => control.disconnect(),
                "replace" => backend.replaced.store(true, Ordering::SeqCst),
                "unsupported" => backend.unsupported.store(true, Ordering::SeqCst),
                "cancel" => halt.send(true).unwrap(),
                _ => unreachable!(),
            }
        })
        .await;
        let error = result.err().expect("refusal");
        match action {
            "decline" => assert_eq!(error.downcast_ref::<Fault>(), Some(&Fault::TargetDenied)),
            "replace" => assert_eq!(control.refusal(), Some(Refusal::Unavailable)),
            "unsupported" => assert_eq!(control.refusal(), Some(Refusal::Unsupported)),
            _ => assert_eq!(control.state(), State::Closed),
        }
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
        closed(&mut peer).await;
    }
}

#[tokio::test]
async fn a4_cancellation_during_open_drops_the_late_reader() {
    let (lane, halt, rx) = fixture(Language::En);
    let backend = Arc::new(Readers {
        cancel_on_open: Some(halt),
        ..Default::default()
    });
    let (control, grant) = reader(&lane, &backend);
    let (result, mut peer) = after_policy(&lane, rx, grant, None, true, || {
        assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
    })
    .await;
    assert!(result.is_err());
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    assert_eq!(backend.drops.load(Ordering::SeqCst), 1);
    assert_eq!(control.state(), State::Closed);
    closed(&mut peer).await;
}

#[tokio::test]
async fn a4_allowed_reader_opens_once_and_survives_neighbor_refusal() {
    use entry_tests::*;
    use ptsr_model::rdp::rdpdr::{Pdu, encode};
    for flags in [None, Some(0x8000_0000)] {
        let mut ids = OpeningIds::new(false);
        let backend = Arc::new(Readers::default());
        let (lane, _halt, rx) = fixture(Language::En);
        let (control, grant) = choose(&lane, &mut ids, backend.clone(), Kind::SmartCard);
        let (result, mut peer) = after_policy(&lane, rx, grant, flags, true, || {
            assert_eq!(control.state(), State::Granted);
            assert_eq!(backend.calls.load(Ordering::SeqCst), 0);
        })
        .await;
        let (mut binding, socket, link) = result.unwrap();
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
        let mut device = binding.take_rdpdr().unwrap();
        assert!(
            binding.take_rdpdr().is_none() && device.drive().is_none() && !device.has_printer()
        );
        for frame in [
            rdpdr_server_announce(),
            rdpdr_confirm(),
            rdpdr_server_caps_card(),
            encode(&Pdu::DeviceReply {
                device_id: 3,
                result_code: 0,
            }),
        ] {
            device.handle_server_frame(&frame).unwrap();
        }
        assert_eq!(control.state(), State::Open);
        let mut call = |cid, body: Vec<u8>| {
            let result = device
                .handle_server_frame(&rdpdr_device_control(3, cid, &body))
                .unwrap();
            let (id, completion, status, data) = rdpdr_completion(&result[0]);
            assert_eq!((id, completion), (3, cid));
            (status, data)
        };
        assert_eq!(call(1, scard_request(0x0009_0014, &[0])).0, 0);
        let list = || scard_request(0x0009_002c, &[4, 0x0002_0000, 0, 0, 0, 128, 4, 1]);
        let before = call(2, list());
        let name: Vec<_> = "PTSR Reader\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(before.0, 0);
        assert!(before.1[36..].starts_with(&name));

        let (mut other, _stop, rx) = fixture(Language::En);
        other.id = lane.id + 1;
        let (denied, grant) = choose(&other, &mut ids, backend.clone(), Kind::SmartCard);
        let (_home, store, target) = gateway_book();
        refused(&other, rx, store, target, grant, Some(0x4000_0000), None).await;
        assert_eq!(denied.state(), State::Closed);
        assert_eq!(control.state(), State::Open);
        assert_eq!(call(3, list()), before);
        control.disconnect();
        assert_eq!(
            call(4, list()).0,
            ptsr_rdp::session::rdpdr::STATUS_INVALID_HANDLE
        );
        drop((device, socket, link));
        closed(&mut peer).await;
        assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
        assert_eq!(backend.drops.load(Ordering::SeqCst), 1);
    }
}

#[cfg(all(debug_assertions, any(windows, target_os = "linux")))]
#[tokio::test]
async fn a4_gateway_usb_preflight_waits_for_policy_and_consent() {
    use ptsr_rdp::session::urbdrc::probe;
    let reads = Arc::new(AtomicUsize::new(0));
    let usb = probe::catalog(Arc::new(Readers::default()), reads.clone());
    let (_home, store, target) = gateway_book();
    let (lane, _halt, rx) = fixture(Language::En);
    let (denied, grant) = choose(&lane, &mut OpeningIds::new(false), usb.clone(), Kind::Usb);
    refused(&lane, rx, store, target, grant, Some(0x4000_0000), None).await;
    assert_eq!(denied.state(), State::Closed);
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    let (lane, _halt, rx) = fixture(Language::En);
    let (control, grant) = choose(&lane, &mut OpeningIds::new(false), usb, Kind::Usb);
    let (result, mut peer) = after_policy(&lane, rx, grant, None, true, || {
        assert_eq!(reads.load(Ordering::SeqCst), 0);
    })
    .await;
    let (mut binding, socket, link) = result.unwrap();
    assert!(binding.take_rdpdr().is_none());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    drop((binding, socket, link));
    assert_eq!(control.state(), State::Closed);
    closed(&mut peer).await;
}

#[cfg(windows)]
#[tokio::test]
async fn a4_single_file_checks_metadata_before_policy_not_read_access() {
    use std::fs::{self, OpenOptions};
    use std::os::windows::fs::OpenOptionsExt;
    let (home, store, target) = gateway_book();
    let path = home.path().join("only.txt");
    fs::write(&path, b"fixture").unwrap();
    store
        .lock()
        .unwrap()
        .set_rdp_file(&target.id, &path)
        .unwrap();
    let grant = |pane| {
        let resources = ptsr_model::rdp::SessionResources {
            allow_drive: true,
            ..Default::default()
        };
        let request = session_resources(pane, target.clone(), resources, None).unwrap();
        request
            .resolve(store.lock().unwrap().snapshot().profiles)
            .unwrap()
            .1
            .unwrap()
    };
    // Deny data opens, not metadata queries. A premature read handle would
    // fail locally instead of reaching the gateway's definitive refusal.
    let lock = OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .unwrap();
    let (lane, _halt, rx) = fixture(Language::En);
    let login = Login::new(&store.lock().unwrap(), target.clone(), Arc::default()).unwrap();
    assert!(matches!(&login.disk, Some((_, DriveAccess::SingleFile))));
    assert!(prepare_drive(&lane, &login).is_err());
    refused(
        &lane,
        rx,
        store.clone(),
        target.clone(),
        grant(lane.id),
        Some(1),
        None,
    )
    .await;
    drop(lock);
    assert!(prepare_drive(&lane, &login).unwrap().is_some());
    fs::remove_file(&path).unwrap();
    let (lane, _halt, rx) = fixture(Language::En);
    let error = before_route(&lane, store.clone(), target.clone(), grant(lane.id)).await;
    assert!(error.contains("file is unavailable"));
    assert!(rx.try_recv().is_err());
}

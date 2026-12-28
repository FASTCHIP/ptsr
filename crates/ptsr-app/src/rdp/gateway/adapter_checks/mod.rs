//! Replace only library setup; exercise the installed adapter and real RDP consumer.
use super::*;
use ironrdp_mstsgu::{GwConsentCallback, GwErrorKind, GwExtendedAuthentication, GwTunnelPolicy};
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};
use tokio::sync::oneshot;

#[cfg(feature = "desktop")]
mod active;
mod http;
mod pinned;

struct Memory<const INPUT: bool = false> {
    stream: DuplexStream,
    observed: String,
    name_matches: bool,
    stages: Arc<AtomicUsize>,
    policy: GwTunnelPolicy,
    grant: AuthGrant,
    banner: bool,
    wait: Option<oneshot::Receiver<()>>,
    after_verify: Option<Box<dyn FnOnce() + Send>>,
}

fn pair() -> (Memory, DuplexStream) {
    memory_pair()
}

fn memory_pair<const INPUT: bool>() -> (Memory<INPUT>, DuplexStream) {
    let (stream, peer) = duplex(64);
    (
        Memory {
            stream,
            observed: format!("SHA256:{}", "ac".repeat(32)),
            name_matches: true,
            stages: Arc::default(),
            policy: GwTunnelPolicy::default(),
            grant: AuthGrant::Separate,
            banner: false,
            wait: None,
            after_verify: None,
        },
        peer,
    )
}

impl<const INPUT: bool> mstsgu::Provider for Memory<INPUT> {
    type Verified = Self;
    type Stream = DuplexStream;
    const NEEDS_INPUT: bool = INPUT;

    async fn verify(
        self,
        host: &str,
        port: u16,
        pin: &str,
    ) -> Result<(GatewayEvidence, Self), Fault> {
        assert_eq!((host, port), ("edge.invalid", 8443));
        assert_eq!(self.stages.fetch_add(1, Ordering::SeqCst), 0);
        let policy = ironrdp_mstsgu::GwPinPolicy::new(pin, peer::fingerprint).unwrap();
        let (mut verified, leaf_hex) = policy
            .check_leg(Ok(self), |leg| Some(leg.observed.clone()))
            .map_err(|e| mstsgu::classify(e.kind()))?;
        if let Some(callback) = verified.after_verify.take() {
            callback();
        }
        Ok((
            GatewayEvidence {
                leaf_hex,
                name_matches: verified.name_matches,
            },
            verified,
        ))
    }

    async fn connect(
        verified: Self,
        route: &Gateway,
        input: Option<SecretText>,
        host: &str,
        port: u16,
        _cancel: watch::Receiver<bool>,
        consent: &mut GwConsentCallback<'_>,
    ) -> Result<mstsgu::Connected<DuplexStream>, Fault> {
        assert_eq!((host, port), ("node.invalid", 3389));
        assert!(route.requires_login());
        assert_eq!(input.is_some(), INPUT);
        assert_eq!(verified.stages.fetch_add(1, Ordering::SeqCst), 1);
        if verified.banner {
            assert!(!consent("unseen"));
            return Err(mstsgu::classify(&GwErrorKind::ConsentDeclined));
        }
        if let Some(wait) = verified.wait {
            wait.await.map_err(|_| Fault::Worker)?;
        }
        Ok(mstsgu::Connected {
            stream: verified.stream,
            address: SocketAddr::from(([192, 0, 2, 1], 5000)),
            policy: verified.policy,
            grant: verified.grant,
        })
    }
}

fn selected() -> Gateway {
    let mut g = route("edge.invalid:8443", "ac");
    g.set_required(true);
    g
}

async fn sign_in(
    lane: &Lane,
    rx: &mut Receiver<Event>,
    stages: &AtomicUsize,
    old: Option<u64>,
) -> u64 {
    let mut statuses = vec![];
    let route = await_prompt(rx, &mut statuses).await;
    assert_eq!(stages.load(Ordering::SeqCst), 0);
    answer_trust(lane, &route, true);
    let login = await_prompt(rx, &mut statuses).await;
    assert_eq!(stages.load(Ordering::SeqCst), 1);
    let Event::GatewayLogin { request, .. } = &login else {
        panic!("missing gateway prompt")
    };
    if let Some(previous) = old {
        assert_ne!(previous, *request);
        assert!(
            answer(
                &lane.gate,
                Reply::GatewayLogin {
                    request: previous,
                    accept: true
                }
            )
            .is_err()
        );
    }
    answer_login(lane, &login, true);
    *request
}

async fn closed(peer: &mut DuplexStream) {
    let mut byte = [0];
    assert_eq!(
        timeout(Duration::from_secs(2), peer.read(&mut byte))
            .await
            .unwrap()
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn cancelled_during_gateway_verification_cannot_publish_trust() {
    for send_stop in [true, false] {
        let (mut driver, mut peer) = pair();
        let stages = driver.stages.clone();
        let (tx, rx) = watch::channel(false);
        let keep = send_stop.then(|| tx.clone());
        driver.after_verify = Some(Box::new(move || {
            if send_stop {
                tx.send(true).unwrap();
            }
        }));
        let adapter = mstsgu::adapter(driver);
        let hold = adapter.clone();
        let result = tokio::task::spawn_blocking(move || {
            let route = selected();
            let (host, port, pin) = route.parts().unwrap();
            adapter.verify(host, port, pin, rx)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(Fault::Cancelled)));
        assert_eq!(stages.load(Ordering::SeqCst), 1);
        // Neither the verified peer nor its consent can survive in the adapter.
        closed(&mut peer).await;
        drop((hold, keep));
    }
}

#[tokio::test]
async fn strict_gateway_disables_all_resources_but_permits_plain_display() {
    for (clean, flags, idle) in [
        (false, 0x4000_0000, None),
        (true, 0x4000_0000, None),
        (false, 0x4000_0000, Some(0)),
        (true, 0x4000_0000, Some(0)),
        (true, 0x4000_001f, Some(0)),
        (true, 0x1f, None),
        (true, 0, Some(0)),
        (false, 0, Some(0)),
    ] {
        let (lane, halt, mut rx) = fixture(Language::En);
        let (mut driver, mut peer) = pair();
        driver.policy.redirection_flags = Some(flags);
        driver.policy.idle_timeout_minutes = idle;
        let stages = driver.stages.clone();
        let direct = Arc::new(AtomicUsize::new(0));
        let store = FakeStore::new(Some(selected()), None);
        let gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let task = client(
            lane.clone(),
            store.clone(),
            mstsgu::scoped_adapter(driver, clean.then(|| gate.clone())),
            Some(selected()),
            direct.clone(),
        );
        sign_in(&lane, &mut rx, &stages, None).await;
        let expected = if clean {
            let mut hello = [0; 19];
            timeout(Duration::from_secs(2), peer.read_exact(&mut hello))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(hello[..6], [3, 0, 0, 19, 14, 0xe0]);
            assert!(gate.load(Ordering::Acquire));
            halt.send(true).unwrap();
            Fault::Cancelled
        } else {
            Fault::PolicyUnsupported
        };
        let err = finish(task).await.unwrap_err();
        assert_eq!(err.downcast_ref::<Fault>(), Some(&expected));
        closed(&mut peer).await;
        assert_eq!(direct.load(Ordering::SeqCst), 0);
        assert_eq!(store.remembered(), 0);
    }
}

#[test]
fn gateway_policy_accepts_only_known_parameters_and_never_grants_devices() {
    use std::sync::atomic::AtomicBool;
    for mask in 0..=0x1f {
        for flags in [mask, 0x4000_0000 | mask] {
            let gate = AtomicBool::new(false);
            let mut policy = GwTunnelPolicy {
                redirection_flags: Some(flags),
                idle_timeout_minutes: Some(0),
                ..Default::default()
            };
            let blocked = Err(Fault::PolicyUnsupported);
            assert_eq!(mstsgu::enforce_policy(&policy, None, None), blocked);
            let scope = Some(&gate);
            assert_eq!(mstsgu::enforce_policy(&policy, scope, None), Ok(()));
            assert!(gate.swap(false, Ordering::AcqRel));
            policy.idle_timeout_minutes = Some(1);
            assert_eq!(mstsgu::enforce_policy(&policy, scope, None), blocked);
            assert_eq!(mstsgu::enforce_policy(&policy, scope, Some(2)), blocked);
            assert_eq!(mstsgu::enforce_policy(&policy, scope, Some(1)), Ok(()));
            assert!(gate.swap(false, Ordering::AcqRel));
            policy.idle_timeout_minutes = None;
            policy.soh_response = Some(vec![]);
            assert_eq!(mstsgu::enforce_policy(&policy, scope, None), blocked);
            policy.soh_response = None;
            for invalid in [0x20, 0x8000_0001, 0xc000_0000, u32::MAX] {
                policy.redirection_flags = Some(invalid);
                assert_eq!(mstsgu::enforce_policy(&policy, scope, None), blocked);
            }
            assert!(!gate.load(Ordering::Acquire));
        }
    }
    for flags in [None, Some(0x8000_0000)] {
        let gate = std::sync::atomic::AtomicBool::new(true);
        let policy = GwTunnelPolicy {
            redirection_flags: flags,
            idle_timeout_minutes: Some(0),
            ..Default::default()
        };
        assert_eq!(mstsgu::enforce_policy(&policy, Some(&gate), None), Ok(()));
        assert!(gate.load(Ordering::Acquire));
    }
}

#[tokio::test]
async fn mstsgu_policy_or_banner_stops_before_first_rdp_byte() {
    for case in 0..5 {
        let (mut driver, mut peer) = pair();
        match case {
            0 => driver.policy.redirection_flags = Some(0),
            1 => driver.policy.idle_timeout_minutes = Some(1),
            2 => driver.policy.soh_response = Some(vec![1]),
            3 => driver.grant = AuthGrant::ProviderDefault,
            _ => driver.banner = true,
        }
        let expected = match case {
            3 => Fault::LoginMode,
            4 => Fault::ConsentRequired,
            _ => Fault::PolicyUnsupported,
        };
        let stages = driver.stages.clone();
        let (lane, _halt, mut rx) = fixture(Language::En);
        let direct = Arc::new(AtomicUsize::new(0));
        let store = FakeStore::new(Some(selected()), None);
        let task = client(
            lane.clone(),
            store.clone(),
            mstsgu::adapter(driver),
            Some(selected()),
            direct.clone(),
        );
        sign_in(&lane, &mut rx, &stages, None).await;
        let err = finish(task).await.unwrap_err();
        assert_eq!(err.downcast_ref::<Fault>(), Some(&expected));
        assert_eq!(stages.load(Ordering::SeqCst), 2);
        closed(&mut peer).await;
        assert_eq!(store.remembered(), 0);
        assert_eq!(direct.load(Ordering::SeqCst), 0);
        no_more_prompts(&mut rx, &mut vec![]);
    }
}

#[tokio::test]
async fn d8_peer_eof_ends_target_inspection_without_fallback() {
    let (lane, _halt, mut rx) = fixture(Language::En);
    let (driver, mut remote) = pair();
    let stages = driver.stages.clone();
    let direct = Arc::new(AtomicUsize::new(0));
    let store = FakeStore::new(Some(selected()), None);
    let task = client(
        lane.clone(),
        store.clone(),
        mstsgu::adapter(driver),
        Some(selected()),
        direct.clone(),
    );
    sign_in(&lane, &mut rx, &stages, None).await;
    let mut request = [0; 19];
    timeout(Duration::from_secs(2), remote.read_exact(&mut request))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&request[..6], &[3, 0, 0, 19, 14, 0xe0]);
    let mut checking = false;
    for event in rx.try_iter() {
        let Event::State {
            pane,
            stage: Stage::Connecting,
            message,
        } = event
        else {
            panic!("unexpected event before EOF")
        };
        assert_eq!(pane, lane.id);
        checking |= message.contains("Checking target TLS");
    }
    assert!(checking);
    assert!(!task.is_finished());

    // Half-close only the independent peer. No cancellation or injected error.
    remote.shutdown().await.unwrap();
    let err = finish(task).await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<Fault>(),
        Some(&Fault::Inspect(InspectFault::Channel("I/O")))
    );
    assert!(err.to_string().contains("NLA did not start"));
    closed(&mut remote).await;
    assert_eq!(direct.load(Ordering::SeqCst), 0);
    assert_eq!(store.remembered(), 0);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
}

#[tokio::test]
async fn mstsgu_reconnect_passes_peer_bytes_and_cancels_blocked_read() {
    let (lane, halt, mut rx) = fixture(Language::En);
    let direct = Arc::new(AtomicUsize::new(0));
    let store = FakeStore::new(Some(selected()), None);
    let mut previous = None;
    for cancel in [false, true] {
        let (driver, mut peer) = pair();
        let stages = driver.stages.clone();
        let task = client(
            lane.clone(),
            store.clone(),
            mstsgu::adapter(driver),
            Some(selected()),
            direct.clone(),
        );
        previous = Some(sign_in(&lane, &mut rx, &stages, previous).await);
        let mut request = [0; 19];
        timeout(Duration::from_secs(2), peer.read_exact(&mut request))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&request[..6], &[3, 0, 0, 19, 14, 0xe0]);
        assert_eq!(stages.load(Ordering::SeqCst), 2);
        let expected = if cancel {
            halt.send(true).unwrap();
            Fault::Cancelled
        } else {
            peer.write_all(&[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 3, 0, 8, 0, 5, 0, 0, 0])
                .await
                .unwrap();
            Fault::Inspect(InspectFault::TargetRefused(5))
        };
        let err = finish(task).await.unwrap_err();
        assert_eq!(err.downcast_ref::<Fault>(), Some(&expected));
        closed(&mut peer).await;
        assert_eq!(direct.load(Ordering::SeqCst), 0);
        assert_eq!(store.remembered(), 0);
        no_more_prompts(&mut rx, &mut vec![]);
    }
}

#[tokio::test]
async fn mstsgu_cancel_drops_setup_future_and_late_result() {
    let (mut driver, mut peer) = pair();
    let (complete, wait) = oneshot::channel();
    driver.wait = Some(wait);
    let stages = driver.stages.clone();
    let (lane, halt, mut rx) = fixture(Language::Ru);
    let direct = Arc::new(AtomicUsize::new(0));
    let task = client(
        lane.clone(),
        FakeStore::new(Some(selected()), None),
        mstsgu::adapter(driver),
        Some(selected()),
        direct.clone(),
    );
    sign_in(&lane, &mut rx, &stages, None).await;
    until(|| stages.load(Ordering::SeqCst) == 2).await;
    halt.send(true).unwrap();
    let err = finish(task).await.unwrap_err();
    assert_eq!(err.downcast_ref::<Fault>(), Some(&Fault::Cancelled));
    closed(&mut peer).await;
    assert!(complete.send(()).is_err());
    assert_eq!(direct.load(Ordering::SeqCst), 0);
    no_more_prompts(&mut rx, &mut vec![]);
}

#[test]
fn d8_diagnostics_invalid_client_configuration() {
    let fault = mstsgu::classify(&GwErrorKind::InvalidCertificateValidation);
    assert_ne!(fault, Fault::GatewayTrust);
    for lang in [Language::Ru, Language::En] {
        let (lane, _halt, _rx) = fixture(lang);
        let message = fault.into_error(&lane).to_string();
        assert!(
            message.contains(lang.text("настройки клиента", "client configuration")),
            "{message}"
        );
    }
}

#[test]
fn d8_diagnostics_unsupported_library_feature() {
    let fault = mstsgu::classify(&GwErrorKind::UnsupportedFeature);
    assert!(!matches!(fault, Fault::Channel(_)), "{fault:?}");
    for lang in [Language::Ru, Language::En] {
        let (lane, _halt, _rx) = fixture(lang);
        let message = fault.into_error(&lane).to_string();
        assert!(
            message.contains(lang.text("Библиотека не поддерживает", "Library does not support")),
            "{message}"
        );
    }
}

#[test]
fn mstsgu_gateway_failures_are_not_target_failures() {
    use mstsgu::classify;
    assert_eq!(classify(&GwErrorKind::SignInUnconfirmed), Fault::LoginMode);
    assert_eq!(
        classify(&GwErrorKind::PacketEof),
        Fault::Channel("MS-TSGU EOF")
    );
    assert_eq!(
        classify(&GwErrorKind::HttpStatus(503)),
        Fault::Channel("HTTP")
    );
    assert_eq!(
        classify(&GwErrorKind::Custom),
        Fault::Channel("MS-TSGU provider")
    );
    assert_eq!(
        classify(&GwErrorKind::Decode),
        Fault::Channel("MS-TSGU decode")
    );
    assert_eq!(classify(&GwErrorKind::HttpStatus(401)), Fault::AuthRefused);
    assert_eq!(classify(&GwErrorKind::HttpStatus(403)), Fault::RouteDenied);
    assert_eq!(
        classify(&GwErrorKind::InvalidCertificateValidation),
        Fault::ClientValidationConfig
    );
    assert_eq!(
        classify(&GwErrorKind::UnsupportedFeature),
        Fault::UnsupportedFeature
    );
    assert_eq!(
        classify(&GwErrorKind::UnsupportedExtendedAuthentication(
            GwExtendedAuthentication::PluggableAuthentication
        )),
        Fault::UnsupportedAuth
    );
    assert_eq!(
        classify(&GwErrorKind::GatewayCode(1)),
        Fault::Channel("MS-TSGU control")
    );
}

#[tokio::test]
async fn mstsgu_route_change_while_authorizing_releases_unused_stream() {
    let (mut driver, mut peer) = pair();
    let (complete, wait) = oneshot::channel();
    driver.wait = Some(wait);
    let stages = driver.stages.clone();
    let (lane, _halt, mut rx) = fixture(Language::En);
    let direct = Arc::new(AtomicUsize::new(0));
    let store = FakeStore::new(Some(selected()), None);
    let task = client(
        lane.clone(),
        store.clone(),
        mstsgu::adapter(driver),
        Some(selected()),
        direct.clone(),
    );
    sign_in(&lane, &mut rx, &stages, None).await;
    until(|| stages.load(Ordering::SeqCst) == 2).await;
    store.change_route(None);
    complete.send(()).unwrap();
    let err = finish(task).await.unwrap_err();
    assert_eq!(err.downcast_ref::<Fault>(), Some(&Fault::RouteChanged));
    closed(&mut peer).await;
    assert_eq!(direct.load(Ordering::SeqCst), 0);
    no_more_prompts(&mut rx, &mut vec![]);
}

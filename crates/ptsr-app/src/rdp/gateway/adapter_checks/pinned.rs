//! In-memory transport only. No TLS handshake, certificate or login material.
use super::*;
use ironrdp_mstsgu::GwPinPolicy;

fn named() -> Gateway {
    let mut route = selected();
    assert!(route.set_identity("synthetic-edge"));
    route
}

#[tokio::test]
async fn d8_gateway_trust_and_consent_same_attempt() {
    let (lane, _halt, mut rx) = fixture(Language::En);
    let (driver, mut other) = pair();
    let stages = driver.stages.clone();
    let direct = Arc::new(AtomicUsize::new(0));
    let store = FakeStore::new(Some(named()), None);
    let task = client(
        lane.clone(),
        store.clone(),
        mstsgu::adapter(driver),
        Some(named()),
        direct.clone(),
    );
    let mut statuses = vec![];
    let route = await_prompt(&mut rx, &mut statuses).await;
    assert_eq!(stages.load(Ordering::SeqCst), 0);
    answer_trust(&lane, &route, true);
    let login = await_prompt(&mut rx, &mut statuses).await;
    assert_eq!(stages.load(Ordering::SeqCst), 1);
    let Event::GatewayTrust { request, .. } = route else {
        unreachable!()
    };
    let wrong = Reply::GatewayLogin {
        request,
        accept: true,
    };
    assert!(answer(&lane.gate, wrong).is_err());
    assert_eq!(stages.load(Ordering::SeqCst), 1);
    answer_login(&lane, &login, true);
    // The RDP consumer writes on the very stream that passed the leaf check.
    let mut bytes = [0; 19];
    timeout(Duration::from_secs(2), other.read_exact(&mut bytes))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&bytes[..6], &[3, 0, 0, 19, 14, 0xe0]);
    assert_eq!(stages.load(Ordering::SeqCst), 2);
    other
        .write_all(&[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 3, 0, 8, 0, 5, 0, 0, 0])
        .await
        .unwrap();
    let err = finish(task).await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<Fault>(),
        Some(&Fault::Inspect(InspectFault::TargetRefused(5)))
    );
    closed(&mut other).await;
    assert_eq!(direct.load(Ordering::SeqCst), 0);
    assert_eq!(store.remembered(), 0);
}

#[tokio::test]
async fn d8_gateway_rejects_trust_and_consent_without_fallback() {
    for (case, expected, calls) in [
        (0, Fault::RouteDeclined, 0),
        (1, Fault::GatewayTrust, 1),
        (2, Fault::GatewayTrust, 1),
        (3, Fault::LoginDeclined, 1),
        (4, Fault::ConsentRequired, 2),
    ] {
        let (mut driver, mut other) = pair();
        match case {
            1 => driver.name_matches = false,
            2 => driver.observed = format!("SHA256:{}", "ab".repeat(32)),
            4 => driver.banner = true,
            _ => {}
        }
        let stages = driver.stages.clone();
        let (lane, _halt, mut rx) = fixture(Language::En);
        let direct = Arc::new(AtomicUsize::new(0));
        let store = FakeStore::new(Some(named()), None);
        let task = client(
            lane.clone(),
            store.clone(),
            mstsgu::adapter(driver),
            Some(named()),
            direct.clone(),
        );
        let mut statuses = vec![];
        let route = await_prompt(&mut rx, &mut statuses).await;
        answer_trust(&lane, &route, case != 0);
        if case >= 3 {
            let login = await_prompt(&mut rx, &mut statuses).await;
            answer_login(&lane, &login, case == 4);
        }
        let err = finish(task).await.unwrap_err();
        assert_eq!(err.downcast_ref::<Fault>(), Some(&expected));
        assert_eq!(stages.load(Ordering::SeqCst), calls);
        assert_eq!(direct.load(Ordering::SeqCst), 0);
        assert_eq!(store.remembered(), 0);
        closed(&mut other).await;
        no_more_prompts(&mut rx, &mut statuses);
    }
}

#[tokio::test]
async fn d8_gateway_cancel_or_late_reconnect_refuses() {
    let direct = Arc::new(AtomicUsize::new(0));
    let mut old_login = None;
    let mut old_input = None;
    for _ in 0..2 {
        let (lane, halt, mut rx) = fixture(Language::En);
        let (driver, mut other) = memory_pair::<true>();
        let stages = driver.stages.clone();
        let task = client(
            lane.clone(),
            FakeStore::new(Some(named()), None),
            mstsgu::adapter(driver),
            Some(named()),
            direct.clone(),
        );
        old_login = Some(sign_in(&lane, &mut rx, &stages, old_login).await);
        let Event::GatewayPassword { request, label, .. } =
            await_prompt(&mut rx, &mut vec![]).await
        else {
            panic!("expected a gateway-only prompt")
        };
        assert!(label.contains("edge.invalid:8443") && !label.contains("node.invalid"));
        let empty = || SecretText::new(String::new());
        assert!(answer(&lane.gate, Reply::Password(empty())).is_err());
        if let Some(old) = old_input.replace(request) {
            assert_ne!(old, request);
            assert!(answer(&lane.gate, Reply::GatewayPassword(old, empty())).is_err());
        }
        halt.send(true).unwrap();
        let err = finish(task).await.unwrap_err();
        assert_eq!(err.downcast_ref::<Fault>(), Some(&Fault::Cancelled));
        assert!(answer(&lane.gate, Reply::GatewayPassword(request, empty())).is_err());
        closed(&mut other).await;
        assert_eq!(stages.load(Ordering::SeqCst), 1);
        assert_eq!(direct.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn d8_gateway_rechecks_each_leg() {
    let pin = "ac".repeat(32);
    let policy = GwPinPolicy::new(&pin, peer::fingerprint).unwrap();
    assert!(GwPinPolicy::new("", peer::fingerprint).is_err());
    let matched = format!("SHA256:{}", pin.to_uppercase());
    let changed = format!("SHA256:{}", "ad".repeat(32));
    // An accepted OUT must confer no trust on IN or on a fresh OUT.
    for observed in [
        Some(&matched),
        Some(&changed),
        None,
        Some(&pin),
        Some(&matched),
    ] {
        let (stream, mut other) = duplex(8);
        match policy.check_leg(Ok(stream), |_| observed.cloned()) {
            Ok((mut admitted, actual)) => {
                assert_eq!(observed, Some(&matched));
                assert_eq!(actual, pin.to_uppercase());
                admitted.write_all(b"ok").await.unwrap();
                let mut received = [0; 2];
                other.read_exact(&mut received).await.unwrap();
                assert_eq!(&received, b"ok");
            }
            Err(err) => {
                assert_ne!(observed, Some(&matched));
                assert_eq!(mstsgu::classify(err.kind()), Fault::GatewayTrust);
            }
        }
        closed(&mut other).await;
    }
    let failed = Err::<DuplexStream, _>(std::io::ErrorKind::InvalidData.into());
    let rejection = policy
        .check_leg(failed, |_| panic!("a pin must not override a TLS refusal"))
        .unwrap_err();
    assert_eq!(mstsgu::classify(rejection.kind()), Fault::GatewayTrust);
}

#[tokio::test]
async fn d8_gateway_empty_reply_stops_before_provider_and_progress() {
    let (lane, _halt, mut rx) = fixture(Language::En);
    let (mut driver, mut other) = memory_pair::<true>();
    // Bound a regression at the provider boundary, before any RDP negotiation.
    driver.banner = true;
    let stages = driver.stages.clone();
    let direct = Arc::new(AtomicUsize::new(0));
    let task = client(
        lane.clone(),
        FakeStore::new(Some(named()), None),
        mstsgu::adapter(driver),
        Some(named()),
        direct.clone(),
    );
    sign_in(&lane, &mut rx, &stages, None).await;
    let mut statuses = vec![];
    let Event::GatewayPassword { request, .. } = await_prompt(&mut rx, &mut statuses).await else {
        panic!("expected a gateway prompt")
    };
    let empty = Reply::GatewayPassword(request, SecretText::new(String::new()));
    answer(&lane.gate, empty).unwrap();
    let err = finish(task).await.unwrap_err();
    no_more_prompts(&mut rx, &mut statuses);
    assert_eq!(stages.load(Ordering::SeqCst), 1, "{statuses:?}");
    assert_eq!(err.downcast_ref::<Fault>(), Some(&Fault::LoginMode));
    assert!(!statuses.iter().any(|s| s.contains("sign-in in progress")));
    assert_eq!(direct.load(Ordering::SeqCst), 0);
    closed(&mut other).await;
}

#[tokio::test]
async fn d8_gateway_fresh_input_reaches_only_the_verified_channel() {
    let (lane, _halt, mut rx) = fixture(Language::En);
    let direct = Arc::new(AtomicUsize::new(0));
    let mut previous = None;
    for _ in 0..2 {
        let (driver, mut remote) = memory_pair::<true>();
        let stages = driver.stages.clone();
        let store = FakeStore::new(Some(named()), None);
        let task = client(
            lane.clone(),
            store.clone(),
            mstsgu::adapter(driver),
            Some(named()),
            direct.clone(),
        );
        sign_in(&lane, &mut rx, &stages, None).await;
        let prompt = await_prompt(&mut rx, &mut vec![]).await;
        let Event::GatewayPassword { request, label, .. } = prompt else {
            panic!("expected a scoped input request")
        };
        assert!(label.contains("edge.invalid:8443") && label.contains("synthetic-edge"));
        let input = || SecretText::new("memory-only fixture".to_owned());
        if let Some(old) = previous.replace(request) {
            assert_ne!(old, request);
            assert!(answer(&lane.gate, Reply::GatewayPassword(old, input())).is_err());
        }
        assert!(answer(&lane.gate, Reply::Password(input())).is_err());
        assert_eq!(stages.load(Ordering::SeqCst), 1);
        answer(&lane.gate, Reply::GatewayPassword(request, input())).unwrap();
        let mut bytes = [0; 19];
        timeout(Duration::from_secs(2), remote.read_exact(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&bytes[..6], &[3, 0, 0, 19, 14, 0xe0]);
        assert_eq!(stages.load(Ordering::SeqCst), 2);
        assert!(answer(&lane.gate, Reply::GatewayPassword(request, input())).is_err());
        remote
            .write_all(&[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 3, 0, 8, 0, 5, 0, 0, 0])
            .await
            .unwrap();
        let err = finish(task).await.unwrap_err();
        assert_eq!(
            err.downcast_ref::<Fault>(),
            Some(&Fault::Inspect(InspectFault::TargetRefused(5)))
        );
        closed(&mut remote).await;
        assert_eq!(direct.load(Ordering::SeqCst), 0);
        assert_eq!(store.remembered(), 0);
    }
}

#[tokio::test]
async fn d8_gateway_changed_identity_invalidates_pending_input() {
    let (lane, _halt, mut rx) = fixture(Language::En);
    let (driver, mut other) = memory_pair::<true>();
    let stages = driver.stages.clone();
    let direct = Arc::new(AtomicUsize::new(0));
    let store = FakeStore::new(Some(named()), None);
    let task = client(
        lane.clone(),
        store.clone(),
        mstsgu::adapter(driver),
        Some(named()),
        direct.clone(),
    );
    sign_in(&lane, &mut rx, &stages, None).await;
    let prompt = await_prompt(&mut rx, &mut vec![]).await;
    let Event::GatewayPassword { request, .. } = prompt else {
        panic!("expected a scoped input request")
    };
    let mut edited = named();
    assert!(edited.set_identity("different-edge"));
    store.change_route(Some(edited));
    let response = Reply::GatewayPassword(request, SecretText::new(String::new()));
    answer(&lane.gate, response).unwrap();
    let err = finish(task).await.unwrap_err();
    assert_eq!(err.downcast_ref::<Fault>(), Some(&Fault::RouteChanged));
    assert_eq!(stages.load(Ordering::SeqCst), 1);
    assert_eq!(direct.load(Ordering::SeqCst), 0);
    closed(&mut other).await;
}

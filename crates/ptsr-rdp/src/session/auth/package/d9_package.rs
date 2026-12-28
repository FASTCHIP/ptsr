use super::super::{AUTH_TIMEOUT, FinalGate, system_kerberos_available};
use super::*;
use crate::Protocol;
use ironrdp_connector::sspi::{
    KdcResolution, KerberosConfig, NegotiateConfig, SecurityPackageType as Package,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const STRICT: Nla = Nla::SystemKerberosOnly;

#[cfg(windows)]
#[test]
fn gateway_http_binds_negotiation_to_the_verified_leaf() {
    use ironrdp_connector::sspi::{channel_bindings::ChannelBindings, credssp::HttpKerberos};
    use ring::digest::{SHA256, SHA384, digest};

    for (algorithm, expected) in [
        (&rcgen::PKCS_ECDSA_P256_SHA256, &SHA256),
        (&rcgen::PKCS_ECDSA_P384_SHA384, &SHA384),
    ] {
        let key = rcgen::KeyPair::generate_for(algorithm).unwrap();
        let cert = rcgen::CertificateParams::new(vec!["gateway.test".into()])
            .unwrap()
            .self_signed(&key)
            .unwrap();
        let der = cert.der().as_ref();
        let encoded = HttpKerberos::endpoint_bindings(der).unwrap();
        let parsed = ChannelBindings::from_bytes(&encoded).unwrap();
        assert!(parsed.initiator.is_empty() && parsed.acceptor.is_empty());
        let mut data = b"tls-server-end-point:".to_vec();
        data.extend_from_slice(digest(expected, der).as_ref());
        assert_eq!(parsed.application_data, data);
        assert_eq!(encoded.len(), 32 + data.len());
        assert!(HttpKerberos::endpoint_bindings(&der[..der.len() - 1]).is_err());
    }
    assert!(HttpKerberos::endpoint_bindings(&[]).is_err());
}

#[test]
fn d9_strict_system_route_matches_supported_platform() {
    let supported = cfg!(any(windows, target_os = "linux"));
    assert_eq!(system_kerberos_available(), supported);
    assert_eq!(client_mode(STRICT, SYSTEM_KERBEROS).is_ok(), supported);
    #[cfg(target_os = "linux")]
    assert!(matches!(
        client_mode(STRICT, SYSTEM_KERBEROS),
        Ok(ClientMode::SystemGss)
    ));
}

fn gate(cancelled: &AtomicBool) -> FinalGate<'_> {
    FinalGate {
        attempt: Attempt::default(),
        mode: STRICT,
        selected: true,
        deadline: Instant::now() + AUTH_TIMEOUT,
        cancelled,
    }
}

#[test]
fn d9_final_package_uses_only_concrete_provider_variants() {
    let _: fn(&CredSspClient) -> Option<Package> = CredSspClient::completed_client_package;
    for (reported, expected) in [
        (Some(Package::Kerberos), Confirmed::Kerberos),
        (Some(Package::Ntlm), Confirmed::Ntlm),
        (Some(Package::Negotiate), Confirmed::Unknown),
        (Some(Package::Pku2u), Confirmed::Unknown),
        (Some(Package::Other("Kerberos".into())), Confirmed::Unknown),
        (None, Confirmed::Unknown),
    ] {
        assert_eq!(Confirmed::from(reported), expected);
    }
}

#[test]
fn d9_strict_mode_requires_restriction_before_context_creation() {
    assert!(matches!(
        client_mode(STRICT, None),
        Err(Failure::ProviderUnavailable)
    ));
    assert!(matches!(
        client_mode(Nla::KerberosOnly { kdc_port: 1088 }, SYSTEM_KERBEROS),
        Err(Failure::ProviderUnavailable)
    ));
    assert!(matches!(
        client_mode(Nla::Ntlm, None),
        Ok(ClientMode::Ntlm(_))
    ));
    assert!(matches!(
        client_mode(Nla::ConfirmNtlm, None),
        Err(Failure::Provider)
    ));

    #[cfg(windows)]
    assert!(matches!(
        client_mode(STRICT, SYSTEM_KERBEROS),
        Ok(ClientMode::SystemKerberos)
    ));
}

#[test]
fn d9_strict_preflight_rejects_unrestricted_provider() {
    // Configuration values only: never construct a provider or resolve a KDC.
    let config = |list| {
        let inert = KerberosConfig::new(KdcResolution::KdcUrl(None), "mock".into());
        NegotiateConfig::new(Box::new(inert), list, "mock".into())
    };
    for list in [
        None,
        Some("kerberos,!ntlm".into()),
        Some("kerberos,ntlm".into()),
        Some("!kerberos".into()),
        Some("!ntlm".into()),
        Some(String::new()),
    ] {
        assert!(matches!(
            client_mode(STRICT, Some(ClientMode::Negotiate(config(list)))),
            Err(Failure::ProviderUnavailable)
        ));
    }
    assert!(matches!(
        client_mode(STRICT, Some(ClientMode::Ntlm(Default::default()))),
        Err(Failure::ProviderUnavailable)
    ));
}

#[test]
fn d9_intermediate_state_does_not_query_package() {
    let result = Attempt::default().provider_result(false, || panic!("premature query"));
    assert!(matches!(result, Err(Failure::Unconfirmed)));
}

#[test]
fn d9_only_matching_final_enum_reaches_the_same_session() {
    let stop = AtomicBool::default();
    for (mode, selected, report, expected) in [
        (
            STRICT,
            true,
            Some(Package::Kerberos),
            Some(Protocol::Kerberos),
        ),
        (STRICT, false, Some(Package::Kerberos), None),
        (STRICT, true, Some(Package::Ntlm), None),
        (STRICT, true, Some(Package::Negotiate), None),
        (STRICT, true, Some(Package::Other("Kerberos".into())), None),
        (STRICT, true, None, None),
        (Nla::Ntlm, false, Some(Package::Ntlm), Some(Protocol::Ntlm)),
        (Nla::Ntlm, true, Some(Package::Kerberos), None),
        (Nla::ConfirmNtlm, false, Some(Package::Ntlm), None),
    ] {
        let current = FinalGate {
            mode,
            selected,
            ..gate(&stop)
        };
        let reply = current.attempt.clone().provider_result(true, || report);
        let mut sent = false;
        let mut activated = None;
        let result = current.finish(
            reply,
            || {
                sent = true;
                Ok("current")
            },
            |recipient, protocol| {
                assert_eq!(recipient, "current");
                activated = Some(protocol);
                Ok(())
            },
        );
        assert_eq!(sent, expected.is_some());
        assert_eq!(activated, expected);
        assert_eq!(
            result.map(|(p, ())| p),
            expected.ok_or(Failure::Unconfirmed)
        );
    }
}

#[test]
fn d9_cancel_then_reconnect_disallows_late_enum() {
    let old_stop = AtomicBool::default();
    let old = gate(&old_stop);
    let origin = old.attempt.clone();
    old_stop.store(true, Ordering::Release);
    let stop = AtomicBool::default();
    let current = gate(&stop);
    let late = origin.provider_result(true, || Some(Package::Kerberos));
    let never_send = || -> Result<(), Failure> { panic!("unexpected final send") };
    let never_activate = |(), _| -> Result<(), Failure> { panic!("unexpected activation") };
    assert_eq!(
        current.finish(late, never_send, never_activate),
        Err(Failure::Unconfirmed)
    );
    let reply = old
        .attempt
        .clone()
        .provider_result(true, || Some(Package::Kerberos));
    assert_eq!(
        old.finish(reply, never_send, never_activate),
        Err(Failure::Cancelled)
    );

    let fresh = gate(&stop);
    let reply = fresh
        .attempt
        .clone()
        .provider_result(true, || Some(Package::Kerberos));
    assert_eq!(
        fresh.finish(reply, || Ok(()), |(), p| Ok(p)),
        Ok((Protocol::Kerberos, Protocol::Kerberos))
    );
}

#[test]
fn d9_error_or_expired_attempt_never_sends_or_activates() {
    let stop = AtomicBool::default();
    let expired = FinalGate {
        deadline: Instant::now(),
        ..gate(&stop)
    };
    let reply = expired
        .attempt
        .clone()
        .provider_result(true, || Some(Package::Kerberos));
    for (current, result, failure) in [
        (expired, reply, Failure::Timeout),
        (gate(&stop), Err(Failure::Provider), Failure::Provider),
    ] {
        assert_eq!(
            current.finish(
                result,
                || -> Result<(), Failure> { panic!("unexpected final send") },
                |(), _| -> Result<(), Failure> { panic!("unexpected activation") },
            ),
            Err(failure)
        );
    }
}

#[test]
fn d9_local_confirmation_is_not_delivery_or_activation() {
    for failure in [Failure::Transport, Failure::Cancelled, Failure::Activation] {
        let stop = AtomicBool::default();
        let current = gate(&stop);
        let reply = current
            .attempt
            .clone()
            .provider_result(true, || Some(Package::Kerberos));
        let mut activated = false;
        let result = current.finish(
            reply,
            || {
                if failure == Failure::Transport {
                    return Err(failure);
                }
                if failure == Failure::Cancelled {
                    stop.store(true, Ordering::Release);
                }
                Ok(())
            },
            |(), protocol| {
                assert_eq!(protocol, Protocol::Kerberos);
                activated = true;
                Err::<(), _>(Failure::Activation)
            },
        );
        assert_eq!(result, Err(failure));
        assert_eq!(activated, failure == Failure::Activation);
    }
}

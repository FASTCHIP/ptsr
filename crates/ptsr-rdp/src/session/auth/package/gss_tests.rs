//! Memory peer at the GSS boundary. Exercise the real SSPI CredSSP client,
//! TLS key binding, TSRequest codecs and activation gate, without a KDC.
use super::super::{AUTH_TIMEOUT, AuthRequest, SessionIo, authenticate, spnego};
use super::*;
use crate::Protocol;
use ironrdp_connector::sspi::credssp::{
    endpoint_application_data, system_gss::*, write_ts_credentials,
};
use ironrdp_connector::sspi::{AuthIdentityBuffers, CredentialsBuffers, Result as NativeResult};
use ring::digest::{SHA256, SHA384, digest};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const USER: &str = "fixture@LAB.INVALID";
const HOST: &str = "node.lab.invalid";
const KEY: &[u8] = b"synthetic peer key";

#[cfg(target_os = "linux")]
#[test]
fn a2_mit_offline_oid_import_and_release_only() {
    offline_name_check().unwrap();
    // The factory constructs a client; only prepare() would acquire a credential.
    let unopened = SspiFactory
        .open(
            Attempt::default(),
            Nla::SystemKerberosOnly,
            HOST,
            USER,
            SecretText::new("fixture".into()),
            KEY.to_vec(),
        )
        .unwrap();
    assert!(matches!(unopened.confirm(), Err(Failure::Unconfirmed)));
}

#[test]
fn a2_gss_endpoint_uses_each_der_not_pin_or_sspi_header() {
    let mut previous = Vec::new();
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
        let data = endpoint_application_data(der).unwrap();
        assert_eq!(
            data.strip_prefix(b"tls-server-end-point:"),
            Some(digest(expected, der).as_ref())
        );
        assert_ne!(data, previous);
        previous = data;
        assert!(endpoint_application_data(&der[..der.len() - 1]).is_err());
    }
    assert!(endpoint_application_data(&[]).is_err());
}

fn field(tag: u8, data: &[u8]) -> Vec<u8> {
    assert!(data.len() < 128);
    [vec![tag, data.len() as u8], data.to_vec()].concat()
}
fn ap(id: u8, tag: u8) -> Vec<u8> {
    field(0x60, &[field(6, KRB5), vec![id, 0, tag, 0]].concat())
}
fn reply() -> Vec<u8> {
    let fields = [
        field(0xa0, &[10, 1, 0]),
        field(0xa1, &field(6, KRB5)),
        field(0xa2, &field(4, &ap(2, 0x6f))),
    ]
    .concat();
    field(0xa1, &field(0x30, &fields))
}

struct Script {
    scope: Scope,
    scenario: String,
    round: u8,
    messages: u8,
}
fn scripted(scope: &Scope, scenario: &str) -> NativeResult<Box<dyn Initiator>> {
    assert!(scope.user == USER && scope.service == "TERMSRV/node.lab.invalid@LAB.INVALID");
    assert!(scope.binding.is_empty());
    Ok(Box::new(Script {
        scope: scope.clone(),
        scenario: scenario.into(),
        round: 0,
        messages: 0,
    }))
}
impl Initiator for Script {
    fn inquire(&mut self) -> NativeResult<Facts> {
        let mut f = Facts {
            scope: self.scope.clone(),
            mechanism: KRB5.to_vec(),
            expires: Instant::now() + AUTH_TIMEOUT,
            flags: REQUIRED,
            local: true,
            complete: self.round == 2,
        };
        match (self.scenario.as_str(), self.round, self.messages) {
            ("preexisting", 0, _) => f.complete = true,
            ("foreign", 1, _) | ("late", 2, 3) => f.scope.owner = Arc::new(()),
            ("early", 1, _) => f.complete = true,
            ("other-oid", 1, _) | ("switch", 2, _) => f.mechanism.clear(),
            ("expired", 2, _) => f.expires = Instant::now(),
            ("wrong-user", 2, _) => f.scope.user.push('x'),
            ("wrong-target", 2, _) => f.scope.service.push('x'),
            ("acceptor", 2, _) => f.local = false,
            ("anonymous", 2, _) => f.flags |= 64,
            ("delegated", 2, _) => f.flags |= 1,
            ("no-mutual", 2, _) => f.flags &= !2,
            ("no-replay", 2, _) => f.flags &= !4,
            ("no-sequence", 2, _) => f.flags &= !8,
            ("no-conf", 2, _) => f.flags &= !16,
            ("no-integ", 2, _) => f.flags &= !32,
            ("incomplete", 2, _) => f.complete = false,
            _ => {}
        }
        Ok(f)
    }
    fn init(&mut self, peer: Option<&[u8]>) -> NativeResult<Vec<u8>> {
        self.round += 1;
        match self.round {
            1 => {
                assert!(peer.is_none());
                let mut token = ap(1, 0x6e);
                match self.scenario.as_str() {
                    "bad-offer" => token = b"NTLMSSP\0".to_vec(),
                    "trailing-offer" => token.push(0),
                    _ => (),
                }
                Ok(token)
            }
            2 => {
                assert_eq!(peer, Some(ap(2, 0x6f).as_slice()));
                if self.scenario == "native-error" {
                    return Err(SspiError::new(ErrorKind::MutualAuthFailed, "fixture"));
                }
                Ok(Vec::new())
            }
            _ => panic!("GSS retry"),
        }
    }
    fn message(&mut self, data: &[u8], outgoing: bool) -> NativeResult<(Vec<u8>, bool)> {
        assert_eq!(self.round, 2);
        self.messages += 1;
        // Identity markers only: the real CredSSP implementation must still
        // compute and verify the two different nonce/key hashes.
        match (self.messages, outgoing) {
            (1, true) => Ok((data.to_vec(), self.scenario != "public-clear")),
            (2, false) => Ok((data.to_vec(), self.scenario != "server-clear")),
            (3, true) => {
                let credentials = CredentialsBuffers::AuthIdentity(AuthIdentityBuffers::from_utf8(
                    USER,
                    "",
                    &self.scenario,
                ));
                let expected = Zeroizing::new(
                    write_ts_credentials(&credentials, CredSspMode::WithCredentials).unwrap(),
                );
                assert!(data == expected.as_slice());
                Ok((vec![77], self.scenario != "auth-clear"))
            }
            _ => panic!("unexpected message"),
        }
    }
    fn get_mic(&mut self, _: &[u8]) -> NativeResult<Vec<u8>> {
        panic!("unexpected MIC")
    }
    fn verify_mic(&mut self, _: &[u8], _: &[u8]) -> NativeResult<()> {
        panic!("unexpected MIC")
    }
}
struct Factory;
impl ProviderFactory for Factory {
    fn open(
        &self,
        attempt: Attempt,
        mode: Nla,
        host: &str,
        user: &str,
        secret: SecretText,
        key: Vec<u8>,
    ) -> Result<Box<dyn Provider>, Failure> {
        assert_eq!(mode, Nla::SystemKerberosOnly);
        gss_provider(attempt, host, user, secret, key, scripted)
    }
}

#[derive(Default)]
struct Peer {
    sent: usize,
    activated: bool,
    binding: Vec<u8>,
    scenario: &'static str,
}
impl SessionIo for Peer {
    type Activated = ();
    fn send_request(&mut self, req: &TsRequest, _: Instant, _: &AtomicBool) -> Result<(), Failure> {
        let mut buf = Vec::new();
        req.encode_ts_request(&mut buf).unwrap();
        let req = TsRequest::from_buffer(&buf).unwrap();
        self.sent += 1;
        match self.sent {
            1 => {
                assert!(spnego::offer(req.nego_tokens.as_deref().unwrap()));
                assert!(req.pub_key_auth.is_none() && req.auth_info.is_none());
            }
            2 => {
                let nonce = req.client_nonce.unwrap();
                let hash = |direction: &[u8]| {
                    digest(&SHA256, &[direction, &nonce, KEY].concat())
                        .as_ref()
                        .to_vec()
                };
                assert_eq!(
                    req.pub_key_auth.unwrap(),
                    hash(b"CredSSP Client-To-Server Binding Hash\0")
                );
                assert!(req.auth_info.is_none());
                self.binding = hash(b"CredSSP Server-To-Client Binding Hash\0");
            }
            3 => assert_eq!(req.auth_info, Some(vec![77])),
            _ => panic!("unexpected retry"),
        }
        Ok(())
    }
    fn read_request(&mut self, _: Instant, cancel: &AtomicBool) -> Result<TsRequest, Failure> {
        let mut req = TsRequest::default();
        if self.sent == 1 {
            let mut token = reply();
            if self.scenario == "trailing" {
                token.push(0);
            }
            req.nego_tokens = Some(token);
        } else {
            if self.scenario == "cancel" {
                cancel.store(true, Ordering::Release);
            }
            if self.scenario == "wrong-key" {
                self.binding[0] ^= 1;
            }
            if self.scenario == "extra-token" {
                req.nego_tokens = Some(reply());
            }
            req.pub_key_auth = Some(self.binding.clone());
        }
        Ok(req)
    }
    fn exchange_kdc(
        &mut self,
        _: SocketAddr,
        _: &[u8],
        _: Instant,
        _: &AtomicBool,
    ) -> Result<Vec<u8>, Failure> {
        panic!("library KDC")
    }
    fn activate(&mut self, mechanism: Protocol, _: Instant) -> Result<(), Failure> {
        assert_eq!(mechanism, Protocol::Kerberos);
        assert_eq!(self.sent, 3);
        self.activated = true;
        Ok(())
    }
}
fn run(scenario: &'static str) -> (Result<(Protocol, ()), Failure>, Peer) {
    let mut peer = Peer {
        scenario,
        ..Peer::default()
    };
    let result = authenticate(
        &mut peer,
        &Factory,
        AuthRequest {
            mode: Nla::SystemKerberosOnly,
            host: HOST,
            username: USER,
            secret: SecretText::new(scenario.into()),
            key: KEY.to_vec(),
            deadline: Instant::now() + AUTH_TIMEOUT,
            cancelled: &AtomicBool::default(),
        },
    );
    (result, peer)
}

#[test]
fn a2_gss_credssp_with_credentials_and_both_bindings() {
    let (result, peer) = run("fixture");
    assert_eq!(result, Ok((Protocol::Kerberos, ())));
    assert!(peer.activated);
}
#[test]
fn a2_gss_rejects_foreign_expired_missing_flags_replay_and_cleartext() {
    for (sent, cases) in [
        (
            0,
            &[
                "preexisting",
                "foreign",
                "early",
                "other-oid",
                "bad-offer",
                "trailing-offer",
            ][..],
        ),
        (
            1,
            &[
                "expired",
                "wrong-user",
                "wrong-target",
                "switch",
                "acceptor",
                "anonymous",
                "delegated",
                "no-mutual",
                "no-replay",
                "no-sequence",
                "no-conf",
                "no-integ",
                "incomplete",
                "public-clear",
                "native-error",
                "trailing",
            ][..],
        ),
        (
            2,
            &[
                "wrong-key",
                "extra-token",
                "server-clear",
                "auth-clear",
                "late",
                "cancel",
            ][..],
        ),
    ] {
        for scenario in cases {
            let (result, peer) = run(scenario);
            assert!(result.is_err() && !peer.activated, "{scenario}");
            assert_eq!(peer.sent, sent, "{scenario}");
            if *scenario == "cancel" {
                assert_eq!(result, Err(Failure::Cancelled));
            }
        }
    }
}
#[test]
fn a2_gss_requires_delegation_mode_and_single_attempt() {
    let owner = Arc::new(());
    let mut client = CredSspClient::new(
        KEY.to_vec(),
        AuthIdentity {
            username: Username::new(USER, None).unwrap(),
            password: "fixture".to_owned().into(),
        }
        .into(),
        CredSspMode::CredentialLess,
        ClientMode::SystemGss,
        format!("TERMSRV/{HOST}"),
    )
    .unwrap();
    assert!(
        client
            .prepare_gssapi(owner.clone(), |_, _| panic!("no acquisition"))
            .is_err()
    );
    let mut session = Session::open(
        owner.clone(),
        USER,
        &format!("TERMSRV/{HOST}"),
        "fixture",
        Vec::new(),
        scripted,
    )
    .unwrap();
    let mut out = Vec::new();
    session.step(&[], &mut out).unwrap();
    assert!(session.confirm(&owner).is_err());
    assert!(session.pending(&Arc::new(())).is_err());
    session.step(&reply(), &mut out).unwrap();
    assert!(out.is_empty());
    session.confirm(&owner).unwrap();
    assert!(session.confirm(&Arc::new(())).is_err());
    assert!(session.step(&reply(), &mut out).is_err());
    assert!(session.confirm(&owner).is_err());
}

#[test]
fn a2_gss_does_not_acquire_empty_or_implicit_identity() {
    for (host, user, password, key) in [
        (HOST, USER, "", KEY),
        (HOST, USER, "bad\0value", KEY),
        (HOST, USER, "fixture", &[][..]),
        ("node", USER, "fixture", KEY),
        (HOST, "fixture", "fixture", KEY),
    ] {
        assert!(
            gss_provider(
                Attempt::default(),
                host,
                user,
                SecretText::new(password.into()),
                key.to_vec(),
                |_, _| panic!("no acquisition")
            )
            .is_err()
        );
    }
}

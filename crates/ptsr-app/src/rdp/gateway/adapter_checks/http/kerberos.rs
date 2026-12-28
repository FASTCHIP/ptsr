//! Synthetic GSS boundary. No ticket, real identity, TLS listener or network.
use super::*;
use ironrdp_mstsgu::GwSessionAuthentication;
use ironrdp_mstsgu::test_support::{GssResult, gss::*};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;

// Empty AP envelopes (the scripted initiator, not a real GSS library, accepts
// these). NegTokenResp: accepted + AP-REP; request-MIC + AP-REP; final MIC.
const ACCEPT: &str = "oSkwJ6ADCgEAoQsGCSqGSIb3EgECAqITBBFgDwYJKoZIhvcSAQICAgBvAA==";
const MIC: &str = "oSkwJ6ADCgEDoQsGCSqGSIb3EgECAqITBBFgDwYJKoZIhvcSAQICAgBvAA==";
const FINAL: &str = "oRIwEKADCgEAowkEB2ZpeHR1cmU=";
const OFFER: &[u8] = b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: NTLM, Negotiate, Basic realm=\"fixture\"\r\nContent-Length: 0\r\n\r\n";

// Unsigned ASN.1 fixtures for the endpoint hash only, never for TLS trust.
fn leaves() -> [Vec<u8>; 2] {
    let a = b"\x30\x6c\x30\x57\xa0\x03\x02\x01\x02\x02\x01\x01\x30\x0d\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x01\x0b\x05\x00\x30\x00\x30\x1e\x17\x0d200101000000Z\x17\x0d300101000000Z\x30\x00\x30\x1a\x30\x0d\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x01\x01\x05\x00\x03\x09\x00\x30\x06\x02\x01\x03\x02\x01\x03\x30\x0d\x06\x09\x2a\x86\x48\x86\xf7\x0d\x01\x01\x0b\x05\x00\x03\x02\x00\x00";
    let mut b = a.to_vec();
    b[11] = 2;
    [a.to_vec(), b]
}
const OUT_HASH: &[u8] = b"\xfc\xdd\x45\xd0\xa0\x1e\x35\x7a\xfe\x9c\x32\x4b\x5d\x13\xe0\x6a\x8e\x58\x96\xf3\xc5\xec\x86\xce\x4d\x96\xce\xf6\x1a\x03\x2c\x62";
const IN_HASH: &[u8] = b"\x9e\xcb\x3b\xd0\x24\x6b\xb1\x16\x3c\x41\xe9\x4e\xc0\xd8\x95\x0c\x30\x25\x7a\xb6\xe5\x64\x6d\x38\x4b\xe2\x74\xc4\x29\xf8\xcf\xec";

struct Script {
    scope: Scope,
    scenario: String,
    input: bool,
    round: u8,
    mic_sent: bool,
}
fn acquire(scope: &Scope, scenario: &str) -> GssResult<Box<dyn Initiator>> {
    assert!(scope.user == "edge@LAB.INVALID" && scope.service == "HTTP/gateway.test@LAB.INVALID");
    let digest = scope
        .binding
        .strip_prefix(b"tls-server-end-point:")
        .unwrap();
    assert!(digest == IN_HASH || digest == OUT_HASH);
    Ok(Box::new(Script {
        scope: scope.clone(),
        scenario: scenario.into(),
        input: digest == IN_HASH,
        round: 0,
        mic_sent: false,
    }))
}
impl Initiator for Script {
    fn inquire(&mut self) -> GssResult<Facts> {
        let mut f = Facts {
            scope: self.scope.clone(),
            mechanism: KRB5.to_vec(),
            expires: Instant::now() + LIMIT,
            flags: REQUIRED,
            local: true,
            complete: self.round == 2,
        };
        match (self.scenario.as_str(), self.input, self.round) {
            ("pre-mech", false, 1) => f.mechanism.clear(),
            ("wrong-owner", true, 2) => f.scope.owner = Arc::new(()),
            ("wrong-cbt", true, 2) => f.scope.binding.clear(),
            ("wrong-target", true, 2) => f.scope.service.push('X'),
            ("expired", true, 2) => f.expires = Instant::now(),
            ("incomplete", true, 2) => f.complete = false,
            ("no-mutual", true, 2) => f.flags &= !2,
            ("wrong-mech", true, 2) => f.mechanism.clear(),
            _ => {}
        }
        Ok(f)
    }
    fn init(&mut self, peer: Option<&[u8]>) -> GssResult<Vec<u8>> {
        self.round += 1;
        match self.round {
            1 => {
                assert!(peer.is_none());
                Ok(
                    b"\x60\x0f\x06\x09\x2a\x86\x48\x86\xf7\x12\x01\x02\x02\x01\x00\x6e\x00"
                        .to_vec(),
                )
            }
            2 => {
                assert!(peer.is_some_and(|p| p.ends_with(&[2, 0, 0x6f, 0])));
                Ok(Vec::new())
            }
            _ => panic!("reused HTTP context"),
        }
    }
    fn get_mic(&mut self, list: &[u8]) -> GssResult<Vec<u8>> {
        assert!(self.input && !self.mic_sent && self.round == 2 && list.ends_with(KRB5));
        self.mic_sent = true;
        Ok(b"fixture".to_vec())
    }
    fn verify_mic(&mut self, list: &[u8], mic: &[u8]) -> GssResult<()> {
        assert!(self.mic_sent && list.ends_with(KRB5) && mic == b"fixture");
        Ok(())
    }
    fn message(&mut self, _: &[u8], _: bool) -> GssResult<(Vec<u8>, bool)> {
        panic!("HTTP must not delegate")
    }
}

async fn challenge(peer: &mut DuplexStream, leg: &str) -> String {
    let id = head(peer, leg, false).await;
    peer.write_all(OFFER).await.unwrap();
    assert_eq!(request_head(peer, leg, true, true).await, id);
    id
}
async fn finish(peer: &mut DuplexStream, token: &str, out: bool) {
    let body = if out {
        "8192\r\n\r\n0123456789"
    } else {
        "0\r\n\r\n"
    };
    let response =
        format!("HTTP/1.1 200 OK\r\nWWW-Authenticate: Negotiate {token}\r\nContent-Length: {body}");
    peer.write_all(response.as_bytes()).await.unwrap();
}
async fn pair(out: &mut DuplexStream, input: &mut DuplexStream) -> String {
    let id = challenge(out, "OUT").await;
    finish(out, ACCEPT, true).await;
    assert_eq!(challenge(input, "IN").await, id);
    id
}

#[tokio::test]
async fn a2_http_mutual_out_and_in_mic_reach_tunnel_only_after_final_proof() {
    for late in [false, true] {
        let (a, mut out) = duplex(8192);
        let (b, mut input) = duplex(8192);
        let active = Arc::new(AtomicBool::new(true));
        let guard = active.clone();
        let client = GatewayTransport::connect_paired_kerberos(
            a,
            b,
            leaves(),
            "success",
            move || guard.load(Ordering::Acquire),
            acquire,
        );
        let server = async {
            let id = pair(&mut out, &mut input).await;
            let more = format!(
                "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Negotiate {MIC}\r\nContent-Length: 0\r\n\r\n"
            );
            input.write_all(more.as_bytes()).await.unwrap();
            assert_eq!(request_head(&mut input, "IN", true, true).await, id);
            finish(&mut input, FINAL, false).await;
            assert_eq!(head(&mut input, "IN", false).await, id);
            in_packet(&mut input, 1).await;
            out_packet(&mut out, 2, &[0, 0, 0, 0, 1, 0, 0, 0, 0, 0]).await;
            in_packet(&mut input, 4).await;
            out_packet(&mut out, 5, &[0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 6, 0, 0, 0]).await;
            in_packet(&mut input, 6).await;
            out_packet(
                &mut out,
                7,
                &[0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 64, 1, 0, 0, 0],
            )
            .await;
            in_packet(&mut input, 8).await;
            if late {
                active.store(false, Ordering::Release);
            }
            out_packet(&mut out, 9, &[0; 8]).await;
        };
        let (link, ()) = timeout(LIMIT, async { tokio::join!(client, server) })
            .await
            .unwrap();
        if late {
            assert!(matches!(
                link.err().unwrap().kind(),
                GwErrorKind::SignInUnconfirmed
            ));
            continue;
        }
        let link = link.unwrap();
        assert_eq!(link.session_authentication(), GwSessionAuthentication::Http);
        assert_eq!(link.enforced_idle_minutes(), Some(1));
        assert_eq!(link.tunnel_policy().redirection_flags, Some(0x4000_0000));
    }
}

#[tokio::test]
async fn a2_no_fallback_or_in_for_unconfirmed_out() {
    for case in [
        "no-leaf",
        "basic",
        "ntlm",
        "bare",
        "pre-mech",
        "duplicate",
        "malformed",
        "wrong-token",
        "mixed",
    ] {
        let (a, mut out) = duplex(8192);
        let (b, mut unused) = duplex(8192);
        let mut certs = leaves();
        if case == "no-leaf" {
            certs[0].clear();
        }
        let client = GatewayTransport::connect_paired_kerberos(a, b, certs, case, || true, acquire);
        let server = async {
            if case == "no-leaf" {
                return;
            }
            head(&mut out, "OUT", false).await;
            match case {
                "basic" => out.write_all(CHALLENGE).await.unwrap(),
                "ntlm" => out.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: NTLM\r\nContent-Length: 0\r\n\r\n").await.unwrap(),
                "bare" => out.write_all(START).await.unwrap(),
                _ => {
                    out.write_all(OFFER).await.unwrap();
                    if case == "pre-mech" { return; }
                    request_head(&mut out,"OUT",true,true).await;
                    let token = match case {
                        "duplicate" => format!("{ACCEPT}\r\nWWW-Authenticate: Negotiate {ACCEPT}"),
                        "mixed" => format!("{ACCEPT}, NTLM"),
                        "wrong-token" => "oQcwBaADCgEA".into(),
                        _ => "!?".into(),
                    };
                    finish(&mut out,&token,true).await;
                }
            }
        };
        let (result, ()) = timeout(LIMIT, async { tokio::join!(client, server) })
            .await
            .unwrap();
        assert!(result.is_err(), "{case}");
        assert_eq!(
            timeout(LIMIT, out.read(&mut [0])).await.unwrap().unwrap(),
            0,
            "{case}"
        );
        assert_eq!(unused.read(&mut [0]).await.unwrap(), 0, "{case}");
    }
}

#[tokio::test]
async fn a2_http_unconfirmed_in_or_late_reply_never_opens_data() {
    for case in [
        "wrong-owner",
        "wrong-cbt",
        "wrong-target",
        "expired",
        "incomplete",
        "no-mutual",
        "wrong-mech",
        "no-final",
        "owed-mic",
        "cancel",
    ] {
        let (a, mut out) = duplex(8192);
        let (b, mut input) = duplex(8192);
        let active = Arc::new(AtomicBool::new(true));
        let guard = active.clone();
        let client = GatewayTransport::connect_paired_kerberos(
            a,
            b,
            leaves(),
            case,
            move || guard.load(Ordering::Acquire),
            acquire,
        );
        let server = async {
            pair(&mut out, &mut input).await;
            if case == "cancel" {
                active.store(false, Ordering::Release);
            }
            match case {
                "no-final" => input.write_all(OK).await.unwrap(),
                "owed-mic" => finish(&mut input, MIC, false).await,
                _ => finish(&mut input, ACCEPT, false).await,
            }
        };
        let (result, ()) = timeout(LIMIT, async { tokio::join!(client, server) })
            .await
            .unwrap();
        let err = result.err().expect("IN accepted");
        assert!(
            matches!(err.kind(), GwErrorKind::SignInUnconfirmed),
            "{case}"
        );
        assert!(!err.to_string().contains("LAB.INVALID"));
        assert_eq!(
            timeout(LIMIT, input.read(&mut [0])).await.unwrap().unwrap(),
            0,
            "{case}"
        );
    }
}

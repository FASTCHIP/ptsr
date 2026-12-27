//! Two independent in-memory HTTP streams. Never contact a host or use the OS identity.
use super::{Fault, Language, fixture, mstsgu};
use ironrdp_mstsgu::{GwErrorKind, test_support::GatewayTransport};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::io::{
    AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf, duplex,
};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(3);
const CHALLENGE: &[u8] = b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"fixture\"\r\nContent-Length: 0\r\n\r\n";
const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n";
const DENIED: &[u8] = b"HTTP/1.1 403 Forbidden\r\nContent-Length: 15\r\n\r\n";
const START: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 18\r\n\r\n0123456789";
const PACKET: &[u8] = &[13, 0, 0, 0, 8, 0, 0, 0];

// Consume only one request head. Do not log or retain authentication fields.
async fn head(peer: &mut DuplexStream, leg: &str, auth: bool) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        assert!(bytes.len() < 8192);
        bytes.push(peer.read_u8().await.unwrap());
    }
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(text.starts_with(&format!(
        "RDG_{leg}_DATA /remoteDesktopGateway/ HTTP/1.1\r\n"
    )));
    let field = |key: &str| {
        text.lines()
            .filter_map(|s| s.split_once(':'))
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.trim())
    };
    assert!(field("Authorization").is_some() == auth);
    assert!(field("Upgrade").is_none());
    assert!(field("Host") == Some("gateway.test"));
    let id = field("Rdg-Connection-Id").unwrap();
    assert!(id.starts_with('{') && id.ends_with('}'));
    id.to_owned()
}
async fn challenged(peer: &mut DuplexStream, leg: &str) -> String {
    let id = head(peer, leg, false).await;
    peer.write_all(CHALLENGE).await.unwrap();
    assert_eq!(head(peer, leg, true).await, id);
    id
}

#[tokio::test]
async fn denied_out_is_not_lost_when_the_body_is_cut_short() {
    let (out, mut server) = duplex(8192);
    let (input, mut unused) = duplex(8192);
    let client = GatewayTransport::connect_paired(out, input);
    let reject = async {
        challenged(&mut server, "OUT").await;
        server.write_all(DENIED).await.unwrap();
        server.shutdown().await.unwrap();
    };
    let (result, ()) = timeout(LIMIT, async { tokio::join!(client, reject) })
        .await
        .unwrap();
    let err = result.err().expect("denied OUT cannot open a tunnel");
    assert!(matches!(err.kind(), GwErrorKind::HttpStatus(403)), "{err}");
    assert_eq!(unused.read(&mut [0]).await.unwrap(), 0);
}

#[tokio::test]
async fn incomplete_out_never_starts_an_in_request() {
    for len in 0..10 {
        let (out, mut server) = duplex(8192);
        let (input, mut unused) = duplex(8192);
        let client = GatewayTransport::connect_paired(out, input);
        let reject = async {
            challenged(&mut server, "OUT").await;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n\r\n{}",
                "x".repeat(len)
            );
            server.write_all(response.as_bytes()).await.unwrap();
            assert_eq!(
                unused.read(&mut [0]).await.unwrap(),
                0,
                "premature IN at {len}"
            );
        };
        let (result, ()) = timeout(LIMIT, async { tokio::join!(client, reject) })
            .await
            .unwrap();
        let err = result.err().expect("short OUT accepted");
        assert!(matches!(err.kind(), GwErrorKind::PacketEof), "{err}");
        assert_eq!(
            mstsgu::phase(err.kind(), &err.to_string()),
            Fault::GatewayStep("OUTSEED", "MS-TSGU EOF", None)
        );
    }
}

// Turn the peer's controlled half-close into an OS-style read failure, not HTTP EOF.
struct Reset(DuplexStream);
impl AsyncRead for Reset {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.remaining();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if matches!(result, Poll::Ready(Ok(()))) && before > 0 && buf.remaining() == before {
            return Poll::Ready(Err(io::ErrorKind::ConnectionReset.into()));
        }
        result
    }
}
impl AsyncWrite for Reset {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, bytes)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[tokio::test]
async fn resets_identify_the_leg_and_request_without_disclosing_the_peer() {
    for (leg, auth, expected) in [
        ("OUT", false, "OUTSTARTRESET"),
        ("OUT", true, "OUTAUTHRESET"),
        ("IN", false, "INSTARTRESET"),
        ("IN", true, "INAUTHRESET"),
    ] {
        let (out, mut a) = duplex(8192);
        let (input, mut b) = duplex(8192);
        let client = GatewayTransport::connect_paired(Reset(out), Reset(input));
        let reject = async {
            let peer = if leg == "IN" {
                challenged(&mut a, "OUT").await;
                a.write_all(START).await.unwrap();
                &mut b
            } else {
                &mut a
            };
            if auth {
                challenged(peer, leg).await;
            } else {
                head(peer, leg, false).await;
            }
            peer.shutdown().await.unwrap();
        };
        let (result, ()) = timeout(LIMIT, async { tokio::join!(client, reject) })
            .await
            .unwrap();
        let err = result.err().expect("reset not reported");
        let fault = mstsgu::phase(err.kind(), &err.to_string());
        assert_eq!(
            fault,
            Fault::GatewayStep(expected, "MS-TSGU provider", None)
        );
        for lang in [Language::Ru, Language::En] {
            let (lane, _halt, _rx) = fixture(lang);
            let msg = fault.into_error(&lane).to_string();
            assert!(msg.contains(&format!("[GW:{expected}]")));
            assert!(msg.contains(lang.text("Соединение сброшено", "Connection reset")));
            assert!(!msg.contains("gateway.test") && !msg.contains("fixture"));
        }
    }
}

async fn paired() -> (GatewayTransport, DuplexStream, DuplexStream, String) {
    let (out, mut a) = duplex(8192);
    let (input, mut b) = duplex(8192);
    let client = GatewayTransport::connect_paired(out, input);
    let server = async {
        let id = challenged(&mut a, "OUT").await;
        let pos = START.len() - 3;
        a.write_all(&START[..pos]).await.unwrap();
        tokio::task::yield_now().await;
        a.write_all(&START[pos..]).await.unwrap();
        assert_eq!(challenged(&mut b, "IN").await, id);
        b.write_all(OK).await.unwrap();
        id
    };
    let (result, id) = tokio::join!(client, server);
    let mut channel = result.unwrap();
    channel.send_packet(PACKET).await.unwrap();
    assert_eq!(head(&mut b, "IN", false).await, id);
    (channel, a, b, id)
}

#[tokio::test]
async fn late_in_refusal_interrupts_pending_out_read() {
    timeout(LIMIT,async{
        let (mut channel,_open_out,mut incoming,_)=paired().await;
        let read=channel.read_packet();tokio::pin!(read);
        tokio::select!{biased; _=&mut read=>panic!("unexpected early result"),()=tokio::task::yield_now()=>{}}
        incoming.write_all(DENIED).await.unwrap();
        incoming.shutdown().await.unwrap();
        let err=read.await.unwrap_err();
        assert!(err.contains("unexpected http status 403"),"{err}");
    }).await.expect("IN refusal was hidden by a pending OUT read");
}

#[tokio::test]
async fn fragmented_out_survives_in_success_and_a_fresh_pair_gets_a_new_id() {
    timeout(LIMIT,async{
        let mut last=None;
        for _ in 0..2 {
            let (mut channel,mut out,mut incoming,id)=paired().await;
            assert_ne!(last.as_ref(),Some(&id));last=Some(id);
            out.write_all(&PACKET[..3]).await.unwrap();
            let read=channel.read_packet();tokio::pin!(read);
            tokio::select!{biased; _=&mut read=>panic!("incomplete packet"),()=tokio::task::yield_now()=>{}}
            incoming.write_all(OK).await.unwrap();
            tokio::task::yield_now().await;
            out.write_all(&PACKET[3..]).await.unwrap();
            assert_eq!(&read.await.unwrap().unwrap()[..],PACKET);
        }
    }).await.unwrap();
}

#[tokio::test]
async fn an_unchallenged_ok_does_not_confirm_login_or_start_in() {
    let (out, mut server) = duplex(8192);
    let (input, mut unused) = duplex(8192);
    let client = GatewayTransport::connect_paired(out, input);
    let respond = async {
        head(&mut server, "OUT", false).await;
        server.write_all(START).await.unwrap();
        assert_eq!(unused.read(&mut [0]).await.unwrap(), 0);
    };
    let (result, ()) = timeout(LIMIT, async { tokio::join!(client, respond) })
        .await
        .unwrap();
    let err = result.err().expect("unchallenged OK accepted");
    assert!(matches!(err.kind(), GwErrorKind::SignInUnconfirmed));
}

#[tokio::test]
async fn in_refusal_preserves_the_status_without_waiting_for_the_error_body() {
    for status in [401, 403, 503] {
        let (out, mut a) = duplex(8192);
        let (input, mut b) = duplex(8192);
        let client = GatewayTransport::connect_paired(out, input);
        let reject = async {
            let id = challenged(&mut a, "OUT").await;
            a.write_all(START).await.unwrap();
            assert_eq!(challenged(&mut b, "IN").await, id);
            let response =
                format!("HTTP/1.1 {status} ignored-fixture-text\r\nContent-Length: 12\r\n\r\n");
            b.write_all(response.as_bytes()).await.unwrap();
            // No body, no EOF until the client discards the rejected connection.
            assert_eq!(b.read(&mut [0]).await.unwrap(), 0);
        };
        let (result, ()) = timeout(LIMIT, async { tokio::join!(client, reject) })
            .await
            .unwrap();
        let err = result.err().expect("IN rejection accepted");
        assert!(matches!(err.kind(), GwErrorKind::HttpStatus(n) if *n==status));
        let fault = mstsgu::phase(err.kind(), &err.to_string());
        assert_eq!(
            fault,
            match status {
                401 => Fault::AuthRefused,
                403 => Fault::RouteDenied,
                _ => Fault::GatewayStep("IN", "HTTP", Some(503)),
            }
        );
    }
}

//! A completed TLS handshake is not yet a trusted desktop. A candidate has no I/O or login method.
use crate::{CONFIRM_SIZE, Error, NlaMode, negotiate_request};
use ironrdp_pdu::nego::SecurityProtocol;
use rustls::client::{
    Resumption, WebPkiServerVerifier,
    danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, RootCertStore,
    SignatureScheme, StreamOwned,
};
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr};
use std::{fmt::Write as _, net::TcpStream, sync::Arc, time::Duration};

/// A connected byte stream to the RDP endpoint. A gateway adapter must
/// implement timeouts on the logical channel, not on unrelated sessions.
pub trait Transport: Read + Write + Send {
    fn local_addr(&self) -> io::Result<SocketAddr>;
    fn set_read_timeout(&self, limit: Option<Duration>) -> io::Result<()>;
    fn set_write_timeout(&self, limit: Option<Duration>) -> io::Result<()>;
    fn shutdown(&self, how: Shutdown) -> io::Result<()>;
}

impl Transport for TcpStream {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        TcpStream::local_addr(self)
    }
    fn set_read_timeout(&self, limit: Option<Duration>) -> io::Result<()> {
        TcpStream::set_read_timeout(self, limit)
    }
    fn set_write_timeout(&self, limit: Option<Duration>) -> io::Result<()> {
        TcpStream::set_write_timeout(self, limit)
    }
    fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        TcpStream::shutdown(self, how)
    }
}

/// Ownership follows this channel from open through TLS to Desktop. Dropping
/// even an unclaimed worker result closes its logical stream.
pub struct Channel {
    stream: Box<dyn Transport>,
    closed: std::sync::Once,
}

impl Channel {
    pub fn new(stream: Box<dyn Transport>) -> Self {
        Self {
            stream,
            closed: std::sync::Once::new(),
        }
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.stream.local_addr()
    }

    pub(crate) fn set_read_timeout(&self, limit: Option<Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(limit)
    }

    pub(crate) fn set_write_timeout(&self, limit: Option<Duration>) -> io::Result<()> {
        self.stream.set_write_timeout(limit)
    }

    pub(crate) fn close(&self) {
        self.closed.call_once(|| {
            let _ = self.stream.shutdown(Shutdown::Both);
        });
    }
}

impl Read for Channel {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.read(buf)
    }
}

impl Write for Channel {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }
    fn write_vectored(&mut self, buffers: &[io::IoSlice<'_>]) -> io::Result<usize> {
        // TLS may send the final alert in the same vector as a previous
        // record. The default Write implementation sends only the first
        // nonempty slice; a failing handshake will not call us again.
        // Forward native vectored I/O, including its partial-write result.
        self.stream.write_vectored(buffers)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertIssue {
    Name,
    Expired,
    NotYetValid,
    Changed,
    Other,
}
impl CertIssue {
    pub fn classify(err: &rustls::Error) -> Self {
        use rustls::CertificateError as C;
        match err {
            rustls::Error::InvalidCertificate(
                C::NotValidForName | C::NotValidForNameContext { .. },
            ) => Self::Name,
            rustls::Error::InvalidCertificate(C::Expired | C::ExpiredContext { .. }) => {
                Self::Expired
            }
            rustls::Error::InvalidCertificate(C::NotValidYet | C::NotValidYetContext { .. }) => {
                Self::NotYetValid
            }
            rustls::Error::InvalidCertificate(C::ApplicationVerificationFailure) => Self::Changed,
            _ => Self::Other,
        }
    }
}
pub struct Candidate {
    mismatch: bool,
    socket: Trusted,
    fingerprint: String,
}
pub struct Trusted {
    pub(super) card_login: bool,
    /// Stops the separate KDC transport when the owner interrupts this socket.
    pub(super) cancelled: Arc<std::sync::atomic::AtomicBool>,
    pub(super) wire: StreamOwned<ClientConnection, Channel>,
    pub(super) confirm: [u8; CONFIRM_SIZE],
    pub(super) host: String,
    pub(super) public_key: Vec<u8>,
}
impl Trusted {
    /// Bind this login's cancellation scope to the separate KDC socket as well.
    pub fn with_cancellation(mut self, flag: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.cancelled = flag;
        self
    }
}
impl Candidate {
    pub fn name_mismatch(&self) -> bool {
        self.mismatch
    }
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }
    /// The decision must identify this exact handshake. No connection is reopened.
    pub fn approve(self, accepted: &str) -> Result<Trusted, Error> {
        if accepted != self.fingerprint {
            return Err(Error::InvalidPin);
        }
        Ok(self.socket)
    }
}
/// Shared leaf fingerprint representation for target and gateway checks.
pub fn fingerprint(der: &[u8]) -> String {
    let mut fp = String::from("SHA256:");
    for b in ring::digest::digest(&ring::digest::SHA256, der).as_ref() {
        write!(fp, "{b:02x}").expect("string write");
    }
    fp
}
#[derive(Debug)]
struct Identity {
    ip_warning: bool,
    mismatch: Arc<std::sync::atomic::AtomicBool>,
    known: Option<String>,
    provider: Arc<rustls::crypto::CryptoProvider>,
}
impl ServerCertVerifier for Identity {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if end.is_empty()
            || end.len() > 65536
            || chain.len() > 8
            || chain.iter().any(|d| d.len() > 65536)
        {
            return Err(CertificateError::BadEncoding.into());
        }
        if self
            .known
            .as_ref()
            .is_some_and(|pin| pin != &fingerprint(end.as_ref()))
        {
            return Err(CertificateError::ApplicationVerificationFailure.into());
        }
        // The issuer path checks validity, usages, signatures and SAN; it does not grant trust.
        // The AUTHORIZATION is the user's independent full-leaf pin. No OS trust is changed.
        let (anchor, rest) = chain.split_last().unwrap_or((end, &[]));
        let mut roots = RootCertStore::empty();
        roots
            .add(anchor.clone())
            .map_err(|_| CertificateError::BadEncoding)?;
        let v = WebPkiServerVerifier::builder_with_provider(roots.into(), self.provider.clone())
            .build()
            .map_err(|_| CertificateError::BadEncoding)?;
        match v.verify_server_cert(end, rest, name, ocsp, now) {
            Err(ref err)
                if self.ip_warning
                    && matches!(name, ServerName::IpAddress(_))
                    && CertIssue::classify(err) == CertIssue::Name =>
            {
                // WebPKI checked validity, signatures and usage before the subject-name check.
                // Only expose a Candidate: CredSSP still requires endpoint-bound fingerprint approval.
                self.mismatch
                    .store(true, std::sync::atomic::Ordering::Release);
                Ok(ServerCertVerified::assertion())
            }
            result => result,
        }
    }
    fn verify_tls12_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            m,
            c,
            d,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn verify_tls13_signature(
        &self,
        m: &[u8],
        c: &CertificateDer<'_>,
        d: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            m,
            c,
            d,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}
/// A live socket, privately dialed for `host`. Only HYBRID is accepted by the Windows preview.
pub fn inspect(socket: TcpStream, host: String, known: Option<String>) -> Result<Candidate, Error> {
    inspect_with_ip_warning(socket, host, known, false)
}
pub fn inspect_with_ip_warning(
    socket: TcpStream,
    host: String,
    known: Option<String>,
    ip_warning: bool,
) -> Result<Candidate, Error> {
    inspect_channel(Channel::new(Box::new(socket)), host, known, ip_warning)
}

pub fn inspect_channel(
    mut socket: Channel,
    host: String,
    known: Option<String>,
    ip_warning: bool,
) -> Result<Candidate, Error> {
    let (conn, confirm, mismatch) = negotiate_tls(&mut socket, &host, known, ip_warning, false)?;
    candidate(conn, socket, host, confirm, mismatch)
}

/// Separate one-shot transport. Never accept TLS-only, an IP exception, or
/// ordinary HYBRID without explicit Restricted Admin support.
pub fn inspect_card_channel(
    mut socket: Channel,
    host: String,
    known: Option<String>,
) -> Result<Candidate, Error> {
    let (conn, confirm, mismatch) = negotiate_tls(&mut socket, &host, known, false, true)?;
    if mismatch {
        return Err(Error::InvalidPin);
    }
    let mut result = candidate(conn, socket, host, confirm, false)?;
    result.socket.card_login = true;
    Ok(result)
}

fn negotiate_tls(
    socket: &mut Channel,
    host: &str,
    known: Option<String>,
    ip_warning: bool,
    card: bool,
) -> Result<(ClientConnection, [u8; CONFIRM_SIZE], bool), Error> {
    let mismatch = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let name = ServerName::try_from(host.to_owned()).map_err(|_| Error::InvalidPin)?;
    socket.set_read_timeout(Some(Duration::from_secs(8)))?;
    socket.set_write_timeout(Some(Duration::from_secs(8)))?;
    let advertised = SecurityProtocol::SSL | SecurityProtocol::HYBRID;
    let (mode, confirm) = if card {
        crate::negotiate_mode(socket, advertised, true)?
    } else {
        negotiate_request(socket, advertised)?
    };
    if mode != NlaMode::Hybrid {
        return Err(Error::NlaRequired);
    }
    let conn = handshake(socket, name, known, ip_warning, mismatch.clone())?;
    Ok((
        conn,
        confirm,
        mismatch.load(std::sync::atomic::Ordering::Acquire),
    ))
}

fn handshake(
    socket: &mut Channel,
    name: ServerName<'static>,
    known: Option<String>,
    ip_warning: bool,
    mismatch: Arc<std::sync::atomic::AtomicBool>,
) -> Result<ClientConnection, Error> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut cfg = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(Error::Tls)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Identity {
            known,
            provider,
            ip_warning,
            mismatch: mismatch.clone(),
        }))
        .with_no_client_auth();
    cfg.enable_early_data = false;
    cfg.resumption = Resumption::disabled();
    let mut conn = ClientConnection::new(Arc::new(cfg), name).map_err(Error::Tls)?;
    if let Err(error) = conn.complete_io(socket) {
        // A tunnel may implement scalar writes only. Give a remaining
        // alert one final bounded write, never restart the handshake and
        // never mask the original certificate/transport failure.
        if error.kind() == io::ErrorKind::InvalidData && conn.wants_write() {
            let _ = conn.write_tls(socket);
            let _ = socket.flush();
        }
        return Err(crate::tls::handshake_error(error));
    }
    if conn.is_handshaking() || conn.wants_write() {
        return Err(Error::InvalidFrame);
    }
    Ok(conn)
}

fn candidate(
    conn: ClientConnection,
    socket: Channel,
    host: String,
    confirm: [u8; CONFIRM_SIZE],
    mismatch: bool,
) -> Result<Candidate, Error> {
    let der = conn
        .peer_certificates()
        .and_then(|c| c.first())
        .ok_or(Error::InvalidPin)?;
    let fp = fingerprint(der.as_ref());
    let cert: picky_asn1_x509::Certificate =
        picky_asn1_der::from_bytes(der.as_ref()).map_err(|_| Error::InvalidPin)?;
    let picky_asn1_x509::PublicKey::Rsa(key) = cert
        .tbs_certificate
        .subject_public_key_info
        .subject_public_key
    else {
        return Err(Error::UnsupportedKey);
    };
    let public_key = picky_asn1_der::to_vec(&key.0).map_err(|_| Error::InvalidPin)?;
    Ok(Candidate {
        mismatch,
        fingerprint: fp,
        socket: Trusted {
            card_login: false,
            cancelled: Arc::default(),
            wire: StreamOwned::new(conn, socket),
            confirm,
            host,
            public_key,
        },
    })
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn gateway_channel_reaches_negotiation_and_closes_on_refusal() {
        struct Refusal(Arc<std::sync::Mutex<Vec<&'static str>>>);
        impl Transport for Refusal {
            fn local_addr(&self) -> io::Result<SocketAddr> {
                panic!("no login after refusal")
            }
            fn set_read_timeout(&self, limit: Option<Duration>) -> io::Result<()> {
                assert!(limit.is_some());
                Ok(())
            }
            fn set_write_timeout(&self, limit: Option<Duration>) -> io::Result<()> {
                assert!(limit.is_some());
                Ok(())
            }
            fn shutdown(&self, how: Shutdown) -> io::Result<()> {
                assert_eq!(how, Shutdown::Both);
                self.0.lock().unwrap().push("close");
                Ok(())
            }
        }
        impl Write for Refusal {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                assert!(buf.starts_with(&[3, 0]));
                self.0.lock().unwrap().push("request");
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl Read for Refusal {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                self.0.lock().unwrap().push("eof");
                Ok(0)
            }
        }
        let trace = Arc::default();
        let channel = Channel::new(Box::new(Refusal(Arc::clone(&trace))));
        assert!(matches!(
            inspect_channel(channel, "target.invalid".into(), None, false),
            Err(Error::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof
        ));
        assert_eq!(*trace.lock().unwrap(), ["request", "eof", "close"]);
    }
    #[test]
    fn pin_is_not_a_waiver_for_dns_validity_or_leaf_signature() {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()])
            .unwrap()
            .cert;
        let check = |bytes: CertificateDer<'static>, host: &str, at| {
            let identity = Identity {
                ip_warning: false,
                mismatch: Default::default(),
                known: Some(fingerprint(bytes.as_ref())),
                provider: Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
            };
            identity.verify_server_cert(
                &bytes,
                &[],
                &ServerName::try_from(host.to_owned()).unwrap(),
                &[],
                at,
            )
        };
        assert!(check(cert.der().clone(), "localhost", UnixTime::now()).is_ok());
        for name in ["wrong.invalid", "127.0.0.1"] {
            assert_eq!(
                CertIssue::classify(&check(cert.der().clone(), name, UnixTime::now()).unwrap_err()),
                CertIssue::Name
            );
        }
        assert_eq!(
            CertIssue::classify(
                &check(
                    cert.der().clone(),
                    "localhost",
                    UnixTime::since_unix_epoch(Duration::ZERO)
                )
                .unwrap_err()
            ),
            CertIssue::NotYetValid
        );
        assert!(
            check(
                cert.der().clone(),
                "localhost",
                UnixTime::since_unix_epoch(Duration::ZERO)
            )
            .is_err()
        );
        let mut bad = cert.der().to_vec();
        *bad.last_mut().unwrap() ^= 1;
        assert!(check(bad.into(), "localhost", UnixTime::now()).is_err());
    }
}

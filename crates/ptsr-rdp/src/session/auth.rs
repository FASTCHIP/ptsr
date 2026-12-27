mod kdc;
#[cfg(test)]
mod nla;
mod package;
mod spnego;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ironrdp_connector::sspi::credssp::{NStatusCode, TsRequest};
use ironrdp_connector::sspi::generator::NetworkRequest;
use ironrdp_connector::{
    ClientConnector, ClientConnectorState, Config, ConnectionOutcome, ConnectionResult,
    Credentials, DesktopSize, Sequence,
};
use ironrdp_core::WriteBuf;
use ironrdp_displaycontrol::client::DisplayControlClient;
use ironrdp_dvc::DrdynvcClient;
use ironrdp_pdu::gcc::{ConnectionType, KeyboardType};
use ironrdp_pdu::nego::SecurityProtocol;
use ironrdp_pdu::rdp::capability_sets::{MajorPlatformType, RailSupportLevel};
use ptsr_model::SecretText;
use ptsr_model::rdp::clipboard::files::FileLink;

use super::clipboard::Cliprdr;
#[cfg(test)]
use super::rdpdr::Drive;
use super::rdpdr::Rdpdr;
use super::wire::{MAX_RDP_PDU, ReadError, Wire};
use super::{Failure, TlsStream};
use crate::peer::Trusted;

const AUTH_TIMEOUT: Duration = Duration::from_secs(12);
const HANDSHAKE_POLL: Duration = Duration::from_millis(250);
const HANDSHAKE_WRITE: Duration = Duration::from_secs(1);
// Nonce-based binding starts at v5; pinned SSPI 0.24.0 advertises v6.
// Preview deliberately rejects unknown versions rather than assuming compatibility
// beyond the versions supported by the pinned implementation.
const MIN_CREDSSP_VERSION: u32 = 5;
const MAX_CREDSSP_VERSION: u32 = 6;
const MAX_CREDSSP_STEPS: usize = 16;
const MAX_ACTIVATION_STEPS: usize = 64;
const MAX_CREDENTIAL_BYTES: usize = 1024;
const ADVERTISED: SecurityProtocol = SecurityProtocol::SSL.union(SecurityProtocol::HYBRID);

/// Build capability, not a prediction of which package a login negotiated.
pub fn system_kerberos_available() -> bool {
    package::system_mode_available()
}

#[cfg(windows)]
pub use ironrdp_connector::sspi::credssp::windows_card::CardLogin;

pub(super) enum Method {
    Password(SecretText),
    #[cfg(windows)]
    WindowsCard(CardLogin),
}

pub(super) fn connect(
    tls: Trusted,
    username: &str,
    method: Method,
    resolution: ptsr_model::rdp::Resolution,
    (opts, files): (ptsr_model::rdp::Options, Option<FileLink>),
    device: Option<Rdpdr>,
    audio: Option<super::Audio>,
) -> Result<(Wire<TlsStream>, ConnectionResult, crate::Protocol), Failure> {
    let deadline = Instant::now() + AUTH_TIMEOUT;
    if username.is_empty()
        || username.len() > MAX_CREDENTIAL_BYTES
        || matches!(&method,Method::Password(secret) if tls.card_login || secret.expose().len() > MAX_CREDENTIAL_BYTES)
    {
        return Err(Failure::Provider);
    }
    let addr = tls.wire.sock.local_addr().map_err(|_| Failure::Transport)?;
    let mut connector =
        connector_with_files(addr, &tls.confirm, resolution, opts, device, audio, files)?;
    tls.wire
        .sock
        .set_read_timeout(Some(HANDSHAKE_POLL))
        .map_err(|_| Failure::Transport)?;
    tls.wire
        .sock
        .set_write_timeout(Some(HANDSHAKE_WRITE))
        .map_err(|_| Failure::Transport)?;
    let mut wire = Wire::new(tls.wire);
    let (mechanism, ready) = {
        let mut io = WireIo {
            wire: &mut wire,
            connector: &mut connector,
            username,
        };
        match method {
            Method::Password(secret) => authenticate(
                &mut io,
                &package::SspiFactory,
                AuthRequest {
                    mode: opts.nla,
                    host: &tls.host,
                    username,
                    secret,
                    key: tls.public_key,
                    deadline,
                    cancelled: &tls.cancelled,
                },
            )?,
            #[cfg(windows)]
            Method::WindowsCard(card) => authenticate_card(
                &mut io,
                tls.card_login,
                opts.nla,
                deadline,
                &tls.cancelled,
                |attempt| {
                    if !opts.nla.valid_for(&tls.host, username) {
                        return Err(Failure::Provider);
                    }
                    package::card_provider(attempt, &tls.host, username, tls.public_key, card)
                },
            )?,
        }
    };
    Ok((wire, ready, mechanism))
}

#[cfg(test)]
fn connector(
    addr: SocketAddr,
    confirm: &[u8],
    resolution: ptsr_model::rdp::Resolution,
    opts: ptsr_model::rdp::Options,
    device: Option<Rdpdr>,
    audio: Option<super::Audio>,
) -> Result<ClientConnector, Failure> {
    connector_with_files(addr, confirm, resolution, opts, device, audio, None)
}

fn connector_with_files(
    addr: SocketAddr,
    confirm: &[u8],
    resolution: ptsr_model::rdp::Resolution,
    opts: ptsr_model::rdp::Options,
    device: Option<Rdpdr>,
    audio: Option<super::Audio>,
    files: Option<FileLink>,
) -> Result<ClientConnector, Failure> {
    let mut connector = channel_connector(addr, resolution, opts, device, audio, files);
    let mut output = WriteBuf::new();
    // Synchronize the connector to the one real X.224 request and confirm
    // already exchanged by the gate. The generated bytes never hit the wire.
    connector
        .initiate_with_security_protocol(ADVERTISED, &mut output)
        .map_err(|_| Failure::Activation)?;
    output.clear();
    connector
        .step(confirm, None, &mut output)
        .map_err(|_| Failure::Activation)?;
    if !matches!(connector.state, ClientConnectorState::EnhancedSecurityUpgrade { selected_protocol } if selected_protocol == SecurityProtocol::HYBRID)
    {
        return Err(Failure::Credssp);
    }
    if opts.dual_monitor && !super::display::supported(confirm) {
        return Err(Failure::Display);
    }
    connector.mark_security_upgrade_as_done();
    if !connector.should_perform_credssp() {
        return Err(Failure::Credssp);
    }
    Ok(connector)
}

/// The single static channel carrying dynamic virtual channels.
///
/// Display Control lives inside DRDYNVC, so the server only offers it when the
/// client advertises DRDYNVC with that channel registered. Without this the
/// session still connects, but a resize request has nowhere to go.
pub(super) fn dynamic_channels() -> DrdynvcClient {
    DrdynvcClient::new()
        .with_dynamic_channel(DisplayControlClient::new(|_capabilities| Ok(Vec::new())))
}

/// Static channel set of the Connect Initial: DRDYNVC always, plus the channels
/// the caller actually enabled.
///
/// Each optional channel costs a GCC entry and a server-side channel.
/// Offer only what this login can use, including a real consumer for sound.
fn channel_connector(
    addr: SocketAddr,
    resolution: ptsr_model::rdp::Resolution,
    opts: ptsr_model::rdp::Options,
    device: Option<Rdpdr>,
    audio: Option<super::Audio>,
    files: Option<FileLink>,
) -> ClientConnector {
    let mut config = configuration(resolution, opts);
    let mut dynamic = dynamic_channels();
    let (capture, playback) = match audio {
        None => (None, None),
        Some(super::Audio::Input(source)) => (Some(source), None),
        Some(super::Audio::Playback(sink)) => (None, Some(sink)),
        Some(super::Audio::Duplex { source, sink }) => (Some(source), Some(sink)),
    };
    config.enable_audio_capture = capture.is_some();
    if let Some(source) = capture {
        dynamic.attach_dynamic_channel(super::audin::Audin::new(source));
    }
    config.enable_audio_playback = playback.is_some();
    let mut connector = ClientConnector::new(config, addr).with_static_channel(dynamic);
    if let Some(sink) = playback {
        connector = connector.with_static_channel(super::sound::Sound::new(sink));
    }
    if let Some(channel) = Cliprdr::for_session(opts.clipboard, files) {
        connector = connector.with_static_channel(channel);
    }
    if let Some(device) = device {
        connector = connector.with_static_channel(device);
    }
    connector
}

struct AuthRequest<'a> {
    mode: ptsr_model::rdp::Nla,
    host: &'a str,
    username: &'a str,
    secret: SecretText,
    key: Vec<u8>,
    deadline: Instant,
    cancelled: &'a AtomicBool,
}

/// The transport/activation boundary of one login attempt. Production uses the
/// live TLS `Wire` and RDP connector; tests use a socket-free scripted boundary
/// and never bypass the production decision flow above it.
trait SessionIo {
    type Activated;
    fn read_request(
        &mut self,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<TsRequest, Failure>;
    fn send_request(
        &mut self,
        request: &TsRequest,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<(), Failure>;
    fn exchange_kdc(
        &mut self,
        target: SocketAddr,
        request: &[u8],
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u8>, Failure>;
    fn activate(
        &mut self,
        mechanism: crate::Protocol,
        deadline: Instant,
    ) -> Result<Self::Activated, Failure>;
}

struct WireIo<'a> {
    wire: &'a mut Wire<TlsStream>,
    connector: &'a mut ClientConnector,
    username: &'a str,
}

fn stop_reason(cancelled: &AtomicBool, deadline: Instant) -> Result<(), Failure> {
    if cancelled.load(Ordering::Acquire) {
        Err(Failure::Cancelled)
    } else if Instant::now() >= deadline {
        Err(Failure::Timeout)
    } else {
        Ok(())
    }
}

impl SessionIo for WireIo<'_> {
    type Activated = ConnectionResult;

    fn read_request(
        &mut self,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<TsRequest, Failure> {
        stop_reason(cancelled, deadline)?;
        match self.wire.read_credssp(deadline) {
            Ok(()) => {
                let request =
                    TsRequest::from_buffer(&self.wire.bytes).map_err(|_| Failure::ServerRefused)?;
                self.wire.bytes.clear();
                Ok(request)
            }
            Err(ReadError::Invalid) => Err(Failure::ServerRefused),
            Err(ReadError::Io) => match stop_reason(cancelled, deadline) {
                Err(reason) => Err(reason),
                Ok(()) => Err(Failure::Transport),
            },
        }
    }

    fn send_request(
        &mut self,
        request: &TsRequest,
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<(), Failure> {
        stop_reason(cancelled, deadline)?;
        let len = request.buffer_len().map_err(|_| Failure::Credssp)?;
        let mut bytes = vec![0; usize::from(len)];
        request
            .encode_ts_request(bytes.as_mut_slice())
            .map_err(|_| Failure::Credssp)?;
        stop_reason(cancelled, deadline)?;
        if let Err(error) = self.wire.send(&bytes) {
            return match stop_reason(cancelled, deadline) {
                Err(reason) => Err(reason),
                Ok(()) => {
                    let _ = error;
                    Err(Failure::Transport)
                }
            };
        }
        stop_reason(cancelled, deadline)
    }

    fn exchange_kdc(
        &mut self,
        _target: SocketAddr,
        _request: &[u8],
        deadline: Instant,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u8>, Failure> {
        stop_reason(cancelled, deadline)?;
        // A system provider must own its own exchanges. No auxiliary socket.
        Err(Failure::ProviderUnavailable)
    }

    fn activate(
        &mut self,
        _mechanism: crate::Protocol,
        deadline: Instant,
    ) -> Result<ConnectionResult, Failure> {
        // Connector credentials never contain the password. NLA already delegated
        // it and Client Info must not send it again (nor set AUTOLOGON).
        self.connector.config.credentials = Credentials::UsernamePassword {
            username: self.username.to_owned(),
            password: String::new(),
        };
        self.connector.mark_credssp_as_done();
        activate(self.wire, self.connector, deadline)
    }
}

#[derive(Default)]
struct Evidence {
    offered: bool,
    selected: bool,
    binding_sent: bool,
    exchanges: usize,
    server_steps: usize,
}

impl Evidence {
    fn peer(&mut self, mode: ptsr_model::rdp::Nla, token: Option<&[u8]>) -> Result<(), Failure> {
        if mode.requires_kerberos() {
            if let Some(token) = token.filter(|t| !t.is_empty()) {
                spnego::response(token, !self.selected).ok_or(Failure::Unconfirmed)?;
                self.selected = true;
            } else if !self.selected {
                return Err(Failure::Unconfirmed);
            }
        }
        Ok(())
    }

    fn outgoing(
        &mut self,
        mode: ptsr_model::rdp::Nla,
        token: Option<&[u8]>,
    ) -> Result<(), Failure> {
        if !mode.requires_kerberos() {
            return Ok(());
        }
        if !self.offered {
            self.offered = token.is_some_and(spnego::offer);
            if !self.offered {
                return Err(Failure::Unconfirmed);
            }
        } else if let Some(token) = token.filter(|t| !t.is_empty()) {
            spnego::response(token, false).ok_or(Failure::Unconfirmed)?;
        }
        Ok(())
    }

    fn kdc_target(
        &mut self,
        mode: ptsr_model::rdp::Nla,
        request: &NetworkRequest,
    ) -> Result<SocketAddr, Failure> {
        let ptsr_model::rdp::Nla::KerberosOnly { kdc_port } = mode else {
            return Err(Failure::Unconfirmed);
        };
        let target = SocketAddr::from(([127, 0, 0, 1], kdc_port));
        let declared = request
            .data
            .len()
            .checked_sub(4)
            .and_then(|len| u32::try_from(len).ok());
        if !self.selected
            || self.exchanges >= 8
            || request.protocol != ironrdp_connector::sspi::NetworkProtocol::Tcp
            || request.url.as_str() != format!("tcp://{target}")
            || !(5..=kdc::LIMIT + 4).contains(&request.data.len())
            || declared
                != Some(u32::from_be_bytes(
                    request.data[..4].try_into().unwrap_or([0; 4]),
                ))
            || !matches!(request.data[4], 0x6a | 0x6c)
        {
            return Err(Failure::Unconfirmed);
        }
        Ok(target)
    }
}

fn exchange_request<I: SessionIo>(
    mode: ptsr_model::rdp::Nla,
    evidence: &mut Evidence,
    io: &mut I,
    request: NetworkRequest,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<Vec<u8>, Failure> {
    stop_reason(cancelled, deadline)?;
    let target = evidence.kdc_target(mode, &request)?;
    let reply = io.exchange_kdc(target, &request.data, deadline, cancelled)?;
    stop_reason(cancelled, deadline)?;
    evidence.exchanges += 1;
    Ok(reply)
}

/// A local package report permits the final send, not activation. Only a
/// successful send returns the session to the activation step.
struct FinalGate<'a> {
    attempt: package::Attempt,
    mode: ptsr_model::rdp::Nla,
    selected: bool,
    deadline: Instant,
    cancelled: &'a AtomicBool,
}

impl FinalGate<'_> {
    fn finish<T, A>(
        self,
        confirmed: Result<package::Confirmation, Failure>,
        send: impl FnOnce() -> Result<T, Failure>,
        activate: impl FnOnce(T, crate::Protocol) -> Result<A, Failure>,
    ) -> Result<(crate::Protocol, A), Failure> {
        use package::Confirmed;
        use ptsr_model::rdp::Nla;

        stop_reason(self.cancelled, self.deadline)?;
        let protocol = match (self.attempt.accept(confirmed?)?, self.mode) {
            (Confirmed::Ntlm, Nla::Ntlm) => crate::Protocol::Ntlm,
            (Confirmed::Kerberos, mode) if mode.requires_kerberos() && self.selected => {
                crate::Protocol::Kerberos
            }
            _ => return Err(Failure::Unconfirmed),
        };
        let session = send()?;
        stop_reason(self.cancelled, self.deadline)?;
        let ready = activate(session, protocol)?;
        stop_reason(self.cancelled, self.deadline)?;
        Ok((protocol, ready))
    }
}

/// One login attempt over the supplied provider factory and session boundary.
/// The completed provider context must report the package required by `mode`;
/// no configured or remembered label is accepted.
fn authenticate<I: SessionIo>(
    io: &mut I,
    factory: &dyn package::ProviderFactory,
    auth: AuthRequest<'_>,
) -> Result<(crate::Protocol, I::Activated), Failure> {
    let AuthRequest {
        mode,
        host,
        username,
        secret,
        key,
        deadline,
        cancelled,
    } = auth;
    stop_reason(cancelled, deadline)?;
    if mode == ptsr_model::rdp::Nla::ConfirmNtlm || !mode.valid_for(host, username) {
        return Err(Failure::Provider);
    }
    let attempt = package::Attempt::default();
    let provider = factory.open(attempt.clone(), mode, host, username, secret, key);
    finish_authentication(io, attempt, mode, provider, deadline, cancelled)
}

#[cfg(any(windows, test))]
fn authenticate_card<I: SessionIo>(
    io: &mut I,
    restricted: bool,
    mode: ptsr_model::rdp::Nla,
    deadline: Instant,
    cancelled: &AtomicBool,
    open: impl FnOnce(package::Attempt) -> Result<Box<dyn package::Provider>, Failure>,
) -> Result<(crate::Protocol, I::Activated), Failure> {
    stop_reason(cancelled, deadline)?;
    if !restricted || mode != ptsr_model::rdp::Nla::SystemKerberosOnly {
        return Err(Failure::Unconfirmed);
    }
    let attempt = package::Attempt::default();
    let provider = open(attempt.clone());
    finish_authentication(io, attempt, mode, provider, deadline, cancelled)
}

fn finish_authentication<I: SessionIo>(
    io: &mut I,
    attempt: package::Attempt,
    mode: ptsr_model::rdp::Nla,
    provider: Result<Box<dyn package::Provider>, Failure>,
    deadline: Instant,
    cancelled: &AtomicBool,
) -> Result<(crate::Protocol, I::Activated), Failure> {
    stop_reason(cancelled, deadline)?;
    let mut provider = provider?;
    let mut evidence = Evidence::default();
    let mut versions = CredsspVersionPolicy::default();
    // The local initial request advertises our version, not the peer's.
    versions.process(TsRequest::default().version, false, || ())?;
    // Native acquisition can block independently of the RDP socket. Drop the
    // prepared provider without starting negotiation if ownership expired.
    stop_reason(cancelled, deadline)?;
    let prepared = provider.prepare();
    stop_reason(cancelled, deadline)?;
    prepared?;
    let mut step = {
        let mut exchange = |request: NetworkRequest| {
            exchange_request(mode, &mut evidence, io, request, deadline, cancelled)
        };
        let initial = provider.initial(&mut exchange);
        stop_reason(cancelled, deadline)?;
        initial?
    };
    for _ in 0..MAX_CREDSSP_STEPS {
        let package::ProviderStep::Message {
            request,
            final_message,
        } = step;
        evidence.outgoing(mode, request.nego_tokens.as_deref())?;
        if final_message {
            if !evidence.binding_sent
                || evidence.server_steps == 0
                || request.auth_info.as_ref().is_none_or(Vec::is_empty)
            {
                return Err(Failure::Unconfirmed);
            }
            return FinalGate {
                attempt,
                mode,
                selected: evidence.selected,
                deadline,
                cancelled,
            }
            .finish(
                provider.confirm(),
                move || {
                    io.send_request(&request, deadline, cancelled)?;
                    Ok(io)
                },
                |io, protocol| io.activate(protocol, deadline),
            );
        }
        if request.auth_info.is_some() {
            return Err(Failure::Unconfirmed);
        }
        evidence.binding_sent |= request
            .pub_key_auth
            .as_ref()
            .is_some_and(|value| !value.is_empty());
        io.send_request(&request, deadline, cancelled)?;
        stop_reason(cancelled, deadline)?;
        let server = io.read_request(deadline, cancelled)?;
        stop_reason(cancelled, deadline)?;
        if server
            .error_code
            .is_some_and(|code| code.0 != NStatusCode::SUCCESS.0)
        {
            return Err(Failure::ServerRefused);
        }
        versions.process(server.version, true, || ())?;
        evidence.peer(mode, server.nego_tokens.as_deref())?;
        evidence.server_steps += 1;
        step = {
            let mut exchange = |request: NetworkRequest| {
                exchange_request(mode, &mut evidence, io, request, deadline, cancelled)
            };
            stop_reason(cancelled, deadline)?;
            let reply = provider.server(server, &mut exchange);
            stop_reason(cancelled, deadline)?;
            reply?
        };
    }
    Err(Failure::Unconfirmed)
}

#[derive(Default)]
struct CredsspVersionPolicy {
    server_version: Option<u32>,
}

impl CredsspVersionPolicy {
    fn process<T>(
        &mut self,
        version: u32,
        from_server: bool,
        process: impl FnOnce() -> T,
    ) -> Result<T, Failure> {
        if !(MIN_CREDSSP_VERSION..=MAX_CREDSSP_VERSION).contains(&version)
            || (from_server && self.server_version.is_some_and(|first| version != first))
        {
            return Err(Failure::Credssp);
        }
        if from_server {
            self.server_version = Some(version);
        }
        Ok(process())
    }
}

fn activate(
    wire: &mut Wire<TlsStream>,
    connector: &mut ClientConnector,
    deadline: Instant,
) -> Result<ConnectionResult, Failure> {
    let mut output = WriteBuf::new();
    for _ in 0..MAX_ACTIVATION_STEPS {
        if Instant::now() >= deadline {
            return Err(Failure::Activation);
        }
        if connector.next_pdu_hint().is_some() {
            wire.read_activation(deadline)
                .map_err(|_| Failure::Activation)?;
            // A server may send the first bytes of a static channel (Clipboard
            // Capabilities, Monitor Ready) right after the channel join, i.e. before
            // the connection sequence is finalized. The connector decodes activation
            // PDUs only and would drop such a frame, so keep it for the desktop loop
            // instead of feeding it here.
            let channels: Vec<u16> = connector.static_channels.channel_ids().collect();
            if wire.carries_static_channel_frame(&channels) {
                wire.stash();
                continue;
            }
        }
        output.clear();
        let received_at = (!wire.bytes.is_empty()).then(|| wire.received_at());
        connector
            .step(&wire.bytes, received_at, &mut output)
            .map_err(|_| Failure::Activation)?;
        wire.bytes.clear();
        if matches!(
            connector.state,
            ClientConnectorState::MultitransportPending { .. }
        ) {
            return Err(Failure::Activation);
        }
        if Instant::now() >= deadline || output.filled().len() > MAX_RDP_PDU {
            return Err(Failure::Activation);
        }
        wire.send(output.filled()).map_err(|_| Failure::Transport)?;
        match connector.state.take_outcome() {
            Some(ConnectionOutcome::Connected(result)) => return Ok(result),
            Some(ConnectionOutcome::Redirected(_)) => return Err(Failure::Activation),
            None => (),
        }
    }
    Err(Failure::Activation)
}

fn configuration(
    resolution: ptsr_model::rdp::Resolution,
    opts: ptsr_model::rdp::Options,
) -> Config {
    use ironrdp_pdu::rdp::client_info::PerformanceFlags as F;
    use ptsr_model::rdp::{Depth, LinkProfile};
    let opts = opts.effective();
    let mut effects = F::empty();
    for (flag, on) in [
        (F::DISABLE_WALLPAPER, !opts.wallpaper),
        (F::DISABLE_FULLWINDOWDRAG, !opts.dragging),
        (F::DISABLE_MENUANIMATIONS, !opts.animations),
        (F::DISABLE_THEMING, !opts.styles),
        (F::ENABLE_FONT_SMOOTHING, opts.smoothing),
        (F::ENABLE_DESKTOP_COMPOSITION, opts.composition),
    ] {
        effects.set(flag, on);
    }
    let depth = match opts.depth {
        Depth::Auto => None,
        Depth::Bpp16 => Some(16),
        Depth::Bpp24 => Some(24),
        Depth::Bpp32 => Some(32),
    };
    use ironrdp_pdu::gcc::{ClientMonitorData, Monitor, MonitorFlags};
    let (width, height) = resolution.size();
    // GCC edges are inclusive. Never enumerate the host's displays.
    let monitors = vec![Monitor {
        left: 0,
        top: 0,
        right: i32::from(width) - 1,
        bottom: i32::from(height) - 1,
        flags: MonitorFlags::PRIMARY,
    }];
    let mut config = Config {
        desktop_size: DesktopSize { width, height },
        // The connector gates this block on EXTENDED_CLIENT_DATA_SUPPORTED.
        monitor_layout: Some(ClientMonitorData { monitors }),
        desktop_scale_factor: 0,
        desktop_physical_size: None,
        desktop_orientation: None,
        device_scale_factor: None,
        monitor_extended_layout: None,
        relative_mouse_input: false,
        enable_tls: true,
        enable_credssp: true,
        enable_standard_rdp_security: false,
        credentials: Credentials::UsernamePassword {
            username: String::new(),
            password: String::new(),
        },
        domain: None,
        client_build: 0,
        client_name: "PTSR".into(),
        keyboard_type: KeyboardType::IBM_ENHANCED,
        keyboard_subtype: 0,
        keyboard_functional_keys_count: 12,
        keyboard_layout: 0,
        connection_type: match opts.link {
            LinkProfile::Low => ConnectionType::BroadbandLow,
            LinkProfile::Manual | LinkProfile::Lan => ConnectionType::Lan,
        },
        ime_file_name: String::new(),
        bitmap: depth.map(|color_depth| ironrdp_connector::BitmapConfig {
            color_depth,
            lossy_compression: false,
            codecs: Default::default(),
        }),
        dig_product_id: String::new(),
        client_dir: String::new(),
        alternate_shell: String::new(),
        work_dir: String::new(),
        remote_application_mode: false,
        rail_support_level: RailSupportLevel::empty(),
        platform: if cfg!(windows) {
            MajorPlatformType::WINDOWS
        } else {
            MajorPlatformType::UNIX
        },
        hardware_id: None,
        request_data: None,
        autologon: false,
        enable_audio_playback: false,
        enable_audio_capture: false,
        performance_flags: effects,
        license_cache: None,
        timezone_info: Default::default(),
        compression_type: None,
        enable_server_pointer: false,
        pointer_software_rendering: false,
        multitransport_flags: None,
        support_dyn_vc_gfx_protocol: false,
    };
    if opts.dual_monitor {
        super::display::configure(&mut config, resolution.layout());
    }
    config
}

#[cfg(test)]
mod p7_display;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_effects_and_depth_are_passed_to_connector() {
        use ironrdp_pdu::rdp::client_info::PerformanceFlags as F;
        use ptsr_model::rdp::{Depth, Options};
        for (depth, bpp) in [
            (Depth::Auto, None),
            (Depth::Bpp16, Some(16)),
            (Depth::Bpp24, Some(24)),
            (Depth::Bpp32, Some(32)),
        ] {
            let c = configuration(
                Default::default(),
                Options {
                    depth,
                    wallpaper: false,
                    dragging: true,
                    animations: true,
                    styles: false,
                    smoothing: false,
                    composition: true,
                    ..Default::default()
                },
            );
            assert_eq!(c.bitmap.map(|b| b.color_depth), bpp);
            assert_eq!(
                c.performance_flags,
                F::DISABLE_WALLPAPER | F::DISABLE_THEMING | F::ENABLE_DESKTOP_COMPOSITION
            );
        }
    }
    #[test]
    fn all_profile_sizes_reach_the_wire_configuration() {
        for r in ptsr_model::rdp::Resolution::ALL {
            let c = configuration(r, Default::default());
            assert_eq!((c.desktop_size.width, c.desktop_size.height), r.size());
            let (width, height) = r.size();
            let layout = c.monitor_layout.expect("missing GCC client monitor data");
            assert_eq!(layout.monitors.len(), 1);
            let primary = &layout.monitors[0];
            assert_eq!(primary.flags, ironrdp_pdu::gcc::MonitorFlags::PRIMARY);
            assert_eq!((primary.left, primary.top), (0, 0));
            assert_eq!(primary.right, i32::from(width) - 1);
            assert_eq!(primary.bottom, i32::from(height) - 1);
            assert!(c.enable_credssp && !c.enable_standard_rdp_security);
        }
    }
    #[test]
    fn dual_monitor_is_a_fixed_pair_with_one_primary() {
        use ptsr_model::rdp::{Frame, Options, Resolution};
        for r in Resolution::ALL {
            let c = configuration(
                r,
                Options {
                    dual_monitor: true,
                    ..Options::default()
                },
            );
            assert_eq!((c.desktop_size.width, c.desktop_size.height), (2048, 768));
            assert!(Frame::valid_size(
                c.desktop_size.width,
                c.desktop_size.height
            ));
            let layout = c.monitor_layout.unwrap();
            let [left, right] = layout.monitors.as_slice() else {
                panic!("expected a pair")
            };
            assert_eq!(left.flags, ironrdp_pdu::gcc::MonitorFlags::PRIMARY);
            assert!(right.flags.is_empty());
            assert_eq!(
                (left.left, left.top, left.right, left.bottom),
                (0, 0, 1023, 767)
            );
            assert_eq!(
                (right.left, right.top, right.right, right.bottom),
                (1024, 0, 2047, 767)
            );
        }
    }
    #[test]
    fn default_session_requests_no_audio_or_extra_monitors() {
        let c = configuration(Default::default(), Default::default());
        assert!(c.enable_credssp && c.enable_tls);
        assert!(!c.enable_standard_rdp_security && !c.autologon);
        assert!(!c.enable_audio_playback && !c.enable_audio_capture);
        assert_eq!(c.monitor_layout.unwrap().monitors.len(), 1);
        assert!(c.monitor_extended_layout.is_none());
        assert!(c.desktop_physical_size.is_none());
        assert!(!c.remote_application_mode);
        assert_eq!(
            c.platform,
            if cfg!(windows) {
                MajorPlatformType::WINDOWS
            } else {
                MajorPlatformType::UNIX
            }
        );
    }
    #[test]
    fn credssp_version_policy_does_not_process_out_of_range_versions() {
        for from_server in [false, true] {
            for version in [0, 1, 2, 3, 4, 7, u32::MAX] {
                assert_eq!(
                    CredsspVersionPolicy::default()
                        .process::<()>(version, from_server, || { panic!("must not process") }),
                    Err(Failure::Credssp)
                );
            }
        }
    }

    #[test]
    fn credssp_version_policy_gates_processing_after_first_server_request() {
        for first in [5, 6] {
            let mut versions = CredsspVersionPolicy::default();
            assert_eq!(versions.process(6, false, || 6), Ok(6));
            assert_eq!(versions.process(first, true, || first), Ok(first));
            assert_eq!(versions.process(first, true, || first), Ok(first));
            for other in [4, if first == 5 { 6 } else { 5 }, 7] {
                assert_eq!(
                    versions.process::<()>(other, true, || panic!("must not process")),
                    Err(Failure::Credssp)
                );
            }
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn urbdrc_shared_receiver() {
        use super::super::{PcmSource, SourceState, audin::Audin};
        use ironrdp_svc::SvcProcessor;

        struct Silent;
        impl PcmSource for Silent {
            fn poll(&mut self, _: &mut [i16]) -> SourceState {
                panic!("no audio during registration")
            }
        }
        let mut dynamic = dynamic_channels();
        dynamic.attach_dynamic_channel(Audin::new(Box::new(Silent)));
        let denied = dynamic.process(b"\x10\x07URBDRC\0").unwrap();
        let denied = denied.last().unwrap().encode_unframed_pdu().unwrap();
        assert_eq!(denied, [16, 7, 1, 0, 0, 192]);
        let mut static_channels = ironrdp_svc::StaticChannelSet::new();
        static_channels.insert(dynamic);
        let key = static_channels.keys().next().unwrap();
        static_channels.attach_channel_id_by_key(key, 1004);
        let mut stage = super::super::ActiveStageBuilder {
            static_channels,
            user_channel_id: 1001,
            io_channel_id: 1003,
            message_channel_id: None,
            share_id: 1,
            compression_type: None,
            enable_server_pointer: false,
            pointer_software_rendering: false,
        }
        .build();
        let (usb, control) = super::super::urbdrc::tests::inert_grant();
        let dynamic = stage.get_svc_processor_mut::<DrdynvcClient>().unwrap();
        usb.attach(dynamic).unwrap();
        assert!(dynamic.has_registered_dvc::<DisplayControlClient>());
        assert!(dynamic.has_registered_dvc::<Audin>());
        let reply = dynamic.process(b"\x10\x07URBDRC\0").unwrap();
        let create = reply.last().unwrap().encode_unframed_pdu().unwrap();
        assert_eq!(create, [16, 7, 0, 0, 0, 0]);
        let rim = [48, 7, 0, 0, 0, 0, 27, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0];
        assert!(dynamic.process(&rim).unwrap().is_empty());
        let mut sent = Vec::new();
        let mut capture = |bytes: &[u8]| {
            sent.push(bytes.to_vec());
            Ok(())
        };
        assert!(!usb.pump(&mut stage, &mut capture).unwrap());
        let dynamic = stage.get_svc_processor_mut::<DrdynvcClient>().unwrap();
        let version = [
            48, 7, 2, 0, 0, 64, 0, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert!(dynamic.process(&version).unwrap().is_empty());
        control.disconnect();
        assert!(usb.pump(&mut stage, &mut capture).unwrap());
        assert_eq!(sent.len(), 2);
        let expected = [48, 7, 0, 0, 0, 0, 27, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0];
        assert!(sent[0].ends_with(&expected));
        assert!(sent[1].ends_with(&[64, 7]));
        let dynamic = stage.get_svc_processor_mut::<DrdynvcClient>().unwrap();
        assert!(dynamic.has_registered_dvc::<DisplayControlClient>());
        assert!(dynamic.has_registered_dvc::<Audin>());
        let rejected = dynamic.process(b"\x10\x08URBDRC\0").unwrap();
        assert_eq!(
            rejected[0].encode_unframed_pdu().unwrap(),
            [16, 8, 1, 0, 0, 192]
        );
    }

    #[test]
    fn display_control_dynamic_channel_is_advertised_for_resize() {
        let dynamic = dynamic_channels();
        assert!(
            dynamic.has_registered_dvc::<DisplayControlClient>(),
            "Display Control must ride inside DRDYNVC, otherwise a resize has no channel"
        );
        // The channel itself must reach the GCC Client Network Data block, which is
        // built from the connector's static channel set.
        let mut confirm = [3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 2, 0, 0, 0];
        confirm[15] = 2;
        let addr = SocketAddr::from(([127, 0, 0, 1], 1234));
        let client = connector(
            addr,
            &confirm,
            Default::default(),
            Default::default(),
            None,
            None,
        )
        .unwrap();
        assert!(
            client
                .static_channels
                .get_by_channel_name(&DrdynvcClient::NAME)
                .is_some(),
            "drdynvc must be advertised to the server"
        );
        assert_eq!(
            client.static_channels.len(),
            1,
            "no unrelated channels are advertised"
        );
    }

    #[test]
    fn file_clip_registration_requires_live_opt_in() {
        use ptsr_model::rdp::clipboard::files::{FilePolicy, file_pair};
        let registered = |link| {
            let client = channel_connector(
                SocketAddr::from(([0; 4], 0)),
                Default::default(),
                Default::default(),
                None,
                None,
                link,
            );
            channel_entry(&client, &super::super::clipboard::CHANNEL_NAME).is_some()
        };
        assert!(!registered(None));
        let policy = FilePolicy {
            send: false,
            receive: true,
        };
        let (_panel, link) = file_pair(policy).unwrap();
        assert!(registered(Some(link)));
        let (panel, link) = file_pair(policy).unwrap();
        drop(panel);
        assert!(!registered(Some(link)));
    }

    #[test]
    fn clipboard_channel_is_advertised_only_when_a_direction_is_enabled() {
        let mut confirm = [3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 2, 0, 0, 0];
        confirm[15] = 2;
        let addr = SocketAddr::from(([127, 0, 0, 1], 1234));
        let directory = super::super::clipboard::CHANNEL_NAME;

        let off = connector(
            addr,
            &confirm,
            Default::default(),
            Default::default(),
            None,
            None,
        )
        .unwrap();
        assert!(
            off.static_channels
                .get_by_channel_name(&directory)
                .is_none()
        );
        assert_eq!(off.static_channels.len(), 1);

        for policy in [
            ptsr_model::rdp::clipboard::Policy {
                to_remote: true,
                to_local: false,
            },
            ptsr_model::rdp::clipboard::Policy {
                to_remote: false,
                to_local: true,
            },
            ptsr_model::rdp::clipboard::Policy {
                to_remote: true,
                to_local: true,
            },
        ] {
            let options = ptsr_model::rdp::Options {
                clipboard: policy,
                ..Default::default()
            };
            let client =
                connector(addr, &confirm, Default::default(), options, None, None).unwrap();
            assert!(
                client
                    .static_channels
                    .get_by_channel_name(&directory)
                    .is_some(),
                "a direction is enabled, so cliprdr must be advertised"
            );
            assert_eq!(client.static_channels.len(), 2);
        }
    }

    #[test]
    fn only_hybrid_confirm_enters_credssp_and_connector_has_no_password() {
        let mut confirm = [3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 2, 0, 0, 0];
        let addr = SocketAddr::from(([127, 0, 0, 1], 1234));
        let client = connector(
            addr,
            &confirm,
            Default::default(),
            Default::default(),
            None,
            None,
        )
        .unwrap();
        assert!(client.should_perform_credssp());
        assert!(!client.config.autologon);
        assert!(
            matches!(client.config.credentials, Credentials::UsernamePassword { password, .. } if password.is_empty())
        );
        for selection in [0, 1, 3, 8] {
            confirm[15] = selection;
            assert!(
                connector(
                    addr,
                    &confirm,
                    Default::default(),
                    Default::default(),
                    None,
                    None
                )
                .is_err()
            );
        }
    }

    /// The 12-byte GCC channel definition the connector will place into Client
    /// Network Data for the given channel, or `None` when it is not advertised.
    fn channel_entry(
        client: &ClientConnector,
        name: &ironrdp_pdu::gcc::ChannelName,
    ) -> Option<Vec<u8>> {
        use ironrdp_svc::make_channel_definition;
        let (_, channel) = client.static_channels.get_by_channel_name(name)?;
        let def = make_channel_definition(channel);
        Some(ironrdp_core::encode_vec(&def).expect("channel definition encodes"))
    }

    fn channel_set(opts: ptsr_model::rdp::Options, drive: Option<Drive>) -> ClientConnector {
        let addr = SocketAddr::from(([127, 0, 0, 1], 3389));
        let device = drive.map(Rdpdr::new);
        channel_connector(addr, Default::default(), opts, device, None, None)
    }

    #[test]
    fn pcm_offer_requires_a_sink_and_never_enables_capture() {
        struct Reject;
        impl super::super::PcmSink for Reject {
            fn consume(&mut self, _: super::super::PcmBlock<'_>) -> bool {
                false
            }
        }
        let name = ironrdp_pdu::gcc::ChannelName::new(*b"rdpsnd\0\0");
        let off = channel_set(Default::default(), None);
        assert!(!off.config.enable_audio_playback && channel_entry(&off, &name).is_none());
        let addr = SocketAddr::from(([127, 0, 0, 1], 3389));
        let on = channel_connector(
            addr,
            Default::default(),
            Default::default(),
            None,
            Some(super::super::Audio::Playback(Box::new(Reject))),
            None,
        );
        assert!(on.config.enable_audio_playback && !on.config.enable_audio_capture);
        assert!(channel_entry(&on, &name).is_some());
    }

    #[test]
    fn pcm_capture_only_and_duplex_have_distinct_playback_offers() {
        use super::super::{Audio, PcmBlock, PcmSink, PcmSource, SourceState};
        struct Silent;
        impl PcmSource for Silent {
            fn poll(&mut self, _: &mut [i16]) -> SourceState {
                panic!("negotiation must not poll the source")
            }
        }
        impl PcmSink for Silent {
            fn consume(&mut self, _: PcmBlock<'_>) -> bool {
                panic!("negotiation must not feed the sink")
            }
        }
        let name = ironrdp_pdu::gcc::ChannelName::new(*b"rdpsnd\0\0");
        let addr = SocketAddr::from(([127, 0, 0, 1], 3389));
        for (audio, playback) in [
            (Audio::Input(Box::new(Silent)), false),
            (
                Audio::Duplex {
                    source: Box::new(Silent),
                    sink: Box::new(Silent),
                },
                true,
            ),
        ] {
            let client = channel_connector(
                addr,
                Default::default(),
                Default::default(),
                None,
                Some(audio),
                None,
            );
            assert!(client.config.enable_audio_capture);
            assert_eq!(client.config.enable_audio_playback, playback);
            assert_eq!(channel_entry(&client, &name).is_some(), playback);
        }
    }

    fn share_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("ptsr-auth-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&root).expect("share root");
        root
    }

    #[test]
    fn a_shared_directory_is_offered_as_the_rdpdr_channel() {
        let drive = Drive::new(share_root("share"), "P:").expect("drive");
        let client = channel_set(Default::default(), Some(drive));
        let entry = channel_entry(&client, &super::super::rdpdr::CHANNEL_NAME)
            .expect("a chosen folder must reach the GCC Client Network Data");
        assert_eq!(
            &entry[..8],
            b"rdpdr\0\0\0",
            "channel name is the 8-byte padded RDPDR one"
        );
        let options = u32::from_le_bytes(entry[8..12].try_into().unwrap());
        assert_ne!(
            options & 0x8000_0000,
            0,
            "CHANNEL_OPTION_INITIALIZED must be set, got {options:#x}"
        );
        // The clipboard is off by default: an unused channel is not offered at all.
        assert!(
            channel_entry(
                &client,
                &ironrdp_pdu::gcc::ChannelName::from_utf8("cliprdr").unwrap()
            )
            .is_none(),
            "the clipboard channel must not be advertised while its policy is off"
        );
    }

    #[test]
    fn without_a_shared_directory_no_rdpdr_channel_is_offered() {
        let sharing = ptsr_model::rdp::Options {
            clipboard: ptsr_model::rdp::clipboard::Policy {
                to_remote: true,
                to_local: false,
            },
            ..Default::default()
        };
        let client = channel_set(sharing, None);
        assert!(
            channel_entry(&client, &super::super::rdpdr::CHANNEL_NAME).is_none(),
            "a session without a chosen folder must not advertise drive redirection"
        );
        // The negative control means something only when the same lookup finds a
        // channel that is enabled.
        let clip = channel_entry(
            &client,
            &ironrdp_pdu::gcc::ChannelName::from_utf8("cliprdr").unwrap(),
        )
        .expect("clipboard is enabled in this case");
        assert_eq!(
            &clip[..8],
            b"cliprdr\0",
            "cliprdr channel name is padded to eight bytes"
        );
    }

    #[test]
    fn a_shared_directory_is_refused_unless_it_is_an_existing_folder() {
        let missing =
            std::env::temp_dir().join(format!("ptsr-auth-missing-{}", std::process::id()));
        assert!(
            Drive::new(&missing, "P:").is_err(),
            "a missing root must not become a share"
        );
        let root = share_root("name");
        assert!(
            Drive::new(&root, "p:").is_err(),
            "lowercase drive name must be refused"
        );
        assert!(
            Drive::new(&root, "PP").is_err(),
            "the volume name is one letter and a colon"
        );
        assert!(Drive::new(&root, "P:").is_ok());
    }

    #[test]
    fn team11_switching_layouts_tiles_full_screen() {
        use ironrdp_pdu::gcc::MonitorFlags;
        use ptsr_model::rdp::{Options, Resolution};

        for r in Resolution::ALL {
            let mut dual_size = None;

            for dual in [true, false, true] {
                let c = configuration(
                    r,
                    Options {
                        dual_monitor: dual,
                        ..Options::default()
                    },
                );
                let size = (c.desktop_size.width, c.desktop_size.height);

                if dual {
                    assert_eq!(*dual_size.get_or_insert(size), size);
                } else {
                    assert_eq!(size, r.size());
                }

                let layout = c.monitor_layout.as_ref().expect("missing GCC layout");

                let mut monitors: Vec<_> = layout.monitors.iter().collect();
                assert_eq!(monitors.len(), if dual { 2 } else { 1 });
                assert_eq!(
                    monitors
                        .iter()
                        .filter(|m| m.flags.contains(MonitorFlags::PRIMARY))
                        .count(),
                    1
                );

                monitors.sort_by_key(|m| m.left);
                let mut next_x = 0_i64;
                for m in monitors {
                    assert_eq!(i64::from(m.left), next_x);
                    assert!(m.right >= m.left);
                    assert_eq!(m.top, 0);
                    assert_eq!(i64::from(m.bottom) + 1, i64::from(size.1));
                    next_x = i64::from(m.right) + 1;
                }
                assert_eq!(next_x, i64::from(size.0));
            }
        }
    }
}

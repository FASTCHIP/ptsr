//! An owned RDP desktop on the already-approved TLS socket.
mod audin;
mod auth;
#[cfg(windows)]
mod card;
#[cfg(all(windows, target_arch = "x86_64"))]
pub mod ordinary;
#[cfg(windows)]
pub use auth::CardLogin;
#[cfg(windows)]
pub use card::inserted_readers;
mod devices;
#[cfg(any(windows, target_os = "linux"))]
pub mod urbdrc;
pub use auth::system_kerberos_available;
pub mod clipboard;
mod desktop;
pub use desktop::Desktop;
#[cfg(test)]
use desktop::after_inbound;
mod display;
mod input;
mod printer;
pub use printer::PrintSink;
pub mod peripheral;
pub mod rdpdr;
mod reader;
pub use reader::ReaderSource;
mod resize;
mod sound;
pub mod system_audio;
mod wire;

pub use audin::{PcmSource, SourceState};
pub use sound::{PcmBlock, PcmSink};

/// The selected audio endpoints for one login. None leaves both off.
pub enum Audio {
    Playback(Box<dyn PcmSink>),
    Input(Box<dyn PcmSource>),
    Duplex {
        source: Box<dyn PcmSource>,
        sink: Box<dyn PcmSink>,
    },
}

use std::fmt;
use std::time::{Duration, Instant};

use ironrdp_connector::Sequence;
use ironrdp_connector::connection_activation::{
    ConnectionActivationFactory, ConnectionActivationState,
};
use ironrdp_core::WriteBuf;
use ironrdp_graphics::image_processing::PixelFormat;
use ironrdp_pdu::Action;
use ironrdp_pdu::rdp::capability_sets::InputFlags;
use ironrdp_session::{ActiveStage, ActiveStageBuilder, ActiveStageOutput, image::DecodedImage};
use ironrdp_svc::{SvcMessage, SvcProcessorMessages};
use ptsr_model::SecretText;
use ptsr_model::rdp::display::Layout;
use ptsr_model::rdp::{Frame, Input, LayoutSelection, Screen};
use rustls::{ClientConnection, StreamOwned};

pub use clipboard::Cliprdr;
pub use display::{DisplayEvent, LayoutRequest};
pub use rdpdr::Rdpdr;
pub use resize::{Resize, ResizeError};

use crate::peer::Trusted;
use wire::{ACTIVE_POLL, Poll, ReadError, Wire};

type TlsStream = StreamOwned<ClientConnection, crate::peer::Channel>;
const ACTIVE_WRITE: Duration = Duration::from_millis(250);
const REACTIVATION_TIMEOUT: Duration = Duration::from_secs(10);
const REACTIVATION_STEPS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    /// The provider refused the authentication tokens or credentials.
    Credssp,
    /// The provider or target configuration could not be created.
    Provider,
    /// The provider/domain/KDC could not be reached or answered with a transport error.
    ProviderUnavailable,
    /// The server returned an explicit CredSSP error or an invalid server message.
    ServerRefused,
    /// The authentication deadline expired.
    Timeout,
    /// The login was cancelled by its owner.
    Cancelled,
    /// SSPI did not actually confirm the package required by the chosen mode.
    Unconfirmed,
    Activation,
    Display,
    Graphics,
    Input,
    Transport,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Credssp => "RDP authentication failed",
            Self::Provider => "RDP authentication provider could not be started",
            Self::ProviderUnavailable => "RDP authentication provider or domain is unavailable",
            Self::ServerRefused => "RDP server refused authentication",
            Self::Timeout => "RDP authentication timed out",
            Self::Cancelled => "RDP authentication cancelled",
            Self::Unconfirmed => "RDP authentication mechanism was not confirmed",
            Self::Activation => "RDP activation failed",
            Self::Display => "RDP monitor layout not confirmed",
            Self::Graphics => "RDP graphics failed",
            Self::Input => "RDP input failed",
            Self::Transport => "RDP transport failed",
        })
    }
}

impl std::error::Error for Failure {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Step {
    Idle,
    Updated,
    Closed,
}

/// Bounded framing only. This reader cannot approve a peer, create a session
/// or install a stream into an authenticated Desktop.
pub struct ActiveFrames<S> {
    wire: Wire<S>,
}

impl<S: std::io::Read + std::io::Write> ActiveFrames<S> {
    pub fn new(stream: S) -> Self {
        Self {
            wire: Wire::new(stream),
        }
    }

    /// Preserved activation frames precede new bytes. EOF between frames is
    /// orderly; EOF inside a frame is a transport loss.
    pub fn poll_frame(&mut self) -> Result<std::task::Poll<Option<Action>>, Failure> {
        use std::task::Poll::{Pending, Ready};
        if let Some(frame) = self.wire.take_pending() {
            self.wire.bytes = frame;
            return Ok(Ready(Some(Action::X224)));
        }
        match self.wire.active(Instant::now() + ACTIVE_POLL) {
            Ok(Poll::Pending) => Ok(Pending),
            Ok(Poll::Closed) => Ok(Ready(None)),
            Ok(Poll::Ready(action)) => Ok(Ready(Some(action))),
            Err(ReadError::Invalid) => Err(Failure::Graphics),
            Err(ReadError::Io) => Err(Failure::Transport),
        }
    }

    /// Consume the buffered bytes after poll_frame reports a complete PDU.
    pub fn take_frame(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.wire.bytes)
    }
}

/// Итог предложения локального текста удалённой стороне.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClipboardSend {
    /// Байты Format List действительно ушли в сокет.
    Sent,
    /// Канал ещё не подтвердил готовность: текст уйдёт при Monitor Ready.
    Queued,
    /// Политика или размер текста не позволили предложение.
    Refused(ptsr_model::rdp::clipboard::Refusal),
    /// Канал недоступен или не удалось отправить объявление.
    Unavailable,
}

/// What a completed Deactivation-Reactivation Sequence hands back: the values that have
/// to be re-applied to the existing session instead of building a new one.
struct Finalized {
    width: u16,
    height: u16,
    share_id: u32,
    input_flags: InputFlags,
    static_channel_chunk_size: usize,
    enable_server_pointer: bool,
    pointer_software_rendering: bool,
}

struct DesktopState {
    mechanism: crate::Protocol,
    topology: display::Topology,
    display_event: Option<DisplayEvent>,
    stage: devices::Channels,
    image: DecodedImage,
    input: input::Encoder,
    pointer: input::PointerState,
    activation: ConnectionActivationFactory,
    io_channel: u16,
    user_channel: u16,
    /// MCS channel IDs of the static virtual channels this session negotiated.
    /// Kept because a Data Indication for one of them must never be handed to
    /// the activation sequence, which decodes no channel payload.
    static_channels: Vec<u16>,
}

/// A frame sink for input writes. The real one is the TLS wire; tests give a
/// simulator that can refuse a chosen write without a socket.
trait FrameWriter {
    fn send_frame(&mut self, data: &[u8]) -> bool;
    fn fail(&mut self);
}

struct WireWriter<'a> {
    wire: &'a mut Wire<TlsStream>,
    closed: &'a mut bool,
}

impl FrameWriter for WireWriter<'_> {
    fn send_frame(&mut self, data: &[u8]) -> bool {
        self.wire.send(data).is_ok()
    }

    fn fail(&mut self) {
        *self.closed = true;
        self.wire.stream().sock.close();
    }
}

/// Send input frames in order. A refused write closes the transport at once
/// and never retries or continues with a later frame.
fn write_frames(writer: &mut impl FrameWriter, frames: &[Vec<u8>]) -> Result<(), Failure> {
    for data in frames {
        if !writer.send_frame(data) {
            writer.fail();
            return Err(Failure::Transport);
        }
    }
    Ok(())
}

impl Desktop {
    /// Confirmed only after SSPI finalization and RDP activation.
    pub fn mechanism(&self) -> crate::Protocol {
        self.state.mechanism
    }

    /// Legacy NTLM-only entry point. Profile logins use the options API.
    pub fn login(tls: Trusted, username: &str, secret: SecretText) -> Result<Self, Failure> {
        Self::login_with_resolution(tls, username, secret, Default::default())
    }
    /// Legacy NTLM-only entry point; never used to retry a Kerberos login.
    pub fn login_with_resolution(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
    ) -> Result<Self, Failure> {
        let options = ptsr_model::rdp::Options {
            nla: ptsr_model::rdp::Nla::Ntlm,
            ..Default::default()
        };
        Self::login_with_options(tls, username, secret, resolution, options)
    }
    pub fn login_with_options(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
    ) -> Result<Self, Failure> {
        Self::login_with_share(tls, username, secret, resolution, options, None)
    }

    /// Вход с перенаправленным каталогом. `share` — уже проверенный диск:
    /// корень канонизирован, имя тома задано, поэтому канал объявляется только
    /// тогда, когда вызывающая сторона действительно выбрала каталог.
    pub fn login_with_share(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
        share: Option<rdpdr::Drive>,
    ) -> Result<Self, Failure> {
        Self::login_with_channels(tls, username, secret, resolution, options, share, None)
    }

    /// Advertise sound only when this login owns a consumer.
    pub fn login_with_channels(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
        share: Option<rdpdr::Drive>,
        pcm: Option<Box<dyn PcmSink>>,
    ) -> Result<Self, Failure> {
        Self::login_with_audio(
            tls,
            username,
            secret,
            resolution,
            options,
            share,
            pcm.map(Audio::Playback),
        )
    }

    pub fn login_with_audio(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
        share: Option<rdpdr::Drive>,
        audio: Option<Audio>,
    ) -> Result<Self, Failure> {
        Self::login_with_devices(
            tls,
            username,
            secret,
            resolution,
            options,
            share.map(Rdpdr::new),
            audio,
        )
    }

    /// One RDPDR channel owns all devices explicitly granted for this login.
    pub fn login_with_devices(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
        device: Option<Rdpdr>,
        audio: Option<Audio>,
    ) -> Result<Self, Failure> {
        Self::login_with_file_clip(
            tls,
            username,
            secret,
            resolution,
            options,
            (device, audio),
            None,
        )
    }

    pub fn login_with_file_clip(
        tls: Trusted,
        username: &str,
        secret: SecretText,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
        channels: (Option<Rdpdr>, Option<Audio>),
        files: Option<ptsr_model::rdp::clipboard::files::FileLink>,
    ) -> Result<Self, Failure> {
        Self::open_session(
            tls,
            username,
            auth::Method::Password(secret),
            resolution,
            options,
            channels,
            files,
        )
    }

    #[cfg(windows)]
    pub fn login_with_card(
        tls: Trusted,
        username: &str,
        card: CardLogin,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
        device: Option<Rdpdr>,
    ) -> Result<Self, Failure> {
        Self::open_session(
            tls,
            username,
            auth::Method::WindowsCard(card),
            resolution,
            options,
            (device, None),
            None,
        )
    }

    fn open_session(
        tls: Trusted,
        username: &str,
        method: auth::Method,
        resolution: ptsr_model::rdp::Resolution,
        options: ptsr_model::rdp::Options,
        channels: (Option<Rdpdr>, Option<Audio>),
        files: Option<ptsr_model::rdp::clipboard::files::FileLink>,
    ) -> Result<Self, Failure> {
        let (wire, ready, mechanism) = auth::connect(
            tls,
            username,
            method,
            resolution,
            (options, files),
            channels.0,
            channels.1,
        )?;
        let (width, height) = (ready.desktop_size.width, ready.desktop_size.height);
        let layout = if options.dual_monitor {
            resolution.layout()
        } else {
            Layout::single(width, height)
        };
        display::accept_layout(layout, (width, height), ready.monitor_layout.as_ref())?;
        let activation = ready.activation_factory.clone();
        let (io_channel, user_channel) = (ready.io_channel_id, ready.user_channel_id);
        let static_channels: Vec<u16> = ready.static_channels.channel_ids().collect();
        wire.stream()
            .sock
            .set_read_timeout(Some(ACTIVE_POLL))
            .map_err(|_| Failure::Transport)?;
        wire.stream()
            .sock
            .set_write_timeout(Some(ACTIVE_WRITE))
            .map_err(|_| Failure::Transport)?;
        let input = input::Encoder {
            fast_path: ready
                .input_flags
                .intersects(InputFlags::FASTPATH_INPUT | InputFlags::FASTPATH_INPUT_2),
            user_channel: ready.user_channel_id,
            io_channel: ready.io_channel_id,
            share_id: ready.share_id,
        };
        let stage = ActiveStageBuilder {
            static_channels: ready.static_channels,
            user_channel_id: ready.user_channel_id,
            io_channel_id: ready.io_channel_id,
            message_channel_id: ready.message_channel_id,
            share_id: ready.share_id,
            compression_type: ready.compression_type,
            enable_server_pointer: false,
            pointer_software_rendering: false,
        }
        .build();
        let state = DesktopState {
            mechanism,
            topology: display::Topology::new(layout),
            display_event: None,
            stage: devices::Channels::new(stage),
            image: DecodedImage::new(PixelFormat::RgbA32, width, height),
            input,
            pointer: input::PointerState::default(),
            activation,
            io_channel,
            user_channel,
            static_channels,
        };
        Ok(Self {
            state,
            frames: ActiveFrames { wire },
            closed: false,
        })
    }

    pub fn size(&self) -> (u16, u16) {
        (self.state.image.width(), self.state.image.height())
    }

    /// The confirmed topology currently authoritative for rendering and input.
    pub fn layout(&self) -> Layout {
        self.state.topology.confirmed.layout
    }

    pub fn pending_layout(&self) -> Option<Layout> {
        self.state.topology.pending.map(|p| p.layout)
    }

    pub fn take_display_event(&mut self) -> Option<DisplayEvent> {
        self.state.display_event.take()
    }

    pub fn cancel_pending_layout(&mut self) -> Option<Layout> {
        self.state.topology.pending.take().map(|p| p.layout)
    }

    /// Send a complete monitor topology through Display Control. Local
    /// validation, server capabilities and delivery are distinguished from the
    /// later confirmation, which only a reactivation can produce.
    pub fn request_layout(&mut self, layout: Layout) -> LayoutRequest {
        self.request_selection(layout.into())
    }

    pub fn request_selection(&mut self, selection: LayoutSelection) -> LayoutRequest {
        match self.state.topology.select(selection) {
            Ok(projection) => self.send_projection(projection),
            Err(error) => LayoutRequest::Refused(error),
        }
    }

    fn send_projection(&mut self, projection: display::Projection) -> LayoutRequest {
        let layout = projection.layout;
        if self.closed {
            return LayoutRequest::DeliveryError;
        }
        if self.state.topology.pending.is_some() {
            return LayoutRequest::Refused(ptsr_model::rdp::display::LayoutError::NotConfirmed);
        }
        if let Err(error) = layout.validate() {
            return LayoutRequest::Refused(error);
        }
        let Some(capabilities) = self.state.stage.display_control_capabilities() else {
            return LayoutRequest::DeliveryError;
        };
        if let Err(error) = display::validate_request(layout, &capabilities) {
            return LayoutRequest::Refused(error);
        }
        let encoded = match display::pdu_layout(layout)
            .map_err(LayoutRequest::Refused)
            .and_then(|pdu| match self.state.stage.encode_monitor_layout(&pdu) {
                None => Err(LayoutRequest::DeliveryError),
                Some(Err(_)) => Err(LayoutRequest::Refused(
                    ptsr_model::rdp::display::LayoutError::BadPanel,
                )),
                Some(Ok(bytes)) => Ok(bytes),
            }) {
            Ok(bytes) => bytes,
            Err(result) => return result,
        };
        if self.frames.wire.send(&encoded).is_err() {
            self.close();
            return LayoutRequest::DeliveryError;
        }
        self.state.topology.pending = Some(projection);
        LayoutRequest::Waiting
    }

    #[cfg(windows)]
    fn flush_card(&mut self) -> Result<(), Failure> {
        let Some(channel) = self.state.stage.get_svc_processor_mut::<Rdpdr>() else {
            return Ok(());
        };
        let frames = channel.poll_card();
        if frames.is_empty() {
            return Ok(());
        }
        let messages = frames.into_iter().map(SvcMessage::from).collect();
        let bytes = self
            .state
            .stage
            .process_svc_processor_messages(SvcProcessorMessages::<Rdpdr>::new(messages))
            .map_err(|_| Failure::Transport)?;
        if self
            .state
            .stage
            .get_svc_processor_mut::<Rdpdr>()
            .is_some_and(|c| c.card_live())
        {
            self.frames
                .wire
                .send(&bytes)
                .map_err(|_| Failure::Transport)?;
        }
        Ok(())
    }

    /// Install one consented fixture before processing the server's DVC CREATE.
    /// No extra static channel, automatic selection or login-time discovery.
    #[cfg(any(windows, target_os = "linux"))]
    pub fn attach_usb(
        &mut self,
        usb: urbdrc::UsbDvc,
    ) -> Result<(), ptsr_model::rdp::peripheral::Refusal> {
        use ptsr_model::rdp::peripheral::Refusal;
        if self.closed {
            return Err(Refusal::Denied);
        }
        self.state.stage.attach_usb(usb)
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn send_usb(&mut self) -> Result<(), Failure> {
        self.state
            .stage
            .send_usb(|bytes| self.frames.wire.send(bytes).map_err(|_| Failure::Transport))
    }

    // Pump only after processing the inbound DVC state and sending its replies.
    fn send_audio_input(&mut self) -> Result<(), Failure> {
        #[cfg(windows)]
        self.flush_card()?;
        #[cfg(any(windows, target_os = "linux"))]
        self.send_usb()?;
        let Some(mut channel) = self.state.stage.get_dvc_mut::<audin::Audin>() else {
            return Ok(());
        };
        let Some(pdus) = channel.processor_mut().pull_tick() else {
            return Ok(());
        };
        let msgs = ironrdp_dvc::encode_dvc_messages(
            channel.channel_id(),
            pdus,
            ironrdp_svc::ChannelFlags::empty(),
        )
        .map_err(|_| Failure::Transport)?;
        let bytes = self
            .state
            .stage
            .encode_dvc_messages(msgs)
            .map_err(|_| Failure::Transport)?;
        // A stop may have raced packet construction. Do not send queued PCM.
        let Some(mut channel) = self.state.stage.get_dvc_mut::<audin::Audin>() else {
            return Ok(());
        };
        let wire = &mut self.frames.wire;
        channel
            .processor_mut()
            .deliver(|| wire.send(&bytes).map_err(|_| Failure::Transport))
            .unwrap_or(Ok(()))
    }

    fn process_frame(&mut self, screen: &Screen, action: Action) -> Result<Step, Failure> {
        let decoder_screen = screen.id();
        let outputs = self
            .state
            .stage
            .process(
                &mut self.state.image,
                action,
                &self.frames.wire.bytes,
                Some(self.frames.wire.received_at()),
            )
            .map_err(|_| Failure::Graphics)?;
        self.frames.wire.bytes.clear();
        let mut graphics: Option<ironrdp_pdu::geometry::InclusiveRectangle> = None;
        for output in outputs {
            match output {
                ActiveStageOutput::ResponseFrame(data) => self
                    .frames
                    .wire
                    .send(&data)
                    .map_err(|_| Failure::Transport)?,
                ActiveStageOutput::GraphicsUpdate(rect) => {
                    use ironrdp_pdu::geometry::Rectangle as _;
                    graphics = Some(match graphics {
                        None => rect,
                        Some(prev) => prev.union(&rect),
                    });
                }
                ActiveStageOutput::Terminate(_) => return Ok(Step::Closed),
                // A Server Deactivate All asks for a Deactivation-Reactivation Sequence,
                // not for the end of the session: answer it, drive the activation
                // sequence again and keep the same socket.
                ActiveStageOutput::DeactivateAll => {
                    self.reactivate(screen)?;
                    graphics = None;
                }
                ActiveStageOutput::ServerRedirection(_)
                | ActiveStageOutput::MultitransportRequest(_) => return Err(Failure::Activation),
                _ => (),
            }
        }
        if let Some(rect) = graphics
            && publish_for(
                screen,
                &decoder_screen,
                self.size(),
                self.state.image.data(),
                [rect.left, rect.top, rect.right, rect.bottom],
            )?
        {
            Ok(Step::Updated)
        } else {
            Ok(Step::Idle)
        }
    }

    /// Answers a Server Deactivate All and re-runs capability exchange and connection
    /// finalization on the same socket. Fails closed: no second attempt, no silent retry.
    ///
    /// The answer is silence: both reference clients stay silent on a Server Deactivate
    /// All and wait for the server's Demand Active (ironrdp-connector
    /// connection_activation.rs skips the PDU and stays in the exchange; FreeRDP's
    /// rdp_recv_deactivate_all only transitions state), and the FreeRDP server rejects a
    /// client Deactivate All outright ("Client sent unknown pduType 6",
    /// peer_recv_tpkt_pdu), so an answer PDU here would kill the reactivation.
    fn reactivate(&mut self, screen: &Screen) -> Result<(), Failure> {
        let deadline = Instant::now() + REACTIVATION_TIMEOUT;
        let mut sequence = self.state.activation.create();
        let wire = &mut self.frames.wire;
        let mut output = WriteBuf::new();
        for _ in 0..REACTIVATION_STEPS {
            if Instant::now() >= deadline {
                return Err(Failure::Activation);
            }
            if sequence.next_pdu_hint().is_some() && wire.bytes.is_empty() {
                wire.read_activation(deadline)
                    .map_err(|_| Failure::Activation)?;
                // Same rule as the first activation: a channel frame is not for the
                // sequence, keep it for the desktop loop.
                if wire.carries_static_channel_frame(&self.state.static_channels) {
                    wire.stash();
                    continue;
                }
            }
            output.clear();
            let received_at = (!wire.bytes.is_empty()).then(|| wire.received_at());
            sequence
                .step(&wire.bytes, received_at, &mut output)
                .map_err(|_| Failure::Activation)?;
            wire.bytes.clear();
            if Instant::now() >= deadline || output.filled().len() > wire::MAX_RDP_PDU {
                return Err(Failure::Activation);
            }
            wire.send(output.filled()).map_err(|_| Failure::Transport)?;
            match sequence.connection_activation_state() {
                ConnectionActivationState::Finalized {
                    desktop_size,
                    share_id,
                    input_flags,
                    static_channel_chunk_size,
                    enable_server_pointer,
                    pointer_software_rendering,
                    ..
                } => {
                    let reply = sequence.monitor_layout();
                    let event = self.state.topology.finish(
                        (desktop_size.width, desktop_size.height),
                        reply.as_ref(),
                        screen,
                    )?;
                    self.state.display_event = Some(event);
                    return self.rebuilt(Finalized {
                        width: desktop_size.width,
                        height: desktop_size.height,
                        share_id,
                        input_flags,
                        static_channel_chunk_size,
                        enable_server_pointer,
                        pointer_software_rendering,
                    });
                }
                ConnectionActivationState::Redirected { .. } => return Err(Failure::Activation),
                ConnectionActivationState::Consumed => return Err(Failure::Activation),
                ConnectionActivationState::CapabilitiesExchange
                | ConnectionActivationState::ConnectionFinalization { .. } => (),
            }
        }
        Err(Failure::Activation)
    }

    fn rebuilt(&mut self, finalized: Finalized) -> Result<(), Failure> {
        let Finalized {
            width,
            height,
            share_id,
            input_flags,
            static_channel_chunk_size,
            enable_server_pointer,
            pointer_software_rendering,
        } = finalized;
        if !Frame::valid_size(width, height) {
            return Err(Failure::Graphics);
        }
        if !self.state.stage.reactivate(
            self.state.io_channel,
            self.state.user_channel,
            share_id,
            enable_server_pointer,
            pointer_software_rendering,
            static_channel_chunk_size,
        ) {
            return Err(Failure::Activation);
        }
        self.state.input.fast_path =
            input_flags.intersects(InputFlags::FASTPATH_INPUT | InputFlags::FASTPATH_INPUT_2);
        self.state.input.share_id = share_id;
        // Any activation boundary starts from a blank decoder even at the same
        // dimensions: old pixels/regions must not be reused for the new screen.
        self.state.image = DecodedImage::new(PixelFormat::RgbA32, width, height);
        // Old UI commands are no longer admissible. Balance already sent
        // presses on this same connection before publishing the replacement.
        let releases = self
            .state
            .pointer
            .retire_layout(&self.state.input, self.state.topology.confirmed.layout)?;
        self.write_input(&releases)
    }

    /// Текстовый канал буфера обмена, если он объявлен в этом сеансе.
    ///
    /// `None` означает, что политика выключена и канал не объявлялся: отдать
    /// или принять текст некуда.
    pub fn clipboard_channel(&mut self) -> Option<&mut Cliprdr> {
        if self.closed {
            return None;
        }
        self.state.stage.get_svc_processor_mut::<Cliprdr>()
    }

    /// Submit one UI decision on this session's existing static channel.
    pub fn clipboard_file(&mut self, cmd: ptsr_model::rdp::clipboard::files::FileCommand) -> bool {
        let Some(messages) = self.clipboard_channel().and_then(|c| c.file_command(cmd)) else {
            return false;
        };
        self.write_clipboard_file(messages)
    }

    pub fn poll_file_clip(&mut self) {
        if let Some(channel) = self.clipboard_channel() {
            let messages = channel.poll_panel(false);
            self.write_clipboard_file(messages);
        }
    }

    fn write_clipboard_file(&mut self, messages: Vec<SvcMessage>) -> bool {
        if messages.is_empty() {
            return true;
        }
        let Ok(bytes) = self
            .state
            .stage
            .process_svc_processor_messages(SvcProcessorMessages::<Cliprdr>::new(messages))
        else {
            if let Some(channel) = self.clipboard_channel() {
                channel.stop_files();
            }
            return false;
        };
        if self.frames.wire.send(&bytes).is_err() {
            self.close();
            return false;
        }
        true
    }

    /// Канал перенаправленного диска, если он объявлен в этом сеансе.
    ///
    /// `None` означает, что каталог не выбирался и канал не объявлялся: сервер
    /// не сможет открыть на нашей стороне ни одного файла.
    pub fn drive_channel(&mut self) -> Option<&mut Rdpdr> {
        self.state
            .stage
            .get_svc_processor_mut::<Rdpdr>()
            .filter(|channel| channel.drive().is_some())
    }

    /// Состояние канала диска по имени состояния, либо `None` без канала.
    pub fn drive_state(&mut self) -> Option<&'static str> {
        self.drive_channel().map(|channel| channel.state())
    }

    /// Withdraw the printer grant of this session, if a channel still holds one.
    /// The drive and clipboard of the same RDPDR channel are untouched.
    pub fn stop_printer(&mut self) {
        if let Some(channel) = self.state.stage.get_svc_processor_mut::<Rdpdr>() {
            channel.stop_printer();
        }
    }

    /// Whether the redirected drive finished its handshake and may serve files.
    /// `false` also means no drive was configured: nothing is advertised then.
    pub fn drive_ready(&mut self) -> bool {
        self.drive_channel().is_some_and(|channel| channel.ready())
    }

    /// Предлагает локальный текст удалённой стороне.
    ///
    /// Своего сообщения у канала нет: сервер присылает данные только по запросу,
    /// а запрос делает после Format List. Поэтому байты Format List уходят здесь
    /// же. `Queued` означает, что канал ещё не подтвердил готовность и текст
    /// будет объявлен при Monitor Ready — байтов пока не ушло.
    pub fn clipboard_offer(&mut self, text: &str) -> ClipboardSend {
        if self.closed {
            return ClipboardSend::Unavailable;
        }
        let Some(channel) = self.state.stage.get_svc_processor_mut::<Cliprdr>() else {
            return ClipboardSend::Unavailable;
        };
        if let Err(refusal) = channel.offer(text) {
            return ClipboardSend::Refused(refusal);
        }
        let pdus = channel.announce();
        if pdus.is_empty() {
            return ClipboardSend::Queued;
        }
        let messages: Vec<SvcMessage> = pdus.into_iter().map(SvcMessage::from).collect();
        let bytes = match self
            .state
            .stage
            .process_svc_processor_messages(SvcProcessorMessages::<Cliprdr>::new(messages))
        {
            Ok(bytes) => bytes,
            Err(_) => {
                // offer уже заменил текст. Не отдаём необъявленную копию
                // по запоздалому запросу к предыдущему списку форматов.
                if let Some(channel) = self.clipboard_channel() {
                    channel.withdraw();
                }
                return ClipboardSend::Unavailable;
            }
        };
        match self.frames.wire.send(&bytes) {
            Ok(()) => ClipboardSend::Sent,
            Err(_) => {
                self.close();
                ClipboardSend::Unavailable
            }
        }
    }

    /// Текст, принятый от удалённой стороны; отдаётся один раз.
    pub fn clipboard_text(&mut self) -> Option<String> {
        self.state
            .stage
            .get_svc_processor_mut::<Cliprdr>()
            .and_then(Cliprdr::take_incoming)
    }

    /// Whether the server offered the Display Control channel and its capabilities.
    ///
    /// `None` means the negotiated session has no such channel; a resize request would
    /// have nowhere to go, so callers can keep the current size without guessing.
    pub fn display_control_ready(&mut self) -> Option<bool> {
        self.state.stage.display_control_ready()
    }

    /// Asks the server to switch to `width` x `height` through Display Control.
    ///
    /// Returns [`Resize::Unavailable`] when the channel is missing or not ready yet and
    /// [`Resize::Invalid`] for a size the protocol or this client cannot present. Only
    /// [`Resize::Sent`] means the request reached the socket; the frame itself proves the
    /// change.
    pub fn request_resize(&mut self, width: u16, height: u16) -> Resize {
        let target = match self.state.topology.resize(width, height) {
            Ok(layout) => layout,
            Err(error) => return Resize::Invalid(error),
        };
        if self.closed {
            return Resize::Unavailable;
        }
        match self.send_projection(target) {
            LayoutRequest::Waiting => Resize::Sent,
            LayoutRequest::Refused(error) => Resize::Invalid(map_layout_error(error)),
            LayoutRequest::DeliveryError => Resize::Unavailable,
        }
    }

    pub fn input(&mut self, events: &[Input]) -> Result<(), Failure> {
        self.input_from(None, events)
    }

    pub fn input_from(
        &mut self,
        source: Option<(u16, u16)>,
        events: &[Input],
    ) -> Result<(), Failure> {
        if self.closed {
            return Err(Failure::Transport);
        }
        let size = self.size();
        let frames = self
            .state
            .pointer
            .frames(&self.state.input, source, size, events)?;
        self.write_input(&frames)
    }

    fn write_input(&mut self, frames: &[Vec<u8>]) -> Result<(), Failure> {
        let mut writer = WireWriter {
            wire: &mut self.frames.wire,
            closed: &mut self.closed,
        };
        let result = write_frames(&mut writer, frames);
        if result.is_err() {
            self.finish_channels();
        }
        result
    }

    fn stop_clipboard_files(&mut self) {
        if let Some(channel) = self.state.stage.get_svc_processor_mut::<Cliprdr>() {
            channel.stop_files();
        }
    }

    fn finish_channels(&mut self) {
        #[cfg(any(windows, target_os = "linux"))]
        self.state.stage.release_usb();
        #[cfg(windows)]
        if let Some(channel) = self.state.stage.get_svc_processor_mut::<Rdpdr>() {
            channel.stop_card();
        }
        self.stop_clipboard_files();
        if let Some(mut channel) = self.state.stage.get_dvc_mut::<audin::Audin>() {
            channel.processor_mut().finish();
        }
        if let Some(channel) = self.state.stage.get_svc_processor_mut::<sound::Sound>() {
            channel.finish();
        }
        self.frames.wire.stream().sock.close();
    }
}

fn resize_target(current: Layout, width: u16, height: u16) -> Result<Layout, ResizeError> {
    resize::validate(width, height)?;
    current.resize_to(width, height).map_err(map_layout_error)
}

fn map_layout_error(error: ptsr_model::rdp::display::LayoutError) -> ResizeError {
    use ptsr_model::rdp::display::LayoutError as E;
    match error {
        E::OddWidth => ResizeError::WidthOdd,
        E::TooSmall => ResizeError::HeightTooSmall,
        E::TooLarge | E::Frame => ResizeError::HeightTooLarge,
        _ => ResizeError::WidthTooLarge,
    }
}

#[cfg(test)]
fn publish(screen: &Screen, size: (u16, u16), src: &[u8], area: [u16; 4]) -> Result<bool, Failure> {
    publish_for(screen, &screen.id(), size, src, area)
}

fn publish_for(
    screen: &Screen,
    expected: &ptsr_model::rdp::ScreenId,
    (w, h): (u16, u16),
    src: &[u8],
    area: [u16; 4],
) -> Result<bool, Failure> {
    // Screen::paint treats invalid damage as a full refresh. At the wire
    // boundary reject out-of-canvas coordinates before that local fallback.
    let [left, top, right, bottom] = area;
    if left > right || top > bottom || right >= w || bottom >= h {
        return Err(Failure::Graphics);
    }
    screen
        .paint_for(expected, w, h, src, area)
        .ok_or(Failure::Graphics)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d8_active_framing_distinguishes_boundary_and_truncated_eof() {
        use std::task::Poll::Ready;
        let frame = [3, 0, 0, 7, 2, 0xf0, 0x80];
        let mut reader = ActiveFrames::new(std::io::Cursor::new(frame));
        assert!(matches!(reader.poll_frame(), Ok(Ready(Some(Action::X224)))));
        assert_eq!(reader.take_frame(), frame);
        assert!(matches!(reader.poll_frame(), Ok(Ready(None))));
        let mut reader = ActiveFrames::new(std::io::Cursor::new(frame[..5].to_vec()));
        assert!(matches!(reader.poll_frame(), Err(Failure::Transport)));
    }

    #[test]
    fn a_refused_input_write_closes_at_once_and_never_sends_later_frames() {
        struct Sim {
            sent: Vec<Vec<u8>>,
            calls: usize,
            refuse: Option<usize>,
            closed: bool,
        }
        impl FrameWriter for Sim {
            fn send_frame(&mut self, data: &[u8]) -> bool {
                self.calls += 1;
                if self.refuse == Some(self.calls) {
                    return false;
                }
                self.sent.push(data.to_vec());
                true
            }
            fn fail(&mut self) {
                self.closed = true;
            }
        }
        let frames = vec![vec![1, 2], vec![3, 4], vec![5, 6]];
        for refuse in [None, Some(1), Some(2), Some(3)] {
            let mut sim = Sim {
                sent: Vec::new(),
                calls: 0,
                refuse,
                closed: false,
            };
            let result = write_frames(&mut sim, &frames);
            match refuse {
                None => {
                    assert_eq!(result, Ok(()));
                    assert_eq!(sim.sent, frames);
                    assert!(!sim.closed);
                }
                Some(at) => {
                    assert_eq!(result, Err(Failure::Transport));
                    assert_eq!(sim.calls, at, "no write is attempted after the refusal");
                    assert_eq!(sim.sent, frames[..at - 1].to_vec());
                    assert!(sim.closed, "the failed write closes the transport");
                }
            }
        }
    }

    #[test]
    fn only_different_rgb_replaces_the_single_slot_with_opaque_rgba() {
        let screen = Screen::default();
        let published = [0, 0, 1, 0];
        assert!(publish(&screen, (2, 1), &[153, 85, 51, 0, 0, 0, 0, 3], published).unwrap());
        let first = screen.take().unwrap();
        assert_eq!((first.width, first.height), (2, 1));
        assert_eq!(&*first.rgba, &[153, 85, 51, 255, 0, 0, 0, 255]);
        assert!(!publish(&screen, (2, 1), &[153, 85, 51, 19, 0, 0, 0, 9], published).unwrap());
        assert!(screen.take().is_none());
        assert!(publish(&screen, (2, 1), &[152, 85, 51, 2, 1, 3, 2, 0], published).unwrap());
        assert!(publish(&screen, (2, 1), &[154, 85, 51, 2, 1, 3, 2, 0], published).unwrap());
        assert_eq!(
            &*screen.take().unwrap().rgba,
            &[154, 85, 51, 255, 1, 3, 2, 255]
        );
        assert_eq!(
            publish(&screen, (2049, 1), &[], published),
            Err(Failure::Graphics)
        );
        assert_eq!(
            publish(&screen, (2, 1), &[0; 7], published),
            Err(Failure::Graphics)
        );
    }
}

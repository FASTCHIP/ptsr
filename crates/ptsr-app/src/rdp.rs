//! Own one graphical pane and its transport throughout trust, login and display.
mod admission;
mod card;
pub(super) mod clipboard_login;
mod gateway;
#[cfg(all(
    test,
    debug_assertions,
    feature = "desktop",
    any(windows, target_os = "linux")
))]
mod usb_test;
use crate::clipboard::{Bridge, Offered, Peer, System};
use crate::routing::{Expected, Lane, Op, Reply, SharedStore, cancelled, guard};
use anyhow::{Context, Result, anyhow, bail};
#[cfg(test)]
use ptsr_model::rdp::display::Layout;
use ptsr_model::rdp::reconnect::{Decision, Policy};
use ptsr_model::rdp::{DriveAccess, LayoutSelection, Nla, NlaPackage};
use ptsr_model::{Event, ProfileMeta, Protocol, SecretText, Stage, rdp::Screen};
use ptsr_profiles::{RDP_SHARE_DOS_NAME, Store};
use ptsr_rdp::{
    peer,
    session::{ClipboardSend, Desktop, DisplayEvent, Failure, LayoutRequest, Resize, Step},
};
use std::{
    net::{Shutdown, TcpStream},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc,
    task::{self, JoinHandle},
    time::timeout,
};

// Interrupt the owning blocking read on close, timeout or task cancellation. No other pane knows its socket.
type Interrupt = Arc<std::sync::atomic::AtomicBool>;

enum StopSocket {
    Direct(TcpStream, Interrupt),
    Gateway(tokio::sync::watch::Sender<bool>, Interrupt),
}
impl StopSocket {
    fn cancellation(&self) -> &Interrupt {
        match self {
            Self::Direct(_, flag) | Self::Gateway(_, flag) => flag,
        }
    }

    fn interrupt(&self) {
        self.cancellation()
            .store(true, std::sync::atomic::Ordering::Release);
        match self {
            Self::Direct(socket, _) => {
                let _ = socket.shutdown(Shutdown::Both);
            }
            Self::Gateway(signal, _) => {
                signal.send_replace(true);
            }
        }
    }
}
impl Drop for StopSocket {
    fn drop(&mut self) {
        self.interrupt();
    }
}
fn saved_destination(store: &Store, p: &ProfileMeta) -> Result<ProfileMeta> {
    let Some(saved) = store
        .snapshot()
        .profiles
        .into_iter()
        .find(|row| row.protocol == Protocol::Rdp && row.same_destination(p))
    else {
        bail!("Назначение RDP изменилось / RDP destination changed")
    };
    Ok(saved)
}
// Recheck at each admission boundary, including after a prompt. A retry may
// lose permissions, but only a new explicit connection gets a fresh grant.
fn refresh_login(store: &Store, p: &mut ProfileMeta) -> Result<()> {
    refresh_rdp_destination(store.snapshot().profiles, p)
}

fn refresh_rdp_destination(rows: Vec<ProfileMeta>, p: &mut ProfileMeta) -> Result<()> {
    let Some(saved) = rows
        .into_iter()
        .find(|row| row.protocol == Protocol::Rdp && row.id == p.id)
    else {
        bail!("Назначение RDP изменилось / RDP destination changed")
    };
    if saved.rdp_options.rd_gateway != p.rdp_options.rd_gateway {
        return Err(anyhow::Error::new(gateway::Fault::RouteChanged).context(
            "Маршрут RD Gateway изменён. Подключитесь заново / RD Gateway route changed. Reconnect manually.",
        ));
    }
    if !saved.same_destination(p) {
        bail!("Назначение RDP изменилось / RDP destination changed")
    }
    p.rdp_options.clipboard.to_remote &= saved.rdp_options.clipboard.to_remote;
    p.rdp_options.clipboard.to_local &= saved.rdp_options.clipboard.to_local;
    refresh_display(
        &mut p.rdp_options,
        &mut p.resolution,
        saved.rdp_options.dual_monitor,
        saved.resolution,
    );
    Ok(())
}

// Reconnect can lose consent but must not silently acquire a new topology.
fn refresh_display(
    options: &mut ptsr_model::rdp::Options,
    resolution: &mut ptsr_model::rdp::Resolution,
    allowed: bool,
    saved: ptsr_model::rdp::Resolution,
) {
    options.dual_monitor &= allowed && resolution.layout() == saved.layout();
    if !options.dual_monitor {
        *resolution = resolution.single();
    }
}
/// Shared pane controls. Only the display gate is renewed on retry;
/// text and drive stops remain monotonic for the entire pane.
#[derive(Default)]
pub(crate) struct Stops {
    pub display: ptsr_model::command_queue::DisplayGate,
    #[cfg(test)]
    pub probe: Option<mpsc::UnboundedSender<p7_display_delivery::Attempt>>,
    pub text: std::sync::atomic::AtomicBool,
    pub drive: std::sync::atomic::AtomicBool,
    pub printer: std::sync::atomic::AtomicBool,
}

/// One explicit connection, including all its automatic attempts. A missing
/// disk is a closed permission, not an instruction to fetch a new grant.
struct Login {
    // A reconnect belongs to this pane, not to another pane that re-pinned the host.
    pin: Option<String>,
    profile: ProfileMeta,
    disk: Option<(std::path::PathBuf, DriveAccess)>,
    stops: Arc<Stops>,
}

impl Login {
    fn new(store: &Store, profile: ProfileMeta, stops: Arc<Stops>) -> Result<Self> {
        let disk = if stops.drive.load(std::sync::atomic::Ordering::Acquire) {
            None
        } else {
            store.rdp_grant(&profile.id)?
        };
        Ok(Self {
            pin: store
                .rdp_pin(&profile.host, profile.port)?
                .map(str::to_owned),
            profile,
            disk,
            stops,
        })
    }

    fn refresh(&mut self, store: &Store) -> Result<()> {
        use DriveAccess::{ReadOnlyFolder, WritableFolder};
        refresh_login(store, &mut self.profile)?;
        if self.stops.drive.load(std::sync::atomic::Ordering::Acquire) {
            self.disk = None;
            return Ok(());
        }
        let saved = store.rdp_grant(&self.profile.id)?;
        self.disk = match (self.disk.take(), saved) {
            (Some((path, current)), Some((root, mode))) if path == root => match (current, mode) {
                (WritableFolder, ReadOnlyFolder) | (ReadOnlyFolder, WritableFolder) => {
                    Some((path, ReadOnlyFolder))
                }
                _ if current == mode => Some((path, current)),
                // A file and a folder never stand in for one another.
                _ => None,
            },
            _ => None,
        };
        Ok(())
    }
}

fn check_pin(lane: &Lane, current: Option<&str>, expected: Option<&str>) -> Result<()> {
    if current != expected {
        bail!(lane.text("Доверие к RDP изменилось.", "RDP trust changed."));
    }
    Ok(())
}

fn trust_changed(lane: &Lane) -> anyhow::Error {
    anyhow!(lane.text(
        "Доверие к RDP изменилось. Подключитесь заново.",
        "RDP trust changed. Reconnect."
    ))
}
fn trusted(lane: &Lane, store: &Store, login: &mut Login, fp: &str) -> Result<()> {
    login.refresh(store)?;
    let p = &login.profile;
    if login.pin.as_deref() != Some(fp) || store.rdp_pin(&p.host, p.port)? != Some(fp) {
        return Err(trust_changed(lane));
    }
    Ok(())
}
fn alive(lane: &Lane) -> Result<()> {
    if *lane.stop.borrow() {
        bail!("Closed")
    }
    Ok(())
}
fn failure(lane: &Lane, f: Failure) -> anyhow::Error {
    anyhow!(failure_text(lane, f))
}

// Only after the gateway and target TLS have been verified. Never use a
// provider message, a server string or an identity as a diagnostic code.
fn target_login_error(lane: &Lane, nla: Nla, via_gateway: bool, error: Failure) -> anyhow::Error {
    let message = if error == Failure::Credssp && nla.requires_kerberos() {
        lane.text(
            "Вход Kerberos не выполнен: проверьте учётные данные и политику NLA. Переход на NTLM запрещён.",
            "Kerberos login failed: check the credentials and NLA policy. NTLM fallback is disabled.",
        )
    } else {
        failure_text(lane, error)
    };
    if !via_gateway {
        return anyhow!(message);
    }
    let step = match error {
        Failure::Credssp => "RDCREDSSP",
        Failure::Provider => "RDPROVIDER",
        Failure::ProviderUnavailable => "RDAUTHORITY",
        Failure::ServerRefused => "RDREPLY",
        Failure::Timeout => "RDDEADLINE",
        Failure::Cancelled => "RDCANCEL",
        Failure::Unconfirmed => "RDMECHANISM",
        Failure::Activation => "RDACTIVATE",
        Failure::Display => "RDDISPLAY",
        Failure::Graphics => "RDGRAPHICS",
        Failure::Input => "RDINPUT",
        Failure::Transport => "RDTRANSPORT",
    };
    let stage = lane.text(
        "Шлюз пройден. Подключение к целевому серверу:",
        "Gateway connected. Target server connection:",
    );
    anyhow!("{stage} [GW:{step}] {message}")
}

fn failure_text(lane: &Lane, f: Failure) -> String {
    match f {
        Failure::Credssp => lane.text(
            "Вход NLA не выполнен: проверьте учётную запись и разрешение NTLM.",
            "NLA login failed. Check the credentials and whether NTLM is allowed."
        ).to_owned(),
        Failure::Provider => lane.text(
            "Не удалось запустить провайдера NLA с выбранным режимом и целью. Проверьте профиль.",
            "The NLA provider could not be started for the selected mode and target. Check the profile."
        ).to_owned(),
        Failure::ProviderUnavailable => lane.text(
            "Провайдер NLA или служба домена (KDC) недоступны.",
            "The NLA provider or domain service (KDC) is unavailable."
        ).to_owned(),
        Failure::ServerRefused => lane.text(
            "Сервер отклонил вход NLA.",
            "The server refused the NLA logon."
        ).to_owned(),
        Failure::Timeout => lane.text(
            "Истекло время ожидания входа NLA.",
            "The NLA logon timed out."
        ).to_owned(),
        Failure::Cancelled => lane.text(
            "Вход NLA отменён.",
            "The NLA logon was cancelled."
        ).to_owned(),
        Failure::Unconfirmed => lane.text(
            "Согласованный механизм NLA не подтверждён; переход на другой механизм запрещён.",
            "The negotiated NLA mechanism was not confirmed; fallback to another mechanism is disabled."
        ).to_owned(),
        Failure::Activation => lane.text(
            "Не удалось открыть рабочий стол RDP.",
            "RDP desktop activation failed."
        ).to_owned(),
        Failure::Display => lane.text(
            "Сервер не подтвердил расположение мониторов. Выберите один экран и войдите снова.",
            "Server did not confirm the monitor layout. Select one display and sign in again."
        ).to_owned(),
        Failure::Graphics => lane.text(
            "Ошибка графики RDP или неподдерживаемый размер.",
            "RDP graphics failed or the desktop size is unsupported."
        ).to_owned(),
        Failure::Input => lane.text("Сервер не принял ввод RDP.", "RDP input failed.").to_owned(),
        Failure::Transport => lane.text("Соединение RDP прервано.", "RDP transport disconnected.").to_owned(),
    }
}
#[cfg(test)]
mod p7_display;
#[cfg(test)]
pub(crate) mod p7_display_delivery;

#[test]
fn p7_display_profile_roundtrip_and_invalid_primary() {
    use ptsr_model::rdp::display::{Grid, Plan, Scale};
    use ptsr_model::rdp::{Options, Resolution};
    let plan = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap();
    let selected = Resolution::HdPlus.with_plan(plan);
    let mut value = serde_json::to_value(selected).unwrap();
    let restored = serde_json::from_value::<Resolution>(value.clone()).unwrap();
    assert_eq!(restored, selected);
    assert_eq!(restored.single(), Resolution::HdPlus);
    value["Displays"]["plan"]["primary"] = serde_json::json!(4);
    assert!(serde_json::from_value::<Resolution>(value).is_err());
    assert!(!serde_json::from_str::<Options>("{}").unwrap().dual_monitor);
    let legacy: Resolution = serde_json::from_str(r#""1024x768""#).unwrap();
    assert_eq!(legacy.plan().grid(), Grid::Across);
    let mut options = Options {
        dual_monitor: true,
        ..Default::default()
    };
    let mut retry = restored;
    refresh_display(&mut options, &mut retry, true, selected);
    assert!(options.dual_monitor && retry == selected);
    refresh_display(&mut options, &mut retry, false, selected);
    assert!(!options.dual_monitor && retry == Resolution::HdPlus);
    refresh_display(&mut options, &mut retry, true, legacy);
    assert!(!options.dual_monitor);
    options.dual_monitor = true;
    refresh_display(&mut options, &mut retry, true, selected);
    assert!(!options.dual_monitor);
}

/// A pane message that must not rewrite the stage: the session is still alive.
fn tell(lane: &Lane, message: String) -> Result<()> {
    lane.bus.emit_blocking(
        Event::RdpMessage {
            pane: lane.id,
            message,
        },
        &lane.stop,
    )
}
/// The measured outcome of one profile's drive channel, for the page that owns
/// the grant. `folder` is the grant this session redirected, so the verdict
/// travels with the folder it was measured with. `None` state means the server
/// confirmed the channel; any other value is the channel's own state name, so
/// the page can show a refusal.
fn drive_outcome(
    lane: &Lane,
    profile: &str,
    folder: &std::path::Path,
    state: Option<&'static str>,
) -> Result<()> {
    lane.bus.emit_blocking(
        Event::RdpDrive {
            profile: profile.to_owned(),
            folder: folder.to_owned(),
            state: state.map(str::to_owned),
        },
        &lane.stop,
    )
}
/// Measured numbers of a live desktop, sent at most once per second.
fn report(lane: &Lane, reading: ptsr_model::rdp::metrics::Reading) -> Result<()> {
    lane.bus.emit_blocking(
        Event::RdpMetrics {
            pane: lane.id,
            reading,
        },
        &lane.stop,
    )
}
/// When to publish a reading: never before a frame arrived, and at most once per
/// period. Kept separate so the rule is testable without a server.
struct Cadence {
    meter: ptsr_model::rdp::metrics::Meter,
    next: Instant,
    period: Duration,
    /// Counted here as well so a caller can ask whether anything was published
    /// without recomputing a whole reading on every loop turn.
    frames: u64,
}
impl Cadence {
    fn new(period: Duration) -> Self {
        Self {
            meter: ptsr_model::rdp::metrics::Meter::new(),
            next: Instant::now() + period,
            period,
            frames: 0,
        }
    }
    fn sent(&mut self, at: Instant) {
        self.meter.input(at);
    }
    fn frame(&mut self, at: Instant) {
        self.frames += 1;
        self.meter.frame(at);
    }
    /// Whether the server's picture reached the pane at least once.
    fn seen_frame(&self) -> bool {
        self.frames > 0
    }
    /// The reading to publish now, if this moment is due and anything was seen.
    fn due(&mut self, at: Instant) -> Option<ptsr_model::rdp::metrics::Reading> {
        if at < self.next {
            return None;
        }
        let reading = self.meter.reading_at(at);
        // A pane that showed nothing yet has nothing to report, and the next
        // period is counted from a real report, not from an empty attempt.
        if reading.frames == 0 {
            return None;
        }
        self.next = at + self.period;
        Some(reading)
    }
}
/// What the pane is told about the redirected drive of this session.
///
/// The decision uses only two measured facts: the channel's own handshake state
/// and whether the server's picture reached the pane. A folder that was
/// configured but never confirmed by the server must never look like a shared
/// disk, and a session without a folder must say nothing at all.
#[derive(Default)]
struct DriveReport {
    attached: bool,
    unconfirmed: bool,
    live: Option<DriveAccess>,
}
/// One honest line about the drive, said at most once per session and per case.
enum DriveNotice {
    /// The handshake finished: the device is announced and served.
    Attached,
    /// A frame is on screen and the channel is still not ready after it.
    Unconfirmed(&'static str),
}
impl DriveReport {
    fn update_access(&mut self, state: Option<&str>, access: DriveAccess) -> bool {
        let current = (state == Some("ready")).then_some(access);
        std::mem::replace(&mut self.live, current) != current
    }
    /// `state` is `None` when no folder was chosen: nothing was advertised, so
    /// nothing is claimed. Any state other than `ready` after the first
    /// published frame is reported once, under the state's own name.
    fn observe(&mut self, frame_seen: bool, state: Option<&'static str>) -> Option<DriveNotice> {
        let state = state?;
        if state == "ready" {
            return (!std::mem::replace(&mut self.attached, true)).then_some(DriveNotice::Attached);
        }
        // Once the handshake finished, a later packet that restarts it is not
        // turned into a second claim: a reconnect builds a fresh report anyway.
        if self.attached || !frame_seen || self.unconfirmed {
            return None;
        }
        self.unconfirmed = true;
        Some(DriveNotice::Unconfirmed(state))
    }
}
// Admission and consumption can straddle a reactivation. Check at dequeue,
// on the same thread that advances the decoder, before any effects.
fn stale_display(op: &Op, current: &ptsr_model::rdp::ScreenId) -> bool {
    match op {
        Op::Rdp((id, _)) | Op::RdpResize { screen: id, .. } | Op::RdpLayout((id, _)) => {
            id != current
        }
        _ => false,
    }
}

/// The desktop can be active before Display Control opens. Hold only the latest
/// target for this login. Replacing it must not extend the wait indefinitely.
#[derive(Clone, Copy)]
enum PendingRequest {
    Resize(u16, u16),
    Layout(LayoutSelection),
}

enum RequestOutcome {
    Waiting,
    Refused(String),
    DeliveryError,
}

#[derive(Default)]
struct PendingResize {
    target: Option<(PendingRequest, Instant)>,
    waiting: Option<Instant>,
    replacing_grid: bool,
}

impl PendingResize {
    fn consume(
        &mut self,
        op: Op,
        screen: &ptsr_model::rdp::ScreenId,
        now: Instant,
    ) -> Result<Option<crate::routing::RdpBatch>> {
        if stale_display(&op, screen) {
            return Ok(None);
        }
        match op {
            Op::Rdp((_, batch)) => return Ok(Some(batch)),
            Op::RdpResize { width, height, .. } => self.replace_resize(width, height, now),
            Op::RdpLayout((_, selection)) => self.replace_layout(*selection, now),
            _ => bail!("Incorrect RDP input type"),
        }
        Ok(None)
    }

    fn replace(&mut self, request: PendingRequest, now: Instant) {
        // A new decision after expiry gets its own window, even if the worker
        // was in a blocking read at the deadline. Allow for the 5 s UI cooldown.
        let deadline = match self.target {
            Some((_, deadline)) if now < deadline => deadline,
            _ => now + Duration::from_secs(10),
        };
        self.target = Some((request, deadline));
    }

    fn replace_resize(&mut self, width: u16, height: u16, now: Instant) {
        let request = match self.target {
            Some((PendingRequest::Layout(mut selection), deadline)) if now < deadline => {
                selection.viewport = Some((width, height));
                PendingRequest::Layout(selection)
            }
            _ => PendingRequest::Resize(width, height),
        };
        self.replace(request, now);
    }

    fn replace_layout(&mut self, selection: impl Into<LayoutSelection>, now: Instant) {
        let mut selection = selection.into();
        // Only the unsent target owns a viewport. A request already handed to
        // the writer (including a refusal) must never seed another selection.
        if selection.viewport.is_none()
            && let Some((previous, deadline)) = self.target
            && now < deadline
        {
            selection.viewport = match previous {
                PendingRequest::Resize(w, h) => Some((w, h)),
                PendingRequest::Layout(previous) => previous.viewport,
            };
        }
        self.replace(PendingRequest::Layout(selection), now);
    }

    fn clear(&mut self) {
        self.target = None;
        self.waiting = None;
        self.replacing_grid = false;
    }

    fn activated(&mut self, now: Instant, event: Option<DisplayEvent>) {
        // A server alternative or an accepted preset invalidates the old panel
        // identities. Keep an independent unsent viewport, not a stale edit.
        let changed_grid = match event {
            Some(DisplayEvent::Confirmed { .. }) => self.replacing_grid,
            Some(DisplayEvent::Refused { .. }) => false,
            Some(DisplayEvent::Alternative { .. }) | None => true,
        };
        if changed_grid
            && let Some((PendingRequest::Layout(selection), deadline)) = self.target
            && !selection.replaces_grid()
        {
            self.target = selection
                .viewport
                .map(|(w, h)| (PendingRequest::Resize(w, h), deadline));
        }
        self.reactivated(now);
    }

    fn reactivated(&mut self, now: Instant) {
        self.replacing_grid = false;
        // Only a decision already accepted by this worker while waiting
        // may follow the completed request. A spontaneous reset retires it.
        if self.waiting.take().is_none() {
            self.clear();
        } else if let Some((_, deadline)) = &mut self.target {
            *deadline = now + Duration::from_secs(10);
        }
    }

    // At most one request may await a finalization. Consume the target before
    // invoking the writer: neither refusal nor delivery failure is replayable.
    fn send_ready(
        &mut self,
        now: Instant,
        send: impl FnOnce(PendingRequest) -> RequestOutcome,
    ) -> Option<RequestOutcome> {
        if self.waiting.is_some() {
            return None;
        }
        let (request, _) = self.target.take()?;
        let outcome = send(request);
        if matches!(outcome, RequestOutcome::Waiting) {
            self.waiting = Some(now + Duration::from_secs(10));
            self.replacing_grid = matches!(request, PendingRequest::Layout(s) if s.replaces_grid());
        }
        Some(outcome)
    }

    fn flush(&mut self, desktop: &mut Desktop, lane: &Lane, now: Instant) -> Result<()> {
        if let Some(deadline) = self.waiting {
            if now >= deadline {
                self.reactivated(now);
                desktop.cancel_pending_layout();
                tell(
                    lane,
                    lane.text(
                        "Сервер не подтвердил новую схему; оставлена прежняя.",
                        "Server did not confirm the new layout; the previous one stays active.",
                    ),
                )?;
            }
            return Ok(());
        }
        let Some((request, deadline)) = self.target else {
            return Ok(());
        };
        // A reactivation or an earlier in-flight resize may already have
        // satisfied the viewport. A grid or DPI choice is never discarded.
        if matches!(request,PendingRequest::Resize(w,h) if desktop.size()==(w,h)) {
            self.target = None;
            return Ok(());
        }
        match desktop.display_control_ready() {
            Some(true) if now < deadline => {}
            Some(false) if now < deadline => return Ok(()),
            state => {
                self.clear();
                let msg = if state.is_none() {
                    lane.text("Сервер не согласовал канал Display Control. Доступно локальное масштабирование.","Display Control was not negotiated. Local scaling remains available.")
                } else {
                    lane.text(
                        "Истекло ожидание Display Control. Сохранена прежняя схема экранов.",
                        "Display Control timed out. The previous layout stays active.",
                    )
                };
                tell(lane, msg)?;
                return Ok(());
            }
        }
        let Some(outcome) = self.send_ready(now, |request| match request {
            PendingRequest::Layout(selection) => match desktop.request_selection(selection) {
                LayoutRequest::Waiting => RequestOutcome::Waiting,
                LayoutRequest::Refused(error) => {
                    RequestOutcome::Refused(error.message().to_owned())
                }
                LayoutRequest::DeliveryError => RequestOutcome::DeliveryError,
            },
            PendingRequest::Resize(width, height) => match desktop.request_resize(width, height) {
                Resize::Sent => RequestOutcome::Waiting,
                Resize::Unavailable => RequestOutcome::DeliveryError,
                Resize::Invalid(error) => RequestOutcome::Refused(error.to_string()),
            },
        }) else {
            return Ok(());
        };
        match outcome {
            RequestOutcome::Waiting => {
                tell(
                    lane,
                    lane.text(
                        "Ожидание подтверждения новой схемы…",
                        "Waiting for the server to confirm the new layout…",
                    ),
                )?;
            }
            RequestOutcome::Refused(error) => {
                tell(
                    lane,
                    format!(
                        "{} {}; {}",
                        lane.text("Новая схема отклонена:", "The new layout was refused:"),
                        error,
                        lane.text("оставлена прежняя.", "the previous layout stays active.")
                    ),
                )?;
            }
            RequestOutcome::DeliveryError => {
                if desktop.is_closed() {
                    return Ok(()); // The worker routes transport loss through cut.
                }
                tell(
                    lane,
                    lane.text(
                        "Не удалось доставить схему через Display Control; оставлена прежняя.",
                        "Could not deliver the layout over Display Control; the previous layout stays active.",
                    ),
                )?;
            }
        }
        Ok(())
    }
}

/// Automatic attempts after an established link went away. Three tries with a
/// 1-2-4 second pause cover a network blip or a service restart and then stop:
/// a longer silent loop would hide the loss and burn the server's logins.
const ATTEMPTS: u32 = 3;
/// How one connection attempt ended.
enum End {
    /// The pane or the server closed the session on purpose.
    Closed,
    /// The established link went away by itself: a bounded retry is honest.
    Lost(anyhow::Error),
    /// Nothing a retry could fix: trust, credentials, activation, cancellation.
    Stop(anyhow::Error),
}
impl From<anyhow::Error> for End {
    fn from(error: anyhow::Error) -> Self {
        Self::Stop(error)
    }
}
/// A failure of a live desktop: only a lost transport is worth another attempt.
/// A rejected login or a broken activation would fail the same way again.
fn cut(lane: &Lane, error: Failure) -> End {
    match error {
        Failure::Transport => End::Lost(failure(lane, error)),
        _ => End::Stop(failure(lane, error)),
    }
}
async fn bounded<T: Send + 'static>(
    lane: &Lane,
    socket: &StopSocket,
    mut job: JoinHandle<T>,
    limit: Duration,
) -> Result<T> {
    let mut stop = lane.stop.clone();
    tokio::select! {biased;
     _=cancelled(&mut stop)=>{socket.interrupt();let _=job.await;bail!("Closed")},
     step=timeout(limit,&mut job)=>match step {Ok(out)=>out.map_err(|_|anyhow!("RDP worker stopped")),Err(_)=>{socket.interrupt();let _=job.await;bail!(lane.text("Время подключения RDP истекло.","RDP connection timed out."))}}
    }
}
impl Peer for Desktop {
    fn withdraw(&mut self) {
        if let Some(channel) = self.clipboard_channel() {
            channel.withdraw();
        }
    }

    fn offer(&mut self, text: &str) -> Offered {
        match self.clipboard_offer(text) {
            ClipboardSend::Sent => Offered::Sent,
            ClipboardSend::Queued => Offered::Queued,
            ClipboardSend::Refused(refusal) => Offered::Refused(refusal.describe()),
            ClipboardSend::Unavailable => Offered::Unavailable,
        }
    }

    fn take(&mut self) -> Option<String> {
        self.clipboard_text()
    }
}

// Keep target and gateway prompts distinct across retries on the same pane.
fn next_request() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

// Private storage boundary. The caller owns the lock, NLA decision and prompt;
// the production source always rechecks the pinned destination in Store.
trait CredentialSource {
    fn verify_login(&mut self, lane: &Lane, login: &mut Login, fp: &str) -> Result<()>;
    fn verify_prompt(&mut self, lane: &Lane, p: &ProfileMeta, pin: Option<&str>) -> Result<()>;
    fn read_saved(&mut self, p: &ProfileMeta) -> Result<Option<SecretText>>;
}

impl CredentialSource for Store {
    fn verify_login(&mut self, lane: &Lane, login: &mut Login, fp: &str) -> Result<()> {
        trusted(lane, self, login, fp)
    }

    fn verify_prompt(&mut self, lane: &Lane, p: &ProfileMeta, pin: Option<&str>) -> Result<()> {
        if self.rdp_pin(&p.host, p.port)? != pin {
            return Err(trust_changed(lane));
        }
        saved_destination(self, p)?;
        Ok(())
    }

    fn read_saved(&mut self, p: &ProfileMeta) -> Result<Option<SecretText>> {
        Ok(self.with_transport_password(
            &p.id,
            Protocol::Rdp,
            &p.host,
            p.port,
            &p.username,
            |v| v.map(|pw| SecretText::new(pw.to_owned())),
        )?)
    }
}

// Keep the store locked only through the nonblocking bus send. A prompt queued
// behind other events must not outlive its destination, NLA policy or pin.
fn prompt_guard<'a, S: CredentialSource>(
    lane: &Lane,
    store: &'a Mutex<S>,
    profile: &ProfileMeta,
    pin: Option<&str>,
) -> Result<std::sync::MutexGuard<'a, S>> {
    let mut s = guard(store)?;
    s.verify_prompt(lane, profile, pin)?;
    Ok(s)
}

async fn credential(
    lane: &Lane,
    s: &Mutex<impl CredentialSource>,
    login: &mut Login,
    fp: &str,
) -> Result<SecretText> {
    alive(lane)?;
    let stored = {
        let mut store = guard(s)?;
        store.verify_login(lane, login, fp)?;
        alive(lane)?;
        let p = &login.profile;
        match p.rdp_options.nla {
            // Only explicit NTLM can use a saved password without a new decision.
            // Kerberos always requires fresh input; it never falls back to NTLM.
            Nla::ConfirmNtlm | Nla::KerberosOnly { .. } | Nla::SystemKerberosOnly => None,
            Nla::Ntlm => store.read_saved(p)?,
        }
    };
    let p = &login.profile;
    let secret = match stored {
        Some(secret) => secret,
        None if p.rdp_options.nla == Nla::ConfirmNtlm && p.has_password => {
            // Do not unseal the password or hold the store lock while waiting.
            let request = next_request();
            let reply = lane
                .ask_checked(
                    Expected::SavedRdpNtlm(request),
                    Event::ConfirmRdpNtlm {
                        pane: lane.id,
                        request,
                        label: login_label(p, lane.lang),
                    },
                    || prompt_guard(lane, s, p, Some(fp)),
                )
                .await?;
            if !matches!(reply, Reply::SavedRdpNtlm(id) if id == request) {
                bail!("Invalid saved RDP password approval");
            }
            // Revalidate the destination, NLA policy and leaf under the same lock
            // as the read. A removed password must not start a second prompt.
            let mut store = guard(s)?;
            store.verify_login(lane, login, fp)?;
            alive(lane)?;
            store.read_saved(&login.profile)?.ok_or_else(|| {
                anyhow!(lane.text(
                    "Сохранённый пароль удалён. Подключитесь заново.",
                    "The saved password was removed. Reconnect."
                ))
            })?
        }
        None => match lane
            .ask_checked(
                Expected::PasswordOnly,
                Event::Password {
                    pane: lane.id,
                    label: login_label(p, lane.lang),
                },
                || prompt_guard(lane, s, p, Some(fp)),
            )
            .await?
        {
            Reply::Password(secret) => secret,
            _ => bail!("Invalid RDP credential reply"),
        },
    };
    guard(s)?.verify_login(lane, login, fp)?;
    alive(lane)?;
    if secret.expose().is_empty() || secret.expose().len() > 64 * 1024 {
        bail!(lane.text(
            "Пароль RDP пуст или слишком длинный.",
            "RDP password empty or too long."
        ))
    }
    Ok(secret)
}
fn login_label(p: &ProfileMeta, lang: ptsr_model::Language) -> String {
    let target = format!("{}@{}:{}", p.username, p.host, p.port);
    match p.rdp_options.nla {
        Nla::ConfirmNtlm => {
            let consent = lang.text(
                "Продолжая, вы разрешаете NTLM только для этого входа. Для Kerberos отмените вход и измените профиль.",
                "Continuing permits NTLM for this login only. For Kerberos, cancel and edit the profile.",
            );
            format!("{target} · NLA / NTLM\n{consent}")
        }
        Nla::Ntlm => format!("{target} · NLA / NTLM"),
        #[cfg(target_os = "linux")]
        Nla::SystemKerberosOnly => {
            let consent = lang.text(
                "Только для данного входа вы разрешаете системный выбор KDC и передачу введённого пароля проверенному серверу через CredSSP. Без NTLM.",
                "You authorize system KDC selection and delegation of the entered password to the verified server via CredSSP for this login only. No NTLM fallback.",
            );
            format!("Kerberos-only · MIT GSSAPI\n{consent}\n{target}")
        }
        #[cfg(not(target_os = "linux"))]
        Nla::SystemKerberosOnly => {
            let consent = lang.text(
                "Продолжая, вы разрешаете Windows выбрать KDC для Kerberos только для данного входа. Переход на NTLM запрещён.",
                "Continuing permits Windows to select the Kerberos KDC for this login only. NTLM fallback is disabled.",
            );
            format!("Kerberos-only · Windows SSPI\n{consent}\n{target}")
        }
        Nla::KerberosOnly { kdc_port } => {
            let consent = lang.text(
                "Продолжая, вы разрешаете запрос к этому KDC только для данного входа.",
                "Continuing authorizes this KDC for this login only.",
            );
            format!("Kerberos-only · KDC 127.0.0.1:{kdc_port}\n{consent}\n{target}")
        }
    }
}

fn pin_unchanged(prior: Option<&str>, current: Option<&str>, leaf: &str) -> bool {
    current == prior && prior.is_none_or(|pin| pin == leaf)
}

fn nla_transport<T>(
    lane: &Lane,
    mode: Nla,
    host: &str,
    user: &str,
    connect: impl FnOnce() -> T,
) -> Result<T> {
    alive(lane)?;
    if !mode.valid_for(host, user) {
        bail!(lane.text(
            "Kerberos: нужны полное DNS-имя, пользователь@ДОМЕН и допустимые параметры профиля. NTLM отключён.",
            "Kerberos requires a DNS FQDN, user@REALM and valid profile settings. NTLM is disabled."
        ));
    }
    if matches!(mode, Nla::KerberosOnly { .. }) {
        bail!(lane.text(
            "Для заданного локального KDC нет системного провайдера Kerberos. Вход остановлен без перехода на NTLM.",
            "There is no system Kerberos provider for the specified local KDC. Login stopped without NTLM fallback."
        ));
    }
    if mode == Nla::SystemKerberosOnly && !ptsr_rdp::session::system_kerberos_available() {
        bail!(lane.text(
            "В этой сборке нет системного провайдера Kerberos для NLA. Вход остановлен без перехода на NTLM.",
            "This build has no system Kerberos provider for NLA. Login stopped without NTLM fallback."
        ));
    }
    Ok(connect())
}

/// A trust decision and cancellation source belong to exactly one attempt.
struct NlaAttempt<'a> {
    lane: &'a Lane,
    mode: Nla,
}

impl<'a> NlaAttempt<'a> {
    fn trusted(lane: &'a Lane, mode: Nla, decision: Result<()>) -> Result<Self> {
        decision?;
        alive(lane)?;
        Ok(Self { lane, mode })
    }

    fn open<T>(&self, start: impl FnOnce() -> T) -> Result<T> {
        alive(self.lane)?;
        Ok(start())
    }

    #[cfg(test)]
    async fn publish(self, confirmed: ptsr_rdp::Protocol) -> Result<(Screen, Arc<NlaPackage>)> {
        self.publish_ready(confirmed, |_| {}).await
    }

    async fn publish_ready(
        self,
        confirmed: ptsr_rdp::Protocol,
        before_publish: impl FnOnce(&Screen),
    ) -> Result<(Screen, Arc<NlaPackage>)> {
        alive(self.lane)?;
        if !matches!(
            (self.mode, confirmed),
            (
                Nla::KerberosOnly { .. } | Nla::SystemKerberosOnly,
                ptsr_rdp::Protocol::Kerberos
            ) | (Nla::Ntlm | Nla::ConfirmNtlm, ptsr_rdp::Protocol::Ntlm)
        ) {
            return Err(failure(self.lane, Failure::Unconfirmed));
        }
        publish_screen(self.lane, confirmed, before_publish).await
    }
}

/// Publish the confirmed mechanism with the screen, returning the session's
/// strong owner of that mechanism. The status event precedes the screen.
#[cfg(test)]
async fn publish_activation(
    lane: &Lane,
    mechanism: ptsr_rdp::Protocol,
) -> Result<(Screen, Arc<NlaPackage>)> {
    publish_screen(lane, mechanism, |_| {}).await
}

async fn publish_screen(
    lane: &Lane,
    mechanism: ptsr_rdp::Protocol,
    before_publish: impl FnOnce(&Screen),
) -> Result<(Screen, Arc<NlaPackage>)> {
    let package = Arc::new(match mechanism {
        ptsr_rdp::Protocol::Ntlm => NlaPackage::Ntlm,
        ptsr_rdp::Protocol::Kerberos => NlaPackage::Kerberos,
    });
    let screen = Screen::activated(&package);
    before_publish(&screen);
    lane.connected().await?;
    lane.publish(Event::RdpScreen {
        pane: lane.id,
        screen: screen.clone(),
    })
    .await?;
    Ok((screen, package))
}
/// What the login may do with the disk of this profile, decided from the recorded
/// grant alone and always before the first socket byte leaves.
pub(crate) enum Admission {
    /// The profile may not connect at all: the folder it was allowed to share is gone.
    Refuse(&'static str),
    /// The login may proceed; the disk is offered only when a folder still exists.
    Login {
        share: Option<ptsr_rdp::session::rdpdr::Drive>,
    },
}

/// No grant is not a refusal: the profile logs in without a disk. A grant whose
/// folder is missing or is not a directory refuses the login, because silently
/// dropping the disk would hide that the shared folder is gone.
fn admit(granted: Option<std::path::PathBuf>, dos_name: &str) -> Admission {
    let Some(root) = granted else {
        return Admission::Login { share: None };
    };
    match ptsr_rdp::session::rdpdr::Drive::new(root, dos_name) {
        Ok(share) => Admission::Login { share: Some(share) },
        Err(_) => {
            Admission::Refuse("The RDP drive folder is unavailable. Choose the folder again.")
        }
    }
}

fn file_unavailable(lane: &Lane) -> anyhow::Error {
    anyhow!(lane.text(
        "Файл для диска RDP недоступен. Выберите файл заново или отзовите доступ.",
        "The RDP file is unavailable. Choose it again or revoke access."
    ))
}

fn check_drive(lane: &Lane, login: &Login) -> Result<()> {
    if login.profile.rdp_options.rd_gateway.is_some()
        && let Some((path, DriveAccess::SingleFile)) = &login.disk
    {
        // Validate the path before networking, but do not acquire a readable
        // handle while gateway policy and target consent are still unknown.
        ptsr_rdp::session::rdpdr::Drive::check_single_file(path)
            .map_err(|_| file_unavailable(lane))?;
    } else {
        prepare_drive(lane, login)?;
    }
    Ok(())
}

fn prepare_drive(lane: &Lane, login: &Login) -> Result<Option<ptsr_rdp::session::rdpdr::Drive>> {
    let share = match login.disk.clone() {
        Some((path, DriveAccess::SingleFile)) => {
            let drive = ptsr_rdp::session::rdpdr::Drive::single_file(path, RDP_SHARE_DOS_NAME)
                .map_err(|_| file_unavailable(lane))?;
            Some(drive)
        }
        Some((root, DriveAccess::ReadOnlyFolder)) => Some(
            ptsr_rdp::session::rdpdr::Drive::read_only_folder(root, RDP_SHARE_DOS_NAME).map_err(
                |_| {
                    anyhow::anyhow!(lane.text(
                        "Каталог для диска RDP недоступен. Выберите папку заново.",
                        "The RDP drive folder is unavailable. Choose the folder again."
                    ))
                },
            )?,
        ),
        folder @ (None | Some((_, DriveAccess::WritableFolder))) => {
            match admit(folder.map(|(root, _)| root), RDP_SHARE_DOS_NAME) {
                Admission::Login { share } => share,
                Admission::Refuse(message) => bail!(lane.text(
                    "Каталог для диска RDP недоступен. Выберите папку заново.",
                    message
                )),
            }
        }
    };
    // A writable drive canonicalizes its root on open. Do not follow a
    // replacement directory link to a different root than the one granted.
    if let (Some(drive), Some((root, DriveAccess::WritableFolder))) = (&share, &login.disk)
        && drive.root() != root
    {
        bail!(lane.text(
            "Путь к папке RDP изменился. Выберите папку заново.",
            "The RDP folder path changed. Choose the folder again."
        ));
    }
    Ok(share)
}

async fn ask_trust(
    lane: &Lane,
    store: &SharedStore,
    login: &mut Login,
    fp: &str,
    name_mismatch: bool,
    prior: Option<&str>,
) -> Result<()> {
    let p = &login.profile;
    match prior {
        Some(v) if v != fp => bail!("RDP certificate changed"),
        Some(_) => {}
        None => {
            let ans = lane
                .ask_checked(
                    Expected::Trust(fp.to_owned()),
                    Event::Trust {
                        name_mismatch,
                        pane: lane.id,
                        host: p.host.clone(),
                        port: p.port,
                        fingerprint: fp.to_owned(),
                    },
                    || prompt_guard(lane, store, p, None),
                )
                .await?;
            if !matches!(ans, Reply::Trust { accept: true, .. }) {
                bail!(lane.text(
                    "Сертификат RDP не принят. Вход отменён.",
                    "RDP certificate not trusted. Login cancelled."
                ));
            }
        }
    }
    alive(lane)?;
    let s = guard(store)?;
    login.refresh(&s)?;
    let p = &login.profile;
    alive(lane)?;
    if !pin_unchanged(prior, s.rdp_pin(&p.host, p.port)?, fp) {
        return Err(trust_changed(lane));
    }
    Ok(())
}

fn pin_trust(
    lane: &Lane,
    store: &SharedStore,
    login: &mut Login,
    fp: &str,
    prior: Option<&str>,
) -> Result<()> {
    let mut s = guard(store)?;
    login.refresh(&s)?;
    let p = &login.profile;
    alive(lane)?;
    if !pin_unchanged(prior, s.rdp_pin(&p.host, p.port)?, fp) {
        return Err(trust_changed(lane));
    }
    s.pin_rdp_leaf(&p.host, p.port, fp)?;
    login.pin = Some(fp.to_owned());
    Ok(())
}

#[cfg(test)]
async fn show(
    lane: &Lane,
    policy: &mut Policy,
    stops: &Stops,
    layout: Option<Layout>,
) -> Result<Screen> {
    let screen = Screen::default();
    if let Some(layout) = layout {
        screen.replace_layout(layout);
    }
    stops.display.activate(screen.id());
    lane.connected().await?;
    policy.settled();
    lane.publish(Event::RdpScreen {
        pane: lane.id,
        screen: screen.clone(),
    })
    .await?;
    Ok(screen)
}

/// The post-login boundary consumes the prepared grant before any DVC CREATE.
#[cfg(any(windows, target_os = "linux"))]
fn install_usb<'a>(
    binding: Option<ptsr_rdp::session::peripheral::DesktopBinding>,
    target: impl Into<ptsr_rdp::session::peripheral::InstallTarget<'a>>,
) -> Result<(), ptsr_model::rdp::peripheral::Refusal> {
    if let Some(binding) = binding {
        binding.install(target)?;
    }
    Ok(())
}

fn peripheral_error(lane: &Lane, refusal: ptsr_model::rdp::peripheral::Refusal) -> anyhow::Error {
    use ptsr_model::rdp::peripheral::Refusal;
    anyhow!(match refusal {
        Refusal::Unavailable => lane.text(
            "Устройство больше не предлагается адаптером периферии.",
            "The peripheral adapter no longer offers this device.",
        ),
        Refusal::Mismatch => lane.text(
            "Описание устройства не совпадает с выданным разрешением.",
            "The device descriptor does not match its permission.",
        ),
        Refusal::Revoked => lane.text(
            "Разрешение на устройство уже отозвано.",
            "The device permission was already revoked.",
        ),
        Refusal::Unsupported => lane.text(
            "Адаптер не предоставляет стандартный канал RDP для этого устройства.",
            "The adapter has no standard RDP transport for this device.",
        ),
        Refusal::Denied => lane.text(
            "Адаптер отклонил устройство.",
            "The adapter denied the device.",
        ),
        Refusal::ServerDenied => lane.text(
            "Сервер отклонил устройство или не объявил поддержку SCARD.",
            "The server denied the device or omitted SCARD support.",
        ),
        Refusal::AdapterError => lane.text(
            "Адаптер периферии завершил устройство с ошибкой.",
            "The peripheral adapter failed the device.",
        ),
        Refusal::Policy => lane.text(
            "Политика запрещает этот тип периферии.",
            "Policy forbids this peripheral kind.",
        ),
    })
}

// Persistence boundary. The stored destination must still match after prompts.
trait TargetStore {
    fn current(&mut self) -> Result<(Option<ptsr_model::rdp::gateway::Gateway>, Option<String>)>;
    fn remember(&mut self, lane: &Lane, fp: &str) -> Result<()>;
}

struct SavedTarget<'a> {
    store: &'a SharedStore,
    login: &'a mut Login,
}

impl TargetStore for SavedTarget<'_> {
    fn current(&mut self) -> Result<(Option<ptsr_model::rdp::gateway::Gateway>, Option<String>)> {
        let store = guard(self.store)?;
        self.login.refresh(&store)?;
        let p = &self.login.profile;
        let current = store.rdp_pin(&p.host, p.port)?;
        if current != self.login.pin.as_deref() {
            bail!("Доверие к RDP изменилось / RDP trust changed");
        }
        Ok((p.rdp_options.rd_gateway, current.map(str::to_owned)))
    }

    fn remember(&mut self, lane: &Lane, fp: &str) -> Result<()> {
        if self.login.pin.is_some() {
            return Err(trust_changed(lane));
        }
        pin_trust(lane, self.store, self.login, fp, None)
    }
}

// None denotes a retryable direct TCP failure only. A selected gateway
// never enters the direct branch, even on refusal or cancellation.
#[cfg(test)]
async fn connect_target<F>(
    lane: &Lane,
    p: &ProfileMeta,
    store: &mut impl TargetStore,
    backend: Arc<dyn gateway::Backend>,
    direct: impl FnOnce(String, u16) -> F,
) -> Result<Option<(StopSocket, peer::Candidate, String)>>
where
    F: Future<Output = std::io::Result<tokio::net::TcpStream>>,
{
    connect_with_mode(lane, p, store, backend, direct, false).await
}

async fn connect_with_mode<F>(
    lane: &Lane,
    p: &ProfileMeta,
    store: &mut impl TargetStore,
    backend: Arc<dyn gateway::Backend>,
    direct: impl FnOnce(String, u16) -> F,
    card_login: bool,
) -> Result<Option<(StopSocket, peer::Candidate, String)>>
where
    F: Future<Output = std::io::Result<tokio::net::TcpStream>>,
{
    let host = p.host.clone();
    let warn_ip = !p.rdp_options.strict_name && !p.rdp_options.nla.requires_kerberos();
    connect_routed(
        lane,
        p,
        store,
        backend,
        move |link, known| {
            use gateway::InspectFault;
            use ptsr_rdp::Error;
            let candidate = (if card_login {
                peer::inspect_card_channel(link, host, known)
            } else {
                peer::inspect_channel(link, host, known, warn_ip)
            })
            .map_err(|e| match e {
                Error::Io(_) => InspectFault::Channel("I/O"),
                Error::ServerRefused(code) => InspectFault::TargetRefused(code),
                Error::NlaRequired => InspectFault::TargetMode,
                Error::CertificateRejected(ref err) => {
                    InspectFault::Certificate(peer::CertIssue::classify(err))
                }
                Error::Tls(_) | Error::InvalidPin | Error::UnsupportedKey => {
                    InspectFault::Target("TLS")
                }
                _ => InspectFault::Target("RDP"),
            })?;
            let cert = gateway::TargetCertificate {
                fingerprint: candidate.fingerprint().to_owned(),
                name_mismatch: candidate.name_mismatch(),
            };
            Ok((candidate, cert))
        },
        |store| connect_direct(lane, p, store, direct, card_login),
    )
    .await
}

async fn connect_routed<'a, T: Send + 'static, S: TargetStore, F>(
    lane: &Lane,
    p: &ProfileMeta,
    store: &'a mut S,
    backend: Arc<dyn gateway::Backend>,
    inspect: impl FnOnce(
        peer::Channel,
        Option<String>,
    ) -> Result<(T, gateway::TargetCertificate), gateway::InspectFault>
    + Send
    + 'static,
    direct: impl FnOnce(&'a mut S) -> F,
) -> Result<Option<(StopSocket, T, String)>>
where
    F: Future<Output = Result<Option<(StopSocket, T, String)>>>,
{
    nla_transport(lane, p.rdp_options.nla, &p.host, &p.username, || ())?;
    if let Some(route) = p.rdp_options.rd_gateway {
        return gateway::establish(lane, route, &p.host, p.port, store, backend, inspect)
            .await
            .map(Some);
    }
    direct(store).await
}

async fn connect_direct<F>(
    lane: &Lane,
    p: &ProfileMeta,
    store: &mut impl TargetStore,
    direct: impl FnOnce(String, u16) -> F,
    card_login: bool,
) -> Result<Option<(StopSocket, peer::Candidate, String)>>
where
    F: Future<Output = std::io::Result<tokio::net::TcpStream>>,
{
    let (route, prior) = store.current()?;
    if route.is_some() {
        return Err(gateway::Fault::RouteChanged.into_error(lane));
    }
    let mut stop = lane.stop.clone();
    let host = p.host.clone();
    let port = p.port;
    let known = prior.clone();
    let warn_ip = !p.rdp_options.strict_name && !p.rdp_options.nla.requires_kerberos();
    let opened = tokio::select! {
        biased;
        _ = cancelled(&mut stop) => bail!("Closed"),
        result = timeout(Duration::from_secs(8), direct(host.clone(), port)) => result,
    };
    let Some(stream) = opened.ok().and_then(Result::ok) else {
        return Ok(None);
    };
    let stream = stream.into_std()?;
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    let socket = StopSocket::Direct(stream.try_clone()?, Arc::default());
    let inspect = task::spawn_blocking(move || {
        if card_login {
            peer::inspect_card_channel(peer::Channel::new(Box::new(stream)), host, known)
        } else {
            peer::inspect_with_ip_warning(stream, host, known, warn_ip)
        }
    });
    let candidate = bounded(
        lane,
        &socket,
        inspect,
        Duration::from_secs(18),
    )
    .await?
    .map_err(|e| {
        use ptsr_rdp::Error::*;
        anyhow!(match e {
            CertificateRejected(ref e) => match peer::CertIssue::classify(e) {
                peer::CertIssue::Name =>lane.text("Адрес подключения не указан в сертификате RDP (SAN). Укажите проверенное DNS-имя в поле «Удалённый хост» либо используйте сертификат с нужным IP. Пароль не отправлялся.","The RDP certificate does not cover the connection address (SAN). Set the verified DNS name in Remote host or use a certificate covering the IP. No password was sent."),
                peer::CertIssue::Expired =>lane.text("Срок действия сертификата RDP истёк. Проверьте часы и сертификат сервера. Пароль не отправлялся.","The RDP certificate has expired. Check the clock and server certificate. No password was sent."),
                peer::CertIssue::NotYetValid=>lane.text("Сертификат RDP ещё не вступил в силу. Проверьте часы и дату начала действия. Пароль не отправлялся.","The RDP certificate is not yet valid. Check the clock and validity dates. No password was sent."),
                peer::CertIssue::Changed=>lane.text("Сертификат RDP отличается от ранее закреплённого. Сверьте замену с администратором. Пароль не отправлялся.","The RDP certificate differs from the pinned certificate. Verify the change with the administrator. No password was sent."),
                peer::CertIssue::Other=>lane.text("Сертификат RDP не прошёл проверку подлинности. Проверьте цепочку, подпись и назначение сертификата. Пароль не отправлялся.","RDP certificate validation failed. Check the chain, signature and certificate usage. No password was sent."),
            },
            InvalidPin=>lane.text("Некорректное имя сервера или формат сертификата RDP. Пароль не отправлялся.","Invalid server name or RDP certificate encoding. No password was sent."),
            UnsupportedKey => lane.text(
                "Эта версия поддерживает сертификаты RDP с ключом RSA.",
                "This preview supports RSA RDP certificates."
            ),
            NlaRequired | ServerRefused(_) if card_login => lane.text("Сервер не согласовал Restricted Admin и NLA. Повтора с паролем нет.", "Restricted Admin and NLA were not negotiated. No password retry."),
            NlaRequired | ServerRefused(_) => lane.text(
                "Сервер не согласовал поддерживаемый режим NLA (HYBRID).",
                "The server did not negotiate the supported NLA mode (HYBRID)."
            ),
            _ => lane.text(
                "Не удалось проверить защищённое соединение RDP.",
                "Could not establish the verified RDP connection."
            ),
        })
    })?;
    alive(lane)?;
    let current = store.current()?;
    if current.0.is_some() {
        bail!(lane.text(
            "Маршрут RDP изменился. Требуется новое явное подключение.",
            "RDP route changed. A new explicit connection is required."
        ));
    }
    check_pin(lane, current.1.as_deref(), prior.as_deref())?;
    let fp = candidate.fingerprint().to_owned();
    Ok(Some((socket, candidate, fp)))
}

/// One connection attempt from the first byte to the last frame. Every attempt
/// uses a fresh transport, certificate check and login. A retry never reuses a channel.
async fn session(
    lane: &Lane,
    store: SharedStore,
    login: &mut Login,
    ops: Arc<Mutex<mpsc::Receiver<Op>>>,
    policy: &mut Policy,
    pcm: &crate::PcmFactory,
    grant: Option<crate::LoginGrant>,
) -> Result<End> {
    // Capture intent before taking the one-shot grant. A deferred adapter
    // must never qualify for the gateway's display-only exception.
    let no_resource_requested = grant.as_ref().is_none_or(|g| matches!(g, crate::LoginGrant::Resources(b)
        if b.files.is_none() && b.print.is_none() && b.card.is_none() && b.audio.is_none() && !b.drive && !b.text));
    let mut grant = grant;
    // Both actions consume one explicit grant before the profile login. Neither
    // enters Restricted Admin, password lookup or the gateway selector.
    #[cfg(all(windows, target_arch = "x86_64"))]
    if let Some(crate::LoginGrant::WindowsCard(g)) = grant.as_mut()
        && g.sign_in() == ptsr_model::rdp::card::SignIn::OrdinaryCertificate
    {
        if g.is_windows_session() {
            return card::win_session::run(lane, &store, login, g).await;
        }
        return Err(card::ordinary::check(lane, &store, login, g).await);
    }
    let card_login = card::plan(card::requested(grant.as_ref()), &login.profile)?;
    let peripheral = admission::Peripheral::admit(lane, &login.profile, &mut grant).await?;
    #[cfg(test)]
    if let Some(probe) = &login.stops.probe {
        return p7_display_delivery::attempt(probe, lane, ops, policy, &login.stops).await;
    }
    if login.profile.username.trim().is_empty() {
        bail!(lane.text(
            "Укажите пользователя в профиле RDP.",
            "Set a username in the RDP profile."
        ));
    }
    let prior = {
        let s = guard(&store)?;
        login.refresh(&s)?;
        let p = &login.profile;
        if s.rdp_pin(&p.host, p.port)? != login.pin.as_deref() {
            return Err(trust_changed(lane));
        }
        login.pin.clone()
    };
    if login.disk.is_some() && matches!(grant, Some(crate::LoginGrant::Reader(_))) {
        bail!(lane.text(
            "Для виртуального считывателя нужен профиль без диска RDP.",
            "The virtual reader requires a profile without a redirected drive."
        ));
    }
    // Refuse a missing resource before opening a socket. Do not retain this
    // drive across prompts: its authority or the resource itself may change.
    check_drive(lane, login)?;
    let mut profile = login.profile.clone();
    if card_login {
        profile.rdp_options.nla = Nla::SystemKerberosOnly;
    }
    if login.stops.text.load(std::sync::atomic::Ordering::Acquire) {
        profile.rdp_options.clipboard = Default::default();
    }
    let display_only = (profile.rdp_options.rd_gateway.is_some()
        && no_resource_requested
        && login.disk.is_none()
        && !profile.rdp_options.clipboard.advertised())
    .then(|| Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let connected = connect_with_mode(
        lane,
        &profile,
        &mut SavedTarget {
            store: &store,
            login,
        },
        gateway::for_profile(lane, &profile, display_only.clone())?,
        |host, port| tokio::net::TcpStream::connect((host, port)),
        card_login,
    )
    .await?;
    let Some((socket, candidate, fp)) = connected else {
        return Ok(End::Lost(anyhow!(lane.text(
            "Не удалось соединиться с RDP-сервером.",
            "Could not connect to the RDP server."
        ))));
    };
    // The gateway's inspected target already completed the addressed trust
    // prompt. Re-check the saved binding on the same connection before NLA.
    let via_gateway = matches!(&socket, StopSocket::Gateway(..));
    let decision = if via_gateway {
        let s = guard(&store)?;
        trusted(lane, &s, login, &fp)
    } else {
        ask_trust(
            lane,
            &store,
            login,
            &fp,
            candidate.name_mismatch(),
            prior.as_deref(),
        )
        .await
    };
    let attempt = NlaAttempt::trusted(lane, profile.rdp_options.nla, decision)?;
    let verified = candidate
        .approve(&fp)
        .map_err(|_| anyhow!("RDP certificate approval mismatch"))?
        .with_cancellation(socket.cancellation().clone());
    if !via_gateway {
        pin_trust(lane, &store, login, &fp, prior.as_deref())?;
    }
    lane.publish(lane.state(Stage::Authenticating, String::new()))
        .await?;
    if let Some(g) = card::requested(grant.as_ref()) {
        card::plan(Some(g), &login.profile)?;
    }
    let identity = if card_login {
        #[cfg(not(windows))]
        {
            return Err(failure(lane, Failure::ProviderUnavailable));
        }
        #[cfg(windows)]
        {
            trusted(lane, &*guard(&store)?, login, &fp)?;
            let chosen = card::select(lane, &socket, &profile).await?;
            trusted(lane, &*guard(&store)?, login, &fp)?;
            chosen
        }
    } else {
        card::Identity::Standard(credential(lane, &store, login, &fp).await?)
    };
    if let Some(g) = card::requested(grant.as_ref()) {
        card::plan(Some(g), &login.profile)?;
    }
    // Enforce display-only before constructing any device or opening P:.
    let restricted = display_only
        .as_ref()
        .is_some_and(|g| g.load(std::sync::atomic::Ordering::Acquire));
    if restricted && (!no_resource_requested || peripheral.is_some() || login.disk.is_some()) {
        return Err(gateway::Fault::PolicyUnsupported.into_error(lane));
    }
    let mut binding = match peripheral {
        Some(device) => Some(
            device
                .activate(&attempt, &socket, &store, login, &fp)
                .await?,
        ),
        None => None,
    };
    alive(lane)?;
    let share = prepare_drive(lane, login)?;
    // This is the grant used by prepare_drive after all retry restrictions.
    // Never re-read the profile to describe an already running session.
    let mut disk = login.disk.clone();
    // Freeze the same permissions for channel negotiation and the local bridge.
    let mut p = login.profile.clone();
    // Only the one login that answered the explicit NTLM prompt is authorized.
    // Reconnect starts from the original profile, not from this local copy.
    if card_login {
        p.rdp_options.nla = Nla::SystemKerberosOnly;
    } else if p.rdp_options.nla == Nla::ConfirmNtlm {
        p.rdp_options.nla = Nla::Ntlm;
    }
    let stops = login.stops.clone();
    if stops.text.load(std::sync::atomic::Ordering::Acquire) {
        p.rdp_options.clipboard = Default::default();
    }
    let clipboard = p.rdp_options.clipboard;
    use ptsr_rdp::session::{Audio, Rdpdr};
    let mut files = None;
    let (device, audio) = if restricted {
        // Recheck the effective settings after both trust and credential
        // prompts, including an empty ConnectResources bundle. Never call
        // a PCM factory or construct a channel for a restricted attempt.
        if clipboard.advertised() {
            return Err(gateway::Fault::PolicyUnsupported.into_error(lane));
        }
        (None, None)
    } else if let Some(binding) = &mut binding {
        // A USB-only binding has no RDPDR. Neither kind falls through to PCM.
        (binding.take_rdpdr(), None)
    } else {
        match grant {
            Some(crate::LoginGrant::Resources(bundle)) => {
                let crate::ResourceGrant {
                    files: link,
                    print,
                    audio,
                    card,
                    ..
                } = *bundle;
                files = link;
                let device = if let Some(g) = card {
                    if g.card_login() {
                        bail!("Incompatible RDP device selection");
                    }
                    let device = card::bind(g, &socket)?.context("Missing card grant")?;
                    Some(
                        device
                            .with_resources(share, print)
                            .context("Invalid device set")?,
                    )
                } else if let Some(sink) = print {
                    Some(Rdpdr::printer_with_drive(sink, share))
                } else {
                    share.map(Rdpdr::new)
                };
                (device, audio)
            }
            Some(crate::LoginGrant::WindowsCard(g)) => (card::bind(g, &socket)?, None),
            Some(crate::LoginGrant::FileClip(link)) => {
                files = Some(link);
                (share.map(Rdpdr::new), None)
            }
            Some(crate::LoginGrant::Reader(source)) => (Some(Rdpdr::reader(source)), None),
            Some(crate::LoginGrant::Printer(sink)) => {
                (Some(Rdpdr::printer_with_drive(sink, share)), None)
            }
            Some(crate::LoginGrant::Audio(audio)) => (share.map(Rdpdr::new), Some(audio)),
            Some(crate::LoginGrant::Peripheral { .. }) => {
                bail!("peripheral consent was not admitted")
            }
            None => (share.map(Rdpdr::new), pcm(lane.id, &p).map(Audio::Playback)),
        }
    };
    let nla = p.rdp_options.nla;
    let user = p.username;
    let cancel = lane.stop.clone();
    let login = attempt.open(|| {
        task::spawn_blocking(move || {
            if *cancel.borrow() {
                return Err(Failure::Cancelled);
            }
            match identity {
                card::Identity::Standard(secret) => Desktop::login_with_file_clip(
                    verified,
                    &user,
                    secret,
                    p.resolution,
                    p.rdp_options,
                    (device, audio),
                    files,
                ),
                #[cfg(windows)]
                card::Identity::Windows(card) => Desktop::login_with_card(
                    verified,
                    &user,
                    card,
                    p.resolution,
                    p.rdp_options,
                    device,
                ),
            }
        })
    })?;
    let mut desktop = bounded(lane, &socket, login, Duration::from_secs(25))
        .await?
        .map_err(|e| target_login_error(lane, nla, via_gateway, e))?;
    #[cfg(any(windows, target_os = "linux"))]
    install_usb(binding, &mut desktop).map_err(|reason| anyhow!(reason))?;
    let layout = desktop.layout();
    let (screen, _active_package) = attempt
        .publish_ready(desktop.mechanism(), |screen| {
            screen.replace_layout(layout);
            stops.display.activate(screen.id());
        })
        .await?;
    // A login that reached the desktop resets the automatic retry budget.
    policy.settled();
    // Report this login's policy even when no clipboard channel was requested.
    let pane = lane.id;
    let text_access = move |ready| Event::RdpTextAccess {
        pane,
        policy: clipboard,
        ready,
    };
    lane.publish(text_access(false)).await?;
    let own = lane.clone();
    let shared = ops;
    // The grant page is keyed by profile, not by pane: the same row it reads is
    // the row a session redirects.
    let profile = p.id.clone();
    active_worker(lane, socket, move || {
        // The single input receiver is shared with the pane for the whole link:
        // input typed while reconnecting is dropped, never replayed after login.
        let mut ops = shared
            .lock()
            .map_err(|_| anyhow!("RDP input channel poisoned"))?;
        let mut resize = PendingResize::default();
        let mut last_screen = screen.id();
        if restricted {
            tell(
                &own,
                own.text(
                    "RD Gateway: только экран и ввод. Перенаправление ресурсов отключено.",
                    "RD Gateway: display and input only. Resource redirection is off.",
                ),
            )?;
        }
        let initial_layout = desktop.layout();
        if p.rdp_options.dual_monitor || initial_layout.len() > 1 {
            let (w, h) = desktop.size();
            let count = initial_layout.len();
            let primary = initial_layout.primary().map_or(1, |panel| panel.id);
            tell(
                &own,
                own.text(
                    &format!("Схема подтверждена: {count}, {w} × {h}, основной #{primary}. DPI запрошен, не подтверждён."),
                    &format!("Layout confirmed: {count} displays, {w} × {h}, primary #{primary}. DPI requested, not confirmed."),
                ),
            )?;
        }
        // The redirected disk is reported only from the channel's own handshake
        // state and from a frame that actually arrived: a session with no drive
        // never produces a claim, and a drive the server did not confirm is
        // named as not confirmed instead of being passed off as attached.
        let mut drive = DriveReport::default();
        // Clipboard text crosses the wire only while the profile allows it; the
        // local buffer is read at a fixed period, never per frame.
        let mut text_ready = false;
        let mut bridge = clipboard.advertised().then(|| Bridge::new(clipboard));
        let mut local = System;
        // Numbers come from events that happened: a published frame and a sent
        // input. Nothing here estimates what the server did not send.
        let mut cadence = Cadence::new(Duration::from_secs(1));
        active_loop(&own, || {
            for _ in 0..8 {
                match ops.try_recv() {
                    Ok(op) => {
                        let Some(batch) = resize.consume(op, &last_screen, Instant::now())? else {
                            continue;
                        };
                        if let Err(e) = desktop.input_from(batch.source, &batch.events) {
                            return Ok(Some(cut(&own, e)));
                        }
                        cadence.sent(Instant::now());
                    }
                    Err(mpsc::error::TryRecvError::Disconnected) => return Ok(Some(End::Closed)),
                    Err(mpsc::error::TryRecvError::Empty) => break,
                }
            }
            if *own.stop.borrow() {
                return Ok(Some(End::Closed));
            }
            // The same worker dispatches all IRPs. Drop handles and stop reporting
            // the granted mode before acknowledging the cut to the pane.
            if disk.is_some() && stops.drive.load(std::sync::atomic::Ordering::Acquire) {
                if let Some(channel) = desktop.drive_channel() {
                    channel.stop_drive();
                }
                disk = None;
                own.bus
                    .emit_blocking(Event::RdpDriveAccess { pane, access: None }, &own.stop)?;
                tell(
                    &own,
                    own.text(
                        "Доступ к диску P: в этой панели отключён.",
                        "Drive P: access is off in this pane.",
                    ),
                )?;
            }
            // A revoked printer grant stops the PRN1 device before the server
            // can open it; the drive and clipboard of this channel stay as granted.
            if stops.printer.load(std::sync::atomic::Ordering::Acquire) {
                desktop.stop_printer();
            }
            // Serialize revocation with both protocol replies and local polling.
            // Never report "off" while an old offer can still be served.
            if bridge.is_some() && stops.text.load(std::sync::atomic::Ordering::Acquire) {
                if let Some(channel) = desktop.clipboard_channel() {
                    channel.stop_text();
                }
                bridge = None;
                own.bus.emit_blocking(
                    Event::RdpTextAccess {
                        pane,
                        policy: Default::default(),
                        ready: false,
                    },
                    &own.stop,
                )?;
            }
            desktop.poll_file_clip();
            resize.flush(&mut desktop, &own, Instant::now())?;
            let step = match advance_live(&own, desktop.is_closed(), || desktop.advance(&screen)) {
                Ok(step) => step,
                Err(end) => return Ok(Some(end)),
            };
            // Every activation boundary rotates the Screen generation. Renew the
            // input gate before republishing so old operations cannot retarget.
            let current_screen = screen.id();
            let display_event = desktop.take_display_event();
            if current_screen != last_screen {
                last_screen = current_screen;
                stops.display.activate(current_screen);
                resize.activated(Instant::now(), display_event);
                own.bus.emit_blocking(
                    Event::RdpScreen {
                        pane,
                        screen: screen.clone(),
                    },
                    &own.stop,
                )?;
            }
            if let Some(event) = display_event {
                match event {
                    DisplayEvent::Alternative { layout } => {
                        let (w, h) = layout.size();
                        let n = layout.len();
                        tell(&own, own.text(
                            &format!("Сервер применил другую схему: {n} панелей, {w} × {h}. DPI неизвестен."),
                            &format!("Server applied another layout: {n} displays, {w} × {h}. DPI unknown."),
                        ))?;
                    }
                    DisplayEvent::Confirmed { layout, .. } => {
                        let (w, h) = desktop.size();
                        let primary = layout.primary().map_or(1, |panel| panel.id);
                        tell(
                            &own,
                            own.text(
                                &format!(
                                    "Схема подтверждена: {} панелей, {w} × {h}, основная #{primary}. DPI запрошен, не подтверждён.",
                                    layout.len()
                                ),
                                &format!(
                                    "Layout confirmed: {} displays, {w} × {h}, primary #{primary}. DPI requested, not confirmed.",
                                    layout.len()
                                ),
                            ),
                        )?;
                    }
                    DisplayEvent::Refused { reason, .. } => {
                        tell(
                            &own,
                            own.text(
                                &format!(
                                    "Сервер не подтвердил схему ({}). Оставлена прежняя: {} панелей.",
                                    reason.message(),
                                    desktop.layout().len()
                                ),
                                &format!(
                                    "Server did not confirm the layout ({}). Previous layout stays active: {} displays.",
                                    reason.message(),
                                    desktop.layout().len()
                                ),
                            ),
                        )?;
                    }
                }
            }
            match step {
                Step::Closed => return Ok(Some(End::Closed)),
                Step::Idle => {}
                Step::Updated => cadence.frame(Instant::now()),
            }
            if let Some(bridge) = &mut bridge {
                // Monitor Ready may arrive without a graphics update.
                let ready = desktop
                    .clipboard_channel()
                    .is_some_and(|c| c.channel().ready());
                if ready != text_ready {
                    own.bus.emit_blocking(text_access(ready), &own.stop)?;
                    text_ready = ready;
                }
                bridge.pump(&mut desktop, &mut local, Instant::now());
                if let Some(note) = bridge.take_notice() {
                    tell(&own, note)?;
                }
            }
            // The drive becomes usable only when its channel handshake finished.
            // Say that once; and if a picture is already on screen while the
            // channel is still not ready, say that instead, with the channel's
            // own state name. Nothing is inferred from the configured folder.
            let channel = desktop.drive_state();
            // Live access can disappear and return even within a single login.
            // Keep the profile's one-off history separate from these transitions.
            if let Some((folder, access)) = &disk {
                let changed = drive.update_access(channel, *access);
                if changed {
                    own.bus.emit_blocking(
                        Event::RdpDriveAccess {
                            pane: own.id,
                            access: drive.live,
                        },
                        &own.stop,
                    )?;
                }
                let notice = drive.observe(cadence.seen_frame(), channel);
                if changed && drive.live.is_some() {
                    tell(
                        &own,
                        own.text(
                            &format!("Диск {RDP_SHARE_DOS_NAME} подключён к сеансу."),
                            &format!("Drive {RDP_SHARE_DOS_NAME} is attached to the session."),
                        ),
                    )?;
                } else if changed || notice.is_some() {
                    let text = own.text(
                        "Сервер не подтвердил канал диска: ресурс в этом сеансе недоступен.",
                        "The server did not confirm the drive channel: the share is unavailable in this session.",
                    );
                    tell(&own, format!("{text} [{}]", channel.unwrap_or("offline")))?;
                }
                if let Some(notice) = notice {
                    let state = match notice {
                        DriveNotice::Attached => None,
                        DriveNotice::Unconfirmed(state) => Some(state),
                    };
                    drive_outcome(&own, &profile, folder, state)?;
                }
            }
            // A once-per-second report is enough for a human and keeps the bus quiet.
            if let Some(reading) = cadence.due(Instant::now()) {
                report(&own, reading)?;
            }
            Ok(None)
        })
    })
    .await
}

fn advance_live(
    lane: &Lane,
    closed: bool,
    advance: impl FnOnce() -> Result<Step, Failure>,
) -> Result<Step, End> {
    if closed {
        return Err(cut(lane, Failure::Transport));
    }
    advance().map_err(|e| cut(lane, e))
}

fn active_loop(lane: &Lane, mut tick: impl FnMut() -> Result<Option<End>>) -> Result<End> {
    while !*lane.stop.borrow() {
        if let Some(end) = tick()? {
            return Ok(end);
        }
    }
    Ok(End::Closed)
}

async fn active_worker(
    lane: &Lane,
    socket: StopSocket,
    worker: impl FnOnce() -> Result<End> + Send + 'static,
) -> Result<End> {
    let mut stop = lane.stop.clone();
    let mut active = task::spawn_blocking(worker);
    // A cancel while the desktop runs is not a lost link: the pane asked for it.
    match tokio::select! {biased;
        _=cancelled(&mut stop)=>{socket.interrupt();let _=active.await;None},
        out=&mut active=>Some(out)
    } {
        None => Ok(End::Stop(anyhow!("Closed"))),
        Some(Err(_)) => Ok(End::Stop(anyhow!("RDP worker stopped"))),
        Some(Ok(end)) => end,
    }
}
/// Wait before a retry while staying answerable to the pane. Input typed during
/// the pause belongs to no session, so it is dropped here and never replayed
/// after the next login; a cancelled pane stops waiting at once.
async fn pause(lane: &Lane, wait: Duration) -> Result<bool> {
    let deadline = tokio::time::Instant::now() + wait;
    let mut stop = lane.stop.clone();
    tokio::select! {biased;
     _=cancelled(&mut stop)=>Ok(false),
     _=tokio::time::sleep_until(deadline)=>Ok(true)
    }
}
/// Own the pane for as long as it lives: connect, log in, show the desktop, and
/// after a lost link reconnect a bounded number of times with a growing pause.
/// Trust, credentials and activation are never retried — only a lost transport.
pub(crate) async fn run(
    lane: &Lane,
    store: SharedStore,
    p: ProfileMeta,
    ops: mpsc::Receiver<Op>,
    pcm: crate::PcmFactory,
    grant: Option<crate::LoginGrant>,
    stops: Arc<Stops>,
) -> Result<String> {
    let mut login = {
        let s = guard(&store)?;
        Login::new(&s, p, stops)?
    };
    session_loop(lane, &mut login, ops, LiveSession { store, pcm, grant }).await
}

trait SessionAttempt {
    fn retry_allowed(&self) -> bool {
        true
    }

    fn attempt(
        &mut self,
        lane: &Lane,
        login: &mut Login,
        ops: Arc<Mutex<mpsc::Receiver<Op>>>,
        policy: &mut Policy,
    ) -> impl Future<Output = Result<End>> + Send;
}

struct LiveSession {
    store: SharedStore,
    pcm: crate::PcmFactory,
    grant: Option<crate::LoginGrant>,
}

impl SessionAttempt for LiveSession {
    fn retry_allowed(&self) -> bool {
        !matches!(
            self.grant,
            Some(
                crate::LoginGrant::WindowsCard(_)
                    | crate::LoginGrant::Peripheral { .. }
                    | crate::LoginGrant::Resources(_)
            )
        )
    }

    async fn attempt(
        &mut self,
        lane: &Lane,
        login: &mut Login,
        ops: Arc<Mutex<mpsc::Receiver<Op>>>,
        policy: &mut Policy,
    ) -> Result<End> {
        session(
            lane,
            self.store.clone(),
            login,
            ops,
            policy,
            &self.pcm,
            self.grant.take(),
        )
        .await
    }
}

async fn session_loop(
    lane: &Lane,
    login: &mut Login,
    ops: mpsc::Receiver<Op>,
    mut session: impl SessionAttempt,
) -> Result<String> {
    let ops = Arc::new(Mutex::new(ops));
    // Capture once, before the attempt consumes the grant. A retry must not
    // silently downgrade a card or peripheral connection to a normal one.
    let retry_allowed = session.retry_allowed();
    let mut policy = Policy::new(ATTEMPTS);
    loop {
        let outcome = session.attempt(lane, login, ops.clone(), &mut policy).await;
        // No enqueue for this screen can finish after this barrier. The
        // bounded inbox (32 slots) is drained before another screen opens.
        login.stops.display.disconnect();
        lane.ready
            .store(false, std::sync::atomic::Ordering::Release);
        match outcome
            .map(|end| gateway::attempt_end(lane, login.profile.rdp_options.rd_gateway, end))
        {
            Ok(End::Closed) => {
                return Ok(lane.text("Соединение RDP закрыто.", "RDP connection closed."));
            }
            Ok(End::Stop(reason)) | Err(reason) => return Err(reason),
            Ok(End::Lost(reason)) if !retry_allowed => {
                return Err(anyhow!(
                    "{} {}",
                    reason,
                    lane.text(
                        "Одноразовый доступ завершён. Откройте настройки устройства заново.",
                        "One-shot access ended. Select the device again."
                    )
                ));
            }
            Ok(End::Lost(reason)) => match policy.lost(Instant::now()) {
                Decision::GiveUp => {
                    return Err(anyhow!(
                        "{} {}",
                        reason,
                        lane.text(
                            "Автоматические попытки исчерпаны. Переподключитесь вручную.",
                            "Automatic attempts exhausted. Reconnect manually."
                        )
                    ));
                }
                Decision::Retry { after } => {
                    let attempt = policy.attempts();
                    lane.publish(lane.state(
                        Stage::Connecting,
                        format!(
                            "{} {}",
                            reason,
                            lane.text(
                                &format!(
                                    "Переподключение {attempt}/{ATTEMPTS} через {} с.",
                                    after.as_secs()
                                ),
                                &format!(
                                    "Reconnect {attempt}/{ATTEMPTS} in {} s.",
                                    after.as_secs()
                                ),
                            )
                        ),
                    ))
                    .await?;
                    if !pause(lane, after).await? {
                        return Ok(lane.text("Соединение RDP закрыто.", "RDP connection closed."));
                    }
                    // Anything typed while the link was down belongs to a session
                    // that no longer exists: it is dropped here so the next login
                    // cannot replay a keystroke meant for the dead desktop.
                    let dropped = discard(&ops).saturating_add(login.stops.display.take_dropped());
                    if dropped > 0 {
                        lane.publish(lane.state(
                            Stage::Connecting,
                            format!(
                                "{} {}",
                                reason,
                                lane.text(
                                    &format!("Ввод за время паузы отброшен: {dropped}."),
                                    &format!(
                                        "Input typed while reconnecting was discarded: {dropped}."
                                    ),
                                )
                            ),
                        ))
                        .await?;
                    }
                }
            },
        }
    }
}
/// Drop input queued for a link that no longer exists: a keystroke meant
/// for the dead desktop must not be replayed into the next login. Returns
/// how many events were discarded so the pane can state the truth. Bounded,
/// so a flooding pane cannot stall the session loop.
fn discard(ops: &Arc<Mutex<mpsc::Receiver<Op>>>) -> usize {
    let Ok(mut inbox) = ops.lock() else {
        return 0;
    };
    let mut dropped = 0;
    while dropped < 4096 {
        match inbox.try_recv() {
            Ok(_) => dropped += 1,
            Err(_) => break,
        }
    }
    dropped
}
#[cfg(test)]
mod nla;
#[cfg(test)]
mod resize_tests {
    use super::*;

    #[test]
    fn d4_display_equal_size_rotation_rejects_stale_input_and_keeps_source() {
        use ptsr_model::{
            Command,
            command_queue::{Delivery, DisplayBinding, channel},
            rdp::{
                Input,
                display::{Grid, Plan, Scale},
            },
        };
        let (tx, rx) = channel(2);
        tx.send(Command::OpenLocal {
            pane: 1,
            cols: 80,
            rows: 24,
        })
        .unwrap();
        assert!(matches!(
            rx.recv(),
            Delivery::Command(Command::OpenLocal { pane: 1, .. })
        ));
        let gate = rx.register_display(1);
        let screen = Screen::default();
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        screen.replace_layout(quad).unwrap();
        let old = screen.id();
        gate.activate(old);
        let mouse = Input::Move { x: 1024, y: 768 };
        let send = || {
            let binding = DisplayBinding {
                screen: screen.id(),
                source: Some(quad.size()),
            };
            tx.send_framed(
                Command::RdpInput {
                    pane: 1,
                    events: vec![mouse],
                },
                Some(binding),
            )
            .unwrap();
            let (Delivery::Command(command), Some(frame)) = rx.recv_framed() else {
                panic!("framed input missing")
            };
            let Command::RdpDisplay {
                pane: 1,
                screen,
                action,
            } = frame.attach(command)
            else {
                panic!("wrong route")
            };
            Op::display_from(screen, action, frame.source)
        };
        let queued = send();
        let rotated = quad.with_primary(1).unwrap();
        assert_eq!(rotated.size(), quad.size());
        screen.replace_layout(rotated).unwrap();
        let fresh = screen.id();
        gate.activate(fresh);
        assert!(old != fresh);
        assert!(gate.admit(&old, || ()).is_none());
        let mut pending = PendingResize::default();
        assert!(
            pending
                .consume(queued, &fresh, Instant::now())
                .unwrap()
                .is_none()
        );
        let batch = pending
            .consume(send(), &fresh, Instant::now())
            .unwrap()
            .unwrap();
        assert_eq!(batch.source, Some(quad.size()));
        assert!(batch.events == [mouse]);
        assert_eq!(screen.display_point(1024, 768).unwrap().panel, 4);
        assert!(pending.waiting.is_none() && pending.target.is_none());
    }

    #[test]
    fn d4_display_single_survives_wait_and_retires_old_panel_ids() {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        use ptsr_model::rdp::{DisplayAction, LayoutEdit};
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        let small = quad.resize_to(402, 401).unwrap();
        let large = quad.resize_to(1280, 800).unwrap();
        let now = Instant::now();
        let screen = Screen::default();
        screen.replace_layout(small).unwrap();
        let id = screen.id();
        let mut pending = PendingResize::default();
        pending.replace_resize(1280, 800, now);
        assert!(matches!(
            pending.send_ready(now, |_| RequestOutcome::Waiting),
            Some(RequestOutcome::Waiting)
        ));
        let single = LayoutSelection::relative(small, LayoutEdit::Single).unwrap();
        pending
            .consume(Op::display(id, DisplayAction::Layout(single)), &id, now)
            .unwrap();
        assert!(pending.send_ready(now, |_| unreachable!()).is_none());
        let generation = screen.replace_layout(large).unwrap();
        pending.activated(
            now,
            Some(DisplayEvent::Confirmed {
                layout: large,
                generation,
            }),
        );
        assert!(matches!(
            pending.send_ready(now, |request| {
                let PendingRequest::Layout(selection) = request else {
                    panic!()
                };
                assert_eq!(selection, single);
                assert_eq!(selection.viewport, None);
                assert_eq!(
                    selection
                        .edit
                        .unwrap()
                        .apply(screen.layout().unwrap())
                        .unwrap(),
                    ptsr_model::rdp::display::Layout::single(1280, 800)
                );
                RequestOutcome::Waiting
            }),
            Some(RequestOutcome::Waiting)
        ));
        let old_edit = LayoutSelection::relative(large, LayoutEdit::Primary(2)).unwrap();
        pending.replace_layout(old_edit, now);
        let one = ptsr_model::rdp::display::Layout::single(1280, 800);
        let generation = screen.replace_layout(one).unwrap();
        pending.activated(
            now,
            Some(DisplayEvent::Confirmed {
                layout: one,
                generation,
            }),
        );
        assert!(pending.send_ready(now, |_| unreachable!()).is_none());
        pending.replace_resize(1024, 768, now);
        pending.replace_layout(single, now);
        assert!(
            matches!(pending.target,Some((PendingRequest::Layout(x),_)) if x.viewport==Some((1024,768)))
        );
    }

    #[test]
    fn d4_display_relative_selection_consumed_while_resize_waits() {
        use ptsr_model::rdp::display::{Grid, LayoutError, Plan, Scale};
        use ptsr_model::rdp::{DisplayAction, LayoutEdit};
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        let small = quad.resize_to(402, 401).unwrap();
        let large = quad.resize_to(1280, 800).unwrap();
        let pair = Plan::new(Grid::Across, 0, Scale::ALL).unwrap().layout();
        let now = Instant::now();
        for (replacement, answer) in [(false, large), (false, small), (false, pair), (true, pair)] {
            let screen = Screen::default();
            screen.replace_layout(small).unwrap();
            let id = screen.id();
            let mut pending = PendingResize::default();
            let initial = if replacement {
                DisplayAction::Layout(pair.into())
            } else {
                DisplayAction::Resize {
                    width: 1280,
                    height: 800,
                }
            };
            pending.consume(Op::display(id, initial), &id, now).unwrap();
            let first = pending.send_ready(now, |request| {
                if replacement {
                    assert!(matches!(request, PendingRequest::Layout(s) if s == pair.into()));
                } else {
                    assert!(matches!(request, PendingRequest::Resize(1280, 800)));
                }
                RequestOutcome::Waiting
            });
            assert!(matches!(first, Some(RequestOutcome::Waiting)));
            let edit = LayoutSelection::relative(small, LayoutEdit::Primary(2)).unwrap();
            let op = |owner| Op::display(owner, DisplayAction::Layout(edit));
            let other = Screen::default();
            other.replace_layout(small).unwrap();
            pending.consume(op(other.id()), &id, now).unwrap();
            assert!(pending.target.is_none());
            pending.consume(op(id), &id, now).unwrap();
            assert!(matches!(pending.target, Some((PendingRequest::Layout(s), _)) if s == edit));
            assert!(pending.send_ready(now, |_| unreachable!()).is_none());
            let generation = screen.replace_layout(answer).unwrap();
            let event = if answer == small {
                DisplayEvent::Refused {
                    requested: large,
                    reason: LayoutError::NotConfirmed,
                }
            } else if answer == pair && !replacement {
                DisplayEvent::Alternative { layout: pair }
            } else {
                DisplayEvent::Confirmed {
                    layout: answer,
                    generation,
                }
            };
            let at = now + Duration::from_secs(2);
            pending.activated(at, Some(event));
            if answer != pair {
                let result = pending.send_ready(at, |request| {
                    let PendingRequest::Layout(selection) = request else {
                        panic!()
                    };
                    assert_eq!(selection, edit);
                    let next = selection
                        .edit
                        .unwrap()
                        .apply(screen.layout().unwrap())
                        .unwrap();
                    assert_eq!(next, answer.with_primary(2).unwrap());
                    RequestOutcome::Waiting
                });
                assert!(matches!(result, Some(RequestOutcome::Waiting)));
                assert!(pending.target.is_none());
            }
            pending.consume(op(id), &screen.id(), at).unwrap();
            assert!(pending.target.is_none());
            assert!(pending.send_ready(at, |_| unreachable!()).is_none());
        }
    }

    #[test]
    fn d4_display_immediate_selection_then_plain_resize() {
        use ptsr_model::rdp::DisplayAction;
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        let screen = Screen::default();
        screen.replace_layout(Layout::default()).unwrap();
        let mut pending = PendingResize::default();
        let now = Instant::now();
        let selection = LayoutSelection {
            basis: Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout(),
            edit: None,
            viewport: Some((402, 401)),
        };
        let op = Op::display(screen.id(), DisplayAction::Layout(selection));
        pending.consume(op, &screen.id(), now).unwrap();
        let outcome = pending.send_ready(now, |request| {
            assert!(matches!(request, PendingRequest::Layout(sent) if sent == selection));
            RequestOutcome::Waiting
        });
        assert!(matches!(outcome, Some(RequestOutcome::Waiting)));
        screen.replace_layout(selection.target()).unwrap();
        pending.reactivated(now + Duration::from_secs(1));
        let later = now + Duration::from_secs(6);
        let resize = DisplayAction::Resize {
            width: 1280,
            height: 800,
        };
        pending
            .consume(Op::display(screen.id(), resize), &screen.id(), later)
            .unwrap();
        let outcome = pending.send_ready(later, |request| {
            assert!(matches!(request, PendingRequest::Resize(1280, 800)));
            RequestOutcome::Refused(String::new())
        });
        assert!(matches!(outcome, Some(RequestOutcome::Refused(_))));
        assert!(pending.send_ready(later, |_| unreachable!()).is_none());
        assert_eq!(screen.layout(), Some(selection.target()));
    }

    #[test]
    fn d4_display_grouped_and_separate_queue_after_refusal() {
        use ptsr_model::Command;
        use ptsr_model::command_queue::{Delivery, SubmitError, channel};
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        let pair = Plan::new(Grid::Across, 1, Scale::ALL).unwrap().layout();
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        let expected = quad.resize_to(1280, 800).unwrap();
        for (grouped, resize_first) in [(false, true), (false, false), (true, false)] {
            let (tx, rx) = channel(1);
            // Only establish queue bookkeeping. The opening packet is discarded here.
            tx.send(Command::OpenLocal {
                pane: 1,
                cols: 80,
                rows: 24,
            })
            .unwrap();
            assert!(matches!(
                rx.recv(),
                Delivery::Command(Command::OpenLocal { .. })
            ));
            let gate = rx.register_display(1);
            let screen = Screen::default();
            let single = Layout::default();
            screen.replace_layout(single).unwrap();
            let id = screen.id();
            gate.activate(id);
            let now = Instant::now();
            let mut pending = PendingResize::default();
            let deliver = |pending: &mut PendingResize, cmd, seconds| {
                tx.send(cmd).unwrap();
                let Delivery::Command(Command::RdpDisplay {
                    pane,
                    screen,
                    action,
                }) = rx.recv()
                else {
                    panic!("expected a bound display command");
                };
                assert_eq!(pane, 1);
                assert!(screen == id);
                let at = now + Duration::from_secs(seconds);
                let op = Op::display(screen, action);
                assert!(pending.consume(op, &id, at).unwrap().is_none());
            };
            deliver(
                &mut pending,
                Command::RdpLayout {
                    pane: 1,
                    layout: pair,
                },
                0,
            );
            pending.send_ready(now, |request| {
                assert!(matches!(request, PendingRequest::Layout(l) if l == pair.into()));
                RequestOutcome::Waiting
            });
            let selection = LayoutSelection {
                basis: quad,
                edit: None,
                viewport: grouped.then_some((402, 401)),
            };
            let resize = |width, height| Command::RdpResize {
                pane: 1,
                width,
                height,
            };
            if resize_first {
                deliver(&mut pending, resize(1280, 800), 1);
                let deadline = pending.target.unwrap().1;
                deliver(&mut pending, selection.command(1, id), 6);
                assert_eq!(pending.target.unwrap().1, deadline);
            } else {
                deliver(&mut pending, selection.command(1, id), 1);
                if !grouped {
                    deliver(&mut pending, resize(402, 401), 1);
                }
                assert!(
                    matches!(pending.target, Some((PendingRequest::Layout(l), _))
                    if l.basis == quad && l.target() == quad.resize_to(402, 401).unwrap())
                );
                deliver(&mut pending, resize(1280, 800), 6);
            }
            let end = now + Duration::from_secs(7);
            assert!(pending.send_ready(end, |_| unreachable!()).is_none());
            screen.replace_layout(single).unwrap();
            gate.activate(screen.id());
            pending.reactivated(end);
            assert!(matches!(
                tx.send(selection.command(1, id)),
                Err(SubmitError::PaneClosed)
            ));
            let result = pending.send_ready(end, |request| {
                let PendingRequest::Layout(selection) = request else {
                    panic!("lost Quad");
                };
                assert_eq!(selection.basis, quad);
                assert_eq!(selection.viewport, Some((1280, 800)));
                let actual = selection.target();
                assert_eq!(actual.bounds(), (-640, -400, 639, 399));
                assert_eq!(actual, expected);
                assert_eq!(actual.at(640, 400).unwrap().panel, 4);
                RequestOutcome::Refused(String::new())
            });
            assert!(matches!(result, Some(RequestOutcome::Refused(_))));
            assert!(pending.send_ready(end, |_| unreachable!()).is_none());
            assert_eq!(screen.layout(), Some(single));
            assert!(pending.target.is_none());
        }
    }

    #[test]
    fn d4_display_waiting_latest_viewport_owns_seam() {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        let screen = Screen::default();
        let single = Layout::default();
        screen.replace_layout(single).unwrap();
        let id = screen.id();
        let now = Instant::now();
        let pair = Plan::new(Grid::Across, 1, Scale::ALL).unwrap().layout();
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        let mut pending = PendingResize::default();
        pending.replace_layout(pair, now);
        pending.send_ready(now, |_| RequestOutcome::Waiting);
        pending
            .consume(Op::RdpLayout((id, Box::new(quad.into()))), &id, now)
            .unwrap();
        for (seconds, width, height) in [(1, 402, 401), (6, 1280, 800)] {
            let at = now + Duration::from_secs(seconds);
            pending
                .consume(
                    Op::RdpResize {
                        screen: id,
                        width,
                        height,
                    },
                    &id,
                    at,
                )
                .unwrap();
            assert!(pending.send_ready(at, |_| unreachable!()).is_none());
        }
        // The pair was refused; the separately selected Quad is still queued.
        screen.replace_layout(single).unwrap();
        let end = now + Duration::from_secs(7);
        pending.reactivated(end);
        let result = pending.send_ready(end, |request| {
            let PendingRequest::Layout(selection) = request else {
                panic!("lost explicit Quad");
            };
            assert_eq!(selection.basis, quad);
            let layout = selection.target();
            assert_eq!(layout.size(), (1280, 800));
            assert_eq!(layout.bounds(), (-640, -400, 639, 399));
            assert_eq!(layout, quad.resize_to(1280, 800).unwrap());
            RequestOutcome::Refused(String::new())
        });
        assert!(matches!(result, Some(RequestOutcome::Refused(_))));
        assert!(pending.send_ready(end, |_| unreachable!()).is_none());
        assert_eq!(screen.layout(), Some(single));
    }

    #[test]
    fn d4_display_dequeue_and_serialized_decisions() {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        let screen = Screen::default();
        let pair = Plan::new(Grid::Across, 0, Scale::ALL).unwrap().layout();
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        screen.replace_layout(Layout::default()).unwrap();
        let id = screen.id();
        let now = Instant::now();
        let mut pending = PendingResize::default();
        pending
            .consume(Op::RdpLayout((id, Box::new(pair.into()))), &id, now)
            .unwrap();
        let sent = pending.send_ready(now, |request| {
            assert!(matches!(request, PendingRequest::Layout(l) if l == pair.into()));
            RequestOutcome::Waiting
        });
        assert!(matches!(sent, Some(RequestOutcome::Waiting)));
        let deadline = now + Duration::from_secs(10);
        pending
            .consume(Op::RdpLayout((id, Box::new(quad.into()))), &id, now)
            .unwrap();
        let resize = || Op::RdpResize {
            screen: id,
            width: 1280,
            height: 800,
        };
        pending.consume(resize(), &id, now).unwrap();
        assert_eq!(pending.waiting, Some(deadline));
        assert!(
            pending
                .send_ready(now, |_| panic!("overwrote the pair"))
                .is_none()
        );
        let (tx, mut rx) = mpsc::channel(4);
        for op in [
            Op::Rdp((id, Default::default())),
            Op::RdpLayout((id, Box::new(pair.into()))),
            resize(),
        ] {
            tx.try_send(op).unwrap();
        }
        screen.replace_layout(pair).unwrap();
        pending.reactivated(now);
        let live = screen.id();
        while let Ok(op) = rx.try_recv() {
            assert!(pending.consume(op, &live, now).unwrap().is_none());
        }
        assert!(pending.waiting.is_none());
        assert!(
            matches!(pending.target, Some((PendingRequest::Layout(l), _)) if l.target() == quad.resize_to(1280, 800).unwrap())
        );
        assert!(
            pending
                .consume(Op::Rdp((live, Default::default())), &live, now)
                .unwrap()
                .is_some()
        );
        let refused = pending.send_ready(now, |request| {
            assert!(matches!(request, PendingRequest::Layout(l) if l.target().len() == 4));
            RequestOutcome::Refused(String::new())
        });
        assert!(matches!(refused, Some(RequestOutcome::Refused(_))));
        assert!(
            pending
                .send_ready(now, |_| panic!("retried refusal"))
                .is_none()
        );
        pending.replace_layout(pair, now);
        let failed = pending.send_ready(now, |_| RequestOutcome::DeliveryError);
        assert!(matches!(failed, Some(RequestOutcome::DeliveryError)));
        assert!(
            pending
                .send_ready(now, |_| panic!("retried write"))
                .is_none()
        );
        pending.replace_layout(quad, now);
        pending.reactivated(now);
        assert!(pending.target.is_none());
    }

    #[test]
    fn d4_display_unsent_viewport_expires_and_explicit_size_wins() {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        let now = Instant::now();
        let mut pending = PendingResize::default();
        pending.replace_resize(1280, 800, now);
        let deadline = pending.target.unwrap().1;
        pending.replace_layout(quad, deadline);
        let (request, renewed) = pending.target.unwrap();
        assert!(matches!(request, PendingRequest::Layout(l) if l == quad.into()));
        assert_eq!(renewed, deadline + Duration::from_secs(10));
        pending.replace_resize(1024, 768, deadline);
        let newer = LayoutSelection {
            basis: quad,
            edit: None,
            viewport: Some((1280, 800)),
        };
        pending.replace_layout(newer, deadline);
        pending.replace_layout(quad.with_primary(2).unwrap(), deadline);
        assert_eq!(pending.target.unwrap().1, renewed);
        let outcome = pending.send_ready(deadline, |request| {
            let PendingRequest::Layout(selected) = request else {
                panic!()
            };
            assert_eq!(selected.viewport, newer.viewport);
            assert_eq!(selected.target().primary().unwrap().id, 2);
            RequestOutcome::Refused(String::new())
        });
        assert!(matches!(outcome, Some(RequestOutcome::Refused(_))));
        assert!(pending.send_ready(deadline, |_| unreachable!()).is_none());
        pending.replace_layout(quad, deadline);
        assert!(matches!(pending.target, Some((PendingRequest::Layout(l), _)) if l == quad.into()));
        pending.replace_resize(1280, 800, deadline);
        pending.clear();
        pending.replace_layout(quad, deadline);
        assert!(matches!(pending.target, Some((PendingRequest::Layout(l), _)) if l == quad.into()));
    }

    #[test]
    fn deferred_target_replacement_keeps_its_window_and_returns_on_clear() {
        let now = Instant::now();
        let mut pending = PendingResize::default();
        pending.replace_resize(800, 600, now);
        let deadline = pending.target.expect("target").1;
        assert_eq!(deadline, now + Duration::from_secs(10));
        // Replacing the target before the window closes must not extend it.
        let layout = Layout::from_plan(
            ptsr_model::rdp::display::Plan::new(
                ptsr_model::rdp::display::Grid::Across,
                0,
                ptsr_model::rdp::display::Scale::ALL,
            )
            .unwrap(),
        );
        pending.replace_layout(layout, now + Duration::from_secs(5));
        let (request, kept) = pending.target.expect("replacement target");
        assert_eq!(kept, deadline);
        let expected = LayoutSelection {
            basis: layout,
            edit: None,
            viewport: Some((800, 600)),
        };
        assert!(matches!(request, PendingRequest::Layout(got) if got == expected));
        pending.waiting = Some(now + Duration::from_secs(10));
        pending.clear();
        assert!(pending.target.is_none() && pending.waiting.is_none());
        // After expiry, a new target gets a fresh window.
        pending.replace_resize(700, 500, deadline + Duration::from_secs(1));
        assert_eq!(
            pending.target.expect("fresh target").1,
            deadline + Duration::from_secs(11)
        );
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    use ptsr_model::Language;
    use std::sync::atomic::AtomicBool;
    use tokio::sync::watch;

    fn lane(stop: watch::Receiver<bool>) -> Lane {
        let (tx, _rx) = std::sync::mpsc::sync_channel(8);
        Lane {
            id: 1,
            lang: Language::Ru,
            bus: crate::routing::Bus(tx),
            stop,
            gate: Arc::new(Mutex::new(None)),
            connected_at: Arc::default(),
            ready: Arc::new(AtomicBool::new(false)),
        }
    }

    #[test]
    fn only_a_lost_transport_is_worth_another_attempt() {
        let (_halt, stop) = watch::channel(false);
        let lane = lane(stop);
        // A dropped socket can come back; a rejected login or activation cannot.
        assert!(matches!(cut(&lane, Failure::Transport), End::Lost(_)));
        for failure in [
            Failure::Credssp,
            Failure::Activation,
            Failure::Display,
            Failure::Graphics,
            Failure::Input,
        ] {
            assert!(
                matches!(cut(&lane, failure), End::Stop(_)),
                "{failure:?} must not be retried"
            );
        }
    }

    #[tokio::test]
    async fn a_closed_pane_stops_waiting_at_once() {
        let (_halt, stop) = watch::channel(true);
        let lane = lane(stop);
        let started = Instant::now();
        let waited = pause(&lane, Duration::from_secs(5)).await.expect("no bus");
        assert!(!waited, "a closed pane never waits for a retry");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn a_close_that_arrives_during_the_pause_ends_it() {
        let (halt, stop) = watch::channel(false);
        let lane = lane(stop);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = halt.send(true);
        });
        let started = Instant::now();
        let waited = pause(&lane, Duration::from_secs(30)).await.expect("no bus");
        assert!(!waited, "the pane closed while waiting");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn a_zero_pause_returns_immediately_and_allows_the_retry() {
        let (_halt, stop) = watch::channel(false);
        let lane = lane(stop);
        assert!(pause(&lane, Duration::ZERO).await.expect("no bus"));
    }

    #[test]
    fn the_policy_and_the_loop_agree_on_the_budget() {
        // Three automatic attempts, then a hard stop: the same numbers the pane
        // announces, so the message cannot promise more tries than the loop makes.
        let mut policy = Policy::new(ATTEMPTS);
        let now = Instant::now();
        let mut t = now;
        let mut pauses = Vec::new();
        for _ in 0..ATTEMPTS {
            match policy.lost(t) {
                Decision::Retry { after } => {
                    pauses.push(after.as_secs());
                    t += after;
                }
                Decision::GiveUp => panic!("budget of {ATTEMPTS} gave up early"),
            }
        }
        assert_eq!(pauses, vec![1, 2, 4]);
        assert_eq!(policy.lost(t), Decision::GiveUp);
        assert!(!policy.waiting());
    }

    fn inbox(items: Vec<Op>) -> Arc<Mutex<mpsc::Receiver<Op>>> {
        let (tx, rx) = mpsc::channel(items.len() + 4);
        for item in items {
            tx.try_send(item).expect("channel has room");
        }
        Arc::new(Mutex::new(rx))
    }

    fn key(down: bool) -> Op {
        Op::Rdp((
            Screen::default().id(),
            crate::routing::RdpBatch {
                events: vec![ptsr_model::rdp::Input::Key {
                    code: 30,
                    extended: false,
                    down,
                }],
                source: None,
            },
        ))
    }

    #[test]
    fn input_typed_for_a_dead_session_is_dropped_and_counted() {
        let ops = inbox(vec![
            key(true),
            key(false),
            Op::RdpResize {
                screen: Screen::default().id(),
                width: 800,
                height: 600,
            },
        ]);
        assert_eq!(
            discard(&ops),
            3,
            "every event queued for the dead link is gone"
        );
        assert_eq!(discard(&ops), 0, "a second drain has nothing left to drop");
    }

    #[test]
    fn a_keystroke_that_arrives_after_the_drop_stays_in_the_inbox() {
        let (tx, rx) = mpsc::channel(8);
        let ops = Arc::new(Mutex::new(rx));
        tx.try_send(key(true)).expect("room");
        assert_eq!(discard(&ops), 1, "the stale keystroke is gone");
        tx.try_send(key(false)).expect("room");
        // The drop already happened: this keystroke belongs to the new session.
        let mut guard = ops.lock().expect("not poisoned");
        assert!(
            matches!(guard.try_recv(), Ok(Op::Rdp(_))),
            "a fresh keystroke must reach the next login, not be discarded"
        );
        assert!(guard.try_recv().is_err());
    }
}
#[cfg(test)]
mod cadence_tests {
    use super::Cadence;
    use std::time::{Duration, Instant};
    #[test]
    fn nothing_is_due_before_a_frame_or_before_the_period() {
        let period = Duration::from_secs(1);
        let start = Instant::now();
        let mut cadence = Cadence::new(period);
        assert!(cadence.due(start).is_none());
        assert!(cadence.due(start + Duration::from_millis(900)).is_none());
        // A second passed but no frame was ever published.
        assert!(cadence.due(start + Duration::from_millis(1_500)).is_none());
        cadence.frame(start + Duration::from_millis(1_600));
        let reading = cadence
            .due(start + Duration::from_millis(1_700))
            .expect("frames exist and the period passed");
        assert_eq!(reading.frames, 1);
        assert_eq!(reading.fps, None, "one frame cannot prove a rate");
        assert_eq!(reading.latency_ms, None, "no input was sent");
    }
    #[test]
    fn one_input_is_measured_once_and_reports_come_at_most_per_period() {
        let period = Duration::from_secs(1);
        let start = Instant::now();
        let mut cadence = Cadence::new(period);
        cadence.sent(start);
        cadence.frame(start + Duration::from_millis(40));
        let first = cadence
            .due(start + Duration::from_millis(1_100))
            .expect("due");
        assert_eq!(first.latency_ms, Some(40));
        assert_eq!(first.frames, 1);
        // The next call inside the same period reports nothing at all.
        cadence.frame(start + Duration::from_millis(1_200));
        assert!(cadence.due(start + Duration::from_millis(1_300)).is_none());
        let second = cadence
            .due(start + Duration::from_millis(2_200))
            .expect("due");
        assert_eq!(second.frames, 2);
        // The frame did not answer a new input, so the latency sample is unchanged.
        assert_eq!(second.latency_ms, Some(40));
    }
    #[test]
    fn idle_reports_expire_latency_only_after_a_full_window_without_frames() {
        for (ms, expected) in [(3540, Some(40)), (3541, None)] {
            let mut cadence = Cadence::new(Duration::from_secs(1));
            let start = Instant::now();
            let at = |ms| start + Duration::from_millis(ms);
            cadence.sent(start);
            cadence.frame(at(40));
            cadence.frame(at(1540));
            let idle = cadence.due(at(ms)).unwrap();
            assert_eq!(idle.latency_ms, expected);
            assert_eq!(idle.frames, 2);
        }
    }

    #[test]
    fn idle_reports_expire_fps_before_latency_and_keep_frame_count() {
        let mut cadence = Cadence::new(Duration::from_secs(1));
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        cadence.sent(start);
        for ms in [40, 540, 1040, 1540] {
            cadence.frame(at(ms));
        }
        let live = cadence.due(at(2040)).unwrap();
        assert_eq!(live.fps, Some(2.0));
        assert_eq!(live.latency_ms, Some(40));
        assert!(cadence.due(at(2041)).is_none());
        let idle = cadence.due(at(3040)).unwrap();
        assert_eq!(idle.fps, None);
        assert_eq!(idle.frames, 4);
        assert_eq!(idle.latency_ms, live.latency_ms);
        for ms in [4000, 4500, 5000, 5500] {
            cadence.frame(at(ms));
        }
        let resumed = cadence.due(at(5500)).unwrap();
        assert_eq!(resumed.fps, Some(2.0));
        assert_eq!(resumed.frames, 8);
        // The first resumed frame followed more than a full window of silence.
        assert_eq!(resumed.latency_ms, None);
    }

    #[test]
    fn a_frame_published_is_visible_to_the_drive_report() {
        let start = Instant::now();
        let mut cadence = Cadence::new(Duration::from_secs(1));
        assert!(!cadence.seen_frame(), "nothing was drawn yet");
        cadence.frame(start);
        assert!(cadence.seen_frame());
    }
}
#[cfg(test)]
mod drive_tests {
    use super::{DriveAccess, DriveNotice, DriveReport};

    #[test]
    fn live_drive_access_follows_handshake_even_after_historical_success() {
        let mut drive = DriveReport::default();
        let grant = DriveAccess::ReadOnlyFolder;
        let mut history = 0;
        for (state, changed, expected) in [
            (None, false, None),
            (Some("wait-announce"), false, None),
            (Some("ready"), true, Some(grant)),
            (Some("ready"), false, Some(grant)),
            (Some("wait-announce"), true, None),
            (Some("wait-capabilities"), false, None),
            (Some("ready"), true, Some(grant)),
            (None, true, None),
        ] {
            assert_eq!(drive.update_access(state, grant), changed);
            assert_eq!(drive.live, expected);
            if matches!(drive.observe(true, state), Some(DriveNotice::Attached)) {
                history += 1;
            }
        }
        assert_eq!(history, 1);
    }
    #[test]
    fn nothing_is_said_when_no_folder_was_configured() {
        let mut drive = DriveReport::default();
        assert!(drive.observe(false, None).is_none());
        assert!(drive.observe(true, None).is_none(), "no channel, no claim");
    }
    #[test]
    fn an_unready_channel_is_named_once_after_the_first_frame() {
        let mut drive = DriveReport::default();
        // The channel is announced but the handshake is still running: a pane
        // without a picture yet must stay silent.
        assert!(drive.observe(false, Some("wait-capabilities")).is_none());
        assert!(matches!(
            drive.observe(true, Some("wait-capabilities")),
            Some(DriveNotice::Unconfirmed("wait-capabilities"))
        ));
        assert!(
            drive.observe(true, Some("wait-capabilities")).is_none(),
            "the same state is not repeated every frame"
        );
    }
    #[test]
    fn a_ready_channel_is_announced_once_and_never_twice() {
        let mut drive = DriveReport::default();
        assert!(matches!(
            drive.observe(false, Some("ready")),
            Some(DriveNotice::Attached)
        ));
        assert!(drive.observe(true, Some("ready")).is_none());
        assert!(
            drive.observe(true, Some("wait-announce")).is_none(),
            "an already attached drive is not re-announced as unconfirmed"
        );
    }
    #[test]
    fn a_late_handshake_is_still_reported_as_attached() {
        let mut drive = DriveReport::default();
        assert!(matches!(
            drive.observe(true, Some("wait-announce")),
            Some(DriveNotice::Unconfirmed("wait-announce"))
        ));
        assert!(matches!(
            drive.observe(true, Some("ready")),
            Some(DriveNotice::Attached)
        ));
    }
}
#[cfg(test)]
mod admission_tests {
    use super::{Admission, RDP_SHARE_DOS_NAME, admit};
    use std::fs;
    use std::path::{Path, PathBuf};

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ptsr-admit-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_profile_without_consent_logs_in_without_a_disk() {
        // Default denial is about the disk, not about the login: no grant means the
        // session is allowed and simply offers no drive channel.
        assert!(matches!(
            admit(None, RDP_SHARE_DOS_NAME),
            Admission::Login { share: None }
        ));
    }

    #[test]
    fn a_granted_folder_that_still_exists_is_offered() {
        let dir = scratch("present");
        let canonical = fs::canonicalize(&dir).unwrap();
        match admit(Some(dir.clone()), RDP_SHARE_DOS_NAME) {
            Admission::Login { share: Some(drive) } => {
                assert_eq!(
                    drive.root(),
                    canonical.as_path(),
                    "the session redirects its own folder"
                );
            }
            _ => panic!("an existing folder must be offered, got a refusal"),
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_granted_folder_that_disappeared_refuses_the_login() {
        let dir = scratch("gone");
        fs::remove_dir_all(&dir).unwrap();
        assert!(!Path::new(&dir).exists());
        match admit(Some(dir), RDP_SHARE_DOS_NAME) {
            Admission::Refuse(_) => {}
            Admission::Login { .. } => {
                panic!("a vanished folder must refuse instead of quietly dropping the disk")
            }
        }
    }

    #[test]
    fn a_grant_that_points_at_a_file_refuses_the_login() {
        let dir = scratch("file");
        let file = dir.join("not-a-folder.txt");
        fs::write(&file, b"x").unwrap();
        assert!(matches!(
            admit(Some(file), RDP_SHARE_DOS_NAME),
            Admission::Refuse(_)
        ));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_refusal_is_what_a_silent_degrade_would_hide() {
        // Control for the two tests above: a variant that drops the disk instead of
        // refusing answers `Login { share: None }` for the very same vanished
        // folder, so the assertions above really do separate the two behaviours.
        fn silent(granted: Option<std::path::PathBuf>, dos_name: &str) -> Admission {
            match granted.and_then(|root| ptsr_rdp::session::rdpdr::Drive::new(root, dos_name).ok())
            {
                Some(share) => Admission::Login { share: Some(share) },
                None => Admission::Login { share: None },
            }
        }
        let dir = scratch("control");
        fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(
            silent(Some(dir.clone()), RDP_SHARE_DOS_NAME),
            Admission::Login { share: None }
        ));
        assert!(matches!(
            admit(Some(dir), RDP_SHARE_DOS_NAME),
            Admission::Refuse(_)
        ));
    }
}
#[cfg(test)]
mod entry_tests {
    //! The refusal belongs to the login itself, not to a helper tested beside it:
    //! these tests drive `session()` exactly as a pane does, with a real store, a
    //! real recorded grant and a real listening socket, and count the connections
    //! a server would actually see. The server side is the only synthetic part.
    use super::{Policy, admission::prepare_peripheral, session};
    use crate::routing::{Bus, Lane, Op, SharedStore};
    use ptsr_model::{Event, Language, PasswordChange, ProfileDraft, ProfileMeta, Protocol};
    use ptsr_profiles::Store;
    use std::{
        fs,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
            mpsc::sync_channel,
        },
        time::Duration,
    };
    use tokio::sync::{mpsc, watch};

    struct Stand {
        // The store keeps its files here; dropping the handle would leave the
        // grant unreadable in the middle of the login.
        _home: tempfile::TempDir,
        store: SharedStore,
        profile: ProfileMeta,
        attempts: Arc<AtomicUsize>,
        server: tokio::task::JoinHandle<()>,
    }

    impl Stand {
        /// A saved RDP profile with an explicit grant, a listener on its real port
        /// and a counter of the connections that reached that listener.
        async fn open(folder_kept: bool) -> Self {
            let home = tempfile::Builder::new()
                .prefix("ptsr-entry-")
                .tempdir()
                .unwrap();
            let chosen = home.path().join("chosen");
            fs::create_dir(&chosen).unwrap();
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let port = listener.local_addr().unwrap().port();
            let mut store = Store::open(home.path()).unwrap();
            let draft = ProfileDraft {
                icon: None,
                resolution: Default::default(),
                rdp_options: Default::default(),
                gateway: None,
                tags: Vec::new(),
                id: None,
                name: "Рабочий стол".into(),
                folder: "Сеансы".into(),
                protocol: Protocol::Rdp,
                host: "127.0.0.1".into(),
                port,
                username: "user".into(),
            };
            let profile = store.save_profile(draft, PasswordChange::Clear).unwrap();
            store.set_rdp_share(&profile.id, &chosen).unwrap();
            if !folder_kept {
                fs::remove_dir_all(&chosen).unwrap();
            }
            let attempts = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&attempts);
            let server = tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    counter.fetch_add(1, Ordering::SeqCst);
                    // Dropping it at once is what any other server would do; the
                    // test only needs the arrival counted.
                    drop(stream);
                }
            });
            Self {
                _home: home,
                store: Arc::new(Mutex::new(store)),
                profile,
                attempts,
                server,
            }
        }

        /// One attempt through the production entry point. `None` means the login
        /// never answered inside the bound, which is only expected when it really
        /// did reach the socket and waited for a server that stays silent.
        async fn attempt(&self) -> Option<Result<(), String>> {
            self.attempt_with(None).await
        }

        async fn attempt_with(
            &self,
            grant: Option<crate::LoginGrant>,
        ) -> Option<Result<(), String>> {
            let (halt, _stop) = watch::channel(false);
            let (bus, events) = sync_channel::<Event>(64);
            let lane = Lane {
                id: 1,
                lang: Language::Ru,
                bus: Bus(bus),
                stop: halt.subscribe(),
                gate: Arc::new(Mutex::new(None)),
                connected_at: Arc::default(),
                ready: Arc::new(AtomicBool::new(false)),
            };
            let (_input, inbox) = mpsc::channel::<Op>(4);
            let mut login = super::Login::new(
                &self.store.lock().unwrap(),
                self.profile.clone(),
                Arc::default(),
            )
            .unwrap();
            let mut policy = Policy::default();
            let silent: crate::PcmFactory = Arc::new(|_, _| None);
            let answer = tokio::time::timeout(
                Duration::from_secs(5),
                session(
                    &lane,
                    Arc::clone(&self.store),
                    &mut login,
                    Arc::new(Mutex::new(inbox)),
                    &mut policy,
                    &silent,
                    grant,
                ),
            )
            .await;
            drop(events);
            answer
                .ok()
                .map(|result| result.map(|_| ()).map_err(|e| e.to_string()))
        }

        fn arrivals(&self) -> usize {
            self.attempts.load(Ordering::SeqCst)
        }
    }

    impl Drop for Stand {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    #[tokio::test]
    async fn drive_retry_keeps_every_restriction_until_a_new_explicit_login() {
        use super::{DriveAccess::*, Login};
        let stand = Stand::open(true).await;
        let mut store = stand.store.lock().unwrap();
        let id = &stand.profile.id;
        let root = stand._home.path().join("chosen").canonicalize().unwrap();
        let fresh = |s: &Store| Login::new(s, stand.profile.clone(), Arc::default()).unwrap();
        let mut pane = fresh(&store);
        assert_eq!(pane.disk, Some((root.clone(), WritableFolder)));
        store.set_rdp_read_only_folder(id, &root).unwrap();
        pane.refresh(&store).unwrap();
        assert_eq!(pane.disk, Some((root.clone(), ReadOnlyFolder)));
        store.set_rdp_share(id, &root).unwrap();
        pane.refresh(&store).unwrap();
        assert_eq!(pane.disk, Some((root.clone(), ReadOnlyFolder)));
        let mut replacement = fresh(&store);
        assert_eq!(replacement.disk, Some((root.clone(), WritableFolder)));
        let other = stand._home.path().join("other");
        fs::create_dir(&other).unwrap();
        store.set_rdp_share(id, &other).unwrap();
        pane.refresh(&store).unwrap();
        assert!(pane.disk.is_none());
        store.clear_rdp_share(id).unwrap();
        replacement.refresh(&store).unwrap();
        let mut empty = fresh(&store);
        store.set_rdp_share(id, &root).unwrap();
        for login in [&mut pane, &mut replacement, &mut empty] {
            login.refresh(&store).unwrap();
            assert!(login.disk.is_none());
        }
        let mut directory = fresh(&store);
        fs::remove_dir(&root).unwrap();
        fs::write(&root, b"one").unwrap();
        store.set_rdp_file(id, &root).unwrap();
        directory.refresh(&store).unwrap();
        assert!(directory.disk.is_none());
        let mut file = fresh(&store);
        file.refresh(&store).unwrap();
        assert_eq!(file.disk, Some((root.clone(), SingleFile)));
        fs::remove_file(&root).unwrap();
        fs::create_dir(&root).unwrap();
        store.set_rdp_read_only_folder(id, &root).unwrap();
        file.refresh(&store).unwrap();
        assert!(file.disk.is_none());
    }

    #[tokio::test]
    async fn clipboard_retry_can_only_narrow_the_previous_login() {
        use ptsr_model::rdp::clipboard::Policy as Clip;
        let stand = Stand::open(true).await;
        let mut store = stand.store.lock().unwrap();
        let mut pane = stand.profile.clone();
        let mut draft = ProfileDraft {
            id: Some(pane.id.clone()),
            protocol: pane.protocol,
            host: pane.host.clone(),
            username: pane.username.clone(),
            port: pane.port,
            name: pane.name.clone(),
            folder: pane.folder.clone(),
            icon: None,
            tags: Vec::new(),
            gateway: None,
            resolution: pane.resolution,
            rdp_options: pane.rdp_options,
        };
        let both = Clip {
            to_local: true,
            to_remote: true,
        };
        let inbound = Clip {
            to_local: true,
            to_remote: false,
        };
        let outbound = Clip {
            to_local: false,
            to_remote: true,
        };
        pane.rdp_options.clipboard = both;
        for (saved, expected) in [
            (inbound, inbound),
            (outbound, Clip::default()),
            (both, Clip::default()),
        ] {
            draft.rdp_options.clipboard = saved;
            let mut fresh = store
                .save_profile(draft.clone(), PasswordChange::Keep)
                .unwrap();
            super::refresh_login(&store, &mut pane).unwrap();
            assert_eq!(pane.rdp_options.clipboard, expected);
            super::refresh_login(&store, &mut fresh).unwrap();
            assert_eq!(fresh.rdp_options.clipboard, saved);
        }
        pane.username.push('x');
        assert!(super::refresh_login(&store, &mut pane).is_err());
    }

    #[tokio::test]
    async fn a_vanished_folder_refuses_before_the_first_socket_byte() {
        let stand = Stand::open(false).await;
        let answer = stand
            .attempt()
            .await
            .expect("a refusal must not wait for a socket");
        let error = answer.expect_err("a vanished folder must refuse the login");
        assert!(
            error.contains("недоступен"),
            "the login refused for another reason: {error}"
        );
        // Give a connect that should never happen the time to arrive anyway.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            stand.arrivals(),
            0,
            "the login opened a socket for a folder it had already refused"
        );
    }

    #[tokio::test]
    async fn print_once_respects_the_saved_folder_grant() {
        for kept in [true, false] {
            let stand = Stand::open(kept).await;
            let (tx, rx) = sync_channel(1);
            let (stage_tx, _stage_rx) = ptsr_model::rdp::print_stages();
            let printer = crate::LoginGrant::Printer(Box::new(crate::PrintOnce {
                job: tx,
                attempted: false,
                stage: stage_tx,
            }));
            let result = stand.attempt_with(Some(printer)).await;
            if !kept {
                let error = result.unwrap().unwrap_err();
                assert!(error.contains("недоступен"), "{error}");
            }
            assert_eq!(stand.arrivals(), usize::from(kept), "kept={kept}");
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn a_login_that_may_proceed_really_reaches_the_server() {
        // The counter above is only evidence if the same harness sees a connection
        // when the folder is still there: the grant is read, the drive is built and
        // the first byte leaves. Anything the silent server answers later is not
        // this test's subject.
        let stand = Stand::open(true).await;
        let _ = stand.attempt().await;
        assert_eq!(
            stand.arrivals(),
            1,
            "a permitted login must dial exactly once through the same entry point"
        );
    }

    struct FakePeripheralLink;

    impl ptsr_rdp::session::peripheral::SyntheticLink for FakePeripheralLink {
        fn kind(&self) -> ptsr_model::rdp::peripheral::Kind {
            ptsr_model::rdp::peripheral::Kind::Usb
        }
        fn exchange(&mut self, _: &[u8]) -> Result<Vec<u8>, ptsr_model::rdp::peripheral::Refusal> {
            Ok(b"USB:TEST-01".to_vec())
        }
    }

    struct FakeReader;

    impl ptsr_rdp::session::ReaderSource for FakeReader {
        fn name(&mut self) -> &str {
            "PTSR Reader"
        }
    }

    struct Backend {
        catalog: ptsr_model::rdp::peripheral::Catalog,
        transport: ptsr_model::rdp::peripheral::Support,
    }

    impl ptsr_rdp::session::peripheral::PeripheralBackend for Backend {
        fn supports_scard(&self) -> bool {
            true
        }
        fn support(
            &self,
            _: ptsr_model::rdp::peripheral::Kind,
        ) -> ptsr_model::rdp::peripheral::Support {
            self.transport
        }
        fn catalog(&self) -> ptsr_model::rdp::peripheral::Catalog {
            self.catalog.clone()
        }
        fn open(
            &self,
            descriptor: &ptsr_model::rdp::peripheral::Descriptor,
            _: &ptsr_model::rdp::peripheral::Permit,
        ) -> Result<ptsr_rdp::session::peripheral::Link, ptsr_model::rdp::peripheral::Refusal>
        {
            match descriptor.kind() {
                ptsr_model::rdp::peripheral::Kind::SmartCard => Ok(
                    ptsr_rdp::session::peripheral::Link::SmartCard(Box::new(FakeReader)),
                ),
                _ => Ok(ptsr_rdp::session::peripheral::Link::Synthetic(Box::new(
                    FakePeripheralLink,
                ))),
            }
        }
    }

    fn requested(
        kind: ptsr_model::rdp::peripheral::Kind,
    ) -> (
        ptsr_model::rdp::peripheral::Descriptor,
        ptsr_model::rdp::peripheral::Catalog,
    ) {
        use ptsr_model::rdp::peripheral::{Catalog, Descriptor, KindSet};
        let descriptor = match kind {
            ptsr_model::rdp::peripheral::Kind::Usb => {
                Descriptor::usb(1, "USB TEST-01", 0x1d6b, 0x0104, 0x09).unwrap()
            }
            ptsr_model::rdp::peripheral::Kind::SmartCard => {
                Descriptor::smart_card(2, "PTSR reader", "PTSR Reader").unwrap()
            }
            ptsr_model::rdp::peripheral::Kind::Token => {
                Descriptor::token(3, "Test token", "Synthetic").unwrap()
            }
        };
        let catalog = Catalog::new(KindSet::from_kinds([kind]), vec![descriptor.clone()]);
        (descriptor, catalog)
    }

    #[tokio::test]
    async fn peripheral_refusals_happen_before_the_first_socket_byte() {
        use ptsr_model::rdp::peripheral::State;
        let stand = Stand::open(true).await;
        let (smart, smart_catalog) = requested(ptsr_model::rdp::peripheral::Kind::SmartCard);
        // A descriptor no longer in the backend catalog is stale.
        let (usb, _) = requested(ptsr_model::rdp::peripheral::Kind::Usb);
        let (control, permit) = usb.allow_once();
        let grant = crate::LoginGrant::Peripheral {
            backend: Arc::new(Backend {
                catalog: smart_catalog.clone(),
                transport: ptsr_model::rdp::peripheral::Support::Available,
            }),
            descriptor: usb.clone(),
            permit,
        };
        let error = stand
            .attempt_with(Some(grant))
            .await
            .expect("stale descriptor must not wait")
            .unwrap_err();
        assert!(error.contains("не предлагается"), "{error}");
        assert_eq!(control.state(), State::Denied);

        // A fake USB adapter has no standard RDP transport and must be refused,
        // not presented as a redirected device.
        let (control, permit) = usb.allow_once();
        let (_, usb_catalog) = requested(ptsr_model::rdp::peripheral::Kind::Usb);
        let grant = crate::LoginGrant::Peripheral {
            backend: Arc::new(Backend {
                catalog: usb_catalog,
                transport: ptsr_model::rdp::peripheral::Support::NoTransport,
            }),
            descriptor: usb,
            permit,
        };
        let error = stand
            .attempt_with(Some(grant))
            .await
            .expect("unsupported transport must not wait")
            .unwrap_err();
        assert!(
            error.contains("не предоставляет стандартный канал"),
            "{error}"
        );
        assert_eq!(control.state(), State::Denied);
        assert_eq!(
            control.refusal(),
            Some(ptsr_model::rdp::peripheral::Refusal::Unsupported)
        );

        // A revoked permit is refused before opening anything.
        let (control, permit) = smart.allow_once();
        let (_, catalog) = requested(ptsr_model::rdp::peripheral::Kind::SmartCard);
        permit.close();
        let grant = crate::LoginGrant::Peripheral {
            backend: Arc::new(Backend {
                catalog,
                transport: ptsr_model::rdp::peripheral::Support::Available,
            }),
            descriptor: smart,
            permit,
        };
        let error = stand
            .attempt_with(Some(grant))
            .await
            .expect("revoked permit must not wait")
            .unwrap_err();
        assert!(error.contains("отозвано"), "{error}");
        assert_eq!(control.state(), State::Closed);
        assert_eq!(stand.arrivals(), 0);
    }

    #[tokio::test]
    async fn consented_smartcard_reaches_connect_with_the_standard_link() {
        use ptsr_model::rdp::peripheral::State;
        let stand = Stand::open(true).await;
        let (smart, catalog) = requested(ptsr_model::rdp::peripheral::Kind::SmartCard);
        let (control, permit) = smart.allow_once();
        let grant = crate::LoginGrant::Peripheral {
            backend: Arc::new(Backend {
                catalog,
                transport: ptsr_model::rdp::peripheral::Support::Available,
            }),
            descriptor: smart,
            permit,
        };
        let _ = stand.attempt_with(Some(grant)).await;
        assert_eq!(stand.arrivals(), 1);
        assert!(matches!(control.state(), State::Closed | State::Denied));
    }

    struct CountingBackend {
        inner: Backend,
        calls: Arc<AtomicUsize>,
    }

    impl ptsr_rdp::session::peripheral::PeripheralBackend for CountingBackend {
        fn supports_scard(&self) -> bool {
            self.inner.supports_scard()
        }
        fn support(
            &self,
            kind: ptsr_model::rdp::peripheral::Kind,
        ) -> ptsr_model::rdp::peripheral::Support {
            self.inner.support(kind)
        }
        fn catalog(&self) -> ptsr_model::rdp::peripheral::Catalog {
            self.inner.catalog()
        }
        fn open(
            &self,
            descriptor: &ptsr_model::rdp::peripheral::Descriptor,
            permit: &ptsr_model::rdp::peripheral::Permit,
        ) -> Result<ptsr_rdp::session::peripheral::Link, ptsr_model::rdp::peripheral::Refusal>
        {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.inner.open(descriptor, permit)
        }
    }

    pub(super) fn rdpdr_server_announce() -> Vec<u8> {
        use ptsr_model::rdp::rdpdr::{Pdu, encode};
        encode(&Pdu::ServerAnnounceRequest {
            version_major: 1,
            version_minor: 0x000C,
            client_id: 0x1234_5678,
        })
    }

    pub(super) fn rdpdr_confirm() -> Vec<u8> {
        use ptsr_model::rdp::rdpdr::{Pdu, encode};
        encode(&Pdu::ClientIdConfirm {
            version_major: 1,
            version_minor: 0x000C,
            client_id: 0x1234_5678,
        })
    }

    pub(super) fn rdpdr_server_caps_card() -> Vec<u8> {
        use ptsr_model::rdp::rdpdr;
        let mut out = Vec::new();
        out.extend_from_slice(&rdpdr::COMPONENT_CORE.to_le_bytes());
        out.extend_from_slice(&rdpdr::PKT_SERVER_CAPABILITY.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&44u16.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&[0u8; 36]);
        out.extend_from_slice(&[5, 0, 8, 0, 1, 0, 0, 0]);
        out
    }

    pub(super) fn scard_request(code: u32, words: &[u32]) -> Vec<u8> {
        let mut data = vec![0; 32];
        data[..4].copy_from_slice(&512u32.to_le_bytes());
        data[8..12].copy_from_slice(&code.to_le_bytes());
        let size = (words.len() * 4).next_multiple_of(8);
        let mut out = ((16 + size) as u32).to_le_bytes().to_vec();
        out.extend([1, 0x10, 8, 0, 0xcc, 0xcc, 0xcc, 0xcc]);
        out.extend((size as u32).to_le_bytes());
        out.extend(0u32.to_le_bytes());
        for word in words {
            out.extend(word.to_le_bytes());
        }
        out.resize(20 + size, 0);
        data[4..8].copy_from_slice(&out[..4]);
        data.extend(&out[4..]);
        data
    }

    pub(super) fn rdpdr_device_control(device_id: u32, completion_id: u32, body: &[u8]) -> Vec<u8> {
        use ptsr_model::rdp::rdpdr::{Pdu, encode};
        encode(&Pdu::IoRequest {
            device_id,
            file_id: 0,
            completion_id,
            major_function: ptsr_model::rdp::rdpdr::IRP_DEVICE_CONTROL,
            minor_function: 0,
            body: body.to_vec(),
        })
    }

    pub(super) fn rdpdr_completion(bytes: &[u8]) -> (u32, u32, u32, Vec<u8>) {
        use ptsr_model::rdp::rdpdr;
        assert_eq!(bytes[0..2], rdpdr::COMPONENT_CORE.to_le_bytes());
        assert_eq!(bytes[2..4], rdpdr::PKT_DEVICE_IO_COMPLETION.to_le_bytes());
        (
            u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            bytes[16..].to_vec(),
        )
    }

    fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
    }

    // Send the exact permission created by the rendered dialog through production
    // admission, the reader adapter, RDPDR and an independently decoded LIST_W.
    // The test holds the handler after UI teardown; Drop cannot fake revocation.
    #[cfg(feature = "desktop")]
    #[test]
    fn d6_peripheral_dialog_disconnect_and_loss_stop_the_same_scard_context() {
        use ptsr_desktop::{PtsrApp, egui};
        use ptsr_model::{
            Command, Settings, Snapshot, Stage,
            rdp::rdpdr::{Pdu, encode},
        };
        use std::sync::mpsc::channel;
        fn text(shape: &egui::Shape, clip: egui::Rect, out: &mut Vec<(String, egui::Pos2)>) {
            match shape {
                egui::Shape::Vec(children) => {
                    for item in children {
                        text(item, clip, out)
                    }
                }
                egui::Shape::Text(t) => {
                    let center = t.pos + t.galley.rect.center().to_vec2();
                    if clip.contains(center) {
                        out.push((t.galley.job.text.clone(), center));
                    }
                }
                _ => {}
            }
        }
        for ending in ["disconnect", "controller", "retry", "failed"] {
            let (events, rx) = channel();
            let (sink, commands) = channel();
            let mut app = PtsrApp::new(sink, rx);
            let target = ProfileMeta {
                id: "rdp-qa".into(),
                name: "Device QA".into(),
                folder: String::new(),
                protocol: Protocol::Rdp,
                icon: None,
                host: "fixture.invalid".into(),
                port: 3389,
                username: "qa".into(),
                has_password: false,
                tags: vec![],
                resolution: Default::default(),
                gateway: None,
                rdp_options: Default::default(),
            };
            events
                .send(Event::Snapshot(Snapshot {
                    profiles: vec![target.clone()],
                    settings: Settings {
                        language: Language::En,
                        ssh_metrics: false,
                        ..Default::default()
                    },
                    ..Default::default()
                }))
                .unwrap();
            let (_, setup) = crate::peripherals::desktop_adapters(None);
            let offers = crate::peripherals::peripheral_offers(&setup);
            let [wanted] = offers.catalog().devices() else {
                panic!("single virtual reader required")
            };
            events
                .send(Event::PeripheralOffers {
                    request: 0,
                    offers: offers.clone(),
                })
                .unwrap();
            let ctx = egui::Context::default();
            let mut t = 0.;
            let mut frame = |input| {
                t += 0.08;
                let size = egui::vec2(1200., 800.);
                let output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                        events: input,
                        time: Some(t),
                        ..Default::default()
                    },
                    |ui| app.show(ui),
                );
                let mut labels = Vec::new();
                for s in &output.shapes {
                    text(&s.shape, s.clip_rect, &mut labels);
                }
                labels
            };
            let mut action = |s: &str| {
                let mut previous = None;
                for _ in 0..7 {
                    let labels = frame(vec![]);
                    if let Some((_, pos)) = labels
                        .iter()
                        .filter(|(label, _)| label == s)
                        .min_by(|a, b| a.1.x.total_cmp(&b.1.x))
                    {
                        if previous == Some(*pos) {
                            let pos = *pos;
                            let button = |pressed| egui::Event::PointerButton {
                                pos,
                                pressed,
                                button: egui::PointerButton::Primary,
                                modifiers: egui::Modifiers::NONE,
                            };
                            frame(vec![egui::Event::PointerMoved(pos)]);
                            frame(vec![
                                egui::Event::PointerMoved(pos),
                                button(true),
                                button(false),
                            ]);
                            return;
                        }
                        previous = Some(*pos);
                    }
                }
                panic!("missing or moving control: {s}");
            };
            action("Device QA");
            action("PTSR  ▾");
            action("RDP: peripherals…");
            let Command::QueryPeripheralOffers { request } = commands.try_recv().expect("query")
            else {
                panic!("query not sent")
            };
            events
                .send(Event::PeripheralOffers {
                    request,
                    offers: offers.clone(),
                })
                .unwrap();
            action(&format!(
                "#{} · Smart card (reader): {} · PTSR Reader",
                wanted.id(),
                wanted.name()
            ));
            assert!(commands.try_recv().is_err());
            action("Allow for this login");
            let Command::ConnectPeripheralOnce {
                pane,
                target: address,
                descriptor,
                permit,
                ..
            } = commands.try_recv().unwrap()
            else {
                panic!("one peripheral connection expected")
            };
            assert_eq!(address, target);
            assert_eq!(&descriptor, wanted);
            let (bus, _other) = sync_channel(4);
            let (_sender, stop) = watch::channel(false);
            let lane = Lane {
                id: pane,
                lang: Language::En,
                bus: Bus(bus),
                stop,
                gate: Default::default(),
                connected_at: Arc::default(),
                ready: Arc::default(),
            };
            let Some(crate::LoginGrant::Peripheral {
                backend,
                descriptor,
                permit,
            }) = crate::OpeningIds::new(false)
                .admit_peripheral(
                    pane,
                    &setup,
                    descriptor,
                    permit,
                    &lane.bus,
                    || Ok(lane.lang),
                )
                .unwrap()
            else {
                panic!("admission")
            };
            let mut handler = prepare_peripheral(&lane, backend, &descriptor, permit, None)
                .unwrap()
                .take_rdpdr()
                .unwrap();
            for msg in [
                rdpdr_server_announce(),
                rdpdr_confirm(),
                rdpdr_server_caps_card(),
                encode(&Pdu::DeviceReply {
                    device_id: 3,
                    result_code: 0,
                }),
            ] {
                handler.handle_server_frame(&msg).unwrap();
            }
            let state = |stage| Event::State {
                pane,
                stage,
                message: String::new(),
            };
            events.send(state(Stage::Connecting)).unwrap();
            events.send(state(Stage::Connected)).unwrap();
            let mut invoke = |cid, request: &[u8]| {
                let replies = handler
                    .handle_server_frame(&rdpdr_device_control(3, cid, request))
                    .unwrap();
                assert_eq!(replies.len(), 1);
                let (d, c, status, bytes) = rdpdr_completion(&replies[0]);
                assert_eq!((d, c), (3, cid));
                (status, bytes)
            };
            let (status, created) = invoke(1, &scard_request(0x0009_0014, &[0]));
            assert_eq!((status, u32_at(&created, 36)), (0, Some(1)));
            let list = scard_request(0x0009_002c, &[4, 0x0002_0000, 0, 0, 0, 128, 4, 1]);
            let (status, got) = invoke(2, &list);
            let units: Vec<_> = "PTSR Reader\0\0"
                .encode_utf16()
                .flat_map(u16::to_le_bytes)
                .collect();
            assert_eq!((status, u32_at(&got, 20)), (0, Some(0)));
            assert_eq!(&got[36..36 + units.len()], units);
            match ending {
                "disconnect" => action("Disconnect peripheral"),
                "controller" => drop(events),
                "failed" => events.send(state(Stage::Failed)).unwrap(),
                "retry" => events.send(state(Stage::Connecting)).unwrap(),
                _ => unreachable!(),
            }
            let labels = frame(vec![]);
            let (status, reply) = invoke(3, &list);
            assert_eq!(
                status,
                ptsr_rdp::session::rdpdr::STATUS_INVALID_HANDLE,
                "reader after {ending}"
            );
            assert_eq!(reply, vec![0; 4]);
            assert!(!labels.iter().any(|(s, _)| s.contains("channel open")));
            let (again, _) = invoke(4, &scard_request(0x0009_0014, &[0]));
            assert_eq!(again, ptsr_rdp::session::rdpdr::STATUS_INVALID_HANDLE);
        }
    }

    #[test]
    fn prepared_smartcard_d6_same_name_removal_isolated_between_open_panes() {
        use ptsr_model::rdp::peripheral::{
            Catalog, Descriptor, Kind, KindSet, PeripheralPolicy, Permit, Refusal, State, Support,
        };
        use ptsr_model::rdp::rdpdr::{Pdu, encode};
        use ptsr_rdp::session::peripheral::{Link, PeripheralBackend};

        struct Source(u32, Arc<Mutex<Vec<u32>>>);
        impl ptsr_rdp::session::ReaderSource for Source {
            fn name(&mut self) -> &str {
                self.1.lock().unwrap().push(self.0);
                "PTSR Reader"
            }
        }
        struct Readers {
            catalog: Mutex<Catalog>,
            opens: Mutex<Vec<u32>>,
            reads: Arc<Mutex<Vec<u32>>>,
        }
        impl PeripheralBackend for Readers {
            fn supports_scard(&self) -> bool {
                true
            }
            fn support(&self, _: Kind) -> Support {
                Support::Available
            }
            fn catalog(&self) -> Catalog {
                self.catalog.lock().unwrap().clone()
            }
            fn open(&self, d: &Descriptor, permit: &Permit) -> Result<Link, Refusal> {
                assert_eq!(permit.descriptor(), d);
                self.opens.lock().unwrap().push(d.id());
                Ok(Link::SmartCard(Box::new(Source(
                    d.id(),
                    self.reads.clone(),
                ))))
            }
        }

        let first = Descriptor::smart_card(1, "Shared", "PTSR Reader").unwrap();
        let second = Descriptor::smart_card(2, "Shared", "PTSR Reader").unwrap();
        let usb = Descriptor::usb(3, "USB", 1, 1, 1).unwrap();
        let token = Descriptor::token(4, "Token", "Synthetic").unwrap();
        let readers = Arc::new(Readers {
            catalog: Mutex::new(Catalog::new(
                KindSet::all(),
                vec![first.clone(), second.clone(), usb.clone(), token.clone()],
            )),
            opens: Mutex::default(),
            reads: Arc::default(),
        });
        let setup = crate::PeripheralSetup {
            peripheral: Some(readers.clone()),
            policy: PeripheralPolicy::allow_all(),
        };
        let offers = crate::peripherals::peripheral_offers(&setup);
        let (halt, _stop) = watch::channel(false);
        let (bus, _events) = sync_channel::<Event>(16);
        let lane = |id| Lane {
            id,
            lang: Language::En,
            bus: Bus(bus.clone()),
            stop: halt.subscribe(),
            gate: Arc::new(Mutex::new(None)),
            connected_at: Arc::default(),
            ready: Arc::new(AtomicBool::new(false)),
        };
        for unsupported in [usb, token] {
            assert_eq!(offers.support(unsupported.kind()), Support::NoTransport);
            assert!(!offers.offers(&unsupported));
            let (control, permit) = unsupported.allow_once();
            assert!(
                prepare_peripheral(&lane(9), readers.clone(), &unsupported, permit, None).is_err()
            );
            assert_eq!(
                control.snapshot(),
                (State::Denied, Some(Refusal::Unsupported))
            );
        }
        assert!(readers.opens.lock().unwrap().is_empty());
        let mut ids = crate::OpeningIds::new(false);
        let (sender, events) = sync_channel::<Event>(4);
        let admission_bus = Bus(sender);
        let mut open = |pane, chosen: &Descriptor| {
            assert!(offers.offers(chosen));
            let (control, permit) = chosen.allow_once();
            let Some(crate::LoginGrant::Peripheral {
                backend,
                descriptor,
                permit,
            }) = ids
                .admit_peripheral(pane, &setup, chosen.clone(), permit, &admission_bus, || {
                    Ok(Language::En)
                })
                .unwrap()
            else {
                panic!("expected a single peripheral grant");
            };
            assert_eq!(&descriptor, chosen);
            let mut device = prepare_peripheral(&lane(pane), backend, &descriptor, permit, None)
                .unwrap()
                .take_rdpdr()
                .unwrap();
            for frame in [
                rdpdr_server_announce(),
                rdpdr_confirm(),
                rdpdr_server_caps_card(),
            ] {
                device.handle_server_frame(&frame).unwrap();
            }
            assert_eq!(control.state(), State::Announced);
            let reply = encode(&Pdu::DeviceReply {
                device_id: 3,
                result_code: 0,
            });
            device.handle_server_frame(&reply).unwrap();
            assert_eq!(control.state(), State::Open);
            let start = rdpdr_device_control(3, 1, &scard_request(0x0009_0014, &[0]));
            let frames = device.handle_server_frame(&start).unwrap();
            let (id, cid, status, payload) = rdpdr_completion(&frames[0]);
            assert_eq!((id, cid, status, u32_at(&payload, 36)), (3, 1, 0, Some(1)));
            (control, device)
        };
        let (a, mut left) = open(11, &first);
        let (b, mut right) = open(12, &second);
        assert_eq!(*readers.opens.lock().unwrap(), [1, 2]);
        *readers.catalog.lock().unwrap() = Catalog::new(KindSet::all(), vec![second.clone()]);
        let list = rdpdr_device_control(
            3,
            2,
            &scard_request(0x0009_002c, &[4, 0x0002_0000, 0, 0, 0, 128, 4, 1]),
        );
        let invalid = ptsr_rdp::session::rdpdr::STATUS_INVALID_HANDLE;
        let frames = left.handle_server_frame(&list).unwrap();
        let (id, cid, status, _) = rdpdr_completion(&frames[0]);
        assert_eq!((id, cid, status), (3, 2, invalid));
        assert_eq!(a.snapshot(), (State::Closed, Some(Refusal::Unavailable)));
        assert!(readers.reads.lock().unwrap().is_empty());
        // A stale selection targeting the other, still open pane must not
        // publish a terminal state to that pane's receiver.
        let (stale, permit) = first.allow_once();
        let duplicate =
            ids.admit_peripheral(12, &setup, first.clone(), permit, &admission_bus, || {
                Ok(Language::En)
            });
        assert!(matches!(
            events.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Empty)
        ));
        assert!(
            duplicate
                .err()
                .is_some_and(|e| e.to_string().contains("Duplicate tab ID"))
        );
        assert_eq!(stale.state(), State::Closed);
        assert_eq!(b.state(), State::Open);
        let frames = right.handle_server_frame(&list).unwrap();
        let (id, cid, status, payload) = rdpdr_completion(&frames[0]);
        assert_eq!((id, cid, status, u32_at(&payload, 20)), (3, 2, 0, Some(0)));
        let name: Vec<_> = "PTSR Reader"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert!(payload[36..].starts_with(&name));
        assert_eq!(*readers.reads.lock().unwrap(), [2]);
        *readers.catalog.lock().unwrap() = Catalog::new(KindSet::all(), vec![first, second]);
        let frames = left.handle_server_frame(&list).unwrap();
        assert_eq!(rdpdr_completion(&frames[0]).2, invalid);
        assert_eq!(*readers.opens.lock().unwrap(), [1, 2]);
        assert_eq!(*readers.reads.lock().unwrap(), [2]);
        drop(right);
        assert_eq!(b.snapshot(), (State::Closed, None));
    }

    #[tokio::test]
    async fn prepared_smartcard_reaches_open_valid_irp_and_revocation_without_manual_advance() {
        use ptsr_model::rdp::peripheral::{Kind, PeripheralPolicy, Support};
        let (smart, catalog) = requested(ptsr_model::rdp::peripheral::Kind::SmartCard);
        let calls = Arc::new(AtomicUsize::new(0));
        let backend = CountingBackend {
            inner: Backend {
                catalog,
                transport: ptsr_model::rdp::peripheral::Support::Available,
            },
            calls: calls.clone(),
        };
        let (halt, _stop) = watch::channel(false);
        let (bus, _events) = sync_channel::<Event>(16);
        let lane = Lane {
            id: 1,
            lang: Language::Ru,
            bus: Bus(bus),
            stop: halt.subscribe(),
            gate: Arc::new(Mutex::new(None)),
            connected_at: Arc::default(),
            ready: Arc::new(AtomicBool::new(false)),
        };
        let counting = crate::PeripheralSetup {
            peripheral: Some(Arc::new(backend)),
            policy: PeripheralPolicy::allow_all(),
        };
        check_reader_roundtrip(&lane, &counting, smart);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Use the same adapters as launch, without starting a store or an OS window.
        let (rdp, desktop) = crate::peripherals::desktop_adapters(None);
        assert!(rdp.grant.is_none() && rdp.audio.is_none());
        let offers = crate::peripherals::peripheral_offers(&desktop);
        assert_eq!(offers.support(Kind::Usb), Support::NoTransport);
        assert_eq!(offers.support(Kind::Token), Support::NoTransport);
        let [reader] = offers.catalog().devices() else {
            panic!("expected one synthetic reader");
        };
        assert_eq!(reader.kind(), Kind::SmartCard);
        check_reader_roundtrip(&lane, &desktop, reader.clone());
    }

    fn check_reader_roundtrip(
        lane: &Lane,
        setup: &crate::PeripheralSetup,
        smart: ptsr_model::rdp::peripheral::Descriptor,
    ) {
        use ptsr_model::rdp::peripheral::{Refusal, State};
        let (control, permit) = smart.allow_once();
        let grant = crate::OpeningIds::new(false)
            .admit_peripheral(lane.id, setup, smart, permit, &lane.bus, || Ok(lane.lang))
            .unwrap();
        let Some(crate::LoginGrant::Peripheral {
            backend,
            descriptor,
            permit,
        }) = grant
        else {
            panic!("missing one-time grant");
        };
        let mut device = prepare_peripheral(lane, backend, &descriptor, permit, None)
            .expect("standard smart-card link")
            .take_rdpdr()
            .expect("RDPDR reader");
        assert_eq!(control.state(), State::Granted);

        let replies = device
            .handle_server_frame(&rdpdr_server_announce())
            .unwrap();
        assert_eq!(replies.len(), 2);
        device.handle_server_frame(&rdpdr_confirm()).unwrap();
        let replies = device
            .handle_server_frame(&rdpdr_server_caps_card())
            .unwrap();
        assert_eq!(replies.len(), 2);
        assert_eq!(control.state(), State::Announced);
        let replies = device
            .handle_server_frame(&{
                use ptsr_model::rdp::rdpdr::{Pdu, encode};
                encode(&Pdu::DeviceReply {
                    device_id: 3,
                    result_code: 0,
                })
            })
            .unwrap();
        assert!(replies.is_empty());
        assert_eq!(control.state(), State::Open);

        let start = rdpdr_device_control(3, 1, &scard_request(0x0009_0014, &[0]));
        let replies = device.handle_server_frame(&start).unwrap();
        assert_eq!(replies.len(), 1);
        let (dev, cid, status, payload) = rdpdr_completion(&replies[0]);
        assert_eq!((dev, cid, status), (3, 1, 0));
        assert_eq!(u32_at(&payload, 36), Some(1));

        let list = rdpdr_device_control(
            3,
            2,
            &scard_request(0x0009_002c, &[4, 0x0002_0000, 0, 0, 0, 128, 4, 1]),
        );
        let replies = device.handle_server_frame(&list).unwrap();
        let (_, cid, status, payload) = rdpdr_completion(&replies[0]);
        assert_eq!((cid, status), (2, 0));
        let name: Vec<u8> = "PTSR Reader\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(&payload[36..36 + name.len()], name);

        control.disconnect();
        assert_eq!(control.state(), State::Closed);
        let late = rdpdr_device_control(
            3,
            3,
            &scard_request(0x0009_002c, &[4, 0x0002_0000, 0, 0, 0, 128, 4, 1]),
        );
        let replies = device.handle_server_frame(&late).unwrap();
        let (_, _, status, _) = rdpdr_completion(&replies[0]);
        assert_eq!(status, ptsr_rdp::session::rdpdr::STATUS_INVALID_HANDLE);
        assert_eq!(control.refusal(), None::<Refusal>);
    }
}

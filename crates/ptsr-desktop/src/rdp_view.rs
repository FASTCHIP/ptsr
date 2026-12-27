//! Embedded graphical surface. Never routes local clipboard or terminal events to RDP.
use eframe::egui::{
    self, Color32, Event, Key, Modifiers, PointerButton, Pos2, Rect, Response, Sense,
    TextureHandle, Ui, Vec2, WidgetInfo, WidgetType,
};
use ptsr_model::{
    Language, PaneId,
    rdp::{Button, Input, Screen, display::DisplayPoint, display::Layout, metrics::Reading},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
enum Presentation {
    #[default]
    Live,
    Waiting,
    FirstFrame(u64),
}

#[derive(Default)]
pub(crate) struct Desktop {
    screen: Option<Screen>,
    attached_id: Option<ptsr_model::rdp::ScreenId>,
    presentation: Presentation,
    image: Option<(TextureHandle, (u16, u16))>,
    input: Capture,
    resize: super::rdp_resize::Planner,
    reading: Option<Reading>,
    drive_access: Option<ptsr_model::rdp::DriveAccess>,
    text_access: Option<(ptsr_model::rdp::clipboard::Policy, bool)>,
    pub shrink_only: bool,
    /// Explicit opt-out follows this pane, never the saved profile.
    pub no_drive_or_text: bool,
    pub joint: bool,
    // An admitted stop also covers automatic retries of this pane. Keep the
    // measured access visible until the worker confirms the stop.
    pub text_stop_requested: bool,
    pub drive_stop_requested: bool,
    pub delivery: Option<crate::rdp_delivery::Delivery>,
    /// Observer and revocation handle for the one granted peripheral. Present
    /// only on a login the user approved in the peripheral consent dialog.
    pub device: Option<ptsr_model::rdp::peripheral::Control>,
    pub card: Option<ptsr_model::rdp::card::Control>,
    pub print: Option<PrintJob>,
    print_stage: ptsr_model::rdp::PrintStage,
    print_notice: Option<PrintNotice>,
    pub(crate) print_session_ended: bool,
    /// Pane-owned controls for one-shot system audio; dropping either stops
    /// that direction. They never outlive the login that was granted.
    pub output_audio: Option<ptsr_model::rdp::audio::Control>,
    pub input_audio: Option<ptsr_model::rdp::audio::Control>,
    /// Directions explicitly chosen in the one-shot audio dialog. `Some` with a
    /// missing control means the user left that direction off; it is shown as
    /// "off" instead of being silently omitted.
    pub audio_choice: Option<(bool, bool)>,
    pub sound: Option<std::sync::Weak<ptsr_model::rdp::SoundMeter>>,
    pub tone: Option<Box<ToneProgress>>,
    // A failed attempt can be retried before the first Connected event.
    // Only the original transport owns this probe, including during setup.
    pub reader_requested: std::sync::Weak<std::sync::atomic::AtomicBool>,
}

pub(crate) struct ToneProgress {
    pub updates: std::sync::mpsc::Receiver<usize>,
    pub samples: usize,
}

/// One receiver per explicitly approved login, never stored in the group or layout.
pub(crate) enum PrintJob {
    Waiting(PrintWaiting),
    Ready(Vec<u8>),
    Delivery(crate::print::Delivery),
}

pub(crate) struct PrintWaiting {
    pub job: std::sync::mpsc::Receiver<Vec<u8>>,
    stage: ptsr_model::rdp::PrintStageReceiver,
    #[cfg(test)]
    pub before_job_poll: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl PrintWaiting {
    pub fn new(
        job: std::sync::mpsc::Receiver<Vec<u8>>,
        stage: ptsr_model::rdp::PrintStageReceiver,
    ) -> Self {
        Self {
            job,
            stage,
            #[cfg(test)]
            before_job_poll: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrintNotice {
    Refused,
    Revoked,
    Aborted,
    DeliveryFailed,
    ConnectionLost,
    ReceiverClosed,
    Unsupported,
    TrackingStopped,
}

impl PrintNotice {
    fn message(self, lang: Language) -> &'static str {
        match self {
            Self::Refused => lang.text(
                "Сервер отклонил устройство печати.",
                "The server refused the printer device.",
            ),
            Self::Revoked => lang.text("Приём отозван.", "Receipt revoked."),
            Self::Aborted => lang.text("Сервер прервал задание.", "The server aborted the job."),
            Self::DeliveryFailed => lang.text(
                "Локальный приёмник не принял задание.",
                "The local receiver did not accept the job.",
            ),
            Self::ConnectionLost => lang.text(
                "Соединение потеряно: задание не получено.",
                "Connection lost: no job received.",
            ),
            Self::ReceiverClosed => lang.text(
                "Приёмник закрыт до получения задания.",
                "The receiver was closed before a job arrived.",
            ),
            Self::Unsupported => lang.text(
                "Сервер не предложил печать. Приём завершён без задания.",
                "Server did not offer printing. Receipt ended without a job.",
            ),
            Self::TrackingStopped => lang.text(
                "Ожидание остановлено. Исход неизвестен, повторной отправки не будет.",
                "Stopped waiting. Outcome unknown; the job will not be resent.",
            ),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrintControl {
    None,
    Save(bool),
    Choose,
    Revoke,
}

impl Desktop {
    /// Only the mechanism actually confirmed by the active login is shown.
    pub fn nla_label(&self, lang: Language) -> &'static str {
        use ptsr_model::rdp::NlaPackage;
        match self.screen.as_ref().and_then(Screen::nla_package) {
            Some(NlaPackage::Kerberos) => lang.text(
                "NLA / CredSSP: согласован Kerberos",
                "NLA / CredSSP: Kerberos negotiated",
            ),
            Some(NlaPackage::Ntlm) => lang.text(
                "NLA / CredSSP: согласован NTLM",
                "NLA / CredSSP: NTLM negotiated",
            ),
            None => lang.text("NLA / CredSSP: неизвестно", "NLA / CredSSP: unknown"),
        }
    }

    /// Last texture submitted by this session, not a pending resize request.
    pub fn displayed_size(&self) -> Option<(u16, u16)> {
        self.image.as_ref().map(|(_, size)| *size)
    }

    pub fn print_controls(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        blocked: bool,
        pane: PaneId,
    ) -> PrintControl {
        use std::sync::mpsc::TryRecvError;
        let t = |a, b| lang.text(a, b);
        let clicked = |ui: &mut Ui, action: &str, label: &str| {
            ui.push_id(("print", pane, action), |ui| {
                ui.add_enabled(!blocked, egui::Button::new(label)).clicked()
            })
            .inner
        };
        if let Some(PrintJob::Waiting(wait)) = &mut self.print {
            use ptsr_model::rdp::PrintStage as Stage;
            if let Some(stage) = wait.stage.latest_progress() {
                self.print_stage = stage;
            }
            #[cfg(test)]
            if let Some(publish) = wait.before_job_poll.take() {
                publish();
            }
            // The worker publishes the terminal reason before dropping the sender.
            let job = wait.job.try_recv();
            let notice = match wait.stage.take_stop_reason() {
                Some(Stage::Unsupported) => Some(PrintNotice::Unsupported),
                Some(Stage::Refused) => Some(PrintNotice::Refused),
                Some(Stage::Revoked) => Some(PrintNotice::Revoked),
                Some(Stage::Aborted) => Some(PrintNotice::Aborted),
                Some(Stage::DeliveryFailed) => Some(PrintNotice::DeliveryFailed),
                _ if matches!(job, Err(TryRecvError::Disconnected)) => {
                    Some(if self.print_session_ended {
                        PrintNotice::ConnectionLost
                    } else {
                        PrintNotice::ReceiverClosed
                    })
                }
                _ => None,
            };
            if let Some(reason) = notice {
                self.print = None;
                self.print_notice = Some(reason);
            } else if let Ok(bytes) = job {
                self.print = Some(PrintJob::Ready(bytes));
                self.print_notice = None;
            } else {
                let status = match self.print_stage {
                    Stage::Negotiating => t(
                        "Согласование канала печати…",
                        "Negotiating the print channel…",
                    ),
                    Stage::Confirmed => t(
                        "Сервер подтвердил устройство печати; ожидание задания…",
                        "The server confirmed the printer device; waiting for a job…",
                    ),
                    Stage::Receiving => t("Получение задания…", "Receiving the job…"),
                    Stage::Received => t("Задание получено…", "Job received…"),
                    Stage::CapabilityMissing => t(
                        "Сервер не предложил поддержку печати; задание не будет принято без новой возможности.",
                        "The server did not offer printer support; no job will be accepted without a new capability.",
                    ),
                    _ => t("Ожидание задания печати", "Waiting for print job"),
                };
                ui.small(status);
                if clicked(ui, "revoke", t("Отозвать приём", "Revoke receipt")) {
                    return PrintControl::Revoke;
                }
            }
        }
        if let Some(notice) = self.print_notice {
            ui.small(notice.message(lang));
        }
        if let Some(PrintJob::Delivery(sent)) = &mut self.print
            && ui
                .push_id(("print", pane, "delivery"), |ui| sent.ui(ui, lang, blocked))
                .inner
        {
            if sent.tracking_stopped() {
                self.print_notice = Some(PrintNotice::TrackingStopped);
            }
            self.print = None;
        }
        if let Some(PrintJob::Ready(bytes)) = &self.print {
            ui.label(format!(
                "{}: {} {}",
                t("Задание печати", "Print job"),
                bytes.len(),
                t("байт", "bytes")
            ));
            if clicked(ui, "save", t("Сохранить .prn…", "Save .prn…")) {
                return PrintControl::Save(false);
            }
            if crate::print::can_export(bytes)
                && clicked(ui, "export-pdf", t("В PDF…", "Save PDF…"))
            {
                return PrintControl::Save(true);
            }
            if clicked(ui, "choose", t("Выбрать принтер…", "Choose printer…")) {
                return PrintControl::Choose;
            }
            if clicked(ui, "discard", t("Сбросить задание", "Discard job")) {
                self.print = None;
            }
        }
        PrintControl::None
    }
}

/// What one drawn frame produced: pointer/keyboard input for the session and,
/// when the viewport settled on a different size, one resize request.
#[derive(Default)]
pub(crate) struct Shown {
    pub inputs: Vec<Input>,
    pub resize: Option<(u16, u16)>,
}

// egui derives `repeat` from a window-wide set of logical names, not from
// the hardware position. One held switch can produce several names, and a
// stranded name can next be typed on a different physical switch entirely.
#[derive(Default, Clone)]
struct LayoutHistory {
    names: BTreeMap<Key, (u8, bool)>,
    stranded: BTreeSet<Key>,
}

impl LayoutHistory {
    fn is_empty(&self) -> bool {
        self.names.is_empty() && self.stranded.is_empty()
    }

    fn press(&mut self, scan: (u8, bool), key: Key) -> bool {
        // Two different positions can produce the same logical name while
        // both are held. egui marks the second one as repeat even before the
        // first release. Physical ownership still wins for an actual hold.
        let previous = self.names.insert(key, scan);
        self.stranded.remove(&key) || previous.is_some_and(|other| other != scan)
    }

    fn release(&mut self, scan: (u8, bool), key: Key) {
        self.stranded.remove(&key);
        self.names.remove(&key);
        self.names.retain(|name, pos| {
            if *pos == scan {
                self.stranded.insert(*name);
                false
            } else {
                true
            }
        });
    }
}

/// Window-wide physical holds, never the keys announced to a session.
#[derive(Default)]
pub(crate) struct RdpKeyHolds {
    ordinary: BTreeMap<(u8, bool), Key>,
    layout_history: LayoutHistory,
    sides: [[bool; 2]; 3],
    unknown: [bool; 3],
}

impl RdpKeyHolds {
    fn local_press(&mut self, event: &Event) -> bool {
        let Event::Key {
            key,
            physical_key,
            pressed: true,
            ..
        } = *event
        else {
            return false;
        };
        if let Some((i, side)) = modifier_side(physical_key.unwrap_or(key)) {
            self.sides[i][side] = true;
        } else if let Some(scan) = physical_key.and_then(scancode) {
            self.layout_history.press(scan, key);
            self.ordinary.entry(scan).or_insert(key);
        }
        true
    }

    // Keys pressed outside an RDP pane stay local until a trusted release.
    // Track physical positions for repeat disambiguation, never text or IME data.
    pub(crate) fn observe_releases(&mut self, ui: &Ui, local: bool) {
        if !local
            && self.ordinary.is_empty()
            && self.layout_history.is_empty()
            && self.sides == [[false; 2]; 3]
            && !self.unknown.contains(&true)
        {
            return;
        }
        ui.input(|input| {
            if !window_focused(input) {
                if local {
                    for event in presses_before_blur(input) {
                        self.local_press(event);
                    }
                }
                return;
            }
            for event in &input.events {
                if local && self.local_press(event) {
                    continue;
                }
                let Some((identity, key)) = key_release(event, &mut self.layout_history) else {
                    continue;
                };
                if let Some((i, side)) = modifier_side(identity) {
                    self.sides[i][side] = false;
                } else if let Some(scan) = scancode(identity) {
                    retire_position(&mut self.ordinary, &mut self.layout_history, scan, key);
                }
            }
            let m = input.modifiers;
            for (i, held) in [m.ctrl, m.shift, m.alt].into_iter().enumerate() {
                if !self.sides[i].contains(&true) {
                    // Without a physical side the mask is the only evidence.
                    // Never start a new block while an RDP pane owns input.
                    self.unknown[i] = held && (local || self.unknown[i]);
                }
            }
        });
    }
}

impl Desktop {
    /// A new session replaces the one before it wholesale: the framebuffer, the
    /// measured numbers, held input and the resize planner all belonged to the
    /// session that died. Leaving the planner alone is what kept the pane
    /// letterboxed after an automatic reconnect: the desktop is back at the
    /// profile size, but a remembered request and its cooldown still said "this
    /// viewport was already served". `shrink_only` is a view preference, not
    /// session state, so it survives.
    ///
    /// Reactivation republishes the same shared Screen with a new generation.
    /// Keep channel state and the last attempted viewport in that case.
    fn attach(&mut self, screen: Screen) {
        if screen.activation_expired() {
            return;
        }
        if self
            .screen
            .as_ref()
            .is_some_and(|s| s.same_session(&screen))
        {
            self.image = None;
            self.input.forget_held();
        } else {
            self.detach();
        }
        self.attached_id = Some(screen.id());
        self.screen = Some(screen);
    }

    // The app drains its queue after egui has already sampled RawInput. Until
    // this image has been painted, that input belongs to a different surface.
    pub fn attach_queued(&mut self, screen: Screen) {
        if screen.activation_expired() {
            return;
        }
        if self.attached_id.as_ref() == Some(&screen.id()) {
            return;
        }
        self.attach(screen);
        self.presentation = Presentation::Waiting;
    }

    /// Identity of the screen this window currently presents, if any. Input
    /// commands carry it so the controller never binds them to a later login.
    pub fn input_binding(&self) -> Option<ptsr_model::command_queue::DisplayBinding> {
        Some(ptsr_model::command_queue::DisplayBinding {
            screen: self.attached_id?,
            // Screen may already contain the next frame. Pixels came from the texture.
            source: self.image.as_ref().map(|(_, size)| *size),
        })
    }

    /// Only the last pass of a frame can present a new screen to the user.
    pub(crate) fn discard_first_paint(&mut self, frame: u64) {
        if matches!(self.presentation, Presentation::FirstFrame(n) if n == frame) {
            self.presentation = Presentation::Waiting;
        }
    }

    pub fn screen_id(&self) -> Option<ptsr_model::rdp::ScreenId> {
        self.attached_id
    }

    pub fn current_layout(&self) -> Layout {
        self.screen
            .as_ref()
            .and_then(Screen::layout)
            .or_else(|| {
                self.screen
                    .as_ref()
                    .and_then(Screen::dimensions)
                    .map(|(w, h)| Layout::single(w, h))
            })
            .unwrap_or_else(|| Layout::single(1024, 768))
    }

    /// Retire the dead session before the next Connected can paint it.
    /// Keep pane preferences, input focus and any pending print job.
    pub fn detach(&mut self) {
        self.screen = None;
        self.attached_id = None;
        self.image = None;
        self.input.forget_held();
        self.resize.lost();
        self.reading = None;
        self.drive_access = None;
        self.text_access = None;
        self.delivery = None;
    }

    /// Keep the local job and receipt across transport teardown, not the grant.
    pub(crate) fn reset_after_session(&mut self) {
        let waiting = matches!(self.print, Some(PrintJob::Waiting(_)));
        // The backend can exit before the receiver. End permission now,
        // retaining the observer for the original refusal and the print job.
        if let Some(device) = self.device.as_ref() {
            device.finish();
        }
        *self = Self {
            card: self.card.take().inspect(|c| c.stop()),
            device: self.device.take(),
            no_drive_or_text: self.no_drive_or_text,
            joint: self.joint,
            print: self.print.take(),
            print_stage: self.print_stage,
            print_notice: self.print_notice,
            print_session_ended: self.print_session_ended || waiting,
            ..Self::default()
        };
    }

    pub fn set_text_access(&mut self, policy: ptsr_model::rdp::clipboard::Policy, ready: bool) {
        if self.screen.is_some() {
            if self.text_access != Some((policy, ready)) {
                self.cancel_delivery(true);
            }
            self.text_access = Some((policy, ready));
        }
    }

    pub fn text_access(&self) -> Option<(ptsr_model::rdp::clipboard::Policy, bool)> {
        self.text_access
    }

    pub fn text_access_label(&self, lang: Language) -> Option<&'static str> {
        let (policy, ready) = self.text_access?;
        Some(match (policy.to_remote, policy.to_local, ready) {
            (false, false, _) => lang.text("Буфер сейчас: выключен", "Clipboard now: off"),
            (_, _, false) => lang.text(
                "Буфер сейчас: ожидание канала",
                "Clipboard now: waiting for channel",
            ),
            (true, true, true) => lang.text(
                "Буфер сейчас: оба направления",
                "Clipboard now: both directions",
            ),
            (true, false, true) => lang.text(
                "Буфер сейчас: только в сеанс",
                "Clipboard now: to session only",
            ),
            (false, true, true) => lang.text(
                "Буфер сейчас: только из сеанса",
                "Clipboard now: from session only",
            ),
        })
    }

    pub fn set_drive_access(&mut self, access: Option<ptsr_model::rdp::DriveAccess>) {
        if self.screen.is_some() {
            if self.drive_access != access {
                self.cancel_delivery(false);
            }
            self.drive_access = access;
        }
    }

    pub fn drive_access(&self) -> Option<ptsr_model::rdp::DriveAccess> {
        self.drive_access
    }

    /// The pane could not hand the size to a session at all, so nothing was
    /// asked: the planner forgets it and the same viewport asks again as soon as
    /// a session is back, instead of staying letterboxed until the pane closes.
    pub fn resize_lost(&mut self) {
        self.resize.lost();
    }

    /// The numbers the session measured. A later reading replaces an older one;
    /// absent values stay absent instead of turning into zeroes.
    pub fn measure(&mut self, reading: Reading) {
        self.reading = Some(reading);
    }

    pub fn release(&mut self) -> Vec<Input> {
        // Tab switches can release a drag after a layout change. Clamp to a
        // current confirmed panel, not into an internal hole.
        if self.input.buttons.contains(&true)
            && let Some((x, y)) = self
                .screen
                .as_ref()
                .and_then(|screen| screen.clamp_point(self.input.last.0, self.input.last.1))
        {
            self.input.last = (x, y);
        }
        self.input.release()
    }

    pub(crate) fn key_holds(&self) -> RdpKeyHolds {
        let input = &self.input;
        RdpKeyHolds {
            ordinary: input.ordinary_held.clone(),
            layout_history: input.layout_history.clone(),
            sides: input.modifier_sides,
            unknown: std::array::from_fn(|i| {
                input.suppressed_modifiers[i]
                    || input.precapture_modifiers[i]
                    || input.modifiers[i]
                    || input.released_on_capture_loss[i]
            }),
        }
    }

    pub(crate) fn suppress_foreign_holds(&mut self, holds: &RdpKeyHolds) {
        self.input.ordinary_held.extend(&holds.ordinary);
        self.input.layout_history.clone_from(&holds.layout_history);
        for (i, sides) in holds.sides.into_iter().enumerate() {
            for (side, held) in sides.into_iter().enumerate() {
                self.input.modifier_sides[i][side] |= held;
                self.input.modifier_tracked[i] |= held;
            }
            self.input.suppressed_modifiers[i] |= holds.unknown[i];
        }
    }

    // Dispatch this frame once. A dialog can consume an up and another down
    // at the same physical position. A later release-only pass would mistake
    // the old up for the end of the new hold. A passive surface, unlike an
    // active pane behind a dialog, must never start tracking a press.
    pub(crate) fn observe_waiting_keys(&mut self, ui: &Ui, active: bool) {
        if !active {
            self.observe_rdp_releases(ui);
        } else if ui.is_enabled() && !egui::Popup::is_any_open(ui.ctx()) {
            self.input.observe_unpresented_frame(ui);
        } else {
            self.observe_blocked_keys(ui);
        }
    }

    pub(crate) fn observe_active_wait(&mut self, ui: &Ui, enabled: bool) {
        if enabled {
            self.observe_waiting_keys(ui, true);
        } else {
            self.observe_blocked_keys(ui);
        }
    }

    // A dialog owns any physical press even before it sees the release. A
    // passive modifier mask alone is not a new press on a blocked surface.
    // Record no text, pointer activity, focus, or commands for the dialog.
    pub(crate) fn observe_blocked_keys(&mut self, ui: &Ui) {
        ui.input(|input| {
            if window_focused(input) {
                for event in &input.events {
                    if matches!(
                        event,
                        Event::Key {
                            physical_key: Some(_),
                            ..
                        }
                    ) {
                        self.input.observe_unannounced_key(event);
                    } else {
                        self.input.observe_key_up(event);
                    }
                }
                self.input.filter_modifiers(input.modifiers);
            } else {
                self.input.observe_before_blur(input);
            }
        });
    }

    // No image widget on a hidden tab. Retire only
    // outstanding holds; never acquire focus or enqueue input here.
    pub(crate) fn observe_rdp_releases(&mut self, ui: &Ui) {
        // Zoom belongs to the window. Date the change while this tab is
        // hidden, not on its next click. A switch in this frame is still stale.
        if self.input.pixels_per_point.is_some() {
            self.input.observe_scale(ui.ctx());
        }
        if self.input.ordinary_held.is_empty()
            && self.input.layout_history.is_empty()
            && !self.input.modifier_tracked.contains(&true)
            && !self.input.suppressed_modifiers.contains(&true)
            && !self.input.precapture_modifiers.contains(&true)
            && !self.input.released_on_capture_loss.contains(&true)
        {
            return;
        }
        ui.input(|input| {
            if window_focused(input) {
                for event in &input.events {
                    self.input.observe_key_up(event);
                }
                self.input.filter_modifiers(input.modifiers);
            }
        });
    }

    fn inactive_frame(&mut self, ui: &Ui) -> Shown {
        let inputs = self.release();
        self.observe_blocked_keys(ui);
        Shown {
            inputs,
            resize: None,
        }
    }

    pub fn show(&mut self, ui: &mut Ui, pane: PaneId, lang: Language, enabled: bool) -> Shown {
        let layout = self.screen.as_ref().and_then(Screen::layout);
        let generation = self.screen.as_ref().map_or(0, |screen| screen.generation());
        let changes = self
            .screen
            .as_ref()
            .zip(self.attached_id.as_ref())
            .map(|(screen, id)| {
                screen.take_damage_for(id, self.image.as_ref().map(|(_, size)| *size))
            })
            .unwrap_or_default();
        if self.screen.as_ref().map(Screen::id) != self.attached_id {
            self.image = None;
            self.input.forget_held();
            // Decoder rotation can precede the RdpScreen notification. No
            // input may leave here, but a physical up must still retire a
            // press, and a fresh down must remain local until its own up.
            self.observe_active_wait(ui, enabled);
            ui.ctx().request_repaint();
            return Shown::default();
        }
        if !changes.is_empty() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(16));
        }
        let scale = self.input.observe_scale(ui.ctx());
        for (size, offset, frame) in changes {
            // Even a clipped or disabled pane can release a held button below.
            if let Some(layout) = layout
                && layout.size() == size
                && let Some(point) = layout.clamp_to_panel(self.input.last.0, self.input.last.1)
            {
                self.input.last = (point.canvas_x, point.canvas_y);
            } else {
                self.input.last.0 = self.input.last.0.min(size.0 - 1);
                self.input.last.1 = self.input.last.1.min(size.1 - 1);
            }
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [usize::from(frame.width), usize::from(frame.height)],
                &frame.rgba,
            );
            if let Some((texture, prior)) = &mut self.image {
                if *prior != size {
                    self.input.mapping_changed(ui.ctx());
                }
                if *prior == size && (frame.width, frame.height) != size {
                    texture.set_partial(offset, image, egui::TextureOptions::LINEAR);
                } else {
                    texture.set(image, egui::TextureOptions::LINEAR);
                }
                *prior = size;
            } else {
                self.image = Some((
                    ui.ctx()
                        .load_texture("rdp-frame", image, egui::TextureOptions::LINEAR),
                    size,
                ));
            }
        }
        let bounds = ui.available_rect_before_wrap().intersect(ui.clip_rect());
        if !bounds.is_positive() {
            return self.inactive_frame(ui);
        }
        ui.painter().rect_filled(bounds, 0.0, Color32::BLACK);
        let Some((texture, size)) = &self.image else {
            ui.painter().text(
                bounds.center(),
                egui::Align2::CENTER_CENTER,
                lang.text("Ожидание изображения…", "Waiting for desktop image…"),
                egui::FontId::proportional(14.0),
                Color32::WHITE,
            );
            let inputs = self.release();
            self.observe_active_wait(ui, enabled);
            return Shown {
                inputs,
                resize: None,
            };
        };
        let rect = fit(bounds, *size, self.shrink_only.then(|| scale.recip()));
        if let Some(layout) = layout.filter(|layout| layout.size() == *size) {
            // Draw each confirmed panel from its canvas slice. Internal holes
            // (for example after removing a Quad panel) stay black instead of
            // showing stale pixels from a previous topology.
            let (min_left, min_top, ..) = layout.bounds();
            let source = Vec2::new(f32::from(size.0), f32::from(size.1));
            for panel in layout.panels().iter().copied() {
                let x0 = (panel.left - min_left) as f32;
                let y0 = (panel.top - min_top) as f32;
                let x1 = x0 + f32::from(panel.width());
                let y1 = y0 + f32::from(panel.height());
                let dst = Rect::from_min_max(
                    Pos2::new(
                        canvas_edge(rect.min.x, rect.width(), x0, source.x),
                        canvas_edge(rect.min.y, rect.height(), y0, source.y),
                    ),
                    Pos2::new(
                        canvas_edge(rect.min.x, rect.width(), x1, source.x),
                        canvas_edge(rect.min.y, rect.height(), y1, source.y),
                    ),
                );
                let uv = Rect::from_min_max(
                    Pos2::new(x0 / source.x, y0 / source.y),
                    Pos2::new(x1 / source.x, y1 / source.y),
                );
                ui.painter().image(texture.id(), dst, uv, Color32::WHITE);
            }
        } else {
            ui.painter().image(
                texture.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        // Only measured numbers reach this caption; before that it says so.
        let galley = ui.painter().layout_no_wrap(
            caption(self.reading, lang),
            egui::FontId::proportional(12.0),
            Color32::from_gray(230),
        );
        let plate = Rect::from_min_size(
            Pos2::new(rect.min.x + 2.0, rect.max.y - galley.size().y - 6.0),
            galley.size() + Vec2::new(8.0, 4.0),
        );
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(plate, 3.0, Color32::from_black_alpha(170));
        painter.galley(
            plate.min + Vec2::new(4.0, 2.0),
            galley,
            Color32::from_gray(230),
        );
        // AccessKit gives the Image node exactly the paint rectangle, not the letterboxed panel.
        let response = ui.interact(
            rect,
            ui.make_persistent_id(("rdp-image", pane)),
            Sense::click_and_drag(),
        );
        response.widget_info(|| {
            WidgetInfo::labeled(
                WidgetType::Image,
                enabled,
                lang.text("Удалённый рабочий стол", "RDP desktop"),
            )
        });
        // A texture upload alone is not a presentation. All layout passes of
        // one egui frame share the same input boundary, even after a discard.
        let frame = ui.ctx().cumulative_frame_nr();
        match self.presentation {
            Presentation::Waiting if ui.is_visible() => {
                self.presentation = Presentation::FirstFrame(frame);
            }
            Presentation::FirstFrame(first) if frame != first => {
                self.presentation = Presentation::Live;
            }
            _ => {}
        }
        if !enabled || !response.enabled() || egui::Popup::is_any_open(ui.ctx()) {
            response.surrender_focus();
            return self.inactive_frame(ui);
        }
        let inputs = if matches!(self.presentation, Presentation::Live) {
            self.input
                .frame_at(&response, *size, layout.as_ref(), generation)
        } else {
            // Never announce a first-paint down. A later repeat can have a
            // different logical key, so suppress it by physical position.
            self.input.active &= response.has_focus();
            self.input.observe_unpresented_frame(ui);
            Vec::new()
        };
        // Points are not pixels: on a 150 % display the desktop has to be 1.5x
        // the pane in points to stay crisp. The planner decides whether this
        // viewport is worth a request at all.
        let physical = (
            (bounds.width() * scale).round().max(0.0) as u32,
            (bounds.height() * scale).round().max(0.0) as u32,
        );
        let now = ui.input(|input| input.time);
        let resize = match self.resize.observe(physical, *size, now) {
            crate::rdp_resize::Decision::Send(width, height) => Some((width, height)),
            crate::rdp_resize::Decision::Wait => None,
        };
        Shown { inputs, resize }
    }
}

/// What the pane says about measured numbers. A missing value is shown as not
/// measured: a zero would claim a measurement nobody made.
pub(crate) fn caption(reading: Option<Reading>, lang: Language) -> String {
    let Some(reading) = reading else {
        return lang
            .text(
                "Задержка и кадры: не измерено",
                "Latency and frames: not measured",
            )
            .to_owned();
    };
    let rate = reading.fps.map(|fps| match lang {
        Language::Ru => format!("{fps:.1} кадра/с"),
        Language::En => format!("{fps:.1} fps"),
    });
    let latency = reading.latency_ms.map(|ms| match lang {
        Language::Ru => format!("ввод → кадр {ms} мс"),
        Language::En => format!("input → frame {ms} ms"),
    });
    match (rate, latency) {
        (Some(rate), Some(latency)) => format!("{rate} · {latency}"),
        (Some(rate), None) => format!(
            "{rate} · {}",
            lang.text("задержка не измерена", "latency not measured")
        ),
        (None, Some(latency)) => format!(
            "{} · {latency}",
            lang.text("кадров/с не измерено", "rate not measured")
        ),
        (None, None) if reading.frames >= ptsr_model::rdp::metrics::MIN_FRAMES as u64 => match lang
        {
            Language::Ru => format!(
                "Всего кадров: {} — FPS и задержка не измерены",
                reading.frames
            ),
            Language::En => format!(
                "Total frames: {} — FPS and latency not measured",
                reading.frames
            ),
        },
        (None, None) => match lang {
            Language::Ru => format!("Измерено кадров: {} — мало для оценки", reading.frames),
            Language::En => format!("Frames seen: {} — too few to measure", reading.frames),
        },
    }
}

fn fit(bounds: Rect, size: (u16, u16), limit: Option<f32>) -> Rect {
    let source = Vec2::new(f32::from(size.0), f32::from(size.1));
    let scale = (bounds.width() / source.x).min(bounds.height() / source.y);
    Rect::from_center_size(
        bounds.center(),
        source * scale.min(limit.unwrap_or(f32::INFINITY)),
    )
}

// Mesh drawing and hit testing must agree on the exact floating point edge.
// At native scale even 7/801*801 can round up and move a click to row 6.
fn canvas_edge(origin: f32, span: f32, offset: f32, length: f32) -> f32 {
    if span == length {
        origin + offset
    } else {
        origin + span * (offset / length)
    }
}

#[cfg(test)]
fn pixel(rect: Rect, size: (u16, u16), pos: Pos2, clamp: bool) -> Option<(u16, u16)> {
    let point = display_point(rect, size, None, 0, pos, clamp)?;
    Some((point.canvas_x, point.canvas_y))
}

/// D1 point contract: map a UI point through the confirmed panel generation.
/// Points in internal holes are refused; clamped drags land on the nearest panel.
pub(crate) fn display_point(
    rect: Rect,
    size: (u16, u16),
    layout: Option<&Layout>,
    generation: u64,
    pos: Pos2,
    clamp: bool,
) -> Option<DisplayPoint> {
    if !pos.x.is_finite()
        || !pos.y.is_finite()
        || !rect.is_finite()
        || !rect.is_positive()
        || size.0 == 0
        || size.1 == 0
        || (!clamp && !rect.contains(pos))
    {
        return None;
    }
    // Invert the exact edge expression used by the texture meshes. Dividing
    // by the scale and flooring can round the last point before a seam up
    // to the next panel. At equality the pixel on the right/bottom owns it.
    let axis = |value: f32, origin: f32, span: f32, len: u16| {
        let (mut low, mut high) = (0, len);
        while high - low > 1 {
            let mid = low + (high - low) / 2;
            let edge = canvas_edge(origin, span, f32::from(mid), f32::from(len));
            if value < edge {
                high = mid;
            } else {
                low = mid;
            }
        }
        low
    };
    let canvas_x = axis(pos.x, rect.min.x, rect.width(), size.0);
    let canvas_y = axis(pos.y, rect.min.y, rect.height(), size.1);
    if let Some(layout) = layout.filter(|layout| layout.size() == size) {
        let point = if clamp {
            layout.clamp_to_panel(canvas_x, canvas_y)?
        } else {
            layout.at(canvas_x, canvas_y)?
        };
        return Some(DisplayPoint {
            generation,
            panel: point.panel,
            x: point.x,
            y: point.y,
            canvas_x: point.canvas_x,
            canvas_y: point.canvas_y,
        });
    }
    Some(DisplayPoint {
        generation,
        panel: 1,
        x: canvas_x,
        y: canvas_y,
        canvas_x,
        canvas_y,
    })
}

#[derive(Default)]
struct Capture {
    active: bool,
    keys: BTreeSet<(u8, bool)>,
    // Unlike `keys`, physical holds survive capture loss and reattachment.
    // A logical layout change can turn a repeat into a non-repeat in egui.
    ordinary_held: BTreeMap<(u8, bool), Key>,
    // A logical down may remain in egui when its physical up names a
    // different logical key. Correct only the next matching press.
    layout_history: LayoutHistory,
    modifiers: [bool; 3],
    // Physical side (left, right) of Ctrl, Shift and Alt from the modifier key
    // events themselves. Each side is an independent key on the wire; aggregate
    // state is only used while no physical side information is available.
    modifier_sides: [[bool; 2]; 3],
    // A side still held but absent from `keys` was never announced on
    // this capture. Only its own up can make that side fresh again.
    // Once a modifier key event named a side, aggregate state no longer drives
    // this modifier; the last physical release hands it back to the fallback.
    modifier_tracked: [bool; 3],
    // The aggregate fallback's currently announced modifier.
    modifier_codes: [Option<(u8, bool)>; 3],
    // Held on the old connection; wait for a real release before sending again.
    suppressed_modifiers: [bool; 3],
    // Unknown sides seen on this live surface before capture. Only a change
    // of owner or generation turns these into suppression, not a local click.
    precapture_modifiers: [bool; 3],
    // Synthetic ups may precede a reconnect. Don't suppress ordinary refocus.
    released_on_capture_loss: [bool; 3],
    buttons: [bool; 3],
    pixels_per_point: Option<f32>,
    // Raw events sampled before a new size or DPI was presented cannot be
    // interpreted using its transform, including on a second egui pass.
    resized_at: Option<u64>,
    pointer: Option<Pos2>,
    // Fractional wire units for smooth scrolling, vertical and horizontal.
    wheel_remainder: [f32; 2],
    last: (u16, u16),
}
const BUTTONS: [Button; 3] = [Button::Left, Button::Right, Button::Middle];
/// Ctrl, Shift, Alt as left-side scan codes (aggregate fallback).
const MODIFIERS: [u8; 3] = [0x1d, 0x2a, 0x38];
/// The same modifiers on the right: Right Ctrl and Right Alt are extended.
const RIGHT_MODIFIERS: [(u8, bool); 3] = [(0x1d, true), (0x36, false), (0x38, true)];

fn modifier_scan(index: usize, side: usize) -> (u8, bool) {
    if side == 0 {
        (MODIFIERS[index], false)
    } else {
        RIGHT_MODIFIERS[index]
    }
}

#[test]
fn p7_display_scaled_canvas_edges_seams_and_letterbox() {
    let bounds = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1024.0, 900.0));
    let size = (2048, 1536);
    let image = fit(bounds, size, None);
    let at = |x, y| pixel(image, size, Pos2::new(x, y), false);
    assert_eq!(at(0.0, 65.0), None);
    assert_eq!(at(0.0, 66.0), Some((0, 0)));
    assert_eq!(at(511.75, 449.75), Some((1023, 767)));
    assert_eq!(at(512.0, 450.0), Some((1024, 768)));
    assert_eq!(at(1023.75, 833.75), Some((2047, 1535)));
    assert_eq!(at(512.0, 835.0), None);
}

#[test]
fn p7_display_point_contract_gap_panel_scaling_release_and_rendering() {
    use ptsr_model::rdp::display::{Grid, Plan, Scale};
    let quad = Plan::new(
        Grid::Quad,
        3,
        [Scale::Native, Scale::Medium, Scale::Large, Scale::Double],
    )
    .unwrap()
    .layout();
    let removed = quad.remove(1).unwrap();
    let bounds = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1024.0, 768.0));
    let size = (2048u16, 1536u16);
    let image = fit(bounds, size, None);
    // The upper-left quadrant is a hole after removing panel #1.
    let at = |x, y| display_point(image, size, Some(&removed), 42, Pos2::new(x, y), false);
    assert_eq!(at(50.0, 50.0), None);
    let top_right = at(700.0, 50.0).expect("top-right panel");
    assert_eq!(top_right.generation, 42);
    assert_eq!(top_right.panel, 2);
    assert_eq!((top_right.canvas_x, top_right.canvas_y), (1400, 100));
    assert_eq!((top_right.x, top_right.y), (376, 100));
    let bottom_left = at(100.0, 650.0).expect("bottom-left panel");
    assert_eq!(bottom_left.panel, 3);
    assert_eq!((bottom_left.x, bottom_left.y), (200, 532));
    let primary = at(900.0, 700.0).expect("primary panel");
    assert_eq!(primary.panel, 4);
    // A clamped drag into the hole lands on a real panel, never in the gap.
    let clamped = display_point(image, size, Some(&removed), 42, Pos2::new(50.0, 50.0), true)
        .expect("clamped panel point");
    assert!(removed.at(clamped.canvas_x, clamped.canvas_y).is_some());

    // Per-panel drawing submits one texture slice per confirmed panel; the
    // hole remains background rather than accepting stale pixels.
    let ctx = egui::Context::default();
    let mut view = Desktop::default();
    let screen = Screen::default();
    screen.replace_layout(removed);
    let mut rgba = vec![0u8; usize::from(size.0) * usize::from(size.1) * 4];
    for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px[0] = (i % 251) as u8;
        px[3] = 255;
    }
    assert!(screen.update(size.0, size.1, &rgba));
    view.attach(screen.clone());
    let out = ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 768.0))),
            ..Default::default()
        },
        |ui| {
            view.show(ui, 1, Language::En, true);
        },
    );
    let texture = view.image.as_ref().unwrap().0.id();
    fn count_meshes(shape: &egui::Shape, texture: egui::TextureId) -> usize {
        match shape {
            egui::Shape::Vec(items) => items.iter().map(|s| count_meshes(s, texture)).sum(),
            egui::Shape::Mesh(mesh) if mesh.texture_id == texture => 1,
            _ => 0,
        }
    }
    let meshes: usize = out
        .shapes
        .iter()
        .map(|s| count_meshes(&s.shape, texture))
        .sum();
    assert_eq!(meshes, 3, "one draw slice per remaining panel");

    // A held button released after the layout changed is clamped to a current
    // panel rather than left in the hole.
    view.input.buttons[0] = true;
    view.input.last = (100, 100);
    let released = view.release();
    assert!(released.iter().any(|input| matches!(
        input,
        Input::Button { down: false, x, y, .. }
            if screen.display_point(*x, *y).is_some()
    )));
}

fn window_focused(input: &egui::InputState) -> bool {
    input.focused
        && !input
            .events
            .iter()
            .any(|e| matches!(e, Event::WindowFocused(false)))
}

// Releases in a blur frame may be synthetic. Only quarantine physical downs
// preceding the first loss; no new holds from an already unfocused frame.
fn presses_before_blur(input: &egui::InputState) -> impl Iterator<Item = &Event> {
    let end = input
        .events
        .iter()
        .position(|e| matches!(e, Event::WindowFocused(false)))
        .unwrap_or(0);
    input.events[..end].iter().filter(|e| {
        matches!(
            e,
            Event::Key {
                physical_key: Some(_),
                pressed: true,
                ..
            }
        )
    })
}

fn key_release(event: &Event, released: &mut LayoutHistory) -> Option<(Key, Key)> {
    match *event {
        // A press elsewhere consumes only the matching layout correction.
        // Do not remember the local press or allow its repeats to use that correction.
        Event::Key {
            key, pressed: true, ..
        } => {
            released.stranded.remove(&key);
            None
        }
        Event::Key {
            key,
            physical_key,
            pressed: false,
            repeat: false,
            ..
        } => Some((physical_key.unwrap_or(key), key)),
        _ => None,
    }
}

// egui tracks repetition by logical name across the whole window. A physical
// release under a different layout may leave that name marked as pressed.
fn retire_position(
    held: &mut BTreeMap<(u8, bool), Key>,
    released: &mut LayoutHistory,
    scan: (u8, bool),
    key: Key,
) -> bool {
    released.release(scan, key);
    held.remove(&scan).is_some()
}

impl Capture {
    fn mapping_changed(&mut self, ctx: &egui::Context) {
        self.resized_at = Some(ctx.cumulative_frame_nr());
        self.pointer = None;
        self.wheel_remainder = [0.; 2];
    }

    fn observe_scale(&mut self, ctx: &egui::Context) -> f32 {
        let scale = ctx.pixels_per_point();
        let previous = self.pixels_per_point.replace(scale);
        if previous.is_some_and(|old| old != scale) {
            self.mapping_changed(ctx);
        }
        scale
    }

    fn ordinary_up(&mut self, scan: (u8, bool), key: Key) -> bool {
        retire_position(&mut self.ordinary_held, &mut self.layout_history, scan, key)
    }

    fn observe_before_blur(&mut self, input: &egui::InputState) {
        for event in presses_before_blur(input) {
            self.observe_unannounced_key(event);
        }
    }

    fn observe_unpresented_frame(&mut self, ui: &Ui) {
        ui.input(|input| {
            if !window_focused(input) {
                self.observe_before_blur(input);
                self.active = false;
                return;
            }
            for event in &input.events {
                self.observe_unannounced_key(event);
            }
            let m = input.modifiers;
            for (i, held) in [m.ctrl, m.shift, m.alt].into_iter().enumerate() {
                // A known side explains the aggregate. Do not turn it
                // into a group-wide block, or erase an unresolved one.
                self.suppressed_modifiers[i] =
                    held && (self.suppressed_modifiers[i] || !self.modifier_tracked[i]);
            }
            if self.active {
                self.pointer = input.pointer.hover_pos();
            }
        });
    }

    fn observe_unannounced_key(&mut self, event: &Event) {
        if let Event::Key {
            key,
            physical_key,
            pressed: true,
            repeat,
            ..
        } = *event
        {
            let identity = physical_key.unwrap_or(key);
            if let Some((index, side)) = modifier_side(identity) {
                // Remember both sides independently, without announcing either.
                // An unresolved aggregate cannot be attributed to this side.
                if !repeat && !self.suppressed_modifiers[index] {
                    self.modifier_sides[index][side] = true;
                    self.modifier_tracked[index] = true;
                }
            } else if let Some(scan) = scancode(identity) {
                self.layout_history.press(scan, key);
                self.ordinary_held.entry(scan).or_insert(key);
            }
        } else {
            self.observe_key_up(event);
        }
    }

    fn observe_key_up(&mut self, event: &Event) {
        let Some((identity, key)) = key_release(event, &mut self.layout_history) else {
            return;
        };
        if let Some((i, side)) = modifier_side(identity) {
            self.modifier_sides[i][side] = false;
            self.modifier_tracked[i] = self.modifier_sides[i].contains(&true);
        } else if let Some(scan) = scancode(identity) {
            self.ordinary_up(scan, key);
        }
    }

    /// The link went away: whatever was held against the session that died is
    /// forgotten, so the replacement cannot be told a key or a button is down
    /// when it never saw it go down. Focus is a property of the pane, not of
    /// the session, so `active` survives.
    fn forget_held(&mut self) {
        self.keys.clear();
        self.pixels_per_point = None;
        self.resized_at = None;
        for i in 0..3 {
            if !self.modifier_tracked[i] {
                self.suppressed_modifiers[i] |= self.modifiers[i]
                    || self.released_on_capture_loss[i]
                    || self.precapture_modifiers[i];
            }
        }
        self.precapture_modifiers = [false; 3];
        self.released_on_capture_loss = [false; 3];
        self.modifiers = [false; 3];
        self.modifier_codes = [None; 3];
        self.buttons = [false; 3];
        self.pointer = None;
        self.wheel_remainder = [0.; 2];
    }

    #[cfg(test)]
    fn frame(&mut self, response: &Response, size: (u16, u16)) -> Vec<Input> {
        self.frame_at(response, size, None, 0)
    }

    fn frame_at(
        &mut self,
        response: &Response,
        size: (u16, u16),
        layout: Option<&Layout>,
        generation: u64,
    ) -> Vec<Input> {
        let mut out = Vec::new();
        let mut retain_focus = false;
        let was_active = self.active;
        let gained_focus = response.gained_focus();
        let has_focus = response.has_focus();
        let resized = self.resized_at == Some(response.ctx.cumulative_frame_nr());
        response.ctx.input(|input| {
            if !window_focused(input) {
                self.observe_before_blur(input);
                out = self.release();
                return;
            }
            if self.active && !has_focus {
                out = self.release();
            }
            // Layout can move the image off a stationary pointer between events.
            if self.pointer.is_some_and(|pos| {
                display_point(response.rect, size, layout, generation, pos, false).is_none()
            }) {
                self.wheel_remainder = [0.; 2];
            }
            for event in &input.events {
                if resized && self.consume_stale_pointer(event, &mut out) {
                    continue;
                }
                self.event_at(response.rect, size, layout, generation, event, &mut out);
            }
            // Focus by UIA or Tab takes effect after the event that initiated it.
            if gained_focus && !self.active && !input.pointer.any_pressed() {
                self.active = true;
            }
            // `hover_pos` already belongs to the end of this frame. Use it only
            // after every event, never to answer a wheel that preceded a move.
            // The final hover point is an anchor for the next frame, never
            // for a stale wheel already sampled before a remote resize.
            if self.active && self.pointer.is_none() {
                self.pointer = input.pointer.hover_pos();
            }
            if self.active {
                self.precapture_modifiers = [false; 3];
                self.sync_modifiers(input.modifiers, &mut out);
                retain_focus = true;
            } else {
                // Only the focused, enabled Live path can start these holds.
                self.precapture_modifiers = self.filter_modifiers(input.modifiers);
            }
        });
        if retain_focus {
            if !has_focus {
                response.request_focus();
            }
            // egui sets the focus filter only once focus survives a pass. Prime it
            // immediately so the first remote Tab or Escape cannot navigate locally.
            if !was_active {
                response
                    .ctx
                    .request_discard("Install RDP desktop focus filter");
            }
            response.ctx.memory_mut(|m| {
                m.set_focus_lock_filter(
                    response.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                )
            });
        } else {
            response.surrender_focus();
        }
        out
    }

    fn button_index(button: PointerButton) -> Option<usize> {
        match button {
            PointerButton::Primary => Some(0),
            PointerButton::Secondary => Some(1),
            PointerButton::Middle => Some(2),
            _ => None,
        }
    }

    // Old clicks and wheel deltas do not become new gestures after a resize.
    // Do honor a matching up at the last *announced* point, bounded by show.
    fn consume_stale_pointer(&mut self, event: &Event, out: &mut Vec<Input>) -> bool {
        match *event {
            Event::PointerButton {
                button,
                pressed,
                modifiers,
                ..
            } => {
                if !pressed
                    && let Some(i) = Self::button_index(button)
                    && std::mem::take(&mut self.buttons[i])
                {
                    self.sync_modifiers(modifiers, out);
                    let (x, y) = self.last;
                    out.push(Input::Button {
                        which: BUTTONS[i],
                        down: false,
                        x,
                        y,
                    });
                }
                true
            }
            Event::PointerMoved(_) | Event::MouseWheel { .. } => true,
            // PointerGone must still release every held button.
            _ => false,
        }
    }

    #[cfg(test)]
    fn event(&mut self, rect: Rect, size: (u16, u16), event: &Event, out: &mut Vec<Input>) {
        self.event_at(rect, size, None, 0, event, out);
    }

    fn event_at(
        &mut self,
        rect: Rect,
        size: (u16, u16),
        layout: Option<&Layout>,
        generation: u64,
        event: &Event,
        out: &mut Vec<Input>,
    ) {
        // Never clamp a missing coordinate to an arbitrary remote pixel.
        let event = match event {
            Event::PointerMoved(pos) | Event::PointerButton { pos, .. }
                if !pos.x.is_finite() || !pos.y.is_finite() =>
            {
                &Event::PointerGone
            }
            other => other,
        };
        match *event {
            Event::PointerMoved(pos) => {
                self.pointer = Some(pos);
                // Leaving the image need not produce PointerGone. A drag may
                // still send clamped moves, but a new scroll starts fresh.
                if display_point(rect, size, layout, generation, pos, false).is_none() {
                    self.wheel_remainder = [0.; 2];
                }
                if self.active
                    && let Some(point) = display_point(
                        rect,
                        size,
                        layout,
                        generation,
                        pos,
                        self.buttons.iter().any(|b| *b),
                    )
                {
                    let (x, y) = (point.canvas_x, point.canvas_y);
                    // A burst of pointer events needs only its most recent move (preserve button/key ordering).
                    if matches!(out.last(), Some(Input::Move { .. })) {
                        out.pop();
                    }
                    self.last = (x, y);
                    out.push(Input::Move { x, y });
                }
            }
            Event::PointerGone => {
                self.pointer = None;
                self.wheel_remainder = [0.; 2];
                self.release_buttons(out);
            }
            Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers,
            } => {
                self.pointer = Some(pos);
                if display_point(rect, size, layout, generation, pos, false).is_none() {
                    if pressed {
                        out.extend(self.release());
                        return;
                    }
                    // Even an unmatched up can be the only sign of leaving.
                    self.wheel_remainder = [0.; 2];
                }
                let Some(index) = Self::button_index(button) else {
                    return;
                };
                if pressed {
                    self.active = true;
                }
                if self.active && self.buttons[index] != pressed {
                    self.sync_modifiers(modifiers, out);
                    let point = display_point(rect, size, layout, generation, pos, true)
                        .expect("clamped position");
                    let (x, y) = (point.canvas_x, point.canvas_y);
                    self.last = (x, y);
                    self.buttons[index] = pressed;
                    out.push(Input::Button {
                        which: BUTTONS[index],
                        down: pressed,
                        x,
                        y,
                    });
                }
            }
            Event::MouseWheel {
                unit,
                delta,
                modifiers,
                phase,
            } if self.active => {
                use egui::TouchPhase::{Cancel, End, Start};
                if matches!(phase, Start | Cancel) {
                    self.wheel_remainder = [0.; 2];
                }
                if phase == Cancel {
                    return;
                }
                if let Some(point) = self
                    .pointer
                    .and_then(|pos| display_point(rect, size, layout, generation, pos, false))
                {
                    let (x, y) = (point.canvas_x, point.canvas_y);
                    self.sync_modifiers(modifiers, out);
                    self.last = (x, y);
                    let factor = match unit {
                        egui::MouseWheelUnit::Point => 3.0,
                        egui::MouseWheelUnit::Line | egui::MouseWheelUnit::Page => 120.0,
                    };
                    // egui follows the content; RDP's positive horizontal wheel is rightward.
                    for (horizontal, amount) in [(false, delta.y), (true, -delta.x)] {
                        let remainder = &mut self.wheel_remainder[usize::from(horizontal)];
                        if !amount.is_finite() {
                            *remainder = 0.;
                            continue;
                        }
                        let units = (factor * amount + *remainder).clamp(-1920., 1920.);
                        let mut remaining = units as i16;
                        *remainder = units.fract();
                        while remaining != 0 {
                            // Two notches fit in the signed 9-bit wire field without expansion.
                            let delta = remaining.clamp(-240, 240);
                            out.push(Input::Wheel {
                                horizontal,
                                delta,
                                x,
                                y,
                            });
                            remaining -= delta;
                        }
                    }
                } else {
                    // A layout change can move the image off a stationary pointer.
                    self.wheel_remainder = [0.; 2];
                }
                if phase == End {
                    self.wheel_remainder = [0.; 2];
                }
            }
            Event::Key {
                key,
                physical_key,
                pressed,
                repeat,
                modifiers,
            } if self.active => {
                let identity = physical_key.unwrap_or(key);
                if let Some((index, side)) = modifier_side(identity) {
                    // Auto-repeat of a modifier is not a new press, must not
                    // create one through the aggregate fallback, and must never
                    // lift suppression left by a lost link.
                    if repeat {
                        return;
                    }
                    let scan = modifier_scan(index, side);
                    if !self.modifier_tracked[index] {
                        // Hand this modifier from the aggregate fallback to
                        // independent physical sides. If the fallback had it
                        // down, that announcement is closed before the side.
                        if self.modifiers[index] {
                            if let Some(sent) = self.modifier_codes[index].take() {
                                out.push(Input::Key {
                                    code: sent.0,
                                    extended: sent.1,
                                    down: false,
                                });
                            }
                            self.modifiers[index] = false;
                        }
                        self.modifier_tracked[index] = true;
                    }
                    if pressed {
                        let held = std::mem::replace(&mut self.modifier_sides[index][side], true);
                        if !held
                            && !self.suppressed_modifiers[index]
                            && !self.released_on_capture_loss[index]
                            && self.keys.insert(scan)
                        {
                            out.push(Input::Key {
                                code: scan.0,
                                extended: scan.1,
                                down: true,
                            });
                        }
                    } else {
                        self.modifier_sides[index][side] = false;
                        if self.keys.remove(&scan) {
                            out.push(Input::Key {
                                code: scan.0,
                                extended: scan.1,
                                down: false,
                            });
                        }
                        if !self.modifier_sides[index].contains(&true) {
                            self.modifier_tracked[index] = false;
                            // A side up is not proof an unknown aggregate
                            // hold ended. Filter the actual state before
                            // excluding this event from fallback presses.
                            let mut next = self.filter_modifiers(modifiers);
                            next[index] = false;
                            self.set_modifiers(next, out);
                            return;
                        }
                    }
                    self.sync_modifiers(modifiers, out);
                    return;
                }
                let Some(scan) = scancode(identity) else {
                    if !repeat {
                        self.sync_modifiers(modifiers, out);
                    }
                    return;
                };
                let mut repeat = repeat;
                let held = if pressed {
                    let held = self.ordinary_held.contains_key(&scan);
                    self.ordinary_held.entry(scan).or_insert(key);
                    let released = self.layout_history.press(scan, key);
                    if physical_key.is_some() && (held || released) {
                        repeat = held;
                    }
                    held
                } else {
                    self.ordinary_up(scan, key)
                };
                if held && !self.keys.contains(&scan) {
                    return; // still owned by a previous capture
                }
                // A repeat from this capture is a real keystroke. Apply its
                // own modifier snapshot before the scan, even if it changes
                // again later in the frame. Ignore unowned repeats entirely.
                if !repeat || (pressed && self.keys.contains(&scan)) {
                    self.sync_modifiers(modifiers, out);
                }
                let send = match (pressed, repeat) {
                    (true, true) => self.keys.contains(&scan),
                    (true, false) => self.keys.insert(scan),
                    (false, _) => self.keys.remove(&scan),
                };
                if send {
                    out.push(Input::Key {
                        code: scan.0,
                        extended: scan.1,
                        down: pressed,
                    });
                }
            }
            // Live but not captured: a layout change may disguise a later
            // repeat as a fresh down after a click or a tab switch.
            Event::Key { .. } => self.observe_unannounced_key(event),
            // Physical scan codes let the remote keyboard layout decide text; never also emit Text,
            // Paste, Copy, Cut or IME payloads from the local UI.
            _ => {}
        }
    }

    fn filter_modifiers(&mut self, state: Modifiers) -> [bool; 3] {
        let mut next = [state.ctrl, state.shift, state.alt];
        for (i, held) in next.iter_mut().enumerate() {
            self.precapture_modifiers[i] &= *held && !self.modifier_tracked[i];
            if self.modifier_tracked[i] {
                // Physical sides own this modifier; aggregate state neither
                // presses it nor lifts suppression until a real release.
                *held = false;
                continue;
            }
            self.released_on_capture_loss[i] &= *held;
            self.suppressed_modifiers[i] &= *held;
            *held &= !self.suppressed_modifiers[i];
        }
        next
    }

    fn sync_modifiers(&mut self, state: Modifiers, out: &mut Vec<Input>) {
        let next = self.filter_modifiers(state);
        self.set_modifiers(next, out);
    }

    fn set_modifiers(&mut self, next: [bool; 3], out: &mut Vec<Input>) {
        for (i, code) in MODIFIERS.into_iter().enumerate() {
            if self.modifiers[i] != next[i] {
                if next[i] {
                    self.modifier_codes[i] = Some((code, false));
                    out.push(Input::Key {
                        code,
                        extended: false,
                        down: true,
                    });
                } else {
                    let sent = self.modifier_codes[i].take().unwrap_or((code, false));
                    out.push(Input::Key {
                        code: sent.0,
                        extended: sent.1,
                        down: false,
                    });
                }
            }
        }
        self.modifiers = next;
    }

    fn release_buttons(&mut self, out: &mut Vec<Input>) {
        let (x, y) = self.last;
        for (i, which) in BUTTONS.into_iter().enumerate() {
            if std::mem::take(&mut self.buttons[i]) {
                out.push(Input::Button {
                    which,
                    down: false,
                    x,
                    y,
                });
            }
        }
    }

    fn release(&mut self) -> Vec<Input> {
        let mut out = Vec::new();
        self.active = false;
        self.pointer = None;
        self.wheel_remainder = [0.; 2];
        for (code, extended) in std::mem::take(&mut self.keys) {
            out.push(Input::Key {
                code,
                extended,
                down: false,
            });
        }
        self.release_buttons(&mut out);
        // Releasing capture is not evidence that the physical keys came up.
        for (i, released) in self.released_on_capture_loss.iter_mut().enumerate() {
            *released |= self.modifiers[i];
        }
        self.set_modifiers([false; 3], &mut out);
        out
    }
}

fn scancode(key: Key) -> Option<(u8, bool)> {
    use Key::*;
    let code = match key {
        Escape => 0x01,
        Num1 | Exclamationmark => 0x02,
        Num2 => 0x03,
        Num3 => 0x04,
        Num4 => 0x05,
        Num5 => 0x06,
        Num6 => 0x07,
        Num7 => 0x08,
        Num8 => 0x09,
        Num9 => 0x0a,
        Num0 => 0x0b,
        Minus => 0x0c,
        Equals | Plus => 0x0d,
        Backspace => 0x0e,
        Tab => 0x0f,
        Q => 0x10,
        W => 0x11,
        E => 0x12,
        R => 0x13,
        T => 0x14,
        Y => 0x15,
        U => 0x16,
        I => 0x17,
        O => 0x18,
        P => 0x19,
        OpenBracket | OpenCurlyBracket => 0x1a,
        CloseBracket | CloseCurlyBracket => 0x1b,
        Enter => 0x1c,
        A => 0x1e,
        S => 0x1f,
        D => 0x20,
        F => 0x21,
        G => 0x22,
        H => 0x23,
        J => 0x24,
        K => 0x25,
        L => 0x26,
        Semicolon | Colon => 0x27,
        Quote => 0x28,
        Backtick => 0x29,
        Backslash | Pipe => 0x2b,
        Z => 0x2c,
        X => 0x2d,
        C => 0x2e,
        V => 0x2f,
        B => 0x30,
        N => 0x31,
        M => 0x32,
        Comma => 0x33,
        Period => 0x34,
        Slash | Questionmark => 0x35,
        Space => 0x39,
        F1 => 0x3b,
        F2 => 0x3c,
        F3 => 0x3d,
        F4 => 0x3e,
        F5 => 0x3f,
        F6 => 0x40,
        F7 => 0x41,
        F8 => 0x42,
        F9 => 0x43,
        F10 => 0x44,
        F11 => 0x57,
        F12 => 0x58,
        Home => return Some((0x47, true)),
        ArrowUp => return Some((0x48, true)),
        PageUp => return Some((0x49, true)),
        ArrowLeft => return Some((0x4b, true)),
        ArrowRight => return Some((0x4d, true)),
        End => return Some((0x4f, true)),
        ArrowDown => return Some((0x50, true)),
        PageDown => return Some((0x51, true)),
        Insert => return Some((0x52, true)),
        Delete => return Some((0x53, true)),
        IntlBackslash => 0x56,
        BrowserBack => return Some((0x6a, true)),
        SuperLeft => return Some((0x5b, true)),
        SuperRight => return Some((0x5c, true)),
        ShiftLeft => 0x2a,
        ShiftRight => 0x36,
        ControlLeft => 0x1d,
        ControlRight => return Some((0x1d, true)),
        AltLeft => 0x38,
        AltRight => return Some((0x38, true)),
        // Clipboard shortcuts arrive as text/clipboard events, never as keys.
        Copy | Cut | Paste => return None,
        // The session advertises 12 function keys; higher ones have no linear scan code.
        F13 | F14 | F15 | F16 | F17 | F18 | F19 | F20 => return None,
        F21 | F22 | F23 | F24 | F25 | F26 | F27 | F28 | F29 | F30 => return None,
        F31 | F32 | F33 | F34 | F35 => return None,
    };
    Some((code, false))
}

/// Ctrl, Shift and Alt are tracked as aggregate state; their physical key events
/// only tell which side is held, so the right scan code can be announced.
fn modifier_side(key: Key) -> Option<(usize, usize)> {
    match key {
        Key::ControlLeft => Some((0, 0)),
        Key::ControlRight => Some((0, 1)),
        Key::ShiftLeft => Some((1, 0)),
        Key::ShiftRight => Some((1, 1)),
        Key::AltLeft => Some((2, 0)),
        Key::AltRight => Some((2, 1)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rdp_resize::Decision;

    #[test]
    fn d4_display_confirmed_resize_mesh_sequence() {
        confirmed_resize_mesh_sequence(false);
    }

    #[test]
    fn d4_display_single_after_resize_without_intermediate_bitmap() {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        use ptsr_model::rdp::{LayoutEdit, LayoutSelection};
        let ctx = egui::Context::default();
        let screen = Screen::default();
        let mut view = Desktop::default();
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        let draw = |view: &mut Desktop, time, width, height| {
            let input = egui::RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, height))),
                ..Default::default()
            };
            let mut resize = None;
            let out = ctx.run_ui(input, |ui| {
                let shown = view.show(ui, 1, Language::En, true);
                resize = shown.resize.or(resize);
            });
            (resize, out)
        };
        screen.replace_layout(Layout::default()).unwrap();
        assert!(screen.update(1024, 768, &[1, 1, 1, 255].repeat(1024 * 768)));
        view.attach_queued(screen.clone());
        assert_eq!(draw(&mut view, 0.0, 402.0, 401.0).0, None);
        assert_eq!(draw(&mut view, 0.5, 402.0, 401.0).0, Some((402, 401)));
        let small = quad.resize_to(402, 401).unwrap();
        screen.replace_layout(small).unwrap();
        assert!(screen.update(402, 401, &[7, 8, 9, 255].repeat(402 * 401)));
        view.attach_queued(screen.clone());
        assert_eq!(draw(&mut view, 1.0, 402.0, 401.0).0, None);
        let old = view.image.as_ref().unwrap().0.id();
        assert_eq!(draw(&mut view, 4.0, 1280.0, 800.0).0, None);
        assert_eq!(draw(&mut view, 5.0, 1280.0, 800.0).0, None);
        assert_eq!(draw(&mut view, 6.0, 1280.0, 800.0).0, Some((1280, 800)));
        assert_eq!(view.displayed_size(), Some((402, 401)));
        assert_eq!(screen.display_point(202, 201).unwrap().panel, 4);
        let queued = LayoutSelection::relative(view.current_layout(), LayoutEdit::Single).unwrap();
        assert_eq!(queued.target().size(), (402, 401));
        let mut large = quad.resize_to(1280, 800).unwrap();
        {
            screen.replace_layout(large).unwrap();
            view.attach_queued(screen.clone());
            assert!(screen.dimensions().is_none());
            large = queued
                .edit
                .unwrap()
                .apply(screen.layout().unwrap())
                .unwrap();
            assert_eq!(large, Layout::single(1280, 800));
        }
        let generation = screen.replace_layout(large).unwrap();
        view.attach_queued(screen.clone());
        let mut data = [0, 0, 0, 255].repeat(1280 * 800);
        let marks = [1, 2, 3, 4].map(|id| [id, 55, 66, 255]);
        for (i, mark) in marks.iter().enumerate() {
            let offset = ((399 + i / 2) * 1280 + 639 + i % 2) * 4;
            data[offset..offset + 4].copy_from_slice(mark);
        }
        data[4 * (1280 * 800 - 1)..].copy_from_slice(&[171, 81, 3, 255]);
        assert!(screen.update(1280, 800, &data));
        let (resize, out) = draw(&mut view, 7.0, 1280.0, 800.0);
        assert_eq!(resize, None);
        let id = view.image.as_ref().unwrap().0.id();
        assert_ne!(id, old);
        let (_, upload) = out
            .textures_delta
            .set
            .iter()
            .find(|(k, _)| *k == id)
            .unwrap();
        let egui::ImageData::Color(image) = &upload.image;
        assert_eq!(image.size, [1280, 800]);
        let bounds: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Mesh(m) if m.texture_id == id => Some(m.calc_bounds()),
                _ => None,
            })
            .collect();
        assert_eq!(bounds.len(), 1);
        assert_eq!(image.pixels[1280 * 800 - 1].to_array(), [171, 81, 3, 255]);
        assert_eq!(screen.display_point(1279, 799).unwrap().panel, 1);
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0));
        for (i, mark) in marks.iter().enumerate() {
            let x = 639 + i % 2;
            let y = 399 + i / 2;
            let pos = Pos2::new(x as f32, y as f32);
            assert_eq!(bounds[0], rect);
            let point =
                display_point(rect, large.size(), Some(&large), generation, pos, false).unwrap();
            assert_eq!(Some(point), screen.display_point(x as u16, y as u16));
            assert_eq!(point.panel, 1);
            assert_eq!(image.pixels[y * 1280 + x].to_array(), *mark);
        }
        for time in [8.0, 15.0, 60.0] {
            assert_eq!(draw(&mut view, time, 1280.0, 800.0).0, None);
        }
    }

    #[test]
    fn d4_display_primary_after_resize_without_intermediate_bitmap() {
        confirmed_resize_mesh_sequence(true);
    }

    fn confirmed_resize_mesh_sequence(change_primary: bool) {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        use ptsr_model::rdp::{LayoutEdit, LayoutSelection};
        let ctx = egui::Context::default();
        let screen = Screen::default();
        let mut view = Desktop::default();
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        let draw = |view: &mut Desktop, time, width, height| {
            let input = egui::RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, height))),
                ..Default::default()
            };
            let mut resize = None;
            let out = ctx.run_ui(input, |ui| {
                let shown = view.show(ui, 1, Language::En, true);
                resize = shown.resize.or(resize);
            });
            (resize, out)
        };
        screen.replace_layout(Layout::default()).unwrap();
        assert!(screen.update(1024, 768, &[1, 1, 1, 255].repeat(1024 * 768)));
        view.attach_queued(screen.clone());
        assert_eq!(draw(&mut view, 0.0, 402.0, 401.0).0, None);
        assert_eq!(draw(&mut view, 0.5, 402.0, 401.0).0, Some((402, 401)));
        let small = quad.resize_to(402, 401).unwrap();
        screen.replace_layout(small).unwrap();
        assert!(screen.update(402, 401, &[7, 8, 9, 255].repeat(402 * 401)));
        view.attach_queued(screen.clone());
        assert_eq!(draw(&mut view, 1.0, 402.0, 401.0).0, None);
        let old = view.image.as_ref().unwrap().0.id();
        assert_eq!(draw(&mut view, 4.0, 1280.0, 800.0).0, None);
        assert_eq!(draw(&mut view, 5.0, 1280.0, 800.0).0, None);
        assert_eq!(draw(&mut view, 6.0, 1280.0, 800.0).0, Some((1280, 800)));
        assert_eq!(view.displayed_size(), Some((402, 401)));
        assert_eq!(screen.display_point(202, 201).unwrap().panel, 4);
        let queued =
            LayoutSelection::relative(view.current_layout(), LayoutEdit::Primary(2)).unwrap();
        assert_eq!(queued.target().size(), (402, 401));
        let mut large = quad.resize_to(1280, 800).unwrap();
        if change_primary {
            screen.replace_layout(large).unwrap();
            view.attach_queued(screen.clone());
            assert!(screen.dimensions().is_none());
            large = queued
                .edit
                .unwrap()
                .apply(screen.layout().unwrap())
                .unwrap();
            let primary = large.primary().unwrap();
            assert_eq!((primary.id, primary.left, primary.top), (2, 0, 0));
        }
        let generation = screen.replace_layout(large).unwrap();
        view.attach_queued(screen.clone());
        let mut data = [0, 0, 0, 255].repeat(1280 * 800);
        let marks = [1, 2, 3, 4].map(|id| [id, 55, 66, 255]);
        for (i, mark) in marks.iter().enumerate() {
            let offset = ((399 + i / 2) * 1280 + 639 + i % 2) * 4;
            data[offset..offset + 4].copy_from_slice(mark);
        }
        assert!(screen.update(1280, 800, &data));
        let (resize, out) = draw(&mut view, 7.0, 1280.0, 800.0);
        assert_eq!(resize, None);
        let id = view.image.as_ref().unwrap().0.id();
        assert_ne!(id, old);
        let (_, upload) = out
            .textures_delta
            .set
            .iter()
            .find(|(k, _)| *k == id)
            .unwrap();
        let egui::ImageData::Color(image) = &upload.image;
        assert_eq!(image.size, [1280, 800]);
        let bounds: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Mesh(m) if m.texture_id == id => Some(m.calc_bounds()),
                _ => None,
            })
            .collect();
        assert_eq!(bounds.len(), 4);
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0));
        for (i, mark) in marks.iter().enumerate() {
            let x = 639 + i % 2;
            let y = 399 + i / 2;
            let pos = Pos2::new(x as f32, y as f32);
            let origin = Pos2::new((i % 2 * 640) as f32, (i / 2 * 400) as f32);
            assert_eq!(bounds[i], Rect::from_min_size(origin, rect.size() / 2.0));
            let point =
                display_point(rect, large.size(), Some(&large), generation, pos, false).unwrap();
            assert_eq!(Some(point), screen.display_point(x as u16, y as u16));
            assert_eq!(point.panel, mark[0]);
            assert_eq!(image.pixels[y * 1280 + x].to_array(), *mark);
        }
        for time in [8.0, 15.0, 60.0] {
            assert_eq!(draw(&mut view, time, 1280.0, 800.0).0, None);
        }
    }

    #[test]
    fn d4_display_same_canvas_mesh_and_receiver() {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        let ctx = egui::Context::default();
        let mut view = Desktop::default();
        let mut screen = Screen::default();
        let single = Layout::single(1280, 800);
        let fitted = |grid, primary| {
            Plan::new(grid, primary, Scale::ALL)
                .unwrap()
                .layout()
                .resize_to(1280, 800)
                .unwrap()
        };
        let pair = fitted(Grid::Across, 1);
        let four = fitted(Grid::Quad, 3);
        let moved = four.with_primary(2).unwrap();
        let mut previous = None;
        for (index, layout) in [single, pair, four, moved, moved, single]
            .into_iter()
            .enumerate()
        {
            if index == 5 {
                screen = Screen::default();
            }
            let generation = screen.replace_layout(layout).unwrap();
            view.attach_queued(screen.clone());
            assert!(view.displayed_size().is_none());
            let mut data = [0, 0, 0, 255].repeat(1280 * 800);
            let owners = match layout.len() {
                1 => [1, 1, 1, 1],
                2 => [1, 2, 1, 2],
                _ => [1, 2, 3, 4],
            };
            for (i, owner) in owners.into_iter().enumerate() {
                let offset = ((399 + i / 2) * 1280 + 639 + i % 2) * 4;
                data[offset] = owner;
                data[offset + 1] = index as u8;
            }
            assert!(screen.update(1280, 800, &data));
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(933.0, 715.0))),
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(1.25);
            let out = ctx.run_ui(input, |ui| {
                view.show(ui, 1, Language::En, true);
            });
            let (texture, size) = view.image.as_ref().unwrap();
            assert_eq!(*size, (1280, 800));
            let id = texture.id();
            assert_ne!(previous.replace(id), Some(id));
            let (_, delta) = out
                .textures_delta
                .set
                .iter()
                .find(|(k, _)| *k == id)
                .unwrap();
            let egui::ImageData::Color(image) = &delta.image;
            assert_eq!(image.size, [1280, 800]);
            let meshes: Vec<_> = out
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Mesh(m) if m.texture_id == id => Some(m),
                    _ => None,
                })
                .collect();
            assert_eq!(meshes.len(), layout.len());
            let rect = meshes
                .iter()
                .fold(Rect::NOTHING, |r, m| r.union(m.calc_bounds()));
            let seam = rect.center();
            for (i, mesh) in meshes.iter().enumerate() {
                let bounds = mesh.calc_bounds();
                let right = i % 2 == 1;
                let bottom = i >= 2;
                assert_eq!(bounds.left(), if right { seam.x } else { rect.left() });
                assert_eq!(bounds.top(), if bottom { seam.y } else { rect.top() });
                assert_eq!(
                    bounds.right(),
                    if !right && layout.len() > 1 {
                        seam.x
                    } else {
                        rect.right()
                    }
                );
                assert_eq!(
                    bounds.bottom(),
                    if !bottom && layout.len() == 4 {
                        seam.y
                    } else {
                        rect.bottom()
                    }
                );
                for v in &mesh.vertices {
                    assert_eq!(v.pos, rect.min + rect.size() * v.uv.to_vec2());
                }
            }
            for (i, owner) in owners.into_iter().enumerate() {
                let pos = Pos2::new(
                    if i % 2 == 0 {
                        seam.x.next_down()
                    } else {
                        seam.x
                    },
                    if i < 2 { seam.y.next_down() } else { seam.y },
                );
                let point =
                    display_point(rect, *size, Some(&layout), generation, pos, false).unwrap();
                let x = 639 + i % 2;
                let y = 399 + i / 2;
                assert_eq!(Some(point), screen.display_point(x as u16, y as u16));
                assert_eq!(point.panel, owner);
                assert_eq!(
                    image.pixels[y * 1280 + x].to_array(),
                    [owner, index as u8, 0, 255]
                );
            }
        }
    }

    #[test]
    fn d4_display_native_scale_has_exact_pixels_even_next_to_a_seam() {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL)
            .unwrap()
            .layout()
            .resize_to(1202, 801)
            .unwrap();
        let size = quad.size();
        let rect = Rect::from_min_size(Pos2::new(0., 0.), Vec2::new(1202., 801.));
        for layout in [None, Some(&quad)] {
            for x in 0..size.0 {
                let y = x % size.1;
                let p = display_point(
                    rect,
                    size,
                    layout,
                    9,
                    Pos2::new(f32::from(x), f32::from(y)),
                    false,
                )
                .unwrap();
                assert_eq!((p.canvas_x, p.canvas_y), (x, y));
                if let Some(quad) = layout {
                    assert_eq!(p.panel, quad.at(x, y).unwrap().panel);
                }
            }
        }
    }

    #[test]
    fn d4_display_wheel_residue_stops_at_an_internal_hole() {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        let layout = Plan::new(Grid::Quad, 3, Scale::ALL)
            .unwrap()
            .layout()
            .remove(1)
            .unwrap();
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024., 768.));
        let inside = Pos2::new(640., 128.);
        let gap = Pos2::new(100., 128.);
        let scroll = Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(-0.25, 0.25),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        };
        for dragging in [false, true] {
            let mut c = Capture {
                active: true,
                pointer: Some(inside),
                buttons: [dragging, false, false],
                ..Default::default()
            };
            let mut out = Vec::new();
            c.event_at(rect, layout.size(), Some(&layout), 5, &scroll, &mut out);
            assert_eq!(c.wheel_remainder, [0.75; 2]);
            c.event_at(
                rect,
                layout.size(),
                Some(&layout),
                5,
                &Event::PointerMoved(gap),
                &mut out,
            );
            assert_eq!(out.len(), usize::from(dragging));
            assert!(
                out.iter()
                    .all(|e| matches!(e,Input::Move{x,y}if layout.at(*x,*y).is_some()))
            );
            c.event_at(
                rect,
                layout.size(),
                Some(&layout),
                5,
                &Event::PointerMoved(inside),
                &mut out,
            );
            out.clear();
            c.event_at(rect, layout.size(), Some(&layout), 5, &scroll, &mut out);
            assert!(out.is_empty(), "wheel crossed missing panel");
            c.event_at(rect, layout.size(), Some(&layout), 5, &scroll, &mut out);
            assert_eq!(out.len(), 2);
        }
    }

    #[test]
    fn d4_display_fractional_seams() {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        for w in (1202..1400).step_by(4) {
            let layout = quad.resize_to(w, 801).unwrap();
            let (left, top, ..) = layout.bounds();
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let rect = fit(
                    Rect::from_min_size(Pos2::new(13.5, 19.25), Vec2::new(1091.0, 773.0) / scale),
                    layout.size(),
                    None,
                );
                let x = rect.min.x + rect.width() * (-left as f32 / f32::from(w));
                let y = rect.min.y + rect.height() * (-top as f32 / 801.0);
                let at = |x, y| {
                    display_point(
                        rect,
                        layout.size(),
                        Some(&layout),
                        7,
                        Pos2::new(x, y),
                        false,
                    )
                    .unwrap()
                };
                let main = at(x, y);
                assert_eq!((main.panel, main.x, main.y), (4, 0, 0), "{w} at {scale}");
                assert_eq!(at(x.next_down(), y).panel, 3);
                assert_eq!(at(x, y.next_down()).panel, 2);
                assert_eq!(at(x.next_down(), y.next_down()).panel, 1);
            }
        }
    }

    #[test]
    fn d4_display_headless_refusal_cycle() {
        let ctx = egui::Context::default();
        let mut view = Desktop::default();
        let screen = Screen::default();
        let layout = Layout::default();
        let draw = |view: &mut Desktop, time: f64| {
            let mut input = egui::RawInput {
                time: Some(time),
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 640.0))),
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(1.25);
            let mut resize = None;
            let _ = ctx.run_ui(input, |ui| {
                let shown = view.show(ui, 1, Language::En, true);
                resize = shown.resize.or(resize);
            });
            resize
        };
        let activate = |view: &mut Desktop, screen: &Screen| {
            screen.replace_layout(layout).unwrap();
            assert!(screen.update(1024, 768, &[22, 33, 44, 255].repeat(1024 * 768)));
            view.attach_queued(screen.clone());
        };
        activate(&mut view, &screen);
        assert_eq!(draw(&mut view, 0.0), None);
        assert_eq!(draw(&mut view, 0.5), Some((1280, 800)));
        activate(&mut view, &screen);
        for t in [1.0, 1.5, 6.0, 12.0] {
            assert_eq!(draw(&mut view, t), None);
        }
        activate(&mut view, &Screen::default());
        assert_eq!(draw(&mut view, 12.1), None);
        assert_eq!(draw(&mut view, 12.6), Some((1280, 800)));
    }

    #[test]
    fn d4_display_refused_viewport_and_fresh_session() {
        use ptsr_model::rdp::{DriveAccess, clipboard::Policy};
        let screen = Screen::default();
        let mut view = Desktop::default();
        let layout = Layout::single(1024, 768);
        let size = layout.size();
        let viewport = (1280, 800);
        screen.replace_layout(layout).unwrap();
        view.attach_queued(screen.clone());
        let policy = Policy {
            to_remote: true,
            to_local: false,
        };
        view.set_text_access(policy, true);
        view.set_drive_access(Some(DriveAccess::ReadOnlyFolder));
        assert_eq!(view.resize.observe(viewport, size, 0.0), Decision::Wait);
        assert_eq!(
            view.resize.observe(viewport, size, 0.5),
            Decision::Send(1280, 800)
        );
        let old = view.screen_id();
        screen.replace_layout(layout).unwrap();
        assert!(screen.update(1024, 768, &[12, 34, 56, 255].repeat(1024 * 768)));
        assert!(view.screen_id() == old && old != Some(screen.id()));
        view.attach_queued(screen.clone());
        assert!(view.screen_id() == Some(screen.id()));
        assert_eq!(view.text_access(), Some((policy, true)));
        assert_eq!(view.drive_access(), Some(DriveAccess::ReadOnlyFolder));
        for now in [1.0, 1.5, 6.0, 12.0] {
            assert_eq!(
                view.resize
                    .observe(viewport, screen.dimensions().unwrap(), now),
                Decision::Wait
            );
        }
        let fresh = Screen::default();
        fresh.replace_layout(layout).unwrap();
        view.attach_queued(fresh);
        assert!(view.drive_access().is_none() && view.text_access().is_none());
        assert_eq!(view.resize.observe(viewport, size, 12.1), Decision::Wait);
        assert_eq!(
            view.resize.observe(viewport, size, 12.6),
            Decision::Send(1280, 800)
        );
    }

    #[test]
    fn d4_display_quad_texture_corners_and_seam() {
        use ptsr_model::rdp::display::{Grid, Plan, Scale};
        let layout = Plan::new(Grid::Quad, 3, Scale::ALL)
            .unwrap()
            .layout()
            .resize_to(400, 400)
            .unwrap();
        let ctx = egui::Context::default();
        let screen = Screen::default();
        screen.replace_layout(layout).unwrap();
        let mut view = Desktop::default();
        view.attach_queued(screen.clone());
        let draw = |view: &mut Desktop| {
            ctx.run_ui(Default::default(), |ui| {
                view.show(ui, 1, Language::En, true);
            })
        };
        let corners = [0, 399, 399 * 400, 400 * 400 - 1];
        let mut frame = [0, 0, 0, 255].repeat(400 * 400);
        for (i, offset) in corners.into_iter().enumerate() {
            frame[4 * offset] = 50 * (i as u8 + 1);
        }
        assert!(screen.update(400, 400, &frame));
        let out = draw(&mut view);
        let id = view.image.as_ref().unwrap().0.id();
        let (_, full) = out
            .textures_delta
            .set
            .iter()
            .find(|(k, _)| *k == id)
            .unwrap();
        let egui::ImageData::Color(image) = &full.image;
        assert_eq!(
            corners.map(|offset| image.pixels[offset].r()),
            [50, 100, 150, 200]
        );
        assert_eq!(
            out.shapes
                .iter()
                .filter(|s| matches!(&s.shape, egui::Shape::Mesh(m) if m.texture_id == id))
                .count(),
            4
        );
        frame.fill(97);
        assert_eq!(
            screen.paint(400, 400, &frame, [199, 199, 200, 200]),
            Some(true)
        );
        let changed = draw(&mut view);
        let (_, delta) = changed
            .textures_delta
            .set
            .iter()
            .find(|(k, _)| *k == id)
            .unwrap();
        let egui::ImageData::Color(tile) = &delta.image;
        assert_eq!(delta.pos, Some([199, 199]));
        assert_eq!(tile.size, [2, 2]);
        assert!(
            tile.pixels
                .iter()
                .all(|p| p.to_array() == [97, 97, 97, 255])
        );
        screen
            .replace_layout(layout.with_primary(1).unwrap())
            .unwrap();
        assert!(screen.update(400, 400, &frame));
        let _ = draw(&mut view);
        assert!(view.image.is_none());
        view.attach_queued(screen);
        let _ = draw(&mut view);
        assert_ne!(view.image.as_ref().unwrap().0.id(), id);
    }

    #[test]
    fn texture_damage_preserves_gaps_and_replaces_undrained_resizes() {
        let ctx = egui::Context::default();
        let mut view = Desktop::default();
        let screen = Screen::default();
        view.attach(screen.clone());
        let draw = |view: &mut Desktop, pos, size, expected: &[u8]| {
            let out = ctx.run_ui(Default::default(), |ui| {
                view.show(ui, 1, Language::En, true);
            });
            let id = view.image.as_ref().unwrap().0.id();
            let mut uploads = out.textures_delta.set.iter().filter(|(k, _)| *k == id);
            let (_, delta) = uploads.next().unwrap();
            assert!(uploads.next().is_none());
            assert_eq!(delta.pos, pos);
            let egui::ImageData::Color(image) = &delta.image;
            assert_eq!(image.size, size);
            let rgba: Vec<_> = image.pixels.iter().flat_map(|p| p.to_array()).collect();
            assert_eq!(rgba, expected);
        };
        let mut src = [1, 2, 3, 0].repeat(5);
        let pixel = [1, 0, 1, 0];
        screen.paint(5, 1, &src, pixel).unwrap();
        draw(&mut view, None, [5, 1], &[1, 2, 3, 255].repeat(5));
        src[4] = 11;
        screen.paint(5, 1, &src, pixel).unwrap();
        src[12] = 41;
        screen.paint(5, 1, &src, [3, 0, 3, 0]).unwrap();
        draw(
            &mut view,
            Some([1, 0]),
            [3, 1],
            &[11, 2, 3, 255, 1, 2, 3, 255, 41, 2, 3, 255],
        );
        assert!(screen.take().is_none());

        // The UI can miss an entire larger desktop between two draws.
        screen.paint(8, 2, &[8; 64], pixel).unwrap();
        screen.paint(5, 1, &[7; 20], pixel).unwrap();
        draw(&mut view, None, [5, 1], &[7, 7, 7, 255].repeat(5));
        screen.paint(2, 2, &[6; 16], pixel).unwrap();
        draw(&mut view, None, [2, 2], &[6, 6, 6, 255].repeat(4));
        let next = Screen::default();
        view.attach(next.clone());
        next.paint(2, 2, &[9; 16], pixel).unwrap();
        draw(&mut view, None, [2, 2], &[9, 9, 9, 255].repeat(4));
    }

    #[test]
    fn rdp131_distant_tiles_do_not_upload_the_unchanged_desktop() {
        let ctx = egui::Context::default();
        let screen = Screen::default();
        let mut view = Desktop::default();
        view.attach(screen.clone());
        let mut src = [0, 0, 0, 0].repeat(640 * 480);
        assert_eq!(screen.paint(640, 480, &src, [0, 0, 639, 479]), Some(true));
        let draw = |view: &mut Desktop| {
            ctx.run_ui(Default::default(), |ui| {
                view.show(ui, 1, Language::En, true);
            })
        };
        let _ = draw(&mut view);
        let id = view.image.as_ref().unwrap().0.id();
        for (x, y, v) in [(0u16, 0u16, 45), (639, 479, 78), (0, 0, 93)] {
            src[4 * (usize::from(y) * 640 + usize::from(x))] = v;
            assert_eq!(screen.paint(640, 480, &src, [x, y, x, y]), Some(true));
        }
        let out = draw(&mut view);
        let mut uploads = out
            .textures_delta
            .set
            .iter()
            .filter(|(k, _)| *k == id)
            .map(|(_, d)| {
                let egui::ImageData::Color(im) = &d.image;
                (d.pos, im.size, im.pixels[0].to_array())
            })
            .collect::<Vec<_>>();
        uploads.sort_unstable();
        assert_eq!(
            uploads,
            [
                (Some([0, 0]), [1, 1], [93, 0, 0, 255]),
                (Some([639, 479]), [1, 1], [78, 0, 0, 255])
            ]
        );
        assert!(
            !draw(&mut view)
                .textures_delta
                .set
                .iter()
                .any(|(k, _)| *k == id)
        );
    }

    #[test]
    fn small_tile_only_uploads_changed_texture_region() {
        let ctx = egui::Context::default();
        let screen = Screen::default();
        let mut view = Desktop::default();
        view.attach(screen.clone());
        let mut src = vec![0; 128 * 96 * 4];
        screen.paint(128, 96, &src, [0, 0, 127, 95]).unwrap();
        let _ = ctx.run_ui(Default::default(), |ui| {
            view.show(ui, 1, Language::En, true);
        });
        let id = view.image.as_ref().unwrap().0.id();
        src[(31 * 128 + 17) * 4] = 123;
        screen.paint(128, 96, &src, [17, 31, 20, 34]).unwrap();
        let out = ctx.run_ui(Default::default(), |ui| {
            view.show(ui, 1, Language::En, true);
        });
        let changes: Vec<_> = out
            .textures_delta
            .set
            .iter()
            .filter(|(k, _)| *k == id)
            .collect();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].1.pos, Some([17, 31]));
        assert_eq!(changes[0].1.image.size(), [4, 4]);
    }

    #[test]
    fn physical_identity_unsupported_keys_do_not_repeat_or_release_a_held_key() {
        let mut capture = Capture {
            active: true,
            ..Default::default()
        };
        let a = scancode(Key::A).unwrap();
        assert!(scancode(Key::F13).is_none());
        for (physical_key, key, pressed, repeat, emit, held) in [
            (Some(Key::A), Key::A, true, false, true, true),
            (Some(Key::F13), Key::A, true, false, false, true),
            (Some(Key::F13), Key::A, true, true, false, true),
            (Some(Key::F13), Key::A, false, false, false, true),
            (Some(Key::A), Key::A, true, true, true, true),
            (Some(Key::A), Key::A, false, false, true, false),
            (Some(Key::F13), Key::A, true, false, false, false),
            (Some(Key::A), Key::B, true, false, true, true),
            (Some(Key::A), Key::B, false, false, true, false),
            (None, Key::A, true, false, true, true),
            (None, Key::A, false, false, true, false),
        ] {
            let mut out = vec![];
            let event = Event::Key {
                key,
                physical_key,
                pressed,
                repeat,
                modifiers: Modifiers::NONE,
            };
            capture.event(Rect::NOTHING, (8, 8), &event, &mut out);
            let expected = Input::Key {
                code: a.0,
                extended: a.1,
                down: pressed,
            };
            assert!(
                if emit {
                    out == [expected]
                } else {
                    out.is_empty()
                },
                "{event:?}"
            );
            assert_eq!(capture.keys.contains(&a), held);
            assert_eq!(capture.keys.len(), usize::from(held));
        }
    }

    #[test]
    fn reattach_gap_observes_physical_release_only_in_a_focused_window() {
        for (frame, clipped) in [(false, false), (true, true), (true, false)] {
            for (focused, lost, expected) in [
                (false, false, [true; 3]),
                (true, true, [true; 3]),
                (true, false, [false, true, false]),
            ] {
                let ctx = egui::Context::default();
                let mut view = Desktop::default();
                view.input.modifiers = [true; 3];
                let screen = Screen::default();
                view.attach(screen.clone());
                if frame {
                    assert!(screen.update(8, 8, &[0; 8 * 8 * 4]));
                }
                let raw = egui::RawInput {
                    focused,
                    modifiers: Modifiers::SHIFT,
                    events: if lost {
                        vec![Event::WindowFocused(false)]
                    } else {
                        vec![]
                    },
                    ..Default::default()
                };
                let _ = ctx.run_ui(raw, |ui| {
                    if clipped {
                        ui.set_clip_rect(Rect::NOTHING);
                    }
                    let shown = view.show(ui, 1, Language::En, !frame || clipped);
                    assert!(shown.inputs.is_empty() && shown.resize.is_none());
                });
                assert_eq!(view.image.is_some(), frame);
                assert_eq!(
                    view.input.suppressed_modifiers, expected,
                    "frame={frame}, clipped={clipped}"
                );
                if focused && !lost {
                    let mut keys = Vec::new();
                    view.input
                        .sync_modifiers(Modifiers::CTRL | Modifiers::SHIFT, &mut keys);
                    assert!(matches!(
                        keys.as_slice(),
                        [Input::Key {
                            code: 0x1d,
                            down: true,
                            ..
                        }]
                    ));
                }
            }
        }
    }

    #[test]
    fn smaller_frame_bounds_button_up_even_on_early_return() {
        for (hidden, enabled, release_first) in [
            (false, true, false),
            (true, true, false),
            (false, false, false),
            (false, true, true),
        ] {
            for (last, expected) in [
                ((191, 107), (63, 47)),
                ((12, 8), (12, 8)),
                ((80, 5), (63, 5)),
            ] {
                let ctx = egui::Context::default();
                let screen = Screen::default();
                let mut view = Desktop::default();
                view.attach(screen.clone());
                assert!(screen.update(192, 108, &vec![0; 192 * 108 * 4]));
                let pos = Pos2::new(f32::from(last.0) + 0.5, f32::from(last.1) + 0.5);
                let mut raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(192., 108.))),
                    ..Default::default()
                };
                raw.events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                });
                let _ = ctx.run_ui(raw, |ui| {
                    view.show(ui, 1, Language::En, true);
                });
                assert!(view.input.active && view.input.buttons[0]);
                assert_eq!(view.input.last, last);
                assert!(screen.update(64, 48, &vec![0; 64 * 48 * 4]));
                let mut inputs = Vec::new();
                // Switching tabs can lose capture before the new image is drawn.
                if release_first {
                    inputs.extend(view.release());
                    assert_eq!(inputs.len(), 1);
                }
                let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                    if hidden {
                        ui.set_clip_rect(Rect::NOTHING);
                    }
                    inputs.extend(view.show(ui, 1, Language::En, enabled).inputs);
                });
                assert_eq!(view.image.as_ref().unwrap().1, (64, 48));
                if enabled && !hidden && !release_first {
                    assert!(inputs.is_empty() && view.input.buttons[0]);
                    inputs.extend(view.release());
                }
                assert!(
                    matches!(inputs.as_slice(), [Input::Button {which: Button::Left, down: false, x, y}] if (*x, *y) == expected)
                );
                assert!(view.release().is_empty());
            }
        }
    }

    #[test]
    fn caption_and_plate_are_clipped_to_the_desktop_image() {
        for (width, height) in [(40, 16), (640, 360)] {
            let ctx = egui::Context::default();
            let screen = Screen::default();
            assert!(screen.update(
                width,
                height,
                &vec![0; usize::from(width) * usize::from(height) * 4]
            ));
            let mut view = Desktop::default();
            view.attach(screen);
            view.shrink_only = true;
            let bounds = Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0));
            let out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(bounds),
                    ..Default::default()
                },
                |ui| {
                    view.show(ui, 1, Language::Ru, true);
                },
            );
            let image =
                Rect::from_center_size(bounds.center(), Vec2::new(width.into(), height.into()));
            let mut plate = None;
            let mut text = None;
            for item in out.shapes {
                match item.shape {
                    egui::Shape::Rect(r) if r.fill == Color32::from_black_alpha(170) => {
                        plate = Some((item.clip_rect, r.rect))
                    }
                    egui::Shape::Text(t) if t.galley.job.text == caption(None, Language::Ru) => {
                        text = Some((item.clip_rect, t.pos))
                    }
                    _ => {}
                }
            }
            let (clip, rect) = plate.expect("caption background");
            assert_eq!(rect.width() > image.width(), width == 40);
            assert_eq!(clip, image);
            assert_eq!(text, Some((image, rect.min + Vec2::new(4.0, 2.0))));
        }
    }

    /// A reconnect is a new session: the numbers and the planner of the one it
    /// replaced are gone, so the same viewport asks again on its own account.
    #[test]
    fn a_reconnected_session_asks_for_the_pane_size_without_the_dead_ones_cooldown() {
        let mut view = Desktop::default();
        let profile = (1024, 768);
        // The first session settled on the pane size and the request went out.
        assert_eq!(
            view.resize.observe((1280, 800), profile, 0.0),
            Decision::Wait
        );
        assert_eq!(
            view.resize.observe((1280, 800), profile, 0.5),
            Decision::Send(1280, 800)
        );
        // The link dropped by itself and a new session presents the profile
        // size again; the pane is still the same viewport.
        view.attach(Screen::default());
        // The cooldown of the session that died must not keep the pane
        // letterboxed: the new desktop never saw that request.
        assert_eq!(
            view.resize.observe((1280, 800), profile, 0.6),
            Decision::Wait
        );
        assert_eq!(
            view.resize.observe((1280, 800), profile, 1.1),
            Decision::Send(1280, 800),
            "a new session must not wait out the cooldown of the session it replaced"
        );
    }

    #[test]
    fn invalid_pointer_button_does_not_invent_an_edge_or_release_keys() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.));
        let key = scancode(Key::A).unwrap();
        for pressed in [false, true] {
            let mut c = Capture {
                active: true,
                keys: BTreeSet::from([key]),
                buttons: [true, false, false],
                last: (37, 24),
                ..Default::default()
            };
            let mut out = vec![];
            let event = Event::PointerButton {
                pos: Pos2::new(1., f32::NAN),
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            c.event(rect, (100, 100), &event, &mut out);
            assert!(
                out == [Input::Button {
                    which: Button::Left,
                    down: false,
                    x: 37,
                    y: 24
                }]
            );
            assert!(c.active && c.keys == BTreeSet::from([key]) && c.pointer.is_none());
        }
    }

    #[test]
    fn invalid_pointer_during_drag_releases_at_the_last_valid_pixel_only_once() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.));
        let size = (100, 100);
        let key = scancode(Key::A).unwrap();
        for pos in [
            Pos2::new(f32::NAN, 9.),
            Pos2::new(8., f32::NAN),
            Pos2::new(f32::INFINITY, 9.),
            Pos2::new(8., f32::NEG_INFINITY),
            Pos2::new(120., 50.),
        ] {
            let mut c = Capture {
                active: true,
                keys: BTreeSet::from([key]),
                buttons: [true, true, false],
                last: (31, 42),
                pointer: Some(Pos2::new(31., 42.)),
                wheel_remainder: [0.5, -0.5],
                ..Default::default()
            };
            let mut out = vec![];
            let movement = Event::PointerMoved(pos);
            c.event(rect, size, &movement, &mut out);
            assert_eq!(c.wheel_remainder, [0.; 2]);
            assert!(c.active && c.keys == BTreeSet::from([key]));
            if pos.x.is_finite() && pos.y.is_finite() {
                assert!(out == [Input::Move { x: 99, y: 50 }]);
                assert_eq!(c.buttons, [true, true, false]);
                assert_eq!(c.pointer, Some(pos));
                continue;
            }
            assert!(
                out == [Button::Left, Button::Right].map(|which| Input::Button {
                    which,
                    down: false,
                    x: 31,
                    y: 42
                }),
                "{pos:?}"
            );
            assert_eq!(c.last, (31, 42));
            assert_eq!(c.pointer, None);
            assert_eq!(c.buttons, [false; 3]);
            out.clear();
            c.event(rect, size, &movement, &mut out);
            c.event(rect, size, &Event::PointerGone, &mut out);
            assert!(out.is_empty());
        }
    }

    #[test]
    fn unmatched_up_outside_clears_both_wheel_axes_but_keeps_the_drag() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.));
        let button = |button, pos, pressed| Event::PointerButton {
            pos,
            pressed,
            button,
            modifiers: Modifiers::NONE,
        };
        let wheel = Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(-0.25, 0.25),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        };
        for other in [PointerButton::Secondary, PointerButton::Extra1] {
            for inside in [true, false] {
                let mut c = Capture::default();
                let mut out = vec![];
                let size = (100, 100);
                c.event(
                    rect,
                    size,
                    &button(PointerButton::Primary, rect.center(), true),
                    &mut out,
                );
                out.clear();
                c.event(rect, size, &wheel, &mut out);
                let pos = if inside {
                    rect.center()
                } else {
                    Pos2::new(120., 50.)
                };
                c.event(rect, size, &button(other, pos, false), &mut out);
                assert!(out.is_empty() && c.active && c.buttons == [true, false, false]);
                c.event(rect, size, &Event::PointerMoved(rect.center()), &mut out);
                out.clear();
                c.event(rect, size, &wheel, &mut out);
                if inside {
                    assert!(matches!(
                        out.as_slice(),
                        [
                            Input::Wheel {
                                horizontal: false,
                                delta: 1,
                                ..
                            },
                            Input::Wheel {
                                horizontal: true,
                                delta: 1,
                                ..
                            }
                        ]
                    ));
                } else {
                    assert!(out.is_empty());
                }
            }
        }
    }

    #[test]
    fn outside_release_resets_wheel_without_an_intermediate_move() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.));
        let button = |pos, pressed| Event::PointerButton {
            pos,
            pressed,
            button: PointerButton::Primary,
            modifiers: Modifiers::SHIFT,
        };
        let wheel = Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(-0.25, 0.25),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::SHIFT,
        };
        for (x, expected) in [(50., 50), (120., 99)] {
            let mut c = Capture::default();
            let mut out = vec![];
            c.event(rect, (100, 100), &button(rect.center(), true), &mut out);
            out.clear();
            c.event(rect, (100, 100), &wheel, &mut out);
            assert!(out.is_empty());
            let up = button(Pos2::new(x, 50.), false);
            c.event(rect, (100, 100), &up, &mut out);
            c.event(rect, (100, 100), &up, &mut out);
            assert!(matches!(out.as_slice(),[Input::Button{down:false,x,y:50,..}] if *x==expected));
            c.event(
                rect,
                (100, 100),
                &Event::PointerMoved(rect.center()),
                &mut out,
            );
            out.clear();
            c.event(rect, (100, 100), &wheel, &mut out);
            if x > 100. {
                assert!(out.is_empty());
            } else {
                assert!(matches!(
                    out.as_slice(),
                    [
                        Input::Wheel {
                            horizontal: false,
                            delta: 1,
                            ..
                        },
                        Input::Wheel {
                            horizontal: true,
                            delta: 1,
                            ..
                        }
                    ]
                ));
            }
        }
    }

    #[test]
    fn smooth_wheel_does_not_carry_across_the_image_border() {
        let rect = Rect::from_min_size(Pos2::new(20., 20.), Vec2::splat(100.));
        let wheel = Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::splat(0.25),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        };
        for dragging in [false, true] {
            let mut c = Capture {
                active: true,
                pointer: Some(rect.center()),
                ..Default::default()
            };
            c.buttons[0] = dragging;
            let mut out = vec![];
            c.event(rect, (100, 100), &wheel, &mut out);
            assert!(out.is_empty());
            c.event(
                rect,
                (100, 100),
                &Event::PointerMoved(Pos2::new(10., 70.)),
                &mut out,
            );
            if dragging {
                assert!(matches!(out.as_slice(), [Input::Move { x: 0, y: 50 }]));
            } else {
                assert!(out.is_empty());
            }
            c.event(
                rect,
                (100, 100),
                &Event::PointerMoved(rect.center()),
                &mut out,
            );
            out.clear();
            c.event(rect, (100, 100), &wheel, &mut out);
            assert!(out.is_empty(), "stale scroll after re-entry");
            c.event(
                rect,
                (100, 100),
                &Event::PointerMoved(rect.center()),
                &mut out,
            );
            c.event(rect, (100, 100), &wheel, &mut out);
            assert!(matches!(
                out.as_slice(),
                [
                    Input::Move { .. },
                    Input::Wheel {
                        horizontal: false,
                        delta: 1,
                        ..
                    },
                    Input::Wheel {
                        horizontal: true,
                        delta: -1,
                        ..
                    }
                ]
            ));
        }
    }

    #[test]
    fn wheel_layout_gap_without_any_input_keeps_drag_but_not_old_scroll() {
        let full = Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.));
        let pos = Pos2::new(25., 100.);
        let size = (100, 100);
        for dragging in [false, true] {
            for outside in [false, true] {
                let ctx = egui::Context::default();
                let mut c = Capture {
                    active: true,
                    pointer: Some(pos),
                    buttons: [dragging, false, false],
                    ..Default::default()
                };
                let scroll = Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: Vec2::new(-0.25, 0.25),
                    phase: egui::TouchPhase::Move,
                    modifiers: Modifiers::NONE,
                };
                let mut out = vec![];
                c.event(full, size, &scroll, &mut out);
                assert!(out.is_empty());
                assert_eq!(c.wheel_remainder, [0.75; 2]);
                let last = c.last;
                let _ = ctx.run_ui(Default::default(), |ui| {
                    let rect = full.shrink(if outside { 50. } else { 10. });
                    let response = ui.interact(rect, ui.id().with("image"), egui::Sense::click());
                    response.request_focus();
                    assert!(ui.input(|input| input.events.is_empty()));
                    assert!(c.frame(&response, size).is_empty());
                });
                assert!(c.active && c.pointer == Some(pos));
                assert_eq!(c.last, last);
                assert_eq!(c.buttons[0], dragging);
                c.event(full, size, &scroll, &mut out);
                assert_eq!(out.len(), if outside { 0 } else { 2 });
                out.clear();
                for _ in 0..2 {
                    c.event(
                        full,
                        size,
                        &Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed: false,
                            modifiers: Modifiers::NONE,
                        },
                        &mut out,
                    );
                }
                assert_eq!(out.len(), usize::from(dragging));
            }
        }
    }

    #[test]
    fn wheel_outside_resized_image_discards_both_fractions_without_motion() {
        let full = Rect::from_min_size(Pos2::ZERO, Vec2::splat(200.));
        let inset = full.shrink(50.);
        let scroll = |amount: f32| Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: Vec2::new(-amount, amount),
            phase: egui::TouchPhase::Move,
            modifiers: Modifiers::NONE,
        };
        for dragging in [false, true] {
            let mut c = Capture {
                active: true,
                pointer: Some(Pos2::new(25., 100.)),
                buttons: [dragging, false, false],
                ..Default::default()
            };
            let mut out = vec![];
            let size = (100, 100);
            c.event(full, size, &scroll(0.25), &mut out);
            assert_eq!(c.wheel_remainder, [0.75; 2]);
            let last = c.last;
            c.event(inset, size, &scroll(1.), &mut out);
            assert_eq!(c.last, last);
            assert_eq!(c.buttons[0], dragging);
            assert!(out.is_empty());
            c.event(full, size, &scroll(0.125), &mut out);
            assert!(
                out.is_empty(),
                "stale wheel input after restoring the image"
            );
            c.event(full, size, &scroll(0.25), &mut out);
            assert!(matches!(
                out.as_slice(),
                [
                    Input::Wheel {
                        horizontal: false,
                        delta: 1,
                        ..
                    },
                    Input::Wheel {
                        horizontal: true,
                        delta: 1,
                        ..
                    }
                ]
            ));
            assert_eq!(c.wheel_remainder, [0.125; 2]);
        }
    }

    #[test]
    fn smooth_wheel_breaks_only_the_axis_with_a_nonfinite_sample() {
        use egui::TouchPhase::{End, Move, Start};
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.));
        for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            for horizontal in [false, true] {
                for sign in [-1, 1] {
                    let mut capture = Capture {
                        active: true,
                        pointer: Some(rect.center()),
                        ..Default::default()
                    };
                    let mut scroll = |phase, broken: f32, other: f32| {
                        let (x, y) = if horizontal {
                            (broken, other)
                        } else {
                            (other, broken)
                        };
                        let mut out = vec![];
                        capture.event(
                            rect,
                            (100, 100),
                            &Event::MouseWheel {
                                unit: egui::MouseWheelUnit::Point,
                                delta: Vec2::new(-x, y) * f32::from(sign),
                                phase,
                                modifiers: Modifiers::NONE,
                            },
                            &mut out,
                        );
                        out
                    };
                    let tick = |horizontal| Input::Wheel {
                        horizontal,
                        delta: sign,
                        x: 50,
                        y: 50,
                    };
                    assert!(scroll(Start, 0.25, 0.25).is_empty());
                    assert!(scroll(Move, invalid, 0.125) == [tick(!horizontal)]);
                    assert!(scroll(Move, 0.125, 0.25).is_empty());
                    assert!(scroll(End, 0.25, 0.125) == [tick(false), tick(true)]);
                    assert_eq!(capture.wheel_remainder, [0.; 2]);
                }
            }
        }
    }

    #[test]
    fn smooth_wheel_keeps_fractions_only_within_the_same_gesture() {
        use egui::TouchPhase::{Cancel, End, Move, Start};
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.));
        let mut capture = Capture {
            active: true,
            pointer: Some(rect.center()),
            ..Default::default()
        };
        let mut scroll = |phase, points| {
            let mut out = vec![];
            capture.event(
                rect,
                (100, 100),
                &Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: Vec2::splat(points),
                    phase,
                    modifiers: Modifiers::NONE,
                },
                &mut out,
            );
            out.into_iter()
                .map(|event| match event {
                    Input::Wheel {
                        horizontal,
                        delta,
                        x: 50,
                        y: 50,
                    } => (horizontal, delta),
                    _ => panic!("unexpected input"),
                })
                .collect::<Vec<_>>()
        };
        let pair = [(false, 1), (true, -1)];
        assert!(scroll(Move, 0.25).is_empty());
        assert_eq!(scroll(Move, 0.25), pair);
        assert!(
            scroll(Start, 0.25).is_empty(),
            "new gesture inherited a fraction"
        );
        assert_eq!(scroll(End, 0.25), pair);
        assert!(scroll(Move, 0.25).is_empty(), "End left a fraction");
        assert!(scroll(Cancel, 2.).is_empty(), "cancel sent input");
        assert!(scroll(Move, 0.25).is_empty(), "cancel left a fraction");
        assert_eq!(scroll(Move, 0.25), pair);
    }

    #[test]
    fn smooth_wheel_accumulates_per_axis_and_resets_with_capture() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.));
        let scroll = |capture: &mut Capture, dx, dy, count| {
            capture.active = true;
            capture.pointer = Some(rect.center());
            let mut out = vec![];
            for _ in 0..count {
                capture.event(
                    rect,
                    (100, 100),
                    &Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: Vec2::new(dx, dy),
                        phase: egui::TouchPhase::Move,
                        modifiers: Modifiers::NONE,
                    },
                    &mut out,
                );
            }
            let mut totals = [0i32; 2];
            for event in out {
                let Input::Wheel {
                    horizontal,
                    delta,
                    x,
                    y,
                } = event
                else {
                    panic!("unexpected input")
                };
                assert_eq!((x, y), (50, 50));
                assert!((1..=240).contains(&delta.unsigned_abs()));
                totals[usize::from(horizontal)] += i32::from(delta);
            }
            totals
        };
        let mut c = Capture::default();
        assert_eq!(scroll(&mut c, 0.125, 0.125, 2), [0, 0]);
        assert_eq!(scroll(&mut c, 0.125, 0.125, 1), [1, -1]);
        assert_eq!(scroll(&mut c, -0.125, -0.125, 3), [-1, 1]);
        assert_eq!(scroll(&mut c, 0., 0.125, 8), [3, 0]);
        assert_eq!(scroll(&mut c, 0., 1000., 1), [1920, 0]);
        assert_eq!(scroll(&mut c, 0., 0., 1), [0, 0]);
        for reset in 0..3 {
            assert_eq!(scroll(&mut c, 0.125, 0.125, 2), [0, 0]);
            match reset {
                0 => c.forget_held(),
                1 => {
                    c.release();
                }
                _ => c.event(rect, (100, 100), &Event::PointerGone, &mut vec![]),
            }
            assert_eq!(scroll(&mut c, 0.125, 0.125, 2), [0, 0]);
            c = Capture::default();
        }
    }

    #[test]
    fn reconnect_gap_never_replays_keys_or_claims_new_focus() {
        for case in ["normal", "gap", "disabled", "popup", "lost"] {
            let ctx = egui::Context::default();
            let mut view = Desktop::default();
            let screen = Screen::default();
            view.attach(screen.clone());
            let key = |key| Event::Key {
                key,
                physical_key: Some(key),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            };
            let frame = |view: &mut Desktop, events, mode: &str| {
                let mut sent = vec![];
                let mut retained = false;
                let input = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(192., 108.))),
                    events,
                    ..Default::default()
                };
                let _ = ctx.run_ui(input, |ui| {
                    let id = ui.make_persistent_id(("rdp-image", 1_u64));
                    if mode == "popup" {
                        egui::Popup::open_id(&ctx, id.with("menu"));
                    }
                    if mode == "lost" {
                        ctx.memory_mut(|m| m.surrender_focus(id));
                    }
                    retained = ctx.memory(|m| m.has_focus(id));
                    sent.extend(view.show(ui, 1, Language::En, mode != "disabled").inputs);
                });
                (retained, sent)
            };
            assert!(screen.update(192, 108, &vec![0; 192 * 108 * 4]));
            let button = |pressed| Event::PointerButton {
                pos: Pos2::new(80., 50.),
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            frame(&mut view, vec![button(true)], "normal");
            assert!(frame(&mut view, vec![button(false)], "normal").0 && view.input.active);
            let replacement = Screen::default();
            view.attach(replacement.clone());
            if case == "gap" {
                assert!(frame(&mut view, vec![key(Key::B)], "normal").1.is_empty());
            }
            assert!(replacement.update(192, 108, &vec![0; 192 * 108 * 4]));
            let (retained, sent) = frame(&mut view, vec![key(Key::A)], case);
            // Without a texture the image widget was absent for a whole frame.
            assert_eq!(retained, !matches!(case, "lost" | "gap"), "{case}");
            if case == "normal" {
                assert!(matches!(
                    sent.as_slice(),
                    [Input::Key {
                        code: 0x1e,
                        down: true,
                        ..
                    }]
                ));
            } else {
                assert!(sent.is_empty() && !view.input.active);
            }
        }
    }

    #[test]
    fn inactive_frame_observes_physical_release_but_not_window_loss() {
        let all = Modifiers::CTRL | Modifiers::SHIFT | Modifiers::ALT;
        for (index, remaining) in [
            Modifiers::SHIFT | Modifiers::ALT,
            Modifiers::CTRL | Modifiers::ALT,
            Modifiers::CTRL | Modifiers::SHIFT,
            all,
        ]
        .into_iter()
        .enumerate()
        {
            let ctx = egui::Context::default();
            let mut input = Capture {
                modifiers: [true; 3],
                ..Default::default()
            };
            input.forget_held();
            let frame = |input: &mut Capture, modifiers, focused, events| {
                let mut sent = Vec::new();
                let _ = ctx.run_ui(
                    egui::RawInput {
                        modifiers,
                        focused,
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        let response =
                            ui.allocate_response(Vec2::splat(100.), egui::Sense::click());
                        sent.extend(input.frame(&response, (100, 100)));
                    },
                );
                sent
            };
            assert!(frame(&mut input, Modifiers::NONE, false, vec![]).is_empty());
            assert!(
                frame(
                    &mut input,
                    Modifiers::NONE,
                    true,
                    vec![Event::WindowFocused(false)]
                )
                .is_empty()
            );
            assert_eq!(input.suppressed_modifiers, [true; 3]);
            assert!(frame(&mut input, remaining, true, vec![]).is_empty());
            assert!(!input.active);
            let sent = frame(
                &mut input,
                all,
                true,
                vec![Event::PointerButton {
                    pos: Pos2::new(40., 40.),
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: all,
                }],
            );
            if let Some(code) = MODIFIERS.get(index) {
                assert!(
                    matches!(sent.as_slice(), [Input::Key {code:c,down:true,..}, Input::Button {..}] if c==code)
                );
            } else {
                assert!(matches!(sent.as_slice(), [Input::Button { .. }]));
            }
        }
    }

    #[test]
    fn release_before_attach_inactive_frame_observes_only_trusted_physical_ups() {
        for lost in [false, true] {
            let mut view = Desktop::default();
            view.input.modifiers = [true; 3];
            let raw = egui::RawInput {
                focused: true,
                modifiers: Modifiers::SHIFT,
                events: if lost {
                    vec![Event::WindowFocused(false)]
                } else {
                    vec![]
                },
                ..Default::default()
            };
            let mut ups = vec![];
            let _ = egui::Context::default().run_ui(raw, |ui| {
                ups.extend(view.show(ui, 1, Language::En, false).inputs);
            });
            assert_eq!(ups.len(), 3);
            view.attach(Screen::default());
            assert_eq!(view.input.suppressed_modifiers, [lost, true, lost]);
        }
    }

    #[test]
    fn release_before_attach_filters_only_keys_still_held_on_the_old_link() {
        let key = |i, down| Input::Key {
            code: MODIFIERS[i],
            extended: false,
            down,
        };
        let both = Modifiers::CTRL | Modifiers::SHIFT;
        for (reattach, released_ctrl) in [(true, false), (true, true), (false, false)] {
            let mut view = Desktop::default();
            let mut out = vec![];
            view.input.active = true;
            view.input.sync_modifiers(both, &mut out);
            assert!(out == [key(0, true), key(1, true)]);
            assert!(view.release() == [key(0, false), key(1, false)]);
            assert!(view.release().is_empty());
            if released_ctrl {
                view.input.filter_modifiers(Modifiers::SHIFT);
            }
            if reattach {
                view.attach(Screen::default());
                view.attach(Screen::default());
            }
            view.input.active = true;
            out.clear();
            view.input.sync_modifiers(both, &mut out);
            if !reattach {
                assert!(out == [key(0, true), key(1, true)]);
                continue;
            }
            if released_ctrl {
                assert!(out == [key(0, true)]);
            } else {
                assert!(out.is_empty());
                view.input.sync_modifiers(Modifiers::SHIFT, &mut out);
                view.input.sync_modifiers(both, &mut out);
                assert!(out == [key(0, true)]);
            }
            out.clear();
            view.input.sync_modifiers(Modifiers::CTRL, &mut out);
            view.input.sync_modifiers(both, &mut out);
            assert!(out == [key(1, true)]);
        }
    }

    #[test]
    fn reconnect_held_modifiers_wait_for_release_even_across_two_attaches() {
        let states = [Modifiers::CTRL, Modifiers::SHIFT, Modifiers::ALT];
        for (i, held) in states.into_iter().enumerate() {
            let mut view = Desktop::default();
            view.input.active = true;
            let mut out = vec![];
            view.input.sync_modifiers(held, &mut out);
            let key = |i, down| Input::Key {
                code: MODIFIERS[i],
                extended: false,
                down,
            };
            assert!(out == [key(i, true)]);
            out.clear();
            view.attach(Screen::default());
            view.attach(Screen::default());
            view.input.sync_modifiers(held, &mut out);
            assert!(out.is_empty());
            assert!(view.release().is_empty());
            view.input.active = true;
            view.input.event(
                Rect::EVERYTHING,
                (10, 10),
                &Event::Key {
                    key: Key::A,
                    physical_key: None,
                    pressed: true,
                    repeat: true,
                    modifiers: held,
                },
                &mut out,
            );
            assert!(out.is_empty());
            let other = (i + 1) % states.len();
            view.input.sync_modifiers(held | states[other], &mut out);
            view.input.sync_modifiers(states[other], &mut out);
            assert!(out == [key(other, true)]);
            out.clear();
            view.input.sync_modifiers(held | states[other], &mut out);
            assert!(out == [key(i, true)]);
            assert_eq!(view.release().len(), 2);
        }
    }

    #[test]
    fn wheel_before_a_move_in_the_same_frame_is_not_applied_to_the_future_point() {
        let ctx = egui::Context::default();
        let mut view = Desktop::default();
        let screen = Screen::default();
        assert!(screen.update(100, 100, &[5, 7, 3, 255].repeat(100 * 100)));
        view.attach(screen);
        let frame = |view: &mut Desktop, time: f64, events| {
            let mut sent = Vec::new();
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(100., 100.))),
                    time: Some(time),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |ui| {
                    sent.extend(view.show(ui, 1, Language::En, true).inputs);
                },
            );
            sent
        };
        let _ = frame(&mut view, 0.1, vec![]);
        let click = |pressed| Event::PointerButton {
            pos: Pos2::new(50., 50.),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let _ = frame(&mut view, 0.2, vec![click(true), click(false)]);
        assert!(view.input.active);
        let _ = frame(&mut view, 0.3, vec![Event::PointerGone]);
        assert!(view.input.pointer.is_none());
        let wheel = Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta: Vec2::new(0., 1.),
            phase: egui::TouchPhase::Start,
            modifiers: Modifiers::NONE,
        };
        // The pointer was gone at the wheel. The move later in this frame is
        // the future position and must not give that wheel a target.
        let sent = frame(
            &mut view,
            0.4,
            vec![wheel.clone(), Event::PointerMoved(Pos2::new(50., 50.))],
        );
        assert!(
            sent == [Input::Move { x: 50, y: 50 }],
            "wheel used the end-of-frame pointer"
        );
        // Once the move happened, the same frame order delivers the wheel there.
        let sent = frame(
            &mut view,
            0.5,
            vec![Event::PointerMoved(Pos2::new(50., 50.)), wheel],
        );
        assert!(
            sent == [
                Input::Move { x: 50, y: 50 },
                Input::Wheel {
                    horizontal: false,
                    delta: 120,
                    x: 50,
                    y: 50
                }
            ]
        );
    }

    #[test]
    fn repeat_of_held_modifier_never_lifts_suppression_before_or_after_first_show() {
        let ctx = egui::Context::default();
        let paint = |red: u8| {
            let screen = Screen::default();
            assert!(screen.update(100, 100, &[red, 7, 3, 255].repeat(100 * 100)));
            screen
        };
        let mut view = Desktop::default();
        view.attach_queued(paint(11));
        let frame = |view: &mut Desktop, time: f64, modifiers, events| {
            let mut sent = Vec::new();
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(100., 100.))),
                    time: Some(time),
                    focused: true,
                    modifiers,
                    events,
                    ..Default::default()
                },
                |ui| {
                    sent.extend(view.show(ui, 1, Language::En, true).inputs);
                },
            );
            sent
        };
        // Present and focus the old screen by clicking it.
        let _ = frame(&mut view, 0.1, Modifiers::NONE, vec![]);
        let (press, release) = (
            Event::PointerButton {
                pos: Pos2::new(50., 50.),
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
            Event::PointerButton {
                pos: Pos2::new(50., 50.),
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            },
        );
        let _ = frame(&mut view, 0.2, Modifiers::NONE, vec![press, release]);
        assert!(view.input.active);
        // The old link has Ctrl down through the aggregate fallback.
        let _ = frame(&mut view, 0.3, Modifiers::CTRL, vec![]);
        assert!(view.input.modifiers[0] && view.input.keys.is_empty());
        // Link loss and automatic re-attach while Ctrl stays physically held.
        view.attach_queued(paint(22));
        assert!(view.input.suppressed_modifiers[0]);
        let repeat = |pressed, modifiers| Event::Key {
            key: Key::ControlRight,
            physical_key: Some(Key::ControlRight),
            pressed,
            repeat: true,
            modifiers,
        };
        // Repeat before the first show (Waiting/FirstFrame) and after it (Live)
        // is not a physical press: suppression stays and nothing is announced.
        assert!(
            frame(
                &mut view,
                0.4,
                Modifiers::CTRL,
                vec![repeat(true, Modifiers::CTRL)]
            )
            .is_empty()
        );
        assert!(
            frame(
                &mut view,
                0.5,
                Modifiers::CTRL,
                vec![repeat(true, Modifiers::CTRL)]
            )
            .is_empty()
        );
        assert_eq!(view.input.modifier_tracked, [false; 3]);
        assert!(view.input.suppressed_modifiers[0]);
        assert!(
            frame(
                &mut view,
                0.6,
                Modifiers::CTRL,
                vec![repeat(true, Modifiers::CTRL)]
            )
            .is_empty()
        );
        assert!(view.input.modifier_tracked == [false; 3] && view.input.keys.is_empty());
        // Even a non-repeat press while the old side is unresolved waits for
        // the physical release; the release itself emits no up (none was sent).
        let press_event = |pressed, modifiers| Event::Key {
            key: Key::ControlRight,
            physical_key: Some(Key::ControlRight),
            pressed,
            repeat: false,
            modifiers,
        };
        assert!(
            frame(
                &mut view,
                0.7,
                Modifiers::CTRL,
                vec![press_event(true, Modifiers::CTRL)]
            )
            .is_empty()
        );
        assert!(view.input.suppressed_modifiers[0]);
        assert!(
            frame(
                &mut view,
                0.8,
                Modifiers::NONE,
                vec![press_event(false, Modifiers::NONE)]
            )
            .is_empty()
        );
        assert!(!view.input.suppressed_modifiers[0] && view.input.modifier_tracked == [false; 3]);
        // A fresh press after that release reaches the replacement screen.
        assert!(
            frame(
                &mut view,
                0.9,
                Modifiers::CTRL,
                vec![press_event(true, Modifiers::CTRL)]
            ) == [Input::Key {
                code: 0x1d,
                extended: true,
                down: true
            }]
        );
        assert!(
            frame(
                &mut view,
                1.0,
                Modifiers::NONE,
                vec![press_event(false, Modifiers::NONE)]
            ) == [Input::Key {
                code: 0x1d,
                extended: true,
                down: false
            }]
        );
    }

    #[test]
    fn a_new_session_keeps_the_focus_but_not_the_held_keys() {
        let mut view = Desktop::default();
        // The pane was in use when the link dropped: focus held, a key and a
        // button down.
        view.input.active = true;
        view.input.keys.insert((0x1e, false));
        view.input.modifiers = [true, false, false];
        view.input.buttons = [true, false, false];
        view.attach(Screen::default());
        assert!(
            view.input.active,
            "focus is the pane's, not the session's: typing must work without another click"
        );
        assert!(
            view.input.keys.is_empty()
                && view.input.buttons == [false; 3]
                && view.input.modifiers == [false; 3],
            "keys and buttons held against the dead session must not reach its replacement"
        );
    }

    #[test]
    fn focus_acquisition_discard_does_not_replay_the_same_pointer_or_wheel() {
        let ctx = egui::Context::default();
        let screen = Screen::default();
        assert!(screen.update(100, 100, &vec![0; 100 * 100 * 4]));
        let mut view = Desktop::default();
        view.attach(screen);
        let raw = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(100., 100.))),
            ..Default::default()
        };
        let _ = ctx.run_ui(raw(), |ui| {
            view.show(ui, 1, Language::En, true);
        });
        let mut sent = Vec::new();
        let mut passes = 0;
        let _ = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(100., 100.))),
                events: vec![
                    Event::PointerMoved(Pos2::new(50., 50.)),
                    Event::PointerButton {
                        pos: Pos2::new(50., 50.),
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    },
                    Event::PointerButton {
                        pos: Pos2::new(50., 50.),
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: Modifiers::NONE,
                    },
                    Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: Vec2::new(0., 1.),
                        phase: egui::TouchPhase::Move,
                        modifiers: Modifiers::NONE,
                    },
                    Event::PointerMoved(Pos2::new(60., 50.)),
                ],
                ..Default::default()
            },
            |ui| {
                passes += 1;
                sent.extend(view.show(ui, 1, Language::En, true).inputs);
            },
        );
        // Installing the focus filter asks egui to run the frame again; the
        // second pass must not announce the click, the move or the wheel twice.
        assert!(passes >= 2, "focus installation did not discard");
        assert!(
            sent == [
                Input::Button {
                    which: Button::Left,
                    down: true,
                    x: 50,
                    y: 50
                },
                Input::Button {
                    which: Button::Left,
                    down: false,
                    x: 50,
                    y: 50
                },
                Input::Wheel {
                    horizontal: false,
                    delta: 3,
                    x: 50,
                    y: 50
                },
                Input::Move { x: 60, y: 50 },
            ]
        );
    }

    fn modifier_event(key: Key, pressed: bool, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn d1_boundary_waiting_does_not_arm_hidden_or_blocked_desktops() {
        let mut waiting = Desktop::default();
        let mut hidden = Desktop::default();
        let mut blocked = Desktop::default();
        let ctrl = Key::ControlRight;
        let raw = egui::RawInput {
            modifiers: Modifiers::CTRL,
            events: vec![
                modifier_event(ctrl, true, Modifiers::CTRL),
                Event::Key {
                    key: Key::W,
                    physical_key: Some(Key::S),
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::CTRL,
                },
            ],
            ..Default::default()
        };
        let _ = egui::Context::default().run_ui(raw, |ui| {
            waiting.observe_waiting_keys(ui, true);
            hidden.observe_rdp_releases(ui);
            blocked.observe_waiting_keys(ui, false);
        });
        assert_eq!(waiting.input.modifier_sides[0], [false, true]);
        assert_eq!(
            waiting.input.ordinary_held.get(&(0x1f, false)),
            Some(&Key::W)
        );
        for view in [&hidden, &blocked] {
            assert!(view.input.ordinary_held.is_empty());
            assert_eq!(view.input.modifier_sides, [[false; 2]; 3]);
            assert_eq!(view.input.suppressed_modifiers, [false; 3]);
        }
        for view in [&mut waiting, &mut hidden, &mut blocked] {
            assert!(!view.input.active);
            assert!(view.release().is_empty());
        }
    }

    #[test]
    fn modifier_sides_super_and_layout_keys_keep_their_own_scan_codes() {
        let ctx = egui::Context::default();
        let screen = Screen::default();
        assert!(screen.update(100, 100, &vec![0; 100 * 100 * 4]));
        let mut view = Desktop::default();
        view.attach(screen);
        let mut frame = |events, modifiers| {
            let mut sent = Vec::new();
            let _ = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(100., 100.))),
                    focused: true,
                    modifiers,
                    events,
                    ..Default::default()
                },
                |ui| {
                    sent.extend(view.show(ui, 1, Language::En, true).inputs);
                },
            );
            sent
        };
        // First click gives the image input capture.
        let click = |pressed| Event::PointerButton {
            pos: Pos2::new(50., 50.),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(vec![click(true), click(false)], Modifiers::NONE);
        // Right Shift, Right Ctrl and Right Alt are distinct scan codes from
        // their left counterparts; Right Ctrl and Right Alt are extended.
        for (key, modifiers, code, extended) in [
            (Key::ShiftRight, Modifiers::SHIFT, 0x36, false),
            (Key::ControlRight, Modifiers::CTRL, 0x1d, true),
            (Key::AltRight, Modifiers::ALT, 0x38, true),
        ] {
            assert!(
                frame(vec![modifier_event(key, true, modifiers)], modifiers)
                    == [Input::Key {
                        code,
                        extended,
                        down: true
                    }]
            );
            assert!(
                frame(
                    vec![modifier_event(key, false, Modifiers::NONE)],
                    Modifiers::NONE
                ) == [Input::Key {
                    code,
                    extended,
                    down: false
                }]
            );
        }
        // Left modifiers keep the aggregate fallback and the left codes.
        assert!(
            frame(
                vec![modifier_event(Key::ControlLeft, true, Modifiers::CTRL)],
                Modifiers::CTRL
            ) == [Input::Key {
                code: 0x1d,
                extended: false,
                down: true
            }]
        );
        assert!(
            frame(
                vec![modifier_event(Key::ControlLeft, false, Modifiers::NONE)],
                Modifiers::NONE
            ) == [Input::Key {
                code: 0x1d,
                extended: false,
                down: false
            }]
        );
        // The Windows key and the 102nd ISO key reach the remote too.
        for (key, code, extended) in [
            (Key::SuperLeft, 0x5b, true),
            (Key::SuperRight, 0x5c, true),
            (Key::IntlBackslash, 0x56, false),
        ] {
            assert!(
                frame(
                    vec![modifier_event(key, true, Modifiers::NONE)],
                    Modifiers::NONE
                ) == [Input::Key {
                    code,
                    extended,
                    down: true
                }]
            );
            assert!(
                frame(
                    vec![modifier_event(key, false, Modifiers::NONE)],
                    Modifiers::NONE
                ) == [Input::Key {
                    code,
                    extended,
                    down: false
                }]
            );
        }
        // A shifted alias from the logical key still maps to its physical key.
        assert!(
            frame(
                vec![Event::Key {
                    key: Key::Exclamationmark,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::SHIFT,
                }],
                Modifiers::SHIFT
            ) == [
                Input::Key {
                    code: 0x2a,
                    extended: false,
                    down: true
                },
                Input::Key {
                    code: 0x02,
                    extended: false,
                    down: true
                }
            ]
        );
    }

    #[test]
    fn d1_unresolved_aggregate_is_not_released_by_a_single_side_up() {
        for (held, side) in [
            (Modifiers::CTRL, Key::ControlRight),
            (Modifiers::SHIFT, Key::ShiftRight),
            (Modifiers::ALT, Key::AltRight),
        ] {
            let mut capture = Capture {
                active: true,
                ..Default::default()
            };
            let mut sent = Vec::new();
            capture.sync_modifiers(held, &mut sent);
            assert_eq!(sent.len(), 1);
            capture.forget_held();
            sent.clear();
            for down in [true, false] {
                capture.event(
                    Rect::EVERYTHING,
                    (10, 10),
                    &modifier_event(side, down, held),
                    &mut sent,
                );
                capture.sync_modifiers(held, &mut sent);
                assert!(sent.is_empty());
            }
            capture.sync_modifiers(Modifiers::NONE, &mut sent);
            assert!(sent.is_empty());
            capture.sync_modifiers(held, &mut sent);
            assert_eq!(sent.len(), 1);
        }
    }

    #[test]
    fn physical_modifier_sides_are_independent_keys_in_both_orders() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(100.));
        let cases = [
            (
                Key::ShiftLeft,
                Key::ShiftRight,
                (0x2a, false),
                (0x36, false),
                Modifiers::SHIFT,
            ),
            (
                Key::ControlLeft,
                Key::ControlRight,
                (0x1d, false),
                (0x1d, true),
                Modifiers::CTRL,
            ),
            (
                Key::AltLeft,
                Key::AltRight,
                (0x38, false),
                (0x38, true),
                Modifiers::ALT,
            ),
        ];
        for (left, right, left_scan, right_scan, group) in cases {
            for reverse in [false, true] {
                let mut c = Capture {
                    active: true,
                    ..Default::default()
                };
                let mut out = Vec::new();
                let step =
                    |c: &mut Capture, key: Key, pressed: bool, modifiers, out: &mut Vec<Input>| {
                        out.clear();
                        c.event(
                            rect,
                            (100, 100),
                            &modifier_event(key, pressed, modifiers),
                            out,
                        );
                    };
                let expected = |scan: (u8, bool), down| Input::Key {
                    code: scan.0,
                    extended: scan.1,
                    down,
                };
                if !reverse {
                    step(&mut c, left, true, group, &mut out);
                    assert!(out == [expected(left_scan, true)]);
                    step(&mut c, right, true, group, &mut out);
                    assert!(out == [expected(right_scan, true)]);
                    step(&mut c, left, false, group, &mut out);
                    assert!(out == [expected(left_scan, false)]);
                    step(&mut c, right, false, Modifiers::NONE, &mut out);
                    assert!(out == [expected(right_scan, false)]);
                } else {
                    step(&mut c, right, true, group, &mut out);
                    assert!(out == [expected(right_scan, true)]);
                    step(&mut c, left, true, group, &mut out);
                    assert!(out == [expected(left_scan, true)]);
                    step(&mut c, right, false, group, &mut out);
                    assert!(out == [expected(right_scan, false)]);
                    step(&mut c, left, false, Modifiers::NONE, &mut out);
                    assert!(out == [expected(left_scan, false)]);
                }
                assert!(c.keys.is_empty());
                assert!(c.modifier_tracked == [false; 3]);
            }
        }
        // Losing the window releases the right-hand code that was announced.
        let mut c = Capture {
            active: true,
            ..Default::default()
        };
        let mut out = Vec::new();
        c.event(
            rect,
            (100, 100),
            &modifier_event(Key::AltRight, true, Modifiers::ALT),
            &mut out,
        );
        assert!(
            out == [Input::Key {
                code: 0x38,
                extended: true,
                down: true
            }]
        );
        assert!(
            c.release()
                == [Input::Key {
                    code: 0x38,
                    extended: true,
                    down: false
                }]
        );
        assert!(c.release().is_empty());
    }

    #[test]
    fn all_three_buttons_are_independent_then_pointer_gone_releases_the_rest() {
        let rect = Rect::from_min_size(Pos2::ZERO, Vec2::new(100., 100.));
        let mut c = Capture {
            active: true,
            ..Default::default()
        };
        let mut out = Vec::new();
        let button = |pos, button, pressed| Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        };
        for (pos, which, expected) in [
            (Pos2::new(10., 10.), PointerButton::Primary, Button::Left),
            (Pos2::new(20., 20.), PointerButton::Secondary, Button::Right),
            (Pos2::new(30., 30.), PointerButton::Middle, Button::Middle),
        ] {
            out.clear();
            c.event(rect, (100, 100), &button(pos, which, true), &mut out);
            assert!(
                out == [Input::Button {
                    which: expected,
                    down: true,
                    x: pos.x as u16,
                    y: pos.y as u16
                }]
            );
        }
        assert_eq!(c.buttons, [true; 3]);
        out.clear();
        c.event(
            rect,
            (100, 100),
            &button(Pos2::new(40., 40.), PointerButton::Primary, false),
            &mut out,
        );
        assert!(
            out == [Input::Button {
                which: Button::Left,
                down: false,
                x: 40,
                y: 40
            }]
        );
        out.clear();
        c.event(rect, (100, 100), &Event::PointerGone, &mut out);
        assert!(
            out == [
                Input::Button {
                    which: Button::Right,
                    down: false,
                    x: 40,
                    y: 40
                },
                Input::Button {
                    which: Button::Middle,
                    down: false,
                    x: 40,
                    y: 40
                }
            ]
        );
        assert_eq!(c.buttons, [false; 3]);
        out.clear();
        c.event(rect, (100, 100), &Event::PointerGone, &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn middle_button_drags_clamp_at_both_image_edges_and_release_once() {
        let rect = Rect::from_min_size(Pos2::new(10., 10.), Vec2::splat(100.));
        let size = (100, 100);
        let mut c = Capture {
            active: true,
            ..Default::default()
        };
        let mut out = Vec::new();
        let press = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Middle,
            pressed,
            modifiers: Modifiers::NONE,
        };
        c.event(rect, size, &press(rect.center(), true), &mut out);
        assert!(
            out == [Input::Button {
                which: Button::Middle,
                down: true,
                x: 50,
                y: 50
            }]
        );
        out.clear();
        for (pos, expected) in [
            (Pos2::new(-50., 50.), (0, 40)),
            (Pos2::new(500., -50.), (99, 0)),
            (Pos2::new(500., 500.), (99, 99)),
        ] {
            c.event(rect, size, &Event::PointerMoved(pos), &mut out);
            assert!(
                out == [Input::Move {
                    x: expected.0,
                    y: expected.1
                }]
            );
            out.clear();
        }
        c.event(rect, size, &press(Pos2::new(500., 500.), false), &mut out);
        assert!(
            out == [Input::Button {
                which: Button::Middle,
                down: false,
                x: 99,
                y: 99
            }]
        );
        out.clear();
        c.event(rect, size, &Event::PointerGone, &mut out);
        assert!(out.is_empty() && c.buttons == [false; 3]);
    }

    #[test]
    fn dpi_change_does_not_retarget_a_drag_or_pending_click() {
        let ctx = egui::Context::default();
        let screen = Screen::default();
        screen.replace_layout(Layout::single(400, 300)).unwrap();
        assert!(screen.update(400, 300, &[7, 8, 9, 255].repeat(400 * 300)));
        let mut view = Desktop {
            shrink_only: true,
            ..Default::default()
        };
        view.attach_queued(screen);
        let mut draw = |scale, events| {
            let mut raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800., 600.))),
                events,
                ..Default::default()
            };
            raw.viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(scale);
            let mut sent = Vec::new();
            let _ = ctx.run_ui(raw, |ui| {
                assert_eq!(ui.ctx().pixels_per_point(), scale);
                for input in view.show(ui, 1, Language::En, true).inputs {
                    match input {
                        Input::Button {
                            which: Button::Left,
                            down,
                            x,
                            y,
                        } => sent.push((down, x, y)),
                        _ => panic!("unexpected input during DPI change"),
                    }
                }
            });
            sent
        };
        // Same texture, same point in the window, different pixel under it.
        let button = |pressed| Event::PointerButton {
            pos: Pos2::new(480.25, 340.25),
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        let click = || vec![button(true), button(false)];
        assert!(draw(1., vec![]).is_empty());
        assert_eq!(draw(1., vec![button(true)]), [(true, 280, 190)]);
        assert_eq!(draw(1.5, vec![button(false)]), [(false, 280, 190)]);
        assert_eq!(draw(1.5, click()), [(true, 320, 210), (false, 320, 210)]);
        assert!(draw(1., click()).is_empty());
        assert_eq!(draw(1., click()), [(true, 280, 190), (false, 280, 190)]);
    }

    #[test]
    fn scaled_letterbox_pixels_follow_the_displayed_rect_at_any_dpi() {
        let bounds = Rect::from_min_max(Pos2::ZERO, Pos2::new(1024.0, 900.0));
        let size = (2048, 1536);
        let image = fit(bounds, size, None);
        let at = |x, y| pixel(image, size, Pos2::new(x, y), false);
        assert_eq!(at(0.0, 65.0), None);
        assert_eq!(at(0.0, 66.0), Some((0, 0)));
        assert_eq!(at(511.75, 449.75), Some((1023, 767)));
        assert_eq!(at(512.0, 450.0), Some((1024, 768)));
        assert_eq!(at(1023.75, 833.75), Some((2047, 1535)));
        assert_eq!(at(512.0, 835.0), None);
        // Shrink-only presents one framebuffer pixel per physical pixel: at
        // 150 % the image in points is the framebuffer divided by 1.5.
        let large = Rect::from_min_size(Pos2::ZERO, Vec2::new(1600., 1200.));
        let small = (1024u16, 768u16);
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            let rect = fit(large, small, Some(scale.recip()));
            assert!((rect.width() - 1024.0 / scale).abs() < 0.01);
            assert!((rect.height() - 768.0 / scale).abs() < 0.01);
            // The whole framebuffer is reachable, corner to corner, even when
            // the rect in points has a fractional origin.
            assert_eq!(
                pixel(rect, small, rect.min + Vec2::splat(0.001), false),
                Some((0, 0))
            );
            assert_eq!(
                pixel(rect, small, rect.max - Vec2::splat(0.001), false),
                Some((1023, 767))
            );
            let center = pixel(rect, small, rect.center(), false).unwrap();
            assert!(
                (511..=512).contains(&center.0) && (383..=384).contains(&center.1),
                "center maps to {center:?} at scale {scale}"
            );
        }
    }

    #[test]
    fn a_new_session_starts_without_the_numbers_of_the_dead_one() {
        let mut view = Desktop::default();
        view.measure(Reading {
            fps: Some(30.0),
            latency_ms: Some(12),
            frames: 7,
        });
        view.attach(Screen::default());
        assert!(
            view.reading.is_none(),
            "measured numbers belonged to the session that died"
        );
    }
}

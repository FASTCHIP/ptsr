//! Opt-in privacy lock for this running GUI only. Not a vault or a login.
use super::*;
use crate::forms::{DialogAction, warning};
use ring::{
    pbkdf2,
    rand::{SecureRandom, SystemRandom},
};
use std::{num::NonZeroU32, time::SystemTime};
use zeroize::Zeroizing;

const ROUNDS: NonZeroU32 = NonZeroU32::new(600_000).unwrap();

#[derive(Default)]
pub(crate) struct Setup {
    minutes: u8,
    password: Secret,
    repeat: Secret,
    failed: bool,
}

impl Setup {
    pub(crate) fn expire(&mut self, ctx: &egui::Context) {
        if self.password.expire_idle(ctx, Some(1)) || self.repeat.expire_idle(ctx, Some(1)) {
            self.password = Secret::default();
            self.repeat = Secret::default();
        }
    }
}

pub(super) struct Timer {
    pub(super) minutes: u8,
    salt: [u8; 16],
    verifier: Zeroizing<[u8; 32]>,
    last: f64,
    wall: SystemTime,
    locked_at: Option<u64>,
    resume_after: Option<u64>,
    entry: Secret,
    retry_after: Option<f64>,
    unlock_failed: bool,
}

impl Timer {
    #[cfg(test)]
    pub(super) fn one_minute_for_test() -> Self {
        let mut setup = Setup {
            minutes: 1,
            ..Default::default()
        };
        Self::arm(&mut setup, 0.).unwrap()
    }

    fn arm(form: &mut Setup, now: f64) -> Result<Self, ring::error::Unspecified> {
        let mut salt = [0; 16];
        SystemRandom::new().fill(&mut salt)?;
        let mut verifier = Zeroizing::new([0; 32]);
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            ROUNDS,
            &salt,
            form.password.take().expose().as_bytes(),
            verifier.as_mut(),
        );
        Ok(Self {
            minutes: form.minutes,
            salt,
            verifier,
            last: now,
            wall: SystemTime::now(),
            locked_at: None,
            resume_after: None,
            entry: Secret::default(),
            retry_after: None,
            unlock_failed: false,
        })
    }

    fn touch(&mut self, now: f64) {
        self.last = now;
        self.wall = SystemTime::now();
    }

    fn verify(&mut self, input: ptsr_model::SecretText, now: f64) -> bool {
        if self.retry_after.is_some_and(|until| now < until) {
            return false;
        }
        if pbkdf2::verify(
            pbkdf2::PBKDF2_HMAC_SHA256,
            ROUNDS,
            &self.salt,
            input.expose().as_bytes(),
            self.verifier.as_ref(),
        )
        .is_err()
        {
            self.retry_after = Some(now + 3.0);
            return false;
        }
        self.retry_after = None;
        true
    }
}

fn activity(ui: &Ui) -> bool {
    use egui::Event as E;
    ui.input(|i| {
        i.focused
            && i.raw.events.iter().any(|e| {
                matches!(
                    e,
                    E::PointerMoved(_)
                        | E::PointerButton { .. }
                        | E::MouseWheel { .. }
                        | E::Key { repeat: false, .. }
                        | E::Text(_)
                        | E::Paste(_)
                        | E::Touch { .. }
                        | E::Ime(_)
                        | E::AccessKitActionRequest(_)
                )
            })
    })
}

// Native editor viewports have their own input stream. Do not retain events or text.
pub(crate) fn note_editor_input(ui: &Ui) {
    if activity(ui) {
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::new("editor-activity"), true));
    }
}

impl PtsrApp {
    pub(super) fn finish_editor_input(&mut self, ui: &Ui) {
        if ui
            .ctx()
            .data_mut(|d| d.remove_temp::<bool>(egui::Id::new("editor-activity")))
            .is_some()
            && let Some(timer) = &mut self.idle_lock
        {
            timer.touch(ui.input(|i| i.time));
        }
    }

    pub(super) fn lock_settings(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        form: &mut Setup,
    ) -> DialogAction {
        let t = |a, b| lang.text(a, b);
        let now = ui.input(|i| i.time);
        ui.heading(t("Блокировка окна", "Window lock"));
        ui.label(t(
            "Только до выхода из PTSR. Сеансы продолжат работать.",
            "Until PTSR exits. Sessions keep running.",
        ));
        if let Some(timer) = &mut self.idle_lock {
            ui.label(format!(
                "{} {} {}",
                t("После простоя:", "After idle:"),
                timer.minutes,
                t("мин", "min")
            ));
            ui.label(t(
                "Для отключения введите пароль окна",
                "Enter the window password to disable",
            ));
            form.password.ui(ui, lang, false);
            if form.failed {
                warning(ui, t("Неверный пароль", "Incorrect password"));
            }
            if ui
                .add_enabled(
                    !form.password.empty() && timer.retry_after.is_none_or(|end| now >= end),
                    Button::new(t("Отключить блокировку", "Disable lock")),
                )
                .clicked()
            {
                if timer.verify(form.password.take(), now) {
                    self.idle_lock = None;
                    return DialogAction::Close;
                }
                form.failed = true;
            }
        } else {
            if form.minutes == 0 {
                form.minutes = 5;
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(t("Простой:", "Idle:"));
                for minutes in [1, 5, 15] {
                    ui.selectable_value(
                        &mut form.minutes,
                        minutes,
                        format!("{minutes} {}", t("мин", "min")),
                    );
                }
            });
            ui.label(t(
                "Отдельный пароль окна (от 12 символов)",
                "Separate window password (12+ characters)",
            ));
            form.password.ui(ui, lang, false);
            ui.label(t("Повторите пароль", "Repeat password"));
            form.repeat.ui(ui, lang, false);
            let valid = form.password.transfer_ready(Some(&form.repeat));
            if form.failed {
                warning(
                    ui,
                    t("Не удалось включить блокировку", "Could not enable lock"),
                );
            }
            if ui
                .add_enabled(valid, Button::new(t("Включить блокировку", "Enable lock")))
                .clicked()
            {
                match Timer::arm(form, now) {
                    Ok(timer) => {
                        self.idle_lock = Some(timer);
                        return DialogAction::Close;
                    }
                    Err(_) => form.failed = true,
                }
            }
        }
        DialogAction::Stay
    }

    /// Check the deadline before accepting input, even on the first frame after sleep.
    /// Nothing behind this screen (including immediate editor viewports) is rendered.
    pub(super) fn lock_screen(&mut self, ui: &mut Ui, lang: Language) -> bool {
        let Some(timer) = &mut self.idle_lock else {
            return false;
        };
        let now = ui.input(|i| i.time);
        let frame = ui.ctx().cumulative_frame_nr();
        let timeout = Duration::from_secs(u64::from(timer.minutes) * 60);
        if timer.resume_after == Some(frame) {
            return true;
        }
        timer.resume_after = None;
        if timer.locked_at.is_none() {
            if now >= timer.last
                && now < timer.last + timeout.as_secs_f64()
                && timer.wall.elapsed().is_ok_and(|elapsed| elapsed < timeout)
            {
                if activity(ui) {
                    timer.touch(now);
                }
                return false;
            }
            timer.locked_at = Some(frame);
            // Consent must not cross a lock boundary. Leave pending reads,
            // submitted saves and delivery failures intact.
            match &mut self.dialog {
                Some(
                    Dialog::WindowLock(_)
                    | Dialog::LocalResources(_)
                    | Dialog::WindowsCard(_)
                    | Dialog::Peripheral { .. }
                    | Dialog::PrintOnce(_)
                    | Dialog::SavePrint { .. }
                    | Dialog::ChoosePrinter { .. }
                    | Dialog::ReaderOnce(_)
                    | Dialog::AudioOnce { .. }
                    | Dialog::DuplexOnce(_)
                    | Dialog::ToneOnce(_)
                    | Dialog::SoundOnce(_),
                ) => self.dialog = None,
                Some(Dialog::Security(form)) => {
                    if matches!(form.stop, crate::forms::LiveStop::Confirm { .. }) {
                        form.stop = crate::forms::LiveStop::Idle;
                    }
                    form.backup_path.clear();
                    form.show_backup = false;
                    form.refresh_held = false;
                }
                _ => {}
            }
            if let crate::state::SecurityState::Ready { confirming, .. } = &mut self.ws.security {
                *confirming = None;
            }
            for tab in &self.ws.tabs {
                if let crate::state::Content::Desktop(view) = &tab.content {
                    if let Some(input) = &view.input_audio {
                        input.stop();
                    }
                    if let Some(output) = &view.output_audio {
                        output.stop();
                    }
                    if let Some(card) = &view.card {
                        card.stop();
                    }
                    if let Some(device) = &view.device {
                        device.finish();
                    }
                }
            }
            if self.ws.peripheral_offers.usb_discovery().is_some() {
                self.ws.send(Command::SetUsbDiscovery { enabled: false });
            }
            self.challenge_secret = Secret::default();
            self.shown_interactive = None;
            self.pending_click = None;
            self.sidebar_drag = None;
            ui.ctx().stop_dragging();
            egui::DragAndDrop::clear_payload(ui.ctx());
            if let Some(id) = self.ws.active {
                self.ws.release_rdp(id);
            }
        }
        let first = timer.locked_at == Some(frame);
        if first {
            ui.input_mut(|i| i.events.clear());
        }
        let t = |a, b| lang.text(a, b);
        // The lock returns before the workspace paints its panels.
        ui.painter()
            .rect_filled(ui.max_rect(), 0.0, ui.visuals().panel_fill);
        ui.push_id("private-window-lock", |ui| {
            ui.vertical_centered(|ui| {
                ui.heading(t("PTSR заблокирован", "PTSR locked"));
                ui.label(t("Пароль окна", "Window password"));
                timer.entry.expire_idle(ui.ctx(), Some(1));
                timer.entry.focus_ui(ui, lang, false, first);
                if timer.unlock_failed {
                    warning(ui, t("Неверный пароль", "Incorrect password"));
                }
                let ready = !first
                    && !timer.entry.empty()
                    && timer.retry_after.is_none_or(|end| now >= end);
                if ui
                    .add_enabled(ready, Button::new(t("Разблокировать", "Unlock")))
                    .clicked()
                {
                    let attempt = timer.entry.take();
                    timer.entry = Secret::default();
                    timer.unlock_failed = !timer.verify(attempt, now);
                    if !timer.unlock_failed {
                        timer.touch(now);
                        timer.locked_at = None;
                        timer.resume_after = Some(frame);
                        ui.ctx().request_repaint();
                    }
                }
            });
        });
        true
    }
}

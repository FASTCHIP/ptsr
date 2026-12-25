//! The regular executable offers local reader diagnostics only.
//! Keep the old host simulation private to its historical contract tests.
use ptsr_desktop::{ProviderPanel, ProviderTarget as Target, egui};
use ptsr_model::{Language, Protocol};
pub(crate) mod readers;
#[cfg(test)]
mod tests;
#[cfg(test)]
use contract::*;
#[cfg(test)]
use std::sync::mpsc::Receiver;

#[cfg(test)]
mod contract {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, SyncSender, TryRecvError},
    };

    /// One immutable, provider-owned choice. The issuer must change the revision
    /// whenever its binding changes, even when the display name stays the same.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct Offer {
        pub revision: u64,
        pub label: String,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct Request {
        pub target: Target,
        pub offer: Offer,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum Outcome {
        Completed,
        Refused,
        Cancelled,
    }

    /// Single-use return path. Each confirmation creates a new channel, including
    /// a repeat for the very same object. Dropping the view revokes delivery.
    pub struct Completion {
        expected: Request,
        cancelled: Arc<AtomicBool>,
        tx: SyncSender<Outcome>,
    }

    impl Completion {
        pub fn cancelled(&self) -> bool {
            self.cancelled.load(Ordering::Acquire)
        }

        /// True means accepted for delivery, not that the operation succeeded.
        pub fn finish(self, addressed_to: &Request, outcome: Outcome) -> bool {
            !self.cancelled() && addressed_to == &self.expected && self.tx.try_send(outcome).is_ok()
        }
    }

    /// Trusted host boundary. `offer` only reads an already published capability;
    /// it must never prompt, initiate I/O, or confer consent. Implementations must
    /// validate the live target and revision again before acting, honor cancellation
    /// and report completion only after the remote operation itself completes.
    pub trait Provider {
        fn offer(&self, target: &Target) -> Option<Offer>;
        fn certificate_login(&mut self, request: Request, reply: Completion);
        fn session_document(&mut self, request: Request, reply: Completion);
    }

    struct Pending {
        cancelled: Arc<AtomicBool>,
        rx: Receiver<Outcome>,
    }
    impl Drop for Pending {
        fn drop(&mut self) {
            self.cancelled.store(true, Ordering::Release);
        }
    }

    enum Phase {
        Choose,
        Confirm,
        Waiting(Pending),
        Withdrawn,
        Result(Outcome),
    }

    /// One view owner at a time. A missing broker is deliberately unavailable:
    /// WinRT local user verification is not remote certificate login, and a local
    /// CMS operation cannot identify or update a document inside a session.
    #[derive(Default)]
    pub struct Client {
        provider: Option<Box<dyn Provider>>,
        active: Option<(Request, Phase)>,
        epoch: u64,
        drawn: bool,
    }

    impl Client {
        // Widget identities must not restart at one when the host replaces its
        // client in the same egui context, even for an identical offer and target.
        fn renew_widgets(&mut self) {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            self.epoch = NEXT.fetch_add(1, Ordering::Relaxed);
        }

        pub fn new(provider: impl Provider + 'static) -> Self {
            Self {
                provider: Some(Box::new(provider)),
                ..Self::default()
            }
        }

        fn current(&self, target: Target) -> Option<Request> {
            if let Target::Profile { id, protocol, .. } = &target
                && (id.trim().is_empty() || *protocol == Protocol::Telnet)
            {
                return None;
            }
            let offer = self.provider.as_ref()?.offer(&target)?;
            if offer.label.trim().is_empty()
                || offer.label.len() > 256
                || offer.label.chars().any(char::is_control)
            {
                return None;
            }
            Some(Request { target, offer })
        }

        fn dispatch(&mut self, request: &Request) -> Phase {
            if self.current(request.target.clone()).as_ref() != Some(request) {
                return Phase::Result(Outcome::Refused);
            }
            let Some(provider) = &mut self.provider else {
                return Phase::Result(Outcome::Refused);
            };
            let (tx, rx) = mpsc::sync_channel(1);
            let cancelled = Arc::new(AtomicBool::new(false));
            let reply = Completion {
                expected: request.clone(),
                cancelled: cancelled.clone(),
                tx,
            };
            match request.target {
                Target::Profile { .. } => provider.certificate_login(request.clone(), reply),
                Target::Session { .. } => provider.session_document(request.clone(), reply),
            }
            Phase::Waiting(Pending { cancelled, rx })
        }
    }

    impl ProviderPanel for Client {
        fn end_pass(&mut self) {
            if !std::mem::take(&mut self.drawn) {
                self.active = None;
            }
        }

        fn show(&mut self, ui: &mut egui::Ui, lang: Language, target: Target) -> bool {
            let Some(request) = self.current(target) else {
                self.active = None;
                return false;
            };
            self.drawn = true;
            let mut phase = match self.active.take() {
                Some((old, phase)) if old == request => phase,
                _ => {
                    self.renew_widgets();
                    Phase::Choose
                }
            };
            let t = |a, b| lang.text(a, b);
            let (title, choose, confirm, done) = match request.target {
                Target::Profile { .. } => (
                    t("Вход по сертификату", "Certificate login"),
                    t("Выбрать способ входа", "Choose login method"),
                    t(
                        "Подтвердить вход по сертификату",
                        "Confirm certificate login",
                    ),
                    t("Поставщик подтвердил вход", "Provider confirmed login"),
                ),
                Target::Session { .. } => (
                    t("Подписать документ", "Sign document"),
                    t("Выбрать документ сеанса", "Choose session document"),
                    t("Подтвердить подпись документа", "Confirm document signing"),
                    t(
                        "Поставщик подтвердил подпись документа",
                        "Provider confirmed document signing",
                    ),
                ),
            };
            ui.separator();
            let before = std::mem::discriminant(&phase);
            let key = ("provider-action", self.epoch, before);
            ui.push_id(key, |ui| {
                ui.strong(title);
                ui.add(egui::Label::new(&request.offer.label).wrap());
                let cancel = t("Отменить запрос", "Cancel request");
                match &phase {
                    Phase::Choose => {
                        if ui.button(choose).clicked() {
                            self.renew_widgets();
                            phase = Phase::Confirm;
                        }
                    }
                    Phase::Confirm => {
                        let consent = ui.button(confirm).clicked();
                        if ui.button(cancel).clicked() {
                            self.renew_widgets();
                            phase = Phase::Choose;
                        } else if consent {
                            phase = self.dispatch(&request);
                        }
                    }
                    Phase::Waiting(pending) => {
                        ui.label(t("Ожидание ответа поставщика", "Waiting for provider"));
                        if ui.button(cancel).clicked() {
                            // Revoking delivery is not proof of remote cancellation.
                            phase = Phase::Withdrawn;
                        } else {
                            match pending.rx.try_recv() {
                                Ok(result) => phase = Phase::Result(result),
                                Err(TryRecvError::Disconnected) => {
                                    phase = Phase::Result(Outcome::Refused)
                                }
                                Err(TryRecvError::Empty) => {}
                            }
                        }
                    }
                    Phase::Withdrawn | Phase::Result(_) => {
                        ui.label(match phase {
                            Phase::Result(Outcome::Completed) => done,
                            Phase::Result(Outcome::Cancelled) => {
                                t("Отменено поставщиком", "Cancelled by provider")
                            }
                            Phase::Withdrawn => t(
                                "Ожидание отменено. Результат операции неизвестен.",
                                "Stopped waiting. Operation outcome unknown.",
                            ),
                            _ => t("Нет подтверждения поставщика", "No provider confirmation"),
                        });
                        if ui
                            .button(t("Закрыть результат", "Dismiss result"))
                            .clicked()
                        {
                            self.renew_widgets();
                            phase = Phase::Choose;
                        }
                    }
                }
            });
            if before != std::mem::discriminant(&phase) {
                ui.ctx().request_repaint();
            }
            self.active = Some((request, phase));
            true
        }
    }
}

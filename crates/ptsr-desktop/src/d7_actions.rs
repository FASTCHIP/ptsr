//! Host capabilities and the read-only fallback when no offer is available.
use eframe::egui::{Button, Id, Label, RichText, Ui};
use ptsr_model::{Language, PaneId, Protocol};
use std::sync::atomic::{AtomicU64, Ordering};

/// No credential or document data crosses the presentation boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderTarget {
    Profile {
        id: String,
        protocol: Protocol,
        revision: u64,
        form: u64,
    },
    Session {
        pane: PaneId,
        generation: u64,
    },
}

/// Host-supplied nonblocking controls. False keeps the explicit unavailable UI.
pub trait ProviderPanel {
    /// A callback is only present in a host with both native Windows adapters.
    fn card_catalog(&self) -> Option<fn() -> Option<Vec<ptsr_model::rdp::card::Slot>>> {
        None
    }
    /// A native RDP panel must never receive local, Telnet or SSH sessions.
    fn rdp_only(&self) -> bool {
        false
    }
    fn show(&mut self, ui: &mut Ui, lang: Language, target: ProviderTarget) -> bool;
    fn end_pass(&mut self);
}

pub(crate) struct ProfilePanel<'a> {
    pub panel: &'a mut dyn ProviderPanel,
    pub selected: Option<&'a ptsr_model::ProfileMeta>,
    pub revision: u64,
}

/// A fresh widget namespace even when two drafts have identical contents.
/// Clearing the review alone cannot invalidate queued accessibility events.
pub(crate) struct ProfileReview(u64);

impl Default for ProfileReview {
    fn default() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

impl ProfileReview {
    pub(crate) fn show(
        &self,
        ui: &mut Ui,
        lang: Language,
        opening: bool,
        provider: Option<&mut ProfilePanel<'_>>,
    ) {
        ui.push_id(("d7-profile-review", self.0), |ui| {
            if let Some(host) = provider
                && let Some(selected) = host.selected
                && ui.is_enabled()
                && host.panel.show(
                    ui,
                    lang,
                    ProviderTarget::Profile {
                        id: selected.id.clone(),
                        protocol: selected.protocol,
                        revision: host.revision,
                        form: self.0,
                    },
                )
            {
                return;
            }
            Action::CertificateLogin.show(ui, lang, opening);
        });
    }
}

#[derive(Clone, Copy)]
enum Review {
    Opening,
    Visible,
    Closing,
}

#[derive(Clone, Copy, Debug, Hash)]
pub(crate) enum Action {
    CertificateLogin,
    SignDocument,
}

impl Action {
    pub(crate) fn show(self, ui: &mut Ui, lang: Language, opening: bool) {
        let t = |a, b| lang.text(a, b);
        let (title, reason, details, scope, confirm, cancel) = match self {
            Self::CertificateLogin => (
                t("Вход по сертификату", "Certificate login"),
                t(
                    "Недоступно: вход по сертификату не выполняется из этой формы.",
                    "Unavailable: Certificate login is unavailable in this form.",
                ),
                t("Об условиях входа", "About certificate login"),
                t(
                    "Вход требует отдельного согласия. Сохранение профиля его не даёт. Отмените просмотр, чтобы вернуться к настройкам профиля без подключения.",
                    "Login requires separate consent. Saving the profile does not grant it. Cancel this review to return to profile settings without connecting.",
                ),
                t(
                    "Подтвердить вход по сертификату",
                    "Confirm certificate login",
                ),
                t("Отмена просмотра входа", "Cancel login review"),
            ),
            Self::SignDocument => (
                t("Подписать документ", "Sign document"),
                t(
                    "Недоступно: в PTSR нет функции подписи документов ЭЦП.",
                    "Unavailable: PTSR does not support digital document signing.",
                ),
                t("Об условиях подписи", "About digital signing"),
                t(
                    "Вход не заменяет согласия на подпись каждого документа. Документ не выбран. Отмените просмотр, чтобы вернуться к сведениям о сеансе без отключения.",
                    "Login does not authorize signing. Each document requires consent. No document selected. Cancel this review to return to session details without disconnecting.",
                ),
                t("Подтвердить подпись документа", "Confirm document signing"),
                t("Отмена просмотра подписи", "Cancel signing review"),
            ),
        };
        ui.separator();
        ui.push_id(("d7-action", self), |ui| {
            ui.add(Label::new(RichText::new(title).strong()).wrap());
            ui.add(Label::new(reason).wrap());
            // Store only the visible explanation, never consent. A different pane,
            // another form or a gap in rendering must not resume a review.
            let key = Id::new(("d7-visible-explanation", self));
            let frame = ui.ctx().cumulative_frame_nr();
            let owner = ui.id();
            let state = ui
                .data(|data| data.get_temp::<(Id, u64, Review)>(key))
                .filter(|&(id, seen, _)| !opening && id == owner && frame.saturating_sub(seen) <= 1)
                .map(|(_, _, review)| review);
            let expanded = matches!(state, Some(Review::Opening | Review::Visible));
            if expanded {
                ui.add(Label::new(scope).wrap());
                ui.add_enabled(false, Button::new(confirm).wrap());
            }
            let toggle = ui.add(Button::new(if expanded { cancel } else { details }).wrap());
            if matches!(state, Some(Review::Opening | Review::Closing)) {
                toggle.request_focus();
                toggle.scroll_to_me(None);
            }
            let next = match (expanded, toggle.clicked()) {
                (true, true) => Some(Review::Closing),
                (true, false) => Some(Review::Visible),
                (false, true) => Some(Review::Opening),
                (false, false) => None,
            };
            ui.data_mut(|data| {
                if let Some(review) = next {
                    data.insert_temp(key, (owner, frame, review));
                } else {
                    data.remove::<(Id, u64, Review)>(key);
                }
            });
        });
    }
}

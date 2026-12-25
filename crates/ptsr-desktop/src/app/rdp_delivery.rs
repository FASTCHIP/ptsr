//! Explicit, one-shot in-memory exchange for an embedded PTSR desktop.
//! No clipboard, filesystem or transport. An offer is not authority to receive:
//! only the selected pane's confirmation button can arm the exact offer.
use super::PtsrApp;
use crate::{rdp_view::Desktop, state::Content};
use eframe::egui::{Button, Ui};
use ptsr_model::{
    Language, PaneId, Stage,
    rdp::{DriveAccess, clipboard},
};
use std::sync::{Arc, Mutex};

pub mod file_clip;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    ToSession,
    FromSession,
}

/// File and resource names are opaque labels, never paths. Resource means
/// a sample from the declared P: folder, not a grant to browse a directory.
#[derive(PartialEq, Eq)]
pub enum Sample {
    Text(String),
    File { name: String, bytes: Vec<u8> },
    Resource { name: String, bytes: Vec<u8> },
}

impl Sample {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Text(text) => text.as_bytes(),
            Self::File { bytes, .. } | Self::Resource { bytes, .. } => bytes,
        }
    }

    fn valid(&self) -> bool {
        match self {
            Self::Text(text) => {
                text.len() <= clipboard::MAX_TEXT_BYTES
                    && !text.contains('\0')
                    && clipboard::text_to_utf16le(text, clipboard::MAX_TEXT_BYTES).is_ok()
            }
            Self::File { name, bytes } | Self::Resource { name, bytes } => {
                !bytes.is_empty()
                    && bytes.len() <= 4 * 1024 * 1024
                    && !name.is_empty()
                    && name.len() <= 96
                    && !name.starts_with('.')
                    && name.trim() == name
                    && name
                        .chars()
                        .all(|c| c.is_alphanumeric() || "_- .".contains(c))
            }
        }
    }

    fn action(&self, direction: Direction, lang: Language) -> &'static str {
        use Direction::*;
        match (self, direction) {
            (Self::Text(_), ToSession) => lang.text("Отправить текст", "Send text"),
            (Self::Text(_), FromSession) => lang.text("Принять текст", "Receive text"),
            (Self::File { .. }, ToSession) => lang.text("Отправить файл", "Send file"),
            (Self::File { .. }, FromSession) => lang.text("Принять файл", "Receive file"),
            (Self::Resource { .. }, ToSession) => lang.text("Отправить из P:", "Send from P:"),
            (Self::Resource { .. }, FromSession) => lang.text("Принять в P:", "Receive into P:"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub accepted: usize,
    pub total: usize,
}

/// One isolated destination. Reusing the same pane or direction cannot
/// resurrect a previous inbox. Only a complete item is observable.
pub struct Inbox {
    pane: PaneId,
    id: Arc<u64>,
    received: Option<Sample>,
}

pub(crate) struct Delivery {
    // Exactly two owners: the pane and its non-cloneable receiver.
    id: Arc<u64>,
    direction: Direction,
    sample: Sample,
    confirmed: bool,
    // Receiver staging is owned by the pane so cancellation drops it at once.
    staged: Vec<u8>,
    receipt: Receipt,
}

impl PtsrApp {
    fn delivery_view(&mut self, pane: PaneId) -> Option<&mut Desktop> {
        // Never overtake a queued revocation, including a full polling batch.
        if !self.ws.poll()
            || self.ws.offline
            || self.ws.active != Some(pane)
            || self.dialog.is_some()
            || self.ws.exchange.opened()
            || !self.ws.challenges.is_empty()
            || self.ws.editors.iter().any(|ed| !ed.hidden)
        {
            return None;
        }
        let tab = self.ws.tab_mut(pane)?;
        match &mut tab.content {
            Content::Desktop(view) if tab.stage == Stage::Connected && !view.no_drive_or_text => {
                Some(view)
            }
            _ => None,
        }
    }

    /// Present this immutable item for a separate, explicit decision in the tab.
    /// Nothing is read from the host and nothing is automatically delivered.
    pub fn offer_rdp_sample(
        &mut self,
        pane: PaneId,
        direction: Direction,
        sample: Sample,
    ) -> Option<Inbox> {
        // Distinct even across two windows with equal pane IDs. Never wrap
        // a widget ID onto a pending click from a different proposal.
        static NEXT: Mutex<u64> = Mutex::new(0);
        let view = self.delivery_view(pane)?;
        view.discard_abandoned_delivery();
        if view.delivery.is_some() || !sample.valid() || !view.permits(&sample, direction) {
            return None;
        }
        let id = {
            let mut last = NEXT.lock().ok()?;
            *last = last.checked_add(1)?;
            Arc::new(*last)
        };
        let total = sample.bytes().len();
        view.delivery = Some(Delivery {
            id: Arc::clone(&id),
            direction,
            sample,
            confirmed: false,
            staged: Vec::new(),
            receipt: Receipt { accepted: 0, total },
        });
        Some(Inbox {
            pane,
            id,
            received: None,
        })
    }
}

impl Inbox {
    /// Matches the one-shot receiver number shown in the confirmation panel.
    pub fn receiver_id(&self) -> u64 {
        *self.id
    }

    /// False after cancellation, revocation or dismissal. A result already
    /// delivered remains available via `take` independently of the pane.
    pub fn is_attached(&self) -> bool {
        Arc::strong_count(&self.id) == 2
    }

    fn confirmed<'a>(&self, app: &'a mut PtsrApp) -> Option<&'a mut Delivery> {
        if !self.is_attached() {
            return None;
        }
        let view = app.delivery_view(self.pane)?;
        let pending = view.delivery.as_ref()?;
        if pending.id != self.id
            || !pending.confirmed
            || !view.permits(&pending.sample, pending.direction)
        {
            return None;
        }
        view.delivery.as_mut()
    }

    /// Observe the pane's explicit decision without accepting any bytes.
    /// None while awaiting consent, blocked or revoked. This snapshot is not
    /// a grant: receive checks the live pane again, including queued events.
    pub fn confirmed_progress(&self, app: &mut PtsrApp) -> Option<Receipt> {
        Some(self.confirmed(app)?.receipt)
    }

    /// Accept at most `capacity` bytes at the expected offset. A stale,
    /// duplicate or out-of-order request never advances the receipt.
    pub fn receive(
        &mut self,
        app: &mut PtsrApp,
        offset: usize,
        capacity: usize,
    ) -> Option<Receipt> {
        let item = self.confirmed(app)?;
        if item.receipt.accepted != offset || offset >= item.receipt.total || capacity == 0 {
            return None;
        }
        let source = item.sample.bytes();
        let total = item.receipt.total;
        let end = offset.saturating_add(capacity).min(total);
        item.staged.extend_from_slice(&source[offset..end]);
        item.receipt.accepted = item.staged.len();
        if end == total {
            let bytes = std::mem::take(&mut item.staged);
            // Retain only the kind, label and final receipt in the pane.
            self.received = Some(match &mut item.sample {
                Sample::Text(source) => {
                    *source = String::new();
                    Sample::Text(String::from_utf8(bytes).ok()?)
                }
                Sample::File {
                    name,
                    bytes: source,
                } => {
                    *source = Vec::new();
                    Sample::File {
                        name: name.clone(),
                        bytes,
                    }
                }
                Sample::Resource {
                    name,
                    bytes: source,
                } => {
                    *source = Vec::new();
                    Sample::Resource {
                        name: name.clone(),
                        bytes,
                    }
                }
            });
        }
        Some(item.receipt)
    }

    pub fn take(&mut self) -> Option<Sample> {
        self.received.take()
    }

    pub fn cancel(&self, app: &mut PtsrApp) -> bool {
        if let Some(tab) = app.ws.tab_mut(self.pane)
            && let Content::Desktop(view) = &mut tab.content
            && view.delivery.as_ref().is_some_and(|item| {
                item.id == self.id && item.receipt.accepted < item.receipt.total
            })
        {
            view.delivery = None;
            return true;
        }
        false
    }
}

impl Desktop {
    fn permits(&self, sample: &Sample, direction: Direction) -> bool {
        let outgoing = direction == Direction::ToSession;
        match sample {
            Sample::Text(_) => {
                !self.text_stop_requested
                    && self.text_access().is_some_and(|(policy, ready)| {
                        ready
                            && if outgoing {
                                policy.to_remote
                            } else {
                                policy.to_local
                            }
                    })
            }
            _ if self.drive_stop_requested => false,
            Sample::File { .. } => match self.drive_access() {
                Some(DriveAccess::SingleFile) => outgoing,
                Some(DriveAccess::WritableFolder) => true,
                _ => false,
            },
            Sample::Resource { .. } => match self.drive_access() {
                Some(DriveAccess::ReadOnlyFolder) => outgoing,
                Some(DriveAccess::WritableFolder) => true,
                _ => false,
            },
        }
    }

    pub(crate) fn cancel_delivery(&mut self, text: bool) {
        if self
            .delivery
            .as_ref()
            .is_some_and(|item| matches!(item.sample, Sample::Text(_)) == text)
        {
            self.delivery = None;
        }
    }

    fn discard_abandoned_delivery(&mut self) {
        if self.delivery.as_ref().is_some_and(|item| {
            item.receipt.accepted < item.receipt.total && Arc::strong_count(&item.id) == 1
        }) {
            self.delivery = None;
        }
    }

    pub(super) fn delivery_controls(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        pane: PaneId,
        enabled: bool,
    ) {
        self.discard_abandoned_delivery();
        let Some(item) = &mut self.delivery else {
            return;
        };
        let Receipt { accepted, total } = item.receipt;
        let done = accepted == total;
        let dismiss = ui
            .push_id(("rdp-delivery", *item.id), |ui| {
                ui.small(lang.text("Разово в памяти", "Once in memory"));
                let tab = lang.text("Вкладка", "Tab");
                let receiver = lang.text("получатель", "receiver");
                ui.label(format!("{tab} {pane} · {receiver} #{}", item.id));
                if let Sample::File { name, .. } | Sample::Resource { name, .. } = &item.sample {
                    ui.label(name);
                }
                let action = item.sample.action(item.direction, lang);
                if item.confirmed {
                    ui.label(action);
                } else if ui.add_enabled(enabled, Button::new(action)).clicked() {
                    item.confirmed = true;
                }
                let label = lang.text("Подтверждено байт", "Bytes acknowledged");
                ui.small(format!("{label}: {accepted}/{total}"));
                let close = if done {
                    lang.text("Готово", "Done")
                } else {
                    lang.text("Отменить передачу", "Cancel transfer")
                };
                ui.add_enabled(enabled, Button::new(close)).clicked()
            })
            .inner;
        if dismiss {
            self.delivery = None;
        }
    }
}

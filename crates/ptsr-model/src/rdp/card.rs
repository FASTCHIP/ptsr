//! A card login never implies consent to expose a reader in the remote session.
//! No serialization, replay, or credential fields in this interface.
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU8, Ordering},
};
#[derive(PartialEq, Eq, Clone)]
pub struct Slot {
    name: String,
    generation: u32,
}
impl Slot {
    pub fn new(name: &str, generation: u32) -> Option<Self> {
        (!name.is_empty()
            && name.trim() == name
            && name.encode_utf16().count() <= 127
            && generation <= u16::MAX as u32
            && !name.chars().any(|c| {
                c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            }))
        .then(|| Self {
            name: name.to_owned(),
            generation,
        })
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn generation(&self) -> u32 {
        self.generation
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    Requested,
    Announced,
    Accepted,
    Removed,
    Denied,
    Closed,
}
struct Lease(AtomicU8, AtomicBool);
impl Lease {
    fn state(&self) -> State {
        match self.0.load(Ordering::Acquire) {
            0 => State::Requested,
            1 => State::Announced,
            2 => State::Accepted,
            3 => State::Removed,
            4 => State::Denied,
            _ => State::Closed,
        }
    }
    fn stop(&self, why: State) {
        let mut current = self.0.load(Ordering::Acquire);
        while current <= State::Accepted as u8 {
            match self.0.compare_exchange_weak(
                current,
                why as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(observed) => current = observed,
            }
        }
    }
}
/// Dropping the tab, including while its command is queued, revokes access.
pub struct Control {
    inner: Arc<Lease>,
    card_login: bool,
    redirect: bool,
}
pub struct Grant {
    inner: Arc<Lease>,
    card_login: bool,
    slot: Option<Slot>,
}
impl Control {
    pub fn state(&self) -> State {
        self.inner.state()
    }
    pub fn card_login(&self) -> bool {
        self.card_login
    }
    /// Only a live, accepted transaction may display this indicator.
    /// A successful PC/SC exchange says nothing about a specific signature.
    pub fn exchanged(&self) -> bool {
        self.state() == State::Accepted && self.inner.1.load(Ordering::Acquire)
    }
    pub fn redirect(&self) -> bool {
        self.redirect
    }
    pub fn stop(&self) {
        self.inner.stop(State::Closed);
    }
}
impl Drop for Control {
    fn drop(&mut self) {
        self.stop();
    }
}
impl Grant {
    pub fn once(card_login: bool, slot: Option<Slot>) -> Option<(Control, Self)> {
        if !card_login && slot.is_none() {
            return None;
        }
        let inner = Arc::new(Lease(
            AtomicU8::new(State::Requested as u8),
            AtomicBool::new(false),
        ));
        Some((
            Control {
                inner: inner.clone(),
                card_login,
                redirect: slot.is_some(),
            },
            Self {
                inner,
                card_login,
                slot,
            },
        ))
    }
    pub fn card_login(&self) -> bool {
        self.card_login
    }
    pub fn slot(&self) -> Option<&Slot> {
        self.slot.as_ref()
    }
    pub fn live(&self) -> bool {
        matches!(
            self.state(),
            State::Requested | State::Announced | State::Accepted
        )
    }
    pub fn state(&self) -> State {
        self.inner.state()
    }
    pub fn announce(&self) -> bool {
        self.slot.is_some()
            && self
                .inner
                .0
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
    }
    pub fn confirm(&self, accepted: bool) {
        let _ = self.inner.0.compare_exchange(
            1,
            if accepted { 2 } else { 4 },
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }
    pub fn mark_exchange(&self) {
        if self.state() == State::Accepted {
            self.inner.1.store(true, Ordering::Release);
        }
    }
    pub fn removed(&self) {
        self.inner.stop(State::Removed);
    }
    pub fn denied(&self) {
        self.inner.stop(State::Denied);
    }
}
impl Drop for Grant {
    fn drop(&mut self) {
        self.inner.stop(State::Closed);
    }
}

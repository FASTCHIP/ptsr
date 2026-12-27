//! A card login never implies consent to expose a reader in the remote session.
//! No serialization, replay, or credential fields in this interface.
use std::sync::{
    Arc, OnceLock,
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
/// Intent, not a negotiated mode. In particular, a certificate request is
/// neither permission for Restricted Admin nor permission to use the profile.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SignIn {
    Profile,
    RestrictedAdmin,
    OrdinaryCertificate,
}

/// Dropping the tab, including while its command is queued, revokes access.
pub struct Control {
    inner: Arc<Lease>,
    sign_in: SignIn,
    redirect: bool,
}
pub struct Grant {
    inner: Arc<Lease>,
    sign_in: SignIn,
    slot: Option<Slot>,
    login_target: OnceLock<Box<crate::ProfileMeta>>,
}
impl Control {
    pub fn state(&self) -> State {
        self.inner.state()
    }
    pub fn sign_in(&self) -> SignIn {
        self.sign_in
    }
    pub fn card_login(&self) -> bool {
        self.sign_in != SignIn::Profile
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
    /// Existing checkbox: true explicitly requests Restricted Admin, not
    /// generic certificate sign-in. False requires a separate reader choice.
    pub fn once(restricted_admin: bool, slot: Option<Slot>) -> Option<(Control, Self)> {
        let sign_in = match (restricted_admin, slot.is_some()) {
            (true, _) => SignIn::RestrictedAdmin,
            (false, true) => SignIn::Profile,
            (false, false) => return None,
        };
        Some(Self::new(sign_in, slot))
    }
    /// A one-shot request for admission, never an authorization to expose a
    /// reader. Do not encode this as None: that would select profile login.
    pub fn ordinary_certificate() -> (Control, Self) {
        Self::new(SignIn::OrdinaryCertificate, None)
    }
    fn new(sign_in: SignIn, slot: Option<Slot>) -> (Control, Self) {
        let inner = Arc::new(Lease(
            AtomicU8::new(State::Requested as u8),
            AtomicBool::new(false),
        ));
        (
            Control {
                inner: inner.clone(),
                sign_in,
                redirect: slot.is_some(),
            },
            Self {
                inner,
                sign_in,
                slot,
                login_target: OnceLock::new(),
            },
        )
    }
    pub fn sign_in(&self) -> SignIn {
        self.sign_in
    }
    /// Resource bundles must exclude both types of certificate request.
    /// Authentication policy must match `sign_in()` instead.
    pub fn card_login(&self) -> bool {
        self.sign_in != SignIn::Profile
    }
    /// Keep a one-shot login on the first admitted destination, including
    /// its security policy. This is not a substitute for checking TLS trust.
    pub fn bind_login(&self, target: &crate::ProfileMeta) -> bool {
        if !self.card_login() || self.state() != State::Requested {
            return false;
        }
        let bound = self.login_target.get_or_init(|| Box::new(target.clone()));
        if !bound.same_destination(target) {
            self.denied();
            return false;
        }
        self.state() == State::Requested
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn d7_ordinary_request_has_no_reader_and_cannot_be_revived() {
        for end in [State::Closed, State::Denied, State::Removed] {
            let (control, request) = Grant::ordinary_certificate();
            assert!(request.sign_in() == SignIn::OrdinaryCertificate);
            assert!(control.sign_in() == request.sign_in());
            assert!(control.state() == State::Requested);
            assert!(!control.redirect() && request.slot().is_none() && !request.announce());
            match end {
                State::Closed => control.stop(),
                State::Denied => request.denied(),
                State::Removed => request.removed(),
                _ => unreachable!(),
            }
            let (next, _fresh) = Grant::ordinary_certificate();
            request.confirm(true);
            request.mark_exchange();
            drop(request);
            assert!(control.state() == end && !control.exchanged());
            assert!(next.state() == State::Requested && !next.redirect());
        }
    }
}

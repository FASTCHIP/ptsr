//! A card login never implies consent to expose a reader in the remote session.
//! No serialization, replay, or credential fields in this interface.
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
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

/// A local certificate check is not a request for the MS-RDPESC channel.
/// Keep its insertion out of the reader API even while the check is pending.
enum Selection {
    None,
    Local { slot: Slot, deadline: Instant },
    Forward(Slot),
    System(Instant),
}

/// Direct Windows sign-in requires an explicit system Kerberos choice. A
/// loopback-only KDC policy cannot be widened, even for one attempt.
pub fn ordinary_target(p: &crate::ProfileMeta) -> bool {
    p.protocol == crate::Protocol::Rdp
        && !p.id.trim().is_empty()
        && p.port != 0
        && p.gateway.is_none()
        && p.rdp_options.rd_gateway.is_none()
        && p.rdp_options.nla == super::Nla::SystemKerberosOnly
        && super::Nla::SystemKerberosOnly.valid_for(&p.host, &p.username)
        && p.username.len() <= 256
        && !p.username.chars().any(|c| {
            matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

/// Only an unforced direct profile can be used by the OS client. Neither
/// strict Kerberos nor a previously selected NTLM mode may be reinterpreted.
pub fn windows_target(p: &crate::ProfileMeta) -> bool {
    p.rdp_options.nla==super::Nla::ConfirmNtlm && p.gateway.is_none()
        && p.rdp_options.rd_gateway.is_none() && p.protocol==crate::Protocol::Rdp
        && !p.id.trim().is_empty() && p.port!=0 && p.username.len()<=256
        && super::Nla::SystemKerberosOnly.valid_for(&p.host,&p.username)
        && !p.username.chars().any(|c| matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}
/// Non-serializable, non-cloneable permit for one interactive OS connection.
/// It is *not* usable as an IronRDP channel or a local certificate selection.
pub struct WindowsSession {
    lease: Arc<Lease>,
    deadline: Instant,
    host: String,
    port: u16,
    upn: String,
}
impl WindowsSession {
    pub fn live(&self) -> bool {
        self.lease.state() == State::Requested
    }
    pub fn ready(&self) -> bool {
        self.live() && Instant::now() < self.deadline
    }
    pub fn destination(&self) -> (&str, u16, &str) {
        (&self.host, self.port, &self.upn)
    }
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
    selection: Selection,
    login_target: OnceLock<Box<crate::ProfileMeta>>,
}

/// Single-use input to the local OS picker. The pane and the worker's Grant
/// can each revoke it. It cannot authorize transport or reader redirection.
pub struct CertificateCheck {
    inner: Arc<Lease>,
    local: Slot,
    deadline: Instant,
    host: String,
    port: u16,
    user: String,
}
impl CertificateCheck {
    pub fn live(&self) -> bool {
        self.inner.state() == State::Requested && Instant::now() < self.deadline
    }
    pub fn deadline(&self) -> Instant {
        self.deadline
    }
    pub fn insertion(&self) -> &Slot {
        &self.local
    }
    pub fn destination(&self) -> (&str, u16, &str) {
        (&self.host, self.port, &self.user)
    }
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
        Some(Self::new(
            sign_in,
            slot.map_or(Selection::None, Selection::Forward),
        ))
    }
    /// A one-shot request for admission, never an authorization to expose a
    /// reader. Do not encode this as None: that would select profile login.
    pub fn ordinary_certificate() -> (Control, Self) {
        Self::new(SignIn::OrdinaryCertificate, Selection::None)
    }
    /// Mint only after the user has confirmed this endpoint and local insertion.
    /// An unbound request cannot acquire a selection later in the worker.
    pub fn ordinary_local(target: &crate::ProfileMeta, local: Slot) -> Option<(Control, Self)> {
        if !ordinary_target(target) {
            return None;
        }
        // The worker must not restart the clock after a backlog in either queue.
        let pair = Self::new(
            SignIn::OrdinaryCertificate,
            Selection::Local {
                slot: local,
                deadline: Instant::now() + Duration::from_secs(90),
            },
        );
        pair.1.bind_login(target).then_some(pair)
    }
    /// The separate all-readers checkbox is mandatory, never inferred from
    /// choosing a login method or from a single-reader PC/SC grant.
    pub fn windows_session(
        target: &crate::ProfileMeta,
        explicit_mode: bool,
        all_readers: bool,
    ) -> Option<(Control, Self)> {
        if !explicit_mode || !all_readers || !windows_target(target) {
            return None;
        }
        let pair = Self::new(
            SignIn::OrdinaryCertificate,
            Selection::System(Instant::now() + Duration::from_secs(90)),
        );
        pair.1.bind_login(target).then_some(pair)
    }
    pub fn is_windows_session(&self) -> bool {
        matches!(self.selection, Selection::System(_))
    }
    pub fn take_windows(&mut self, target: &crate::ProfileMeta) -> Option<WindowsSession> {
        if !self.is_windows_session() {
            return None;
        }
        let Selection::System(deadline) = std::mem::replace(&mut self.selection, Selection::None)
        else {
            return None;
        };
        if !windows_target(target) || !self.bind_login(target) || Instant::now() >= deadline {
            self.denied();
            return None;
        }
        Some(WindowsSession {
            lease: self.inner.clone(),
            deadline,
            host: target.host.clone(),
            port: target.port,
            upn: target.username.clone(),
        })
    }
    pub fn take_check(&mut self, target: &crate::ProfileMeta) -> Option<CertificateCheck> {
        if !matches!(self.selection, Selection::Local { .. }) || !self.bind_login(target) {
            return None;
        }
        let Selection::Local { slot, deadline } =
            std::mem::replace(&mut self.selection, Selection::None)
        else {
            return None;
        };
        if Instant::now() >= deadline {
            self.denied();
            return None;
        }
        Some(CertificateCheck {
            inner: self.inner.clone(),
            local: slot,
            deadline,
            host: target.host.clone(),
            port: target.port,
            user: target.username.clone(),
        })
    }
    fn new(sign_in: SignIn, selection: Selection) -> (Control, Self) {
        let inner = Arc::new(Lease(
            AtomicU8::new(State::Requested as u8),
            AtomicBool::new(false),
        ));
        (
            Control {
                inner: inner.clone(),
                sign_in,
                redirect: matches!(selection, Selection::Forward(_) | Selection::System(_)),
            },
            Self {
                inner,
                sign_in,
                selection,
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
        match &self.selection {
            Selection::Forward(slot) => Some(slot),
            Selection::Local { .. } | Selection::None | Selection::System(_) => None,
        }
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
        self.slot().is_some()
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
    fn windows_ordinary_needs_two_choices_and_a_fresh_unforced_direct_target() {
        let mut p = direct();
        assert!(Grant::windows_session(&p, true, true).is_none());
        for mode in [
            super::super::Nla::Ntlm,
            super::super::Nla::KerberosOnly { kdc_port: 88 },
        ] {
            p.rdp_options.nla = mode;
            assert!(!windows_target(&p));
        }
        p.rdp_options.nla = super::super::Nla::ConfirmNtlm;
        for (one, two) in [(false, false), (true, false), (false, true)] {
            assert!(Grant::windows_session(&p, one, two).is_none());
        }
        let (control, mut g) = Grant::windows_session(&p, true, true).unwrap();
        assert!(
            control.redirect() && g.slot().is_none() && !g.announce() && g.take_check(&p).is_none()
        );
        let once = g.take_windows(&p).unwrap();
        assert!(once.ready());
        assert!(g.take_windows(&p).is_none());
        assert_eq!(
            once.destination(),
            (p.host.as_str(), p.port, p.username.as_str())
        );
        control.stop();
        assert!(!once.live());
        let (_control, mut g) = Grant::windows_session(&p, true, true).unwrap();
        let mut other = p.clone();
        other.port += 1;
        assert!(g.take_windows(&other).is_none() && g.take_windows(&p).is_none());
        let (_control, mut g) = Grant::windows_session(&p, true, true).unwrap();
        g.selection = Selection::System(Instant::now());
        assert!(g.take_windows(&p).is_none());
        p.host = "127.0.0.1".into();
        assert!(!windows_target(&p));
    }
    fn direct() -> crate::ProfileMeta {
        crate::ProfileMeta {
            id: "local-check".into(),
            protocol: crate::Protocol::Rdp,
            host: "desk.fixture.invalid".into(),
            port: 3389,
            username: "qa@fixture.invalid".into(),
            name: String::new(),
            folder: String::new(),
            tags: vec![],
            icon: None,
            resolution: Default::default(),
            rdp_options: crate::rdp::Options {
                nla: crate::rdp::Nla::SystemKerberosOnly,
                ..Default::default()
            },
            gateway: None,
            has_password: true,
        }
    }

    #[test]
    fn ordinary_local_insertion_is_not_a_forwarding_capability() {
        let target = direct();
        let slot = Slot::new("Synthetic reader", 17).unwrap();
        let (control, mut grant) = Grant::ordinary_local(&target, slot.clone()).unwrap();
        assert!(control.sign_in() == SignIn::OrdinaryCertificate && !control.redirect());
        assert!(grant.slot().is_none() && !grant.announce());
        grant.confirm(true);
        grant.mark_exchange();
        assert!(control.state() == State::Requested && !control.exchanged());
        let mut changed = target.clone();
        changed.port += 1;
        assert!(grant.take_check(&changed).is_none());
        assert!(grant.take_check(&target).is_none() && control.state() == State::Denied);
        let (next, mut fresh) = Grant::ordinary_local(&target, slot.clone()).unwrap();
        control.stop();
        let check = fresh.take_check(&target).unwrap();
        assert!(check.live() && check.insertion() == &slot);
        assert!(fresh.take_check(&target).is_none() && fresh.slot().is_none());
        next.stop();
        assert!(!check.live());
        for admin in [false, true] {
            let (_control, mut forward) = Grant::once(admin, Some(slot.clone())).unwrap();
            assert!(forward.take_check(&target).is_none() && forward.slot() == Some(&slot));
        }
    }

    #[test]
    fn ordinary_queue_does_not_refresh_expired_consent() {
        let p = direct();
        let (control, mut grant) = Grant::ordinary_local(&p, Slot::new("A", 1).unwrap()).unwrap();
        let Selection::Local { deadline, .. } = &mut grant.selection else {
            panic!()
        };
        *deadline = Instant::now();
        assert!(grant.take_check(&p).is_none() && control.state() == State::Denied);
        assert!(!grant.live() && !grant.announce());
    }

    #[test]
    fn ordinary_local_refuses_ambiguous_names_and_indirect_routes() {
        use crate::rdp::Nla;
        let mut targets = vec![direct(); 10];
        targets[0].host = "127.0.0.1".into();
        targets[1].username = "qa".into();
        targets[2].username = "qa\u{202e}@fixture.invalid".into();
        targets[3].rdp_options.nla = Nla::KerberosOnly { kdc_port: 88 };
        targets[4].rdp_options.rd_gateway = Some(Default::default());
        targets[5].protocol = crate::Protocol::Ssh;
        targets[6].port = 0;
        targets[7].id.clear();
        targets[8].rdp_options.nla = Nla::Ntlm;
        targets[9].rdp_options.nla = Nla::ConfirmNtlm;
        for p in targets {
            assert!(Grant::ordinary_local(&p, Slot::new("A", 1).unwrap()).is_none());
        }
    }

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

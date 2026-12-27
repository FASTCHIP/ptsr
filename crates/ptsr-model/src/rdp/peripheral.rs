//! Explicit, one-attempt redirection of USB, smart-card and token peripherals.
//!
//! This module owns only what is safe to know before a backend exists: public
//! descriptors, which kinds a backend actually offers, and the consent state
//! machine. It never opens a card, token or USB device, never touches a PIN or
//! a private key and never persists a descriptor or a permission. A permission
//! is bound to one exact descriptor and to one login attempt; it cannot be
//! cloned or serialized, and dropping either endpoint revokes it.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU16, Ordering};

/// Maximum display label length for a descriptor, in Unicode scalar values.
const MAX_LABEL: usize = 64;

/// Peripheral kinds whose redirection is negotiated one at a time.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum Kind {
    Usb = 1,
    SmartCard = 2,
    Token = 3,
}

impl Kind {
    pub const ALL: [Self; 3] = [Self::Usb, Self::SmartCard, Self::Token];

    /// Stable short name for diagnostics and tests, never a device path.
    pub fn code(self) -> &'static str {
        match self {
            Self::Usb => "usb",
            Self::SmartCard => "smartcard",
            Self::Token => "token",
        }
    }
}

/// Set of peripheral kinds for which a real backend adapter is present.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KindSet(u8);

impl KindSet {
    pub const EMPTY: Self = Self(0);

    pub fn all() -> Self {
        Self::from_kinds(Kind::ALL)
    }

    pub fn from_kinds(kinds: impl IntoIterator<Item = Kind>) -> Self {
        let mut set = Self::EMPTY;
        for kind in kinds {
            set.insert(kind);
        }
        set
    }

    pub fn insert(&mut self, kind: Kind) -> bool {
        let bit = 1 << (kind as u8 - 1);
        let present = self.0 & bit != 0;
        self.0 |= bit;
        !present
    }

    pub fn contains(self, kind: Kind) -> bool {
        self.0 & (1 << (kind as u8 - 1)) != 0
    }

    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = Kind> {
        Kind::ALL
            .into_iter()
            .filter(move |kind| self.contains(*kind))
    }
}

/// Synthetic descriptor detail. Every field is public metadata; none is a
/// secret, a PIN, a key handle or a file/device path.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Detail {
    Usb {
        vendor_id: u16,
        product_id: u16,
        class: u8,
    },
    SmartCard {
        reader: String,
    },
    Token {
        model: String,
    },
}

impl Detail {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Usb { .. } => Kind::Usb,
            Self::SmartCard { .. } => Kind::SmartCard,
            Self::Token { .. } => Kind::Token,
        }
    }
}

/// One specific device offered by a backend adapter. Two descriptors with the
/// same id are not interchangeable: permission is bound to the whole value.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Descriptor {
    id: u32,
    name: String,
    detail: Detail,
}

fn valid_label(text: &str) -> bool {
    !text.trim().is_empty()
        && text.chars().count() <= MAX_LABEL
        && !text.chars().any(|c| c.is_control() || c == '\0')
}

impl Descriptor {
    /// Builds a validated descriptor. `None` means the adapter supplied an
    /// invalid id, label or device detail and must not be offered to the user.
    pub fn new(id: u32, name: &str, detail: Detail) -> Option<Self> {
        if id == 0 || !valid_label(name) {
            return None;
        }
        let valid = match &detail {
            Detail::Usb {
                vendor_id,
                product_id,
                ..
            } => *vendor_id != 0 && *product_id != 0,
            // LIST_W reserves two UTF-16 terminators in its 128-unit field.
            // Reject before consent: truncation could select another reader.
            Detail::SmartCard { reader } => {
                valid_label(reader) && reader.encode_utf16().count() <= 126
            }
            Detail::Token { model } => valid_label(model),
        };
        valid.then(|| Self {
            id,
            name: name.to_owned(),
            detail,
        })
    }

    pub fn usb(id: u32, name: &str, vendor_id: u16, product_id: u16, class: u8) -> Option<Self> {
        Self::new(
            id,
            name,
            Detail::Usb {
                vendor_id,
                product_id,
                class,
            },
        )
    }

    pub fn ep0_fixture(id: u32) -> Option<Self> {
        Self::usb(id, "PTSR EP0 fixture", 0x1209, 1, 0xff)
    }
    pub fn bulk_pair(id: u32) -> Option<Self> {
        Self::usb(id, "PTSR Bulk IN + OUT", 0x1209, 2, 0xff)
    }

    pub fn smart_card(id: u32, name: &str, reader: &str) -> Option<Self> {
        Self::new(
            id,
            name,
            Detail::SmartCard {
                reader: reader.to_owned(),
            },
        )
    }

    pub fn token(id: u32, name: &str, model: &str) -> Option<Self> {
        Self::new(
            id,
            name,
            Detail::Token {
                model: model.to_owned(),
            },
        )
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn kind(&self) -> Kind {
        self.detail.kind()
    }

    pub fn detail(&self) -> &Detail {
        &self.detail
    }

    /// Reader label carried by a smart-card descriptor; never a card or PIN.
    pub fn reader_name(&self) -> Option<&str> {
        match &self.detail {
            Detail::SmartCard { reader } => Some(reader),
            _ => None,
        }
    }

    /// One-shot consent for exactly this descriptor in exactly one attempt.
    pub fn allow_once(&self) -> (Control, Permit) {
        let shared = Arc::new(Shared {
            outcome: AtomicU16::new(State::Granted as u16),
            presence: Default::default(),
        });
        (
            Control {
                descriptor: self.clone(),
                shared: shared.clone(),
            },
            Permit {
                descriptor: self.clone(),
                shared,
            },
        )
    }
}

/// Catalog negotiated from a backend: only kinds with a backend and descriptors
/// for those kinds are visible. An empty catalog means "no device support".
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Catalog {
    kinds: KindSet,
    devices: Vec<Descriptor>,
}

impl Catalog {
    /// Keeps only devices whose kind the backend declared and never exposes two
    /// descriptors with the same id. First declaration wins.
    pub fn new(kinds: KindSet, devices: Vec<Descriptor>) -> Self {
        let mut kept: Vec<Descriptor> = Vec::new();
        for device in devices {
            if kinds.contains(device.kind()) && !kept.iter().any(|seen| seen.id == device.id) {
                kept.push(device);
            }
        }
        Self {
            kinds,
            devices: kept,
        }
    }

    pub fn kinds(&self) -> KindSet {
        self.kinds
    }

    pub fn devices(&self) -> &[Descriptor] {
        &self.devices
    }

    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    /// Exact descriptor match, not just the id: a rebuilt descriptor with the
    /// same id but different details is a stale selection, not the same grant.
    pub fn contains(&self, descriptor: &Descriptor) -> bool {
        self.devices.iter().any(|device| device == descriptor)
    }

    pub fn find(&self, id: u32) -> Option<&Descriptor> {
        self.devices.iter().find(|device| device.id == id)
    }

    pub fn for_kind(&self, kind: Kind) -> impl Iterator<Item = &Descriptor> {
        self.devices
            .iter()
            .filter(move |device| device.kind() == kind)
    }
}

/// Negotiated availability of one peripheral kind before any device is chosen.
/// `NoBackend` and `NoTransport` are distinct facts: a backend may exist yet
/// have no standard RDP transport for the kind, and neither may be offered as
/// available. Policy is checked by the application before presenting an offer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Support {
    Available = 1,
    NoBackend = 2,
    NoTransport = 3,
    PolicyBlocked = 4,
}

impl Support {
    pub fn code(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::NoBackend => "no-backend",
            Self::NoTransport => "no-transport",
            Self::PolicyBlocked => "policy-blocked",
        }
    }

    pub fn is_available(self) -> bool {
        self == Self::Available
    }

    /// Reason an exact descriptor is missing from the negotiated offers.
    pub fn missing_refusal(self) -> Refusal {
        match self {
            Self::Available => Refusal::Unavailable,
            Self::NoBackend | Self::NoTransport => Refusal::Unsupported,
            Self::PolicyBlocked => Refusal::Policy,
        }
    }
}

/// Availability of all three negotiated kinds. Kind order is stable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Availability([Support; 3]);

impl Default for Availability {
    fn default() -> Self {
        Self::all(Support::NoBackend)
    }
}

impl Availability {
    pub fn all(support: Support) -> Self {
        Self([support; 3])
    }

    pub fn new(usb: Support, smart_card: Support, token: Support) -> Self {
        Self([usb, smart_card, token])
    }

    pub fn support(&self, kind: Kind) -> Support {
        self.0[kind as usize - 1]
    }

    pub fn set(&mut self, kind: Kind, support: Support) {
        self.0[kind as usize - 1] = support;
    }
}

/// One coherent negotiation result: which kinds are available and exactly
/// which descriptors may be selected. Devices of unavailable kinds are
/// filtered out even if a backend listed them by mistake.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Offers {
    availability: Availability,
    catalog: Catalog,
    ep0_transport: bool,
    // None for embedders without a controllable host watcher.
    usb_discovery: Option<bool>,
}

impl Offers {
    pub fn new(availability: Availability, catalog: Catalog) -> Self {
        let kinds = KindSet::from_kinds(
            Kind::ALL
                .into_iter()
                .filter(|kind| availability.support(*kind).is_available()),
        );
        let catalog = Catalog::new(kinds, catalog.devices().to_vec());
        Self {
            availability,
            catalog,
            ep0_transport: false,
            usb_discovery: None,
        }
    }

    pub fn with_usb_discovery(mut self, running: bool) -> Self {
        if self.support(Kind::Usb) != Support::PolicyBlocked {
            self.usb_discovery = Some(running);
        }
        self
    }

    pub fn usb_discovery(&self) -> Option<bool> {
        self.usb_discovery
    }

    /// A generic provider claim, even with an identical label, is insufficient.
    pub fn for_ep0_transport(mut self) -> Self {
        self.ep0_transport = self.support(Kind::Usb).is_available()
            && self.catalog.for_kind(Kind::Usb).all(|d| {
                Descriptor::ep0_fixture(d.id()).as_ref() == Some(d)
                    || Descriptor::bulk_pair(d.id()).as_ref() == Some(d)
            });
        self.for_desktop()
    }

    pub fn availability(&self) -> Availability {
        self.availability
    }

    /// Intersect provider claims with the standard transports wired to desktop login.
    pub fn for_desktop(mut self) -> Self {
        for kind in [Kind::Usb, Kind::Token] {
            if kind == Kind::Usb && self.ep0_transport {
                continue;
            }
            if self.support(kind).is_available() {
                self.availability.set(kind, Support::NoTransport);
            }
        }
        let mut filtered = Self::new(self.availability, self.catalog);
        filtered.ep0_transport = self.ep0_transport;
        filtered.usb_discovery = self.usb_discovery;
        filtered
    }

    pub fn catalog(&self) -> &Catalog {
        &self.catalog
    }

    pub fn support(&self, kind: Kind) -> Support {
        self.availability.support(kind)
    }

    pub fn is_empty(&self) -> bool {
        self.catalog.is_empty()
    }

    /// The exact descriptor may be offered only when its kind is available
    /// and the descriptor is in the negotiated catalog.
    pub fn offers(&self, descriptor: &Descriptor) -> bool {
        self.availability.support(descriptor.kind()).is_available()
            && self.catalog.contains(descriptor)
    }
}

/// Application policy for one controller run. It only turns an otherwise
/// available kind into `PolicyBlocked`; it can never make a missing backend or
/// transport look available.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PeripheralPolicy {
    blocked: KindSet,
}

impl PeripheralPolicy {
    pub fn allow_all() -> Self {
        Self::default()
    }

    pub fn block(&mut self, kind: Kind) {
        self.blocked.insert(kind);
    }

    pub fn blocked(&self, kind: Kind) -> bool {
        self.blocked.contains(kind)
    }
}

/// Why an adapter or a session refused to route a descriptor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    /// The backend no longer offers this exact descriptor (removed/replaced).
    Unavailable,
    /// The permit, descriptor and adapter do not describe the same device/kind.
    Mismatch,
    /// Consent was revoked or already consumed before the operation.
    Revoked,
    /// No standard RDP transport exists for this kind in this build.
    Unsupported,
    /// The adapter or the user denied the device.
    Denied,
    /// The server refused the device or omitted its required RDPDR capability.
    ServerDenied,
    /// The adapter failed while serving an already open device.
    AdapterError,
    /// The application policy forbids this kind for this attempt.
    Policy,
}

impl Refusal {
    fn code(self) -> u8 {
        match self {
            Self::Unavailable => 1,
            Self::Mismatch => 2,
            Self::Revoked => 3,
            Self::Unsupported => 4,
            Self::Denied => 5,
            Self::ServerDenied => 6,
            Self::AdapterError => 7,
            Self::Policy => 8,
        }
    }

    fn from_code(value: u8) -> Option<Self> {
        Some(match value {
            1 => Self::Unavailable,
            2 => Self::Mismatch,
            3 => Self::Revoked,
            4 => Self::Unsupported,
            5 => Self::Denied,
            6 => Self::ServerDenied,
            7 => Self::AdapterError,
            8 => Self::Policy,
            _ => return None,
        })
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Unavailable => "peripheral is no longer available",
            Self::Mismatch => "peripheral descriptor does not match its permission",
            Self::Revoked => "peripheral permission was revoked",
            Self::Unsupported => "peripheral transport is not available",
            Self::Denied => "peripheral device was denied",
            Self::ServerDenied => "the server refused the peripheral or omitted its capability",
            Self::AdapterError => "the peripheral adapter failed",
            Self::Policy => "peripheral policy forbids this kind",
        })
    }
}

/// Lifecycle of one granted peripheral. Only `Granted -> Announced -> Open`
/// moves forward; `Denied` and `Closed` are terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum State {
    /// The user allowed this descriptor for one attempt; no channel yet.
    Granted = 1,
    /// The device list announced this descriptor to the server.
    Announced = 2,
    /// The server accepted the device and the adapter may serve it.
    Open = 3,
    /// The server or backend refused the device.
    Denied = 4,
    /// Consent was revoked, the session ended or the user disconnected it.
    Closed = 5,
}

impl State {
    pub fn code(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::Announced => "announced",
            Self::Open => "open",
            Self::Denied => "denied",
            Self::Closed => "closed",
        }
    }

    fn from_byte(value: u8) -> Self {
        match value {
            1 => Self::Granted,
            2 => Self::Announced,
            3 => Self::Open,
            4 => Self::Denied,
            _ => Self::Closed,
        }
    }
}

type Presence = Box<dyn Fn(&Descriptor) -> Option<Refusal> + Send + Sync>;

struct Shared {
    // One publication point for state and cause, including concurrent withdrawal.
    outcome: AtomicU16,
    presence: std::sync::OnceLock<Presence>,
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("outcome", &self.outcome)
            .finish_non_exhaustive()
    }
}

impl Shared {
    fn snapshot(&self, descriptor: &Descriptor) -> (State, Option<Refusal>) {
        if self.outcome.load(Ordering::Acquire) <= State::Open as u16
            && let Some(check) = self.presence.get()
            && let Some(reason) = check(descriptor)
        {
            self.end(State::Closed, Some(reason));
        }
        let [state, cause] = self.outcome.load(Ordering::Acquire).to_le_bytes();
        (State::from_byte(state), Refusal::from_code(cause))
    }

    fn end(&self, state: State, cause: Option<Refusal>) -> bool {
        let result = u16::from_le_bytes([state as u8, cause.map_or(0, Refusal::code)]);
        let mut current = self.outcome.load(Ordering::Acquire);
        while current <= State::Open as u16 {
            match self.outcome.compare_exchange_weak(
                current,
                result,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(observed) => current = observed,
            }
        }
        false
    }
}

/// UI-side observer and revocation handle. It can read progress and revoke,
/// never grant; a fresh grant requires `Descriptor::allow_once` again.
#[derive(Debug)]
pub struct Control {
    descriptor: Descriptor,
    shared: Arc<Shared>,
}

impl Control {
    pub fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }

    pub fn kind(&self) -> Kind {
        self.descriptor.kind()
    }

    pub fn snapshot(&self) -> (State, Option<Refusal>) {
        self.shared.snapshot(&self.descriptor)
    }

    pub fn state(&self) -> State {
        self.snapshot().0
    }

    /// Visible reason for a refusal or withdrawal, when there is one.
    pub fn refusal(&self) -> Option<Refusal> {
        self.snapshot().1
    }

    /// Revokes consent and moves the device to `Closed`, from every state.
    pub fn disconnect(&self) {
        self.shared
            .outcome
            .store(State::Closed as u16, Ordering::Release);
    }

    /// The catalog withdrew or replaced this exact descriptor. The worker sees
    /// `Closed` and the UI can still show why the device disappeared.
    pub fn withdraw(&self, refusal: Refusal) {
        self.shared.end(State::Closed, Some(refusal));
    }

    /// Session end: active consent closes, while an already recorded denial
    /// keeps its reason visible in the finished pane.
    pub fn finish(&self) {
        self.shared.end(State::Closed, None);
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Session-side half of the one-shot permission. Not `Clone`, not serializable.
pub struct Permit {
    descriptor: Descriptor,
    shared: Arc<Shared>,
}

impl fmt::Debug for Permit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Permit")
            .field("id", &self.descriptor.id)
            .field("kind", &self.descriptor.kind().code())
            .field("state", &self.state().code())
            .field("refusal", &self.refusal())
            .finish()
    }
}

impl Permit {
    pub fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }

    pub fn kind(&self) -> Kind {
        self.descriptor.kind()
    }

    pub fn state(&self) -> State {
        self.shared.snapshot(&self.descriptor).0
    }

    pub fn refusal(&self) -> Option<Refusal> {
        self.shared.snapshot(&self.descriptor).1
    }

    /// Install once, before announcement. Both the UI and the channel check
    /// this nonblocking in-memory provider snapshot. It can only revoke.
    pub fn track_presence(
        &self,
        present: impl Fn(&Descriptor) -> bool + Send + Sync + 'static,
    ) -> bool {
        self.track_withdrawal(move |d| (!present(d)).then_some(Refusal::Unavailable))
    }

    /// As `track_presence`, but retain the provider's reason for withdrawal.
    /// None means still available; a reason ends this grant permanently.
    pub fn track_withdrawal(
        &self,
        check: impl Fn(&Descriptor) -> Option<Refusal> + Send + Sync + 'static,
    ) -> bool {
        self.shared.presence.set(Box::new(check)).is_ok() && self.pending()
    }

    /// True only before the channel has announced the device.
    pub fn pending(&self) -> bool {
        self.state() == State::Granted
    }

    /// Advances one lifecycle step from `from`. A concurrent revocation, denial
    /// or duplicate step makes the compare-exchange fail, so there is exactly
    /// one ordering point between the session and the UI.
    pub fn advance(&self, from: State) -> bool {
        let next = match from {
            State::Granted => State::Announced,
            State::Announced => State::Open,
            _ => return false,
        };
        self.state() == from
            && self
                .shared
                .outcome
                .compare_exchange(
                    from as u16,
                    next as u16,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
    }

    /// Marks the device as refused with a specific visible cause. Works only
    /// while the permission is still live; a revoked or denied permit stays
    /// terminal.
    pub fn deny_with(&self, refusal: Refusal) -> bool {
        self.shared.end(State::Denied, Some(refusal))
    }

    pub fn deny(&self) -> bool {
        self.deny_with(Refusal::Denied)
    }

    /// Moves a live permission to `Closed`. An already denied or closed
    /// permission is not changed and returns false.
    pub fn close(&self) -> bool {
        self.shared.end(State::Closed, None)
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usb(id: u32) -> Descriptor {
        Descriptor::usb(id, "USB TEST", 0x1234, 0x0001, 0x08).expect("valid usb")
    }

    fn card(id: u32) -> Descriptor {
        Descriptor::smart_card(id, "Card reader", "PTSR Reader").expect("valid card")
    }

    fn token(id: u32) -> Descriptor {
        Descriptor::token(id, "Test token", "Synthetic model").expect("valid token")
    }

    #[test]
    fn descriptor_validation_rejects_empty_control_and_zero_ids() {
        assert!(Descriptor::new(0, "name", Detail::Token { model: "m".into() }).is_none());
        assert!(Descriptor::new(1, "", Detail::Token { model: "m".into() }).is_none());
        assert!(Descriptor::new(1, "a\0b", Detail::Token { model: "m".into() }).is_none());
        assert!(Descriptor::new(1, "a\nb", Detail::Token { model: "m".into() }).is_none());
        assert!(Descriptor::new(1, &"x".repeat(65), Detail::Token { model: "m".into() }).is_none());
        assert!(Descriptor::usb(1, "usb", 0, 1, 0).is_none());
        assert!(Descriptor::usb(1, "usb", 1, 0, 0).is_none());
        assert!(Descriptor::smart_card(1, "card", "").is_none());
        assert!(Descriptor::smart_card(1, "card", "bad\0reader").is_none());
        assert!(Descriptor::token(1, "token", "  ").is_none());
        let usb = usb(7);
        assert_eq!(usb.id(), 7);
        assert_eq!(usb.kind(), Kind::Usb);
        assert_eq!(usb.name(), "USB TEST");
        assert_eq!(usb.reader_name(), None);
        assert_eq!(card(2).reader_name(), Some("PTSR Reader"));
        assert_eq!(token(3).kind(), Kind::Token);
    }

    #[test]
    fn kind_set_reports_only_declared_backends() {
        let mut kinds = KindSet::EMPTY;
        assert!(kinds.is_empty());
        assert!(kinds.insert(Kind::Usb));
        assert!(!kinds.insert(Kind::Usb));
        kinds.insert(Kind::Token);
        assert!(kinds.contains(Kind::Usb));
        assert!(!kinds.contains(Kind::SmartCard));
        assert_eq!(kinds.iter().collect::<Vec<_>>(), [Kind::Usb, Kind::Token]);
        assert_eq!(KindSet::all().iter().count(), 3);
        assert!(KindSet::all().union(kinds).contains(Kind::SmartCard));
    }

    #[test]
    fn catalog_filters_unbacked_kinds_and_duplicate_ids() {
        let kinds = KindSet::from_kinds([Kind::Usb, Kind::Token]);
        let catalog = Catalog::new(kinds, vec![usb(1), usb(1), card(2), token(3), token(2)]);
        // Card is dropped because no smart-card backend was declared; the
        // second id 1 is dropped as a duplicate, and token id 2 is kept because
        // the dropped card no longer occupies that id.
        assert_eq!(catalog.kinds(), kinds);
        assert_eq!(catalog.devices().len(), 3);
        assert_eq!(catalog.devices()[0].id(), 1);
        assert_eq!(catalog.devices()[1].id(), 3);
        assert_eq!(catalog.devices()[2].id(), 2);
        assert!(catalog.contains(&usb(1)));
        assert!(!catalog.contains(&card(2)));
        assert_eq!(catalog.find(2).map(Descriptor::kind), Some(Kind::Token));
        assert_eq!(catalog.for_kind(Kind::Usb).count(), 1);
        assert!(!catalog.is_empty());
        assert!(Catalog::default().is_empty());
    }

    #[test]
    fn permit_moves_once_and_revocation_is_terminal_at_every_step() {
        for step in 0..=2 {
            let descriptor = token(4);
            let (control, permit) = descriptor.allow_once();
            let steps = [State::Granted, State::Announced];
            for &state in &steps[..step] {
                assert!(permit.advance(state));
            }
            control.disconnect();
            control.disconnect();
            assert_eq!(control.state(), State::Closed);
            for state in [State::Granted, State::Announced, State::Open] {
                assert!(!permit.advance(state));
            }
            assert!(!permit.close());
            assert!(!permit.deny());
            assert_eq!(permit.state(), State::Closed);
        }
    }

    #[test]
    fn denial_is_terminal_and_keeps_its_observer_state_until_disconnect() {
        for step in 0..=2 {
            let descriptor = usb(9);
            let (control, permit) = descriptor.allow_once();
            let steps = [State::Granted, State::Announced, State::Open];
            for &state in &steps[..step] {
                assert!(permit.advance(state));
            }
            assert!(permit.deny());
            assert!(!permit.deny());
            assert_eq!(control.state(), State::Denied);
            for state in steps {
                assert!(!permit.advance(state));
            }
            assert!(!permit.close());
            drop(permit);
            // Dropping the session half does not rewrite the server's refusal.
            assert_eq!(control.state(), State::Denied);
            control.disconnect();
            assert_eq!(control.state(), State::Closed);
        }
    }

    #[test]
    fn permission_is_bound_to_the_exact_descriptor_and_cannot_be_cloned() {
        let first = card(2);
        let mut changed = card(2);
        changed.name = "Other label".into();
        let (control, permit) = first.allow_once();
        assert_eq!(permit.descriptor(), &first);
        assert_ne!(permit.descriptor(), &changed);
        assert_eq!(control.descriptor(), &first);
        assert_eq!(control.kind(), Kind::SmartCard);
        // A fresh consent is an independent state machine.
        let (second, other) = changed.allow_once();
        control.disconnect();
        assert_eq!(second.state(), State::Granted);
        assert!(other.advance(State::Granted));
        assert!(!permit.close());
        assert!(!permit.close());
        assert_eq!(permit.state(), State::Closed);
        assert!(!other.pending());
    }

    #[test]
    fn drop_of_either_half_revokes_and_never_reuses_a_previous_attempt() {
        let descriptor = token(5);
        let (control, permit) = descriptor.allow_once();
        drop(control);
        assert_eq!(permit.state(), State::Closed);
        assert!(!permit.advance(State::Granted));

        let (control, permit) = descriptor.allow_once();
        assert!(permit.advance(State::Granted));
        assert!(permit.advance(State::Announced));
        drop(permit);
        assert_eq!(control.state(), State::Closed);
        assert!(!control.state().code().is_empty());

        let (control, permit) = descriptor.allow_once();
        drop(permit);
        assert_eq!(control.state(), State::Closed);
    }

    #[test]
    fn offers_distinguish_no_backend_no_transport_policy_and_filter_offers() {
        let availability =
            Availability::new(Support::NoBackend, Support::Available, Support::NoTransport);
        let catalog = Catalog::new(
            KindSet::all(),
            vec![
                usb(1),
                card(2),
                card(3),
                token(4),
                Descriptor::smart_card(5, "Other", "Other reader").expect("card"),
            ],
        );
        let offers = Offers::new(availability, catalog);
        assert_eq!(offers.support(Kind::Usb), Support::NoBackend);
        assert_eq!(offers.support(Kind::SmartCard), Support::Available);
        assert_eq!(offers.support(Kind::Token), Support::NoTransport);
        assert_eq!(offers.catalog().devices().len(), 3);
        assert!(offers.offers(&card(2)));
        assert!(offers.offers(&card(3)));
        assert!(offers.offers(&Descriptor::smart_card(5, "Other", "Other reader").unwrap()));
        assert!(!offers.offers(&usb(1)));
        assert!(!offers.offers(&token(4)));
        assert_eq!(
            Kind::ALL.map(|kind| offers.support(kind)),
            [Support::NoBackend, Support::Available, Support::NoTransport]
        );
        let mut policy = availability;
        policy.set(Kind::SmartCard, Support::PolicyBlocked);
        let blocked = Offers::new(policy, offers.catalog().clone());
        assert!(blocked.is_empty());
        assert!(!blocked.offers(&card(2)));
        assert_eq!(Support::PolicyBlocked.code(), "policy-blocked");
        assert!(!Support::NoTransport.is_available());
        assert!(Offers::default().is_empty());
        assert_eq!(Offers::default().support(Kind::Usb), Support::NoBackend);
    }

    #[test]
    fn identical_labels_keep_distinct_exact_ids_and_offers() {
        let first = Descriptor::smart_card(1, "Shared reader", "PTSR Reader").unwrap();
        let second = Descriptor::smart_card(2, "Shared reader", "PTSR Reader").unwrap();
        assert_ne!(first, second);
        assert_eq!(first.name(), second.name());
        assert_eq!(first.reader_name(), second.reader_name());
        assert_ne!(first.id(), second.id());
        let offers = Offers::new(
            Availability::all(Support::Available),
            Catalog::new(KindSet::all(), vec![first.clone(), second.clone()]),
        );
        assert!(offers.offers(&first) && offers.offers(&second));
        assert_eq!(offers.catalog().devices()[0].id(), 1);
        assert_eq!(offers.catalog().devices()[1].id(), 2);
    }

    #[test]
    fn refusal_causes_and_withdrawal_are_visible_and_terminal() {
        let (control, permit) = token(6).allow_once();
        assert!(permit.advance(State::Granted));
        assert!(permit.deny_with(Refusal::ServerDenied));
        assert_eq!(permit.state(), State::Denied);
        assert_eq!(permit.refusal(), Some(Refusal::ServerDenied));
        assert_eq!(control.refusal(), Some(Refusal::ServerDenied));
        assert!(!permit.deny_with(Refusal::Policy));
        assert!(!permit.advance(State::Announced));
        // A finished session keeps the server refusal visible.
        control.finish();
        assert_eq!(control.state(), State::Denied);
        assert_eq!(control.refusal(), Some(Refusal::ServerDenied));
        drop(permit);
        assert_eq!(control.state(), State::Denied);
        assert_eq!(control.refusal(), Some(Refusal::ServerDenied));
        // Dismissal clears the cause and closes.
        control.disconnect();
        assert_eq!(control.state(), State::Closed);
        assert_eq!(control.refusal(), None);

        let (control, permit) = card(7).allow_once();
        control.withdraw(Refusal::Unavailable);
        assert_eq!(control.state(), State::Closed);
        assert_eq!(control.refusal(), Some(Refusal::Unavailable));
        assert!(!permit.advance(State::Granted));
        assert!(!permit.close());
        assert_eq!(permit.refusal(), Some(Refusal::Unavailable));
        // New selection is independent of the withdrawn one.
        let (fresh, fresh_permit) = card(7).allow_once();
        assert_eq!(fresh.state(), State::Granted);
        assert!(fresh_permit.pending());
        assert_eq!(
            Refusal::Policy.to_string(),
            "peripheral policy forbids this kind"
        );
        assert_eq!(Refusal::AdapterError.code(), 7);
        assert_eq!(Refusal::from_code(6), Some(Refusal::ServerDenied));
        assert_eq!(Refusal::from_code(0), None);
    }
}

//! Adapter boundary for explicitly consented USB, smart-card and token devices.
//!
//! A backend is the only component that knows whether a real device route
//! exists. With no backend registered its catalog is empty and the UI has
//! nothing to offer: this module never invents a device or a channel. Real
//! hardware access (PC/SC, libusb, token middleware) belongs in an injected
//! backend and is deliberately absent here.
//!
//! [`Link::SmartCard`] is the standard RDPDR smart-card reader transport
//! (`MS-RDPESC`). [`Link::Synthetic`] exists only for fake adapters in tests
//! and is never produced by a production backend; the desktop login refuses it
//! instead of pretending a standard channel exists.

use super::ReaderSource;
use ptsr_model::rdp::peripheral::{
    Availability, Catalog, Descriptor, Kind, Offers, PeripheralPolicy, Permit, Refusal, State,
    Support,
};
use std::sync::Arc;

/// Supplies only the descriptors it can actually route, and opens one of them
/// for one attempt. `open` must validate the descriptor and the permit without
/// changing the permit's state. `support` is the transport truth for a kind:
/// a backend with a device but no standard RDP transport must answer
/// `NoTransport`, never `Available`.
pub trait PeripheralBackend: Send + Sync {
    /// Embedders do not grant the local desktop permission to probe the host.
    fn allows_usb_discovery(&self) -> bool {
        false
    }

    #[cfg(any(windows, target_os = "linux"))]
    fn usb_catalog(&self) -> Option<&super::urbdrc::UsbCatalog> {
        None
    }

    /// Explicit opt-in to Link::SmartCard, not a synthetic exchange.
    fn supports_scard(&self) -> bool {
        false
    }

    fn support(&self, kind: Kind) -> Support;

    /// Nonblocking in-memory snapshot. Never reuse an instance id after removal.
    fn catalog(&self) -> Catalog;

    /// Cheap exact-instance check for UI frames and reader requests.
    fn present(&self, descriptor: &Descriptor) -> bool {
        self.catalog().contains(descriptor)
    }

    fn open(&self, descriptor: &Descriptor, permit: &Permit) -> Result<Link, Refusal>;
}

/// Negotiates availability with one backend (or its absence) and the application
/// policy. Unsupported kinds stay visible with a reason but carry no offered
/// descriptors.
pub fn negotiate(backend: Option<&dyn PeripheralBackend>, policy: &PeripheralPolicy) -> Offers {
    let offers = provider_offers(backend, policy);
    // Enumeration may be cached; a provider can know about removal sooner.
    let Some(backend) = backend else {
        return offers;
    };
    let mut availability = offers.availability();
    if offers.support(Kind::SmartCard).is_available() && !backend.supports_scard() {
        availability.set(Kind::SmartCard, Support::NoTransport);
    }
    #[cfg(any(windows, target_os = "linux"))]
    let usb = backend.usb_catalog();
    let live: Vec<_> = offers
        .catalog()
        .devices()
        .iter()
        .filter(|d| {
            #[cfg(any(windows, target_os = "linux"))]
            if d.kind() == Kind::Usb {
                return usb.is_some_and(|catalog| catalog.present(d));
            }
            backend.present(d)
        })
        .cloned()
        .collect();
    let live = Offers::new(availability, Catalog::new(offers.catalog().kinds(), live));
    #[cfg(any(windows, target_os = "linux"))]
    let live = if backend.allows_usb_discovery() && !policy.blocked(Kind::Usb) {
        live.with_usb_discovery(usb.is_some())
    } else {
        live
    };
    #[cfg(any(windows, target_os = "linux"))]
    if usb.is_some_and(|catalog| catalog.support(Kind::Usb).is_available()) {
        return live.for_ep0_transport();
    }
    live.for_desktop()
}

/// A peripheral attempt is isolated even when there is no static RDPDR device.
/// Take the static channel before login; consume the remainder before pumping.
pub struct DesktopBinding {
    reader: Option<super::Rdpdr>,
    #[cfg(any(windows, target_os = "linux"))]
    usb: Option<super::urbdrc::UsbDvc>,
}

/// Closed set: an active desktop, or the isolated, inert cross-crate receiver.
pub enum InstallTarget<'a> {
    Desktop(&'a mut super::Desktop),
    #[cfg(all(debug_assertions, any(windows, target_os = "linux")))]
    Probe(&'a mut super::urbdrc::probe::Receiver),
}

impl<'a> From<&'a mut super::Desktop> for InstallTarget<'a> {
    fn from(desktop: &'a mut super::Desktop) -> Self {
        Self::Desktop(desktop)
    }
}

impl DesktopBinding {
    /// Validate the exact desktop selection using snapshots only. No link,
    /// USB claim, presence hook or announcement is created by this check.
    pub fn check(
        backend: &dyn PeripheralBackend,
        descriptor: &Descriptor,
        permit: &Permit,
    ) -> Result<(), Refusal> {
        #[cfg(any(windows, target_os = "linux"))]
        if descriptor.kind() == Kind::Usb && backend.usb_catalog().is_some() {
            return check_usb(backend, descriptor, permit).map(|_| ());
        }
        check_link(backend, descriptor, permit, true)
    }

    pub fn prepare(
        backend: Arc<dyn PeripheralBackend>,
        descriptor: &Descriptor,
        permit: Permit,
    ) -> Result<Self, Refusal> {
        Self::prepare_unless(backend, descriptor, permit, || false)
    }

    /// Repeat admission; check cancellation at the actual adapter boundary,
    /// after any wait for a worker or a fresh catalog snapshot.
    pub fn prepare_unless(
        backend: Arc<dyn PeripheralBackend>,
        descriptor: &Descriptor,
        permit: Permit,
        cancelled: impl FnOnce() -> bool,
    ) -> Result<Self, Refusal> {
        #[cfg(any(windows, target_os = "linux"))]
        if descriptor.kind() == Kind::Usb && backend.usb_catalog().is_some() {
            let catalog = check_usb(backend.as_ref(), descriptor, &permit)?;
            return Ok(Self {
                reader: None,
                usb: Some(catalog.prepare(descriptor, permit, cancelled)?),
            });
        }
        let (descriptor, permit, source) =
            bind_tracked(backend, descriptor, permit, true, cancelled)?.into_smart_card()?;
        Ok(Self {
            reader: Some(super::Rdpdr::smartcard(descriptor, permit, source)),
            #[cfg(any(windows, target_os = "linux"))]
            usb: None,
        })
    }

    pub fn take_rdpdr(&mut self) -> Option<super::Rdpdr> {
        self.reader.take()
    }

    pub fn install<'a>(self, desktop: impl Into<InstallTarget<'a>>) -> Result<(), Refusal> {
        #[cfg(any(windows, target_os = "linux"))]
        if let Some(usb) = self.usb {
            return match desktop.into() {
                InstallTarget::Desktop(desktop) => desktop.attach_usb(usb),
                #[cfg(debug_assertions)]
                InstallTarget::Probe(receiver) => receiver.stage.attach_usb(usb),
            };
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        let _ = desktop;
        if self.reader.is_some() {
            return Err(Refusal::Mismatch);
        }
        Ok(())
    }
}

/// Separate from RDPDR: keep the original permit inside the DVC for its full life.
#[cfg(any(windows, target_os = "linux"))]
pub fn bind_usb(
    backend: &dyn PeripheralBackend,
    descriptor: &Descriptor,
    permit: Permit,
) -> Result<super::urbdrc::UsbDvc, Refusal> {
    check_usb(backend, descriptor, &permit)?.prepare(descriptor, permit, || false)
}

#[cfg(any(windows, target_os = "linux"))]
fn check_usb<'a>(
    backend: &'a dyn PeripheralBackend,
    descriptor: &Descriptor,
    permit: &Permit,
) -> Result<&'a super::urbdrc::UsbCatalog, Refusal> {
    let support = backend.support(Kind::Usb);
    let reason = if descriptor.kind() != Kind::Usb || permit.descriptor() != descriptor {
        Refusal::Mismatch
    } else if !support.is_available() {
        support.missing_refusal()
    } else if let Some(catalog) = backend.usb_catalog() {
        if !backend.present(descriptor)
            || !backend.catalog().contains(descriptor)
            || !catalog.present(descriptor)
        {
            Refusal::Unavailable
        } else if !permit.pending() {
            Refusal::Revoked
        } else {
            return Ok(catalog);
        }
    } else {
        Refusal::Unsupported
    };
    permit.deny_with(reason);
    Err(reason)
}

fn provider_offers(backend: Option<&dyn PeripheralBackend>, policy: &PeripheralPolicy) -> Offers {
    let Some(backend) = backend else {
        return Offers::new(Availability::all(Support::NoBackend), Catalog::default());
    };
    let mut availability = Availability::new(
        backend.support(Kind::Usb),
        backend.support(Kind::SmartCard),
        backend.support(Kind::Token),
    );
    for kind in Kind::ALL {
        if availability.support(kind).is_available() && policy.blocked(kind) {
            availability.set(kind, Support::PolicyBlocked);
        }
    }
    Offers::new(availability, backend.catalog())
}

/// Opaque device-side exchange used by fake adapters in unit tests. Never a
/// real USB, card or token API, and never a claim of a standard RDP channel.
pub trait SyntheticLink: Send {
    fn kind(&self) -> Kind;

    fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>, Refusal>;
}

/// A transport created for one consented descriptor.
pub enum Link {
    /// Standard RDPDR smart-card reader device.
    SmartCard(Box<dyn ReaderSource>),
    /// Test-only transport returned by fake adapters.
    Synthetic(Box<dyn SyntheticLink>),
}

impl Link {
    fn kind(&self) -> Kind {
        match self {
            Self::SmartCard(_) => Kind::SmartCard,
            Self::Synthetic(link) => link.kind(),
        }
    }
}

/// One descriptor bound to one live permit and one adapter link.
pub struct Redirected {
    descriptor: Descriptor,
    permit: Permit,
    link: Link,
}

/// Validates the backend catalog, the exact descriptor and the permit, then
/// opens the adapter link. Keep the provider live for withdrawal checks on
/// both halves of this grant, even after extracting a reader.
pub fn bind(
    backend: Arc<dyn PeripheralBackend>,
    descriptor: &Descriptor,
    permit: Permit,
) -> Result<Redirected, Refusal> {
    bind_tracked(backend, descriptor, permit, false, || false)
}

/// The desktop must not even open a synthetic-only or unwired transport.
pub fn bind_desktop(
    backend: Arc<dyn PeripheralBackend>,
    descriptor: &Descriptor,
    permit: Permit,
) -> Result<Redirected, Refusal> {
    bind_tracked(backend, descriptor, permit, true, || false)
}

fn bind_tracked(
    backend: Arc<dyn PeripheralBackend>,
    descriptor: &Descriptor,
    permit: Permit,
    desktop: bool,
    cancelled: impl FnOnce() -> bool,
) -> Result<Redirected, Refusal> {
    check_link(backend.as_ref(), descriptor, &permit, desktop)?;
    if cancelled() || !permit.pending() {
        permit.close();
        return Err(Refusal::Revoked);
    }
    let link = backend.open(descriptor, &permit).inspect_err(|&refusal| {
        permit.deny_with(refusal);
    })?;
    if link.kind() != descriptor.kind() {
        permit.deny_with(Refusal::Mismatch);
        return Err(Refusal::Mismatch);
    }
    let device = Redirected {
        descriptor: descriptor.clone(),
        permit,
        link,
    };
    // A synthetic card has the same Kind, but does not use SCARD.
    let standard_reader = matches!(device.link, Link::SmartCard(_));
    if (standard_reader && !backend.supports_scard()) || (desktop && !standard_reader) {
        device.permit.deny_with(Refusal::Unsupported);
        return Err(Refusal::Unsupported);
    }
    if !device.permit.track_withdrawal(move |chosen| {
        let support = backend.support(chosen.kind());
        if !support.is_available() {
            return Some(support.missing_refusal());
        }
        if standard_reader && !backend.supports_scard() {
            return Some(Refusal::Unsupported);
        }
        (!backend.present(chosen)).then_some(Refusal::Unavailable)
    }) {
        return Err(device.permit.refusal().unwrap_or(Refusal::Revoked));
    }
    Ok(device)
}

fn check_link(
    backend: &dyn PeripheralBackend,
    descriptor: &Descriptor,
    permit: &Permit,
    desktop: bool,
) -> Result<(), Refusal> {
    let support = backend.support(descriptor.kind());
    if !support.is_available() {
        let refusal = support.missing_refusal();
        permit.deny_with(refusal);
        return Err(refusal);
    }
    if !backend.catalog().contains(descriptor) || !backend.present(descriptor) {
        permit.deny_with(Refusal::Unavailable);
        return Err(Refusal::Unavailable);
    }
    if permit.descriptor() != descriptor {
        permit.deny_with(Refusal::Mismatch);
        return Err(Refusal::Mismatch);
    }
    if desktop && (descriptor.kind() != Kind::SmartCard || !backend.supports_scard()) {
        permit.deny_with(Refusal::Unsupported);
        return Err(Refusal::Unsupported);
    }
    if !permit.pending() {
        permit.deny_with(Refusal::Revoked);
        return Err(Refusal::Revoked);
    }
    Ok(())
}

impl Redirected {
    pub fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }

    pub fn permit(&self) -> &Permit {
        &self.permit
    }

    /// The client side of device announcement. True once the permit moved from
    /// `Granted` to `Announced`; a revoked permission never announces.
    pub fn announce(&mut self) -> bool {
        self.permit.advance(State::Granted)
    }

    /// The server's answer to the device announcement. Acceptance moves
    /// `Announced -> Open`; refusal makes the permit terminally `Denied`.
    pub fn confirm(&mut self, accepted: bool) -> bool {
        if self.permit.state() != State::Announced {
            return false;
        }
        if accepted {
            self.permit.advance(State::Announced)
        } else {
            self.permit.deny_with(Refusal::ServerDenied);
            false
        }
    }

    /// Serves one request of a fake adapter once the device is open. A real
    /// smart-card link is served by the RDPDR channel, not through this method.
    pub fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>, Refusal> {
        if self.permit.state() != State::Open {
            return Err(Refusal::Revoked);
        }
        let Link::Synthetic(link) = &mut self.link else {
            return Err(Refusal::Unsupported);
        };
        let reply = link.exchange(request);
        // The adapter may complete after withdrawal, even synchronously.
        if self.permit.state() != State::Open {
            return Err(Refusal::Revoked);
        }
        reply
    }

    pub fn deny(&mut self) -> bool {
        self.permit.deny()
    }

    pub fn revoke(&mut self) {
        self.permit.close();
    }

    /// Extracts the standard RDPDR smart-card authentication link. Any other
    /// transport is refused explicitly instead of being presented as RDP.
    #[allow(clippy::type_complexity)]
    pub fn into_smart_card(self) -> Result<(Descriptor, Permit, Box<dyn ReaderSource>), Refusal> {
        let Self {
            descriptor,
            permit,
            link,
        } = self;
        match link {
            Link::SmartCard(source) if permit.pending() => Ok((descriptor, permit, source)),
            Link::SmartCard(_) => Err(permit.refusal().unwrap_or(Refusal::Revoked)),
            Link::Synthetic(_) => {
                permit.deny_with(Refusal::Unsupported);
                Err(Refusal::Unsupported)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ptsr_model::rdp::peripheral::{Control, KindSet};
    use std::sync::Mutex;

    const USB_SAMPLE: &[u8] = b"USB:TEST-01";
    const CARD_SAMPLE: &[u8] = b"CARD:PRESENT";
    const TOKEN_SAMPLE: &[u8] = b"TOKEN:LOCKED";

    fn usb() -> Descriptor {
        Descriptor::usb(1, "USB TEST-01", 0x1d6b, 0x0104, 0x09).expect("usb descriptor")
    }

    fn card() -> Descriptor {
        Descriptor::smart_card(2, "PTSR reader", "PTSR Reader").expect("card descriptor")
    }

    fn token() -> Descriptor {
        Descriptor::token(3, "Test token", "Synthetic").expect("token descriptor")
    }

    fn full_catalog() -> Catalog {
        Catalog::new(KindSet::all(), vec![usb(), card(), token()])
    }

    struct FakeLink {
        kind: Kind,
        sample: &'static [u8],
    }

    impl SyntheticLink for FakeLink {
        fn kind(&self) -> Kind {
            self.kind
        }

        fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>, Refusal> {
            if request == b"read" {
                Ok(self.sample.to_vec())
            } else {
                Err(Refusal::Unsupported)
            }
        }
    }

    struct FakeBackend {
        catalog: Catalog,
        support: Support,
    }

    impl PeripheralBackend for FakeBackend {
        fn support(&self, _: Kind) -> Support {
            self.support
        }

        fn catalog(&self) -> Catalog {
            self.catalog.clone()
        }

        fn open(&self, descriptor: &Descriptor, permit: &Permit) -> Result<Link, Refusal> {
            if !self.catalog.contains(descriptor) {
                return Err(Refusal::Unavailable);
            }
            if permit.descriptor() != descriptor {
                return Err(Refusal::Mismatch);
            }
            let sample = match descriptor.kind() {
                Kind::Usb => USB_SAMPLE,
                Kind::SmartCard => CARD_SAMPLE,
                Kind::Token => TOKEN_SAMPLE,
            };
            Ok(Link::Synthetic(Box::new(FakeLink {
                kind: descriptor.kind(),
                sample,
            })))
        }
    }

    fn fake() -> FakeBackend {
        FakeBackend {
            catalog: full_catalog(),
            support: Support::Available,
        }
    }

    #[test]
    fn d6_present_is_checked_before_offering_and_opening_a_cached_entry() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Removed(AtomicUsize);
        impl PeripheralBackend for Removed {
            fn supports_scard(&self) -> bool {
                true
            }
            fn support(&self, _: Kind) -> Support {
                Support::Available
            }
            fn catalog(&self) -> Catalog {
                full_catalog()
            }
            fn present(&self, _: &Descriptor) -> bool {
                false
            }
            fn open(&self, _: &Descriptor, _: &Permit) -> Result<Link, Refusal> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(Refusal::AdapterError)
            }
        }
        let backend = Arc::new(Removed(AtomicUsize::new(0)));
        let offered = negotiate(Some(backend.as_ref()), &PeripheralPolicy::allow_all());
        let chosen = card();
        let (control, permit) = chosen.allow_once();
        let attempt = bind_desktop(backend.clone(), &chosen, permit);
        assert_eq!(
            backend.0.load(Ordering::Relaxed),
            0,
            "removed reader opened"
        );
        assert!(matches!(attempt, Err(Refusal::Unavailable)));
        assert!(!offered.offers(&chosen));
        assert_eq!(control.refusal(), Some(Refusal::Unavailable));
        for choice in [usb(), card(), token()] {
            let (observer, permit) = choice.allow_once();
            assert!(matches!(
                bind(backend.clone(), &choice, permit),
                Err(Refusal::Unavailable)
            ));
            assert_eq!(observer.refusal(), Some(Refusal::Unavailable));
        }
        assert_eq!(backend.0.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn catalog_from_backend_is_the_only_source_of_offers() {
        let usb_only = FakeBackend {
            catalog: Catalog::new(
                KindSet::from_kinds([Kind::Usb]),
                vec![usb(), card(), token()],
            ),
            support: Support::Available,
        };
        assert_eq!(usb_only.catalog().devices(), &[usb()]);
        let (control, permit) = card().allow_once();
        assert_eq!(
            bind(Arc::new(usb_only), &card(), permit).err(),
            Some(Refusal::Unavailable)
        );
        assert_eq!(control.state(), State::Denied);

        let none = FakeBackend {
            catalog: Catalog::default(),
            support: Support::Available,
        };
        assert!(none.catalog().is_empty());
        let (control, permit) = usb().allow_once();
        assert_eq!(
            bind(Arc::new(none), &usb(), permit).err(),
            Some(Refusal::Unavailable)
        );
        assert_eq!(control.state(), State::Denied);
    }

    #[test]
    fn all_three_kinds_move_through_the_lifecycle_with_fake_adapters() {
        for (descriptor, sample) in [
            (usb(), USB_SAMPLE),
            (card(), CARD_SAMPLE),
            (token(), TOKEN_SAMPLE),
        ] {
            let (control, permit) = descriptor.allow_once();
            let mut device = bind(Arc::new(fake()), &descriptor, permit).expect("bound");
            assert_eq!(control.state(), State::Granted);
            assert_eq!(device.exchange(b"read"), Err(Refusal::Revoked));
            assert!(device.announce());
            assert_eq!(control.state(), State::Announced);
            assert!(!device.announce());
            assert_eq!(device.exchange(b"read"), Err(Refusal::Revoked));
            assert!(device.confirm(true));
            assert_eq!(control.state(), State::Open);
            assert_eq!(device.exchange(b"read"), Ok(sample.to_vec()));
            assert_eq!(device.exchange(b"other"), Err(Refusal::Unsupported));
            device.revoke();
            assert_eq!(control.state(), State::Closed);
            assert_eq!(device.exchange(b"read"), Err(Refusal::Revoked));
            assert!(!device.announce());
            assert!(!device.confirm(true));
        }
    }

    #[test]
    fn server_refusal_is_terminal_and_never_serves_requests() {
        for descriptor in [usb(), card(), token()] {
            let (control, permit) = descriptor.allow_once();
            let mut device = bind(Arc::new(fake()), &descriptor, permit).expect("bound");
            assert!(device.announce());
            assert!(!device.confirm(false));
            assert_eq!(control.state(), State::Denied);
            assert_eq!(device.exchange(b"read"), Err(Refusal::Revoked));
            assert!(!device.confirm(true));
            assert!(!device.announce());
        }
    }

    #[test]
    fn revocation_wins_at_every_lifecycle_step() {
        for stage in 0..=2 {
            let (control, permit) = token().allow_once();
            let mut device = bind(Arc::new(fake()), &token(), permit).expect("bound");
            if stage >= 1 {
                assert!(device.announce());
            }
            if stage >= 2 {
                assert!(device.confirm(true));
            }
            control.disconnect();
            assert_eq!(control.state(), State::Closed);
            assert!(!device.announce());
            assert!(!device.confirm(true));
            assert_eq!(device.exchange(b"read"), Err(Refusal::Revoked));
            device.revoke();
            assert_eq!(control.state(), State::Closed);
        }
    }

    #[test]
    fn stale_mismatched_and_reused_permissions_are_refused() {
        let backend = Arc::new(fake());
        let changed = Descriptor::token(3, "Other label", "Synthetic").expect("changed");
        let (control, permit) = token().allow_once();
        assert_eq!(
            bind(backend.clone(), &changed, permit).err(),
            Some(Refusal::Unavailable)
        );
        assert_eq!(control.state(), State::Denied);

        let other = usb();
        let (control, permit) = token().allow_once();
        // A catalog-missing exact descriptor is unavailable before the permit
        // mismatch check; a descriptor in the catalog with another permit
        // reaches the mismatch branch.
        assert_eq!(
            bind(backend.clone(), &other, permit).err(),
            Some(Refusal::Mismatch)
        );
        assert_eq!(control.state(), State::Denied);

        let (control, permit) = card().allow_once();
        permit.close();
        assert_eq!(
            bind(backend.clone(), &card(), permit).err(),
            Some(Refusal::Revoked)
        );
        assert_eq!(control.state(), State::Closed);

        let (first_control, first) = token().allow_once();
        let mut first_device = bind(backend.clone(), &token(), first).expect("first");
        first_device.revoke();
        let (second_control, second) = token().allow_once();
        assert_eq!(second_control.state(), State::Granted);
        let mut second_device = bind(backend, &token(), second).expect("second");
        assert!(second_device.announce());
        assert_eq!(first_control.state(), State::Closed);
        assert_eq!(second_control.state(), State::Announced);
    }

    #[test]
    fn wrong_link_kind_and_dropped_device_are_refused_and_revoked() {
        struct WrongLink;
        impl PeripheralBackend for WrongLink {
            fn support(&self, _: Kind) -> Support {
                Support::Available
            }
            fn catalog(&self) -> Catalog {
                full_catalog()
            }
            fn open(&self, _: &Descriptor, _: &Permit) -> Result<Link, Refusal> {
                Ok(Link::Synthetic(Box::new(FakeLink {
                    kind: Kind::Token,
                    sample: TOKEN_SAMPLE,
                })))
            }
        }
        let (control, permit) = usb().allow_once();
        assert_eq!(
            bind(Arc::new(WrongLink), &usb(), permit).err(),
            Some(Refusal::Mismatch)
        );
        assert_eq!(control.state(), State::Denied);

        let (control, permit) = token().allow_once();
        let device = bind(Arc::new(fake()), &token(), permit).expect("bound");
        assert_eq!(control.state(), State::Granted);
        drop(device);
        assert_eq!(control.state(), State::Closed);
    }

    struct SwitchableReader(Mutex<bool>);

    impl PeripheralBackend for SwitchableReader {
        fn supports_scard(&self) -> bool {
            *self.0.lock().unwrap()
        }
        fn support(&self, _: Kind) -> Support {
            Support::Available
        }
        fn catalog(&self) -> Catalog {
            full_catalog()
        }
        fn open(&self, d: &Descriptor, permit: &Permit) -> Result<Link, Refusal> {
            assert_eq!(d, &card());
            assert_eq!(permit.descriptor(), d);
            struct Unused;
            impl ReaderSource for Unused {
                fn name(&mut self) -> &str {
                    panic!("unsupported reader must never be queried")
                }
            }
            Ok(Link::SmartCard(Box::new(Unused)))
        }
    }

    #[test]
    fn a4_desktop_check_does_not_open_or_reserve_a_reader() {
        let backend = Arc::new(SwitchableReader(Mutex::new(true)));
        let (control, permit) = card().allow_once();
        DesktopBinding::check(backend.as_ref(), &card(), &permit).unwrap();
        assert!(permit.pending());
        *backend.0.lock().unwrap() = false;
        let result = DesktopBinding::prepare(backend.clone(), &card(), permit);
        assert_eq!(result.err(), Some(Refusal::Unsupported));
        assert_eq!(
            control.snapshot(),
            (State::Denied, Some(Refusal::Unsupported))
        );

        *backend.0.lock().unwrap() = true;
        let (control, permit) = card().allow_once();
        DesktopBinding::check(backend.as_ref(), &card(), &permit).unwrap();
        let result = DesktopBinding::prepare_unless(backend.clone(), &card(), permit, || true);
        assert_eq!(result.err(), Some(Refusal::Revoked));
        assert_eq!(control.state(), State::Closed);

        let (control, permit) = card().allow_once();
        DesktopBinding::check(backend.as_ref(), &card(), &permit).unwrap();
        let mut binding = DesktopBinding::prepare(backend, &card(), permit).unwrap();
        assert_eq!(control.state(), State::Granted);
        drop(binding.take_rdpdr().unwrap());
        assert_eq!(control.state(), State::Closed);
    }

    #[test]
    fn standard_reader_without_opt_in_is_not_bound() {
        let backend = Arc::new(SwitchableReader(Mutex::new(false)));
        let offers = negotiate(Some(backend.as_ref()), &PeripheralPolicy::allow_all());
        assert!(!offers.offers(&card()));
        let (control, permit) = card().allow_once();
        assert_eq!(
            bind(backend, &card(), permit).err(),
            Some(Refusal::Unsupported)
        );
        assert_eq!(
            control.snapshot(),
            (State::Denied, Some(Refusal::Unsupported))
        );
    }

    #[test]
    fn desktop_reader_requires_both_opt_in_and_standard_link() {
        struct SyntheticCard {
            advertised: bool,
            opens: Mutex<u32>,
        }
        impl PeripheralBackend for SyntheticCard {
            fn supports_scard(&self) -> bool {
                self.advertised
            }
            fn support(&self, _: Kind) -> Support {
                Support::Available
            }
            fn catalog(&self) -> Catalog {
                full_catalog()
            }
            fn open(&self, d: &Descriptor, permit: &Permit) -> Result<Link, Refusal> {
                *self.opens.lock().unwrap() += 1;
                fake().open(d, permit)
            }
        }
        for advertised in [false, true] {
            let backend = Arc::new(SyntheticCard {
                advertised,
                opens: Mutex::default(),
            });
            let (control, permit) = card().allow_once();
            assert_eq!(
                bind_desktop(backend.clone(), &card(), permit).err(),
                Some(Refusal::Unsupported)
            );
            assert_eq!(control.state(), State::Denied);
            assert_eq!(*backend.opens.lock().unwrap(), u32::from(advertised));
            let (_control, permit) = card().allow_once();
            let mut synthetic = bind(backend, &card(), permit).unwrap();
            assert!(synthetic.announce() && synthetic.confirm(true));
            assert_eq!(synthetic.exchange(b"read"), Ok(CARD_SAMPLE.to_vec()));
        }
    }

    #[test]
    fn standard_reader_losing_opt_in_before_extraction_is_not_returned() {
        let backend = Arc::new(SwitchableReader(Mutex::new(true)));
        let (control, permit) = card().allow_once();
        let link = bind(backend.clone(), &card(), permit).unwrap();
        *backend.0.lock().unwrap() = false;
        assert_eq!(link.into_smart_card().err(), Some(Refusal::Unsupported));
        assert_eq!(
            control.snapshot(),
            (State::Closed, Some(Refusal::Unsupported))
        );
    }

    #[test]
    fn smart_card_link_is_the_only_standard_transport_extracted() {
        struct Source;
        impl ReaderSource for Source {
            fn name(&mut self) -> &str {
                "PTSR Reader"
            }
        }
        struct CardBackend;
        impl PeripheralBackend for CardBackend {
            fn supports_scard(&self) -> bool {
                true
            }
            fn support(&self, _: Kind) -> Support {
                Support::Available
            }
            fn catalog(&self) -> Catalog {
                full_catalog()
            }
            fn open(&self, descriptor: &Descriptor, _: &Permit) -> Result<Link, Refusal> {
                match descriptor.kind() {
                    Kind::SmartCard => Ok(Link::SmartCard(Box::new(Source))),
                    _ => Ok(Link::Synthetic(Box::new(FakeLink {
                        kind: descriptor.kind(),
                        sample: USB_SAMPLE,
                    }))),
                }
            }
        }
        let (control, permit) = card().allow_once();
        let device = bind(Arc::new(CardBackend), &card(), permit).expect("card");
        let (descriptor, permit, mut source) = device.into_smart_card().expect("standard link");
        assert_eq!(descriptor.kind(), Kind::SmartCard);
        assert_eq!(permit.state(), State::Granted);
        assert_eq!(source.name(), "PTSR Reader");
        drop(permit);
        assert_eq!(control.state(), State::Closed);

        let (control, permit) = usb().allow_once();
        let device = bind(Arc::new(CardBackend), &usb(), permit).expect("usb");
        assert_eq!(device.into_smart_card().err(), Some(Refusal::Unsupported));
        assert_eq!(control.state(), State::Denied);
    }

    #[test]
    fn negotiation_reports_backend_transport_policy_and_server_axes_distinctly() {
        let none = negotiate(None, &PeripheralPolicy::allow_all());
        assert_eq!(none.support(Kind::Usb), Support::NoBackend);
        assert_eq!(none.support(Kind::SmartCard), Support::NoBackend);
        assert_eq!(none.support(Kind::Token), Support::NoBackend);

        let no_transport = negotiate(
            Some(&FakeBackend {
                catalog: full_catalog(),
                support: Support::NoTransport,
            }),
            &PeripheralPolicy::allow_all(),
        );
        assert_eq!(no_transport.support(Kind::Usb), Support::NoTransport);
        assert!(no_transport.catalog().is_empty());
        assert!(!no_transport.offers(&usb()));

        let mut policy = PeripheralPolicy::allow_all();
        policy.block(Kind::SmartCard);
        let blocked = provider_offers(Some(&fake()), &policy);
        assert_eq!(blocked.support(Kind::Usb), Support::Available);
        assert_eq!(blocked.support(Kind::SmartCard), Support::PolicyBlocked);
        assert_eq!(blocked.support(Kind::Token), Support::Available);
        assert!(!blocked.offers(&card()));
        assert!(blocked.offers(&usb()));
        assert!(blocked.offers(&token()));

        let desktop = negotiate(Some(&fake()), &policy);
        assert_eq!(desktop.support(Kind::SmartCard), Support::PolicyBlocked);
        assert_eq!(desktop.support(Kind::Usb), Support::NoTransport);
        assert_eq!(desktop.support(Kind::Token), Support::NoTransport);
        assert!(desktop.is_empty());
        let synthetic = negotiate(Some(&fake()), &PeripheralPolicy::allow_all());
        assert_eq!(synthetic.support(Kind::SmartCard), Support::NoTransport);
        assert!(synthetic.is_empty());

        let (control, permit) = usb().allow_once();
        let denied = FakeBackend {
            catalog: full_catalog(),
            support: Support::NoTransport,
        };
        assert_eq!(
            bind(Arc::new(denied), &usb(), permit).err(),
            Some(Refusal::Unsupported)
        );
        assert_eq!(control.refusal(), Some(Refusal::Unsupported));
    }

    #[test]
    fn refusal_reason_survives_on_the_control_observer() {
        let (control, permit) = token().allow_once();
        let mut device = bind(Arc::new(fake()), &token(), permit).expect("bound");
        assert!(device.announce());
        assert!(!device.confirm(false));
        assert_eq!(control.state(), State::Denied);
        assert_eq!(control.refusal(), Some(Refusal::ServerDenied));
        assert!(!device.confirm(true));
        assert_eq!(device.exchange(b"read"), Err(Refusal::Revoked));
        // A withdrawn catalog entry is closed with its reason, not silently open.
        let (control2, permit2) = card().allow_once();
        let mut device2 = bind(Arc::new(fake()), &card(), permit2).expect("bound");
        control2.withdraw(Refusal::Unavailable);
        assert_eq!(control2.state(), State::Closed);
        assert_eq!(control2.refusal(), Some(Refusal::Unavailable));
        assert_eq!(device2.exchange(b"read"), Err(Refusal::Revoked));
    }

    #[test]
    fn two_identical_label_descriptors_keep_counters_separate_and_refuse_replacement() {
        struct CountingBackend {
            catalog: Mutex<Catalog>,
            calls: Mutex<Vec<u32>>,
        }
        impl PeripheralBackend for CountingBackend {
            fn support(&self, _: Kind) -> Support {
                Support::Available
            }
            fn catalog(&self) -> Catalog {
                self.catalog.lock().unwrap().clone()
            }
            fn open(&self, descriptor: &Descriptor, _: &Permit) -> Result<Link, Refusal> {
                self.calls.lock().unwrap().push(descriptor.id());
                let sample = match descriptor.kind() {
                    Kind::Usb => USB_SAMPLE,
                    Kind::SmartCard => CARD_SAMPLE,
                    Kind::Token => TOKEN_SAMPLE,
                };
                Ok(Link::Synthetic(Box::new(FakeLink {
                    kind: descriptor.kind(),
                    sample,
                })))
            }
        }
        let r1 = Descriptor::smart_card(1, "Shared reader", "PTSR Reader").unwrap();
        let r2 = Descriptor::smart_card(2, "Shared reader", "PTSR Reader").unwrap();
        let backend = Arc::new(CountingBackend {
            catalog: Mutex::new(Catalog::new(KindSet::all(), vec![r1.clone(), r2.clone()])),
            calls: Mutex::new(Vec::new()),
        });
        let (c1, p1) = r1.allow_once();
        let (c2, p2) = r2.allow_once();
        let mut d1 = bind(backend.clone(), &r1, p1).expect("r1");
        let mut d2 = bind(backend.clone(), &r2, p2).expect("r2");
        assert_eq!(*backend.calls.lock().unwrap(), vec![1, 2]);
        assert!(d1.announce() && d2.announce());
        assert!(d1.confirm(true) && d2.confirm(true));
        assert_eq!(c1.state(), State::Open);
        assert_eq!(c2.state(), State::Open);
        // Revoking R1 never touches R2 or increases its counter.
        c1.disconnect();
        assert_eq!(c1.state(), State::Closed);
        assert_eq!(c2.state(), State::Open);
        assert_eq!(d2.exchange(b"read"), Ok(CARD_SAMPLE.to_vec()));
        assert_eq!(*backend.calls.lock().unwrap(), vec![1, 2]);

        // Replacing R1 while a new permission waits makes the old descriptor
        // stale without calling the adapter; the replacement is a new exact
        // descriptor and a fresh consent.
        let replaced = Descriptor::smart_card(1, "Shared reader", "Other Reader").unwrap();
        *backend.catalog.lock().unwrap() =
            Catalog::new(KindSet::all(), vec![replaced.clone(), r2.clone()]);
        let (old_control, old_permit) = r1.allow_once();
        assert_eq!(
            bind(backend.clone(), &r1, old_permit).err(),
            Some(Refusal::Unavailable)
        );
        assert_eq!(old_control.refusal(), Some(Refusal::Unavailable));
        assert_eq!(*backend.calls.lock().unwrap(), vec![1, 2]);
        let (new_control, new_permit) = replaced.allow_once();
        let mut fresh = bind(backend.clone(), &replaced, new_permit).expect("replaced");
        assert_eq!(*backend.calls.lock().unwrap(), vec![1, 2, 1]);
        assert!(fresh.announce());
        assert_eq!(new_control.state(), State::Announced);
        assert_eq!(c2.state(), State::Open);
    }

    struct LiveBackend {
        catalog: Mutex<Catalog>,
        disabled: Mutex<Option<Kind>>,
        reads: Arc<Mutex<Vec<u32>>>,
        finish: Mutex<Option<Arc<Control>>>,
    }

    impl LiveBackend {
        fn new(catalog: Catalog) -> Self {
            Self {
                catalog: Mutex::new(catalog),
                disabled: Mutex::default(),
                reads: Arc::default(),
                finish: Mutex::default(),
            }
        }

        fn connect(self: &Arc<Self>, d: &Descriptor) -> (Control, Redirected) {
            let (control, permit) = d.allow_once();
            let mut device = bind(self.clone(), d, permit).unwrap();
            assert!(device.announce() && device.confirm(true));
            (control, device)
        }
    }

    impl PeripheralBackend for LiveBackend {
        fn support(&self, kind: Kind) -> Support {
            if *self.disabled.lock().unwrap() == Some(kind) {
                Support::NoTransport
            } else {
                Support::Available
            }
        }

        fn catalog(&self) -> Catalog {
            self.catalog.lock().unwrap().clone()
        }

        fn open(&self, d: &Descriptor, permit: &Permit) -> Result<Link, Refusal> {
            if permit.descriptor() != d || !self.present(d) {
                return Err(Refusal::Mismatch);
            }
            Ok(Link::Synthetic(Box::new(RecordedLink {
                chosen: d.clone(),
                reads: self.reads.clone(),
                finish: self.finish.lock().unwrap().take(),
            })))
        }
    }

    struct RecordedLink {
        chosen: Descriptor,
        reads: Arc<Mutex<Vec<u32>>>,
        finish: Option<Arc<Control>>,
    }

    impl SyntheticLink for RecordedLink {
        fn kind(&self) -> Kind {
            self.chosen.kind()
        }

        fn exchange(&mut self, request: &[u8]) -> Result<Vec<u8>, Refusal> {
            assert_eq!(request, b"read");
            self.reads.lock().unwrap().push(self.chosen.id());
            if let Some(control) = self.finish.take() {
                control.finish();
            }
            Ok(self.chosen.id().to_le_bytes().to_vec())
        }
    }

    #[test]
    fn synthetic_removal_stops_only_the_exact_open_instance() {
        for (first, second) in [
            (
                usb(),
                Descriptor::usb(9, "USB TEST-01", 0x1d6b, 0x0104, 0x09).unwrap(),
            ),
            (
                token(),
                Descriptor::token(9, "Test token", "Synthetic").unwrap(),
            ),
            (
                card(),
                Descriptor::smart_card(9, "PTSR reader", "PTSR Reader").unwrap(),
            ),
        ] {
            let both = Catalog::new(KindSet::all(), vec![first.clone(), second.clone()]);
            let backend = Arc::new(LiveBackend::new(both.clone()));
            let (a, mut left) = backend.connect(&first);
            let (b, mut right) = backend.connect(&second);
            let tag = first.id().to_le_bytes().to_vec();
            assert_eq!(left.exchange(b"read"), Ok(tag.clone()));
            let other = second.id().to_le_bytes().to_vec();
            assert_eq!(right.exchange(b"read"), Ok(other.clone()));
            *backend.catalog.lock().unwrap() = Catalog::new(KindSet::all(), vec![second]);
            assert_eq!(left.exchange(b"read"), Err(Refusal::Revoked));
            assert_eq!(a.snapshot(), (State::Closed, Some(Refusal::Unavailable)));
            assert_eq!(right.exchange(b"read"), Ok(other));
            assert_eq!(b.state(), State::Open);
            *backend.catalog.lock().unwrap() = both;
            assert_eq!(left.exchange(b"read"), Err(Refusal::Revoked));
            assert_eq!(*backend.reads.lock().unwrap(), [first.id(), 9, 9]);
            let (_fresh, mut replacement) = backend.connect(&first);
            assert_eq!(replacement.exchange(b"read"), Ok(tag));
        }
    }

    #[test]
    fn synthetic_support_loss_is_terminal_before_the_next_read() {
        let backend = Arc::new(LiveBackend::new(full_catalog()));
        let (control, mut link) = backend.connect(&token());
        *backend.disabled.lock().unwrap() = Some(Kind::Token);
        assert_eq!(
            control.snapshot(),
            (State::Closed, Some(Refusal::Unsupported))
        );
        *backend.disabled.lock().unwrap() = None;
        assert_eq!(link.exchange(b"read"), Err(Refusal::Revoked));
        assert!(backend.reads.lock().unwrap().is_empty());
    }

    #[test]
    fn synthetic_finish_inside_exchange_discards_current_and_later_replies() {
        let backend = Arc::new(LiveBackend::new(full_catalog()));
        let (control, permit) = usb().allow_once();
        let control = Arc::new(control);
        *backend.finish.lock().unwrap() = Some(control.clone());
        let mut link = bind(backend.clone(), &usb(), permit).unwrap();
        assert!(link.announce() && link.confirm(true));
        assert_eq!(link.exchange(b"read"), Err(Refusal::Revoked));
        assert_eq!(control.state(), State::Closed);
        assert_eq!(link.exchange(b"read"), Err(Refusal::Revoked));
        assert_eq!(*backend.reads.lock().unwrap(), [usb().id()]);
    }

    #[test]
    fn adapter_error_is_a_distinct_visible_refusal() {
        struct Failing;
        impl PeripheralBackend for Failing {
            fn support(&self, _: Kind) -> Support {
                Support::Available
            }
            fn catalog(&self) -> Catalog {
                full_catalog()
            }
            fn open(&self, _: &Descriptor, _: &Permit) -> Result<Link, Refusal> {
                Err(Refusal::AdapterError)
            }
        }
        let (control, permit) = token().allow_once();
        assert_eq!(
            bind(Arc::new(Failing), &token(), permit).err(),
            Some(Refusal::AdapterError)
        );
        assert_eq!(control.state(), State::Denied);
        assert_eq!(control.refusal(), Some(Refusal::AdapterError));
    }
}

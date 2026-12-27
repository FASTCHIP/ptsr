use super::*;
use crate::session::peripheral::{DesktopBinding, bind_usb, negotiate};
use crate::session::urbdrc::fixture::{Read, Transfer};
use ptsr_model::rdp::peripheral::{KindSet, State};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

struct Base;
impl PeripheralBackend for Base {
    fn support(&self, _: Kind) -> Support {
        Support::Available
    }
    fn catalog(&self) -> Catalog {
        Catalog::new(KindSet::all(), vec![Descriptor::ep0_fixture(1).unwrap()])
    }
    fn open(&self, _: &Descriptor, _: &Permit) -> Result<Link, Refusal> {
        panic!("USB must not go through the generic adapter")
    }
}

struct Idle;
impl Endpoint for Idle {
    fn active_configuration(&self) -> Option<Vec<u8>> {
        Some(vec![1])
    }

    fn read(&self, _: Read) -> Transfer {
        panic!("unexpected transfer before DVC negotiation")
    }
}

fn catalog() -> Arc<UsbCatalog> {
    Arc::new(UsbCatalog {
        base: Arc::new(Base),
        policy: PeripheralPolicy::allow_all(),
        inventory: Mutex::default(),
        publication: Mutex::new(()),
        changed: OnceLock::new(),
    })
}

fn apply(catalog: &UsbCatalog, changes: Vec<Change>) -> bool {
    let mut dirty = false;
    let mut events = changes.into_iter();
    assert!(catalog.drain(&mut dirty, || {
        events
            .next()
            .map_or(Poll::Pending, |c| Poll::Ready(Some(c)))
    }));
    catalog.notify(&mut dirty);
    dirty
}

#[test]
#[cfg(debug_assertions)]
fn d6_probe_and_normal_listener_cannot_cross() {
    use crate::session::{auth, urbdrc::probe};
    use ironrdp_svc::SvcProcessor;

    let inert = probe::catalog(Arc::new(Base), Arc::default());
    let list = inert.catalog();
    let chosen = &list.devices()[0];
    let (_control, permit) = chosen.allow_once();
    let usb = bind_usb(inert.as_ref(), chosen, permit).unwrap();
    let mut normal = auth::dynamic_channels();
    assert_eq!(usb.attach(&mut normal), Err(Refusal::Mismatch));
    let denied = normal.process(b"\x10\x07URBDRC\0").unwrap();
    assert_eq!(
        denied.last().unwrap().encode_unframed_pdu().unwrap(),
        [16, 7, 1, 0, 0, 192]
    );

    let regular = catalog();
    let open: Open = Arc::new(|_| Ok(Box::new(Idle)));
    apply(&regular, vec![Change(Key::Test(1), Some((false, open)))]);
    let list = regular.catalog();
    let selected = &list.devices()[0];
    let (_other, permit) = selected.allow_once();
    let link = bind_usb(regular.as_ref(), selected, permit).unwrap();
    assert_eq!(
        probe::Receiver::shared().stage.attach_usb(link),
        Err(Refusal::Mismatch)
    );
}

#[test]
fn d6_stop_suppresses_late_hotplug_and_notification() {
    let catalog = catalog();
    let device = || {
        Change(
            Key::Test(1),
            Some((false, Arc::new(|_| Ok(Box::new(Idle))))),
        )
    };
    apply(&catalog, vec![device()]);
    let prior = catalog.catalog().devices()[0].clone();
    catalog.subscribe(|| panic!("a stale event escaped the stopped watch"));
    catalog.stop_discovery();
    assert!(!catalog.present(&prior));
    let mut dirty = true;
    catalog.notify(&mut dirty);
    assert!(!dirty);
    assert!(!catalog.drain(&mut dirty, || Poll::Ready(Some(device()))));
    assert!(catalog.catalog().devices().is_empty());
}

#[test]
fn d6_hotplug_generation_neighbor_and_loss_of_watch() {
    let catalog = catalog();
    let policy = catalog.policy;
    let (tx, rx) = mpsc::sync_channel(1);
    let weak = Arc::downgrade(&catalog);
    catalog.subscribe(move || {
        let owner = weak.upgrade().unwrap();
        tx.try_send(negotiate(Some(owner.as_ref()), &policy).for_desktop())
            .is_ok()
    });
    let count = Arc::new(AtomicUsize::new(0));
    let arrivals = |id| {
        let calls = count.clone();
        Change(
            Key::Test(id),
            Some((
                false,
                Arc::new(move |_| {
                    calls.fetch_add(1, Ordering::Relaxed);
                    Ok(Box::new(Idle))
                }),
            )),
        )
    };
    assert!(!apply(&catalog, vec![arrivals(1), arrivals(2)]));
    let offers = rx.try_recv().unwrap();
    let [a, b] = offers.catalog().devices() else {
        panic!("expected two USB instances only")
    };
    assert_eq!(a.name(), b.name());
    assert_ne!(a.id(), b.id());
    let (first, permit) = a.allow_once();
    let (neighbor, other) = b.allow_once();
    assert_eq!(count.load(Ordering::Relaxed), 0);
    let mut one = DesktopBinding::prepare(catalog.clone(), a, permit).unwrap();
    assert!(one.take_rdpdr().is_none());
    let two = bind_usb(catalog.as_ref(), b, other).unwrap();
    assert_eq!(count.load(Ordering::Relaxed), 2);
    assert!(!apply(&catalog, vec![arrivals(1)]));
    assert_eq!(first.refusal(), Some(Refusal::Unavailable));
    assert_eq!(neighbor.state(), State::Granted);
    let (_observer, stale) = a.allow_once();
    assert!(matches!(
        bind_usb(catalog.as_ref(), a, stale),
        Err(Refusal::Unavailable)
    ));
    assert_eq!(count.load(Ordering::Relaxed), 2);
    // Queue full: presence still changes immediately, retry the latest snapshot.
    let mut dirty = apply(&catalog, vec![Change(Key::Test(2), None)]);
    assert!(dirty);
    assert_eq!(neighbor.refusal(), Some(Refusal::Unavailable));
    let replaced = rx.try_recv().unwrap();
    assert!(replaced.offers(b) && !replaced.offers(a));
    catalog.notify(&mut dirty);
    assert!(!dirty);
    let latest = rx.try_recv().unwrap();
    let [new] = latest.catalog().devices() else {
        panic!("replacement alone")
    };
    assert_ne!(new, a);
    assert_eq!(new.name(), a.name());
    let (active, permit) = new.allow_once();
    let fresh = bind_usb(catalog.as_ref(), new, permit).unwrap();
    assert!(!catalog.drain(&mut dirty, || Poll::Ready(None)));
    catalog.notify(&mut dirty);
    assert_eq!(active.state(), State::Closed);
    assert_eq!(
        rx.try_recv().unwrap().support(Kind::Usb),
        Support::NoTransport
    );
    drop((one, two, fresh));
}

#[test]
fn d6_missing_transport_policy_and_revoked_before_issue() {
    let catalog = catalog();
    let mut policy = catalog.policy;
    let d = Descriptor::ep0_fixture(1).unwrap();
    assert_eq!(
        negotiate(Some(&Base), &policy).support(Kind::Usb),
        Support::NoTransport
    );
    let (control, permit) = d.allow_once();
    assert!(matches!(
        bind_usb(&Base, &d, permit),
        Err(Refusal::Unsupported)
    ));
    assert_eq!(control.refusal(), Some(Refusal::Unsupported));
    let never: Open = Arc::new(|_| panic!("revoked grant opened"));
    apply(&catalog, vec![Change(Key::Test(1), Some((false, never)))]);
    policy.block(Kind::Usb);
    let blocked = negotiate(Some(catalog.as_ref()), &policy);
    assert_eq!(blocked.support(Kind::Usb), Support::PolicyBlocked);
    assert!(blocked.is_empty());
    let devices = catalog.catalog();
    let d = &devices.devices()[0];
    let (control, permit) = d.allow_once();
    control.finish();
    assert!(matches!(
        bind_usb(catalog.as_ref(), d, permit),
        Err(Refusal::Revoked)
    ));
}

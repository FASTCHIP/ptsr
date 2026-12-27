//! Opt-in provider. The watch owns no grant, and the snapshot owns no open device.
use super::{Endpoint, FixtureSlot, Generation, UsbDvc, bind, fixture, next_id};
use crate::session::peripheral::{Link, PeripheralBackend};
use futures_core::Stream;
use nusb::hotplug::HotplugEvent;
use nusb::{DeviceId, DeviceInfo, MaybeFuture};
use ptsr_model::rdp::peripheral::{
    Catalog, Descriptor, Kind, PeripheralPolicy, Permit, Refusal, Support,
};
use std::num::NonZeroU128;
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Wake, Waker};
use std::thread;
use std::time::Duration;

#[cfg(test)]
mod tests;

type Open = Arc<dyn Fn(&Permit) -> Result<Box<dyn Endpoint>, Refusal> + Send + Sync>;

#[derive(PartialEq)]
enum Key {
    Device(DeviceId),
    #[cfg(debug_assertions)]
    Inert,
    #[cfg(test)]
    Test(u8),
}

struct Entry {
    key: Key,
    descriptor: Descriptor,
    slot: FixtureSlot,
    open: Open,
}

#[derive(Default)]
struct Inventory {
    cancelled: bool,
    online: bool,
    entries: Vec<Entry>,
}

struct Change(Key, Option<(bool, Open)>);

impl Change {
    fn connected(info: DeviceInfo) -> Self {
        let key = Key::Device(info.id());
        let bulk = info.product_id() == 2;
        let open = fixture::candidate(&info)
            .then(|| Arc::new(move |p: &Permit| fixture::open(info.clone(), p)) as Open);
        Self(key, open.map(|o| (bulk, o)))
    }
}

impl Inventory {
    fn update(&mut self, Change(key, open): Change) -> bool {
        // Never deduplicate a connection by name, address or even DeviceId.
        // Dropping the old slot first withdraws its generation on both halves.
        let before = self.entries.len();
        self.entries.retain(|entry| entry.key != key);
        if let Some((bulk, open)) = open
            && let Some(descriptor) = next_id().and_then(if bulk {
                Descriptor::bulk_pair
            } else {
                fixture::descriptor
            })
        {
            let mut slot = FixtureSlot::default();
            slot.replace();
            self.entries.push(Entry {
                key,
                descriptor,
                slot,
                open,
            });
            return true;
        }
        before != self.entries.len()
    }

    fn stop(&mut self) {
        self.entries.clear();
        self.online = false;
    }
}

struct Signal(thread::Thread);
impl Wake for Signal {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

pub struct UsbCatalog {
    base: Arc<dyn PeripheralBackend>,
    policy: PeripheralPolicy,
    inventory: Mutex<Inventory>,
    publication: Mutex<()>,
    changed: OnceLock<Box<dyn Fn() -> bool + Send + Sync>>,
}

// Even unexpected termination of the event source invalidates every slot.
struct WatchLifetime(std::sync::Weak<UsbCatalog>);

impl Drop for WatchLifetime {
    fn drop(&mut self) {
        if let Some(catalog) = self.0.upgrade() {
            catalog
                .inventory
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stop();
        }
    }
}

impl UsbCatalog {
    #[cfg(debug_assertions)]
    pub(super) fn inert(base: Arc<dyn PeripheralBackend>, endpoint: Open) -> Arc<Self> {
        let mut inventory = Inventory::default();
        inventory.update(Change(Key::Inert, Some((false, endpoint))));
        inventory.online = true;
        Arc::new(Self {
            base,
            policy: PeripheralPolicy::default(),
            inventory: Mutex::new(inventory),
            publication: Mutex::default(),
            changed: OnceLock::new(),
        })
    }

    /// A failed subscription or initial snapshot never becomes an offer.
    /// This is a blocking constructor, not a UI or normal startup action.
    pub fn watch(
        base: Arc<dyn PeripheralBackend>,
        policy: PeripheralPolicy,
    ) -> Result<Arc<Self>, Refusal> {
        if policy.blocked(Kind::Usb) {
            return Err(Refusal::Policy);
        }
        let mut watch = Box::pin(nusb::watch_devices().map_err(|_| Refusal::Unsupported)?);
        let mut inventory = Inventory::default();
        for info in nusb::list_devices()
            .wait()
            .map_err(|_| Refusal::Unavailable)?
        {
            inventory.update(Change::connected(info));
        }
        let catalog = Arc::new(Self {
            base,
            policy,
            inventory: Mutex::new(inventory),
            publication: Mutex::new(()),
            changed: OnceLock::new(),
        });
        let owner = Arc::downgrade(&catalog);
        thread::Builder::new()
            .spawn(move || {
                let _lifetime = WatchLifetime(owner.clone());
                let waker = Waker::from(Arc::new(Signal(thread::current())));
                let mut cx = Context::from_waker(&waker);
                let mut dirty = true;
                let mut online = true;
                while let Some(catalog) = owner.upgrade() {
                    if online {
                        online = catalog.drain(&mut dirty, || {
                            watch.as_mut().poll_next(&mut cx).map(|event| {
                                event.map(|event| match event {
                                    HotplugEvent::Connected(info) => Change::connected(info),
                                    HotplugEvent::Disconnected(id) => Change(Key::Device(id), None),
                                })
                            })
                        });
                    }
                    catalog.notify(&mut dirty);
                    drop(catalog);
                    if !online && !dirty {
                        break;
                    }
                    thread::park_timeout(Duration::from_millis(100));
                }
            })
            .map_err(|_| Refusal::AdapterError)?;
        Ok(catalog)
    }

    // Drain events racing the snapshot before exposing any row. WinUSB can
    // probe on poll, so keep that outside the inventory lock.
    fn drain(&self, dirty: &mut bool, mut next: impl FnMut() -> Poll<Option<Change>>) -> bool {
        loop {
            let event = next();
            let mut state = self.inventory.lock().expect("USB inventory");
            if state.cancelled {
                *dirty = false;
                return false;
            }
            match event {
                Poll::Ready(Some(change)) => *dirty |= state.update(change),
                Poll::Ready(None) => {
                    state.stop();
                    *dirty = true;
                    return false;
                }
                Poll::Pending => {
                    state.online = true;
                    return true;
                }
            }
        }
    }

    /// Stop the watcher and invalidate every instance before replying to the UI.
    /// A pane can keep the backend alive after the controller drops its handle.
    pub fn stop_discovery(&self) {
        self.publish(|| {
            let mut state = self.inventory.lock().unwrap_or_else(|e| e.into_inner());
            state.cancelled = true;
            state.stop();
        });
    }

    fn notify(&self, dirty: &mut bool) {
        if *dirty
            && let Some(send) = self.changed.get()
            && let Ok(_guard) = self.publication.try_lock()
        {
            let stopped = self.inventory.lock().map_or(true, |state| state.cancelled);
            *dirty = !stopped && !send();
        }
    }

    /// Order explicit query snapshots with push notifications. The watch never
    /// waits for this lock; a slow consumer cannot delay slot withdrawal.
    pub fn publish<T>(&self, send: impl FnOnce() -> T) -> T {
        let _guard = self.publication.lock().unwrap_or_else(|e| e.into_inner());
        send()
    }

    /// One controller per provider. Return false on a full event queue;
    /// notification is coalesced and retried without blocking removal.
    pub fn subscribe(&self, send: impl Fn() -> bool + Send + Sync + 'static) {
        let _ = self.changed.set(Box::new(send));
    }

    pub(in crate::session) fn prepare(
        &self,
        chosen: &Descriptor,
        permit: Permit,
        cancelled: impl FnOnce() -> bool,
    ) -> Result<UsbDvc, Refusal> {
        let selection = self.inventory.lock().ok().and_then(|state| {
            let entry = state.entries.iter().find(|e| &e.descriptor == chosen)?;
            let generation = Generation {
                current: entry.slot.current.clone()?,
                selected: 1,
                container: NonZeroU128::new(
                    0x50545352_4550_4030_8000_000000000000 | u128::from(chosen.id()),
                )?,
            };
            Some((generation, entry.open.clone()))
        });
        let Some((generation, open)) = selection else {
            permit.deny_with(Refusal::Unavailable);
            return Err(Refusal::Unavailable);
        };
        // No inventory lock across open, claim, preflight or a transfer.
        bind(&self.policy, permit, chosen.clone(), generation, |p| {
            if cancelled() || !p.pending() {
                p.close();
                return Err(Refusal::Revoked);
            }
            // bind rechecks presence on success. On failure, observe any withdrawal
            // during the claim before a late adapter error can become terminal.
            match open(p) {
                Err(_) if !p.pending() => Err(p.refusal().unwrap_or(Refusal::Revoked)),
                result => result,
            }
        })
    }
}

impl PeripheralBackend for UsbCatalog {
    fn allows_usb_discovery(&self) -> bool {
        self.base.allows_usb_discovery()
    }

    fn usb_catalog(&self) -> Option<&Self> {
        Some(self)
    }

    fn supports_scard(&self) -> bool {
        self.base.supports_scard()
    }

    fn support(&self, kind: Kind) -> Support {
        if kind != Kind::Usb {
            return self.base.support(kind);
        }
        if self.policy.blocked(kind) {
            Support::PolicyBlocked
        } else if self.inventory.lock().is_ok_and(|s| s.online) {
            Support::Available
        } else {
            Support::NoTransport
        }
    }

    fn catalog(&self) -> Catalog {
        let base = self.base.catalog();
        let mut devices: Vec<_> = base
            .devices()
            .iter()
            .filter(|d| d.kind() != Kind::Usb)
            .cloned()
            .collect();
        let mut kinds = base.kinds();
        if let Ok(state) = self.inventory.lock()
            && state.online
        {
            kinds.insert(Kind::Usb);
            devices.extend(state.entries.iter().map(|e| e.descriptor.clone()));
        }
        Catalog::new(kinds, devices)
    }

    fn present(&self, descriptor: &Descriptor) -> bool {
        if descriptor.kind() != Kind::Usb {
            return self.base.present(descriptor);
        }
        self.inventory.lock().is_ok_and(|state| {
            state.online && state.entries.iter().any(|e| &e.descriptor == descriptor)
        })
    }

    fn open(&self, descriptor: &Descriptor, permit: &Permit) -> Result<Link, Refusal> {
        if descriptor.kind() == Kind::Usb {
            return Err(Refusal::Unsupported);
        }
        self.base.open(descriptor, permit)
    }
}

#[cfg(all(test, debug_assertions))]
#[test]
fn a4_cancelled_usb_claim_never_enters_endpoint_factory() {
    use crate::session::peripheral::DesktopBinding;
    use ptsr_model::rdp::peripheral::State;

    struct Empty;
    impl PeripheralBackend for Empty {
        fn support(&self, _: Kind) -> Support {
            Support::NoTransport
        }
        fn catalog(&self) -> Catalog {
            Catalog::default()
        }
        fn open(&self, _: &Descriptor, _: &Permit) -> Result<Link, Refusal> {
            panic!("generic adapter called for USB")
        }
    }
    let catalog = UsbCatalog::inert(Arc::new(Empty), Arc::new(|_| panic!("USB opened")));
    let list = catalog.catalog();
    let selected = &list.devices()[0];
    let (control, permit) = selected.allow_once();
    DesktopBinding::check(catalog.as_ref(), selected, &permit).unwrap();
    assert_eq!(control.state(), State::Granted);
    let binding = DesktopBinding::prepare_unless(catalog.clone(), selected, permit, || true);
    assert_eq!(binding.err(), Some(Refusal::Revoked));
    assert_eq!(control.state(), State::Closed);
    let (control, permit) = selected.allow_once();
    DesktopBinding::check(catalog.as_ref(), selected, &permit).unwrap();
    catalog.stop_discovery();
    assert!(DesktopBinding::prepare(catalog, selected, permit).is_err());
    assert_eq!(control.state(), State::Denied);
}

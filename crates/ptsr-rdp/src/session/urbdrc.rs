//! Opt-in MS-RDPEUSB lab transport on the desktop's shared DRDYNVC.
//! Read-only EP0 and an independently selected fixed bulk IN/OUT pair.
mod bulk;
mod catalog;
pub use catalog::UsbCatalog;
mod fixture;
#[cfg(debug_assertions)]
#[doc(hidden)]
pub mod probe;
#[cfg(test)]
#[path = "urbdrc_tests.rs"]
pub(super) mod tests;
mod wire;

use std::num::NonZeroU128;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use ironrdp_dvc::{
    DrdynvcClient, DvcChannelListener, DvcClientProcessor, DvcMessage, DvcProcessor,
    encode_dvc_messages,
};
use ironrdp_pdu::PduResult;
use ironrdp_svc::{ChannelFlags, SvcMessage};
use ptsr_model::rdp::peripheral::{Descriptor, Kind, PeripheralPolicy, Permit, Refusal, State};

use fixture::{Endpoint, Read, Transfer};
use wire::{DEVICE_ID, PROXY, packet};

/// Single selection owner. The catalog must call `withdraw` on removal.
/// A replacement gets a fresh token even if all descriptors match.
#[derive(Default)]
pub struct FixtureSlot {
    current: Option<Arc<AtomicU64>>,
}

impl FixtureSlot {
    pub fn withdraw(&mut self) {
        if let Some(token) = self.current.take() {
            token.store(0, Ordering::Release);
        }
    }

    fn replace(&mut self) -> Arc<AtomicU64> {
        self.withdraw();
        let token = Arc::new(AtomicU64::new(1));
        self.current = Some(token.clone());
        token
    }

    /// Receives an explicitly chosen record, never scans the bus.
    pub fn select(&mut self, info: nusb::DeviceInfo, container: NonZeroU128) -> Option<Selection> {
        Selection::new(info, self.replace(), 1, container)
    }
}

impl Drop for FixtureSlot {
    fn drop(&mut self) {
        self.withdraw();
    }
}

pub struct Selection {
    info: nusb::DeviceInfo,
    descriptor: Descriptor,
    generation: Generation,
}

struct Generation {
    current: Arc<AtomicU64>,
    selected: u64,
    container: NonZeroU128,
}

fn next_id() -> Option<u32> {
    // Leave the low range for other providers (including the preview reader).
    static NEXT: Mutex<u32> = Mutex::new(0x8000_0000);
    let mut next = NEXT.lock().ok()?;
    let id = *next;
    *next = id.checked_add(1)?;
    Some(id)
}

impl Selection {
    /// `container` is a unique, non-secret GUID assigned to this fixture.
    /// Does not open, claim or enumerate anything.
    fn new(
        info: nusb::DeviceInfo,
        current: Arc<AtomicU64>,
        selected: u64,
        container: NonZeroU128,
    ) -> Option<Self> {
        if !fixture::candidate(&info) || current.load(Ordering::Acquire) != selected {
            return None;
        }
        let id = next_id()?;
        let descriptor = if info.product_id() == 2 {
            Descriptor::bulk_pair(id)?
        } else {
            fixture::descriptor(id)?
        };
        Some(Self {
            info,
            descriptor,
            generation: Generation {
                current,
                selected,
                container,
            },
        })
    }

    pub fn descriptor(&self) -> &Descriptor {
        &self.descriptor
    }

    /// Call only after explicit one-shot consent. Opening and claiming the
    /// selected interface can block; do not call from a desktop event loop.
    pub fn bind(self, policy: &PeripheralPolicy, permit: Permit) -> Result<UsbDvc, Refusal> {
        bind(policy, permit, self.descriptor, self.generation, |permit| {
            fixture::open(self.info, permit)
        })
    }
}

fn bind(
    policy: &PeripheralPolicy,
    permit: Permit,
    descriptor: Descriptor,
    generation: Generation,
    open: impl FnOnce(&Permit) -> Result<Box<dyn Endpoint>, Refusal>,
) -> Result<UsbDvc, Refusal> {
    let reject = |reason| {
        permit.deny_with(reason);
        reason
    };
    if policy.blocked(Kind::Usb) {
        return Err(reject(Refusal::Policy));
    }
    let bulk = Descriptor::bulk_pair(descriptor.id()).as_ref() == Some(&descriptor);
    if permit.descriptor() != &descriptor
        || (!bulk && fixture::descriptor(descriptor.id()) != Some(descriptor))
    {
        return Err(reject(Refusal::Mismatch));
    }
    if !permit
        .track_presence(move |_| generation.current.load(Ordering::Acquire) == generation.selected)
    {
        return Err(reject(Refusal::Revoked));
    }
    let endpoint = open(&permit).map_err(reject)?;
    if !permit.pending() {
        return Err(Refusal::Revoked);
    }
    // Cached descriptors alone do not prove that the claimed EP0 works.
    let active = endpoint.active_configuration();
    if !permit.pending() {
        return Err(Refusal::Revoked);
    }
    match active.as_deref() {
        Some([1]) => {}
        Some(_) => return Err(reject(Refusal::Mismatch)),
        None => return Err(reject(Refusal::AdapterError)),
    }
    let shared = Shared(Arc::new(Mutex::new(Link {
        permit,
        endpoint: Some(endpoint),
        bulk,
        configured: false,
        container: generation.container,
        control: None,
        device: None,
        requested: false,
        callback: None,
        pending: None,
        draining: None,
        reply: None,
    })));
    Ok(UsbDvc {
        shared,
        #[cfg(debug_assertions)]
        probe_target: false,
    })
}

/// A bound one-shot grant, consumed by Desktop::attach_usb.
pub struct UsbDvc {
    shared: Shared,
    // Set by the stage owner, never by the caller supplying a binding.
    #[cfg(debug_assertions)]
    pub(super) probe_target: bool,
}

impl Drop for UsbDvc {
    fn drop(&mut self) {
        self.shared.lock().stop();
    }
}

struct Batch {
    messages: Vec<SvcMessage>,
    closing: bool,
}

impl UsbDvc {
    pub(super) fn attach(&self, client: &mut DrdynvcClient) -> Result<(), Refusal> {
        let link = self.shared.lock();
        if !link.permit.pending() {
            return Err(Refusal::Revoked);
        }
        #[cfg(debug_assertions)]
        if !link
            .endpoint
            .as_ref()
            .is_some_and(|e| e.probe_only() == self.probe_target)
        {
            return Err(Refusal::Mismatch);
        }
        drop(link);
        client.attach_listener(self.shared.clone());
        Ok(())
    }

    // Called after encoding, immediately before the synchronous wire write.
    // Only the two channel CLOSEs are allowed to survive revocation.
    fn deliver<T>(&self, closing: bool, write: impl FnOnce() -> T) -> Option<T> {
        (closing || self.shared.lock().live()).then(write)
    }

    /// Returns true when the desktop must release this binding.
    pub(super) fn pump(
        &self,
        stage: &mut super::ActiveStage,
        write: impl FnOnce(&[u8]) -> Result<(), super::Failure>,
    ) -> Result<bool, super::Failure> {
        let Some(dynamic) = stage.get_svc_processor_mut::<DrdynvcClient>() else {
            self.shared.lock().stop();
            return Ok(true);
        };
        let batch = self.tick(dynamic).map_err(|_| super::Failure::Transport)?;
        if !batch.messages.is_empty() {
            let bytes = stage
                .encode_dvc_messages(batch.messages)
                .map_err(|_| super::Failure::Transport)?;
            if let Some(result) = self.deliver(batch.closing, || write(&bytes)) {
                result.inspect_err(|_| self.shared.lock().stop())?;
            }
        }
        Ok(batch.closing)
    }

    fn tick(&self, client: &mut DrdynvcClient) -> PduResult<Batch> {
        let mut link = self.shared.lock();
        let mut out = Vec::new();
        if link.live()
            && let Some((id, messages)) = link
                .reply
                .take()
                .or_else(|| link.poll().map(|(id, message)| (id, vec![message])))
        {
            out = encode_dvc_messages(id, messages, ChannelFlags::empty())
                .map_err(|e| ironrdp_pdu::encode_err!(e))?;
        }
        if link.live() {
            return Ok(Batch {
                messages: out,
                closing: false,
            });
        }
        let ids = [link.device, link.control];
        // Drop the guard before IronRDP calls back into Channel::close.
        drop(link);
        let mut messages = Vec::new();
        for id in ids.into_iter().flatten() {
            if client
                .get_dvc_by_channel_id::<Channel>(id)
                .is_some_and(|c| Arc::ptr_eq(&c.processor().shared.0, &self.shared.0))
            {
                messages.extend(client.close_channel(id));
            }
        }
        Ok(Batch {
            messages,
            closing: true,
        })
    }
}

#[derive(Clone)]
struct Shared(Arc<Mutex<Link>>);

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Link> {
        self.0.lock().expect("USB link poisoned")
    }
}

struct Link {
    permit: Permit,
    endpoint: Option<Box<dyn Endpoint>>,
    bulk: bool,
    configured: bool,
    container: NonZeroU128,
    control: Option<u32>,
    device: Option<u32>,
    requested: bool,
    callback: Option<u32>,
    reply: Option<(u32, Vec<DvcMessage>)>,
    pending: Option<Pending>,
    // Dropping nusb's control future abandons its result but does not
    // necessarily abort the OS transfer. Never stack reads after cancellation.
    draining: Option<Draining>,
}

struct Draining {
    transfer: Transfer,
    cancelled: Option<(u32, u32)>,
}

struct Pending {
    message: u32,
    request: u32,
    read: Option<Read>,
    bulk: Option<(bool, bool, std::time::Instant)>,
    length: usize,
    transfer: Transfer,
}

impl Link {
    fn stop(&mut self) {
        self.permit.close();
        self.reply = None;
        self.pending = None;
        self.draining = None;
        self.endpoint = None;
        self.callback = None;
    }

    fn live(&mut self) -> bool {
        if matches!(self.permit.state(), State::Closed | State::Denied) {
            self.stop();
            return false;
        }
        true
    }

    fn poll(&mut self) -> Option<(u32, DvcMessage)> {
        let mut cx = Context::from_waker(Waker::noop());
        if let Some(abandoned) = self.draining.as_mut() {
            // Never report cancellation while the transfer is still pending.
            if abandoned.transfer.as_mut().poll(&mut cx).is_pending() {
                return None;
            }
            let (message, request) = self.draining.take()?.cancelled?;
            return Some((
                self.device?,
                wire::completion(self.callback?, message, request, None),
            ));
        }
        let pending = self.pending.as_mut()?;
        if pending
            .bulk
            .is_some_and(|(_, _, start)| start.elapsed() >= std::time::Duration::from_secs(5))
        {
            self.stop();
            return None;
        }
        let Poll::Ready(result) = pending.transfer.as_mut().poll(&mut cx) else {
            return None;
        };
        let done = self.pending.take()?;
        if let Some((input, short, _)) = done.bulk {
            let Some(bytes) = result.filter(|b| {
                if input {
                    b.len() <= done.length && (short || b.len() == done.length)
                } else {
                    b.is_empty()
                }
            }) else {
                self.permit.deny_with(Refusal::AdapterError);
                self.stop();
                return None;
            };
            let cb = self.callback?;
            let reply = if input {
                wire::completion(cb, done.message, done.request, Some(&bytes))
            } else {
                packet(&[
                    PROXY | cb,
                    done.message,
                    0x102,
                    done.request,
                    8,
                    8,
                    0,
                    0,
                    done.length as u32,
                ])
            };
            return Some((self.device?, reply));
        }
        if result.as_deref() != Some(done.read?.expected()) {
            self.permit.deny_with(Refusal::AdapterError);
            self.stop();
            return None;
        }
        Some((
            self.device?,
            wire::completion(
                self.callback?,
                done.message,
                done.request,
                Some(result.as_deref()?.get(..done.length)?),
            ),
        ))
    }

    fn io(&mut self, words: &[u32]) {
        let [DEVICE_ID, message, function, args @ ..] = words else {
            return;
        };
        match (*function, args) {
            (1, []) => self.stop(),
            (0x107, [1]) => {
                self.permit.deny_with(Refusal::ServerDenied);
                self.stop();
            }
            (0x101, [0]) => {
                if let Some(pending) = self.pending.take() {
                    self.draining = Some(Draining {
                        transfer: pending.transfer,
                        cancelled: None,
                    });
                } else if let Some(draining) = &mut self.draining {
                    draining.cancelled = None;
                }
                self.configured = false;
                self.callback = None;
            }
            (0x101, [1, id]) if (5..PROXY).contains(id) => {
                if self.callback.is_some_and(|active| active != *id) {
                    self.stop();
                    return;
                }
                if self.callback.is_none()
                    && (self.permit.advance(State::Announced) || self.permit.state() == State::Open)
                {
                    self.callback = Some(*id);
                }
            }
            (0x100, [request]) => {
                if let Some(cancelled) = self.pending.take_if(|p| p.request == *request) {
                    self.draining = Some(Draining {
                        transfer: cancelled.transfer,
                        cancelled: Some((cancelled.message, *request)),
                    });
                }
            }
            // MS-RDPEUSB 2.2.9.13: header only, one byte of live state.
            (0x105, [8, 0x0026_0008, request, 1])
                if self.callback.is_some() && *request < 0x8000_0000 =>
            {
                self.submit(*message, *request, Read::ActiveConfiguration, 1);
            }
            (0x105, [size, header, request, ..])
                if *size != 12 || header & 0xffff != *size || *request >= 0x8000_0000 =>
            {
                // Ignore malformed lengths/NoAck. A different well-formed
                // URB size is outside this profile.
                if *size != 12 && header & 0xffff == *size && self.callback.is_some() {
                    self.stop();
                }
            }
            // MS-RDPEUSB 2.2.9.9: Windows probes the 8/9-byte headers
            // before it asks for a full descriptor. Read the full descriptor
            // locally and validate it before returning a bounded prefix.
            (0x105, [12, 0x000b_000c, request, kind, n @ 1..=32]) if self.callback.is_some() => {
                let read = match *kind {
                    0x100 if self.bulk => Read::BulkDevice,
                    0x200 if self.bulk => Read::BulkConfiguration,
                    0x100 => Read::Device,
                    0x200 => Read::Configuration,
                    _ => return self.stop(),
                };
                if *n as usize > read.expected().len() {
                    self.stop();
                    return;
                }
                self.submit(*message, *request, read, *n as usize);
            }
            // MS-RDPEUSB 2.2.9.11 and .14. Low word is the device or
            // interface index, high word is padding, not a setup value.
            (0x105, [12, header, request, index, length])
                if self.callback.is_some() && index & 0xffff == 0 =>
            {
                let read = match (*header, *length) {
                    (0x0013_000c, 2) => Read::DeviceStatus,
                    (0x0014_000c, 2) => Read::InterfaceStatus,
                    (0x0027_000c, 1) => Read::AlternateSetting,
                    _ => return self.stop(),
                };
                self.submit(*message, *request, read, read.expected().len());
            }
            (0x102..=0x106, _) if self.callback.is_some() => self.stop(),
            _ => {}
        }
    }

    fn submit(&mut self, message: u32, request: u32, read: Read, length: usize) {
        if self.draining.is_some() {
            self.stop();
        } else if let Some(other) = &self.pending {
            if other.request != request {
                self.stop(); // no concurrent requests in this subset
            }
        } else if self.permit.state() == State::Open
            && let Some(endpoint) = &self.endpoint
        {
            self.pending = Some(Pending {
                message,
                request,
                read: Some(read),
                bulk: None,
                length,
                transfer: endpoint.read(read),
            });
        }
    }
}

impl DvcChannelListener for Shared {
    fn channel_name(&self) -> &str {
        "URBDRC"
    }

    fn create(&mut self, id: u32) -> Option<Box<dyn DvcClientProcessor>> {
        let mut link = self.lock();
        if !link.live() || link.control == Some(id) || link.device.is_some() {
            return None;
        }
        if link.control.is_none() {
            link.control = Some(id);
        } else if link.requested {
            link.device = Some(id);
        } else {
            return None;
        }
        Some(Box::new(Channel {
            shared: self.clone(),
            created: false,
            exchanged: false,
        }))
    }
}

struct Channel {
    shared: Shared,
    created: bool,
    exchanged: bool,
}

ironrdp_svc::impl_as_any!(Channel);
impl DvcClientProcessor for Channel {}
impl DvcProcessor for Channel {
    fn channel_name(&self) -> &str {
        "URBDRC"
    }

    fn start(&mut self, _: u32) -> PduResult<Vec<DvcMessage>> {
        Ok(Vec::new())
    }

    fn close(&mut self, id: u32) {
        let mut link = self.shared.lock();
        if link.device == Some(id) {
            link.device = None;
        } else if link.control == Some(id) {
            link.control = None;
        }
        link.stop();
    }

    fn process(&mut self, id: u32, payload: &[u8]) -> PduResult<Vec<DvcMessage>> {
        let mut link = self.shared.lock();
        if !link.live() {
            return Ok(Vec::new());
        }
        let device = link.device == Some(id);
        if link.bulk
            && device
            && self.created
            && payload.starts_with(&DEVICE_ID.to_le_bytes())
            && payload.len() > 32
        {
            if payload.len() > 16420 || link.extended(payload).is_none() {
                link.stop();
            }
            return Ok(Vec::new());
        }
        if payload.len() > 32 || !payload.len().is_multiple_of(4) {
            if device && self.created && payload.starts_with(&DEVICE_ID.to_le_bytes()) {
                link.stop();
            }
            return Ok(Vec::new());
        }
        let words: Vec<_> = payload
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect();
        let mut out = Vec::new();
        match words.as_slice() {
            [0, message, 0x100, 1] if !self.exchanged && !self.created => {
                self.exchanged = true;
                out.push(packet(&[0, *message, 1, 0]));
            }
            [0x4000_0002, message, 0x100, major, minor, caps]
                if self.exchanged && !self.created =>
            {
                if (*major, *minor, *caps) != (1, 0, 0) {
                    link.permit.deny_with(Refusal::Unsupported);
                    link.stop();
                    return Ok(out);
                }
                self.created = true;
                out.push(packet(&[PROXY | 3, *message, 0x100, 1, 0, 0]));
                if device {
                    if !link.permit.advance(State::Granted) {
                        link.stop();
                        return Ok(Vec::new());
                    }
                    out.push(wire::add_device(link.container, link.bulk));
                } else {
                    link.requested = true;
                    out.push(packet(&[PROXY | 1, 1, 0x100]));
                }
            }
            _ if device && self.created => link.io(&words),
            _ => {}
        }
        // ActiveStage's ordinary ResponseFrame path has no USB permit gate.
        // Hand off even the announcement to the same guarded tick as URBs.
        if !out.is_empty() {
            if link.reply.is_some() {
                link.stop();
            } else {
                link.reply = Some((id, out));
            }
        }
        Ok(Vec::new())
    }
}

//! MS-RDPESC bridge for one explicitly approved Windows reader. Reuse the
//! upstream typed codec and Windows backend; never register a second RDPDR SVC.
use super::rdpdr::STATUS_INVALID_HANDLE;
use super::reader::DEVICE;
use ironrdp_connector::sspi::credssp::windows_card::{CardSlot, Presence};
use ironrdp_core::{ReadCursor, encode_vec};
use ironrdp_rdpdr::{
    RdpdrBackend,
    pdu::{
        RdpdrPdu,
        efs::{DeviceControlRequest, DeviceIoRequest, MajorFunction},
        esc::{
            self, ListReadersReturn, ReturnCode as Rc, ScardCall as Call, ScardIoCtlCode as Code,
        },
    },
};
use ironrdp_rdpdr_native::{WindowsRdpdrBackend, WindowsRdpdrBackendFactory};
use ptsr_model::rdp::{
    card::{Grant, Slot, State},
    rdpdr::{self, Pdu},
};
use scard_pdu::utils::{CharacterSet, encoded_multistring_len};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

type Request = DeviceControlRequest<Code>;
type Frames = Vec<Vec<u8>>;
const LIMIT: usize = 132 * 1024;
const MAX_IN_FLIGHT: usize = 32;
const MAX_RESOURCES: usize = 256;

pub fn inserted_readers() -> Result<Vec<Slot>, super::Failure> {
    let rows = CardSlot::present().map_err(|_| super::Failure::ProviderUnavailable)?;
    Ok(rows
        .iter()
        .filter_map(|s| Slot::new(s.name(), s.generation()))
        .collect())
}

/// Even an in-memory peer uses the real typed IOCTL boundary.
trait Backend: Send + Sync {
    fn current(&self) -> bool;
    fn request(&mut self, req: Request, call: Call) -> Option<Frames>;
    fn poll(&mut self) -> Option<Frames>;
}
struct Native {
    backend: WindowsRdpdrBackend,
    watch: Presence,
}
impl Backend for Native {
    fn current(&self) -> bool {
        self.watch.current()
    }
    fn request(&mut self, req: Request, call: Call) -> Option<Frames> {
        self.backend
            .handle_scard_call(req, call)
            .ok()?
            .iter()
            .map(|m| m.encode_unframed_pdu().ok())
            .collect()
    }
    fn poll(&mut self) -> Option<Frames> {
        self.backend
            .poll_deferred_messages()
            .ok()?
            .iter()
            .map(|m| m.encode_unframed_pdu().ok())
            .collect()
    }
}

pub(super) struct Bridge {
    grant: Grant,
    stop: Arc<AtomicBool>,
    backend: Option<Box<dyn Backend>>,
    // Completion id -> was this a transmit, not just enumeration?
    pending: HashMap<u32, bool>,
    last_check: Instant,
    resources: usize,
}
fn word(bytes: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(i..i + 4)?.try_into().ok()?))
}
fn failed(id: u32, status: u32) -> Frames {
    let mut reply = rdpdr::encode(&Pdu::IoCompletion {
        device_id: DEVICE,
        completion_id: id,
        status: status as i32,
    });
    reply.extend(0u32.to_le_bytes());
    vec![reply]
}
fn encoded(v: ironrdp_rdpdr::pdu::efs::DeviceControlResponse) -> Option<Vec<u8>> {
    encode_vec(&RdpdrPdu::DeviceControlResponse(v)).ok()
}
fn decode(id: u32, body: &[u8]) -> Option<(Request, Call)> {
    if !(32..=LIMIT).contains(&body.len()) {
        return None;
    }
    let header = DeviceIoRequest {
        device_id: DEVICE,
        file_id: 0,
        completion_id: id,
        major_function: MajorFunction::DeviceControl,
        minor_function: 0.into(),
    };
    let mut cur = ReadCursor::new(body);
    let req = Request::decode(header, &mut cur).ok()?;
    if req.output_buffer_length as usize > LIMIT || req.input_buffer_length as usize != cur.len() {
        return None;
    }
    let input = &body[32..];
    if !matches!(
        req.io_control_code,
        Code::AccessStartedEvent | Code::ReleaseTartedEvent
    ) && (input.len() < 16
        || input[..4] != [1, 16, 8, 0]
        || word(input, 8)? as usize != input.len() - 16)
    {
        return None;
    }
    let call = Call::decode(req.io_control_code, &mut cur).ok()?;
    if cur.len() > 7 || cur.remaining().iter().any(|b| *b != 0) {
        return None;
    }
    Some((req, call))
}

/// A remote application may use the approved card but cannot administer
/// readers, open a direct driver channel, update a cache or name a second one.
fn allowed(call: &mut Call, name: &str) -> bool {
    match call {
        Call::AccessStartedEventCall(_)
        | Call::ContextCall(_)
        | Call::ListReaderGroupsCall(_)
        | Call::ListReadersCall(_)
        | Call::GetAttribCall(_)
        | Call::GetTransmitCountCall(_)
        | Call::StateCall(_)
        | Call::StatusCall(_) => true,
        Call::EstablishContextCall(c) => {
            c.scope = esc::Scope::User;
            true
        }
        Call::GetStatusChangeCall(c) => {
            c.timeout = c.timeout.min(1000);
            !c.states.is_empty()
                && c.states.len() <= 2
                && c.states
                    .iter()
                    .all(|s| s.reader == name || s.reader == r"\\?PnP?\Notification")
        }
        Call::GetDeviceTypeIdCall(c) => c.reader_name == name,
        Call::ConnectCall(c) => {
            c.reader == name
                && matches!(c.common.share_mode, 1 | 2)
                && c.common.preferred_protocols.bits() & !3 == 0
        }
        Call::ReconnectCall(c) => {
            matches!(c.share_mode, 1 | 2)
                && c.preferred_protocols.bits() & !3 == 0
                && c.initialization <= 1
        }
        Call::HCardAndDispositionCall(c) => c.disposition <= 1,
        Call::TransmitCall(c) => c.send_buffer.len() <= 66560 && c.recv_length <= 66560,
        _ => false,
    }
}
impl Bridge {
    pub(super) fn open(grant: Grant, stop: Arc<AtomicBool>) -> Result<Self, super::Failure> {
        if grant.state() != State::Requested || stop.load(Ordering::Acquire) {
            return Err(super::Failure::Cancelled);
        }
        let slot = grant.slot().ok_or(super::Failure::Provider)?;
        let mut rows = CardSlot::present().map_err(|_| super::Failure::ProviderUnavailable)?;
        rows.retain(|r| r.name() == slot.name() && r.generation() == slot.generation());
        if rows.len() != 1 {
            grant.removed();
            return Err(super::Failure::ProviderUnavailable);
        }
        let watch = rows[0]
            .watch()
            .map_err(|_| super::Failure::ProviderUnavailable)?;
        let backend = WindowsRdpdrBackendFactory::from_drives(Vec::new())
            .map_err(|_| super::Failure::ProviderUnavailable)?
            .with_smartcard(true)
            .build();
        if !grant.live() || stop.load(Ordering::Acquire) {
            return Err(super::Failure::Cancelled);
        }
        if !watch.current() {
            grant.removed();
            return Err(super::Failure::ProviderUnavailable);
        }
        Ok(Self::new(grant, stop, Box::new(Native { backend, watch })))
    }
    fn new(grant: Grant, stop: Arc<AtomicBool>, backend: Box<dyn Backend>) -> Self {
        Self {
            grant,
            stop,
            backend: Some(backend),
            pending: HashMap::new(),
            last_check: Instant::now(),
            resources: 0,
        }
    }
    pub(super) fn available(&self) -> bool {
        self.backend.is_some() && self.grant.live() && !self.stop.load(Ordering::Acquire)
    }
    fn live(&mut self, force: bool) -> bool {
        if self.available() {
            if !force && self.last_check.elapsed() < Duration::from_millis(180) {
                return true;
            }
            self.last_check = Instant::now();
            if self.backend.as_ref().is_some_and(|b| b.current()) && self.available() {
                return true;
            }
            self.grant.removed();
        }
        self.close();
        false
    }
    pub(super) fn announce(&mut self) -> bool {
        self.live(true) && self.grant.announce()
    }
    pub(super) fn confirm(&mut self, accepted: bool) {
        if !accepted {
            self.close();
        } else if self.live(true) {
            self.grant.confirm(true);
        }
    }
    pub(super) fn close(&mut self) {
        self.grant.denied();
        self.pending.clear();
        self.backend.take();
    }
    /// Expose a single virtual default group, never the machine's group
    /// inventory. Only the exact approved reader may be queried by name.
    fn list(&mut self, req: Request, list: Call) -> Option<Frames> {
        const GROUP: &str = "SCard$DefaultReaders";
        let (context, probe, capacity, groups) = match &list {
            Call::ListReaderGroupsCall(c) => (c.context, c.groups_is_null, c.groups_size, true),
            Call::ListReadersCall(c) => {
                if c.groups
                    .iter()
                    .any(|g| !matches!(g.as_str(), GROUP | "SCard$AllReaders"))
                {
                    return Some(vec![encoded(
                        list.error_response(req, Rc::UnsupportedFeature),
                    )?]);
                }
                (c.context, c.readers_is_null, c.readers_size, false)
            }
            _ => return None,
        };
        let mut query = req.clone();
        query.io_control_code = Code::IsValidContext;
        let response = self
            .backend
            .as_mut()?
            .request(query, Call::ContextCall(esc::ContextCall { context }))?;
        if response.len() != 1 || word(&response[0], 12)? != 0 || word(&response[0], 36)? != 0 {
            return Some(vec![encoded(list.error_response(req, Rc::InvalidHandle))?]);
        }
        let cs = if matches!(
            req.io_control_code,
            Code::ListReadersW | Code::ListReaderGroupsW
        ) {
            CharacterSet::Unicode
        } else {
            CharacterSet::Ansi
        };
        let value = if groups {
            GROUP
        } else {
            self.grant.slot()?.name()
        };
        let rows = vec![value.to_owned()];
        let len = u32::try_from(encoded_multistring_len(&rows, cs)).ok()?;
        let chars = if cs == CharacterSet::Unicode {
            len / 2
        } else {
            len
        };
        let result = if probe || capacity == 0 {
            ListReadersReturn::probe(Rc::Success, len, cs)
        } else if capacity < chars {
            ListReadersReturn::probe(Rc::InsufficientBuffer, len, cs)
        } else {
            ListReadersReturn::new(Rc::Success, rows, cs)
        };
        Some(vec![encoded(esc::complete_call(req, Box::new(result)))?])
    }

    fn accept(&mut self, frames: Frames) -> Option<Frames> {
        // Even an empty result may have queued work for a previous insertion.
        if !self.live(true) {
            return None;
        }
        let mut exchanged = false;
        for f in &frames {
            if f.len() < 20
                || f.len() > LIMIT + 20
                || f[..4] != *b"rDCI"
                || word(f, 4)? != DEVICE
                || word(f, 16)? as usize != f.len() - 20
            {
                return None;
            }
            let transmit = self.pending.remove(&word(f, 8)?)?;
            exchanged |= transmit && word(f, 12) == Some(0) && word(f, 36) == Some(0);
        }
        if exchanged {
            self.grant.mark_exchange();
        }
        Some(frames)
    }
    pub(super) fn receive(&mut self, id: u32, body: &[u8]) -> Frames {
        // Even a refused request must retire the backend on withdrawal.
        let accepted = self.grant.state() == State::Accepted;
        if !self.live(accepted) || !accepted {
            return failed(id, STATUS_INVALID_HANDLE);
        }
        let Some((req, mut call)) = decode(id, body) else {
            // Invalid MS-RDPESC packets are dropped without a reply.
            return Vec::new();
        };
        if self.pending.contains_key(&id) {
            self.close();
            return Vec::new();
        }
        if self.pending.len() >= MAX_IN_FLIGHT
            || !allowed(&mut call, self.grant.slot().map_or("", Slot::name))
        {
            return encoded(call.error_response(req, Rc::UnsupportedFeature))
                .into_iter()
                .collect();
        }
        if matches!(call, Call::EstablishContextCall(_) | Call::ConnectCall(_)) {
            if self.resources >= MAX_RESOURCES {
                return encoded(call.error_response(req, Rc::NoMemory))
                    .into_iter()
                    .collect();
            }
            self.resources += 1;
        }
        self.pending
            .insert(id, matches!(call, Call::TransmitCall(_)));
        let reply = match call {
            Call::ListReadersCall(_) | Call::ListReaderGroupsCall(_) => self.list(req, call),
            _ => self.backend.as_mut().and_then(|b| b.request(req, call)),
        };
        reply.and_then(|r| self.accept(r)).unwrap_or_else(|| {
            self.close();
            failed(id, STATUS_INVALID_HANDLE)
        })
    }
    pub(super) fn poll(&mut self) -> Frames {
        // Throttle only idle checks, never collection of pending completions.
        if !self.live(!self.pending.is_empty()) || self.pending.is_empty() {
            return Vec::new();
        }
        self.backend
            .as_mut()
            .and_then(|b| b.poll())
            .and_then(|r| self.accept(r))
            .unwrap_or_else(|| {
                self.close();
                Vec::new()
            })
    }
}

#[cfg(test)]
mod withdrawal;

/// The test double ends at the OS boundary; both directions still use the
/// negotiated RDPDR service and the actual MS-RDPESC decoder / encoder.
#[cfg(test)]
pub(super) mod fixture {
    use super::*;
    use ptsr_model::rdp::card::Control;
    use std::sync::atomic::AtomicU32;
    #[derive(Clone, Default)]
    pub(crate) struct Probe {
        pub(crate) absent: Arc<AtomicBool>,
        pub(crate) calls: Arc<AtomicU32>,
        pub(crate) stop: Arc<AtomicBool>,
        pub(crate) wrong_id: Arc<AtomicBool>,
        pub(crate) public: Arc<std::sync::OnceLock<Vec<u8>>>,
    }
    struct Fake {
        probe: Probe,
        open: bool,
        linked: bool,
        late: Frames,
    }
    impl Backend for Fake {
        fn current(&self) -> bool {
            !self.probe.absent.load(Ordering::Acquire)
        }
        fn request(&mut self, req: Request, call: Call) -> Option<Frames> {
            self.probe.calls.fetch_add(1, Ordering::Relaxed);
            let ctx = esc::ScardContext::new(1);
            let handle = esc::ScardHandle::new(ctx, 7);
            let answer = match call {
                Call::EstablishContextCall(c) => {
                    assert_eq!(c.scope, esc::Scope::User);
                    self.open = true;
                    esc::complete_call(
                        req,
                        Box::new(esc::EstablishContextReturn::new(Rc::Success, ctx)),
                    )
                }
                Call::ContextCall(c) => {
                    let valid = self.open && c.context == ctx;
                    if req.io_control_code == Code::ReleaseContext && valid {
                        self.open = false;
                        self.linked = false;
                    }
                    esc::complete_call(
                        req,
                        Box::new(esc::LongReturn::new(if valid {
                            Rc::Success
                        } else {
                            Rc::InvalidHandle
                        })),
                    )
                }
                Call::ConnectCall(c) => {
                    assert!(self.open && c.reader == "A" && c.common.context == ctx);
                    self.linked = true;
                    let mut reply = encoded(esc::complete_call(
                        req,
                        Box::new(esc::ConnectReturn::new(
                            Rc::Success,
                            handle,
                            esc::CardProtocol::SCARD_PROTOCOL_T1,
                        )),
                    ))?;
                    if self.probe.wrong_id.load(Ordering::Acquire) {
                        reply[8] ^= 0x40;
                    }
                    self.late.push(reply);
                    return Some(vec![]);
                }
                Call::GetDeviceTypeIdCall(c) => {
                    assert!(self.open && c.context == ctx && c.reader_name == "A");
                    esc::complete_call(
                        req,
                        Box::new(esc::GetDeviceTypeIdReturn::new(Rc::Success, 0x20)),
                    )
                }
                Call::TransmitCall(c) if c.send_buffer.len() == 16 => {
                    use ring::signature::{Ed25519KeyPair, KeyPair};
                    assert!(self.linked && c.handle == handle && c.recv_length >= 66);
                    let rng = ring::rand::SystemRandom::new();
                    let generated = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
                    let signer = Ed25519KeyPair::from_pkcs8(generated.as_ref()).unwrap();
                    assert!(
                        self.probe
                            .public
                            .set(signer.public_key().as_ref().to_vec())
                            .is_ok()
                    );
                    let mut data = signer.sign(&c.send_buffer).as_ref().to_vec();
                    data.extend([0x90, 0]);
                    esc::complete_call(
                        req,
                        Box::new(esc::TransmitReturn::new(Rc::Success, None, data)),
                    )
                }
                Call::TransmitCall(c) => {
                    assert!(
                        self.linked
                            && c.handle == handle
                            && c.send_buffer == [0xAA, 0xBB, 0xCC, 0xDD]
                    );
                    esc::complete_call(
                        req,
                        Box::new(esc::TransmitReturn::new(
                            Rc::Success,
                            None,
                            vec![0x11, 0x22, 0x33, 0x44],
                        )),
                    )
                }
                _ => panic!("unexpected call to the OS boundary"),
            };
            Some(vec![encoded(answer)?])
        }
        fn poll(&mut self) -> Option<Frames> {
            Some(std::mem::take(&mut self.late))
        }
    }
    pub(crate) fn make() -> (Bridge, Control, Probe) {
        let (control, grant) = Grant::once(false, Slot::new("A", 1)).unwrap();
        let probe = Probe::default();
        let backend = Fake {
            probe: probe.clone(),
            open: false,
            linked: false,
            late: vec![],
        };
        (
            Bridge::new(grant, probe.stop.clone(), Box::new(backend)),
            control,
            probe,
        )
    }
}

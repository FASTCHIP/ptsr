//! MS-RDPEAI over AUDIO_INPUT. Single-use, bounded, no device access.
use ironrdp_core::{Encode, EncodeResult, WriteCursor};
use ironrdp_dvc::{DvcClientProcessor, DvcEncode, DvcMessage, DvcProcessor};
use ironrdp_pdu::PduResult;

const VERSION: u8 = 1;
const FORMATS: u8 = 2;
const OPEN: u8 = 3;
const OPEN_REPLY: u8 = 4;
const INCOMING: u8 = 5;
const DATA: u8 = 6;
const CHANGE: u8 = 7;
// WAVEFORMATEX, mono PCM S16LE, 16 kHz, no codec extension.
const MONO: [u8; 18] = [1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0, 0, 0];
const MAX_FRAMES: usize = 1024;

pub enum SourceState {
    Ready,
    Empty,
    End,
}

/// Nonblocking poll, once per tick unless already buffered. Fill the slice with
/// 16 kHz mono samples and return Ready, or Empty to retry, End to release.
/// The caller supplies the source; the transport never opens a device.
pub trait PcmSource: Send + Sync {
    /// Only pre-buffered sources may catch up within a single desktop tick.
    fn buffered_samples(&self) -> usize {
        0
    }
    /// The permission that admits each wire write of captured samples.
    fn delivery_permit(&self) -> Option<&ptsr_model::rdp::audio::Permit> {
        None
    }
    /// False once this direction was stopped, failed, refused or finished.
    fn allowed(&self) -> bool {
        true
    }
    /// The login ended normally; release the endpoint without claiming a device error.
    fn finish(&self) {}
    /// The server closed the channel or sent a request it must not send.
    fn server_stopped(&self) {}
    /// The latest FORMATS list has no format this client accepts.
    fn unsupported_format(&self) {}
    /// A new FORMATS list starts a fresh negotiation.
    fn renegotiated(&self) {}
    fn poll(&mut self, mono: &mut [i16]) -> SourceState;
}

struct Packet(Vec<u8>);
impl Encode for Packet {
    fn encode(&self, dst: &mut WriteCursor<'_>) -> EncodeResult<()> {
        self.0.encode(dst)
    }
    fn size(&self) -> usize {
        self.0.len()
    }
    fn name(&self) -> &'static str {
        "AUDIN"
    }
}
impl DvcEncode for Packet {}
fn packet(bytes: Vec<u8>) -> DvcMessage {
    Box::new(Packet(bytes))
}
fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}
fn offers_mono(body: &[u8]) -> bool {
    if body.len() < 8 {
        return false;
    }
    let mut list = &body[8..];
    let mut found = false;
    for _ in 0..word(body) {
        if list.len() < 18 {
            return false;
        }
        found |= list[..18] == MONO;
        let extra = u16::from_le_bytes([list[16], list[17]]);
        let Some(rest) = list.get(18 + usize::from(extra)..) else {
            return false;
        };
        list = rest;
    }
    found && list.is_empty()
}
#[derive(Clone, Copy)]
enum Phase {
    Version,
    Formats,
    Open,
    Streaming(usize),
    Closed,
}
pub(super) struct Audin {
    phase: Phase,
    source: Option<Box<dyn PcmSource>>,
}
impl Audin {
    pub(super) fn new(source: Box<dyn PcmSource>) -> Self {
        Self {
            phase: Phase::Version,
            source: Some(source),
        }
    }
    pub(super) fn allowed(&self) -> bool {
        self.source.as_ref().is_some_and(|s| s.allowed())
    }
    /// Keep an admitted send visible to the UI until the writer returns.
    pub(super) fn deliver<T>(&self, send: impl FnOnce() -> T) -> Option<T> {
        let source = self.source.as_ref()?;
        let _activity = match source.delivery_permit() {
            Some(permit) => Some(permit.begin()?),
            None => None,
        };
        source.allowed().then(send)
    }
    fn release(&mut self) {
        self.phase = Phase::Closed;
        self.source = None;
    }
    pub(super) fn finish(&mut self) {
        if let Some(source) = &self.source {
            source.finish();
        }
        self.release();
    }
    fn server_stopped(&mut self) {
        if let Some(source) = &self.source {
            source.server_stopped();
        }
        self.release();
    }
    fn unsupported_format(&mut self) {
        if let Some(source) = &self.source {
            source.unsupported_format();
        }
        self.release();
    }
    fn receive(&mut self, p: &[u8]) -> Vec<DvcMessage> {
        if !self.allowed() {
            self.release();
            return vec![];
        }
        match (self.phase, p) {
            (Phase::Version, [VERSION, 1 | 2, 0, 0, 0]) => {
                self.phase = Phase::Formats;
                vec![packet(p.to_vec())]
            }
            (Phase::Formats, [FORMATS, body @ ..]) if offers_mono(body) => {
                self.phase = Phase::Open;
                if let Some(source) = &self.source {
                    source.renegotiated();
                }
                let mut reply = vec![FORMATS, 1, 0, 0, 0, 27, 0, 0, 0];
                reply.extend(MONO);
                vec![packet(vec![INCOMING]), packet(reply)]
            }
            (Phase::Formats, [FORMATS, ..]) => {
                self.unsupported_format();
                vec![]
            }
            (Phase::Open, [OPEN, body @ ..]) => {
                // Only one format in our reply, so the sole valid index is zero.
                if body.len() == 26 && word(&body[4..]) == 0 && body[8..] == MONO {
                    let frames = word(body) as usize;
                    if (1..=MAX_FRAMES).contains(&frames) && self.allowed() {
                        self.phase = Phase::Streaming(frames);
                        return vec![
                            packet(vec![CHANGE, 0, 0, 0, 0]),
                            packet(vec![OPEN_REPLY, 0, 0, 0, 0]),
                        ];
                    }
                }
                // The server rejected our selected format/index or sent a bad OPEN.
                self.server_stopped();
                vec![packet(vec![OPEN_REPLY, 1, 0, 0, 0])]
            }
            (Phase::Streaming(_), [CHANGE, 0, 0, 0, 0]) => vec![packet(p.to_vec())],
            _ => {
                self.server_stopped();
                vec![]
            }
        }
    }
    pub(super) fn pull_tick(&mut self) -> Option<Vec<DvcMessage>> {
        let Phase::Streaming(frames) = self.phase else {
            return None;
        };
        // One bounded snapshot, not a loop chasing a live producer. A quiet
        // 25 ms tick accumulates 400 samples at 16 kHz. Keep OPEN boundaries
        // and send all pairs in a single permission-checked transport write.
        let queued = self.source.as_ref()?.buffered_samples().min(MAX_FRAMES);
        let mut packets = self.pull()?;
        for _ in 1..queued / frames {
            let Some(next) = self.pull() else {
                break;
            };
            packets.extend(next);
        }
        self.allowed().then_some(packets)
    }

    pub(super) fn pull(&mut self) -> Option<Vec<DvcMessage>> {
        let Phase::Streaming(frames) = self.phase else {
            return None;
        };
        let mut buf = [0i16; MAX_FRAMES];
        let samples = &mut buf[..frames];
        if !self.allowed() {
            self.release();
            return None;
        }
        let result = self.source.as_mut()?.poll(samples);
        // A stop may arrive during the poll: discard the completed block.
        if !self.allowed() {
            self.release();
            return None;
        }
        match result {
            SourceState::Empty => None,
            SourceState::End => {
                self.finish();
                None
            }
            SourceState::Ready => {
                let mut data = Vec::with_capacity(1 + 2 * frames);
                data.push(DATA);
                for s in samples {
                    data.extend(s.to_le_bytes());
                }
                Some(vec![packet(vec![INCOMING]), packet(data)])
            }
        }
    }
}
ironrdp_svc::impl_as_any!(Audin);
impl DvcClientProcessor for Audin {}
impl DvcProcessor for Audin {
    fn channel_name(&self) -> &str {
        "AUDIO_INPUT"
    }
    fn start(&mut self, _: u32) -> PduResult<Vec<DvcMessage>> {
        Ok(vec![])
    }
    fn process(&mut self, _: u32, payload: &[u8]) -> PduResult<Vec<DvcMessage>> {
        Ok(self.receive(payload))
    }
    fn close(&mut self, _: u32) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct Count(Arc<AtomicUsize>);
    impl PcmSource for Count {
        fn poll(&mut self, samples: &mut [i16]) -> SourceState {
            assert_eq!(samples.len(), MAX_FRAMES);
            match self.0.fetch_add(1, Ordering::Relaxed) {
                0 => SourceState::Empty,
                1 => SourceState::Ready,
                _ => SourceState::End,
            }
        }
    }
    fn negotiated(n: &Arc<AtomicUsize>) -> Audin {
        let mut a = Audin::new(Box::new(Count(n.clone())));
        assert!(a.pull().is_none());
        assert_eq!(a.receive(&[VERSION, 2, 0, 0, 0]).len(), 1);
        assert!(a.pull().is_none());
        let mut f = vec![FORMATS, 1, 0, 0, 0, 0, 0, 0, 0];
        f.extend(MONO);
        assert_eq!(a.receive(&f).len(), 2);
        assert!(a.pull().is_none());
        a
    }
    fn open(frames: u32, index: u32) -> Vec<u8> {
        let mut v = vec![OPEN];
        v.extend(frames.to_le_bytes());
        v.extend(index.to_le_bytes());
        v.extend(MONO);
        v
    }
    #[test]
    fn audin_no_pulls_before_open_on_refusal_or_after_close() {
        let n = Arc::new(AtomicUsize::new(0));
        for p in [open(0, 0), open(1025, 0), open(320, 1), vec![OPEN]] {
            let mut a = negotiated(&n);
            assert_eq!(a.receive(&p).len(), 1);
            assert!(a.pull().is_none() && a.source.is_none());
        }
        let mut a = negotiated(&n);
        assert_eq!(a.receive(&open(1024, 0)).len(), 2);
        a.close(1);
        assert!(a.pull().is_none());
        assert!(a.receive(&open(1024, 0)).is_empty());
        assert!(a.source.is_none());
        assert_eq!(n.load(Ordering::Relaxed), 0);
    }
    #[test]
    fn audin_one_bounded_poll_no_backlog_and_permanent_end() {
        let n = Arc::new(AtomicUsize::new(0));
        let mut a = negotiated(&n);
        a.receive(&open(1024, 0));
        assert!(a.pull().is_none());
        assert_eq!(n.load(Ordering::Relaxed), 1);
        let pdus = a.pull().unwrap();
        assert_eq!(pdus.len(), 2);
        assert_eq!(pdus[1].size(), 2049);
        assert_eq!(n.load(Ordering::Relaxed), 2);
        assert!(a.pull().is_none() && a.source.is_none());
        assert!(a.pull().is_none());
        assert_eq!(n.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn team11_close_during_empty_poll_stops_input() {
        let n = Arc::new(AtomicUsize::new(0));
        let mut a = negotiated(&n);
        assert_eq!(a.receive(&open(1024, 0)).len(), 2);
        assert!(a.pull().is_none());
        assert_eq!(n.load(Ordering::Relaxed), 1);
        a.close(1);
        for _ in 0..2 {
            assert!(a.receive(&open(1024, 0)).is_empty());
            assert!(a.pull().is_none() && a.source.is_none());
            assert_eq!(n.load(Ordering::Relaxed), 1);
        }
        let m = Arc::new(AtomicUsize::new(0));
        let mut b = negotiated(&m);
        assert_eq!(b.receive(&open(1024, 0)).len(), 2);
        assert!(b.pull().is_none());
        let live = b.pull().unwrap();
        assert_eq!(live.len(), 2);
        assert_eq!(live[1].size(), 2049);
        assert_eq!(m.load(Ordering::Relaxed), 2);
    }
}

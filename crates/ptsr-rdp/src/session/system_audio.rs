//! Host audio adapter bridge. The transport never enumerates or opens a
//! device itself: a host supplies `Start`, receives one bounded FIFO per
//! direction only after the protocol selects that direction, and must stop
//! when the port is no longer active.
use super::{Audio, PcmBlock, PcmSink, PcmSource, SourceState};
use ptsr_model::rdp::audio::Permit;
use std::collections::VecDeque;
use std::sync::{
    Arc, Mutex,
    atomic::{
        AtomicU8, AtomicU64,
        Ordering::{AcqRel, Acquire, Relaxed, Release},
    },
};

/// Interleaved stereo i16 at 48 kHz: 32768 samples = 16384 frames (~341 ms).
const PLAYBACK_SAMPLES: usize = 32_768;
/// Mono i16 at 16 kHz: 4096 samples (~256 ms).
const CAPTURE_SAMPLES: usize = 4_096;
const DIRECT: u8 = 0;
const OPENING: u8 = 1;
const RUNNING: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Direction {
    Playback,
    Capture,
}

#[derive(Default)]
struct AudioQueue {
    pcm: VecDeque<i16>,
    // At most two complete stereo frames towards the next mono sample.
    sum: f32,
    frames: usize,
}

impl AudioQueue {
    fn clear(&mut self) {
        self.pcm.clear();
        self.sum = 0.0;
        self.frames = 0;
    }

    fn push_stereo(&mut self, data: &[f32]) {
        // Box filter over three stereo frames, then decimate by three.
        // Clip each channel before summing so even extreme floats stay finite.
        for &[left, right] in data.as_chunks::<2>().0 {
            self.sum += left.clamp(-1.0, 1.0) + right.clamp(-1.0, 1.0);
            self.frames += 1;
            if self.frames == 3 {
                self.pcm.push_back((self.sum / 6.0 * 32768.0) as i16);
                self.sum = 0.0;
                self.frames = 0;
            }
        }
    }
}

/// The only object shared between an adapter callback and the RDP thread.
/// PCM transfers use try_lock. Only lifecycle transitions synchronize with
/// bounded queue edits; no adapter or transport I/O runs under this lock.
pub struct Port {
    direction: Direction,
    permit: Permit,
    samples: Mutex<AudioQueue>,
    owner: AtomicU8,
    rendered: AtomicU64,
    captured: AtomicU64,
}

impl Port {
    pub fn device(&self) -> Option<&ptsr_model::rdp::audio::Device> {
        self.permit.device()
    }

    pub fn direction(&self) -> Direction {
        self.direction
    }

    pub fn capacity(&self) -> usize {
        match self.direction {
            Direction::Playback => PLAYBACK_SAMPLES,
            Direction::Capture => CAPTURE_SAMPLES,
        }
    }

    /// Currently buffered samples (i16). Never waits for an adapter callback.
    pub fn buffered(&self) -> usize {
        self.samples.try_lock().map_or(0, |queue| queue.pcm.len())
    }

    /// Frames handed to the playback callback since this endpoint opened.
    pub fn rendered_frames(&self) -> u64 {
        self.rendered.load(Relaxed)
    }

    /// Mono samples accepted from the capture callback since this endpoint opened.
    pub fn captured_samples(&self) -> u64 {
        self.captured.load(Relaxed)
    }

    pub fn active(&self) -> bool {
        self.permit.allowed()
    }

    /// Direct adapters own their callbacks. For an asynchronous owner, the
    /// opener must have returned a live stream, not just received callbacks.
    pub fn callbacks_ready(&self) -> bool {
        self.owner.load(Acquire) != OPENING && self.active()
    }

    pub fn fail(&self) {
        self.permit.fail();
        self.discard();
    }

    pub fn unsupported_format(&self) {
        self.permit.unsupported_format();
        self.discard();
    }

    /// Drop every buffered sample. Called on terminal outcomes so a later
    /// endpoint or callback can never observe old audio.
    fn discard(&self) {
        self.samples
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn renegotiated(&self) {
        let mut queue = self.samples.lock().unwrap_or_else(|e| e.into_inner());
        queue.clear();
        self.permit.renegotiated();
    }

    /// Run a potentially thread-affine adapter stream on its own owner thread.
    /// `open` is called once, lazily, after the protocol selected this
    /// direction. The stream is dropped before the returned thread exits and
    /// only after the UI can no longer observe an active stream.
    pub fn spawn_owner<S>(
        self: Arc<Self>,
        open: impl FnOnce(&Arc<Self>) -> Option<S> + Send + 'static,
    ) -> Option<std::thread::JoinHandle<()>> {
        let activity = self.permit.begin()?;
        self.owner
            .compare_exchange(DIRECT, OPENING, AcqRel, Acquire)
            .ok()?;
        std::thread::Builder::new()
            .name("rdp-audio".into())
            .spawn(move || {
                let _activity = activity;
                if !self.active() {
                    return;
                }
                let Ok(Some(_stream)) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| open(&self)))
                else {
                    self.fail();
                    return;
                };
                self.owner.store(RUNNING, Release);
                while self.active() {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
            })
            .ok()
    }

    /// Fill `out` with interleaved float stereo at 48 kHz. Underrun, stop and
    /// failure always produce silence; stale queued audio is never replayed.
    pub fn render(&self, out: &mut [f32]) {
        out.fill(0.0);
        let Some(_activity) = self.permit.begin() else {
            return;
        };
        if self.direction != Direction::Playback
            || !self.callbacks_ready()
            || !out.len().is_multiple_of(2)
        {
            return;
        }
        let Ok(mut queue) = self.samples.try_lock() else {
            return;
        };
        if !self.active() {
            queue.clear();
            return;
        }
        self.rendered.fetch_add((out.len() / 2) as u64, Relaxed);
        let n = out.len().min(queue.pcm.len());
        for (dst, sample) in out.iter_mut().zip(queue.pcm.drain(..n)) {
            *dst = f32::from(sample) / 32768.0;
        }
        if !self.active() {
            // A stop raced the callback: return silence and erase the remainder.
            out.fill(0.0);
            queue.clear();
        } else if n != 0 {
            self.permit.streaming();
        }
    }

    /// Accept one bounded mono block at 16 kHz from the adapter callback.
    /// A full FIFO drops the stale backlog instead of keeping old microphone
    /// audio; non-finite or oversized blocks are refused whole.
    pub fn record(&self, data: &[f32]) -> bool {
        self.record_block(data, false)
    }

    /// Alternate capture format: interleaved stereo, 48 kHz. Keep the
    /// fractional sample inside the revocable FIFO, never in the callback.
    pub fn record_stereo_48k(&self, data: &[f32]) -> bool {
        self.record_block(data, true)
    }

    fn record_block(&self, data: &[f32], stereo: bool) -> bool {
        let Some(_activity) = self.permit.begin() else {
            return false;
        };
        let limit = CAPTURE_SAMPLES * if stereo { 6 } else { 1 };
        if self.direction != Direction::Capture
            || !self.callbacks_ready()
            || data.is_empty()
            || data.len() > limit
            || (stereo && !data.len().is_multiple_of(2))
        {
            return false;
        }
        if !data.iter().all(|sample| sample.is_finite()) {
            return false;
        }
        let Ok(mut queue) = self.samples.try_lock() else {
            return false;
        };
        if !self.active() {
            queue.clear();
            return false;
        }
        let count = if stereo {
            (queue.frames + data.len() / 2) / 3
        } else {
            if queue.frames != 0 {
                return false;
            }
            data.len()
        };
        if queue.pcm.len() + count > CAPTURE_SAMPLES {
            queue.pcm.clear();
        }
        if stereo {
            queue.push_stereo(data);
        } else {
            for &sample in data {
                queue
                    .pcm
                    .push_back((sample.clamp(-1.0, 1.0) * 32768.0) as i16);
            }
        }
        self.captured.fetch_add(count as u64, Relaxed);
        if !self.active() {
            queue.clear();
            return false;
        }
        if count != 0 {
            self.permit.streaming();
        }
        true
    }
}

/// Called once per direction, after the server selected the direction.
/// Returning false reports the device as unavailable without retrying.
pub type Start = Arc<dyn Fn(Arc<Port>) -> bool + Send + Sync>;

struct Endpoint {
    port: Arc<Port>,
    start: Option<Start>,
}

impl Endpoint {
    fn new(direction: Direction, permit: Permit, start: Start) -> Self {
        let limit = match direction {
            Direction::Playback => PLAYBACK_SAMPLES,
            Direction::Capture => CAPTURE_SAMPLES,
        };
        let port = Arc::new(Port {
            direction,
            permit,
            owner: AtomicU8::new(DIRECT),
            samples: Mutex::new(AudioQueue {
                pcm: VecDeque::with_capacity(limit),
                ..Default::default()
            }),
            rendered: AtomicU64::new(0),
            captured: AtomicU64::new(0),
        });
        let weak = Arc::downgrade(&port);
        port.permit.bind_flush(move || {
            if let Some(port) = weak.upgrade() {
                port.discard();
            }
        });
        Self {
            port,
            start: Some(start),
        }
    }

    /// Lazily hand the port to the host adapter on the first negotiated block
    /// or capture poll. A refused start fails only this direction.
    fn ready(&mut self) -> bool {
        if !self.port.active() {
            return false;
        }
        if let Some(start) = self.start.take()
            && !start(self.port.clone())
        {
            self.port.fail();
        }
        self.port.active()
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        self.port.permit.end();
        self.port.discard();
    }
}

impl PcmSink for Endpoint {
    fn allowed(&self) -> bool {
        self.port.active()
    }

    fn finish(&mut self) {
        self.port.permit.finish();
        self.port.discard();
    }

    fn server_stopped(&mut self) {
        self.port.permit.server_stopped();
        self.port.discard();
    }

    fn unsupported_format(&mut self) {
        self.port.permit.unsupported_format();
        self.port.discard();
    }

    fn renegotiated(&mut self) {
        self.port.renegotiated();
    }

    fn consume(&mut self, block: PcmBlock<'_>) -> bool {
        if (block.sample_rate, block.channels, block.bits_per_sample) != (48_000, 2, 16)
            || block.data.is_empty()
            || !block.data.len().is_multiple_of(4)
            || block.data.len() > PLAYBACK_SAMPLES * 2
            || !self.ready()
        {
            return false;
        }
        let Ok(mut queue) = self.port.samples.try_lock() else {
            return false;
        };
        // Reject a block that does not fit whole; never grow an unbounded queue.
        if queue.pcm.len() + block.data.len() / 2 > PLAYBACK_SAMPLES || !self.port.active() {
            if !self.port.active() {
                queue.clear();
            }
            return false;
        }
        for &[lo, hi] in block.data.as_chunks::<2>().0 {
            queue.pcm.push_back(i16::from_le_bytes([lo, hi]));
        }
        self.port.active()
    }
}

impl PcmSource for Endpoint {
    fn buffered_samples(&self) -> usize {
        self.port.buffered()
    }

    fn delivery_permit(&self) -> Option<&Permit> {
        Some(&self.port.permit)
    }

    fn allowed(&self) -> bool {
        self.port.active()
    }

    fn finish(&self) {
        self.port.permit.finish();
        self.port.discard();
    }

    fn server_stopped(&self) {
        self.port.permit.server_stopped();
        self.port.discard();
    }

    fn unsupported_format(&self) {
        self.port.permit.unsupported_format();
        self.port.discard();
    }

    fn renegotiated(&self) {
        self.port.renegotiated();
    }

    fn poll(&mut self, mono: &mut [i16]) -> SourceState {
        if mono.is_empty() || mono.len() > 1024 || !self.ready() {
            mono.fill(0);
            self.port.discard();
            return SourceState::End;
        }
        let Ok(mut queue) = self.port.samples.try_lock() else {
            mono.fill(0);
            return SourceState::Empty;
        };
        if !self.port.active() {
            queue.clear();
            mono.fill(0);
            return SourceState::End;
        }
        if mono.len() > queue.pcm.len() {
            mono.fill(0);
            return SourceState::Empty;
        }
        let n = mono.len();
        for (dst, sample) in mono.iter_mut().zip(queue.pcm.drain(..n)) {
            *dst = sample;
        }
        if self.port.active() {
            SourceState::Ready
        } else {
            mono.fill(0);
            queue.clear();
            SourceState::End
        }
    }
}

/// Build the duplex endpoints from independently granted permits. An already
/// revoked or missing direction is omitted instead of advertised to the peer.
pub fn attach(playback: Option<Permit>, capture: Option<Permit>, start: Start) -> Option<Audio> {
    let sink = playback.filter(Permit::allowed).map(|p| {
        Box::new(Endpoint::new(Direction::Playback, p, start.clone())) as Box<dyn PcmSink>
    });
    let source = capture
        .filter(Permit::allowed)
        .map(|p| Box::new(Endpoint::new(Direction::Capture, p, start)) as Box<dyn PcmSource>);
    match (sink, source) {
        (None, None) => None,
        (Some(sink), None) => Some(Audio::Playback(sink)),
        (None, Some(source)) => Some(Audio::Input(source)),
        (Some(sink), Some(source)) => Some(Audio::Duplex { source, sink }),
    }
}

/// Headless protocol loop for a host adapter or an integration harness. It
/// owns the same Sound/Audin processors as a desktop login and exposes raw
/// server payloads and encoded client frames, without any socket or device.
pub struct SessionAudio {
    speaker: Option<super::sound::Sound>,
    mic: Option<super::audin::Audin>,
}

impl SessionAudio {
    pub fn new(audio: Audio) -> Self {
        let (sink, source) = match audio {
            Audio::Playback(sink) => (Some(sink), None),
            Audio::Input(source) => (None, Some(source)),
            Audio::Duplex { source, sink } => (Some(sink), Some(source)),
        };
        Self {
            speaker: sink.map(super::sound::Sound::new),
            mic: source.map(super::audin::Audin::new),
        }
    }

    /// Feed one RDPSND payload; returns encoded server-facing frames.
    pub fn sound(&mut self, payload: &[u8]) -> Vec<Vec<u8>> {
        use ironrdp_svc::SvcProcessor;
        self.speaker
            .as_mut()
            .map(|sound| {
                sound
                    .process(payload)
                    .unwrap()
                    .into_iter()
                    .map(|message| message.encode_unframed_pdu().unwrap())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Feed one AUDIO_INPUT DVC payload; returns encoded DVC frames.
    pub fn capture(&mut self, payload: &[u8]) -> Vec<Vec<u8>> {
        use ironrdp_dvc::DvcProcessor;
        self.mic
            .as_mut()
            .map(|mic| encode_capture(mic.process(11, payload).unwrap()))
            .unwrap_or_default()
    }

    /// One bounded capture poll.
    pub fn pull_capture(&mut self) -> Vec<Vec<u8>> {
        self.mic
            .as_mut()
            .and_then(super::audin::Audin::pull)
            .map(encode_capture)
            .unwrap_or_default()
    }

    /// Normal login end for both directions.
    pub fn finish(&mut self) {
        if let Some(sound) = &mut self.speaker {
            sound.finish();
        }
        if let Some(mic) = &mut self.mic {
            mic.finish();
        }
    }

    /// DVC channel close (transport end) for capture.
    pub fn close_capture(&mut self) {
        use ironrdp_dvc::DvcProcessor;
        if let Some(mic) = &mut self.mic {
            mic.close(11);
        }
    }
}

fn encode_capture(packets: Vec<ironrdp_dvc::DvcMessage>) -> Vec<Vec<u8>> {
    ironrdp_dvc::encode_dvc_messages(11, packets, ironrdp_svc::ChannelFlags::empty())
        .unwrap()
        .into_iter()
        .map(|message| message.encode_unframed_pdu().unwrap())
        .collect()
}

#[cfg(test)]
mod duplex;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::audin::Audin;
    use ironrdp_dvc::DvcProcessor;
    use ptsr_model::rdp::audio::{State, once};

    #[test]
    fn revocation_during_poll_discards_ready_packet() {
        struct Revoked(bool);
        impl PcmSource for Revoked {
            fn allowed(&self) -> bool {
                self.0
            }
            fn poll(&mut self, data: &mut [i16]) -> SourceState {
                data.fill(123);
                self.0 = false;
                SourceState::Ready
            }
        }
        let mut mic = Audin::new(Box::new(Revoked(true)));
        let mono = [1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0, 0, 0];
        mic.process(1, &[1, 2, 0, 0, 0]).unwrap();
        let mut formats = vec![2, 1, 0, 0, 0, 27, 0, 0, 0];
        formats.extend(mono);
        mic.process(1, &formats).unwrap();
        let mut open = vec![3, 3, 0, 0, 0, 0, 0, 0, 0];
        open.extend(mono);
        assert_eq!(mic.process(1, &open).unwrap().len(), 2);
        assert!(mic.pull().is_none());
    }

    #[test]
    fn refused_adapter_reports_unavailable_without_retry() {
        let (ui, permit) = once();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = calls.clone();
        let start: Start = Arc::new(move |_| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            false
        });
        let Some(Audio::Input(mut source)) = attach(None, Some(permit), start) else {
            panic!("capture was not attached");
        };
        assert!(matches!(source.poll(&mut [0; 8]), SourceState::End));
        assert_eq!(ui.state(), State::Failed);
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(matches!(source.poll(&mut [0; 8]), SourceState::End));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn stopped_permit_is_not_advertised() {
        let (ui, permit) = once();
        ui.stop();
        let never: Start = Arc::new(|_| panic!("stopped direction must not start an adapter"));
        assert!(attach(Some(permit), None, never).is_none());
        assert_eq!(ui.state(), State::Stopped);
    }

    #[test]
    fn playback_overflow_and_stop_yield_silence() {
        let (ui, permit) = once();
        let mut endpoint = Endpoint::new(Direction::Playback, permit, Arc::new(|_| true));
        let port = endpoint.port.clone();
        let block = || PcmBlock {
            sample_rate: 48_000,
            channels: 2,
            bits_per_sample: 16,
            timestamp: 0,
            audio_timestamp: 0,
            number: 0,
            data: &[1; PLAYBACK_SAMPLES],
        };
        assert!(endpoint.consume(block()) && endpoint.consume(block()));
        assert!(!endpoint.consume(block()));
        drop(endpoint);
        let mut out = [1.0; 2];
        port.render(&mut out);
        assert_eq!(out, [0.0; 2]);
        assert_eq!(ui.state(), State::Finished);
        assert_eq!(port.buffered(), 0);
    }

    #[test]
    fn owner_thread_exits_on_stop() {
        let (ui, permit) = once();
        let port = Arc::new(Port {
            direction: Direction::Playback,
            permit,
            owner: AtomicU8::new(DIRECT),
            samples: Mutex::default(),
            rendered: AtomicU64::new(0),
            captured: AtomicU64::new(0),
        });
        let worker = port
            .clone()
            .spawn_owner(|_| Some(()))
            .expect("owner thread");
        ui.stop();
        worker.join().unwrap();
        assert_eq!(ui.state(), State::Stopped);
    }
}

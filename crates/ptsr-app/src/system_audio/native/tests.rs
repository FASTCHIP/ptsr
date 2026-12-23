//! Real CPAL configuration values and StreamTrait; no Host, Device or OS stream.
use super::*;
use crate::audio_headless::{
    mic_formats, mic_open, observe_audio_start, profile, sound_formats, wait, wave,
};
use crate::{LoginGrant, Requested};
use ptsr_model::rdp::audio::{Control, State, select_devices};
use ptsr_rdp::session::system_audio::SessionAudio;
use std::sync::{Mutex, mpsc::sync_channel};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(3);

fn range(channels: u16, hz: u32) -> SupportedStreamConfigRange {
    SupportedStreamConfigRange::new(
        channels,
        SampleRate(hz),
        SampleRate(hz),
        cpal::SupportedBufferSize::Unknown,
        SampleFormat::F32,
    )
}

#[derive(Clone, Default)]
struct Trace(Arc<Mutex<Vec<&'static str>>>);
impl Trace {
    fn add(&self, event: &'static str) {
        self.0.lock().unwrap().push(event);
    }
    fn expect(&self, expected: &[&str]) {
        assert_eq!(*self.0.lock().unwrap(), expected);
    }
}

struct FakeStream(Trace, bool);
impl StreamTrait for FakeStream {
    fn play(&self) -> Result<(), cpal::PlayStreamError> {
        self.0.add("play");
        if self.1 {
            Err(cpal::PlayStreamError::DeviceNotAvailable)
        } else {
            Ok(())
        }
    }
    fn pause(&self) -> Result<(), cpal::PauseStreamError> {
        self.0.add("pause");
        Ok(())
    }
}
impl Drop for FakeStream {
    fn drop(&mut self) {
        self.0.add("drop");
    }
}

fn connect(routes: AudioDevices) -> (SessionAudio, Option<Control>, Control, impl Fn()) {
    let (discover, start) = AudioDevices::deferred(move || routes);
    let mut list = discover();
    let (adapter, ready) = observe_audio_start(Some(start));
    let choice = select_devices(
        7,
        profile(),
        (80, 24),
        !list.playback.is_empty(),
        true,
        [list.playback.pop(), list.capture.pop()],
    )
    .unwrap();
    let request = crate::system_audio::admit(choice.command, adapter).unwrap();
    let Requested::RdpOnce(_, LoginGrant::Audio(audio)) = request else {
        panic!("expected one-shot grant")
    };
    let mut peer = SessionAudio::new(audio);
    peer.sound(&sound_formats());
    peer.capture(&[1, 2, 0, 0, 0]);
    peer.capture(&mic_formats());
    peer.capture(&mic_open(2));
    (peer, choice.output, choice.input.unwrap(), ready)
}

#[test]
fn d3_native_duplex_routes_pcm_and_releases_each_stream() {
    for (channels, hz, block) in [(1, 16_000, 1), (1, 48_000, 3), (2, 48_000, 6)] {
        let mut routes = AudioDevices::default();
        let output = Trace::default();
        let input = Trace::default();
        let (tx, speaker) = sync_channel(1);
        let trace = output.clone();
        register(
            &mut routes,
            "same",
            Direction::Playback,
            [range(2, 48_000)].into_iter(),
            move |cfg, io, fail| {
                assert_eq!((cfg.channels, cfg.sample_rate.0), (2, 48_000));
                trace.add("build");
                tx.try_send((io, fail)).ok()?;
                Some(FakeStream(trace.clone(), false))
            },
        );
        let (tx, mic) = sync_channel(1);
        let trace = input.clone();
        register(
            &mut routes,
            "same",
            Direction::Capture,
            [range(channels, hz)].into_iter(),
            move |cfg, io, fail| {
                assert_eq!((cfg.channels, cfg.sample_rate.0), (channels, hz));
                trace.add("build");
                tx.try_send((io, fail)).ok()?;
                Some(FakeStream(trace.clone(), false))
            },
        );
        let (mut peer, out, capture, ready) = connect(routes);
        let out = out.unwrap();
        output.expect(&[]);
        input.expect(&[]);
        assert_eq!(peer.sound(&wave(&[8192, -16384], 1, 1)).len(), 1);
        ready();
        input.expect(&[]);
        assert!(peer.pull_capture().is_empty());
        ready();
        let (Io::Render(render), _) = speaker.recv_timeout(WAIT).unwrap() else {
            panic!()
        };
        let (Io::Record(mut record), fail) = mic.recv_timeout(WAIT).unwrap() else {
            panic!()
        };
        let mut pair = [0.0; 2];
        render(&mut pair);
        assert_eq!(pair, [0.25, -0.5]);
        record(&[0.5; 6][..block]);
        assert!(peer.pull_capture().is_empty());
        record(&[-0.25; 6][..block]);
        assert_eq!(peer.pull_capture()[1], [48, 11, 6, 0, 64, 0, 224]);
        record(&[0.5; 12]);
        if channels == 2 {
            fail();
            wait(|| capture.state() == State::Failed);
        } else {
            capture.stop();
            wait(|| capture.state() == State::Stopped);
        }
        input.expect(&["build", "play", "pause", "drop"]);
        record(&[1.0; 12]);
        assert!(peer.pull_capture().is_empty());
        output.expect(&["build", "play"]);
        assert_eq!(peer.sound(&wave(&[-8192, 16384, 1, 2], 2, 2)).len(), 1);
        render(&mut pair);
        assert_eq!(pair, [-0.25, 0.5]);
        peer.finish();
        wait(|| out.state() == State::Finished);
        output.expect(&["build", "play", "pause", "drop"]);
        render(&mut pair);
        assert_eq!(pair, [0.0; 2]);
    }
}

#[test]
fn d3_native_refusal_and_revocation_during_build_never_retry() {
    for mode in ["build", "play", "stop"] {
        let mut routes = AudioDevices::default();
        let trace = Trace::default();
        let log = trace.clone();
        let (tx, opening) = sync_channel(1);
        register(
            &mut routes,
            "Mic",
            Direction::Capture,
            [range(1, 16_000)].into_iter(),
            move |_, io, _| {
                log.add("build");
                let (done, pending) = sync_channel(1);
                tx.try_send((io, done)).ok()?;
                pending.recv_timeout(WAIT).ok()?;
                (mode != "build").then(|| FakeStream(log.clone(), mode == "play"))
            },
        );
        let (mut peer, out, mic, _ready) = connect(routes);
        assert!(out.is_none());
        assert!(peer.pull_capture().is_empty());
        let (Io::Record(mut record), done) = opening.recv_timeout(WAIT).unwrap() else {
            panic!()
        };
        record(&[1.0; 2]);
        assert!(peer.pull_capture().is_empty());
        if mode == "stop" {
            mic.stop();
        }
        done.send(()).unwrap();
        let expected = if mode == "stop" {
            State::Stopped
        } else {
            State::Failed
        };
        wait(|| mic.state() == expected);
        record(&[0.5; 2]);
        assert!(peer.pull_capture().is_empty());
        match mode {
            "stop" => trace.expect(&["build", "drop"]),
            "play" => trace.expect(&["build", "play", "drop"]),
            _ => trace.expect(&["build"]),
        }
    }
}

#[test]
fn d3_native_rejects_incompatible_configs_and_prefers_exact_mono() {
    let wrong = SupportedStreamConfigRange::new(
        2,
        SampleRate(48_000),
        SampleRate(48_000),
        cpal::SupportedBufferSize::Unknown,
        SampleFormat::I16,
    );
    for direction in [Direction::Playback, Direction::Capture] {
        assert!(
            choose(
                direction,
                [wrong, range(2, 44_100), range(6, 48_000)].into_iter()
            )
            .is_none()
        );
    }
    assert!(choose(Direction::Playback, [range(1, 48_000)].into_iter()).is_none());
    let picked = choose(
        Direction::Capture,
        [range(2, 48_000), range(1, 16_000), range(1, 48_000)].into_iter(),
    )
    .unwrap();
    assert_eq!((picked.channels, picked.sample_rate.0), (1, 16_000));
}

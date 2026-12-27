//! One-shot audio admission. Only the opt-in desktop factory discovers devices.
#[cfg(all(windows, feature = "desktop", feature = "system-audio"))]
pub(crate) mod native;
#[cfg(all(target_os = "linux", feature = "desktop"))]
pub(crate) mod pipewire;
use crate::{Command, Event, LoginGrant, Requested, Stage};
use ptsr_model::rdp::audio::{Device, DeviceList};
use ptsr_rdp::session::system_audio::{Direction, Port, Start, attach};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::time::Duration;

/// The consent page and controller are built from the same immutable snapshot.
/// Registration does not open anything. A stale selection never falls back to
/// a default microphone or a device with the same label.
#[derive(Default)]
pub struct AudioDevices(Vec<(Direction, Device, Start)>);

/// Stream callbacks are valid only for this login. The opener returns the
/// running stream, or None on refusal. Its destructor runs on the same thread
/// that opened it and must stop callbacks before releasing the device.
pub type PlaybackCallback = Box<dyn Fn(&mut [f32]) + Send + Sync>;
pub type CaptureCallback = Box<dyn Fn(&[f32]) -> bool + Send + Sync>;
pub type AudioFailure = Box<dyn Fn() + Send + Sync>;

impl AudioDevices {
    /// Publish exactly the routes corresponding to the UI snapshot. The
    /// controller never triggers discovery, even for an early command.
    #[cfg(feature = "desktop")]
    pub(crate) fn deferred(
        factory: impl FnOnce() -> Self + Send + 'static,
    ) -> (ptsr_desktop::AudioDiscovery, Start) {
        let routes = Arc::new(std::sync::OnceLock::<Start>::new());
        let reader = routes.clone();
        let start: Start = Arc::new(move |port| reader.get().is_some_and(|open| open(port)));
        let discover = Box::new(move || {
            let (list, adapter) = factory().split();
            if let Some(adapter) = adapter {
                let _ = routes.set(adapter);
            }
            list
        });
        (discover, start)
    }

    /// Refresh the catalog only on explicit request. Existing streams own their
    /// callbacks. Stale device handles are never resolved by ordinal or label.
    #[cfg(feature = "desktop")]
    pub(crate) fn refreshable(
        factory: fn() -> Self,
    ) -> (
        ptsr_desktop::AudioDiscovery,
        Start,
        ptsr_desktop::AudioRefresh,
    ) {
        let routes = Arc::new(std::sync::Mutex::new(None::<Start>));
        let reader = routes.clone();
        let start: Start = Arc::new(move |port| {
            let current = reader.lock().ok().and_then(|v| v.clone());
            current.is_some_and(|open| open(port))
        });
        let rescan: ptsr_desktop::AudioRefresh = Arc::new(move || {
            let (list, adapter) = factory().split();
            let Ok(mut slot) = routes.lock() else {
                return DeviceList::default();
            };
            *slot = adapter;
            list
        });
        let first = rescan.clone();
        (Box::new(move || first()), start, rescan)
    }
    /// Interleaved stereo, 48 kHz. The callback fills underruns with silence.
    pub fn playback<S: 'static>(
        &mut self,
        label: &str,
        open: impl Fn(PlaybackCallback, AudioFailure) -> Option<S> + Send + Sync + 'static,
    ) -> bool {
        let open = Arc::new(open);
        self.register(
            Direction::Playback,
            label,
            Arc::new(move |port| {
                let open = open.clone();
                port.spawn_owner(move |port| {
                    let output = port.clone();
                    let failed = port.clone();
                    open(
                        Box::new(move |samples| output.render(samples)),
                        Box::new(move || failed.fail()),
                    )
                })
                .is_some()
            }),
        )
    }

    /// Mono, 16 kHz. A rejected callback block must not be retried or queued.
    pub fn capture<S: 'static>(
        &mut self,
        label: &str,
        open: impl Fn(CaptureCallback, AudioFailure) -> Option<S> + Send + Sync + 'static,
    ) -> bool {
        self.capture_with(label, Port::record, open)
    }

    /// Interleaved float stereo at 48 kHz, like playback. Submit whole frames
    /// in order; a refused block must not be queued or retried.
    pub fn capture_stereo_48k<S: 'static>(
        &mut self,
        label: &str,
        open: impl Fn(CaptureCallback, AudioFailure) -> Option<S> + Send + Sync + 'static,
    ) -> bool {
        self.capture_with(label, Port::record_stereo_48k, open)
    }

    fn capture_with<S: 'static>(
        &mut self,
        label: &str,
        record: fn(&Port, &[f32]) -> bool,
        open: impl Fn(CaptureCallback, AudioFailure) -> Option<S> + Send + Sync + 'static,
    ) -> bool {
        let open = Arc::new(open);
        self.register(
            Direction::Capture,
            label,
            Arc::new(move |port| {
                let open = open.clone();
                port.spawn_owner(move |port| {
                    let input = port.clone();
                    let failed = port.clone();
                    open(
                        Box::new(move |samples| record(&input, samples)),
                        Box::new(move || failed.fail()),
                    )
                })
                .is_some()
            }),
        )
    }

    pub fn register(&mut self, direction: Direction, label: &str, start: Start) -> bool {
        let label = label.trim();
        if label.is_empty() || label.len() > 256 || label.chars().any(char::is_control) {
            return false;
        }
        self.0.push((direction, Device::new(label), start));
        true
    }

    pub fn split(self) -> (DeviceList, Option<Start>) {
        let mut list = DeviceList::default();
        if self.0.is_empty() {
            return (list, None);
        }
        for (direction, device, _) in &self.0 {
            match direction {
                Direction::Playback => list.playback.push(device.clone()),
                Direction::Capture => list.capture.push(device.clone()),
            }
        }
        let start: Start = Arc::new(move |port| {
            let Some(selected) = port.device() else {
                return false;
            };
            self.0
                .iter()
                .find(|(direction, device, _)| {
                    *direction == port.direction() && device.same_registration(selected)
                })
                .is_some_and(|(_, _, open)| port.active() && open(port.clone()))
        });
        (list, Some(start))
    }
}

/// Controller-only starts have no desktop registration or device consent.
pub(super) fn provider() -> Option<Start> {
    AudioDevices::default().split().1
}

/// Turn the queued one-shot command into a login grant. `backend` is captured
/// from the host at controller start; no device is probed here.
pub(super) fn admit(command: Command, backend: Option<Start>) -> Result<Requested, Box<Event>> {
    let Command::ConnectAudioOnce {
        pane,
        target,
        playback,
        capture,
        ..
    } = command
    else {
        unreachable!("audio command only")
    };
    let audio = match backend {
        Some(start) => attach(playback, capture, start),
        None => {
            for permit in [playback, capture].into_iter().flatten() {
                permit.fail();
            }
            None
        }
    };
    audio
        .map(|audio| Requested::RdpOnce(target, LoginGrant::Audio(audio)))
        .ok_or_else(|| {
            Box::new(Event::State {
                pane,
                stage: Stage::Failed,
                message: "Системный звук недоступен / System audio unavailable".into(),
            })
        })
}

#[cfg(test)]
struct LocalStream {
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

#[cfg(test)]
impl Drop for LocalStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
fn open_local(port: &Arc<Port>) -> Option<LocalStream> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let endpoint = port.clone();
    let worker = std::thread::Builder::new()
        .name("ptsr-audio-local".into())
        .spawn(move || match endpoint.direction() {
            Direction::Playback => {
                // 480 stereo frames = 10 ms at 48 kHz; render always yields
                // silence on underrun, stop or failure.
                let mut block = [0.0f32; 960];
                while endpoint.active() && !flag.load(Ordering::Acquire) {
                    endpoint.render(&mut block);
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            Direction::Capture => {
                // 160 mono samples = 10 ms at 16 kHz. The synthetic microphone
                // is silence, never data from a real microphone.
                let silent = [0.0f32; 160];
                while endpoint.active() && !flag.load(Ordering::Acquire) {
                    let _ = endpoint.record(&silent);
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        })
        .ok()?;
    Some(LocalStream {
        stop,
        worker: Some(worker),
    })
}

#[cfg(test)]
fn simulated_provider() -> Start {
    Arc::new(|port| port.spawn_owner(open_local).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ptsr_model::rdp::audio::{State, once, select};
    use ptsr_rdp::session::system_audio::Port;
    use std::sync::Arc;

    fn target() -> crate::ProfileMeta {
        crate::ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            tags: vec![],
            id: "audio".into(),
            name: "Synthetic".into(),
            folder: String::new(),
            protocol: crate::Protocol::Rdp,
            host: "fixture.invalid".into(),
            port: 3389,
            username: String::new(),
            has_password: false,
        }
    }

    #[test]
    fn missing_adapter_fails_both_permits_and_reports_unavailable() {
        let selection = select(4, target(), (80, 24), true, true).unwrap();
        let output = selection.output.unwrap();
        let input = selection.input.unwrap();
        assert!(provider().is_none());
        let event = admit(selection.command, provider()).err().unwrap();
        assert!(matches!(
            *event,
            Event::State {
                pane: 4,
                stage: Stage::Failed,
                ..
            }
        ));
        assert_eq!(output.state(), State::Failed);
        assert_eq!(input.state(), State::Failed);
    }

    #[test]
    fn admission_is_lazy_and_preserves_the_selected_directions() {
        let selection = select(2, target(), (80, 24), true, true).unwrap();
        let output = selection.output.unwrap();
        let input = selection.input.unwrap();
        let fake: Start = Arc::new(|_: Arc<Port>| panic!("admission must not open audio"));
        let request = admit(selection.command, Some(fake)).unwrap();
        let Requested::RdpOnce(_, LoginGrant::Audio(audio)) = request else {
            panic!("expected one-shot audio grant");
        };
        assert!(matches!(audio, crate::Audio::Duplex { .. }));
        assert_eq!(
            (output.state(), input.state()),
            (State::Waiting, State::Waiting)
        );

        let selection = select(3, target(), (80, 24), false, true).unwrap();
        let output = selection.output;
        let input = selection.input.unwrap();
        let fake: Start = Arc::new(|_: Arc<Port>| panic!("admission must not open audio"));
        let request = admit(selection.command, Some(fake)).unwrap();
        let Requested::RdpOnce(_, LoginGrant::Audio(audio)) = request else {
            panic!("expected one-shot audio grant");
        };
        assert!(matches!(audio, crate::Audio::Input(_)));
        assert!(output.is_none() && input.state() == State::Waiting);
    }

    #[test]
    fn revoked_selection_is_not_admitted() {
        let selection = select(5, target(), (80, 24), true, false).unwrap();
        let output = selection.output.unwrap();
        output.stop();
        let fake: Start = Arc::new(|_: Arc<Port>| panic!("revoked selection must not start"));
        let event = admit(selection.command, Some(fake)).err().unwrap();
        assert!(matches!(*event, Event::State { pane: 5, .. }));
        assert_eq!(output.state(), State::Stopped);
    }

    #[test]
    fn builtin_local_adapter_runs_owner_threads_and_releases_without_devices() {
        use crate::{Audio, PcmBlock, SourceState};
        use ptsr_rdp::session::system_audio::Direction;
        let (out, play) = once();
        let (mic, record) = once();
        let actual = simulated_provider();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let capture = seen.clone();
        let probe: Start = Arc::new(move |port: Arc<Port>| {
            capture.lock().unwrap().push(port.clone());
            actual(port)
        });
        let Some(Audio::Duplex {
            mut source,
            mut sink,
        }) = attach(Some(play), Some(record), probe)
        else {
            panic!("local adapter did not attach");
        };
        let wait = |mut ok: Box<dyn FnMut() -> bool>| {
            let end = std::time::Instant::now() + Duration::from_secs(2);
            while !ok() {
                assert!(std::time::Instant::now() < end, "local adapter stalled");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        // Playback opens on the first negotiated block and drains on its owner thread.
        let pcm = [0u8; 16];
        assert!(sink.consume(PcmBlock {
            sample_rate: 48_000,
            channels: 2,
            bits_per_sample: 16,
            timestamp: 0,
            audio_timestamp: 0,
            number: 0,
            data: &pcm,
        }));
        // Capture opens on the first poll; the synthetic microphone is silence.
        let mut mono = [7i16; 8];
        assert!(matches!(source.poll(&mut mono), SourceState::Empty));
        assert_eq!(mono, [0; 8]);
        let ports = seen.lock().unwrap().clone();
        assert_eq!(ports.len(), 2);
        let (playback, microphone) = (
            ports
                .iter()
                .find(|p| p.direction() == Direction::Playback)
                .unwrap()
                .clone(),
            ports
                .iter()
                .find(|p| p.direction() == Direction::Capture)
                .unwrap()
                .clone(),
        );
        wait(Box::new(|| playback.rendered_frames() >= 480));
        wait(Box::new(|| microphone.captured_samples() >= 160));
        wait(Box::new(|| {
            out.state() == State::Streaming && mic.state() == State::Streaming
        }));
        out.stop();
        mic.stop();
        wait(Box::new(|| {
            out.state() == State::Stopped && mic.state() == State::Stopped
        }));
        assert!(!playback.active() && !microphone.active());
        assert_eq!(playback.buffered(), 0);
        assert!(!playback.record(&[0.5]));
        let mut silence = [1.0; 4];
        playback.render(&mut silence);
        assert_eq!(silence, [0.0; 4]);
        let before = microphone.captured_samples();
        assert!(!microphone.record(&[0.5]));
        assert_eq!(microphone.captured_samples(), before);
        assert!(matches!(source.poll(&mut mono), SourceState::End));
        assert_eq!(mono, [0; 8]);
    }

    #[test]
    fn adapter_controller_starts_and_shuts_down_without_opening_audio() {
        let dir = tempfile::tempdir().unwrap();
        let fake: Start = Arc::new(|_: Arc<Port>| panic!("no grant was issued"));
        let (tx, rx, backend) = crate::start_with_audio_adapter(dir.path(), Some(fake)).unwrap();
        drop(tx);
        drop(rx);
        backend.join().unwrap();
    }

    #[test]
    fn ordinary_start_does_not_advertise_the_simulator() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx, backend) = crate::start(dir.path()).unwrap();
        assert!(provider().is_none());
        let (list, adapter) = AudioDevices::default().split();
        assert!(list.playback.is_empty() && list.capture.is_empty());
        assert!(adapter.is_none());
        drop(tx);
        drop(rx);
        backend.join().unwrap();
    }
}

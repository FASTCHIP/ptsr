//! Synthetic peers only: no transport, real devices or platform runtime.
use super::*;
use crate::session::{audin::Audin, sound::Sound};
use ironrdp_dvc::DvcProcessor;
use ironrdp_svc::SvcProcessor;
use ptsr_model::rdp::audio::{Control, State, once};
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const LIMIT: Duration = Duration::from_secs(3);
const MONO: [u8; 18] = [1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0, 0, 0];
const PCM: [u8; 18] = [1, 0, 2, 0, 128, 187, 0, 0, 0, 238, 2, 0, 4, 0, 16, 0, 0, 0];
const WAVE: [u8; 24] = [
    13, 0, 20, 0, 9, 8, 0, 0, 4, 0, 0, 0, 7, 0, 0, 0, 0, 128, 0, 64, 0, 32, 0, 192,
];

fn formats() -> Vec<u8> {
    let mut offer = vec![0; 24];
    offer[0] = 7;
    offer[2] = 38;
    offer[18] = 1;
    offer[21] = 8;
    offer.extend(PCM);
    offer
}

fn mic_formats() -> Vec<u8> {
    let mut list = vec![2, 1, 0, 0, 0, 27, 0, 0, 0];
    list.extend(MONO);
    list
}

fn mic_open(frames: u32) -> Vec<u8> {
    let mut open = vec![3];
    open.extend(frames.to_le_bytes());
    open.extend([0, 0, 0, 0]);
    open.extend(MONO);
    open
}

fn wave(samples: &[i16], timestamp: u16, number: u8) -> Vec<u8> {
    let body = 12 + samples.len() * 2;
    let mut packet = vec![13, 0];
    packet.extend(u16::try_from(body).unwrap().to_le_bytes());
    packet.extend(timestamp.to_le_bytes());
    packet.extend([0, 0, number, 0, 0, 0]);
    packet.extend(7u32.to_le_bytes());
    for sample in samples {
        packet.extend(sample.to_le_bytes());
    }
    packet
}

fn finish<T>(job: JoinHandle<T>) -> T {
    let deadline = Instant::now() + LIMIT;
    while !job.is_finished() {
        assert!(Instant::now() < deadline, "worker did not exit");
        thread::sleep(Duration::from_millis(1));
    }
    job.join().unwrap()
}

fn frames(packets: Vec<ironrdp_dvc::DvcMessage>) -> Vec<Vec<u8>> {
    ironrdp_dvc::encode_dvc_messages(11, packets, ironrdp_svc::ChannelFlags::empty())
        .unwrap()
        .into_iter()
        .map(|msg| msg.encode_unframed_pdu().unwrap())
        .collect()
}

struct Pair {
    speaker: Sound,
    mic: Audin,
    output: Control,
    input: Control,
    openings: Receiver<Arc<Port>>,
}

fn opened() -> Pair {
    opened_with(4)
}

fn opened_with(block_frames: u32) -> Pair {
    let (output, play) = once();
    let (input, record) = once();
    let (tx, openings) = sync_channel(2);
    let start: Start = Arc::new(move |port| tx.try_send(port).is_ok());
    let Some(Audio::Duplex { source, sink }) = attach(Some(play), Some(record), start) else {
        panic!("duplex was not attached");
    };
    let mut speaker = Sound::new(sink);
    let mut mic = Audin::new(source);
    assert!(speaker.process(&WAVE).unwrap().is_empty());
    let offer = formats();
    let reply = speaker.process(&offer).unwrap();
    let mut expected = offer;
    expected[4] = 1;
    assert_eq!(reply[0].encode_unframed_pdu().unwrap(), expected);
    assert_eq!(
        reply[1].encode_unframed_pdu().unwrap(),
        [12, 0, 4, 0, 2, 0, 0, 0]
    );
    let version = frames(mic.process(11, &[1, 2, 0, 0, 0]).unwrap());
    assert_eq!(version, [vec![0x30, 11, 1, 2, 0, 0, 0]]);
    let selected = frames(mic.process(11, &mic_formats()).unwrap());
    assert_eq!(
        selected,
        [vec![0x30, 11, 5], [vec![0x30, 11], mic_formats()].concat()]
    );
    assert!(mic.pull().is_none());
    assert_eq!(
        frames(mic.process(11, &mic_open(block_frames)).unwrap()),
        [vec![0x30, 11, 7, 0, 0, 0, 0], vec![0x30, 11, 4, 0, 0, 0, 0]]
    );
    assert!(openings.try_recv().is_err());
    Pair {
        speaker,
        mic,
        input,
        output,
        openings,
    }
}

impl Pair {
    fn begin(&mut self, direction: Direction) -> Arc<Port> {
        match direction {
            Direction::Playback => {
                let ack = self.speaker.process(&WAVE).unwrap();
                assert_eq!(ack.len(), 1);
                assert_eq!(
                    ack[0].encode_unframed_pdu().unwrap(),
                    [5, 0, 4, 0, 9, 8, 4, 0]
                );
            }
            Direction::Capture => assert!(self.mic.pull().is_none()),
        }
        let port = self.openings.recv_timeout(LIMIT).unwrap();
        assert_eq!(port.direction(), direction);
        port
    }
}

#[test]
fn d3_stereo_capture_bounds_flush_and_fragmentation() {
    let mut pair = opened_with(2);
    let input = pair.begin(Direction::Capture);
    assert!(input.record_stereo_48k(&[0.5; 4]));
    assert_eq!(pair.input.state(), State::Waiting);
    assert_eq!((input.buffered(), input.captured_samples()), (0, 0));
    assert!(!input.record_stereo_48k(&[0.0; 3]));
    assert!(!input.record_stereo_48k(&[0.5, 0.5, f32::NAN, 1.0]));
    assert!(!input.record_stereo_48k(&vec![0.0; CAPTURE_SAMPLES * 6 + 2]));
    assert!(input.record_stereo_48k(&[-1.0, -1.0]));
    assert!(input.record_stereo_48k(&[f32::MAX; 6]));
    assert_eq!(
        frames(pair.mic.pull().unwrap())[1],
        [48, 11, 6, 0, 0, 255, 127]
    );
    assert!(input.record_stereo_48k(&vec![1.0; CAPTURE_SAMPLES * 6]));
    assert_eq!(input.buffered(), input.capacity());
    assert!(input.record_stereo_48k(&[-0.5; 16]));
    assert_eq!(input.buffered(), 2);
    assert_eq!(
        frames(pair.mic.pull().unwrap())[1],
        [48, 11, 6, 0, 192, 0, 192]
    );
    assert!(input.record_stereo_48k(&[0.5; 12]));
    pair.input.stop();
    let queue = input.samples.lock().unwrap();
    assert!(queue.pcm.is_empty());
    assert_eq!((queue.frames, queue.sum), (0, 0.0));
    drop(queue);
    assert!(pair.mic.pull().is_none());
}

#[test]
fn d3_idle_tick_keeps_short_open_in_order_and_revokes_before_send() {
    use crate::session::{Failure, Step, after_inbound};
    for ended in [Ok(Step::Closed), Err(Failure::Transport)] {
        assert_eq!(after_inbound(ended, || panic!("late audio")), ended);
    }
    for block in [160, 16, 1] {
        let mut pair = opened_with(block);
        let input = pair.begin(Direction::Capture);
        let mut generated = 0i16;
        let mut received = 0i16;
        let mut elapsed = Duration::ZERO;
        let mut next = Duration::from_millis(10);
        for _ in 0..40 {
            elapsed += crate::session::ACTIVE_POLL;
            while next <= elapsed {
                let samples = std::array::from_fn::<_, 160, _>(|_| {
                    generated += 1;
                    f32::from(generated) / 32768.0
                });
                assert!(input.record(&samples));
                next += Duration::from_millis(10);
            }
            let step = after_inbound(Ok(Step::Idle), || {
                let batch = frames(pair.mic.pull_tick().unwrap());
                pair.mic
                    .deliver(|| {
                        assert!(batch.len().is_multiple_of(2));
                        for [header, data] in batch.as_chunks::<2>().0 {
                            assert_eq!(header, &[0x30, 11, 5]);
                            assert_eq!(&data[..3], &[0x30, 11, 6]);
                            assert_eq!(data.len(), 3 + 2 * block as usize);
                            for sample in data[3..].as_chunks::<2>().0 {
                                received += 1;
                                assert_eq!(i16::from_le_bytes(*sample), received);
                            }
                        }
                    })
                    .unwrap();
                Ok(())
            });
            assert_eq!(step, Ok(Step::Idle));
            assert_eq!(received, generated);
            assert_eq!(input.buffered(), 0);
        }
        assert!(input.record(&[0.25; 4096]));
        let updated = after_inbound(Ok(Step::Updated), || {
            let batch = pair.mic.pull_tick().unwrap();
            assert_eq!(batch.len(), 2 * (1024 / block as usize));
            Ok(())
        });
        assert_eq!(updated, Ok(Step::Updated));
        assert!(input.buffered() >= 3072);
        assert!(pair.mic.pull_tick().is_some());
        pair.input.stop();
        assert_eq!(input.buffered(), 0);
        assert!(pair.mic.deliver(|| panic!("revoked batch")).is_none());
        assert!(pair.mic.pull_tick().is_none());
    }
}

#[test]
fn d3_reoffer_discards_partial_stereo_before_next_wave() {
    let mut pair = opened();
    let port = pair.begin(Direction::Playback);
    let mut frame = [0.0; 2];
    port.render(&mut frame);
    assert_eq!(frame, [-1.0, 0.5]);
    assert_eq!(port.buffered(), 2);
    assert_eq!(pair.speaker.process(&formats()).unwrap().len(), 2);
    assert_eq!(port.buffered(), 0);
    port.render(&mut frame);
    assert_eq!(frame, [0.0; 2]);
    assert_eq!(pair.output.state(), State::Waiting);
    let next = wave(&[8192, 16384], 10, 5);
    assert_eq!(pair.speaker.process(&next).unwrap().len(), 1);
    port.render(&mut frame);
    assert_eq!(frame, [0.25, 0.5]);
    assert_eq!(pair.output.state(), State::Streaming);
}

#[test]
fn d3_idle_stop_flushes_both_fifos_without_packet_or_drop() {
    let mut pair = opened();
    let output = pair.begin(Direction::Playback);
    let input = pair.begin(Direction::Capture);
    assert!(input.record(&[0.5; 4]));
    assert_eq!((output.buffered(), input.buffered()), (4, 4));
    pair.output.stop();
    assert_eq!(pair.output.state(), State::Stopped);
    assert_eq!((output.buffered(), input.buffered()), (0, 4));
    pair.input.stop();
    assert_eq!(input.buffered(), 0);
    assert_eq!(pair.input.state(), State::Stopped);
    let mut late = [1.0; 4];
    output.render(&mut late);
    assert_eq!(late, [0.0; 4]);
    assert!(!input.record(&[0.25; 4]));
    assert!(pair.mic.pull().is_none());
}

#[test]
fn duplex_is_independent_and_opens_each_direction_once() {
    let mut pair = opened();
    let playback = pair.begin(Direction::Playback);
    assert_eq!(playback.direction(), Direction::Playback);
    assert!(pair.openings.try_recv().is_err());
    let capture = pair.begin(Direction::Capture);
    assert_eq!(capture.direction(), Direction::Capture);
    assert!(pair.openings.try_recv().is_err());
    // The second Wave2 does not call Start again.
    assert_eq!(pair.speaker.process(&WAVE).unwrap().len(), 1);
    assert!(pair.openings.try_recv().is_err());
    assert_eq!(pair.output.state(), State::Waiting);
    let mut rendered = [0.0; 2];
    playback.render(&mut rendered);
    assert_eq!(pair.output.state(), State::Streaming);
    assert_eq!(pair.input.state(), State::Waiting);
}

#[test]
fn playback_renders_negotiated_block_and_silence_after_stop() {
    let mut pair = opened();
    let playback = pair.begin(Direction::Playback);
    assert!(!playback.record(&[0.5]));
    let mut rendered = [1.0; 4];
    playback.render(&mut rendered);
    assert_eq!(rendered, [-1.0, 0.5, 0.25, -0.5]);
    assert_eq!(pair.output.state(), State::Streaming);
    // An empty FIFO renders silence instead of waiting.
    playback.render(&mut rendered);
    assert_eq!(rendered, [0.0; 4]);
    pair.output.stop();
    // A stop racing a callback still produces silence.
    pair.speaker.process(&WAVE).unwrap();
    let mut late = [1.0; 4];
    playback.render(&mut late);
    assert_eq!(late, [0.0; 4]);
    assert_eq!(pair.output.state(), State::Stopped);
    assert!(!playback.active());
    assert!(pair.speaker.process(&WAVE).unwrap().is_empty());
}

#[test]
fn capture_sends_only_complete_blocks_and_drops_stale_backlog() {
    let mut pair = opened();
    let capture = pair.begin(Direction::Capture);
    assert!(!capture.record(&[f32::NAN]));
    assert!(!capture.record(&[0.5; CAPTURE_SAMPLES + 1]));
    assert!(capture.record(&[-0.25, 0.5]));
    assert!(capture.record(&[1.0, -1.0, 0.75, 0.75, 0.75, 0.75]));
    let packets = frames(pair.mic.pull().unwrap());
    assert_eq!(
        packets,
        [
            vec![0x30, 11, 5],
            vec![0x30, 11, 6, 0, 224, 0, 64, 255, 127, 0, 128]
        ]
    );
    assert_eq!(pair.input.state(), State::Streaming);
    let rest = frames(pair.mic.pull().unwrap());
    assert_eq!(
        rest,
        [
            vec![0x30, 11, 5],
            vec![0x30, 11, 6, 0, 96, 0, 96, 0, 96, 0, 96]
        ]
    );
    assert!(pair.mic.pull().is_none());
    // A block that would exceed the FIFO drops the stale backlog first.
    assert!(capture.record(&[0.25; CAPTURE_SAMPLES - 1]));
    assert!(capture.record(&[0.25, 0.5]));
    assert!(pair.mic.pull().is_none());
    assert!(capture.record(&[0.25; 4]));
    assert!(pair.mic.pull().is_some());
}

#[test]
fn revocation_before_and_during_delivery_stops_only_its_direction() {
    let mut pair = opened();
    let playback = pair.begin(Direction::Playback);
    let capture = pair.begin(Direction::Capture);
    assert!(capture.record(&[0.5; 8]));
    let (started, entered) = sync_channel(1);
    let (release, wait) = sync_channel(1);
    let (mut mic, input) = (pair.mic, pair.input);
    let writer = thread::spawn(move || {
        let block = frames(mic.pull().unwrap());
        mic.deliver(|| {
            started.try_send(block).unwrap();
            wait.recv_timeout(LIMIT).unwrap();
        })
        .unwrap();
        assert!(mic.pull().is_none());
        assert!(mic.deliver(|| panic!("late block")).is_none());
        mic
    });
    let block = entered.recv_timeout(LIMIT).unwrap();
    assert_eq!(block[1], [0x30, 11, 6, 0, 64, 0, 64, 0, 64, 0, 64]);
    input.stop();
    assert_eq!(input.state(), State::Stopping);
    assert!(!capture.record(&[0.5; 4]));
    let mut out = [0.0; 4];
    playback.render(&mut out);
    assert_eq!(out, [-1.0, 0.5, 0.25, -0.5]);
    release.try_send(()).unwrap();
    let mut mic = finish(writer);
    assert_eq!(input.state(), State::Stopped);
    assert!(mic.pull().is_none());
    pair.output.stop();
    assert_eq!(pair.output.state(), State::Stopped);
    playback.render(&mut out);
    assert_eq!(out, [0.0; 4]);
}

#[test]
fn revoked_before_formats_and_late_reoffer_are_silent() {
    let (output, play) = once();
    let (input, record) = once();
    let never: Start = Arc::new(|_| panic!("revoked direction must not start"));
    let Some(Audio::Duplex { source, sink }) = attach(Some(play), Some(record), never) else {
        panic!()
    };
    let mut speaker = Sound::new(sink);
    let mut mic = Audin::new(source);
    output.stop();
    input.stop();
    assert!(speaker.process(&formats()).unwrap().is_empty());
    assert!(speaker.process(&WAVE).unwrap().is_empty());
    assert!(mic.process(11, &[1, 2, 0, 0, 0]).unwrap().is_empty());
    assert!(mic.pull().is_none());
    assert_eq!(
        (output.state(), input.state()),
        (State::Stopped, State::Stopped)
    );
}

#[test]
fn second_open_failure_cannot_hold_first_stop_or_retry() {
    for (first, second) in [
        (Direction::Playback, Direction::Capture),
        (Direction::Capture, Direction::Playback),
    ] {
        let (output, play) = once();
        let (input, record) = once();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = calls.clone();
        let (tx, opens) = sync_channel(2);
        let start: Start = Arc::new(move |port| {
            if count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                tx.try_send(port).unwrap();
                true
            } else {
                false
            }
        });
        let Some(Audio::Duplex { source, sink }) = attach(Some(play), Some(record), start) else {
            panic!()
        };
        let mut speaker = Sound::new(sink);
        let mut mic = Audin::new(source);
        assert_eq!(speaker.process(&formats()).unwrap().len(), 2);
        mic.process(1, &[1, 2, 0, 0, 0]).unwrap();
        mic.process(1, &mic_formats()).unwrap();
        mic.process(1, &mic_open(1024)).unwrap();
        let first_port = match first {
            Direction::Playback => {
                speaker.process(&WAVE).unwrap();
                opens.recv_timeout(LIMIT).unwrap()
            }
            Direction::Capture => {
                assert!(mic.pull().is_none());
                opens.recv_timeout(LIMIT).unwrap()
            }
        };
        assert_eq!(first_port.direction(), first);
        match second {
            Direction::Playback => assert!(speaker.process(&WAVE).unwrap().is_empty()),
            Direction::Capture => assert!(mic.pull().is_none()),
        }
        let (running, failing) = match first {
            Direction::Playback => (&output, &input),
            Direction::Capture => (&input, &output),
        };
        assert_eq!(failing.state(), State::Failed);
        running.stop();
        assert_eq!(running.state(), State::Stopped);
        assert!(!first_port.active());
        // The failed direction never retries Start.
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}

#[test]
fn owner_thread_is_lazy_and_survives_other_direction_stop() {
    let mut pair = opened();
    pair.output.stop();
    pair.input.stop();
    assert!(pair.openings.try_recv().is_err());
    assert!(pair.speaker.process(&formats()).unwrap().is_empty());
    assert!(pair.mic.pull().is_none());
    assert!(pair.openings.try_recv().is_err());
    assert_eq!(
        (pair.output.state(), pair.input.state()),
        (State::Stopped, State::Stopped)
    );
}

#[test]
fn spawn_owner_failure_and_panic_report_failed() {
    for panic in [false, true] {
        let (ui, permit) = once();
        // Do not let the adapter fail before the first poll returns.
        let (tx, rx) = sync_channel(0);
        let (owner_tx, owner_rx) = sync_channel(1);
        let start: Start = Arc::new(move |port: Arc<Port>| {
            let tx = tx.clone();
            let Some(owner) = port.spawn_owner(move |_| {
                tx.send(()).unwrap();
                if panic {
                    panic!("adapter failed");
                }
                None::<()>
            }) else {
                return false;
            };
            owner_tx.try_send(owner).is_ok()
        });
        let Some(Audio::Input(mut source)) = attach(None, Some(permit), start) else {
            panic!()
        };
        // Start succeeded (the owner thread exists); the opening fails later.
        assert!(matches!(source.poll(&mut [0; 8]), SourceState::Empty));
        rx.recv_timeout(LIMIT).unwrap();
        // Revocation is visible during Stopping. The final state is only
        // observable once the owner has dropped its activity guard.
        finish(owner_rx.recv_timeout(LIMIT).unwrap());
        assert!(!source.allowed());
        assert_eq!(ui.state(), State::Failed);
        assert!(matches!(source.poll(&mut [0; 8]), SourceState::End));
    }
}

#[test]
fn playback_status_follows_handlers_reoffer_and_server_close() {
    let mut pair = opened();
    assert_eq!(
        (pair.output.state(), pair.input.state()),
        (State::Waiting, State::Waiting)
    );
    let playback = pair.begin(Direction::Playback);
    let mut out = [0.0; 2];
    assert_eq!(pair.output.state(), State::Waiting);
    playback.render(&mut out);
    assert_eq!(out, [-1.0, 0.5]);
    assert_eq!(pair.output.state(), State::Streaming);

    // A valid FORMATS after Streaming starts a fresh negotiation: the state
    // must not remain Streaming until a block of the new format arrives.
    assert_eq!(pair.speaker.process(&formats()).unwrap().len(), 2);
    assert_eq!(pair.output.state(), State::Waiting);
    assert_eq!(pair.speaker.process(&WAVE).unwrap().len(), 1);
    playback.render(&mut out);
    assert_eq!(pair.output.state(), State::Streaming);

    // A repeated incompatible FORMATS is a server refusal reflected in the control.
    let mut bad = formats();
    bad[28] = 0;
    assert!(pair.speaker.process(&bad).unwrap().is_empty());
    assert_eq!(pair.output.state(), State::UnsupportedFormat);
    assert!(!playback.active());
    // Late offers and data cannot revive the unsupported direction.
    assert!(pair.speaker.process(&formats()).unwrap().is_empty());
    assert!(pair.speaker.process(&WAVE).unwrap().is_empty());
    assert_eq!(pair.output.state(), State::UnsupportedFormat);
    // The capture direction is independent and still negotiates/receives.
    let capture = pair.begin(Direction::Capture);
    assert!(capture.record(&[0.5; 4]));
    assert!(pair.mic.pull().is_some());
    assert_eq!(pair.input.state(), State::Streaming);

    // Server CLOSE is distinct from a user stop and clears queued audio.
    let mut pair = opened();
    let playback = pair.begin(Direction::Playback);
    playback.render(&mut out);
    assert_eq!(pair.output.state(), State::Streaming);
    assert!(pair.speaker.process(&[1, 0, 0, 0]).unwrap().is_empty());
    assert_eq!(pair.output.state(), State::ServerRefused);
    assert!(!playback.active());
    assert_eq!(playback.buffered(), 0);
    assert!(pair.speaker.process(&formats()).unwrap().is_empty());
    assert!(pair.speaker.process(&WAVE).unwrap().is_empty());
    assert_eq!(pair.output.state(), State::ServerRefused);
    let mut late = [1.0; 4];
    playback.render(&mut late);
    assert_eq!(late, [0.0; 4]);

    // Normal session end marks Finished, not Stopped or Failed.
    let mut pair = opened();
    let playback = pair.begin(Direction::Playback);
    playback.render(&mut out);
    pair.speaker.finish();
    assert_eq!(pair.output.state(), State::Finished);
    assert!(!playback.active());
    assert_eq!(playback.buffered(), 0);
    // A user stop after the finish cannot rewrite the first terminal reason.
    pair.output.stop();
    assert_eq!(pair.output.state(), State::Finished);
}

#[test]
fn capture_status_follows_handlers_format_open_refusal_and_end() {
    // Incompatible FORMATS before OPEN is UnsupportedFormat, not Stopped.
    let (input, record) = once();
    let (tx, _opens) = sync_channel(1);
    let start: Start = Arc::new(move |port| tx.try_send(port).is_ok());
    let Some(Audio::Input(source)) = attach(None, Some(record), start) else {
        panic!()
    };
    let mut mic = Audin::new(source);
    assert_eq!(mic.process(11, &[1, 2, 0, 0, 0]).unwrap().len(), 1);
    let mut bad = mic_formats();
    bad[9] = 3; // not signed 16-bit PCM
    assert!(mic.process(11, &bad).unwrap().is_empty());
    assert_eq!(input.state(), State::UnsupportedFormat);
    assert!(mic.pull().is_none());
    assert_eq!(input.state(), State::UnsupportedFormat);

    // A rejected OPEN is a server refusal and returns OPEN_REPLY with an error.
    let (input, record) = once();
    let (tx, _opens) = sync_channel(1);
    let start: Start = Arc::new(move |port| tx.try_send(port).is_ok());
    let Some(Audio::Input(source)) = attach(None, Some(record), start) else {
        panic!()
    };
    let mut mic = Audin::new(source);
    assert_eq!(mic.process(11, &[1, 2, 0, 0, 0]).unwrap().len(), 1);
    assert_eq!(mic.process(11, &mic_formats()).unwrap().len(), 2);
    let reply = frames(mic.process(11, &mic_open(0)).unwrap());
    assert_eq!(reply, [vec![0x30, 11, 4, 1, 0, 0, 0]]);
    assert_eq!(input.state(), State::ServerRefused);
    assert!(mic.pull().is_none());
    assert_eq!(input.state(), State::ServerRefused);

    // Streaming capture: DATA arrives and the state follows the callback.
    let mut pair = opened();
    let capture = pair.begin(Direction::Capture);
    assert_eq!(pair.input.state(), State::Waiting);
    assert!(capture.record(&[0.5; 4]));
    assert!(pair.mic.pull().is_some());
    assert_eq!(pair.input.state(), State::Streaming);
    // A repeated FORMATS during Streaming violates the phase and is refused.
    assert!(pair.mic.process(11, &mic_formats()).unwrap().is_empty());
    assert_eq!(pair.input.state(), State::ServerRefused);
    assert!(!capture.active());
    assert_eq!(capture.buffered(), 0);

    // Stop while a poll is Empty: status Stopped, source released, FIFO cleared.
    let mut pair = opened_with(4);
    let capture = pair.begin(Direction::Capture);
    assert!(capture.record(&[0.5; 3]));
    assert!(pair.mic.pull().is_none()); // queue shorter than one frame block
    pair.input.stop();
    assert_eq!(pair.input.state(), State::Stopped);
    assert!(pair.mic.pull().is_none());
    assert_eq!(pair.input.state(), State::Stopped);
    assert_eq!(capture.buffered(), 0);
    assert!(!capture.record(&[0.5; 4]));

    // DVC close / session end is Finished and releases the endpoint.
    let mut pair = opened();
    let capture = pair.begin(Direction::Capture);
    assert!(capture.record(&[0.5; 4]));
    assert!(pair.mic.pull().is_some());
    assert_eq!(pair.input.state(), State::Streaming);
    pair.mic.close(11);
    assert_eq!(pair.input.state(), State::Finished);
    assert!(!capture.active());
    assert_eq!(capture.buffered(), 0);
}

#[test]
fn output_works_before_mic_open_and_saturated_queues_show_progress() {
    // Playback must work while capture has not answered OPEN yet.
    let (output, play) = once();
    let (input, record) = once();
    let (tx, openings) = sync_channel(2);
    let start: Start = Arc::new(move |port| tx.try_send(port).is_ok());
    let Some(Audio::Duplex { source, sink }) = attach(Some(play), Some(record), start) else {
        panic!()
    };
    let mut speaker = Sound::new(sink);
    let mut mic = Audin::new(source);
    assert_eq!(speaker.process(&formats()).unwrap().len(), 2);
    mic.process(1, &[1, 2, 0, 0, 0]).unwrap();
    mic.process(1, &mic_formats()).unwrap();
    assert!(mic.pull().is_none());
    assert!(openings.try_recv().is_err());
    assert_eq!(
        (output.state(), input.state()),
        (State::Waiting, State::Waiting)
    );
    assert_eq!(speaker.process(&WAVE).unwrap().len(), 1);
    let playback = openings.recv_timeout(LIMIT).unwrap();
    assert_eq!(playback.direction(), Direction::Playback);
    let mut out = [0.0; 4];
    playback.render(&mut out);
    assert_eq!(out, [-1.0, 0.5, 0.25, -0.5]);
    assert_eq!(output.state(), State::Streaming);
    assert_eq!(input.state(), State::Waiting);
    mic.process(1, &mic_open(4)).unwrap();
    assert!(mic.pull().is_none());
    let capture_open = openings.recv_timeout(LIMIT).unwrap();
    assert_eq!(capture_open.direction(), Direction::Capture);

    // Saturate playback through Wave2 blocks; drain with render progress.
    let mut pair = opened_with(1024);
    let playback = pair.begin(Direction::Playback);
    let capture = pair.begin(Direction::Capture);
    let mut out = [0.0; 8];
    playback.render(&mut out); // discard the initial WAVE block
    let block = vec![0i16; 4096 * 2];
    for n in 0..4u8 {
        let ack = pair
            .speaker
            .process(&wave(&block, 100 + u16::from(n), n))
            .unwrap();
        assert_eq!(ack.len(), 1, "block {n}");
    }
    assert_eq!(playback.buffered(), PLAYBACK_SAMPLES);
    assert_eq!(pair.output.state(), State::Streaming);
    // A block that does not fit whole is refused without Wave Confirm.
    assert!(
        pair.speaker
            .process(&wave(&[1; 16], 200, 9))
            .unwrap()
            .is_empty()
    );
    let mut chunks = 0;
    let mut frames_before = playback.rendered_frames();
    while playback.buffered() != 0 {
        let mut block = [0.0; 960];
        playback.render(&mut block);
        assert!(playback.rendered_frames() > frames_before);
        frames_before = playback.rendered_frames();
        chunks += 1;
        assert!(chunks < 100);
    }
    assert!(playback.rendered_frames() >= 16_384);
    assert_eq!(chunks, 35); // 16384 frames at 480 frames per callback
    assert_eq!(pair.output.state(), State::Streaming);
    assert_eq!(pair.speaker.process(&WAVE).unwrap().len(), 1);

    // Saturate capture through the callback and drain through DATA packets.
    let sample = [0.25f32; 1024];
    for _ in 0..4 {
        assert!(capture.record(&sample));
    }
    assert_eq!(capture.buffered(), CAPTURE_SAMPLES);
    let mut sent = 0u64;
    for _ in 0..4 {
        let packets = pair.mic.pull().unwrap();
        assert_eq!(packets.len(), 2);
        assert_eq!(packets[1].size(), 2049);
        sent += 1024;
        assert_eq!(capture.captured_samples(), 4096);
        assert_eq!(capture.buffered(), 4096 - sent as usize);
    }
    assert!(pair.mic.pull().is_none());
    assert_eq!(capture.buffered(), 0);
    // Overflow drops the stale backlog and keeps the newest block only.
    assert!(capture.record(&[0.5; 4096]));
    assert!(capture.record(&[0.5; 64]));
    assert_eq!(capture.buffered(), 64);
    assert!(capture.record(&[0.5; 1024]));
    let packets = pair.mic.pull().unwrap();
    assert_eq!(packets[1].size(), 2049);
    assert_eq!(capture.buffered(), 64);
    assert_eq!(pair.input.state(), State::Streaming);
}

#[test]
fn disconnect_repeat_and_exit_release_old_ports_without_stale_data() {
    let mut first = opened();
    let old_play = first.begin(Direction::Playback);
    let old_mic = first.begin(Direction::Capture);
    let mut out = [0.0; 4];
    old_play.render(&mut out);
    assert!(old_mic.record(&[0.7; 8]));
    assert!(first.mic.pull().is_some());
    assert!(first.speaker.process(&WAVE).unwrap().len() == 1);
    assert!(old_play.buffered() > 0);
    first.speaker.finish();
    first.mic.close(11);
    assert_eq!(
        (first.output.state(), first.input.state()),
        (State::Finished, State::Finished)
    );
    assert!(!old_play.active() && !old_mic.active());
    assert_eq!(old_play.buffered(), 0);
    assert_eq!(old_mic.buffered(), 0);
    let mut silence = [1.0; 4];
    old_play.render(&mut silence);
    assert_eq!(silence, [0.0; 4]);
    assert!(!old_mic.record(&[0.5]));
    assert!(!old_play.record(&[0.5]));
    // A new login gets fresh permits and ports; the old pair cannot leak into it.
    let mut second = opened();
    assert_eq!(
        (second.output.state(), second.input.state()),
        (State::Waiting, State::Waiting)
    );
    let new_play = second.begin(Direction::Playback);
    assert!(!Arc::ptr_eq(&old_play, &new_play));
    let mut rendered = [0.0; 4];
    new_play.render(&mut rendered);
    assert_eq!(rendered, [-1.0, 0.5, 0.25, -0.5]);
    assert_eq!(second.output.state(), State::Streaming);
    assert_eq!(first.output.state(), State::Finished);
}

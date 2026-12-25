//! Headless assembly control: production admission, Sound/Audin processors,
//! permit controls and owner-thread ports, with only devices and transport
//! replaced by synthetic peers. No socket, GUI, OS device or microphone.
use super::*;
use ptsr_desktop::{PtsrApp, egui};
use ptsr_model::rdp::audio::{Control, State, select};
use ptsr_model::{Language, Settings, Snapshot};
use ptsr_rdp::session::system_audio::{Direction, Port, SessionAudio, Start};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};
use std::time::{Duration, Instant};

const MONO: [u8; 18] = [1, 0, 1, 0, 128, 62, 0, 0, 0, 125, 0, 0, 2, 0, 16, 0, 0, 0];
const PCM: [u8; 18] = [1, 0, 2, 0, 128, 187, 0, 0, 0, 238, 2, 0, 4, 0, 16, 0, 0, 0];

pub(crate) fn profile() -> ProfileMeta {
    ProfileMeta {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        tags: vec![],
        id: "headless".into(),
        name: "Headless".into(),
        folder: String::new(),
        protocol: Protocol::Rdp,
        host: "fixture.invalid".into(),
        port: 3389,
        username: String::new(),
        has_password: false,
    }
}

pub(crate) fn sound_formats() -> Vec<u8> {
    let mut offer = vec![0; 24];
    offer[0] = 7;
    offer[2] = 38;
    offer[18] = 1;
    offer[21] = 8;
    offer.extend(PCM);
    offer
}

pub(crate) fn wave(samples: &[i16], timestamp: u16, number: u8) -> Vec<u8> {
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

pub(crate) fn mic_formats() -> Vec<u8> {
    let mut list = vec![2, 1, 0, 0, 0, 27, 0, 0, 0];
    list.extend(MONO);
    list
}

pub(crate) fn mic_open(frames: u32) -> Vec<u8> {
    let mut open = vec![3];
    open.extend(frames.to_le_bytes());
    open.extend([0, 0, 0, 0]);
    open.extend(MONO);
    open
}

pub(crate) fn wait(mut ok: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(3);
    while !ok() {
        assert!(Instant::now() < end, "headless owner thread stalled");
        std::thread::sleep(Duration::from_millis(2));
    }
}

struct Stream(Arc<AtomicUsize>);
impl Drop for Stream {
    fn drop(&mut self) {
        self.0.fetch_add(1, SeqCst);
    }
}

// Dropped after Stream but before the owner's Activity. Hold this interval
// open only when a test needs to inspect the exact Stopping state.
struct ExitGate(Arc<AtomicBool>);
impl Drop for ExitGate {
    fn drop(&mut self) {
        wait(|| !self.0.load(SeqCst));
    }
}

/// Synthetic device factory. `refuse`: 0 none, 1 playback, 2 capture.
#[derive(Clone)]
struct Rig {
    refuse: u8,
    calls: Arc<AtomicUsize>,
    opened: Arc<AtomicUsize>,
    released: Arc<AtomicUsize>,
    hold_exit: Arc<AtomicBool>,
    ports: Arc<Mutex<Vec<Arc<Port>>>>,
}

impl Rig {
    fn new(refuse: u8) -> Self {
        Self {
            refuse,
            calls: Arc::default(),
            opened: Arc::default(),
            released: Arc::default(),
            hold_exit: Arc::default(),
            ports: Arc::default(),
        }
    }

    fn start(&self) -> Start {
        let rig = self.clone();
        Arc::new(move |port: Arc<Port>| {
            rig.calls.fetch_add(1, SeqCst);
            let direction = port.direction();
            if (rig.refuse == 1 && direction == Direction::Playback)
                || (rig.refuse == 2 && direction == Direction::Capture)
            {
                return false;
            }
            rig.ports.lock().unwrap().push(port.clone());
            let opened = rig.opened.clone();
            let released = rig.released.clone();
            let gate = ExitGate(rig.hold_exit.clone());
            port.spawn_owner(move |_| {
                opened.fetch_add(1, SeqCst);
                Some((Stream(released), gate))
            })
            .is_some()
        })
    }

    fn calls(&self) -> usize {
        self.calls.load(SeqCst)
    }

    fn opened(&self) -> usize {
        self.opened.load(SeqCst)
    }

    fn released(&self) -> usize {
        self.released.load(SeqCst)
    }

    fn port(&self, direction: Direction) -> Arc<Port> {
        let port = self
            .ports
            .lock()
            .unwrap()
            .iter()
            .find(|port| port.direction() == direction)
            .cloned()
            .expect("direction opened");
        wait(|| port.callbacks_ready());
        port
    }
}

fn admitted(
    pane: PaneId,
    playback: bool,
    capture: bool,
    start: Start,
) -> Result<(SessionAudio, Option<Control>, Option<Control>), Box<Event>> {
    let selection = select(pane, profile(), (80, 24), playback, capture).unwrap();
    let controls = (selection.output, selection.input);
    let request = crate::system_audio::admit(selection.command, Some(start))?;
    let crate::Requested::RdpOnce(_, crate::LoginGrant::Audio(audio)) = request else {
        panic!("expected one-shot audio grant");
    };
    Ok((SessionAudio::new(audio), controls.0, controls.1))
}

fn duplex(rig: &Rig, pane: PaneId) -> (SessionAudio, Control, Control) {
    let (audio, output, input) = admitted(pane, true, true, rig.start()).unwrap();
    (audio, output.unwrap(), input.unwrap())
}

fn open_duplex(audio: &mut SessionAudio, rig: &Rig) {
    open_duplex_frames(audio, rig, 4);
}

fn open_duplex_frames(audio: &mut SessionAudio, rig: &Rig, frames: u32) {
    assert_eq!(audio.sound(&sound_formats()).len(), 2);
    assert_eq!(audio.capture(&[1, 2, 0, 0, 0]).len(), 1);
    assert_eq!(audio.capture(&mic_formats()).len(), 2);
    assert!(audio.capture(&mic_open(frames)).len() >= 2);
    assert!(
        audio
            .sound(&wave(&[-32768, 16384, 8192, -16384], 513, 4))
            .len()
            == 1
    );
    assert!(audio.pull_capture().is_empty());
    wait(|| rig.opened() == 2);
}

#[test]
fn d3_stop_observed_before_and_after_owner_exit() {
    // A direct adapter has no outstanding owner activity between callbacks.
    let (tx, direct) = std::sync::mpsc::sync_channel(1);
    let start: Start = Arc::new(move |port| tx.try_send(port).is_ok());
    let (mut a, _, first) = admitted(1, false, true, start).unwrap();
    let rig = Rig::new(0);
    let (mut b, _, second) = admitted(2, false, true, rig.start()).unwrap();
    let (first, second) = (first.unwrap(), second.unwrap());
    for peer in [&mut a, &mut b] {
        peer.capture(&[1, 2, 0, 0, 0]);
        peer.capture(&mic_formats());
        peer.capture(&mic_open(2));
        assert!(peer.pull_capture().is_empty());
    }
    let one = direct.try_recv().unwrap();
    let two = rig.port(Direction::Capture);
    assert!(one.record(&[0.5; 2]) && two.record(&[-1.0; 2]));
    first.stop();
    let immediate = first.state();
    assert!(!one.record(&[0.5; 2]) && a.pull_capture().is_empty());
    assert_eq!(b.pull_capture()[1], [48, 11, 6, 0, 128, 0, 128]);
    rig.hold_exit.store(true, SeqCst);
    second.stop();
    wait(|| rig.released() == 1);
    let after_drop = second.state();
    rig.hold_exit.store(false, SeqCst);
    assert!(!two.record(&[0.5; 2]) && b.pull_capture().is_empty());
    wait(|| second.state() == State::Stopped);
    assert_eq!((immediate, after_drop), (State::Stopped, State::Stopping));
}

#[test]
fn headless_two_panes_cancel_b_duplex_a_and_reoffer_handlers() {
    let rig = Rig::new(0);
    // B was selected for the same profile, then the user cancelled it.
    let cancelled = select(2, profile(), (80, 24), true, true).unwrap();
    let (b_out, b_in) = (cancelled.output.unwrap(), cancelled.input.unwrap());
    b_out.stop();
    b_in.stop();
    let event = crate::system_audio::admit(cancelled.command, Some(rig.start()))
        .err()
        .expect("cancelled selection must not be admitted");
    assert!(matches!(
        *event,
        Event::State {
            pane: 2,
            stage: Stage::Failed,
            ..
        }
    ));
    assert_eq!(
        (b_out.state(), b_in.state()),
        (State::Stopped, State::Stopped)
    );
    assert_eq!(rig.calls(), 0);

    let (mut a, out, mic) = duplex(&rig, 1);
    assert_eq!((out.state(), mic.state()), (State::Waiting, State::Waiting));
    assert_eq!(a.sound(&sound_formats()).len(), 2);
    assert_eq!(a.capture(&[1, 2, 0, 0, 0]).len(), 1);
    assert_eq!(a.capture(&mic_formats()).len(), 2);
    // Playback works before the server sends OPEN for capture.
    assert_eq!(
        a.sound(&wave(&[-32768, 16384, 8192, -16384], 513, 4)).len(),
        1
    );
    wait(|| rig.opened() == 1);
    let playback = rig.port(Direction::Playback);
    let mut rendered = [0.0; 4];
    playback.render(&mut rendered);
    assert_eq!(rendered, [-1.0, 0.5, 0.25, -0.5]);
    assert_eq!(out.state(), State::Streaming);
    assert_eq!(mic.state(), State::Waiting);

    assert!(a.capture(&mic_open(4)).len() >= 2);
    assert!(a.pull_capture().is_empty());
    wait(|| rig.opened() == 2);
    let capture = rig.port(Direction::Capture);
    assert!(capture.record(&[0.5; 4]));
    let packets = a.pull_capture();
    assert_eq!(packets.len(), 2);
    assert_eq!(packets[1], [0x30, 11, 6, 0, 64, 0, 64, 0, 64, 0, 64]);
    assert_eq!(mic.state(), State::Streaming);

    // Valid FORMATS after Streaming returns to Waiting until new data arrives.
    assert_eq!(a.sound(&sound_formats()).len(), 2);
    assert_eq!(out.state(), State::Waiting);
    a.sound(&wave(&[-32768, 16384, 8192, -16384], 513, 4));
    playback.render(&mut rendered);
    assert_eq!(out.state(), State::Streaming);
    // Repeated incompatible FORMATS is a server refusal, capture stays independent.
    let mut bad = sound_formats();
    bad[28] = 0;
    assert!(a.sound(&bad).is_empty());
    assert_eq!(mic.state(), State::Streaming);
    wait(|| rig.released() == 1 && out.state() == State::UnsupportedFormat);
    assert!(!playback.active());
    assert_eq!(playback.buffered(), 0);

    // The active capture direction can still be stopped explicitly; its owner
    // stream is released without a manual join.
    rig.hold_exit.store(true, SeqCst);
    mic.stop();
    assert_eq!(mic.state(), State::Stopping);
    assert!(!capture.active());
    rig.hold_exit.store(false, SeqCst);
    assert!(a.pull_capture().is_empty());
    wait(|| rig.released() == 2 && mic.state() == State::Stopped);
    assert_eq!(mic.state(), State::Stopped);
    assert!(!capture.active());
    assert_eq!(capture.buffered(), 0);
    assert!(!capture.record(&[0.5]));
    assert_eq!(rig.calls(), 2);
}

#[test]
fn headless_queue_saturation_progress_and_device_refusal_each_direction() {
    let rig = Rig::new(0);
    let (mut a, out, mic) = duplex(&rig, 1);
    open_duplex_frames(&mut a, &rig, 1024);
    let playback = rig.port(Direction::Playback);
    let capture = rig.port(Direction::Capture);
    let mut out_buf = [0.0; 8];
    playback.render(&mut out_buf);
    let block = vec![0i16; 4096 * 2];
    for n in 0..4u8 {
        assert_eq!(
            a.sound(&wave(&block, 100 + u16::from(n), n)).len(),
            1,
            "block {n}"
        );
    }
    assert_eq!(playback.buffered(), 32768);
    assert!(a.sound(&wave(&[1; 16], 200, 9)).is_empty());
    let before = playback.rendered_frames();
    let mut chunks = 0;
    let mut drain = [0.0; 960];
    while playback.buffered() != 0 {
        playback.render(&mut drain);
        chunks += 1;
        assert!(chunks < 100);
    }
    assert!(playback.rendered_frames() > before);
    assert_eq!(playback.rendered_frames() - before, 16_800);
    assert_eq!(playback.buffered(), 0);
    assert_eq!(out.state(), State::Streaming);

    for _ in 0..4 {
        assert!(capture.record(&[0.25; 1024]));
    }
    assert_eq!(capture.buffered(), 4096);
    for remaining in [3072, 2048, 1024, 0] {
        let packets = a.pull_capture();
        assert!(packets.len() >= 2);
        assert_eq!(packets[0], [0x30, 11, 5]);
        let payload: usize = packets.iter().map(|frame| frame.len() - 2).sum();
        assert!(payload > 2049);
        assert_eq!(capture.buffered(), remaining);
    }
    assert_eq!(capture.captured_samples(), 4096);
    assert_eq!(mic.state(), State::Streaming);
    assert!(a.pull_capture().is_empty());

    // Refuse playback only: capture still opens and streams.
    let rig = Rig::new(1);
    let (mut a, out, mic) = duplex(&rig, 2);
    assert_eq!(a.sound(&sound_formats()).len(), 2);
    a.capture(&[1, 2, 0, 0, 0]);
    a.capture(&mic_formats());
    a.capture(&mic_open(4));
    assert!(a.sound(&wave(&[1; 8], 1, 0)).is_empty());
    assert_eq!(out.state(), State::Failed);
    assert!(a.pull_capture().is_empty());
    wait(|| rig.opened() == 1);
    let capture = rig.port(Direction::Capture);
    assert!(capture.record(&[0.5; 4]));
    assert_eq!(a.pull_capture().len(), 2);
    assert_eq!(mic.state(), State::Streaming);
    assert_eq!(rig.calls(), 2);
    mic.stop();
    wait(|| rig.released() == 1 && mic.state() == State::Stopped);
    assert_eq!(mic.state(), State::Stopped);

    // Refuse capture only: playback still opens and streams.
    let rig = Rig::new(2);
    let (mut a, out, mic) = duplex(&rig, 3);
    assert_eq!(a.sound(&sound_formats()).len(), 2);
    a.capture(&[1, 2, 0, 0, 0]);
    a.capture(&mic_formats());
    a.capture(&mic_open(4));
    assert!(a.pull_capture().is_empty());
    assert_eq!(mic.state(), State::Failed);
    assert_eq!(
        a.sound(&wave(&[-32768, 16384, 8192, -16384], 513, 4)).len(),
        1
    );
    wait(|| rig.opened() == 1);
    let playback = rig.port(Direction::Playback);
    let mut rendered = [0.0; 4];
    playback.render(&mut rendered);
    assert_eq!(rendered, [-1.0, 0.5, 0.25, -0.5]);
    assert_eq!(out.state(), State::Streaming);
    assert_eq!(rig.calls(), 2);
    out.stop();
    wait(|| rig.released() == 1 && out.state() == State::Stopped);
    assert_eq!(out.state(), State::Stopped);
}

#[test]
fn headless_stop_during_empty_disconnect_repeat_and_exit_are_counted() {
    let rig = Rig::new(0);
    let (mut a, _out, mic) = duplex(&rig, 1);
    assert_eq!(a.sound(&sound_formats()).len(), 2);
    a.capture(&[1, 2, 0, 0, 0]);
    a.capture(&mic_formats());
    a.capture(&mic_open(4));
    assert!(a.pull_capture().is_empty()); // empty poll, capture opened
    wait(|| rig.opened() == 1);
    let old_mic = rig.port(Direction::Capture);
    rig.hold_exit.store(true, SeqCst);
    mic.stop();
    assert_eq!(mic.state(), State::Stopping);
    rig.hold_exit.store(false, SeqCst);
    assert!(a.pull_capture().is_empty());
    wait(|| rig.released() == 1 && mic.state() == State::Stopped);
    assert_eq!(mic.state(), State::Stopped);
    assert!(!old_mic.active());
    assert_eq!(old_mic.buffered(), 0);

    // Disconnect both directions of a fresh login, then repeat with fresh permits.
    let rig = Rig::new(0);
    let (mut a, out, mic) = duplex(&rig, 2);
    open_duplex(&mut a, &rig);
    let old_play = rig.port(Direction::Playback);
    let old_mic = rig.port(Direction::Capture);
    assert!(old_mic.record(&[0.5; 8]));
    assert_eq!(a.pull_capture().len(), 2);
    rig.hold_exit.store(true, SeqCst);
    a.finish();
    assert_eq!(
        (out.state(), mic.state()),
        (State::Stopping, State::Stopping)
    );
    rig.hold_exit.store(false, SeqCst);
    wait(|| {
        rig.released() == 2 && out.state() == State::Finished && mic.state() == State::Finished
    });
    assert_eq!(
        (out.state(), mic.state()),
        (State::Finished, State::Finished)
    );
    assert!(!old_play.active() && !old_mic.active());
    assert_eq!((old_play.buffered(), old_mic.buffered()), (0, 0));
    let mut silence = [1.0; 4];
    old_play.render(&mut silence);
    assert_eq!(silence, [0.0; 4]);
    assert!(!old_mic.record(&[0.5]));
    assert!(!old_play.record(&[0.5]));

    let (mut again, out2, mic2) = duplex(&Rig::new(0), 3);
    assert_eq!(
        (out2.state(), mic2.state()),
        (State::Waiting, State::Waiting)
    );
    assert_eq!(again.sound(&sound_formats()).len(), 2);
    assert!(again.sound(&wave(&[0; 8], 1, 0)).len() == 1);
    assert!(again.pull_capture().is_empty());
    // Old login remains finished and cannot affect the repeated one.
    assert_eq!(
        (out.state(), mic.state()),
        (State::Finished, State::Finished)
    );
}

fn frame(
    app: &mut PtsrApp,
    ctx: &egui::Context,
    time: f64,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    ctx.run_ui(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(1100.0, 720.0),
            )),
            time: Some(time),
            events,
            ..Default::default()
        },
        |ui| app.show(ui),
    )
}

fn collect(shape: &egui::epaint::Shape, text: &mut Vec<(String, egui::Pos2)>) {
    match shape {
        egui::epaint::Shape::Vec(items) => {
            for item in items {
                collect(item, text);
            }
        }
        egui::epaint::Shape::Text(shape) => {
            text.push((
                shape.galley.job.text.clone(),
                shape.pos + shape.galley.rect.center().to_vec2(),
            ));
        }
        _ => {}
    }
}

fn labels(output: &egui::FullOutput) -> Vec<(String, egui::Pos2)> {
    let mut text = Vec::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut text);
    }
    text
}

fn has_text(output: &egui::FullOutput, text: &str) -> bool {
    labels(output).iter().any(|(label, _)| label.contains(text))
}

fn label(output: &egui::FullOutput, name: &str) -> egui::Pos2 {
    labels(output)
        .into_iter()
        .find(|(label, _)| label == name)
        .unwrap_or_else(|| panic!("missing render label {name}"))
        .1
}

fn click(pos: egui::Pos2) -> Vec<egui::Event> {
    vec![
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        },
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        },
    ]
}

fn click_text(app: &mut PtsrApp, ctx: &egui::Context, time: f64, name: &str) {
    let view = frame(app, ctx, time - 0.2, vec![]);
    let mut spot = label(&view, name);
    let mut still = 0;
    for step in 0..8 {
        let at = time - 0.1 + 0.01 * step as f64;
        let picture = frame(app, ctx, at, vec![egui::Event::PointerMoved(spot)]);
        let next = label(&picture, name);
        if (next - spot).length() < 0.01 {
            still += 1;
            if still == 2 {
                frame(app, ctx, time - 0.01, vec![egui::Event::PointerMoved(spot)]);
                frame(app, ctx, time, click(spot));
                return;
            }
        } else {
            still = 0;
        }
        spot = next;
    }
    panic!("layout around {name} did not settle");
}

fn open_menu(app: &mut PtsrApp, ctx: &egui::Context, time: f64, name: &str) {
    let before = frame(app, ctx, time - 0.06, vec![]);
    let pos = label(&before, name);
    frame(app, ctx, time - 0.04, vec![egui::Event::PointerMoved(pos)]);
    frame(app, ctx, time - 0.02, click(pos));
    frame(app, ctx, time, vec![]);
}

fn tick(
    app: &mut PtsrApp,
    ctx: &egui::Context,
    time: &mut f64,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    *time += 0.05;
    frame(app, ctx, *time, events)
}

fn ui_click_text(app: &mut PtsrApp, ctx: &egui::Context, time: &mut f64, name: &str) {
    *time += 0.5;
    click_text(app, ctx, *time, name);
}

fn ui_open_menu(app: &mut PtsrApp, ctx: &egui::Context, time: &mut f64, name: &str) {
    *time += 0.5;
    open_menu(app, ctx, *time, name);
}

#[test]
fn d3_pending_open_cannot_exchange_pcm_before_refusal() {
    use ptsr_model::rdp::audio::select_devices;
    let timeout = Duration::from_secs(3);
    let mut routes = AudioDevices::default();
    let (tx, output) = std::sync::mpsc::sync_channel(1);
    assert!(routes.playback("Output", move |render, _| {
        let (done, pending) = std::sync::mpsc::sync_channel(1);
        tx.try_send((render, done)).ok()?;
        pending.recv_timeout(timeout).ok()?;
        None::<()>
    }));
    let (tx, input) = std::sync::mpsc::sync_channel(1);
    assert!(routes.capture_stereo_48k("Input", move |record, _| {
        let (done, pending) = std::sync::mpsc::sync_channel(1);
        tx.try_send((record, done)).ok()?;
        pending.recv_timeout(timeout).ok()?;
        None::<()>
    }));
    let (mut list, adapter) = routes.split();
    let selection = select_devices(
        1,
        profile(),
        (80, 24),
        true,
        true,
        [list.playback.pop(), list.capture.pop()],
    )
    .unwrap();
    let request = crate::system_audio::admit(selection.command, adapter).unwrap();
    let Requested::RdpOnce(_, LoginGrant::Audio(audio)) = request else {
        panic!("missing audio");
    };
    let (out, mic) = (selection.output.unwrap(), selection.input.unwrap());
    let mut peer = SessionAudio::new(audio);
    peer.sound(&sound_formats());
    peer.capture(&[1, 2, 0, 0, 0]);
    peer.capture(&mic_formats());
    peer.capture(&mic_open(2));
    assert!(peer.pull_capture().is_empty());
    peer.sound(&wave(&[8192, -8192], 1, 1));
    let (render, deny_output) = output.recv_timeout(timeout).unwrap();
    let (record, deny_input) = input.recv_timeout(timeout).unwrap();
    let mut pair = [1.0; 2];
    render(&mut pair);
    let accepted = record(&[0.5; 12]);
    let received = peer.pull_capture();
    let pending = (out.state(), mic.state());
    deny_input.send(()).unwrap();
    deny_output.send(()).unwrap();
    wait(|| out.state() == State::Failed && mic.state() == State::Failed);
    assert_eq!((pair, received), ([0.0; 2], vec![]));
    assert!(!accepted);
    assert_eq!(pending, (State::Waiting, State::Waiting));
    assert!(!record(&[0.25; 12]));
    assert!(peer.pull_capture().is_empty());
    assert!(peer.sound(&wave(&[1, 2], 2, 2)).is_empty());
    assert!(input.try_recv().is_err() && output.try_recv().is_err());
}

// Receiving a callback from inside the opener does not yet mean Some(stream).
pub(crate) fn observe_audio_start(adapter: Option<Start>) -> (Option<Start>, impl Fn()) {
    let adapter = adapter.unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(2);
    let start: Start = Arc::new(move |port| adapter(port.clone()) && tx.try_send(port).is_ok());
    (Some(start), move || {
        let port = rx.recv_timeout(Duration::from_secs(3)).unwrap();
        wait(|| port.callbacks_ready());
    })
}

#[test]
fn d3_shared_clock_duplex_stop_and_reconnect() {
    use ptsr_model::rdp::audio::select_devices;
    let mut routes = AudioDevices::default();
    let released = Arc::new(AtomicUsize::new(0));
    let (tx, output) = std::sync::mpsc::sync_channel(1);
    let dropped = released.clone();
    assert!(routes.playback("48k", move |render, _| {
        tx.try_send(render).ok()?;
        Some(Stream(dropped.clone()))
    }));
    let (tx, input) = std::sync::mpsc::sync_channel(1);
    let dropped = released.clone();
    assert!(routes.capture_stereo_48k("48k", move |record, _| {
        tx.try_send(record).ok()?;
        Some(Stream(dropped.clone()))
    }));
    let (list, adapter) = routes.split();
    let (adapter, ready) = observe_audio_start(adapter);
    let connect = |playback, capture| {
        let selection = select_devices(
            7,
            profile(),
            (80, 24),
            playback,
            capture,
            [
                Some(list.playback[0].clone()),
                Some(list.capture[0].clone()),
            ],
        )
        .unwrap();
        let request = crate::system_audio::admit(selection.command, adapter.clone()).unwrap();
        let Requested::RdpOnce(_, LoginGrant::Audio(audio)) = request else {
            panic!("missing audio");
        };
        let mut peer = SessionAudio::new(audio);
        assert_eq!(
            peer.sound(&sound_formats()).len(),
            if playback { 2 } else { 0 }
        );
        assert_eq!(peer.capture(&[1, 2, 0, 0, 0]).len(), usize::from(capture));
        peer.capture(&mic_formats());
        peer.capture(&mic_open(2));
        assert!(peer.pull_capture().is_empty());
        (peer, selection.output, selection.input)
    };
    let timeout = Duration::from_secs(3);
    let (mut peer, out, mic) = connect(true, true);
    let record = input.recv_timeout(timeout).unwrap();
    ready();
    assert_eq!(peer.sound(&wave(&[8192, -16384, 1, 2], 1, 1)).len(), 1);
    let render = output.recv_timeout(timeout).unwrap();
    ready();
    let mut pair = [0.0; 2];
    render(&mut pair);
    assert_eq!(pair, [0.25, -0.5]);
    assert!(record(&[1.0, 0.0, 0.5, 0.5]));
    assert!(
        peer.pull_capture().is_empty(),
        "two stereo frames are not two 16k samples"
    );
    assert!(record(&[0.0, 1.0, -0.5, 0.0, 0.0, -0.5, -0.25, -0.25]));
    assert_eq!(peer.pull_capture()[1], [48, 11, 6, 0, 64, 0, 224]);
    let out = out.unwrap();
    out.stop();
    render(&mut pair);
    assert_eq!(pair, [0.0; 2]);
    assert!(peer.sound(&wave(&[1, 2], 2, 2)).is_empty());
    assert!(record(&[0.25; 16]));
    assert_eq!(peer.pull_capture()[1], [48, 11, 6, 0, 32, 0, 32]);
    assert!(record(&[-0.5; 12]));
    peer.finish();
    assert!(!record(&[1.0; 12]));
    assert!(peer.pull_capture().is_empty());
    let mic = mic.unwrap();
    wait(|| out.state() == State::Stopped && mic.state() == State::Finished);
    assert_eq!(released.load(SeqCst), 2);

    let (mut next, speaker, no_mic) = connect(true, false);
    assert!(no_mic.is_none() && input.try_recv().is_err());
    assert_eq!(next.sound(&wave(&[-8192, 16384], 1, 1)).len(), 1);
    ready();
    output.recv_timeout(timeout).unwrap()(&mut pair);
    assert_eq!(pair, [-0.25, 0.5]);
    next.finish();
    wait(|| speaker.as_ref().unwrap().state() == State::Finished);

    let (mut last, no_speaker, mic) = connect(false, true);
    assert!(no_speaker.is_none() && output.try_recv().is_err());
    let fresh = input.recv_timeout(timeout).unwrap();
    ready();
    assert!(!record(&[0.5; 12]));
    assert!(fresh(&[-1.0; 10]));
    assert!(last.pull_capture().is_empty());
    assert!(fresh(&[-1.0; 2]));
    assert_eq!(last.pull_capture()[1], [48, 11, 6, 0, 128, 0, 128]);
    assert!(fresh(&[0.5; 16]));
    let mic = mic.unwrap();
    mic.stop();
    assert!(!fresh(&[0.5; 12]));
    assert!(last.pull_capture().is_empty());
    wait(|| mic.state() == State::Stopped);
    assert_eq!(released.load(SeqCst), 4);
}

#[test]
fn d3_callback_streams_deliver_pcm_and_release_on_failure_and_stop() {
    use ptsr_model::rdp::audio::select_devices;
    let mut routes = AudioDevices::default();
    let released = Arc::new(AtomicUsize::new(0));
    let (tx, output) = std::sync::mpsc::sync_channel(1);
    let dropped = released.clone();
    assert!(routes.playback("Output", move |render, fail| {
        tx.try_send((render, fail)).ok()?;
        Some(Stream(dropped.clone()))
    }));
    let (tx, input) = std::sync::mpsc::sync_channel(1);
    let dropped = released.clone();
    assert!(routes.capture("Input", move |record, fail| {
        tx.try_send((record, fail)).ok()?;
        Some(Stream(dropped.clone()))
    }));
    let (mut list, adapter) = routes.split();
    let (adapter, ready) = observe_audio_start(adapter);
    let selection = select_devices(
        1,
        profile(),
        (80, 24),
        true,
        true,
        [list.playback.pop(), list.capture.pop()],
    )
    .unwrap();
    let request = crate::system_audio::admit(selection.command, adapter).unwrap();
    let Requested::RdpOnce(_, LoginGrant::Audio(audio)) = request else {
        panic!("missing audio");
    };
    let mut peer = SessionAudio::new(audio);
    let out = selection.output.unwrap();
    let mic = selection.input.unwrap();
    peer.sound(&sound_formats());
    peer.capture(&[1, 2, 0, 0, 0]);
    peer.capture(&mic_formats());
    assert!(output.try_recv().is_err() && input.try_recv().is_err());
    assert_eq!(peer.sound(&wave(&[-16384, 8192], 1, 1)).len(), 1);
    let (render, output_error) = output.recv_timeout(Duration::from_secs(3)).unwrap();
    ready();
    assert!(input.try_recv().is_err());
    peer.capture(&mic_open(2));
    assert!(peer.pull_capture().is_empty());
    let (record, input_error) = input.recv_timeout(Duration::from_secs(3)).unwrap();
    ready();
    let mut frame = [0.0; 2];
    render(&mut frame);
    assert_eq!(frame, [-0.5, 0.25]);
    assert!(record(&[-1.0, 0.5]));
    assert_eq!(peer.pull_capture()[1], [0x30, 11, 6, 0, 128, 0, 64]);
    output_error();
    wait(|| out.state() == State::Failed);
    assert_eq!(released.load(SeqCst), 1);
    render(&mut frame);
    assert_eq!(frame, [0.0; 2]);
    assert!(record(&[0.25; 2]));
    assert_eq!(peer.pull_capture()[1], [0x30, 11, 6, 0, 32, 0, 32]);
    assert!(record(&[0.25; 2]));
    mic.stop();
    input_error();
    wait(|| mic.state() == State::Stopped);
    assert_eq!(released.load(SeqCst), 2);
    assert!(!record(&[0.5; 2]));
    assert!(peer.pull_capture().is_empty());
}

#[test]
fn d3_ui_selects_exact_devices_and_revokes_live_duplex() {
    ui_duplex(false);
}

#[test]
fn d3_deferred_menu_requires_fresh_choices_before_duplex() {
    ui_duplex(true);
}

fn ui_duplex(deferred: bool) {
    let rig = Rig::new(0);
    let other = Rig::new(0);
    let mut routes = AudioDevices::default();
    for (direction, label) in [
        (Direction::Playback, "Speaker"),
        (Direction::Capture, "Mic"),
    ] {
        assert!(routes.register(direction, label, other.start()));
        assert!(routes.register(direction, label, rig.start()));
    }
    let (tx, commands) = std::sync::mpsc::channel::<Command>();
    let (events, rx) = std::sync::mpsc::channel();
    events
        .send(Event::Snapshot(Snapshot {
            profiles: vec![profile()],
            settings: Settings {
                language: Language::En,
                ..Default::default()
            },
            ..Default::default()
        }))
        .unwrap();
    let mut app = PtsrApp::new(tx, rx);
    let scans = Arc::new(AtomicUsize::new(0));
    let adapter = if deferred {
        let count = scans.clone();
        let (discovery, start) = AudioDevices::deferred(move || {
            count.fetch_add(1, SeqCst);
            routes
        });
        app.configure_audio_discovery(discovery);
        Some(start)
    } else {
        let (list, adapter) = routes.split();
        app.configure_audio_devices(list);
        adapter
    };
    let ctx = egui::Context::default();
    let mut t = 0.0;
    tick(&mut app, &ctx, &mut t, vec![]);
    ui_click_text(&mut app, &ctx, &mut t, "Headless");
    tick(&mut app, &ctx, &mut t, vec![]);
    ui_open_menu(&mut app, &ctx, &mut t, "PTSR  ▾");
    assert_eq!(scans.load(SeqCst), 0);
    ui_click_text(&mut app, &ctx, &mut t, "RDP: system audio");
    tick(&mut app, &ctx, &mut t, vec![]);
    if deferred {
        wait(|| has_text(&tick(&mut app, &ctx, &mut t, vec![]), "Select input"));
        assert_eq!(scans.load(SeqCst), 1);
        ui_click_text(
            &mut app,
            &ctx,
            &mut t,
            "Allow the server to record the microphone",
        );
        ui_click_text(&mut app, &ctx, &mut t, "Allow for this login");
        assert!(commands.try_recv().is_err());
        // A changed device invalidates the previous checkbox. Cancelling
        // then opening the same target must discard the choice as well.
        for name in [
            "1. Mic",
            "Allow the server to record the microphone",
            "2. Mic",
            "Allow for this login",
            "Cancel",
        ] {
            ui_click_text(&mut app, &ctx, &mut t, name);
            let shown = tick(&mut app, &ctx, &mut t, vec![]);
            assert!(
                commands.try_recv().is_err(),
                "unexpected command after {name}"
            );
            if name == "2. Mic" {
                assert!(has_text(&shown, "Input: 2. Mic"));
            }
        }
        assert!(commands.try_recv().is_err());
        ui_open_menu(&mut app, &ctx, &mut t, "PTSR  ▾");
        ui_click_text(&mut app, &ctx, &mut t, "RDP: system audio");
        let fresh = tick(&mut app, &ctx, &mut t, vec![]);
        assert!(has_text(&fresh, "Select input") && has_text(&fresh, "Select output"));
        assert_eq!(scans.load(SeqCst), 1);
    }
    for name in ["1. Speaker", "2. Speaker", "1. Mic", "2. Mic"] {
        ui_click_text(&mut app, &ctx, &mut t, name);
        tick(&mut app, &ctx, &mut t, vec![]);
    }
    ui_click_text(&mut app, &ctx, &mut t, "Allow for this login");
    assert!(commands.try_recv().is_err());
    for name in [
        "Play server audio",
        "Allow the server to record the microphone",
        "Allow for this login",
    ] {
        ui_click_text(&mut app, &ctx, &mut t, name);
    }
    let command = commands.try_recv().unwrap();
    let Command::ConnectAudioOnce { pane, .. } = command else {
        panic!("missing consent");
    };
    let request = crate::system_audio::admit(command, adapter).unwrap();
    let Requested::RdpOnce(target, LoginGrant::Audio(audio)) = request else {
        panic!("missing audio");
    };
    assert_eq!(target, profile());
    assert_eq!(rig.calls(), 0);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    let mut peer = SessionAudio::new(audio);
    open_duplex(&mut peer, &rig);
    assert_eq!(other.calls(), 0);
    let output = rig.port(Direction::Playback);
    let input = rig.port(Direction::Capture);
    let mut stereo = [0.0; 4];
    output.render(&mut stereo);
    assert_eq!(stereo, [-1.0, 0.5, 0.25, -0.5]);
    assert!(input.record(&[0.5, -0.25, 0.0, 0.25]));
    assert_eq!(
        peer.pull_capture()[1],
        [48, 11, 6, 0, 64, 0, 224, 0, 0, 0, 32]
    );
    assert!(input.record(&[0.25; 4]));
    tick(&mut app, &ctx, &mut t, vec![]);
    ui_click_text(&mut app, &ctx, &mut t, "Stop microphone");
    wait(|| rig.released() == 1);
    assert_eq!(input.buffered(), 0);
    assert!(!input.record(&[0.25; 4]));
    assert!(peer.pull_capture().is_empty());
    assert_eq!(peer.sound(&wave(&[8192, -8192], 514, 5)).len(), 1);
    output.render(&mut stereo);
    assert_eq!(stereo, [0.25, -0.25, 0.0, 0.0]);
    ui_click_text(&mut app, &ctx, &mut t, "Stop playback");
    wait(|| rig.released() == 2);
    assert!(peer.sound(&wave(&[8192, -8192], 515, 6)).is_empty());
    output.render(&mut stereo);
    assert_eq!(stereo, [0.0; 4]);
}

#[test]
fn d3_stale_or_wrong_direction_never_falls_back_to_default_mic() {
    use ptsr_model::rdp::audio::{Device, select_devices};
    let rig = Rig::new(0);
    let mut routes = AudioDevices::default();
    assert!(routes.register(Direction::Playback, "USB", rig.start()));
    assert!(routes.register(Direction::Capture, "USB", rig.start()));
    let (list, adapter) = routes.split();
    let speaker = list.playback[0].clone();
    for device in [None, Some(Device::new("USB")), Some(speaker.clone())] {
        let selection = select_devices(
            4,
            profile(),
            (80, 24),
            true,
            true,
            [Some(speaker.clone()), device],
        )
        .unwrap();
        let request = crate::system_audio::admit(selection.command, adapter.clone()).unwrap();
        let Requested::RdpOnce(_, LoginGrant::Audio(audio)) = request else {
            panic!("missing audio");
        };
        let mut peer = SessionAudio::new(audio);
        peer.capture(&[1, 2, 0, 0, 0]);
        peer.capture(&mic_formats());
        peer.capture(&mic_open(4));
        assert!(peer.pull_capture().is_empty());
        assert_eq!(selection.input.as_ref().unwrap().state(), State::Failed);
        assert_eq!(selection.output.as_ref().unwrap().state(), State::Waiting);
    }
    assert_eq!(rig.calls(), 0);
}

#[test]
fn headless_native_view_shows_handler_driven_statuses_and_ui_stop() {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<crate::Command>();
    let (evt_tx, evt_rx) = std::sync::mpsc::channel::<Event>();
    let mut target_profile = profile();
    target_profile.username = "u".into();
    evt_tx
        .send(Event::Snapshot(Snapshot {
            profiles: vec![target_profile],
            settings: Settings {
                language: Language::En,
                ssh_metrics: false,
                ..Default::default()
            },
            ..Default::default()
        }))
        .unwrap();
    let mut app = PtsrApp::new(cmd_tx, evt_rx);
    app.configure_audio(true, false);
    let ctx = egui::Context::default();
    let mut time = 0.0;
    tick(&mut app, &ctx, &mut time, vec![]);
    // Pick the RDP profile and open the one-shot audio dialog through the UI.
    ui_click_text(&mut app, &ctx, &mut time, "Headless");
    tick(&mut app, &ctx, &mut time, vec![]);
    ui_open_menu(&mut app, &ctx, &mut time, "PTSR  ▾");
    ui_click_text(&mut app, &ctx, &mut time, "RDP: system audio");
    let dialog = tick(&mut app, &ctx, &mut time, vec![]);
    assert!(has_text(&dialog, "Play server audio"));
    ui_click_text(&mut app, &ctx, &mut time, "Play server audio");
    ui_click_text(&mut app, &ctx, &mut time, "Allow for this login");
    let command = cmd_rx.try_recv().expect("audio command from UI");
    let crate::Command::ConnectAudioOnce {
        pane, ref target, ..
    } = command
    else {
        panic!("expected audio command");
    };
    assert_eq!(target.id, "headless");
    evt_tx
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    let shown = tick(&mut app, &ctx, &mut time, vec![]);
    assert!(has_text(&shown, "Playback: waiting"));
    assert!(has_text(&shown, "Microphone: off"));
    assert!(!has_text(&shown, "Stop microphone"));

    let rig = Rig::new(0);
    let request = crate::system_audio::admit(command, Some(rig.start())).unwrap();
    let crate::Requested::RdpOnce(_, crate::LoginGrant::Audio(audio)) = request else {
        panic!("expected audio grant");
    };
    let mut audio = SessionAudio::new(audio);
    assert_eq!(audio.sound(&sound_formats()).len(), 2);
    assert_eq!(
        audio
            .sound(&wave(&[-32768, 16384, 8192, -16384], 513, 4))
            .len(),
        1
    );
    wait(|| rig.opened() == 1);
    let playback = rig.port(Direction::Playback);
    let mut block = [0.0; 4];
    playback.render(&mut block);
    let shown = tick(&mut app, &ctx, &mut time, vec![]);
    assert!(has_text(&shown, "Playback: PCM stream"));
    assert!(has_text(&shown, "Microphone: off"));

    // Server CLOSE is shown as a refusal after the owner thread releases.
    assert!(audio.sound(&[1, 0, 0, 0]).is_empty());
    wait(|| {
        rig.released() == 1
            && has_text(
                &tick(&mut app, &ctx, &mut time, vec![]),
                "Playback: server refused",
            )
    });
    let shown = tick(&mut app, &ctx, &mut time, vec![]);
    assert!(has_text(&shown, "Playback: server refused"));
    assert!(!has_text(&shown, "Stop playback"));

    // A second pane: capture refusal and UI stop path.
    let (cmd_tx2, cmd_rx2) = std::sync::mpsc::channel::<crate::Command>();
    let (evt_tx2, evt_rx2) = std::sync::mpsc::channel::<Event>();
    evt_tx2
        .send(Event::Snapshot(Snapshot {
            profiles: vec![profile()],
            settings: Settings {
                language: Language::En,
                ssh_metrics: false,
                ..Default::default()
            },
            ..Default::default()
        }))
        .unwrap();
    let mut app2 = PtsrApp::new(cmd_tx2, evt_rx2);
    app2.configure_audio(true, false);
    let ctx2 = egui::Context::default();
    let mut t2 = 0.0;
    tick(&mut app2, &ctx2, &mut t2, vec![]);
    ui_click_text(&mut app2, &ctx2, &mut t2, "Headless");
    tick(&mut app2, &ctx2, &mut t2, vec![]);
    ui_open_menu(&mut app2, &ctx2, &mut t2, "PTSR  ▾");
    ui_click_text(&mut app2, &ctx2, &mut t2, "RDP: system audio");
    tick(&mut app2, &ctx2, &mut t2, vec![]);
    ui_click_text(
        &mut app2,
        &ctx2,
        &mut t2,
        "Allow the server to record the microphone",
    );
    ui_click_text(&mut app2, &ctx2, &mut t2, "Allow for this login");
    let command = cmd_rx2.try_recv().expect("capture command from UI");
    let crate::Command::ConnectAudioOnce { pane, .. } = command else {
        panic!("expected audio command");
    };
    evt_tx2
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    let rig = Rig::new(0);
    let request = crate::system_audio::admit(command, Some(rig.start())).unwrap();
    let crate::Requested::RdpOnce(_, crate::LoginGrant::Audio(audio)) = request else {
        panic!("expected audio grant");
    };
    let mut audio = SessionAudio::new(audio);
    assert_eq!(audio.capture(&[1, 2, 0, 0, 0]).len(), 1);
    assert_eq!(audio.capture(&mic_formats()).len(), 2);
    assert!(!audio.capture(&mic_open(4)).is_empty());
    assert!(audio.pull_capture().is_empty());
    wait(|| rig.opened() == 1);
    let capture = rig.port(Direction::Capture);
    assert!(capture.record(&[0.5; 4]));
    assert!(!audio.pull_capture().is_empty());
    let shown = tick(&mut app2, &ctx2, &mut t2, vec![]);
    assert!(has_text(&shown, "Playback: off"));
    assert!(has_text(&shown, "Microphone: PCM stream"));
    // Stop through the real toolbar button.
    let pos = label(&shown, "Stop microphone");
    tick(
        &mut app2,
        &ctx2,
        &mut t2,
        vec![egui::Event::PointerMoved(pos)],
    );
    tick(&mut app2, &ctx2, &mut t2, click(pos));
    wait(|| {
        rig.released() == 1
            && has_text(
                &tick(&mut app2, &ctx2, &mut t2, vec![]),
                "Microphone: stopped",
            )
    });
    let shown = tick(&mut app2, &ctx2, &mut t2, vec![]);
    assert!(has_text(&shown, "Microphone: stopped"));
    assert!(!has_text(&shown, "Stop microphone"));
}

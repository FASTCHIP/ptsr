//! In-memory desktop boundary: one byte activates the peer, subsequent bytes
//! round-trip on the very same channel. No TLS, login material or host services.
use super::*;
use crate::audio_headless::{sound_formats, wave};
use crate::{
    AudioDevices, AudioStart, Controller, LoginGrant, OpeningIds, Requested, session_resources,
};
use ptsr_desktop::{PtsrApp, egui};
use ptsr_model::{Command, PaneId, Settings, Snapshot};
use ptsr_rdp::session::system_audio::{Direction, Port, SessionAudio};
use ptsr_rdp::session::{ActiveFrames, Audio};
use std::io::{Read, Write};
use std::sync::mpsc::channel;

// Cargo does not enable cfg(test) in dependencies. Compile the production
// Desktop definition and its advance loop here with a private test backend.
// Framing and transport failures still come from ptsr_rdp's actual Wire.
#[path = "../../../../../ptsr-rdp/src/session/desktop.rs"]
mod desktop;
mod reader_order;
use desktop::Desktop;

struct Stream(peer::Channel);
// Test substitution at the plaintext side of the session transport only.
type TlsStream = Stream;

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        // Acknowledge only bytes consumed by Wire, leaving EOF untouched.
        self.0.write_all(&buf[..n])?;
        Ok(n)
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

struct DesktopState {
    finished: bool,
    audio: Option<SessionAudio>,
}

impl Desktop {
    fn memory(link: peer::Channel, audio: Option<Audio>) -> Self {
        // The synthetic peer offers RDPSND only after the same activation byte
        // as the display. Exercise the real format negotiation and lazy opener.
        let mut audio = audio.map(SessionAudio::new);
        if let Some(sound) = &mut audio {
            assert!(sound.capture(&[1, 2, 0, 0, 0]).is_empty());
            let formats = sound.sound(&sound_formats());
            let samples = [8192, -16384, -16384, 8192, 16384, -8192];
            let confirmed = sound.sound(&wave(&samples, 1, 1));
            // A revoked endpoint must answer neither packet.
            assert!(matches!((formats.len(), confirmed.len()), (2, 1) | (0, 0)));
        }
        Self {
            frames: ActiveFrames::new(Stream(link)),
            state: DesktopState {
                audio,
                finished: false,
            },
            closed: false,
        }
    }

    fn process_frame(&mut self, _: &Screen, _: impl Sized) -> Result<Step, Failure> {
        panic!("a truncated TPKT must not reach graphics")
    }

    fn send_audio_input(&mut self) -> Result<(), Failure> {
        assert!(!self.state.finished);
        Ok(())
    }

    fn finish_channels(&mut self) {
        assert!(self.is_closed());
        assert!(!std::mem::replace(&mut self.state.finished, true));
        if let Some(sound) = &mut self.state.audio {
            sound.finish();
        }
    }
}

struct MemorySession {
    driver: Option<Memory>,
    store: FakeStore,
    audio: Option<Audio>,
}

impl SessionAttempt for MemorySession {
    async fn attempt(
        &mut self,
        lane: &Lane,
        login: &mut Login,
        _ops: Arc<Mutex<mpsc::Receiver<Op>>>,
        policy: &mut Policy,
    ) -> Result<End> {
        let backend = mstsgu::adapter(self.driver.take().expect("automatic retry"));
        let (socket, mut link, fp) = connect_routed(
            lane,
            &login.profile,
            &mut self.store,
            backend,
            |link, prior| {
                let target = fixed_cert("cd");
                assert!(prior.is_none_or(|fp| fp == target.fingerprint));
                Ok((link, target))
            },
            |_| async { panic!("direct fallback") },
        )
        .await?
        .expect("gateway channel");
        let attempt = NlaAttempt::trusted(
            lane,
            login.profile.rdp_options.nla,
            check_pin(lane, self.store.pin().as_deref(), Some(&fp)),
        )?;
        let audio = self.audio.take();
        let start = attempt.open(|| {
            task::spawn_blocking(move || {
                let mut hello = [0];
                link.read_exact(&mut hello)?;
                assert_eq!(hello, [1]);
                Ok::<_, std::io::Error>(Desktop::memory(link, audio))
            })
        })?;
        let mut desktop = bounded(lane, &socket, start, Duration::from_secs(3)).await??;
        let (screen, _owner) = attempt
            .publish_ready(ptsr_rdp::Protocol::Ntlm, |s| {
                login.stops.display.activate(s.id())
            })
            .await?;
        policy.settled();
        let own = lane.clone();
        active_worker(lane, socket, move || {
            active_loop(&own, || {
                match advance_live(&own, desktop.is_closed(), || desktop.advance(&screen)) {
                    Err(end) => {
                        assert!(desktop.is_closed() && desktop.state.finished);
                        Ok(Some(end))
                    }
                    Ok(Step::Closed) => Ok(Some(End::Closed)),
                    Ok(_) => Ok(None),
                }
            })
        })
        .await
    }
}

struct Ui {
    app: PtsrApp,
    ctx: egui::Context,
    time: f64,
    send: Sender<Event>,
    commands: Receiver<Command>,
    ids: OpeningIds,
    profiles: Vec<ProfileMeta>,
}

impl Ui {
    fn new() -> Self {
        let profiles: Vec<_> = ["Neighbor", "Gateway QA"]
            .into_iter()
            .map(|name| {
                let mut p = synthetic_target();
                p.id = name.into();
                p.name = name.into();
                p.rdp_options.rd_gateway = Some(selected());
                p
            })
            .collect();
        Self::with_profiles(profiles)
    }

    fn with_profiles(profiles: Vec<ProfileMeta>) -> Self {
        let (send, events) = channel();
        let (sink, commands) = channel();
        send.send(Event::Snapshot(Snapshot {
            profiles: profiles.clone(),
            settings: Settings {
                language: Language::En,
                ssh_metrics: false,
                ..Default::default()
            },
            ..Default::default()
        }))
        .unwrap();
        Self {
            app: PtsrApp::new(sink, events),
            ctx: Default::default(),
            time: 0.,
            send,
            commands,
            ids: OpeningIds::new(false),
            profiles,
        }
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        self.time += 0.04;
        self.ctx.run_ui(
            egui::RawInput {
                time: Some(self.time),
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1440., 960.),
                )),
                events,
                ..Default::default()
            },
            |ui| self.app.show(ui),
        )
    }

    fn click(&mut self, label: &str, count: usize) {
        fn locate(shape: &egui::Shape, label: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Vec(v) => v.iter().find_map(|s| locate(s, label)),
                egui::Shape::Text(t) if t.galley.job.text == label => {
                    Some(t.pos + t.galley.rect.center().to_vec2())
                }
                _ => None,
            }
        }
        // Separate intentional double clicks from preceding dialog clicks.
        self.time += 0.6;
        let mut last = None;
        for _ in 0..10 {
            let frame = self.frame(vec![]);
            let next = frame
                .shapes
                .iter()
                .filter_map(|s| locate(&s.shape, label).filter(|p| s.clip_rect.contains(*p)))
                .min_by(|a, b| a.x.total_cmp(&b.x));
            if let Some(pos) = next
                && next == last
            {
                self.frame(vec![egui::Event::PointerMoved(pos)]);
                for _ in 0..count {
                    for pressed in [true, false] {
                        self.frame(vec![egui::Event::PointerButton {
                            pos,
                            pressed,
                            button: egui::PointerButton::Primary,
                            modifiers: egui::Modifiers::NONE,
                        }]);
                    }
                }
                return;
            }
            last = next;
        }
        panic!("missing control: {label}");
    }

    fn command(&self, label: &str) -> Command {
        self.commands.try_recv().expect(label)
    }

    fn speaker(&mut self) -> (AudioStart, Receiver<Arc<Port>>) {
        let (opened, ports) = channel();
        let mut devices = AudioDevices::default();
        assert!(devices.register(
            Direction::Playback,
            "Memory output",
            Arc::new(move |port| opened.send(port).is_ok()),
        ));
        let (list, start) = devices.split();
        self.app.configure_audio_devices(list);
        (start.unwrap(), ports)
    }

    fn resources(&mut self, name: &str, playback: bool, start: &AudioStart) -> (PaneId, Requested) {
        self.click(name, 1);
        self.click("PTSR  ▾", 1);
        self.click("RDP: local resources…", 1);
        if playback {
            self.click("Select device", 1);
            self.click("1. Memory output", 1);
            self.click("Play server audio", 1);
        }
        assert!(self.commands.try_recv().is_err());
        self.click("Connect once with selection", 1);
        let Command::ConnectResources {
            pane,
            target,
            resources,
            ..
        } = self.command("resources")
        else {
            panic!("expected a single resource command")
        };
        assert_eq!(target.name, name);
        assert_eq!(resources.playback.is_some(), playback);
        assert!(resources.capture.is_none() && resources.card.is_none());
        assert!(resources.files.is_none() && resources.print.is_none());
        assert!(!resources.allow_text && !resources.allow_drive);
        assert!(self.commands.try_recv().is_err());
        let request = session_resources(pane, target, *resources, Some(start.clone())).unwrap();
        (pane, request)
    }
}

struct Pane {
    lane: Lane,
    halt: watch::Sender<bool>,
    rx: Receiver<Event>,
    remote: DuplexStream,
    worker: JoinHandle<()>,
    screen: Screen,
    trust: u64,
    login: u64,
}

async fn event(rx: &Receiver<Event>) -> Event {
    timeout(Duration::from_secs(3), async {
        loop {
            match rx.try_recv() {
                Ok(e) => return e,
                Err(TryRecvError::Empty) => tokio::time::sleep(Duration::from_millis(1)).await,
                Err(_) => panic!("event bus closed"),
            }
        }
    })
    .await
    .expect("pane event")
}

impl Pane {
    async fn open(ui: &mut Ui, store: FakeStore, previous: Option<&Self>) -> Self {
        let Command::ConnectChecked { pane, target, .. } = ui.command("open or reconnect") else {
            panic!("expected a checked connection")
        };
        Self::open_request(
            ui,
            store,
            previous,
            pane,
            Requested::Confirmed(target),
            None,
        )
        .await
    }

    async fn open_request(
        ui: &mut Ui,
        store: FakeStore,
        previous: Option<&Self>,
        pane: PaneId,
        request: Requested,
        flags: Option<u32>,
    ) -> Self {
        ui.ids.claim_once(pane).unwrap();
        let once = matches!(request, Requested::RdpOnce(..));
        let (resolved, grant) = request.resolve(ui.profiles.clone()).unwrap();
        let audio = match grant {
            Some(LoginGrant::Resources(plan)) if once => plan.audio,
            None if !once => None,
            _ => panic!("unexpected grant for this attempt"),
        };
        let profile = resolved.unwrap();
        if let Some(old) = previous {
            assert_ne!(old.lane.id, pane);
            assert_eq!(profile, ui.profiles[1]);
        }
        let (mut lane, halt, rx) = fixture(Language::En);
        lane.id = pane;
        let (mut driver, mut remote) = pair();
        driver.policy.redirection_flags = flags;
        let stages = driver.stages.clone();
        let own = lane.clone();
        let worker = tokio::spawn(async move {
            let (_tx, ops) = mpsc::channel(32);
            let mut login = Login {
                profile,
                disk: None,
                pin: store.pin(),
                stops: Arc::default(),
            };
            let transport = MemorySession {
                driver: Some(driver),
                store,
                audio,
            };
            let worker = session_loop(&own, &mut login, ops, transport);
            Controller::supervise(&own, None, worker).await;
        });
        let mut trust = None;
        let mut login = None;
        let mut connected = false;
        let screen = loop {
            let e = event(&rx).await;
            let action = match &e {
                Event::State {
                    pane: id,
                    stage: Stage::Connecting,
                    ..
                } if *id == pane && !connected => None,
                Event::State {
                    pane: id,
                    stage: Stage::Connected,
                    ..
                } if *id == pane && !connected => {
                    connected = true;
                    None
                }
                Event::GatewayTrust {
                    pane: id,
                    name_mismatch,
                    request,
                    fingerprint,
                    ..
                } if *id == pane => {
                    if name_mismatch.is_none() {
                        assert_eq!(stages.load(Ordering::SeqCst), 0);
                        assert!(trust.replace(*request).is_none());
                        if let Some(old) = previous {
                            assert_ne!(old.trust, *request);
                            assert!(
                                answer(
                                    &lane.gate,
                                    Reply::GatewayTrust {
                                        request: old.trust,
                                        fingerprint: fingerprint.clone(),
                                        accept: true,
                                    }
                                )
                                .is_err()
                            );
                        }
                        Some("Verify gateway")
                    } else {
                        assert!(previous.is_none());
                        assert_eq!(*fingerprint, fixed_cert("cd").fingerprint);
                        Some("Trust")
                    }
                }
                Event::GatewayLogin {
                    pane: id, request, ..
                } if *id == pane => {
                    assert_eq!(stages.load(Ordering::SeqCst), 1);
                    assert!(login.replace(*request).is_none());
                    if let Some(old) = previous {
                        assert_ne!(old.login, *request);
                        assert!(
                            answer(
                                &lane.gate,
                                Reply::GatewayLogin {
                                    request: old.login,
                                    accept: true
                                }
                            )
                            .is_err()
                        );
                    }
                    Some("Sign in to gateway")
                }
                Event::RdpScreen { pane: id, screen } if *id == pane && connected => {
                    let screen = screen.clone();
                    ui.send.send(e).unwrap();
                    ui.frame(vec![]);
                    break screen;
                }
                _ => panic!("unexpected event during activation"),
            };
            ui.send.send(e).unwrap();
            if let Some(label) = action {
                ui.click(label, 1);
                let reply = match ui.command(label) {
                    Command::AnswerGatewayTrust {
                        pane: id,
                        request,
                        fingerprint,
                        accept: true,
                    } if id == pane => Reply::GatewayTrust {
                        request,
                        fingerprint,
                        accept: true,
                    },
                    Command::AnswerGatewayLogin {
                        pane: id,
                        request,
                        accept: true,
                    } if id == pane => {
                        remote.write_all(&[1]).await.unwrap();
                        Reply::GatewayLogin {
                            request,
                            accept: true,
                        }
                    }
                    _ => panic!("misaddressed consent"),
                };
                answer(&lane.gate, reply).unwrap();
            }
        };
        assert_eq!(stages.load(Ordering::SeqCst), 2);
        Self {
            lane,
            halt,
            rx,
            remote,
            worker,
            screen,
            trust: trust.unwrap(),
            login: login.unwrap(),
        }
    }

    async fn ping(&mut self, byte: u8) {
        assert!(self.lane.ready.load(Ordering::Acquire));
        assert!(self.screen.nla_package().is_some());
        // Keep the frame incomplete, including across successive neighbor
        // checks. Only the independent peer decides when to cut the stream.
        let fragment = [3, 0, 0, 32, byte];
        self.remote.write_all(&fragment).await.unwrap();
        let mut received = [0; 5];
        timeout(
            Duration::from_secs(2),
            self.remote.read_exact(&mut received),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(received, fragment);
        assert!(matches!(self.rx.try_recv(), Err(TryRecvError::Empty)));
    }

    async fn lose_link(&mut self, ui: &mut Ui) {
        assert!(!self.worker.is_finished());
        self.remote.shutdown().await.unwrap();
        let terminal = event(&self.rx).await;
        assert!(
            matches!(&terminal, Event::State { pane, stage: Stage::Failed, message }
            if *pane == self.lane.id && message.contains("RDP transport disconnected")
                && message.contains("RD Gateway: reconnect manually"))
        );
        timeout(Duration::from_secs(2), &mut self.worker)
            .await
            .unwrap()
            .unwrap();
        closed(&mut self.remote).await;
        assert!(!self.lane.ready.load(Ordering::Acquire));
        assert!(self.screen.activation_expired());
        assert!(self.lane.gate.lock().unwrap().is_none());
        assert!(matches!(self.rx.try_recv(), Err(TryRecvError::Empty)));
        ui.send.send(terminal).unwrap();
        ui.frame(vec![]);
        assert!(ui.commands.try_recv().is_err());
    }

    async fn stop(mut self) {
        self.halt.send(true).unwrap();
        timeout(Duration::from_secs(2), self.worker)
            .await
            .unwrap()
            .unwrap();
        closed(&mut self.remote).await;
        assert!(self.rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn d8_active_gateway_loss_and_manual_reconnect() {
    let mut ui = Ui::new();
    let store = FakeStore::new(Some(selected()), None);
    ui.click("Neighbor", 2);
    let mut neighbor = Pane::open(&mut ui, store.clone(), None).await;
    neighbor.ping(7).await;
    ui.click("Gateway QA", 2);
    let mut old = Pane::open(&mut ui, store.clone(), None).await;
    old.ping(8).await;
    assert_ne!(neighbor.lane.id, old.lane.id);
    old.lose_link(&mut ui).await;
    neighbor.ping(9).await;
    ui.click("Reconnect", 1);
    let mut fresh = Pane::open(&mut ui, store.clone(), Some(&old)).await;
    assert!(!fresh.screen.same_session(&old.screen));
    fresh.ping(10).await;
    neighbor.ping(11).await;
    assert_eq!(store.remembered(), 1);
    assert_eq!(store.pin(), Some(fixed_cert("cd").fingerprint));
    fresh.stop().await;
    neighbor.stop().await;
}

// A fresh, passwordless fixture in the isolated test build directory.
fn gateway_book() -> (tempfile::TempDir, SharedStore, ProfileMeta) {
    let exe = std::env::current_exe().unwrap();
    let home = tempfile::tempdir_in(exe.parent().unwrap()).unwrap();
    let mut book = Store::open(home.path()).unwrap();
    let draft = ptsr_model::ProfileDraft {
        id: None,
        name: "Gateway QA".into(),
        folder: String::new(),
        icon: None,
        gateway: None,
        tags: vec![],
        protocol: Protocol::Rdp,
        host: "node.invalid".into(),
        port: 3389,
        username: "user".into(),
        resolution: Default::default(),
        rdp_options: ptsr_model::rdp::Options {
            rd_gateway: Some(selected()),
            ..Default::default()
        },
    };
    let target = book
        .save_profile(draft, ptsr_model::PasswordChange::Clear)
        .unwrap();
    (home, Arc::new(Mutex::new(book)), target)
}

// Exercise LiveSession, not a copy of its empty-bundle / display-only test.
// The selected route has no native sign-in identity. Only the scoped memory
// provider can accept it. The fixture never supplies a TLS or NLA response.
async fn run_to_policy(
    lane: &Lane,
    store: SharedStore,
    profile: ProfileMeta,
    grant: LoginGrant,
    driver: Memory,
) -> (anyhow::Error, Option<bool>) {
    assert_eq!(profile.rdp_options.rd_gateway, Some(selected()));
    let (observed, gate) = channel();
    let provider = std::cell::Cell::new(Some(driver));
    let (_tx, ops) = mpsc::channel(1);
    let stop_drive = !matches!(&grant, LoginGrant::Resources(plan) if plan.drive);
    let worker = run(
        lane,
        store,
        profile,
        ops,
        Arc::new(|_, _| panic!("unexpected PCM factory")),
        Some(grant),
        Arc::new(Stops {
            drive: stop_drive.into(),
            text: true.into(),
            printer: true.into(),
            ..Default::default()
        }),
    );
    let result = mstsgu::TEST_ADAPTER
        .scope(
            Box::new(move |scope| {
                observed.send(scope.clone()).unwrap();
                mstsgu::scoped_adapter(provider.take().expect("automatic retry"), scope)
            }),
            worker,
        )
        .await;
    let actual = gate.try_recv().unwrap().map(|g| g.load(Ordering::Acquire));
    (result.unwrap_err(), actual)
}

#[tokio::test]
async fn a4_resource_command_reaches_the_session_policy_gate_before_target_io() {
    let (_home, store, target) = gateway_book();
    let inspect = Fault::Inspect(InspectFault::TargetRefused(5));
    let blocked = Fault::PolicyUnsupported;
    let enable_all = Some(0x8000_0000);
    let disable_all = Some(0x4000_0000);
    for (flags, playback, expected_gate, expected) in [
        (None, false, Some(false), inspect),
        (enable_all, false, Some(false), inspect),
        (None, true, None, inspect),
        (enable_all, true, None, inspect),
        (Some(0), false, Some(true), inspect),
        (Some(0x01), false, Some(true), inspect),
        (disable_all, false, Some(true), inspect),
        (Some(0), true, None, blocked),
        (Some(0x01), true, None, blocked),
        (disable_all, true, None, blocked),
        (enable_all, true, None, Fault::Cancelled),
    ] {
        let profiles = store.lock().unwrap().snapshot().profiles;
        assert_eq!(profiles.as_slice(), std::slice::from_ref(&target));
        let mut ui = Ui::with_profiles(profiles);
        let (start, ports) = ui.speaker();
        let (pane, request) = ui.resources(&target.name, playback, &start);
        ui.ids.claim_once(pane).unwrap();
        let (profile, grant) = request.resolve(ui.profiles).unwrap();
        let grant = grant.unwrap();
        assert!(matches!(&grant, LoginGrant::Resources(plan) if plan.audio.is_some() == playback));
        let (mut lane, halt, mut rx) = fixture(Language::En);
        lane.id = pane;
        let (mut driver, mut remote) = pair();
        driver.policy.redirection_flags = flags;
        let stages = driver.stages.clone();
        let (late, wait) = oneshot::channel();
        if expected == Fault::Cancelled {
            driver.wait = Some(wait);
        } else if expected == inspect {
            remote
                .write_all(&[3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 3, 0, 8, 0, 5, 0, 0, 0])
                .await
                .unwrap();
        }
        let worker = run_to_policy(&lane, store.clone(), profile.unwrap(), grant, driver);
        let consent = async {
            sign_in(&lane, &mut rx, &stages, None).await;
            until(|| stages.load(Ordering::SeqCst) == 2).await;
            if expected == Fault::Cancelled {
                halt.send(true).unwrap();
            }
        };
        let ((error, actual), ()) = timeout(Duration::from_secs(5), async {
            tokio::join!(worker, consent)
        })
        .await
        .unwrap();
        assert_eq!(error.downcast_ref::<Fault>(), Some(&expected), "{flags:?}");
        assert_eq!(actual, expected_gate, "{flags:?}, playback={playback}");
        if expected == inspect {
            let mut hello = [0; 19];
            timeout(Duration::from_secs(2), remote.read_exact(&mut hello))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(hello[..6], [3, 0, 0, 19, 14, 0xe0]);
        } else if expected == blocked {
            let message = error.to_string();
            assert!(message.contains("Cannot enforce RD Gateway tunnel policy"));
            assert!(message.contains("No retry or direct fallback"));
        }
        closed(&mut remote).await;
        if expected == Fault::Cancelled {
            assert!(late.send(()).is_err());
        }
        assert!(!lane.ready.load(Ordering::Acquire));
        assert!(lane.connected_at.get().is_none());
        assert!(rx.try_iter().all(|e| matches!(
            e,
            Event::State {
                stage: Stage::Connecting,
                ..
            }
        )));
        assert_eq!(ports.try_iter().count(), 0);
    }
    assert_eq!(store.lock().unwrap().snapshot().profiles, [target]);
}

#[tokio::test]
async fn a4_permissive_gateway_never_opens_absent_or_withdrawn_playback() {
    for flags in [None, Some(0x8000_0000)] {
        for withdraw in [false, true] {
            let mut ui = Ui::new();
            let (start, ports) = ui.speaker();
            let (pane, request) = ui.resources("Gateway QA", withdraw, &start);
            if withdraw {
                // Already admitted by session_resources, not yet negotiated.
                ui.click("Stop playback", 1);
            }
            let store = FakeStore::new(Some(selected()), None);
            let mut live = Pane::open_request(&mut ui, store, None, pane, request, flags).await;
            live.ping(1).await;
            live.stop().await;
            assert_eq!(ports.try_iter().count(), 0);
        }
    }
}

#[tokio::test]
async fn a4_audio_consent_and_gateway_answers_do_not_follow_reconnect() {
    for withdraw in [false, true] {
        reconnect_with_audio(withdraw).await;
    }
}

async fn reconnect_with_audio(withdraw: bool) {
    let mut ui = Ui::new();
    let (start, ports) = ui.speaker();
    let store = FakeStore::new(Some(selected()), None);
    let (b, request) = ui.resources("Neighbor", true, &start);
    assert!(ports.try_recv().is_err());
    let mut neighbor = Pane::open_request(&mut ui, store.clone(), None, b, request, None).await;
    let output_b = ports.try_recv().unwrap();
    let mut frame = [0.; 2];
    output_b.render(&mut frame);
    assert_eq!(frame, [0.25, -0.5]);

    let (a, request) = ui.resources("Gateway QA", true, &start);
    assert_ne!(a, b);
    assert!(ports.try_recv().is_err());
    let enabled = Some(0x8000_0000);
    let mut old = Pane::open_request(&mut ui, store.clone(), None, a, request, enabled).await;
    let output_a = ports.try_recv().unwrap();
    assert!(!Arc::ptr_eq(&output_a, &output_b));
    output_a.render(&mut frame);
    assert_eq!(frame, [0.25, -0.5]);
    if withdraw {
        ui.click("Stop playback", 1);
    }
    assert_eq!(output_a.active(), !withdraw);
    old.ping(1).await;
    old.lose_link(&mut ui).await;
    assert!(!output_a.active());
    output_a.render(&mut frame);
    assert_eq!(frame, [0.; 2]);
    neighbor.ping(2).await;
    output_b.render(&mut frame);
    assert_eq!(frame, [-0.5, 0.25]);

    ui.click("Reconnect", 1);
    let Command::ConnectRdpRestricted { pane, target, .. } = ui.command("restricted retry") else {
        panic!("retry must not carry the old resource selection")
    };
    let request = Requested::RdpRestricted(target);
    let mut fresh = Pane::open_request(&mut ui, store, Some(&old), pane, request, enabled).await;
    fresh.ping(3).await;
    neighbor.ping(4).await;
    output_b.render(&mut frame);
    assert_eq!(frame, [0.5, -0.25]);
    assert_eq!(output_b.rendered_frames(), 3);
    assert!(output_b.active() && !output_a.active());
    assert!(ports.try_recv().is_err());
    fresh.stop().await;
    neighbor.stop().await;
    assert!(!output_b.active());
}

#[tokio::test]
async fn a4_one_shot_reader_must_not_open_before_policy() {
    use ptsr_model::rdp::peripheral::{Catalog, Descriptor, Kind, Permit, Refusal, Support};
    use ptsr_rdp::session::peripheral::Link;

    struct Counted {
        inner: Arc<dyn crate::PeripheralBackend>,
        opens: AtomicUsize,
    }
    impl crate::PeripheralBackend for Counted {
        fn supports_scard(&self) -> bool {
            self.inner.supports_scard()
        }
        fn support(&self, kind: Kind) -> Support {
            self.inner.support(kind)
        }
        fn catalog(&self) -> Catalog {
            self.inner.catalog()
        }
        fn open(&self, descriptor: &Descriptor, permit: &Permit) -> Result<Link, Refusal> {
            let link = self.inner.open(descriptor, permit)?;
            self.opens.fetch_add(1, Ordering::SeqCst);
            Ok(link)
        }
    }

    let (_home, store, target) = gateway_book();
    let (lane, _halt, mut rx) = fixture(Language::En);
    // LocalPreviewPeripheral is a name-only, cardless synthetic reader. No discovery.
    let (_, mut setup) = crate::peripherals::desktop_adapters(None);
    let counted = Arc::new(Counted {
        inner: setup.peripheral.take().unwrap(),
        opens: AtomicUsize::new(0),
    });
    let descriptor = counted.inner.catalog().devices()[0].clone();
    assert!(descriptor.kind() == Kind::SmartCard);
    setup.peripheral = Some(counted.clone());
    let (_control, permit) = descriptor.allow_once();
    let grant = OpeningIds::new(false)
        .admit_peripheral(lane.id, &setup, descriptor, permit, &lane.bus, || {
            Ok(Language::En)
        })
        .unwrap()
        .unwrap();
    let (profile, grant) = Requested::RdpOnce(target, grant)
        .resolve(store.lock().unwrap().snapshot().profiles)
        .unwrap();
    let (mut driver, mut peer) = pair();
    driver.policy.redirection_flags = Some(0x4000_0000); // DISABLE_ALL
    assert_eq!(counted.opens.load(Ordering::SeqCst), 0);
    let worker = run_to_policy(&lane, store, profile.unwrap(), grant.unwrap(), driver);
    let consent = async {
        let mut statuses = vec![];
        let route = await_prompt(&mut rx, &mut statuses).await;
        let early = counted.opens.load(Ordering::SeqCst);
        answer_trust(&lane, &route, true);
        let login = await_prompt(&mut rx, &mut statuses).await;
        answer_login(&lane, &login, true);
        early
    };
    let ((err, gate), early) = timeout(Duration::from_secs(5), async {
        tokio::join!(worker, consent)
    })
    .await
    .unwrap();
    assert_eq!(err.downcast_ref::<Fault>(), Some(&Fault::PolicyUnsupported));
    assert_eq!(gate, None);
    closed(&mut peer).await;
    assert!(lane.connected_at.get().is_none());
    assert_eq!(
        (early, counted.opens.load(Ordering::SeqCst)),
        (0, 0),
        "successful virtual reader opens (at gateway trust prompt, after policy refusal)"
    );
}

//! In-memory desktop boundary: one byte activates the peer, subsequent bytes
//! round-trip on the very same channel. No TLS, login material or host services.
use super::*;
use crate::{Controller, OpeningIds, Requested};
use ptsr_desktop::{PtsrApp, egui};
use ptsr_model::{Command, Settings, Snapshot};
use ptsr_rdp::session::ActiveFrames;
use std::io::{Read, Write};
use std::sync::mpsc::channel;

// Cargo does not enable cfg(test) in dependencies. Compile the production
// Desktop definition and its advance loop here with a private test backend.
// Framing and transport failures still come from ptsr_rdp's actual Wire.
#[path = "../../../../../ptsr-rdp/src/session/desktop.rs"]
mod desktop;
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

#[derive(Default)]
struct DesktopState {
    finished: bool,
}

impl Desktop {
    fn memory(link: peer::Channel) -> Self {
        Self {
            frames: ActiveFrames::new(Stream(link)),
            state: DesktopState::default(),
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
    }
}

struct MemorySession {
    driver: Option<Memory>,
    store: FakeStore,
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
        let start = attempt.open(|| {
            task::spawn_blocking(move || {
                let mut hello = [0];
                link.read_exact(&mut hello)?;
                assert_eq!(hello, [1]);
                Ok::<_, std::io::Error>(Desktop::memory(link))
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
        let (send, events) = channel();
        let (sink, commands) = channel();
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
        ui.ids.claim_once(pane).unwrap();
        let (resolved, grant) = Requested::Confirmed(target)
            .resolve(ui.profiles.clone())
            .unwrap();
        assert!(grant.is_none());
        let profile = resolved.unwrap();
        if let Some(old) = previous {
            assert_ne!(old.lane.id, pane);
            assert_eq!(profile, ui.profiles[1]);
        }
        let (mut lane, halt, rx) = fixture(Language::En);
        lane.id = pane;
        let (driver, mut remote) = pair();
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
    assert!(!old.worker.is_finished());
    old.remote.shutdown().await.unwrap();
    let terminal = event(&old.rx).await;
    assert!(
        matches!(&terminal, Event::State { pane, stage: Stage::Failed, message }
        if *pane == old.lane.id && message.contains("RDP transport disconnected")
            && message.contains("RD Gateway: reconnect manually"))
    );
    timeout(Duration::from_secs(2), &mut old.worker)
        .await
        .unwrap()
        .unwrap();
    closed(&mut old.remote).await;
    assert!(!old.lane.ready.load(Ordering::Acquire));
    assert!(old.screen.activation_expired());
    assert!(old.lane.gate.lock().unwrap().is_none());
    assert!(matches!(old.rx.try_recv(), Err(TryRecvError::Empty)));
    ui.send.send(terminal).unwrap();
    ui.frame(vec![]);
    assert!(ui.commands.try_recv().is_err());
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

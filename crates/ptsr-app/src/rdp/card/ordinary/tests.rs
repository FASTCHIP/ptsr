//! No Windows calls: the command tests reject before the local launcher.
//! Completion tests exercise only a one-shot channel of refusal codes.
use super::*;
use crate::rdp::card::tests::{destination, pane};
use ptsr_model::{Command, Language, PasswordChange, ProfileDraft, rdp::card::Slot};
use std::sync::atomic::Ordering;

fn save(store: &mut Store, profile: ProfileMeta, id: Option<String>) -> ProfileMeta {
    store
        .save_profile(
            ProfileDraft {
                id,
                name: profile.name,
                folder: profile.folder,
                gateway: None,
                tags: vec![],
                icon: None,
                host: profile.host,
                port: profile.port,
                protocol: profile.protocol,
                username: profile.username,
                resolution: profile.resolution,
                rdp_options: profile.rdp_options,
            },
            PasswordChange::Clear,
        )
        .unwrap()
}

#[test]
fn ordinary_command_with_changed_or_revoked_consent_ends_before_any_provider() {
    use crate::{Bus, Controller, Dispatch, OpeningIds, RdpSetup};
    use ptsr_model::command_queue::{self, Delivery};
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let target = save(&mut store, destination(), None);
    let (events, rx) = std::sync::mpsc::sync_channel(16);
    let mut app = Controller {
        importer: Default::default(),
        panes: Default::default(),
        ids: OpeningIds::new(false),
        bus: Bus(events),
        store: Arc::new(Mutex::new(store)),
        forwards: None,
        layout: None,
        rdp_setup: RdpSetup {
            playback: Arc::new(|_, _| panic!("unexpected resource")),
            grant: None,
            audio: None,
        },
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    let (tx, queue) = command_queue::channel(8);
    let (probe, mut admissions) = mpsc::unbounded_channel();
    let dispatch = Dispatch {
        runtime: &rt,
        commands: &queue,
        display_probe: Some(probe),
    };
    for id in [1, 2] {
        let mut original = target.clone();
        if id == 1 {
            original.port += 1;
        }
        let (control, grant) =
            Grant::ordinary_local(&original, Slot::new("Synthetic", 4).unwrap()).unwrap();
        tx.send(Command::ConnectWindowsCard {
            pane: id,
            target: target.clone(),
            cols: 80,
            rows: 24,
            grant,
        })
        .unwrap();
        if id == 2 {
            control.stop();
        }
        let Delivery::Command(command) = queue.recv() else {
            panic!()
        };
        app.dispatch(&dispatch, command).unwrap();
        let route = app.panes.remove(&id).unwrap();
        assert!(
            route.stops.drive.load(Ordering::Acquire)
                && route.stops.text.load(Ordering::Acquire)
                && route.stops.printer.load(Ordering::Acquire)
        );
        rt.block_on(async {
            timeout(Duration::from_secs(3), route.task)
                .await
                .unwrap()
                .unwrap()
        });
        assert!(!route.ready.load(Ordering::Acquire) && route.gate.lock().unwrap().is_none());
        assert!(
            matches!(rx.try_recv(), Ok(Event::State {pane, stage: Stage::Connecting, ..}) if pane == id)
        );
        assert!(
            matches!(rx.try_recv(), Ok(Event::State {pane, stage: Stage::Failed, message})
            if pane == id && message.contains("CredSSP") && !message.contains(&target.username))
        );
        assert!(admissions.try_recv().is_err() && rx.try_recv().is_err());
        assert!(
            control.state()
                == if id == 1 {
                    State::Denied
                } else {
                    State::Closed
                }
        );
        assert!(!control.redirect() && !control.exchanged());
    }
    assert!(app.store.lock().unwrap().snapshot().profiles == [target]);
}

#[tokio::test(start_paused = true)]
async fn ordinary_live_session_spends_the_original_budget_even_behind_a_full_ui_queue() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path()).unwrap();
    let target = save(&mut store, destination(), None);
    let (control, grant) =
        Grant::ordinary_local(&target, Slot::new("Synthetic", 4).unwrap()).unwrap();
    let (probe, mut admissions) = mpsc::unbounded_channel();
    let stops = Arc::new(Stops {
        probe: Some(probe),
        ..Default::default()
    });
    let mut login = Login::new(&store, target, stops).unwrap();
    let (mut lane, _halt, _) = pane();
    // Nothing can consume the progress notice, hence the OS launcher cannot run.
    let (tx, rx) = std::sync::mpsc::sync_channel(0);
    lane.bus = crate::Bus(tx);
    let session = LiveSession {
        store: Arc::new(Mutex::new(store)),
        pcm: Arc::new(|_, _| panic!("unexpected resource")),
        grant: Some(crate::LoginGrant::WindowsCard(grant)),
    };
    assert!(!session.retry_allowed());
    tokio::time::advance(Duration::from_secs(89)).await;
    let result = timeout(
        Duration::from_secs(5),
        session_loop(&lane, &mut login, mpsc::channel(1).1, session),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(result.to_string().contains("Certificate check timed out"));
    assert!(control.state() == State::Denied && !control.redirect() && !control.exchanged());
    assert!(admissions.try_recv().is_err() && rx.try_recv().is_err());
    assert!(!lane.ready.load(Ordering::Acquire) && lane.connected_at.get().is_none());
}

#[tokio::test(start_paused = true)]
async fn ordinary_local_target_or_pin_change_discards_pending_and_queued_replies() {
    for pin_changed in [false, true] {
        for queued in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let p = save(&mut store, destination(), None);
            let login = Login::new(&store, p.clone(), Arc::default()).unwrap();
            let store = Arc::new(Mutex::new(store));
            let (lane, _halt, events) = pane();
            let (_control, mut grant) =
                Grant::ordinary_local(&p, Slot::new("A", 1).unwrap()).unwrap();
            let request = grant.take_check(&p).unwrap();
            let verify = || validate(&lane, &store, &login, &grant);
            verify().unwrap();
            let (tx, rx) = oneshot::channel();
            let late = if queued {
                tx.send(Blocker::CertificateUnavailable).unwrap();
                None
            } else {
                Some(tx)
            };
            if pin_changed {
                let other = format!("SHA256:{}", "b".repeat(64));
                store
                    .lock()
                    .unwrap()
                    .pin_rdp_leaf(&p.host, p.port, &other)
                    .unwrap();
            } else {
                let mut changed = p.clone();
                changed.username = "another@fixture.invalid".into();
                save(&mut store.lock().unwrap(), changed, Some(p.id.clone()));
            }
            let deadline = Instant::now() + Duration::from_secs(90);
            let reason = receive(&lane, deadline, rx, verify).await.unwrap_err();
            assert!(reason.to_string().contains(if pin_changed {
                "trust changed"
            } else {
                "destination changed"
            }));
            assert!(Instant::now() < deadline && events.try_recv().is_err());
            drop(grant);
            assert!(!request.live());
            if let Some(old) = late {
                assert!(old.send(Blocker::Cancelled).is_err());
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn ordinary_completion_never_moves_to_a_new_attempt() {
    for scenario in ["timeout", "expired", "cancelled", "lost worker"] {
        let (lane, halt, events) = pane();
        let (tx, rx) = oneshot::channel();
        let deadline = Instant::now() + Duration::from_secs(1);
        let late = match scenario {
            "timeout" => Some(tx),
            "lost worker" => {
                drop(tx);
                None
            }
            _ => {
                tx.send(Blocker::PackageUnavailable).unwrap();
                if scenario == "expired" {
                    tokio::time::advance(Duration::from_secs(1)).await;
                } else {
                    halt.send(true).unwrap();
                }
                None
            }
        };
        let reply = receive(&lane, deadline, rx, || Ok(())).await;
        if matches!(scenario, "timeout" | "expired") {
            assert!(reply.unwrap_err().to_string().contains("timed out"));
        } else {
            assert_eq!(reply.unwrap(), Blocker::Cancelled);
        }
        assert!(events.try_recv().is_err());
        let (next, _halt, _events) = pane();
        let (tx, rx) = oneshot::channel();
        if let Some(old) = late {
            assert!(old.send(Blocker::PackageUnavailable).is_err());
        }
        tx.send(Blocker::CardChanged).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        assert_eq!(
            receive(&next, deadline, rx, || Ok(())).await.unwrap(),
            Blocker::CardChanged
        );
    }
}

#[test]
fn ordinary_failures_are_localized_without_claiming_login_or_fallback() {
    let (mut lane, _halt, _events) = pane();
    for lang in [Language::En, Language::Ru] {
        lane.lang = lang;
        for why in [
            Blocker::Cancelled,
            Blocker::PackageUnavailable,
            Blocker::CertificateUnavailable,
            Blocker::CardChanged,
            Blocker::DelegationUnavailable,
        ] {
            let message = refusal(&lane, why).to_string();
            assert!(message.contains(lang.text(
                "Вход не выполнялся. Повтора с паролем нет.",
                "No sign-in was attempted. No password retry."
            )));
            assert!(!message.contains("Restricted Admin") && !message.contains("NTLM"));
        }
    }
}

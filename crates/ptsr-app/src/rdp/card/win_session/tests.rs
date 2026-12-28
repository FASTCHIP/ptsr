use super::*;
use crate::rdp::card::tests::{destination, pane};
use ptsr_model::{PasswordChange, ProfileDraft};
fn save(store: &mut Store) -> ProfileMeta {
    let p = destination();
    let mut r = p.rdp_options;
    r.nla = Nla::ConfirmNtlm;
    r.rd_gateway = None;
    store
        .save_profile(
            ProfileDraft {
                id: None,
                name: p.name,
                folder: p.folder,
                gateway: None,
                tags: vec![],
                icon: None,
                host: "win.lab.invalid".into(),
                port: 3389,
                protocol: Protocol::Rdp,
                username: "case@lab.invalid".into(),
                resolution: p.resolution,
                rdp_options: r,
            },
            PasswordChange::Clear,
        )
        .unwrap()
}
#[test]
fn windows_ordinary_transport_requires_event_and_never_uses_an_ironrdp_retry() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    rt.block_on(async {
        for i in 0..7 {
            let dir = tempfile::tempdir().unwrap();
            let mut store = Store::open(dir.path()).unwrap();
            let p = save(&mut store);
            let mut login = Login::new(&store, p.clone(), Arc::default()).unwrap();
            let db = Arc::new(Mutex::new(store));
            let (lane, _halt, events) = pane();
            let (ctl, mut g) = Grant::windows_session(&p, true, true).unwrap();
            if i == 0 {
                ctl.stop();
            }
            if i == 1 {
                login.pin = Some("unusable-existing-pin".into());
            }
            if i == 2 {
                login.profile.port += 1;
            }
            let mut called = false;
            let outcome = run_with(&lane, &db, &login, &mut g, |ticket, tx, _| {
                assert!(i >= 3 && !called && ticket.ready());
                called = true;
                assert_eq!(
                    ticket.destination(),
                    ("win.lab.invalid", 3389, "case@lab.invalid")
                );
                if i == 3 {
                    tx.send(Notice::Ended(Err(WindowsFailure::Policy))).ok();
                }
                if i == 4 {
                    tx.send(Notice::Ended(Ok(()))).ok();
                }
                if i == 5 {
                    ctl.stop();
                    assert!(!ticket.live());
                    tx.send(Notice::LoggedIn).ok();
                }
                if i == 6 {
                    tx.send(Notice::LoggedIn).ok();
                    tx.send(Notice::Ended(Ok(()))).ok();
                }
                Ok(())
            })
            .await;
            assert_eq!(called, i >= 3);
            assert_eq!(matches!(outcome, Ok(End::Closed)), i >= 5);
            assert_eq!(
                events
                    .try_iter()
                    .filter(|v| matches!(
                        v,
                        Event::State {
                            stage: Stage::Connected,
                            ..
                        }
                    ))
                    .count(),
                usize::from(i == 6)
            );
            if called {
                assert!(g.take_windows(&p).is_none());
            }
        }
    });
}

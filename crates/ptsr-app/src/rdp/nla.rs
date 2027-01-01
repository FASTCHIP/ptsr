use super::*;
use crate::routing::{Bus, answer};
use ptsr_model::{Language, PasswordChange, ProfileDraft};
use std::time::Duration;
use tokio::sync::watch;

const SYSTEM_LABEL: &str = if cfg!(target_os = "linux") {
    "Kerberos-only · MIT GSSAPI"
} else {
    "Kerberos-only · Windows SSPI"
};

fn draft(name: &str, host: &str, port: u16, user: &str, nla: Nla) -> ProfileDraft {
    ProfileDraft {
        icon: None,
        resolution: Default::default(),
        rdp_options: ptsr_model::rdp::Options {
            nla,
            ..Default::default()
        },
        gateway: None,
        tags: Vec::new(),
        id: None,
        name: name.into(),
        folder: "QA".into(),
        protocol: Protocol::Rdp,
        host: host.into(),
        port,
        username: user.into(),
    }
}

fn make_lane() -> (Lane, std::sync::mpsc::Receiver<Event>, watch::Sender<bool>) {
    let (halt, stop) = watch::channel(false);
    let (tx, rx) = std::sync::mpsc::sync_channel(8);
    let lane = Lane {
        id: 1,
        lang: Language::En,
        bus: Bus(tx),
        stop,
        gate: Default::default(),
        connected_at: Default::default(),
        ready: Default::default(),
    };
    (lane, rx, halt)
}

async fn wait_prompt(rx: &std::sync::mpsc::Receiver<Event>) -> String {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Ok(Event::Password { label, .. }) = rx.try_recv() {
            return label;
        }
        assert!(
            Instant::now() < deadline,
            "no password prompt was published"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[test]
fn labels_explain_consent_and_never_claim_ntlm_for_kerberos() {
    let mut p = ProfileMeta {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        tags: Vec::new(),
        id: "id".into(),
        name: "QA".into(),
        folder: "QA".into(),
        protocol: Protocol::Rdp,
        host: "desk.lab.invalid".into(),
        port: 3389,
        username: "qa@LAB.INVALID".into(),
        has_password: true,
    };
    p.rdp_options.nla = Nla::ConfirmNtlm;
    for lang in [Language::Ru, Language::En] {
        let label = login_label(&p, lang);
        let expected = lang.text(
            "Продолжая, вы разрешаете NTLM только для этого входа. Для Kerberos отмените вход и измените профиль.",
            "Continuing permits NTLM for this login only. For Kerberos, cancel and edit the profile.",
        );
        assert!(label.contains(expected));
        assert!(label.contains("NLA / NTLM"));
    }
    p.rdp_options.nla = Nla::Ntlm;
    assert_eq!(
        login_label(&p, Language::En),
        "qa@LAB.INVALID@desk.lab.invalid:3389 · NLA / NTLM"
    );
    p.rdp_options.nla = Nla::KerberosOnly { kdc_port: 1088 };
    let label = login_label(&p, Language::En);
    assert!(label.contains("Kerberos-only · KDC 127.0.0.1:1088"));
    assert!(label.contains("authorizes this KDC for this login only"));
    assert!(!label.contains("NTLM"));
    let label = login_label(&p, Language::Ru);
    assert!(label.contains("Kerberos-only · KDC 127.0.0.1:1088"));
    assert!(label.contains("только для данного входа"));
    assert!(!label.contains("NTLM"));
    p.rdp_options.nla = Nla::SystemKerberosOnly;
    for lang in [Language::En, Language::Ru] {
        let label = login_label(&p, lang);
        assert!(label.contains(SYSTEM_LABEL));
        assert!(
            label
                .to_lowercase()
                .contains(lang.text("только для данного входа", "for this login only"))
        );
        assert!(!label.contains("127.0.0.1"));
    }
}

#[test]
fn gateway_target_failures_have_distinct_language_independent_codes() {
    let (mut lane, _rx, _halt) = make_lane();
    for lang in [Language::Ru, Language::En] {
        lane.lang = lang;
        let mut seen = std::collections::BTreeSet::new();
        for (error, step) in [
            (Failure::Credssp, "RDCREDSSP"),
            (Failure::Provider, "RDPROVIDER"),
            (Failure::ProviderUnavailable, "RDAUTHORITY"),
            (Failure::ServerRefused, "RDREPLY"),
            (Failure::Timeout, "RDDEADLINE"),
            (Failure::Cancelled, "RDCANCEL"),
            (Failure::Unconfirmed, "RDMECHANISM"),
            (Failure::Activation, "RDACTIVATE"),
            (Failure::Display, "RDDISPLAY"),
            (Failure::Graphics, "RDGRAPHICS"),
            (Failure::Input, "RDINPUT"),
            (Failure::Transport, "RDTRANSPORT"),
        ] {
            assert!(seen.insert(step));
            let msg =
                |gw| target_login_error(&lane, Nla::SystemKerberosOnly, gw, error).to_string();
            let direct = msg(false);
            assert!(!direct.contains("[GW:"));
            assert!(msg(true).ends_with(&format!("[GW:{step}] {direct}")));
            assert_eq!(
                target_login_error(&lane, Nla::Ntlm, false, error).to_string(),
                failure_text(&lane, error)
            );
        }
    }
}

#[test]
fn all_failure_outcomes_are_safe_and_distinct_ru_en() {
    let (lane, _rx, _halt) = make_lane();
    let failures = [
        Failure::Credssp,
        Failure::Provider,
        Failure::ProviderUnavailable,
        Failure::ServerRefused,
        Failure::Timeout,
        Failure::Cancelled,
        Failure::Unconfirmed,
        Failure::Activation,
        Failure::Graphics,
        Failure::Input,
        Failure::Transport,
    ];
    for lang in [Language::Ru, Language::En] {
        let mut lane = lane.clone();
        lane.lang = lang;
        let mut seen = std::collections::BTreeSet::new();
        for failure in failures {
            let text = failure_text(&lane, failure);
            assert!(
                seen.insert(text.clone()),
                "duplicate outcome for {failure:?}: {text}"
            );
            assert!(!text.is_empty());
            assert!(!text.contains("synthetic"));
            assert!(!text.contains("0x"));
        }
        assert_eq!(seen.len(), failures.len());
    }
    // Russian and English texts are both present and differ.
    let mut ru = lane.clone();
    ru.lang = Language::Ru;
    let mut en = lane;
    en.lang = Language::En;
    assert_ne!(
        failure_text(&ru, Failure::ProviderUnavailable),
        failure_text(&en, Failure::ProviderUnavailable)
    );
    assert!(failure_text(&ru, Failure::ProviderUnavailable).contains("KDC"));
    assert!(failure_text(&en, Failure::ProviderUnavailable).contains("KDC"));
}

#[test]
fn pin_change_detection_is_not_implicit_consent() {
    assert!(pin_unchanged(None, None, "a"));
    assert!(pin_unchanged(Some("a"), Some("a"), "a"));
    assert!(!pin_unchanged(Some("a"), None, "a"));
    assert!(!pin_unchanged(Some("a"), Some("b"), "a"));
    assert!(!pin_unchanged(Some("a"), Some("a"), "b"));
    assert!(!pin_unchanged(None, Some("a"), "a"));
}

const TEST_PIN: &str = "synthetic-pin";

struct MemorySource {
    saved: ProfileMeta,
    reads: usize,
    checks: usize,
    prompts: usize,
}

impl CredentialSource for MemorySource {
    fn verify_login(&mut self, lane: &Lane, login: &mut Login, fp: &str) -> Result<()> {
        self.checks += 1;
        if fp != TEST_PIN
            || login.pin.as_deref() != Some(fp)
            || !self.saved.same_destination(&login.profile)
        {
            return Err(trust_changed(lane));
        }
        Ok(())
    }

    fn verify_prompt(&mut self, lane: &Lane, p: &ProfileMeta, pin: Option<&str>) -> Result<()> {
        self.prompts += 1;
        if pin != Some(TEST_PIN) || !self.saved.same_destination(p) {
            return Err(trust_changed(lane));
        }
        Ok(())
    }

    fn read_saved(&mut self, p: &ProfileMeta) -> Result<Option<SecretText>> {
        assert!(self.saved.same_destination(p));
        assert_eq!(
            self.checks,
            if p.rdp_options.nla == Nla::ConfirmNtlm {
                2
            } else {
                1
            }
        );
        self.reads += 1;
        Ok(Some(SecretText::new("stored-synthetic".into())))
    }
}

fn memory_login(mode: Nla, host: &str, user: &str) -> (Arc<Mutex<MemorySource>>, Login) {
    let profile = ProfileMeta {
        id: "synthetic-id".into(),
        protocol: Protocol::Rdp,
        host: host.into(),
        port: 3389,
        username: user.into(),
        has_password: true,
        name: "QA".into(),
        folder: "QA".into(),
        tags: Vec::new(),
        icon: None,
        gateway: None,
        resolution: Default::default(),
        rdp_options: ptsr_model::rdp::Options {
            nla: mode,
            ..Default::default()
        },
    };
    let source = MemorySource {
        saved: profile.clone(),
        reads: 0,
        checks: 0,
        prompts: 0,
    };
    let login = Login {
        pin: Some(TEST_PIN.into()),
        profile,
        disk: None,
        stops: Arc::default(),
    };
    (Arc::new(Mutex::new(source)), login)
}

#[tokio::test]
async fn explicit_ntlm_uses_stored_secret_without_prompt() {
    let (source, mut login) = memory_login(Nla::Ntlm, "desk.lab.invalid", "qa@LAB.INVALID");
    let (lane, rx, _halt) = make_lane();
    let secret = timeout(
        Duration::from_secs(2),
        credential(&lane, &source, &mut login, TEST_PIN),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(secret.expose(), "stored-synthetic");
    assert!(rx.try_recv().is_err(), "explicit NTLM needs no prompt");
    let source = source.lock().unwrap();
    assert_eq!((source.reads, source.prompts, source.checks), (1, 0, 2));
}

#[tokio::test]
async fn kerberos_always_prompts_and_ignores_stored_secret() {
    for (mode, host, user, label_part) in [
        (
            Nla::KerberosOnly { kdc_port: 1088 },
            "desk.lab.invalid",
            "qa@LAB.INVALID",
            "Kerberos-only · KDC 127.0.0.1:1088",
        ),
        (
            Nla::SystemKerberosOnly,
            "desk.lab.invalid",
            "qa@LAB.INVALID",
            SYSTEM_LABEL,
        ),
    ] {
        let (source, mut login) = memory_login(mode, host, user);
        let (lane, rx, _halt) = make_lane();
        let respond = async {
            let label = wait_prompt(&rx).await;
            assert!(label.contains(label_part), "{label}");
            answer(
                &lane.gate,
                Reply::Password(SecretText::new("typed-synthetic".into())),
            )
            .unwrap();
            label
        };
        let (result, label) = timeout(Duration::from_secs(2), async {
            tokio::join!(credential(&lane, &source, &mut login, TEST_PIN), respond)
        })
        .await
        .unwrap();
        let secret = result.expect("synthetic prompt answer");
        assert_eq!(secret.expose(), "typed-synthetic");
        assert_ne!(secret.expose(), "stored-synthetic");
        if matches!(mode, Nla::KerberosOnly { .. }) {
            assert!(!label.contains("NTLM"));
        } else {
            assert!(label.contains("this login only"));
        }
        let source = source.lock().unwrap();
        assert_eq!((source.reads, source.prompts, source.checks), (0, 1, 2));
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn d9_memory_policy_change_invalidates_pending_answer() {
    let (source, mut login) = memory_login(
        Nla::SystemKerberosOnly,
        "desk.lab.invalid",
        "qa@LAB.INVALID",
    );
    let (lane, rx, _halt) = make_lane();
    let change = async {
        let _ = wait_prompt(&rx).await;
        source.try_lock().unwrap().saved.rdp_options.nla = Nla::Ntlm;
        answer(
            &lane.gate,
            Reply::Password(SecretText::new("late-synthetic".into())),
        )
        .unwrap();
    };
    let (result, ()) = timeout(Duration::from_secs(2), async {
        tokio::join!(credential(&lane, &source, &mut login, TEST_PIN), change)
    })
    .await
    .unwrap();
    assert_eq!(
        result.unwrap_err().to_string(),
        "RDP trust changed. Reconnect."
    );
    let source = source.lock().unwrap();
    assert_eq!((source.reads, source.prompts, source.checks), (0, 1, 2));
    assert!(lane.gate.lock().unwrap().is_none());
    assert!(rx.try_recv().is_err());
}

#[cfg(windows)]
#[tokio::test]
async fn windows_protected_ntlm_reopen() {
    let home = tempfile::tempdir().unwrap();
    let mut store = Store::open(home.path()).unwrap();
    let mode = Nla::Ntlm;
    let saved = store
        .save_profile(
            draft("NTLM", "desk.lab.invalid", 3389, "qa@LAB.INVALID", mode),
            PasswordChange::New(SecretText::new("stored-synthetic".into())),
        )
        .unwrap();
    let fp = format!("SHA256:{}", "a".repeat(64));
    store.pin_rdp_leaf(&saved.host, saved.port, &fp).unwrap();
    drop(store);
    let shared = Arc::new(Mutex::new(Store::open(home.path()).unwrap()));
    let profile = shared.lock().unwrap().snapshot().profiles.remove(0);
    let mut login = Login::new(&shared.lock().unwrap(), profile, Arc::default()).unwrap();
    let (lane, rx, _halt) = make_lane();
    let secret = credential(&lane, &shared, &mut login, &fp).await.unwrap();
    assert_eq!(secret.expose(), "stored-synthetic");
    assert!(rx.try_recv().is_err(), "explicit NTLM needs no prompt");
}

#[cfg(windows)]
#[tokio::test]
async fn windows_protected_prompt_reopen() {
    for (mode, host, user, label_part) in [
        (
            Nla::SystemKerberosOnly,
            "desk.lab.invalid",
            "qa@LAB.INVALID",
            SYSTEM_LABEL,
        ),
        (
            Nla::KerberosOnly { kdc_port: 1088 },
            "desk.lab.invalid",
            "qa@LAB.INVALID",
            "Kerberos-only · KDC 127.0.0.1:1088",
        ),
    ] {
        let home = tempfile::tempdir().unwrap();
        let mut store = Store::open(home.path()).unwrap();
        let saved = store
            .save_profile(
                draft("QA", host, 3389, user, mode),
                PasswordChange::New(SecretText::new("stored-synthetic".into())),
            )
            .unwrap();
        let fp = format!("SHA256:{}", "b".repeat(64));
        store.pin_rdp_leaf(host, saved.port, &fp).unwrap();
        drop(store);
        let shared = Arc::new(Mutex::new(Store::open(home.path()).unwrap()));
        let profile = shared.lock().unwrap().snapshot().profiles.remove(0);
        let mut login = Login::new(&shared.lock().unwrap(), profile, Arc::default()).unwrap();
        let (lane, rx, _halt) = make_lane();
        let respond = async {
            let label = wait_prompt(&rx).await;
            assert!(label.contains(label_part), "{label}");
            answer(
                &lane.gate,
                Reply::Password(SecretText::new("typed-synthetic".into())),
            )
            .unwrap();
            label
        };
        let (result, label) = timeout(Duration::from_secs(2), async {
            tokio::join!(credential(&lane, &shared, &mut login, &fp), respond)
        })
        .await
        .unwrap();
        let secret = result.expect("synthetic prompt answer");
        assert_eq!(secret.expose(), "typed-synthetic");
        assert_ne!(secret.expose(), "stored-synthetic");
        if matches!(mode, Nla::KerberosOnly { .. }) {
            assert!(!label.contains("NTLM"));
        } else {
            assert!(label.contains("this login only"));
        }
    }
}

async fn saved_request(rx: &std::sync::mpsc::Receiver<Event>) -> u64 {
    loop {
        match rx.try_recv() {
            Ok(Event::ConfirmRdpNtlm {
                pane: 1,
                request,
                label,
            }) => {
                assert!(label.contains("NLA / NTLM") && label.contains("this login only"));
                assert!(!label.contains("stored-synthetic"));
                return request;
            }
            Err(std::sync::mpsc::TryRecvError::Empty) => tokio::task::yield_now().await,
            _ => panic!("expected a scoped confirmation, not a password field"),
        }
    }
}

#[tokio::test]
async fn saved_ntlm_requires_a_fresh_approval_before_each_read() {
    let (lane, rx, _halt) = make_lane();
    let mut previous = None;
    for _ in 0..2 {
        let (source, mut login) = memory_login(Nla::default(), "127.0.0.1", r"QA\operator");
        let reply = async {
            let request = saved_request(&rx).await;
            assert_ne!(previous, Some(request));
            if let Some(old) = previous {
                assert!(answer(&lane.gate, Reply::SavedRdpNtlm(old)).is_err());
            }
            assert!(
                answer(
                    &lane.gate,
                    Reply::GatewayLogin {
                        request,
                        accept: true
                    }
                )
                .is_err()
            );
            assert!(
                answer(
                    &lane.gate,
                    Reply::Password(SecretText::new("wrong route".into()))
                )
                .is_err()
            );
            assert_eq!(source.try_lock().unwrap().reads, 0);
            answer(&lane.gate, Reply::SavedRdpNtlm(request)).unwrap();
            assert!(answer(&lane.gate, Reply::SavedRdpNtlm(request)).is_err());
            request
        };
        let (secret, request) = timeout(Duration::from_secs(2), async {
            tokio::join!(credential(&lane, &source, &mut login, TEST_PIN), reply)
        })
        .await
        .unwrap();
        assert!(secret.unwrap().expose() == "stored-synthetic");
        assert_eq!(source.lock().unwrap().reads, 1);
        assert_eq!(login.profile.rdp_options.nla, Nla::ConfirmNtlm);
        assert!(rx.try_recv().is_err());
        previous = Some(request);
    }
}

#[tokio::test]
async fn cancelled_or_retargeted_saved_ntlm_never_reads_password() {
    for cancel in [true, false] {
        let (source, mut login) = memory_login(Nla::default(), "127.0.0.1", "qa");
        let (lane, rx, halt) = make_lane();
        let interrupt = async {
            let request = saved_request(&rx).await;
            if cancel {
                halt.send(true).unwrap();
            } else {
                source.try_lock().unwrap().saved.port += 1;
                answer(&lane.gate, Reply::SavedRdpNtlm(request)).unwrap();
            }
        };
        let (secret, ()) = timeout(Duration::from_secs(2), async {
            tokio::join!(credential(&lane, &source, &mut login, TEST_PIN), interrupt)
        })
        .await
        .unwrap();
        assert!(secret.is_err() && lane.gate.lock().unwrap().is_none());
        assert_eq!(source.lock().unwrap().reads, 0);
        assert!(rx.try_recv().is_err());
    }
}

#[cfg(all(windows, feature = "desktop"))]
#[tokio::test]
async fn windows_account_book_default_rdp_sign_in_after_restart() {
    use ptsr_desktop::{PtsrApp, egui};
    use ptsr_model::Command;
    // Use real protected storage. Only the verified loopback TLS boundary is simulated.
    let home = tempfile::tempdir().unwrap();
    let mut store = Store::open(home.path()).unwrap();
    let user = r"QA\operator";
    let account = store
        .create_account(
            "Test account".into(),
            user.into(),
            SecretText::new("book fixture".into()),
        )
        .unwrap();
    let profile = draft("Desktop", "127.0.0.1", 3389, user, Nla::default());
    let saved = store
        .save_profile(profile, PasswordChange::FromAccount(account.id))
        .unwrap();
    assert!(saved.has_password && saved.rdp_options.nla == Nla::ConfirmNtlm);
    let fp = format!("SHA256:{}", "c".repeat(64));
    store.pin_rdp_leaf(&saved.host, saved.port, &fp).unwrap();
    drop(store);
    let store = Store::open(home.path()).unwrap();
    let (mut lane, events, _halt) = make_lane();
    lane.lang = Language::Ru;
    let (tx, commands) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, events);
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut clock = 0.;
    let mut frame = |events| {
        clock += 0.1;
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100., 720.),
                )),
                time: Some(clock),
                events,
                ..Default::default()
            },
            |ui| app.show(ui),
        )
    };
    let mut click = |name: &str, check_prompt: bool| {
        frame(vec![]);
        let view = frame(vec![]);
        if check_prompt {
            let nodes = &view
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes;
            assert!(
                !nodes
                    .iter()
                    .any(|(_, n)| n.role() == egui::accesskit::Role::PasswordInput)
            );
            assert!(commands.try_recv().is_err());
        }
        let pos = view
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.job.text == name => {
                    Some(t.pos + t.galley.rect.center().to_vec2())
                }
                _ => None,
            })
            .expect("visible session or saved sign-in button");
        frame(vec![egui::Event::PointerMoved(pos)]);
        frame(
            [true, false]
                .map(|pressed| egui::Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: egui::Modifiers::NONE,
                })
                .into(),
        );
    };
    lane.publish(Event::Snapshot(store.snapshot()))
        .await
        .unwrap();
    click(&format!("Desktop    {user}@127.0.0.1:3389"), false);
    let Command::ConnectChecked { pane, target, .. } = commands.try_recv().unwrap() else {
        panic!("expected RDP connection")
    };
    assert!(target.same_destination(&saved) && target.has_password);
    lane.id = pane;
    let mut login = Login::new(&store, target, Arc::default()).unwrap();
    let store = Mutex::new(store);
    lane.publish(lane.state(Stage::Authenticating, String::new()))
        .await
        .unwrap();
    let approve = async {
        click("Войти с сохранённым паролем", true);
        let Command::UseSavedRdpPassword { pane, request } = commands.try_recv().unwrap() else {
            panic!("expected approval without a password")
        };
        assert_eq!(pane, lane.id);
        answer(&lane.gate, Reply::SavedRdpNtlm(request)).unwrap();
    };
    let (secret, ()) = timeout(Duration::from_secs(3), async {
        tokio::join!(biased; credential(&lane,&store,&mut login,&fp), approve)
    })
    .await
    .unwrap();
    assert!(secret.unwrap().expose() == "book fixture");
    assert!(commands.try_recv().is_err());
}

#[tokio::test]
async fn trust_refusal_returns_before_pin_password_or_provider_call() {
    let home = tempfile::tempdir().unwrap();
    let mut store = Store::open(home.path()).unwrap();
    let saved = store
        .save_profile(
            draft("QA", "ntlm.lab.invalid", 3389, "qa", Nla::ConfirmNtlm),
            PasswordChange::Clear,
        )
        .unwrap();
    drop(store);
    let shared = Arc::new(Mutex::new(Store::open(home.path()).unwrap()));
    let profile = shared.lock().unwrap().snapshot().profiles.remove(0);
    let mut login = Login::new(&shared.lock().unwrap(), profile, Arc::default()).unwrap();
    let fp = format!("SHA256:{}", "f".repeat(64));
    let (lane, rx, _halt) = make_lane();
    let trust = async {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            if let Ok(Event::Trust {
                fingerprint, pane, ..
            }) = rx.try_recv()
            {
                assert_eq!(fingerprint, fp);
                assert_eq!(pane, lane.id);
                answer(
                    &lane.gate,
                    Reply::Trust {
                        fingerprint: fp.clone(),
                        accept: false,
                    },
                )
                .unwrap();
                break;
            }
            assert!(Instant::now() < deadline, "no trust prompt");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    };
    let (result, _) = timeout(Duration::from_secs(2), async {
        tokio::join!(
            ask_trust(&lane, &shared, &mut login, &fp, false, None),
            trust
        )
    })
    .await
    .unwrap();
    let error = result.expect_err("trust refusal must stop the login");
    assert!(error.to_string().contains("not trusted"), "{error}");
    assert!(login.pin.is_none());
    assert!(
        shared
            .lock()
            .unwrap()
            .rdp_pin(&saved.host, saved.port)
            .unwrap()
            .is_none()
    );
    assert!(
        rx.try_recv().is_err(),
        "no password/provider event after refusal"
    );
}

#[tokio::test]
async fn cancelling_a_password_prompt_returns_no_secret() {
    let home = tempfile::tempdir().unwrap();
    let mut store = Store::open(home.path()).unwrap();
    let saved = store
        .save_profile(
            draft("QA", "ntlm.lab.invalid", 3389, "qa", Nla::ConfirmNtlm),
            PasswordChange::Clear,
        )
        .unwrap();
    let fp = format!("SHA256:{}", "c".repeat(64));
    store.pin_rdp_leaf(&saved.host, saved.port, &fp).unwrap();
    drop(store);
    let shared = Arc::new(Mutex::new(Store::open(home.path()).unwrap()));
    let profile = shared.lock().unwrap().snapshot().profiles.remove(0);
    let mut login = Login::new(&shared.lock().unwrap(), profile, Arc::default()).unwrap();
    let (lane, rx, halt) = make_lane();
    let cancel = async {
        let _ = wait_prompt(&rx).await;
        halt.send(true).unwrap();
    };
    let (result, _) = timeout(Duration::from_secs(2), async {
        tokio::join!(credential(&lane, &shared, &mut login, &fp), cancel)
    })
    .await
    .unwrap();
    assert!(
        result.is_err(),
        "a cancelled prompt must not yield a password"
    );
    assert!(lane.gate.lock().unwrap().is_none());
}

#[tokio::test]
async fn revoking_trust_during_a_prompt_voids_its_answer() {
    let home = tempfile::tempdir().unwrap();
    let mut store = Store::open(home.path()).unwrap();
    let saved = store
        .save_profile(
            draft("QA", "ntlm.lab.invalid", 3389, "qa", Nla::ConfirmNtlm),
            PasswordChange::Clear,
        )
        .unwrap();
    let fp = format!("SHA256:{}", "d".repeat(64));
    store.pin_rdp_leaf(&saved.host, saved.port, &fp).unwrap();
    drop(store);
    let shared = Arc::new(Mutex::new(Store::open(home.path()).unwrap()));
    let profile = shared.lock().unwrap().snapshot().profiles.remove(0);
    let mut login = Login::new(&shared.lock().unwrap(), profile, Arc::default()).unwrap();
    let (lane, rx, _halt) = make_lane();
    let revoke = async {
        let _ = wait_prompt(&rx).await;
        shared
            .lock()
            .unwrap()
            .forget_rdp_pin(&saved.host, saved.port, &fp)
            .unwrap();
        answer(
            &lane.gate,
            Reply::Password(SecretText::new("late-synthetic".into())),
        )
        .unwrap();
    };
    let (result, _) = timeout(Duration::from_secs(2), async {
        tokio::join!(credential(&lane, &shared, &mut login, &fp), revoke)
    })
    .await
    .unwrap();
    let error = result.expect_err("revoked trust voided the login");
    assert_eq!(error.to_string(), "RDP trust changed. Reconnect.");
}

#[tokio::test]
async fn queued_prompt_is_not_published_after_policy_or_pin_change() {
    let home = tempfile::tempdir().unwrap();
    let mut store = Store::open(home.path()).unwrap();
    let saved = store
        .save_profile(
            draft("QA", "ntlm.lab.invalid", 3389, "qa", Nla::ConfirmNtlm),
            PasswordChange::Clear,
        )
        .unwrap();
    let fp = format!("SHA256:{}", "e".repeat(64));
    store.pin_rdp_leaf(&saved.host, saved.port, &fp).unwrap();
    drop(store);
    let shared = Arc::new(Mutex::new(Store::open(home.path()).unwrap()));
    let profile = shared.lock().unwrap().snapshot().profiles.remove(0);
    let mut login = Login::new(&shared.lock().unwrap(), profile, Arc::default()).unwrap();
    let (halt, stop) = watch::channel(false);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let lane = Lane {
        id: 1,
        lang: Language::En,
        bus: Bus(tx),
        stop,
        gate: Default::default(),
        connected_at: Default::default(),
        ready: Default::default(),
    };
    lane.publish(lane.state(Stage::Authenticating, String::new()))
        .await
        .unwrap();
    let interrupt = async {
        while lane.gate.lock().unwrap().is_none() {
            tokio::task::yield_now().await;
        }
        assert!(answer(&lane.gate, Reply::Password(SecretText::new("early".into()))).is_err());
        shared
            .lock()
            .unwrap()
            .forget_rdp_pin(&saved.host, saved.port, &fp)
            .unwrap();
        assert!(matches!(rx.try_recv(), Ok(Event::State { .. })));
    };
    let (result, _) = timeout(Duration::from_secs(2), async {
        tokio::join!(credential(&lane, &shared, &mut login, &fp), interrupt)
    })
    .await
    .unwrap();
    assert!(result.is_err());
    assert!(lane.gate.lock().unwrap().is_none());
    assert!(
        rx.try_recv().is_err(),
        "the obsolete prompt was never published"
    );
    halt.send(false).ok();
}

#[test]
fn d9_invalid_kerberos_profile_is_refused_before_any_socket() {
    let (mut lane, events, _halt) = make_lane();
    let strict = Nla::KerberosOnly { kdc_port: 1088 };
    let host = "desk.lab.invalid";
    let mut opened = 0;
    for lang in [Language::En, Language::Ru] {
        lane.lang = lang;
        let invalid = nla_transport(&lane, strict, host, "qa", || opened += 1).unwrap_err();
        assert!(
            invalid
                .to_string()
                .contains(lang.text("Kerberos: нужны", "Kerberos requires"))
        );
        let missing =
            nla_transport(&lane, strict, host, "qa@LAB.INVALID", || opened += 1).unwrap_err();
        assert!(
            missing
                .to_string()
                .contains(lang.text("нет системного провайдера", "no system Kerberos provider"))
        );
        assert!(missing.to_string().contains("NTLM"));
    }
    assert_eq!(opened, 0);
    assert!(events.try_recv().is_err());
    for mode in [Nla::ConfirmNtlm, Nla::Ntlm] {
        nla_transport(&lane, mode, host, "qa", || opened += 1).unwrap();
    }
    assert_eq!(opened, 2);
}

#[tokio::test]
async fn d9_strict_system_choice_reaches_only_confirmed_screen() {
    let (lane, events, _stop) = make_lane();
    let mode = Nla::SystemKerberosOnly;
    let mut opens = 0;
    let result = nla_transport(&lane, mode, "desk.lab.invalid", "qa@LAB.INVALID", || {
        opens += 1
    });
    assert_eq!(result.is_ok(), cfg!(any(windows, target_os = "linux")));
    assert_eq!(opens, usize::from(cfg!(any(windows, target_os = "linux"))));
    if result.is_err() {
        assert!(events.try_recv().is_err());
        return;
    }
    let wrong = NlaAttempt::trusted(&lane, mode, Ok(())).unwrap();
    assert!(wrong.publish(ptsr_rdp::Protocol::Ntlm).await.is_err());
    assert!(events.try_recv().is_err());
    let current = NlaAttempt::trusted(&lane, mode, Ok(())).unwrap();
    let (_, owner) = current.publish(ptsr_rdp::Protocol::Kerberos).await.unwrap();
    assert!(matches!(
        events.try_recv(),
        Ok(Event::State {
            pane: 1,
            stage: Stage::Connected,
            ..
        })
    ));
    let Event::RdpScreen { pane: 1, screen } = events.try_recv().unwrap() else {
        panic!("missing confirmed screen");
    };
    assert_eq!(screen.nla_package(), Some(NlaPackage::Kerberos));
    drop(owner);
    assert_eq!(screen.nla_package(), None);
}

#[tokio::test]
async fn d9_refusal_cancel_reopen_late_success_and_publish_current_only() {
    use ptsr_rdp::Protocol::{Kerberos, Ntlm};
    let (a, events, cancel_a) = make_lane();
    let (mut b, _, _cancel_b) = make_lane();
    b.bus = a.bus.clone();
    let mode = Nla::KerberosOnly { kdc_port: 1088 };
    let mut opened = 0;
    let mut provider = || {
        opened += 1;
        tokio::sync::oneshot::channel::<ptsr_rdp::Protocol>()
    };
    let denied = NlaAttempt::trusted(&a, mode, Err(anyhow!("trust refused")))
        .and_then(|attempt| attempt.open(&mut provider));
    assert!(denied.is_err());
    let first = NlaAttempt::trusted(&a, mode, Ok(())).unwrap();
    let (finish_a, result_a) = first.open(&mut provider).unwrap();
    cancel_a.send(true).unwrap();
    let second = NlaAttempt::trusted(&b, mode, Ok(())).unwrap();
    let (finish_b, result_b) = second.open(provider).unwrap();
    assert_eq!(opened, 2);
    finish_a.send(Kerberos).unwrap();
    assert!(first.publish(result_a.await.unwrap()).await.is_err());
    assert!(events.try_recv().is_err());
    assert!(!a.ready.load(std::sync::atomic::Ordering::Acquire));
    finish_b.send(Kerberos).unwrap();
    let (_, owner) = second.publish(result_b.await.unwrap()).await.unwrap();
    assert!(matches!(
        events.try_recv(),
        Ok(Event::State {
            pane: 1,
            stage: Stage::Connected,
            ..
        })
    ));
    let Event::RdpScreen { pane: 1, screen } = events.try_recv().unwrap() else {
        panic!("missing current screen");
    };
    assert_eq!(screen.nla_package(), Some(NlaPackage::Kerberos));
    drop(owner);
    assert_eq!(screen.nla_package(), None);
    let wrong = NlaAttempt::trusted(&b, mode, Ok(())).unwrap();
    assert!(wrong.publish(Ntlm).await.is_err());
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn activation_event_keeps_confirmed_mechanism_alive_only_for_the_session() {
    let (_halt, stop) = watch::channel(false);
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let lane = Lane {
        id: 7,
        lang: Language::En,
        bus: Bus(tx),
        stop,
        gate: Default::default(),
        connected_at: Default::default(),
        ready: Default::default(),
    };
    let mut previous = Screen::default();
    for (input, expected) in [
        (ptsr_rdp::Protocol::Kerberos, NlaPackage::Kerberos),
        (ptsr_rdp::Protocol::Ntlm, NlaPackage::Ntlm),
    ] {
        let (screen, owner) = publish_activation(&lane, input).await.unwrap();
        assert!(matches!(
            rx.try_recv().unwrap(),
            Event::State {
                pane: 7,
                stage: Stage::Connected,
                ..
            }
        ));
        let Event::RdpScreen {
            pane: 7,
            screen: ui,
        } = rx.try_recv().unwrap()
        else {
            panic!("expected a screen");
        };
        assert_eq!(previous.nla_package(), None);
        assert_eq!(ui.nla_package(), Some(expected));
        drop(owner);
        assert_eq!(screen.nla_package(), None);
        assert_eq!(ui.nla_package(), None);
        previous = ui;
    }
}

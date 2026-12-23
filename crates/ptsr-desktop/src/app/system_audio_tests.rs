use super::tests::{click_text, frame, frame_at, has_text, label, open_menu};
use super::*;
use ptsr_model::{
    command_queue::{self, Delivery},
    rdp::audio::{Control, Permit, State},
};

// The in-memory receiver stands in for a host with an audio adapter.
fn fixture() -> (PtsrApp, Sender<Event>, Receiver<Command>) {
    let (mut app, events, commands) = super::tests::fixture();
    app.configure_audio(true, false);
    (app, events, commands)
}

fn select_audio_target(app: &mut PtsrApp, ctx: &egui::Context, lang: Language) {
    frame(app, ctx, 0.0, vec![]);
    app.ws.snapshot.settings.language = lang;
    let profile = &mut app.ws.snapshot.profiles[0];
    profile.protocol = Protocol::Rdp;
    profile.port = Protocol::Rdp.default_port();
    let id = profile.id.clone();
    app.ws.pick(&id);
}

fn show_audio(
    app: &mut PtsrApp,
    ctx: &egui::Context,
    lang: Language,
    time: f64,
) -> egui::FullOutput {
    open_menu(app, ctx, time, "PTSR  ▾");
    click_text(
        app,
        ctx,
        time + 0.3,
        lang.text("RDP: системный звук", "RDP: system audio"),
    );
    frame(app, ctx, time + 0.4, vec![]);
    frame(app, ctx, time + 0.5, vec![])
}

#[test]
fn d3_cancel_pending_discovery_never_creates_consent() {
    use std::time::{Duration, Instant};
    for lang in [Language::Ru, Language::En] {
        let (mut app, _events, commands) = fixture();
        let ctx = egui::Context::default();
        select_audio_target(&mut app, &ctx, lang);
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        app.configure_audio_discovery(Box::new(move || {
            rx.recv_timeout(Duration::from_secs(3)).unwrap();
            Default::default()
        }));
        let shown = show_audio(&mut app, &ctx, lang, 0.2);
        assert!(has_text(
            &shown,
            lang.text("Поиск аудиоустройств…", "Looking for audio devices…")
        ));
        click_text(&mut app, &ctx, 1.0, lang.text("Отмена", "Cancel"));
        tx.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !matches!(app.audio_scan, Some(AudioScan::Complete)) {
            assert!(Instant::now() < deadline);
            app.poll_audio_devices(&ctx);
            std::thread::yield_now();
        }
        assert!(app.dialog.is_none());
        let shown = show_audio(&mut app, &ctx, lang, 1.5);
        assert!(has_text(
            &shown,
            lang.text(
                "Нет доступных совместимых аудиоустройств.",
                "No compatible audio devices available."
            )
        ));
        assert!(!has_text(
            &shown,
            lang.text("Разрешить на один вход", "Allow for this login")
        ));
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn d3_missing_direction_and_replacement_cancel_pending_choice() {
    use ptsr_model::rdp::audio::{Device, DeviceList};
    for lang in [Language::Ru, Language::En] {
        let (mut app, _events, commands) = fixture();
        let ctx = egui::Context::default();
        select_audio_target(&mut app, &ctx, lang);
        app.configure_audio_devices(DeviceList {
            playback: vec![Device::new("Speaker")],
            capture: vec![],
        });
        let shown = show_audio(&mut app, &ctx, lang, 0.2);
        assert!(has_text(
            &shown,
            lang.text("Нет устройства ввода", "No input device")
        ));
        assert!(!has_text(
            &shown,
            lang.text(
                "Разрешить серверу записывать микрофон",
                "Allow the server to record the microphone",
            )
        ));
        click_text(
            &mut app,
            &ctx,
            1.0,
            lang.text("Воспроизводить звук сервера", "Play server audio"),
        );
        app.configure_audio_devices(DeviceList {
            playback: vec![],
            capture: vec![Device::new("Mic")],
        });
        assert!(app.dialog.is_none());
        let shown = show_audio(&mut app, &ctx, lang, 1.5);
        assert!(has_text(
            &shown,
            lang.text("Нет устройства вывода", "No output device")
        ));
        click_text(
            &mut app,
            &ctx,
            2.4,
            lang.text("Разрешить на один вход", "Allow for this login"),
        );
        assert!(commands.try_recv().is_err());
        assert!(app.ws.tabs.is_empty());
    }
}

#[test]
fn audio_preflight_missing_adapter_precedes_consent() {
    for lang in [Language::Ru, Language::En] {
        let (mut app, _events, commands) = super::tests::fixture();
        let ctx = egui::Context::default();
        select_audio_target(&mut app, &ctx, lang);
        let shown = show_audio(&mut app, &ctx, lang, 0.2);
        for text in [
            lang.text("Воспроизводить звук сервера", "Play server audio"),
            lang.text(
                "Разрешить серверу записывать микрофон",
                "Allow the server to record the microphone",
            ),
            lang.text("Разрешить на один вход", "Allow for this login"),
        ] {
            assert!(!has_text(&shown, text), "unexpected consent: {text}");
        }
        assert!(has_text(
            &shown,
            lang.text(
                "В этой сборке нет адаптера системного звука.",
                "This build has no system audio adapter.",
            )
        ));
        click_text(&mut app, &ctx, 1.0, lang.text("Отмена", "Cancel"));
        assert!(app.dialog.is_none() && app.ws.tabs.is_empty());
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn audio_requires_explicit_opt_in_and_microphone_starts_off() {
    for lang in [Language::Ru, Language::En] {
        let (mut app, _events, commands) = fixture();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        select_audio_target(&mut app, &ctx, lang);
        let play = lang.text("Воспроизводить звук сервера", "Play server audio");
        let mic = lang.text(
            "Разрешить серверу записывать микрофон",
            "Allow the server to record the microphone",
        );
        let allow = lang.text("Разрешить на один вход", "Allow for this login");
        frame(&mut app, &ctx, 0.2, vec![]);
        frame(&mut app, &ctx, 0.3, vec![]);
        show_audio(&mut app, &ctx, lang, 0.5);
        assert!(has_text(&frame(&mut app, &ctx, 1.1, vec![]), mic));
        // Both boxes default to unchecked: no permission with the default dialog.
        click_text(&mut app, &ctx, 1.4, allow);
        assert!(app.dialog.is_some() && commands.try_recv().is_err());
        // Playback alone does not grant capture.
        click_text(&mut app, &ctx, 1.7, play);
        click_text(&mut app, &ctx, 2.0, allow);
        let Command::ConnectAudioOnce {
            pane,
            playback: Some(output),
            capture: None,
            ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected playback-only grant");
        };
        assert!(output.allowed());
        assert_eq!(app.ws.tabs.len(), 1);
        assert!(app.dialog.is_none());
        // The direction the user left off is named, not silently omitted.
        let shown = frame(&mut app, &ctx, 2.2, vec![]);
        let off = lang.text("выключено", "off");
        assert!(has_text(
            &shown,
            &format!("{}: {off}", lang.text("Микрофон", "Microphone"))
        ));
        assert!(has_text(
            &shown,
            &format!(
                "{}: {}",
                lang.text("Воспроизведение", "Playback"),
                lang.text("ожидание", "waiting")
            )
        ));
        assert!(!has_text(
            &shown,
            lang.text("Остановить микрофон", "Stop microphone")
        ));

        // A second dialog starts unchecked again; microphone alone is allowed.
        app.ws.set_active(Some(pane));
        show_audio(&mut app, &ctx, lang, 2.4);
        click_text(&mut app, &ctx, 3.1, mic);
        click_text(&mut app, &ctx, 3.4, allow);
        let Command::ConnectAudioOnce {
            pane: other,
            playback: None,
            capture: Some(input),
            ..
        } = commands.try_recv().unwrap()
        else {
            panic!("expected microphone-only grant");
        };
        assert_ne!(pane, other);
        assert!(input.allowed() && output.allowed());
        assert!(commands.try_recv().is_err());
    }
}

fn open_duplex(
    ws: &mut Workspace,
    queue: &command_queue::CommandReceiver,
    profile: &ProfileMeta,
    playback: bool,
    capture: bool,
) -> (PaneId, [Option<Permit>; 2]) {
    let before = ws.tabs.len();
    ws.confirm_rdp_once(
        profile.clone(),
        crate::state::RdpOnce::Audio {
            playback,
            capture,
            devices: [None, None],
        },
    );
    assert_eq!(ws.tabs.len(), before + 1);
    let want = [playback, capture];
    let Delivery::Command(Command::ConnectAudioOnce {
        pane,
        playback,
        capture,
        ..
    }) = queue.recv()
    else {
        panic!("expected audio open");
    };
    assert_eq!([playback.is_some(), capture.is_some()], want);
    (pane, [playback, capture])
}

fn desktop(ws: &Workspace, pane: PaneId) -> &crate::rdp_view::Desktop {
    let crate::state::Content::Desktop(view) = &ws.tab(pane).unwrap().content else {
        panic!("expected RDP pane");
    };
    view
}

fn connect(ws: &mut Workspace, pane: PaneId) {
    ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
}

fn state_of(app: &PtsrApp, pane: PaneId, capture: bool) -> State {
    let view = desktop(&app.ws, pane);
    let control: &Control = if capture {
        view.input_audio.as_ref().unwrap()
    } else {
        view.output_audio.as_ref().unwrap()
    };
    control.state()
}

#[test]
fn duplex_stop_buttons_stay_on_their_pane_and_direction() {
    for lang in [Language::Ru, Language::En] {
        let (mut app, _events, commands) = fixture();
        app.ws.poll();
        let ctx = egui::Context::default();
        select_audio_target(&mut app, &ctx, lang);
        let profile = app.ws.snapshot.profiles[0].clone();
        // Use a bounded channel so both returns are checked through the same path.
        let (tx, queue) = command_queue::channel(2);
        let (_events, rx) = std::sync::mpsc::channel();
        app.ws = Workspace::new(tx, rx);
        app.ws.snapshot.profiles.push(profile.clone());
        app.ws.pick(&profile.id);
        let (a, permits_a) = open_duplex(&mut app.ws, &queue, &profile, true, true);
        let (b, permits_b) = open_duplex(&mut app.ws, &queue, &profile, true, true);
        app.ws.snapshot.settings.language = lang;
        assert_ne!(a, b);
        connect(&mut app.ws, a);
        connect(&mut app.ws, b);
        let _ = commands;
        let stop_mic = lang.text("Остановить микрофон", "Stop microphone");
        let stop_play = lang.text("Остановить воспроизведение", "Stop playback");
        let mut time = 0.0;
        let mut draw = |app: &mut PtsrApp, pane, events| {
            app.ws.set_active(Some(pane));
            time += 0.05;
            frame_at(app, &ctx, time, events, Vec2::new(1920.0, 960.0))
        };
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        // Pressing in A and releasing in B must not stop B's microphone: each
        // pane and direction owns a distinct widget id.
        let pos_b = label(&draw(&mut app, b, vec![]), stop_mic);
        let pos_a = label(&draw(&mut app, a, vec![]), stop_mic);
        assert_eq!(pos_a, pos_b);
        draw(
            &mut app,
            a,
            vec![egui::Event::PointerMoved(pos_a), button(pos_a, true)],
        );
        draw(&mut app, b, vec![]);
        draw(&mut app, b, vec![button(pos_b, false)]);
        assert_eq!(state_of(&app, a, true), State::Waiting);
        assert_eq!(state_of(&app, b, true), State::Waiting);
        // A normal click stops only this pane's capture.
        draw(&mut app, b, vec![]);
        draw(&mut app, b, vec![button(pos_b, true)]);
        draw(&mut app, b, vec![button(pos_b, false)]);
        assert_eq!(state_of(&app, b, true), State::Stopped);
        assert_eq!(state_of(&app, b, false), State::Waiting);
        assert_eq!(state_of(&app, a, true), State::Waiting);
        let shown = draw(&mut app, b, vec![]);
        assert!(has_text(
            &shown,
            lang.text("Микрофон: остановлено", "Microphone: stopped")
        ));
        assert!(!has_text(&shown, stop_mic));
        // Playback in B is still independent and remains available to stop.
        let pos_play = label(&shown, stop_play);
        draw(
            &mut app,
            b,
            vec![egui::Event::PointerMoved(pos_play), button(pos_play, true)],
        );
        draw(&mut app, b, vec![button(pos_play, false)]);
        assert_eq!(state_of(&app, b, false), State::Stopped);
        assert_eq!(state_of(&app, a, true), State::Waiting);
        assert!(permits_a.iter().all(Option::is_some));
        assert!(permits_b.iter().all(Option::is_some));
    }
}

#[test]
fn audio_states_report_device_failure_format_and_stopping() {
    let (mut app, _events, commands) = fixture();
    app.ws.poll();
    app.ws.snapshot.settings.language = Language::En;
    let ctx = egui::Context::default();
    select_audio_target(&mut app, &ctx, Language::En);
    let profile = app.ws.snapshot.profiles[0].clone();
    let (tx, queue) = command_queue::channel(4);
    let (_events, rx) = std::sync::mpsc::channel();
    app.ws = Workspace::new(tx, rx);
    app.ws.snapshot.settings.language = Language::En;
    app.ws.snapshot.profiles.push(profile.clone());
    app.ws.pick(&profile.id);
    let (pane, [play, record]) = open_duplex(&mut app.ws, &queue, &profile, true, true);
    let (play, record) = (play.unwrap(), record.unwrap());
    connect(&mut app.ws, pane);
    app.ws.set_active(Some(pane));
    let mut time = 0.0;
    let mut draw = |app: &mut PtsrApp, events| {
        time += 0.05;
        frame_at(app, &ctx, time, events, Vec2::new(1920.0, 960.0))
    };
    let shown = draw(&mut app, vec![]);
    assert!(has_text(&shown, "Microphone: waiting"));
    assert!(has_text(&shown, "Playback: waiting"));
    play.fail();
    let shown = draw(&mut app, vec![]);
    assert!(has_text(&shown, "Playback: device unavailable"));
    assert!(!has_text(&shown, "Stop playback"));
    record.unsupported_format();
    let shown = draw(&mut app, vec![]);
    assert!(has_text(&shown, "Microphone: unsupported audio format"));
    assert!(!has_text(&shown, "Stop microphone"));
    assert_eq!(state_of(&app, pane, false), State::Failed);
    assert_eq!(state_of(&app, pane, true), State::UnsupportedFormat);

    // A new one-way login reports Stopping while a delivery is in flight.
    let (one, [Some(one_play), None]) = open_duplex(&mut app.ws, &queue, &profile, true, false)
    else {
        panic!("expected one-way playback");
    };
    connect(&mut app.ws, one);
    let activity = one_play.begin().unwrap();
    let shown = draw(&mut app, vec![]);
    let stop = label(&shown, "Stop playback");
    draw(&mut app, vec![egui::Event::PointerMoved(stop)]);
    draw(&mut app, vec![button(stop, true)]);
    draw(&mut app, vec![button(stop, false)]);
    assert_eq!(state_of(&app, one, false), State::Stopping);
    let shown = draw(&mut app, vec![]);
    assert!(has_text(&shown, "Playback: stopping…"));
    assert!(!has_text(&shown, "Stop playback"));
    drop(activity);
    let shown = draw(&mut app, vec![]);
    assert!(has_text(&shown, "Playback: stopped"));
    let _ = (play, record, commands);
}

fn button(pos: egui::Pos2, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    }
}

#[test]
fn reconnect_and_closed_events_drop_audio_controls() {
    let (mut app, _events, _commands) = fixture();
    app.ws.poll();
    app.ws.snapshot.settings.language = Language::En;
    let ctx = egui::Context::default();
    select_audio_target(&mut app, &ctx, Language::En);
    let profile = app.ws.snapshot.profiles[0].clone();
    let (tx, queue) = command_queue::channel(2);
    let (_events, rx) = std::sync::mpsc::channel();
    app.ws = Workspace::new(tx, rx);
    app.ws.snapshot.settings.language = Language::En;
    app.ws.snapshot.profiles.push(profile.clone());
    app.ws.pick(&profile.id);
    let (pane, [Some(play), Some(record)]) = open_duplex(&mut app.ws, &queue, &profile, true, true)
    else {
        panic!("expected duplex");
    };
    connect(&mut app.ws, pane);
    let draw =
        |app: &mut PtsrApp, time| frame_at(app, &ctx, time, vec![], Vec2::new(1920.0, 960.0));
    assert!(has_text(&draw(&mut app, 0.1), "Stop microphone"));
    // A new connection on the same pane starts without the previous grant.
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connecting,
        message: String::new(),
    });
    assert!(!play.allowed() && !record.allowed());
    let view = desktop(&app.ws, pane);
    assert!(view.output_audio.is_none() && view.input_audio.is_none());
    connect(&mut app.ws, pane);
    let shown = draw(&mut app, 0.2);
    assert!(!has_text(&shown, "Microphone:"));
    assert!(!has_text(&shown, "Stop playback"));
    // Closing or failing the session drops the controls before any retry.
    let (other, [Some(play_b), Some(record_b)]) =
        open_duplex(&mut app.ws, &queue, &profile, true, true)
    else {
        panic!("expected second duplex");
    };
    connect(&mut app.ws, other);
    app.ws.event(Event::State {
        pane: other,
        stage: Stage::Failed,
        message: String::new(),
    });
    assert!(!play_b.allowed() && !record_b.allowed());
    let view = desktop(&app.ws, other);
    assert!(view.output_audio.is_none() && view.input_audio.is_none());
    let _ = (play, record);
}

#[test]
fn close_and_cancel_revoke_before_command_and_keep_neighbor() {
    let (mut app, _events, _commands) = fixture();
    app.ws.poll();
    app.ws.snapshot.settings.language = Language::En;
    let ctx = egui::Context::default();
    select_audio_target(&mut app, &ctx, Language::En);
    let profile = app.ws.snapshot.profiles[0].clone();
    let (tx, queue) = command_queue::channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    app.ws = Workspace::new(tx, rx);
    app.ws.snapshot.profiles.push(profile.clone());
    app.ws.pick(&profile.id);
    let (pane, [Some(play), Some(record)]) = open_duplex(&mut app.ws, &queue, &profile, true, true)
    else {
        panic!("expected duplex");
    };
    let (other, [Some(play_b), Some(record_b)]) =
        open_duplex(&mut app.ws, &queue, &profile, true, true)
    else {
        panic!("expected second duplex");
    };
    connect(&mut app.ws, other);
    // Hold an activity so Stopping is observable before the permit is released.
    let held = [play.begin().unwrap(), record.begin().unwrap()];
    assert_eq!(state_of(&app, pane, false), State::Waiting);
    let play = std::sync::Arc::new(play);
    let record = std::sync::Arc::new(record);
    let output = play.clone();
    let input = record.clone();
    let (tx_obs, observed) = std::sync::mpsc::channel();
    app.ws.before_audio_cancel_send = Some(Box::new(move || {
        tx_obs.send([output.allowed(), input.allowed()]).unwrap();
    }));
    app.ws.close(pane);
    assert!(app.ws.tab(pane).is_none());
    assert_eq!(observed.try_recv().unwrap(), [false, false]);
    assert!(matches!(
        queue.recv(),
        Delivery::Close { pane: id, input_rejected: false } if id == pane
    ));
    assert_eq!(state_of(&app, other, false), State::Waiting);
    assert!(play_b.allowed() && record_b.allowed());
    drop(held);
    assert_eq!(state_of(&app, other, false), State::Waiting);
    // Trust cancellation revokes the grant before AnswerTrust is queued.
    let (pane2, [Some(play2), Some(record2)]) =
        open_duplex(&mut app.ws, &queue, &profile, true, true)
    else {
        panic!("expected third duplex");
    };
    app.ws.event(Event::State {
        pane: pane2,
        stage: Stage::Authenticating,
        message: String::new(),
    });
    let output = std::sync::Arc::new(play2);
    let probe = output.clone();
    let (tx_obs, observed) = std::sync::mpsc::channel();
    app.ws.before_audio_cancel_send = Some(Box::new(move || {
        tx_obs.send(probe.allowed()).unwrap();
    }));
    assert!(app.ws.send(Command::AnswerTrust {
        pane: pane2,
        fingerprint: "audio-fixture".into(),
        accept: false,
    }));
    assert!(!observed.try_recv().unwrap());
    assert!(!output.allowed() && !record2.allowed());
    assert!(matches!(
        queue.recv(),
        Delivery::Command(Command::AnswerTrust { accept: false, .. })
    ));
    queue.retire(pane2);
    let _ = (play, record);
}

#[test]
fn simulated_adapter_is_named_in_consent_and_cancel_b_leaves_a_duplex() {
    for lang in [Language::Ru, Language::En] {
        let (mut app, _events, commands) = fixture();
        app.configure_audio(true, true);
        app.ws.poll();
        let ctx = egui::Context::default();
        select_audio_target(&mut app, &ctx, lang);
        let shown = show_audio(&mut app, &ctx, lang, 0.2);
        assert!(has_text(
            &shown,
            lang.text(
                "В этой сборке подключён локальный имитатор без звуковых устройств: фактическое воспроизведение и микрофон не используются.",
                "This build uses a local simulator without audio devices: there is no actual playback or microphone.",
            )
        ));
        assert!(has_text(
            &shown,
            lang.text("Воспроизводить звук сервера", "Play server audio")
        ));
        assert!(commands.try_recv().is_err());

        // Two panes of the same profile; cancelling B's trust leaves A's duplex intact.
        let profile = app.ws.snapshot.profiles[0].clone();
        let (tx, queue) = command_queue::channel(4);
        let (_events, rx) = std::sync::mpsc::channel();
        app.ws = Workspace::new(tx, rx);
        app.ws.snapshot.settings.language = lang;
        app.ws.snapshot.profiles.push(profile.clone());
        app.ws.pick(&profile.id);
        let (a, [Some(a_play), Some(a_mic)]) =
            open_duplex(&mut app.ws, &queue, &profile, true, true)
        else {
            panic!("expected A duplex");
        };
        let (b, [Some(b_play), Some(b_mic)]) =
            open_duplex(&mut app.ws, &queue, &profile, true, true)
        else {
            panic!("expected B duplex");
        };
        assert_ne!(a, b);
        connect(&mut app.ws, a);
        app.ws.event(Event::State {
            pane: b,
            stage: Stage::Authenticating,
            message: String::new(),
        });
        assert!(app.ws.send(Command::AnswerTrust {
            pane: b,
            fingerprint: "audio-fixture".into(),
            accept: false,
        }));
        assert_eq!(state_of(&app, b, false), State::Stopped);
        assert_eq!(state_of(&app, b, true), State::Stopped);
        assert!(!b_play.allowed() && !b_mic.allowed());
        assert_eq!(state_of(&app, a, false), State::Waiting);
        assert_eq!(state_of(&app, a, true), State::Waiting);
        assert!(a_play.allowed() && a_mic.allowed());
        assert!(matches!(
            queue.recv(),
            Delivery::Command(Command::AnswerTrust { accept: false, pane, .. }) if pane == b
        ));
        queue.retire(b);
        let shown = frame_at(&mut app, &ctx, 4.0, vec![], Vec2::new(1920.0, 960.0));
        assert!(has_text(
            &shown,
            &format!(
                "{}: {}",
                lang.text("Микрофон", "Microphone"),
                lang.text("остановлено", "stopped")
            )
        ));
    }
}

#[test]
fn retry_after_close_starts_without_audio_and_drop_revokes() {
    let (mut app, _events, _commands) = fixture();
    app.ws.poll();
    app.ws.snapshot.settings.language = Language::En;
    let ctx = egui::Context::default();
    select_audio_target(&mut app, &ctx, Language::En);
    let profile = app.ws.snapshot.profiles[0].clone();
    let (tx, queue) = command_queue::channel(2);
    let (_events, rx) = std::sync::mpsc::channel();
    app.ws = Workspace::new(tx, rx);
    app.ws.snapshot.profiles.push(profile.clone());
    app.ws.pick(&profile.id);
    let (pane, [Some(play), Some(record)]) = open_duplex(&mut app.ws, &queue, &profile, true, true)
    else {
        panic!("expected duplex");
    };
    connect(&mut app.ws, pane);
    app.ws.event(Event::State {
        pane,
        stage: Stage::Closed,
        message: String::new(),
    });
    assert!(!play.allowed() && !record.allowed());
    app.ws.set_active(Some(pane));
    app.ws.reconnect_rdp(pane);
    let fresh = app.ws.active.unwrap();
    assert_ne!(fresh, pane);
    let Delivery::Command(Command::ConnectChecked {
        pane: id, target, ..
    }) = queue.recv()
    else {
        panic!("expected ordinary retry without audio");
    };
    assert_eq!(id, fresh);
    assert_eq!(target, profile);
    let view = desktop(&app.ws, fresh);
    assert!(view.output_audio.is_none() && view.input_audio.is_none());
    let (other, [Some(play2), Some(record2)]) =
        open_duplex(&mut app.ws, &queue, &profile, true, true)
    else {
        panic!("expected another duplex");
    };
    connect(&mut app.ws, other);
    assert!(play2.allowed() && record2.allowed());
    drop(app);
    assert!(!play2.allowed() && !record2.allowed());
}

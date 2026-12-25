use super::{
    tests::{click_at, fixture, frame, has_text, inspect, label, text_colors},
    *,
};
use egui::{Color32, FullOutput, Modifiers, PointerButton, Pos2, Rect, accesskit};
use ptsr_model::rdp::{Button as RdpButton, Input, Screen};

#[path = "rdp_input_tests.rs"]
mod d1_input;

#[path = "rdp_delivery_tests.rs"]
mod d2_delivery;

fn fixture_rdp() -> (PtsrApp, egui::Context, Sender<Event>, Receiver<Command>) {
    let (mut app, event, cmd) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut app, &ctx, 0.0, vec![]);
    let mut profile = app.ws.snapshot.profiles[0].clone();
    profile.id = "rdp".into();
    profile.name = "Remote fixture".into();
    profile.protocol = Protocol::Rdp;
    profile.port = Protocol::Rdp.default_port();
    profile.has_password = false;
    app.ws.snapshot.profiles.push(profile);
    (app, ctx, event, cmd)
}

fn key(key: Key, physical_key: Key, pressed: bool, modifiers: Modifiers) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(physical_key),
        pressed,
        modifiers,
        repeat: false,
    }
}
fn mouse(pos: Pos2, button: PointerButton, pressed: bool) -> egui::Event {
    egui::Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers: Modifiers::NONE,
    }
}
fn node<'a>(
    output: &'a FullOutput,
    name: &str,
) -> Option<(accesskit::NodeId, &'a accesskit::Node)> {
    output
        .platform_output
        .accesskit_update
        .as_ref()?
        .nodes
        .iter()
        .find(|(_, n)| n.label() == Some(name))
        .map(|(id, n)| (*id, n))
}
fn painted_height(output: &FullOutput) -> u16 {
    let h = output
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Rect(r) if r.fill == egui::Color32::BLACK && r.rect.width() > 700. => {
                Some(r.rect.height())
            }
            _ => None,
        })
        .fold(0.0_f32, f32::max);
    assert!(h >= 580., "viewport regression: {h}");
    (h * output.pixels_per_point).round() as u16
}
fn image_rect(output: &FullOutput) -> Rect {
    let (_, img) = node(output, "Удалённый рабочий стол").expect("first-frame Image");
    assert_eq!(img.role(), accesskit::Role::Image);
    let rect = img.bounds().expect("Image bounds");
    Rect::from_min_max(
        Pos2::new(rect.x0 as f32, rect.y0 as f32),
        Pos2::new(rect.x1 as f32, rect.y1 as f32),
    )
}
fn drain_input(cmd: &Receiver<Command>, expected: PaneId) -> Vec<Input> {
    cmd.try_iter()
        .flat_map(|c| match c {
            Command::RdpInput { pane, events } => {
                assert_eq!(pane, expected);
                events
            }
            // A settled viewport may ask for a new desktop size; it is not input
            // and must be addressed to the same pane.
            Command::RdpResize { pane, .. } => {
                assert_eq!(pane, expected);
                Vec::new()
            }
            other => panic!("expected only graphical input, got {other:?}"),
        })
        .collect()
}

/// No graphical input was forwarded. A resize request is not input: it is the
/// pane asking its own session for a size and never reaches the peer's keyboard.
fn assert_no_input(cmd: &Receiver<Command>, expected: PaneId) {
    for c in cmd.try_iter() {
        match c {
            Command::RdpResize { pane, .. } => assert_eq!(pane, expected),
            other => panic!("expected no graphical input, got {other:?}"),
        }
    }
}

fn restored_consent(lang: Language) {
    use super::tests::click_text;
    use crate::state::Content;
    use ptsr_model::command_queue::{Delivery, channel};
    let (source, ctx, _events, _cmd) = fixture_rdp();
    let mut book = source.ws.snapshot.clone();
    book.settings.language = lang;
    let target = book.profiles[1].clone();
    let (tx, queue) = channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.event(Event::Snapshot(book));
    let layout = "ptsr-layout;1;1\n1;0;0;rdp\n1;0;1;rdp";
    app.ws.event(Event::Layout(layout.into()));
    app.ws.pick("ssh-1");
    let action = lang.text(
        "RDP: без диска и обмена текстом",
        "RDP: no drive or text sharing",
    );
    let confirm = lang.text("Подключиться без доступа", "Connect without sharing");
    let empty = |app: &PtsrApp, id| {
        let tab = app.ws.tab(id).unwrap();
        assert_eq!(tab.stage, Stage::Closed);
        assert!(matches!(tab.content, Content::Empty));
    };
    for (i, case) in ["cancel", "busy", "profile", "pane", "ok"]
        .into_iter()
        .enumerate()
    {
        let t = 2.0 * i as f64 + 0.5;
        let out = frame(&mut app, &ctx, t - 0.3, vec![]);
        assert!(has_text(&out, action), "missing restored action: {action}");
        click_text(&mut app, &ctx, t, action);
        frame(&mut app, &ctx, t + 0.1, vec![]);
        let shown = frame(&mut app, &ctx, t + 0.2, vec![]);
        assert!(has_text(&shown, "qa@fixture.invalid:3389"));
        assert!(has_text(
            &shown,
            lang.text("автовосстановлении", "automatic retries")
        ));
        empty(&app, 2);
        if case == "busy" {
            assert!(app.ws.send(Command::AddFolder("busy".into())));
        }
        if case == "profile" {
            app.ws.snapshot.profiles[1].name.push('X');
        }
        if case == "pane" {
            app.ws.focus(1);
        }
        let button = if case == "cancel" {
            lang.text("Отмена", "Cancel")
        } else {
            confirm
        };
        click_text(&mut app, &ctx, t + 0.6, button);
        assert!(app.dialog.is_none());
        if case == "busy" {
            assert!(
                app.ws
                    .notice
                    .contains(lang.text("Служба занята", "Backend busy"))
            );
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::AddFolder(_))
            ));
        }
        if case == "pane" {
            assert!(
                matches!(queue.recv(),Delivery::Command(Command::SaveLayout(record)) if record == layout.replacen(";1;1", ";1;0", 1))
            );
            app.ws.focus(2);
        }
        app.ws.snapshot.profiles[1] = target.clone();
        empty(&app, 1);
        assert_eq!(app.ws.tabs.len(), 2);
        assert_eq!(app.ws.layout_record(), layout);
        if case != "ok" {
            empty(&app, 2);
            assert!(app.ws.send(Command::AddFolder("barrier".into())));
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::AddFolder(_))
            ));
        }
    }
    assert_eq!(app.ws.tab(2).unwrap().stage, Stage::Connecting);
    assert!(
        matches!(queue.recv(),Delivery::Command(Command::ConnectRdpRestricted{pane:2,target:p,..}) if p==target)
    );
    let view = frame(&mut app, &ctx, 10., vec![]);
    assert!(!has_text(&view, action));
    assert!(has_text(
        &view,
        lang.text("Без диска и обмена текстом", "No drive or text sharing")
    ));
}

#[test]
fn restored_restricted_ru() {
    restored_consent(Language::Ru);
}
#[test]
fn restored_restricted_en() {
    restored_consent(Language::En);
}

fn retry_consent(lang: Language, stage: Stage) {
    use super::tests::click_text;
    use crate::state::Content;
    use ptsr_model::command_queue::{Delivery, channel};
    let (source, ctx, _events, _cmd) = fixture_rdp();
    let mut book = source.ws.snapshot.clone();
    book.settings.language = lang;
    let target = book.profiles[1].clone();
    let (tx, queue) = channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.event(Event::Snapshot(book));
    let layout = "ptsr-layout;1;1\n1;0;0;rdp\n1;0;1;rdp";
    app.ws.event(Event::Layout(layout.into()));
    app.ws.connect_pane(2);
    assert!(
        matches!(queue.recv(), Delivery::Command(Command::ConnectChecked {pane:2, target:p,..}) if p==target)
    );
    app.ws.event(Event::State {
        pane: 2,
        stage,
        message: String::new(),
    });
    app.ws.pick("ssh-1");
    let action = lang.text(
        "Повторить без диска и обмена текстом",
        "Reconnect without drive or text sharing",
    );
    for (i, case) in ["cancel", "busy", "rename", "port", "pane", "ok"]
        .into_iter()
        .enumerate()
    {
        let t = 2. * i as f64 + 0.5;
        let out = frame(&mut app, &ctx, t - 0.3, vec![]);
        assert!(has_text(&out, action), "missing retry action: {action}");
        click_text(&mut app, &ctx, t, action);
        frame(&mut app, &ctx, t + 0.1, vec![]);
        let shown = frame(&mut app, &ctx, t + 0.2, vec![]);
        assert!(has_text(&shown, "qa@fixture.invalid:3389"));
        assert!(has_text(&shown, lang.text("вручную", "manual")));
        match case {
            "busy" => assert!(app.ws.send(Command::AddFolder("busy".into()))),
            "rename" => app.ws.snapshot.profiles[1].name.push('X'),
            "port" => app.ws.snapshot.profiles[1].port += 1,
            "pane" => app.ws.focus(1),
            _ => {}
        }
        let button = if case == "cancel" {
            lang.text("Отмена", "Cancel")
        } else {
            lang.text("Подключиться без доступа", "Connect without sharing")
        };
        click_text(&mut app, &ctx, t + 0.6, button);
        assert!(app.dialog.is_none());
        if case == "busy" {
            assert!(
                app.ws
                    .notice
                    .contains(lang.text("Служба занята", "Backend busy"))
            );
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::AddFolder(_))
            ));
        }
        if case == "pane" {
            assert!(
                matches!(queue.recv(), Delivery::Command(Command::SaveLayout(record)) if record==layout.replacen(";1;1",";1;0",1))
            );
            app.ws.focus(2);
        }
        app.ws.snapshot.profiles[1] = target.clone();
        assert_eq!(app.ws.layout_record(), layout);
        assert_eq!(app.ws.tabs.len(), 2);
        assert_eq!(app.ws.groups[0].panes, [1]);
        assert!(matches!(app.ws.tab(1).unwrap().content, Content::Empty));
        if case != "ok" {
            assert_eq!(app.ws.active, Some(2));
            let old = app.ws.tab(2).unwrap();
            assert_eq!(old.stage, stage);
            assert!(matches!(&old.content,Content::Desktop(d) if !d.no_drive_or_text));
            assert!(app.ws.send(Command::AddFolder("barrier".into())));
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::AddFolder(_))
            ));
        }
    }
    let fresh = app.ws.active.unwrap();
    assert!(fresh > 2 && app.ws.tab(2).is_none());
    assert_eq!(app.ws.groups[1].panes, [fresh]);
    assert_eq!(app.ws.groups[1].focus, fresh);
    assert_eq!(app.ws.tab(fresh).unwrap().stage, Stage::Connecting);
    assert!(
        matches!(queue.recv(), Delivery::Command(Command::ConnectRdpRestricted {pane,target:p,..}) if pane==fresh && p==target)
    );

    // Exercise actual teardown: setting stage directly would miss the desktop reset.
    app.ws.event(Event::State {
        pane: fresh,
        stage,
        message: String::new(),
    });
    let ended = frame(&mut app, &ctx, 13.0, vec![]);
    click_text(
        &mut app,
        &ctx,
        13.5,
        lang.text("Подключиться снова", "Reconnect"),
    );
    let retry = app.ws.active.unwrap();
    assert!(retry > fresh && app.ws.tab(fresh).is_none());
    assert!(
        matches!(queue.recv(), Delivery::Command(Command::ConnectRdpRestricted {pane,target:p,..}) if pane==retry && p==target)
    );
    assert!(!has_text(&ended, action));
    assert!(has_text(
        &ended,
        lang.text("Без диска и обмена текстом", "No drive or text sharing")
    ));
    assert_eq!(app.ws.groups[0].panes, [1]);
    assert_eq!(app.ws.groups[1].panes, [retry]);
    assert_eq!(app.ws.layout_record(), layout);
}
#[test]
fn retry_restricted_ru() {
    retry_consent(Language::Ru, Stage::Closed);
    retry_consent(Language::Ru, Stage::Failed);
}
#[test]
fn retry_restricted_en() {
    retry_consent(Language::En, Stage::Closed);
    retry_consent(Language::En, Stage::Failed);
}

fn restricted_consent(lang: Language) {
    use super::tests::{click_text, open_menu};
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = lang;
    app.ws.pick("rdp");
    let action = lang.text(
        "RDP: без диска и обмена текстом",
        "RDP: no drive or text sharing",
    );
    for (time, stale) in [(0.5, false), (1.7, true)] {
        let menu = open_menu(&mut app, &ctx, time - 0.2, "PTSR  ▾");
        assert!(has_text(&menu, action), "missing action: {action}");
        click_text(&mut app, &ctx, time, action);
        frame(&mut app, &ctx, time + 0.1, vec![]);
        let shown = frame(&mut app, &ctx, time + 0.2, vec![]);
        for text in [
            "qa@fixture.invalid:3389",
            lang.text("автовосстановлении", "automatic retries"),
            lang.text("Профиль не изменится", "The profile will not change"),
        ] {
            assert!(has_text(&shown, text), "missing {text}");
        }
        assert!(cmd.try_recv().is_err());
        let button = if stale {
            app.ws.snapshot.profiles[1].port += 1;
            lang.text("Подключиться без доступа", "Connect without sharing")
        } else {
            lang.text("Отмена", "Cancel")
        };
        click_text(&mut app, &ctx, time + 0.5, button);
        assert!(app.dialog.is_none() && app.ws.tabs.is_empty());
        assert!(cmd.try_recv().is_err());
    }
}

#[test]
fn rdp_restricted_consent_ru() {
    restricted_consent(Language::Ru);
}

#[test]
fn rdp_restricted_consent_en() {
    restricted_consent(Language::En);
}

fn reader_consent(lang: Language) {
    use super::tests::{click_text, open_menu};
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = lang;
    app.ws.pick("rdp");
    let action = lang.text("RDP: проверить считыватель", "RDP: check reader");
    for (time, stale) in [(0.5, false), (1.7, true)] {
        let menu = open_menu(&mut app, &ctx, time - 0.2, "PTSR  ▾");
        assert!(has_text(&menu, action), "missing reader action: {action}");
        click_text(&mut app, &ctx, time, action);
        frame(&mut app, &ctx, time + 0.1, vec![]);
        let shown = frame(&mut app, &ctx, time + 0.2, vec![]);
        for text in [
            "qa@fixture.invalid:3389",
            lang.text("виртуальный считыватель PTSR", "virtual reader PTSR"),
            lang.text("Без карты и устройств", "No card or devices"),
            lang.text("без диска RDP", "without a redirected drive"),
        ] {
            assert!(has_text(&shown, text), "missing {text}");
        }
        assert!(cmd.try_recv().is_err());
        let button = if stale {
            app.ws.snapshot.profiles[1].port += 1;
            lang.text("Разрешить на один вход", "Allow for this login")
        } else {
            lang.text("Отмена", "Cancel")
        };
        click_text(&mut app, &ctx, time + 0.5, button);
        assert!(app.dialog.is_none() && app.ws.tabs.is_empty());
        assert!(cmd.try_recv().is_err());
    }
}

#[test]
fn rdp_reader_consent_ru() {
    reader_consent(Language::Ru);
}

#[test]
fn rdp_reader_consent_en() {
    reader_consent(Language::En);
}

fn audio_consent(lang: Language, duplex: bool) {
    use super::tests::{click_text, open_menu};
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = lang;
    app.ws.pick("rdp");
    let en = lang == Language::En;
    let action = if duplex {
        lang.text("RDP: звук в обе стороны", "RDP: two-way sound check")
    } else {
        lang.text("RDP: отправить тестовый сигнал", "RDP: send test tone")
    };
    for (time, cancel) in [(0.5, true), (1.7, false)] {
        let menu = open_menu(&mut app, &ctx, time - 0.2, "PTSR  ▾");
        assert!(has_text(&menu, action), "missing audio action: {action}");
        click_text(&mut app, &ctx, time, action);
        frame(&mut app, &ctx, time + 0.1, vec![]);
        let shown = frame(&mut app, &ctx, time + 0.2, vec![]);
        assert!(has_text(&shown, "qa@fixture.invalid:3389"));
        assert!(has_text(
            &shown,
            if en {
                "No microphone"
            } else {
                "Без микрофона"
            }
        ));
        if duplex {
            for message in [
                lang.text("короткий тестовый сигнал", "short test tone"),
                lang.text("пики входящего звука", "incoming audio peaks"),
                lang.text("Разрешение не сохраняется", "Permission is not saved"),
            ] {
                assert!(has_text(&shown, message));
            }
        }
        assert!(cmd.try_recv().is_err());
        if !cancel {
            app.ws.snapshot.profiles[1].port += 1;
        }
        let button = match (cancel, en) {
            (true, true) => "Cancel",
            (true, false) => "Отмена",
            (false, true) => "Allow for this login",
            (false, false) => "Разрешить на один вход",
        };
        click_text(&mut app, &ctx, time + 0.5, button);
        assert!(app.dialog.is_none() && app.ws.tabs.is_empty());
        assert!(cmd.try_recv().is_err());
    }
}

#[test]
fn rdp_audin_consent_ru() {
    audio_consent(Language::Ru, false);
}

#[test]
fn rdp_audin_consent_en() {
    audio_consent(Language::En, false);
}

#[test]
fn rdp_duplex_consent_ru() {
    audio_consent(Language::Ru, true);
}

#[test]
fn rdp_duplex_consent_en() {
    audio_consent(Language::En, true);
}

#[test]
fn rdp_sound_once_never_follows_a_changed_target_or_cancel() {
    use super::tests::click_text;
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = Language::En;
    app.ws.pick("rdp");
    for (time, cancel) in [(0.4, true), (1.5, false)] {
        let first = super::tests::open_menu(&mut app, &ctx, time - 0.2, "PTSR  ▾");
        assert!(has_text(&first, "RDP: check sound"));
        click_text(&mut app, &ctx, time, "RDP: check sound");
        frame(&mut app, &ctx, time + 0.1, vec![]);
        let shown = frame(&mut app, &ctx, time + 0.2, vec![]);
        assert!(has_text(&shown, "qa@fixture.invalid:3389"));
        assert!(has_text(&shown, "No playback"));
        if !cancel {
            app.ws.snapshot.profiles[1].port += 1;
        }
        let action = if cancel {
            "Cancel"
        } else {
            "Allow for this login"
        };
        click_text(&mut app, &ctx, time + 0.5, action);
        assert!(app.dialog.is_none() && app.ws.tabs.is_empty());
        assert!(cmd.try_recv().is_err());
    }
    click_text(&mut app, &ctx, 2.5, "▷ Connect");
    assert!(
        matches!(cmd.try_recv(), Ok(Command::ConnectChecked { target, .. }) if target.port == 3390)
    );
}

#[test]
fn rdp_sound_once_is_bound_to_the_pane_and_not_its_retry() {
    use super::tests::click_text;
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = Language::En;
    app.ws.pick("rdp");
    click_text(&mut app, &ctx, 0.4, "RDP: check sound");
    frame(&mut app, &ctx, 0.5, vec![]);
    click_text(&mut app, &ctx, 0.9, "Allow for this login");
    let Command::ConnectSoundOnce { pane, mut feed, .. } = cmd.try_recv().unwrap() else {
        panic!()
    };
    let stage = |stage| {
        tx.send(Event::State {
            pane,
            stage,
            message: String::new(),
        })
        .unwrap()
    };
    stage(Stage::Connecting);
    stage(Stage::Connected);
    assert!(has_text(
        &frame(&mut app, &ctx, 1.0, vec![]),
        "Sound: waiting for PCM"
    ));
    assert!(feed.add(2, 32768, 400));
    app.ws.connect();
    assert_ne!(app.ws.active, Some(pane));
    assert!(!has_text(&frame(&mut app, &ctx, 1.1, vec![]), "Sound:"));
    app.ws.set_active(Some(pane));
    assert!(has_text(
        &frame(&mut app, &ctx, 1.2, vec![]),
        "peaks L/R: 32768/400"
    ));
    stage(Stage::Connecting);
    stage(Stage::Connected);
    assert!(feed.add(1, 0, 2000));
    assert!(!has_text(&frame(&mut app, &ctx, 1.3, vec![]), "Sound:"));
}

#[test]
fn rdp_print_once_requires_fresh_consent_for_the_displayed_destination() {
    use super::tests::click_text;
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = Language::En;
    app.ws.pick("rdp");
    let first = super::tests::open_menu(&mut app, &ctx, 0.1, "PTSR  ▾");
    assert!(has_text(&first, "RDP: receive print job"));
    click_text(&mut app, &ctx, 0.5, "RDP: receive print job");
    frame(&mut app, &ctx, 0.6, vec![]);
    let shown = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&shown, "qa@fixture.invalid:3389"));
    assert!(has_text(&shown, "1 MiB"));
    click_text(&mut app, &ctx, 1.0, "Cancel");
    assert!(app.dialog.is_none());
    click_text(&mut app, &ctx, 1.4, "RDP: receive print job");
    frame(&mut app, &ctx, 1.5, vec![]);
    app.ws.snapshot.profiles[1].port += 1;
    click_text(&mut app, &ctx, 1.9, "Allow for this login");
    assert!(app.ws.tabs.is_empty());
    assert!(cmd.try_recv().is_err());
    click_text(&mut app, &ctx, 2.4, "▷ Connect");
    assert!(
        matches!(cmd.try_recv(), Ok(Command::ConnectChecked { target, .. }) if target.port == 3390)
    );
}

#[test]
fn rdp_print_once_discard_is_local_to_the_approved_pane() {
    use super::tests::click_text;
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = Language::En;
    app.ws.pick("rdp");
    click_text(&mut app, &ctx, 0.4, "RDP: receive print job");
    frame(&mut app, &ctx, 0.5, vec![]);
    click_text(&mut app, &ctx, 0.9, "Allow for this login");
    let Command::ConnectPrintOnce { pane, job, .. } = cmd.try_recv().unwrap() else {
        panic!()
    };
    app.ws.connect();
    assert_ne!(app.ws.active, Some(pane));
    job.try_send(vec![1, 0, 2]).unwrap();
    assert!(!has_text(&frame(&mut app, &ctx, 1.0, vec![]), "Print job:"));
    app.ws.set_active(Some(pane));
    assert!(has_text(
        &frame(&mut app, &ctx, 1.1, vec![]),
        "Print job: 3 bytes"
    ));
    click_text(&mut app, &ctx, 1.5, "Discard job");
    assert!(!has_text(&frame(&mut app, &ctx, 1.6, vec![]), "Print job:"));
    assert!(job.try_send(vec![4]).is_err());
    assert!(app.dialog.is_none());
}

#[test]
fn rdp_retry_prompt_survives_transport_loss_but_not_cancel() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    let state = |stage, text: &str| {
        tx.send(Event::State {
            pane,
            stage,
            message: text.into(),
        })
        .unwrap();
    };
    let question = || {
        tx.send(Event::Password {
            pane,
            label: "QA retry".into(),
        })
        .unwrap();
    };
    state(Stage::Connected, "QA attached");
    state(Stage::Authenticating, "unexpected");
    question();
    let live = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&live, "QA attached"));
    assert!(app.ws.challenges.is_empty());

    app.ws.snapshot.settings.draft_idle_minutes = Some(1);
    app.ws.snapshot.settings.time_login_prompts = true;
    state(Stage::Connecting, "QA reconnect");
    let pause = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&pause, "QA reconnect"));
    assert!(!has_text(&pause, "QA attached"));
    state(Stage::Authenticating, "");
    question();
    question();
    frame(&mut app, &ctx, 0.3, vec![]);
    let prompt = frame(&mut app, &ctx, 0.4, vec![]);
    assert_eq!(app.ws.challenges.len(), 1);
    assert!(has_text(&prompt, "QA retry"));
    let typed = frame(&mut app, &ctx, 0.5, vec![egui::Event::Text("a".into())]);
    assert!(has_text(&typed, "•"));
    let expired = frame(&mut app, &ctx, 90., vec![egui::Event::Text("b".into())]);
    assert!(has_text(&expired, "После простоя повторите ввод"));
    assert!(app.challenge_secret.empty() && app.ws.challenges.len() == 1);
    assert!(cmd.try_recv().is_err());
    super::tests::click_text(&mut app, &ctx, 91., "Отмена");
    assert!(matches!(cmd.try_recv(), Ok(Command::Close(id)) if id == pane));
    state(Stage::Connecting, "late");
    state(Stage::Authenticating, "late");
    question();
    state(Stage::Connected, "late");
    let closed = frame(&mut app, &ctx, 92., vec![]);
    assert_eq!(app.ws.tab(pane).unwrap().stage, Stage::Closed);
    assert!(app.ws.challenges.is_empty());
    assert!(!has_text(&closed, "QA retry"));
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_home_trust_and_one_time_password_have_separate_safe_actions() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let home = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(
        &mut app,
        &ctx,
        0.2,
        label(&home, "Remote fixture    qa@fixture.invalid:3389"),
    );
    let Command::ConnectChecked { pane, target, .. } = cmd.try_recv().unwrap() else {
        panic!("expected connect")
    };
    assert_eq!(target.protocol, Protocol::Rdp);
    tx.send(Event::Trust {
        name_mismatch: true,
        pane,
        host: "127.0.0.1".into(),
        port: target.port,
        fingerprint: "00:11:22".into(),
    })
    .unwrap();
    frame(&mut app, &ctx, 0.3, vec![]);
    let trust = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&trust, "Проверка сертификата RDP"));
    assert!(has_text(&trust, "00:11:22"));
    assert!(has_text(&trust, "IP не указан в сертификате"));
    assert!(!has_text(&trust, "Одноразовый запрос пароля"));
    click_at(&mut app, &ctx, 0.5, label(&trust, "Доверять"));
    assert!(
        matches!(cmd.try_recv().unwrap(), Command::AnswerTrust { pane: p, fingerprint, accept: true } if p == pane && fingerprint == "00:11:22")
    );
    tx.send(Event::Password {
        pane,
        label: "QA one-time".into(),
    })
    .unwrap();
    frame(&mut app, &ctx, 0.6, vec![]);
    let password = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&password, "Одноразовый запрос пароля"));
    assert!(!has_text(&password, "Использовать файл ключа SSH"));
    let (id, password_node) = node(&password, "Ручной ввод пароля").expect("masked keyboard field");
    assert_eq!(password_node.role(), accesskit::Role::PasswordInput);
    assert!(!password_node.supports_action(accesskit::Action::SetValue));
    assert!(password_node.value().is_none());
    click_at(&mut app, &ctx, 0.8, label(&password, "Введите пароль"));
    frame(
        &mut app,
        &ctx,
        0.9,
        vec![egui::Event::AccessKitActionRequest(
            accesskit::ActionRequest {
                action: accesskit::Action::SetValue,
                target_tree: accesskit::TreeId::ROOT,
                target_node: id,
                data: Some(accesskit::ActionData::Value("not-accepted".into())),
            },
        )],
    );
    assert!(app.challenge_secret.empty());
    let masked = frame(
        &mut app,
        &ctx,
        1.0,
        vec![egui::Event::Text("fixture-password".into())],
    );
    assert!(!has_text(&masked, "fixture-password"));
    let (_, password_node) = node(&masked, "Ручной ввод пароля").expect("masked keyboard field");
    assert!(password_node.value().is_none());
    click_at(&mut app, &ctx, 1.1, label(&masked, "Отправить"));
    let answer = cmd.try_recv().unwrap();
    assert_eq!(format!("{answer:?}"), "AnswerPassword");
    assert!(
        matches!(answer, Command::AnswerPassword { pane: p, answer } if p == pane && answer.expose() == "fixture-password")
    );
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_challenge_ignores_background_click_and_honors_escape_without_trust() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    let _ = cmd.try_recv().unwrap();
    tx.send(Event::Trust {
        name_mismatch: false,
        pane,
        host: "fixture.invalid".into(),
        port: 3389,
        fingerprint: "qa leaf".into(),
    })
    .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    frame(&mut app, &ctx, 0.2, vec![]);
    click_at(&mut app, &ctx, 0.3, Pos2::new(4.0, 4.0));
    assert!(cmd.try_recv().is_err());
    let still = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&still, "Проверка сертификата RDP"));
    frame(
        &mut app,
        &ctx,
        0.5,
        vec![key(Key::Escape, Key::Escape, true, Modifiers::NONE)],
    );
    assert!(
        matches!(cmd.try_recv().unwrap(),Command::AnswerTrust{pane:p,accept:false,..} if p==pane)
    );
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_texture_is_latest_and_input_uses_image_bounds_and_scancodes() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    let screen = Screen::default();
    for value in [4, 137] {
        assert!(screen.update(80, 60, &[value, 1, 21, 255].repeat(80 * 60)));
    }
    tx.send(Event::RdpScreen {
        pane,
        screen: screen.clone(),
    })
    .unwrap();
    let rendered = frame(&mut app, &ctx, 0.1, vec![]);
    let rect = image_rect(&rendered);
    assert!((rect.width() / rect.height() - (80.0 / 60.0)).abs() < 0.001);
    let texture = rendered
        .textures_delta
        .set
        .iter()
        .find_map(|(id, delta)| {
            let egui::ImageData::Color(img) = &delta.image;
            (img.size == [80, 60] && img.pixels.first() == Some(&Color32::from_rgb(137, 1, 21)))
                .then_some(*id)
        })
        .expect("newest RGBA pixels uploaded");
    assert!(screen.take().is_none());
    assert!(rendered.shapes.iter().any(|clip| matches!(&clip.shape, egui::Shape::Mesh(mesh) if mesh.texture_id == texture && mesh.calc_bounds() == rect)));
    for unavailable in ["SFTP", "Макросы", "Найти", "Раскладка:", "Строка…"]
    {
        assert!(!has_text(&rendered, unavailable));
    }
    let middle = rect.center() + Vec2::new(0.1, 0.1);
    let pos = rect.min + rect.size() * 0.251;
    frame(
        &mut app,
        &ctx,
        0.2,
        vec![
            key(Key::A, Key::A, true, Modifiers::NONE),
            key(Key::A, Key::A, false, Modifiers::NONE),
        ],
    );
    assert_no_input(&cmd, pane);
    click_at(&mut app, &ctx, 0.3, middle);
    let click = drain_input(&cmd, pane);
    assert!(click.contains(&Input::Button {
        which: RdpButton::Left,
        down: true,
        x: 40,
        y: 30
    }));
    assert!(click.contains(&Input::Button {
        which: RdpButton::Left,
        down: false,
        x: 40,
        y: 30
    }));
    frame(
        &mut app,
        &ctx,
        0.4,
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: Vec2::new(1.0, -1.0),
                phase: egui::TouchPhase::Move,
                modifiers: Modifiers::NONE,
            },
            key(Key::Q, Key::A, true, Modifiers::CTRL | Modifiers::SHIFT),
            egui::Event::Text("must-not-be-sent".into()),
            egui::Event::Paste("never-use-local-clipboard".into()),
            key(Key::Q, Key::A, false, Modifiers::CTRL | Modifiers::SHIFT),
            key(Key::ArrowLeft, Key::ArrowLeft, true, Modifiers::NONE),
            key(Key::ArrowLeft, Key::ArrowLeft, false, Modifiers::NONE),
            key(Key::Tab, Key::Tab, true, Modifiers::NONE),
            key(Key::Tab, Key::Tab, false, Modifiers::NONE),
        ],
    );
    let actual = drain_input(&cmd, pane);
    assert!(
        actual
            == [
                Input::Move { x: 20, y: 15 },
                Input::Wheel {
                    horizontal: false,
                    delta: -120,
                    x: 20,
                    y: 15
                },
                Input::Wheel {
                    horizontal: true,
                    delta: -120,
                    x: 20,
                    y: 15
                },
                Input::Key {
                    code: 29,
                    extended: false,
                    down: true
                },
                Input::Key {
                    code: 42,
                    extended: false,
                    down: true
                },
                Input::Key {
                    code: 30,
                    extended: false,
                    down: true
                },
                Input::Key {
                    code: 30,
                    extended: false,
                    down: false
                },
                Input::Key {
                    code: 29,
                    extended: false,
                    down: false
                },
                Input::Key {
                    code: 42,
                    extended: false,
                    down: false
                },
                Input::Key {
                    code: 75,
                    extended: true,
                    down: true
                },
                Input::Key {
                    code: 75,
                    extended: true,
                    down: false
                },
                Input::Key {
                    code: 15,
                    extended: false,
                    down: true
                },
                Input::Key {
                    code: 15,
                    extended: false,
                    down: false
                },
            ],
        "received {} graphical events",
        actual.len()
    );
    // Letterbox press is not remotely clamped; it drops focus instead.
    let left = Pos2::new(rect.left() - 3.0, middle.y);
    frame(
        &mut app,
        &ctx,
        0.5,
        vec![
            mouse(left, PointerButton::Primary, true),
            mouse(left, PointerButton::Primary, false),
            key(Key::A, Key::A, true, Modifiers::NONE),
        ],
    );
    assert_no_input(&cmd, pane);
    let before_scale = frame(&mut app, &ctx, 0.6, vec![]);
    click_at(&mut app, &ctx, 0.7, label(&before_scale, "Без увеличения"));
    let scaled = image_rect(&frame(&mut app, &ctx, 0.8, vec![]));
    assert_eq!(scaled.size(), Vec2::new(80.0, 60.0));
}

#[test]
fn a_connected_pane_asks_its_session_for_the_settled_viewport_once() {
    fn resizes(cmd: &Receiver<Command>, expected: PaneId) -> Vec<(u16, u16)> {
        cmd.try_iter()
            .filter_map(|c| match c {
                Command::RdpResize {
                    pane,
                    width,
                    height,
                } => {
                    assert_eq!(pane, expected);
                    Some((width, height))
                }
                Command::RdpInput { .. } => None,
                other => panic!("unexpected command {other:?}"),
            })
            .collect()
    }
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    assert!(matches!(
        cmd.try_recv().unwrap(),
        Command::ConnectChecked { .. }
    ));
    // Not connected: a settled viewport still has nobody to ask.
    for t in [0.1, 0.6, 1.2] {
        frame(&mut app, &ctx, t, vec![]);
    }
    assert!(resizes(&cmd, pane).is_empty());
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    let screen = Screen::default();
    assert!(screen.update(80, 60, &[4, 1, 21, 255].repeat(80 * 60)));
    tx.send(Event::RdpScreen { pane, screen }).unwrap();
    // The first drawn frame only starts the settle timer.
    frame(&mut app, &ctx, 1.3, vec![]);
    assert!(resizes(&cmd, pane).is_empty());
    let settled = frame(&mut app, &ctx, 1.75, vec![]);
    let asked = resizes(&cmd, pane);
    assert_eq!(
        asked,
        [(810, painted_height(&settled))],
        "one request for the settled viewport"
    );
    let (width, height) = asked[0];
    assert_eq!(width % 2, 0, "MS-RDPEDISP requires an even width");
    assert!(
        (200..=2048).contains(&width),
        "width {width} outside the channel"
    );
    assert!(
        (200..=1536).contains(&height),
        "height {height} outside the channel"
    );
    // A pane that is already at its viewport size asks for nothing: here the
    // session presents 1024x768 while the pane is much smaller.
    assert_ne!((width, height), (1024, 768));
    // The same viewport never asks twice, however long the session lives.
    for t in [2.0, 3.0, 60.0] {
        frame(&mut app, &ctx, t, vec![]);
        assert!(resizes(&cmd, pane).is_empty());
    }
}

#[test]
fn the_resize_request_follows_the_display_scale_in_physical_pixels() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    // 150 % display scale is the app's own appearance setting: it is what the
    // real window reports through pixels_per_point.
    app.ws.snapshot.settings.ui_scale_percent = 150;
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    let screen = Screen::default();
    assert!(screen.update(80, 60, &[4, 1, 21, 255].repeat(80 * 60)));
    tx.send(Event::RdpScreen { pane, screen }).unwrap();
    let mut asked = Vec::new();
    let mut height = 0;
    for t in [0.1, 0.6, 1.0, 1.5, 2.0] {
        let output = frame(&mut app, &ctx, t, vec![]);
        if t == 2.0 {
            assert_eq!(output.pixels_per_point, 1.5);
            height = painted_height(&output);
        }
        asked.extend(cmd.try_iter().filter_map(|c| match c {
            Command::RdpResize {
                pane: p,
                width,
                height,
            } => {
                assert_eq!(p, pane);
                Some((width, height))
            }
            Command::RdpInput { .. } => None,
            other => panic!("unexpected command {other:?}"),
        }));
    }
    assert_eq!(asked, [(1216, height)]);
}

#[test]
fn d4_display_release_after_screen_change_cannot_select_for_replacement() {
    use super::tests::open_menu;
    use ptsr_model::rdp::DisplayAction;
    use ptsr_model::rdp::display::{Grid, Layout, Plan, Scale};

    for (reconnect, swap) in [(false, false), (true, false), (false, true), (true, true)] {
        let (mut app, ctx, tx, cmd) = fixture_rdp();
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        assert!(matches!(cmd.try_recv(), Ok(Command::ConnectChecked { .. })));
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        let layout = if swap {
            Plan::new(Grid::Across, 0, Scale::ALL)
                .unwrap()
                .layout()
                .resize_to(1024, 768)
                .unwrap()
        } else {
            Layout::default()
        };
        let publish = |screen: &Screen| {
            screen.replace_layout(layout).unwrap();
            assert!(screen.update(1024, 768, &[4, 5, 6, 255].repeat(1024 * 768)));
            tx.send(Event::RdpScreen {
                pane,
                screen: screen.clone(),
            })
            .unwrap();
        };
        let old = Screen::default();
        publish(&old);
        frame(&mut app, &ctx, 0.1, vec![]);
        frame(&mut app, &ctx, 0.8, vec![]);
        assert_no_input(&cmd, pane);
        let choice = "4 · основная справа снизу";
        let pos = if swap {
            label(&frame(&mut app, &ctx, 1.0, vec![]), "Переставить панели")
        } else {
            label(&open_menu(&mut app, &ctx, 1.0, "Мониторы"), choice)
        };
        frame(
            &mut app,
            &ctx,
            1.1,
            vec![
                egui::Event::PointerMoved(pos),
                mouse(pos, PointerButton::Primary, true),
            ],
        );
        assert!(cmd.try_recv().is_err());
        let previous = old.id();
        let new = if reconnect {
            Screen::default()
        } else {
            old.clone()
        };
        publish(&new);
        assert!(new.id() != previous);
        if swap {
            frame(&mut app, &ctx, 1.15, vec![]);
        }
        frame(
            &mut app,
            &ctx,
            1.2,
            vec![mouse(pos, PointerButton::Primary, false)],
        );
        if let Ok(unexpected) = cmd.try_recv() {
            panic!("old selection reached replacement: {unexpected:?}");
        }
        assert!(!egui::Popup::is_any_open(&ctx));
        frame(&mut app, &ctx, 2.0, vec![]);
        assert_no_input(&cmd, pane);
        let menu = open_menu(&mut app, &ctx, 2.2, "Мониторы");
        click_at(&mut app, &ctx, 2.3, label(&menu, choice));
        assert!(matches!(cmd.try_recv(), Ok(Command::RdpDisplay {
            pane: p, screen, action: DisplayAction::Layout(selection),
        }) if p == pane && screen == new.id() && selection.basis.len() == 4));
        assert!(cmd.try_recv().is_err());
    }
}

#[test]
fn d4_display_full_pane_menu_preserves_viewport_and_targets_live_screen() {
    use super::tests::open_menu;
    use ptsr_model::rdp::DisplayAction;
    use ptsr_model::rdp::display::{Grid, Layout, Plan, Scale};

    for scale in [100, 150] {
        let (mut app, ctx, tx, cmd) = fixture_rdp();
        app.ws.snapshot.settings.ui_scale_percent = scale;
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        assert!(matches!(cmd.try_recv(), Ok(Command::ConnectChecked { .. })));
        let screen = Screen::default();
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        let quad = Plan::new(Grid::Quad, 3, Scale::ALL).unwrap().layout();
        let mut current = Layout::default();
        let mut time = 0.1;
        let mut original_height = None;
        for (name, expected) in [
            (
                "2",
                Plan::new(Grid::Across, 0, Scale::ALL).unwrap().layout(),
            ),
            ("4 · основная справа снизу", quad),
            ("#2 · 125%", quad.with_primary(2).unwrap()),
            (
                "Убрать верхнюю левую",
                quad.with_primary(2).unwrap().remove(1).unwrap(),
            ),
            ("1", Layout::single(2048, 1536)),
        ] {
            screen.replace_layout(current).unwrap();
            // Reactivation republishes the same surface with its new generation.
            tx.send(Event::RdpScreen {
                pane,
                screen: screen.clone(),
            })
            .unwrap();
            let (w, h) = current.size();
            let mut pixels = [8, 12, 16, 255].repeat(usize::from(w) * usize::from(h));
            let seam = [
                (1023, 767, 1),
                (1024, 767, 2),
                (1023, 768, 3),
                (1024, 768, 4),
            ];
            if current.len() == 4 {
                for (x, y, owner) in seam {
                    pixels[4 * (y * 2048 + x)] = owner;
                }
            }
            assert!(screen.update(w, h, &pixels));
            let first = frame(&mut app, &ctx, time, vec![]);
            if current.len() == 4 {
                let (texture, upload) = first
                    .textures_delta
                    .set
                    .iter()
                    .find(|(_, delta)| delta.image.size() == [2048, 1536])
                    .expect("new quad texture on reactivation");
                let egui::ImageData::Color(image) = &upload.image;
                for (x, y, owner) in seam {
                    let point = screen.display_point(x as u16, y as u16).unwrap();
                    assert_eq!(point.panel, owner);
                    assert_eq!(image.pixels[y * 2048 + x].to_array(), [owner, 12, 16, 255]);
                }
                let tiles: Vec<_> = first
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Mesh(mesh) if mesh.texture_id == *texture => {
                            Some(mesh.calc_bounds())
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(tiles.len(), 4);
                assert_eq!(tiles[0].max, tiles[3].min);
                assert_eq!(tiles[1].left_bottom(), tiles[2].right_top());
            }
            frame(&mut app, &ctx, time + 0.1, vec![]);
            frame(&mut app, &ctx, time + 0.2, vec![]);
            frame(&mut app, &ctx, time + 0.6, vec![]);
            let closed = frame(&mut app, &ctx, time + 1.0, vec![]);
            assert_eq!(closed.pixels_per_point, f32::from(scale) / 100.0);
            let height = painted_height(&closed);
            assert_eq!(
                height,
                *original_height.get_or_insert(height),
                "scale={scale} before {name}"
            );
            if current == Layout::default() {
                let expected_width = if scale == 100 { 810 } else { 1216 };
                assert!(
                    matches!(cmd.try_recv(), Ok(Command::RdpResize { pane: p, width, height: y }) if p == pane && width == expected_width && y == height)
                );
            }
            let extra = cmd.try_recv();
            assert!(
                extra.is_err(),
                "scale={scale} before {name}, frame={w}x{h}, viewport height={height}: {extra:?}"
            );
            let menu = open_menu(&mut app, &ctx, time + 1.2, "Мониторы");
            assert_eq!(painted_height(&menu), height);
            if let Ok(unexpected) = cmd.try_recv() {
                panic!("{scale} {name} opening menu: {unexpected:?}");
            }
            click_at(&mut app, &ctx, time + 1.3, label(&menu, name));
            let received = cmd.try_recv().expect("menu selection");
            let Command::RdpDisplay {
                pane: target,
                screen: id,
                action: DisplayAction::Layout(selection),
            } = received
            else {
                panic!("{name}: expected a screen-bound topology, got {received:?}");
            };
            assert_eq!(target, pane);
            assert!(id == screen.id());
            assert_eq!(selection.basis, expected);
            use ptsr_model::rdp::LayoutEdit;
            assert_eq!(
                selection.edit,
                match name {
                    "1" => Some(LayoutEdit::Single),
                    "#2 · 125%" => Some(LayoutEdit::Primary(2)),
                    "Убрать верхнюю левую" => Some(LayoutEdit::Remove(1)),
                    _ => None,
                }
            );
            assert_eq!(screen.layout(), Some(current));
            let after = frame(&mut app, &ctx, time + 1.4, vec![]);
            assert!(!egui::Popup::is_any_open(&ctx));
            assert_eq!(painted_height(&after), height);
            assert!(cmd.try_recv().is_err());
            current = selection.target();
            time += 1.6;
        }
    }
}

#[test]
fn rdp_dialog_anchors_do_not_move_on_hover_or_page_change() {
    use super::tests::{click_at_size, frame_at};
    for size in [egui::vec2(1280., 720.), egui::vec2(650., 420.)] {
        let (mut app, ctx, _tx, cmd) = fixture_rdp();
        let p = app.ws.snapshot.profiles.last().unwrap().clone();
        app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
        let mut time = 0.1;
        let mut shot = frame_at(&mut app, &ctx, time, vec![], size);
        for _ in 0..8 {
            time += 0.1;
            shot = frame_at(&mut app, &ctx, time, vec![], size);
        }
        let anchors = |pic: &FullOutput| {
            [
                label(pic, "Параметры сессии"),
                label(pic, "Взаимодействие"),
                label(pic, "Ресурсы (.rdp)"),
                label(pic, "Отмена"),
            ]
        };
        let base = anchors(&shot);
        assert!(
            base.iter()
                .all(|p| Rect::from_min_size(Pos2::ZERO, size).contains(*p))
        );
        for name in [
            "Ресурсы (.rdp)",
            "Взаимодействие",
            "Безопасность",
            "Экран",
            "Общие",
        ] {
            time += 0.1;
            click_at_size(&mut app, &ctx, time, label(&shot, name), size);
            for i in 0..18 {
                time += 0.04;
                let p = base[1].lerp(base[2], i as f32 / 17.);
                shot = frame_at(
                    &mut app,
                    &ctx,
                    time,
                    vec![egui::Event::PointerMoved(p)],
                    size,
                );
                assert_eq!(anchors(&shot), base, "unstable {name}, frame {i}");
            }
        }
        assert!(cmd.try_recv().is_err());
    }
}

#[test]
fn rdp_profile_form_selects_default_port_and_saves_book_credentials_without_connecting() {
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.language = Language::En;
    app.ws.snapshot.accounts.push(ptsr_model::AccountMeta {
        id: "rdp-book".into(),
        name: "Fixture book entry".into(),
        username: "qa-book".into(),
    });
    app.new_profile();
    frame(&mut app, &ctx, 0.1, vec![]);
    let profile = frame(&mut app, &ctx, 0.2, vec![]);
    click_at(&mut app, &ctx, 0.3, label(&profile, "SSH"));
    let protocols = frame(&mut app, &ctx, 0.4, vec![]);
    click_at(&mut app, &ctx, 0.5, label(&protocols, "RDP"));
    let rdp = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(has_text(&rdp, "A one-time password will be requested"));
    let access = &rdp.platform_output.accesskit_update.as_ref().unwrap().nodes;
    let set = |name, value: &str| {
        let label = access
            .iter()
            .find(|(_, n)| n.role() == accesskit::Role::Label && n.value() == Some(name))
            .unwrap()
            .0;
        let field = access
            .iter()
            .find(|(_, n)| {
                n.role() == accesskit::Role::TextInput && n.labelled_by().contains(&label)
            })
            .unwrap();
        assert!(field.1.supports_action(accesskit::Action::SetValue));
        egui::Event::AccessKitActionRequest(accesskit::ActionRequest {
            action: accesskit::Action::SetValue,
            target_tree: accesskit::TreeId::ROOT,
            target_node: field.0,
            data: Some(accesskit::ActionData::Value(value.into())),
        })
    };
    let edited = frame(
        &mut app,
        &ctx,
        0.7,
        vec![
            set("Connection display name", "New RDP fixture"),
            set("Remote host *", "fixture.invalid"),
        ],
    );
    click_at(&mut app, &ctx, 0.8, label(&edited, "One-time password"));
    let modes = frame(&mut app, &ctx, 0.9, vec![]);
    assert!(has_text(&modes, "Enter manually"));
    click_at(&mut app, &ctx, 1.0, label(&modes, "From account book"));
    let account = frame(&mut app, &ctx, 1.1, vec![]);
    click_at(&mut app, &ctx, 1.2, label(&account, "Select an account"));
    let accounts = frame(&mut app, &ctx, 1.3, vec![]);
    click_at(
        &mut app,
        &ctx,
        1.4,
        label(&accounts, "Fixture book entry · qa-book"),
    );
    let selected = frame(&mut app, &ctx, 1.5, vec![]);
    click_at(&mut app, &ctx, 1.6, label(&selected, "Security"));
    let sec = frame(&mut app, &ctx, 1.7, vec![]);
    assert!(has_text(&sec, "NLA / NTLM"));
    assert!(has_text(&sec, "RSA certificate"));
    click_at(&mut app, &ctx, 1.8, label(&sec, "Display"));
    let disp = frame(&mut app, &ctx, 1.9, vec![]);
    click_at(&mut app, &ctx, 2.0, label(&disp, "1024 × 768"));
    let menu = frame(&mut app, &ctx, 2.1, vec![]);
    click_at(&mut app, &ctx, 2.2, label(&menu, "1920 × 1080"));
    let out = frame(&mut app, &ctx, 2.3, vec![]);
    click_at(
        &mut app,
        &ctx,
        2.4,
        label(&out, "Request multiple virtual monitors"),
    );
    let out = frame(&mut app, &ctx, 2.5, vec![]);
    assert!(has_text(&out, "2 × 1  ·  1024 × 768 px"));
    assert!(has_text(&out, "2048 × 768   Primary · DPI scale"));
    assert!(has_text(&out, "#1 (0, 0)"));
    assert!(has_text(&out, "#2 (1024, 0)"));
    click_at(&mut app, &ctx, 2.6, label(&out, "Save"));
    assert!(
        matches!(cmd.try_recv().unwrap(), Command::SaveProfile { draft, password: ptsr_model::PasswordChange::FromAccount(id) }
        if draft.rdp_options.dual_monitor && draft.resolution.size()==(1920,1080) && id == "rdp-book" && draft.protocol == Protocol::Rdp && draft.port == 3389
        && draft.host == "fixture.invalid" && draft.username == "qa-book" && draft.name == "New RDP fixture")
    );
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_link_presets_preview_all_effects_without_overwriting_manual_choices() {
    use super::tests::click_text;
    let (mut app, ctx, _events, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    let old = p.rdp_options;
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.1, vec![]);
    click_text(&mut app, &ctx, 0.5, "Взаимодействие");
    let manual = [true, false, false, true, true, false];
    let mut time = 0.6;
    for (mode, expected) in [
        ("Экономный", [false; 6]),
        ("Локальная сеть", [true; 6]),
        ("Вручную", manual),
    ] {
        time += 0.4;
        click_text(&mut app, &ctx, time, mode);
        let out = frame(&mut app, &ctx, time + 0.05, vec![]);
        for (name, value) in [
            "Фон рабочего стола",
            "Содержимое окна при перетаскивании",
            "Анимация меню",
            "Визуальные стили",
            "Сглаживание шрифтов",
            "Композиция рабочего стола",
        ]
        .into_iter()
        .zip(expected)
        {
            let flag = node(&out, name).unwrap().1;
            assert_eq!(flag.toggled(), Some(value.into()), "{mode}: {name}");
            assert_eq!(flag.is_disabled(), mode != "Вручную");
        }
    }
    click_text(&mut app, &ctx, time + 0.4, "Сохранить");
    assert!(
        matches!(cmd.try_recv(), Ok(Command::SaveProfile {draft, ..}) if draft.rdp_options == old)
    );
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_release_uses_previous_owner_for_modal_tab_or_native_focus_loss_and_reconnect_ignores_stale()
{
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let old = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    let screen = Screen::default();
    assert!(screen.update(1, 1, &[19, 20, 1, 255]));
    for event in [
        Event::State {
            pane: old,
            stage: Stage::Connected,
            message: String::new(),
        },
        Event::RdpScreen {
            pane: old,
            screen: screen.clone(),
        },
        Event::Bytes {
            pane: old,
            bytes: b"\x1b[5n".to_vec(),
        },
    ] {
        tx.send(event).unwrap();
    }
    let painted = frame(&mut app, &ctx, 0.1, vec![]);
    let middle = image_rect(&painted).center();
    assert!(cmd.try_recv().is_err());
    app.ws.change_layout(old, crate::state::Split::Grid, true);
    assert_eq!(app.ws.group(old).unwrap().panes, vec![old]);
    let press = || {
        vec![
            mouse(middle, PointerButton::Secondary, true),
            key(Key::A, Key::A, true, Modifiers::NONE),
        ]
    };
    let released = |cmd: &Receiver<Command>| {
        assert!(
            drain_input(cmd, old)
                == [
                    Input::Key {
                        code: 30,
                        extended: false,
                        down: false
                    },
                    Input::Button {
                        which: RdpButton::Right,
                        down: false,
                        x: 0,
                        y: 0
                    }
                ]
        );
    };
    frame(&mut app, &ctx, 0.2, press());
    assert!(drain_input(&cmd, old).contains(&Input::Key {
        code: 30,
        extended: false,
        down: true
    }));
    app.dialog = Some(Dialog::About);
    frame(
        &mut app,
        &ctx,
        0.3,
        vec![key(Key::B, Key::B, true, Modifiers::NONE)],
    );
    released(&cmd);
    app.dialog = None;
    frame(
        &mut app,
        &ctx,
        0.4,
        vec![
            mouse(middle, PointerButton::Secondary, false),
            key(Key::A, Key::A, false, Modifiers::NONE),
        ],
    );
    frame(&mut app, &ctx, 0.5, press());
    assert!(!drain_input(&cmd, old).is_empty());
    frame(&mut app, &ctx, 0.6, vec![egui::Event::WindowFocused(false)]);
    released(&cmd);
    frame(
        &mut app,
        &ctx,
        0.7,
        vec![
            egui::Event::WindowFocused(true),
            mouse(middle, PointerButton::Secondary, false),
            key(Key::A, Key::A, false, Modifiers::NONE),
        ],
    );
    frame(&mut app, &ctx, 0.8, press());
    assert!(!drain_input(&cmd, old).is_empty());
    app.ws.set_active(None);
    released(&cmd);
    app.ws.focus(old);
    tx.send(Event::State {
        pane: old,
        stage: Stage::Failed,
        message: "fixture connection failed".into(),
    })
    .unwrap();
    assert!(screen.update(1, 1, &[219, 220, 201, 255]));
    tx.send(Event::RdpScreen {
        pane: old,
        screen: screen.clone(),
    })
    .unwrap();
    let failed = frame(&mut app, &ctx, 0.9, vec![]);
    assert!(has_text(&failed, "fixture connection failed"));
    assert!(node(&failed, "Удалённый рабочий стол").is_none());
    assert!(screen.take().is_some());
    click_at(&mut app, &ctx, 1.0, label(&failed, "Подключиться снова"));
    let Command::ConnectChecked { pane: fresh, .. } = cmd.try_recv().unwrap() else {
        panic!("expected reconnect")
    };
    assert_ne!(fresh, old);
    assert!(app.ws.tab(old).is_none());
    tx.send(Event::State {
        pane: fresh,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    assert!(screen.update(1, 1, &[100, 1, 1, 255]));
    tx.send(Event::RdpScreen {
        pane: old,
        screen: screen.clone(),
    })
    .unwrap();
    let waiting = frame(&mut app, &ctx, 1.1, vec![]);
    assert!(node(&waiting, "Удалённый рабочий стол").is_none());
    assert!(screen.take().is_some());
    assert!(cmd.try_recv().is_err());
}

#[test]
fn rdp_waiting_caption_stays_legible_and_remote_pixels_keep_their_colors() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.ws.snapshot.settings.theme = Theme::BlackGreen;
    app.ws.snapshot.settings.ui_scale_percent = 150;
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let waiting = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&waiting, "Ожидание изображения…"));
    assert!(
        text_colors(&waiting)
            .iter()
            .any(|(text, color)| text.starts_with("Ожидание изображения")
                && *color == Color32::WHITE),
        "the RDP waiting caption keeps its own contrast, not the green UI text"
    );
    assert!(inspect(&waiting).1.contains(&rgb(0x000000)));

    let screen = Screen::default();
    assert!(screen.update(2, 1, &[10, 20, 30, 255, 40, 50, 60, 255]));
    tx.send(Event::RdpScreen {
        pane,
        screen: screen.clone(),
    })
    .unwrap();
    let shown = frame(&mut app, &ctx, 0.3, vec![]);
    let texture = shown
        .textures_delta
        .set
        .iter()
        .find_map(|(id, delta)| {
            let egui::ImageData::Color(image) = &delta.image;
            (image.size == [2, 1]
                && image.pixels == [Color32::from_rgb(10, 20, 30), Color32::from_rgb(40, 50, 60)])
            .then_some(*id)
        })
        .expect("remote pixels are uploaded unchanged");
    assert!(
        shown
            .shapes
            .iter()
            .any(|clip| matches!(&clip.shape, egui::Shape::Mesh(mesh)
            if mesh.texture_id == texture
                && mesh.vertices.iter().all(|vertex| vertex.color == Color32::WHITE))),
        "the theme never tints the remote framebuffer"
    );

    app.ws.snapshot.settings.theme = Theme::Light;
    let light = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(
        inspect(&light)
            .1
            .contains(&rgb(Theme::Light.palette().panel))
    );
    assert!(screen.take().is_none());
}

#[test]
fn the_caption_never_turns_an_unmeasured_value_into_zero() {
    use ptsr_model::rdp::metrics::Reading;
    assert_eq!(
        crate::rdp_view::caption(None, Language::Ru),
        "Задержка и кадры: не измерено"
    );
    assert_eq!(
        crate::rdp_view::caption(None, Language::En),
        "Latency and frames: not measured"
    );
    let rate_only = crate::rdp_view::caption(
        Some(Reading {
            fps: Some(12.5),
            latency_ms: None,
            frames: 40,
        }),
        Language::Ru,
    );
    assert!(rate_only.contains("12.5 кадра/с"), "{rate_only}");
    assert!(rate_only.contains("задержка не измерена"), "{rate_only}");
    assert!(!rate_only.contains("0 мс"), "{rate_only}");
    let latency_only = crate::rdp_view::caption(
        Some(Reading {
            fps: None,
            latency_ms: Some(41),
            frames: 3,
        }),
        Language::En,
    );
    assert!(latency_only.contains("rate not measured"), "{latency_only}");
    assert!(
        latency_only.contains("input → frame 41 ms"),
        "{latency_only}"
    );
    assert!(!latency_only.contains("0.0 fps"), "{latency_only}");
    let too_early = crate::rdp_view::caption(
        Some(Reading {
            fps: None,
            latency_ms: None,
            frames: 3,
        }),
        Language::Ru,
    );
    assert_eq!(too_early, "Измерено кадров: 3 — мало для оценки");
    let caption = |frames, lang| {
        crate::rdp_view::caption(
            Some(Reading {
                frames,
                ..Reading::default()
            }),
            lang,
        )
    };
    assert_eq!(
        caption(3, Language::En),
        "Frames seen: 3 — too few to measure"
    );
    for frames in [4, 120] {
        assert_eq!(
            caption(frames, Language::Ru),
            format!("Всего кадров: {frames} — FPS и задержка не измерены")
        );
        assert_eq!(
            caption(frames, Language::En),
            format!("Total frames: {frames} — FPS and latency not measured")
        );
    }
}

#[test]
fn rdp_first_paint_does_not_forward_previous_click() {
    // Input is sampled before the app drains events. A reconnect can replace
    // the surface between that sample and this very same frame's paint.
    for (separate_pixels, switch) in [(false, false), (true, false), (false, true)] {
        let (mut app, ctx, tx, cmd) = fixture_rdp();
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        cmd.try_recv().unwrap();
        let state = |stage| {
            tx.send(Event::State {
                pane,
                stage,
                message: String::new(),
            })
            .unwrap();
        };
        let paint = |screen: &Screen, red| {
            assert!(screen.update(80, 60, &[red, 8, 7, 255].repeat(80 * 60)));
        };
        let old = Screen::default();
        paint(&old, 8);
        state(Stage::Connected);
        tx.send(Event::RdpScreen { pane, screen: old }).unwrap();
        let old_frame = frame(&mut app, &ctx, 0.1, vec![]);
        let pos = image_rect(&old_frame).center();
        frame(&mut app, &ctx, 0.2, vec![egui::Event::PointerMoved(pos)]);
        assert_no_input(&cmd, pane);
        let click = || {
            vec![
                egui::Event::PointerMoved(pos),
                mouse(pos, PointerButton::Primary, true),
                mouse(pos, PointerButton::Primary, false),
            ]
        };
        let other = if switch {
            app.pick_profile("rdp", true);
            let other = app.ws.active.unwrap();
            assert_ne!(other, pane);
            cmd.try_recv().unwrap();
            tx.send(Event::State {
                pane: other,
                stage: Stage::Connected,
                message: String::new(),
            })
            .unwrap();
            let screen = Screen::default();
            paint(&screen, 15);
            tx.send(Event::RdpScreen {
                pane: other,
                screen,
            })
            .unwrap();
            frame(&mut app, &ctx, 0.23, vec![]);
            assert_no_input(&cmd, other);
            app.ws.focus(pane);
            Some(other)
        } else {
            None
        };
        let stale = click();
        state(Stage::Connecting);
        state(Stage::Connected);
        let next = Screen::default();
        tx.send(Event::RdpScreen {
            pane,
            screen: next.clone(),
        })
        .unwrap();
        if separate_pixels {
            frame(&mut app, &ctx, 0.3, vec![]);
            assert_no_input(&cmd, pane);
        }
        paint(&next, 20);
        if let Some(other) = other {
            // Pass one uploads the new image, but only the other tab reaches
            // the display. The first tab still has not shown the new image.
            let mut passes = 0;
            let out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100., 720.))),
                    time: Some(0.35),
                    ..Default::default()
                },
                |ui| {
                    app.show(ui);
                    passes += 1;
                    if passes == 1 {
                        app.ws.focus(other);
                        ui.ctx()
                            .request_discard("switch while laying out the first image");
                    }
                },
            );
            assert!(passes >= 2);
            assert_eq!(app.ws.active, Some(other));
            let hidden = out
                .textures_delta
                .set
                .iter()
                .find(|(_, d)| {
                    let egui::ImageData::Color(img) = &d.image;
                    img.size == [80, 60] && img.pixels[0] == Color32::from_rgb(20, 8, 7)
                })
                .expect("discarded upload")
                .0;
            assert!(
                !out.shapes.iter().any(
                    |s| matches!(&s.shape, egui::Shape::Mesh(mesh) if mesh.texture_id == hidden)
                )
            );
            app.ws.focus(pane);
        }
        let shown = frame(&mut app, &ctx, 0.4, stale);
        assert!(image_rect(&shown).contains(pos));
        assert_no_input(&cmd, pane);

        // Ordinary updates to the same image must not eat the next click.
        paint(&next, 42);
        frame(&mut app, &ctx, 0.5, click());
        let buttons: Vec<_> = drain_input(&cmd, pane)
            .into_iter()
            .filter_map(|input| match input {
                Input::Button { down, .. } => Some(down),
                _ => None,
            })
            .collect();
        assert_eq!(buttons, [true, false]);
    }
}

#[test]
fn rdp_retry_drops_old_picture_and_reading_before_new_screen() {
    use ptsr_model::rdp::metrics::Reading;
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    let state = |stage| {
        tx.send(Event::State {
            pane,
            stage,
            message: String::new(),
        })
        .unwrap();
    };
    let publish = |red| {
        let screen = Screen::default();
        assert!(screen.update(640, 360, &[red, 8, 7, 255].repeat(640 * 360)));
        tx.send(Event::RdpScreen { pane, screen }).unwrap();
    };
    state(Stage::Connected);
    publish(9);
    tx.send(Event::RdpMetrics {
        pane,
        reading: Reading {
            fps: Some(5.0),
            latency_ms: Some(334),
            frames: 23,
        },
    })
    .unwrap();
    let old = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&old, "5.0 кадра/с · ввод → кадр 334 мс"));

    // Connected and RdpScreen are separate events. A paint may split them.
    state(Stage::Connecting);
    state(Stage::Connected);
    let gap = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(!has_text(&gap, "334 мс"));
    assert!(!has_text(&gap, "5.0 кадра/с"));
    assert!(has_text(&gap, "Ожидание изображения…"));
    publish(20);
    let fresh = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(has_text(&fresh, "Задержка и кадры: не измерено"));
}

#[test]
fn stop_rdp_drive_waits_for_the_worker_and_targets_one_pane() {
    use ptsr_model::rdp::DriveAccess::{ReadOnlyFolder, SingleFile, WritableFolder};
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let mut ids = Vec::new();
    for access in [ReadOnlyFolder, SingleFile, WritableFolder] {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        ids.push(pane);
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap();
        tx.send(Event::RdpDriveAccess {
            pane,
            access: Some(access),
        })
        .unwrap();
    }
    let stop = "Отключить P:";
    for (i, &pane) in ids.iter().enumerate().rev() {
        app.ws.focus(pane);
        let t = (ids.len() - i) as f64;
        let pos = label(&frame(&mut app, &ctx, t, vec![]), stop);
        cmd.try_iter().for_each(drop);
        click_at(&mut app, &ctx, t + 0.3, pos);
        let sent: Vec<_> = cmd.try_iter().collect();
        assert!(matches!(sent.as_slice(), [Command::StopRdpDrive { pane: id }] if *id == pane));
        assert!(has_text(&frame(&mut app, &ctx, t + 0.5, vec![]), stop));
        tx.send(Event::RdpDriveAccess { pane, access: None })
            .unwrap();
        assert!(!has_text(&frame(&mut app, &ctx, t + 0.7, vec![]), stop));
    }
}

#[test]
fn stop_rdp_text_waits_for_the_worker_and_targets_one_pane() {
    use ptsr_model::rdp::clipboard::Policy;
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let both = Policy {
        to_remote: true,
        to_local: true,
    };
    let mut ids = Vec::new();
    for _ in 0..2 {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        ids.push(pane);
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap();
        tx.send(Event::RdpTextAccess {
            pane,
            policy: both,
            ready: true,
        })
        .unwrap();
    }
    let out = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&out, "Буфер сейчас: оба направления"));
    let stop = "Остановить обмен текстом";
    let pos = label(&out, stop);
    cmd.try_iter().for_each(drop);
    click_at(&mut app, &ctx, 0.4, pos);
    let stops: Vec<_> = cmd
        .try_iter()
        .filter_map(|cmd| match cmd {
            Command::StopRdpText { pane } => Some(pane),
            _ => None,
        })
        .collect();
    assert_eq!(stops, [ids[1]]);
    assert!(has_text(
        &frame(&mut app, &ctx, 0.6, vec![]),
        "Буфер сейчас: оба направления"
    ));
    tx.send(Event::RdpTextAccess {
        pane: ids[1],
        policy: Policy::default(),
        ready: false,
    })
    .unwrap();
    let off = frame(&mut app, &ctx, 0.8, vec![]);
    assert!(has_text(&off, "Буфер сейчас: выключен") && !has_text(&off, stop));
    app.ws.focus(ids[0]);
    let other = frame(&mut app, &ctx, 1.0, vec![]);
    assert!(has_text(&other, "Буфер сейчас: оба направления") && has_text(&other, stop));
}

#[test]
fn d2_stop_waits_for_confirmation_only_on_selected_tab() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let mut panes = Vec::new();
    for _ in 0..2 {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        panes.push(pane);
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap();
        tx.send(Event::RdpDriveAccess {
            pane,
            access: Some(ptsr_model::rdp::DriveAccess::SingleFile),
        })
        .unwrap();
    }
    let out = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.4, label(&out, "Отключить P:"));
    assert!(
        cmd.try_iter()
            .any(|c| matches!(c, Command::StopRdpDrive { pane } if pane == panes[1]))
    );
    let pending = "Отключение P: не подтверждено";
    assert!(has_text(&frame(&mut app, &ctx, 0.6, vec![]), pending));
    app.ws.focus(panes[0]);
    assert!(!has_text(&frame(&mut app, &ctx, 0.8, vec![]), pending));
    app.ws.focus(panes[1]);
    tx.send(Event::RdpDriveAccess {
        pane: panes[1],
        access: None,
    })
    .unwrap();
    assert!(!has_text(&frame(&mut app, &ctx, 1.0, vec![]), pending));
}

#[test]
fn stop_rdp_text_busy_leaves_the_live_status_and_button() {
    use ptsr_model::command_queue;
    let (source, ctx, _events, _cmd) = fixture_rdp();
    let (tx, queue) = command_queue::channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.event(Event::Snapshot(source.ws.snapshot.clone()));
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    let _ = queue.recv();
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.event(Event::RdpScreen {
        pane,
        screen: Screen::default(),
    });
    app.ws.event(Event::RdpTextAccess {
        pane,
        policy: ptsr_model::rdp::clipboard::Policy {
            to_local: true,
            to_remote: false,
        },
        ready: false,
    });
    let stop = "Остановить обмен текстом";
    let pos = label(&frame(&mut app, &ctx, 0.1, vec![]), stop);
    let _ = app.ws.send(Command::AddFolder("busy".into()));
    app.ws.notice.clear();
    click_at(&mut app, &ctx, 0.4, pos);
    assert!(app.ws.notice.contains("Служба занята"));
    let out = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(has_text(&out, stop) && has_text(&out, "Буфер сейчас: ожидание канала"));
    app.ws.event(Event::RdpDriveAccess {
        pane,
        access: Some(ptsr_model::rdp::DriveAccess::SingleFile),
    });
    let stop = "Отключить P:";
    let pos = label(&frame(&mut app, &ctx, 0.9, vec![]), stop);
    app.ws.notice.clear();
    click_at(&mut app, &ctx, 1.2, pos);
    assert!(app.ws.notice.contains("Служба занята"));
    let out = frame(&mut app, &ctx, 1.4, vec![]);
    assert!(has_text(&out, stop) && has_text(&out, "Сейчас P: один файл, только чтение"));
}

#[test]
fn live_text_access_follows_each_screen_not_the_saved_profile() {
    use ptsr_model::rdp::clipboard::Policy;
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    let state = |pane, stage| {
        tx.send(Event::State {
            pane,
            stage,
            message: String::new(),
        })
        .unwrap()
    };
    let screen = |pane| {
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap()
    };
    let access = |pane, policy, ready| {
        tx.send(Event::RdpTextAccess {
            pane,
            policy,
            ready,
        })
        .unwrap()
    };
    let both = Policy {
        to_remote: true,
        to_local: true,
    };
    let one = Policy {
        to_remote: false,
        to_local: true,
    };
    let check = |app: &mut PtsrApp, time, expected: &[&str]| {
        let out = frame(app, &ctx, time, vec![]);
        let text = inspect(&out).0;
        let labels: Vec<_> = text
            .iter()
            .map(|(s, _)| s.as_str())
            .filter(|s| s.starts_with("Буфер сейчас:"))
            .collect();
        assert_eq!(labels, expected);
    };
    app.ws
        .snapshot
        .profiles
        .last_mut()
        .unwrap()
        .rdp_options
        .clipboard = both;
    app.pick_profile("rdp", true);
    let a = app.ws.active.unwrap();
    state(a, Stage::Connected);
    screen(a);
    access(a, both, true);
    let mut snapshot = app.ws.snapshot.clone();
    snapshot.profiles.last_mut().unwrap().rdp_options.clipboard = one;
    tx.send(Event::Snapshot(snapshot)).unwrap();
    check(&mut app, 0.1, &["Буфер сейчас: оба направления"]);
    app.pick_profile("rdp", true);
    let b = app.ws.active.unwrap();
    assert_ne!(a, b);
    state(b, Stage::Connected);
    screen(b);
    access(b, one, false);
    check(&mut app, 0.2, &["Буфер сейчас: ожидание канала"]);
    access(b, one, true);
    check(&mut app, 0.3, &["Буфер сейчас: только из сеанса"]);
    app.ws.focus(a);
    check(&mut app, 0.4, &["Буфер сейчас: оба направления"]);
    state(a, Stage::Connecting);
    state(a, Stage::Connected);
    access(a, both, true);
    check(&mut app, 0.5, &[]);
    screen(a);
    access(a, Policy::default(), false);
    check(&mut app, 0.6, &["Буфер сейчас: выключен"]);
    app.ws.focus(b);
    check(&mut app, 0.7, &["Буфер сейчас: только из сеанса"]);
}

#[test]
fn center_stop_drives_freezes_panes_and_modes_and_counts_only_acks() {
    use super::tests::click_text;
    use ptsr_model::rdp::DriveAccess::{ReadOnlyFolder, SingleFile, WritableFolder};
    let (mut app, ctx, tx, commands) = fixture_rdp();
    let drive = |pane, access| tx.send(Event::RdpDriveAccess { pane, access }).unwrap();
    let [a, b, c] = [Some(WritableFolder), Some(ReadOnlyFolder), None].map(|access| {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap();
        drive(pane, access);
        pane
    });
    open_empty_security_overview(&mut app, &ctx, &tx, &commands);
    let stop = "Отключить P: во всех панелях…";
    let confirm = "Подтвердить отключение P:";
    let counts = "Папка с записью: 1 · Только чтение: 1 · Один файл: 0";
    click_text(&mut app, &ctx, 1., stop);
    let preview = frame(&mut app, &ctx, 1.1, vec![]);
    label(&preview, "Панелей для отключения: 2");
    label(&preview, counts);
    click_text(&mut app, &ctx, 1.4, "Отмена");
    assert_no_overview_requests(&commands);
    for (i, mode) in [ReadOnlyFolder, WritableFolder].into_iter().enumerate() {
        let t = 2. + i as f64;
        click_text(&mut app, &ctx, t, stop);
        let pos = label(&frame(&mut app, &ctx, t + 0.1, vec![]), confirm);
        if i == 0 {
            drive(b, None);
            drive(c, Some(mode));
        } else {
            drive(a, Some(ReadOnlyFolder));
            drive(c, Some(mode));
        }
        click_at(&mut app, &ctx, t + 0.4, pos);
        let changed = frame(&mut app, &ctx, t + 0.5, vec![]);
        label(&changed, counts);
        label(
            &changed,
            "Панели или права изменились. Проверьте список заново.",
        );
        assert_no_overview_requests(&commands);
        click_text(&mut app, &ctx, t + 0.8, "Отмена");
    }
    drive(c, Some(SingleFile));
    click_text(&mut app, &ctx, 4.2, stop);
    app.ws.tabs.swap(0, 2);
    click_text(&mut app, &ctx, 4.6, confirm);
    let sent: Vec<_> = commands.try_iter().collect();
    assert!(
        matches!(&sent[..],[Command::StopRdpDrive{pane:x},Command::StopRdpDrive{pane:y}] if (*x,*y)==(a,c))
    );
    label(
        &frame(&mut app, &ctx, 4.9, vec![]),
        "Папка с записью: 0 · Только чтение: 1 · Один файл: 1",
    );
    drive(c, None);
    label(
        &frame(&mut app, &ctx, 5.2, vec![]),
        "Папка с записью: 0 · Только чтение: 1 · Один файл: 0",
    );
    drive(a, None);
    let done = frame(&mut app, &ctx, 5.5, vec![]);
    label(
        &done,
        "Папка с записью: 0 · Только чтение: 0 · Один файл: 0",
    );
    assert!(!has_text(&done, stop));
    assert_no_overview_requests(&commands);
}

#[test]
fn center_stop_text_checks_panes_directions_and_readiness_before_sending() {
    use super::tests::click_text;
    use ptsr_model::rdp::clipboard::Policy;
    let (mut app, ctx, tx, commands) = fixture_rdp();
    let access = |pane, policy, ready| {
        tx.send(Event::RdpTextAccess {
            pane,
            policy,
            ready,
        })
        .unwrap()
    };
    let send = Policy {
        to_remote: true,
        to_local: false,
    };
    let receive = Policy {
        to_remote: false,
        to_local: true,
    };
    let off = Policy::default();
    let [a, b, c] = [send, receive, off].map(|policy| {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap();
        access(pane, policy, policy.advertised());
        pane
    });
    tx.send(Event::RdpDriveAccess {
        pane: a,
        access: Some(ptsr_model::rdp::DriveAccess::SingleFile),
    })
    .unwrap();
    open_empty_security_overview(&mut app, &ctx, &tx, &commands);
    let stop = "Остановить обмен текстом во всех панелях…";
    let confirm = "Подтвердить остановку обмена";
    let counts = "На сервер: 1 · С сервера: 1 · Ожидают канала: 0";
    click_text(&mut app, &ctx, 1., stop);
    label(
        &frame(&mut app, &ctx, 1.1, vec![]),
        "Панелей для остановки обмена: 2",
    );
    click_text(&mut app, &ctx, 1.4, "Отмена");
    assert_no_overview_requests(&commands);
    for i in 0..3 {
        let t = 2. + i as f64;
        click_text(&mut app, &ctx, t, stop);
        let out = frame(&mut app, &ctx, t + 0.1, vec![]);
        label(&out, counts);
        let pos = label(&out, confirm);
        match i {
            0 => {
                access(b, off, false);
                access(c, receive, true);
            }
            1 => {
                access(a, receive, true);
                access(c, send, true);
            }
            _ => access(c, send, false),
        }
        click_at(&mut app, &ctx, t + 0.4, pos);
        let changed = frame(&mut app, &ctx, t + 0.5, vec![]);
        label(
            &changed,
            if i == 2 {
                "На сервер: 0 · С сервера: 1 · Ожидают канала: 1"
            } else {
                counts
            },
        );
        label(
            &changed,
            "Панели или права изменились. Проверьте список заново.",
        );
        assert_no_overview_requests(&commands);
        click_text(&mut app, &ctx, t + 0.8, "Отмена");
    }
    click_text(&mut app, &ctx, 5.2, stop);
    app.ws.tabs.swap(0, 2);
    click_text(&mut app, &ctx, 5.6, confirm);
    let sent: Vec<_> = commands.try_iter().collect();
    assert!(
        matches!(&sent[..],[Command::StopRdpText{pane:x},Command::StopRdpText{pane:y}] if (*x,*y)==(a,c))
    );
    label(
        &frame(&mut app, &ctx, 5.8, vec![]),
        "На сервер: 0 · С сервера: 1 · Ожидают канала: 1",
    );
    access(a, off, false);
    label(
        &frame(&mut app, &ctx, 6., vec![]),
        "На сервер: 0 · С сервера: 0 · Ожидают канала: 1",
    );
    access(c, off, false);
    let done = frame(&mut app, &ctx, 6.2, vec![]);
    label(&done, "На сервер: 0 · С сервера: 0 · Ожидают канала: 0");
    label(
        &done,
        "Папка с записью: 0 · Только чтение: 0 · Один файл: 1",
    );
    assert!(!has_text(&done, stop));
    assert_no_overview_requests(&commands);
}

#[test]
fn center_stop_drives_partial_queue_does_not_clear_access() {
    partial_stop_queue(false);
}

#[test]
fn center_stop_text_partial_queue_does_not_clear_access() {
    partial_stop_queue(true);
}

fn partial_stop_queue(text: bool) {
    use super::tests::click_text;
    use ptsr_model::command_queue::{Delivery, channel};
    let (source, ctx, _events, _cmd) = fixture_rdp();
    let (tx, queue) = channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.event(Event::Snapshot(source.ws.snapshot.clone()));
    let [a, _b] = std::array::from_fn(|_| {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        assert!(matches!(
            queue.recv(),
            Delivery::Command(Command::ConnectChecked { .. })
        ));
        app.ws.event(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        });
        app.ws.event(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        });
        app.ws.event(Event::RdpDriveAccess {
            pane,
            access: Some(ptsr_model::rdp::DriveAccess::WritableFolder),
        });
        app.ws.event(Event::RdpTextAccess {
            pane,
            policy: ptsr_model::rdp::clipboard::Policy {
                to_remote: true,
                to_local: true,
            },
            ready: true,
        });
        pane
    });
    let (start, confirm) = if text {
        (
            "Остановить обмен текстом во всех панелях…",
            "Подтвердить остановку обмена",
        )
    } else {
        ("Отключить P: во всех панелях…", "Подтвердить отключение P:")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    click_text(&mut app, &ctx, 0.5, "Безопасность…");
    for i in 0..2 {
        let t = 1. + i as f64;
        click_text(&mut app, &ctx, t, start);
        click_text(&mut app, &ctx, t + 0.4, confirm);
        let out = frame(&mut app, &ctx, t + 0.6, vec![]);
        label(&out, "Папка с записью: 2 · Только чтение: 0 · Один файл: 0");
        label(&out, "На сервер: 2 · С сервера: 2 · Ожидают канала: 0");
        label(
            &out,
            &format!("Не отправлено: {}. Проверьте доступ и повторите.", 2 - i),
        );
        if i == 0 {
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::ReadSecurityOverview { .. })
            ));
        } else if text {
            assert!(
                matches!(queue.recv(),Delivery::Command(Command::StopRdpText{pane}) if pane==a)
            );
        } else {
            assert!(
                matches!(queue.recv(),Delivery::Command(Command::StopRdpDrive{pane}) if pane==a)
            );
        }
    }
    if text {
        app.ws.event(Event::RdpTextAccess {
            pane: a,
            policy: Default::default(),
            ready: false,
        });
        let out = frame(&mut app, &ctx, 3., vec![]);
        label(&out, "На сервер: 1 · С сервера: 1 · Ожидают канала: 0");
        label(&out, "Папка с записью: 2 · Только чтение: 0 · Один файл: 0");
    } else {
        app.ws.event(Event::RdpDriveAccess {
            pane: a,
            access: None,
        });
        let out = frame(&mut app, &ctx, 3., vec![]);
        label(&out, "Папка с записью: 1 · Только чтение: 0 · Один файл: 0");
        label(&out, "На сервер: 2 · С сервера: 2 · Ожидают канала: 0");
    }
}

#[test]
fn security_drive_unknown_is_not_a_confirmed_absence() {
    use super::tests::click_text;
    use ptsr_model::rdp::DriveAccess::SingleFile;

    for lang in [Language::Ru, Language::En] {
        let (mut app, ctx, tx, commands) = fixture_rdp();
        app.ws.snapshot.settings.language = lang;
        let state = |pane, stage| {
            tx.send(Event::State {
                pane,
                stage,
                message: String::new(),
            })
            .unwrap();
        };
        let attach = |pane, screen| tx.send(Event::RdpScreen { pane, screen }).unwrap();
        let drive = |pane, access| tx.send(Event::RdpDriveAccess { pane, access }).unwrap();
        let [a, b] = std::array::from_fn(|_| {
            app.pick_profile("rdp", true);
            let id = app.ws.active.unwrap();
            state(id, Stage::Connected);
            drive(id, None); // Before attachment: not evidence for the next screen.
            attach(id, Screen::default());
            id
        });
        assert_ne!(a, b);
        drive(b, None);
        frame(&mut app, &ctx, 0.1, vec![]);
        commands.try_iter().for_each(drop);
        click_text(&mut app, &ctx, 0.5, lang.text("Безопасность…", "Security…"));
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::ReadSecurityOverview { .. })
        ));
        let unknown = lang.text("Нет данных о P:", "P: status unknown:");
        let absent = lang.text("Без доступа к P:", "No P: access:");
        let stop = lang.text(
            "Отключить P: во всех панелях…",
            "Disconnect P: in all panes…",
        );
        let check = |out: &FullOutput, missing, off, active| {
            for (name, count) in [(unknown, missing), (absent, off)] {
                if count == 0 {
                    assert!(!has_text(out, name));
                } else {
                    label(out, &format!("{name} {count}"));
                }
            }
            assert_eq!(node(out, stop).is_some(), active);
            assert_no_overview_requests(&commands);
        };
        check(&frame(&mut app, &ctx, 0.8, vec![]), 1, 1, false);
        drive(a, None);
        check(&frame(&mut app, &ctx, 1., vec![]), 0, 2, false);
        let next = Screen::default();
        attach(a, next.clone());
        check(&frame(&mut app, &ctx, 1.2, vec![]), 1, 1, false);
        drive(a, None);
        attach(a, next);
        check(&frame(&mut app, &ctx, 1.4, vec![]), 0, 2, false);
        state(a, Stage::Connecting);
        state(a, Stage::Connected);
        drive(b, Some(SingleFile));
        check(&frame(&mut app, &ctx, 1.6, vec![]), 1, 0, true);
        click_text(&mut app, &ctx, 2., stop);
        assert_no_overview_requests(&commands);
        click_text(
            &mut app,
            &ctx,
            2.4,
            lang.text("Подтвердить отключение P:", "Confirm disconnecting P:"),
        );
        assert!(matches!(commands.try_recv(), Ok(Command::StopRdpDrive { pane }) if pane == b));
        check(&frame(&mut app, &ctx, 2.6, vec![]), 1, 0, true);
        drive(b, None);
        check(&frame(&mut app, &ctx, 2.8, vec![]), 1, 1, false);
        state(a, Stage::Closed);
        check(&frame(&mut app, &ctx, 3., vec![]), 0, 1, false);
    }
}

#[test]
fn security_counts_live_panes_even_when_the_saved_profile_is_the_same() {
    use ptsr_model::rdp::DriveAccess::{ReadOnlyFolder, SingleFile, WritableFolder};
    let (mut app, ctx, tx, commands) = fixture_rdp();
    let drive = |pane, access| tx.send(Event::RdpDriveAccess { pane, access }).unwrap();
    let screen = |pane| {
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap()
    };
    let state = |pane, stage| {
        tx.send(Event::State {
            pane,
            stage,
            message: String::new(),
        })
        .unwrap()
    };
    let [a, b, c] = [WritableFolder, ReadOnlyFolder, SingleFile].map(|mode| {
        app.pick_profile("rdp", true);
        let id = app.ws.active.unwrap();
        state(id, Stage::Connected);
        drive(id, Some(mode)); // No screen yet: this must not be latched.
        id
    });
    assert!(a != b && b != c && c != a);
    app.ws.focus(a);
    open_empty_security_overview(&mut app, &ctx, &tx, &commands);
    let mut time = 0.7;
    let mut check = |app: &mut PtsrApp, w, ro, f| {
        time += 0.1;
        let out = frame(app, &ctx, time, vec![]);
        label(&out, "Папки с записью: 0");
        label(
            &out,
            &format!("Папка с записью: {w} · Только чтение: {ro} · Один файл: {f}"),
        );
        assert_no_overview_requests(&commands);
    };
    check(&mut app, 0, 0, 0);
    screen(a);
    check(&mut app, 0, 0, 0);
    drive(a, Some(WritableFolder));
    check(&mut app, 1, 0, 0);
    screen(b);
    drive(b, Some(ReadOnlyFolder));
    check(&mut app, 1, 1, 0);
    screen(c);
    drive(c, Some(SingleFile));
    check(&mut app, 1, 1, 1);
    drive(c, Some(SingleFile));
    app.ws.focus(b);
    check(&mut app, 1, 1, 1);
    drive(a, None);
    check(&mut app, 0, 1, 1);
    app.ws.close(b);
    check(&mut app, 0, 0, 1);
    drive(a, Some(SingleFile));
    check(&mut app, 0, 0, 2);
    state(c, Stage::Closed);
    check(&mut app, 0, 0, 1);
    app.ws.close(a);
    check(&mut app, 0, 0, 0);
}

fn open_empty_security_overview(
    app: &mut PtsrApp,
    ctx: &egui::Context,
    tx: &Sender<Event>,
    commands: &Receiver<Command>,
) {
    frame(app, ctx, 0.1, vec![]);
    super::tests::click_text(app, ctx, 0.5, "Безопасность…");
    let requests: Vec<_> = commands
        .try_iter()
        .filter_map(|cmd| match cmd {
            Command::ReadSecurityOverview { request } => Some(request),
            _ => None,
        })
        .collect();
    let [request] = requests[..] else {
        panic!("expected one overview")
    };
    tx.send(Event::SecurityOverview {
        request,
        overview: Some(ptsr_model::SecurityOverview {
            ssh_pins: 0,
            rdp_pins: 0,
            drives: Default::default(),
            to_remote: 0,
            to_local: 0,
            drafts_used: Some(0),
        }),
    })
    .unwrap();
    frame(app, ctx, 0.6, vec![]);
}

fn assert_no_overview_requests(commands: &Receiver<Command>) {
    assert!(commands.try_iter().all(|cmd| matches!(
        cmd,
        Command::Close(_) | Command::SaveLayout { .. } | Command::RdpResize { .. }
    )));
}

#[test]
fn security_counts_text_directions_and_waiting_per_connected_pane() {
    use ptsr_model::rdp::clipboard::Policy;
    let (mut app, ctx, tx, commands) = fixture_rdp();
    let text = |pane, to_remote, to_local, ready| {
        tx.send(Event::RdpTextAccess {
            pane,
            policy: Policy {
                to_remote,
                to_local,
            },
            ready,
        })
        .unwrap();
    };
    let [a, b, c] = std::array::from_fn(|_| {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        text(pane, true, true, true); // No screen yet.
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap();
        pane
    });
    app.ws.focus(a);
    open_empty_security_overview(&mut app, &ctx, &tx, &commands);
    let mut time = 0.7;
    let mut check = |app: &mut PtsrApp, send, receive, waiting| {
        time += 0.1;
        let out = frame(app, &ctx, time, vec![]);
        label(&out, "На сервер: 0");
        label(&out, "С сервера: 0");
        label(
            &out,
            &format!("На сервер: {send} · С сервера: {receive} · Ожидают канала: {waiting}"),
        );
        assert_no_overview_requests(&commands);
    };
    check(&mut app, 0, 0, 0);
    text(a, true, true, true);
    text(b, true, false, true);
    text(c, false, true, false);
    check(&mut app, 2, 1, 1);
    text(a, true, true, true);
    check(&mut app, 2, 1, 1);
    app.ws.focus(b);
    check(&mut app, 2, 1, 1);
    text(a, true, true, false);
    check(&mut app, 1, 0, 2);
    text(a, false, false, false);
    check(&mut app, 1, 0, 1);
    text(c, false, true, true);
    check(&mut app, 1, 1, 0);
    app.ws.close(b);
    check(&mut app, 0, 1, 0);
    tx.send(Event::State {
        pane: c,
        stage: Stage::Closed,
        message: String::new(),
    })
    .unwrap();
    check(&mut app, 0, 0, 0);
}

#[test]
fn live_drive_access_belongs_to_one_desktop_not_its_profile_or_message() {
    use ptsr_model::rdp::DriveAccess::{ReadOnlyFolder, SingleFile, WritableFolder};
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    let state = |pane, stage| {
        tx.send(Event::State {
            pane,
            stage,
            message: String::new(),
        })
        .unwrap()
    };
    let screen = |pane| {
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap()
    };
    let drive = |pane, access| tx.send(Event::RdpDriveAccess { pane, access }).unwrap();
    app.pick_profile("rdp", true);
    let a = app.ws.active.unwrap();
    state(a, Stage::Connected);
    screen(a);
    drive(a, Some(WritableFolder));
    tx.send(Event::RdpMessage {
        pane: a,
        message: "Display Control".into(),
    })
    .unwrap();
    let rw = "Сейчас P: папка, чтение и запись";
    let ro = "Сейчас P: папка, только чтение";
    let file = "Сейчас P: один файл, только чтение";
    let first = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&first, rw) && has_text(&first, "Display Control"));
    app.pick_profile("rdp", true);
    let b = app.ws.active.unwrap();
    assert_ne!(a, b);
    state(b, Stage::Connected);
    screen(b);
    drive(b, Some(SingleFile));
    let second = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&second, file) && !has_text(&second, rw));
    app.ws.focus(a);
    let back = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(has_text(&back, rw) && !has_text(&back, file));
    drive(a, None);
    assert!(!has_text(&frame(&mut app, &ctx, 0.4, vec![]), "Сейчас P:"));
    drive(a, Some(ReadOnlyFolder));
    assert!(has_text(&frame(&mut app, &ctx, 0.5, vec![]), ro));
    state(a, Stage::Connecting);
    drive(a, Some(WritableFolder));
    state(a, Stage::Connected);
    drive(a, Some(WritableFolder));
    assert!(!has_text(&frame(&mut app, &ctx, 0.6, vec![]), "Сейчас P:"));
    screen(a);
    assert!(!has_text(&frame(&mut app, &ctx, 0.7, vec![]), "Сейчас P:"));
    app.ws.focus(b);
    assert!(has_text(&frame(&mut app, &ctx, 0.8, vec![]), file));
}

#[test]
fn rdp132_panel_distinguishes_profile_from_received_pixels_across_reconnect() {
    for (lang, source, image) in [
        (Language::Ru, "Старт: профиль", "Кадр:"),
        (Language::En, "Start: profile", "Frame:"),
    ] {
        let (mut app, ctx, tx, _cmd) = fixture_rdp();
        app.ws.snapshot.settings.language = lang;
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        let state = |stage| {
            tx.send(Event::State {
                pane,
                stage,
                message: String::new(),
            })
            .unwrap()
        };
        state(Stage::Connected);
        let initial = frame(&mut app, &ctx, 0.1, vec![]);
        assert!(has_text(&initial, source));
        assert!(!has_text(&initial, &format!("{image} 1024×768")));
        let screen = Screen::default();
        tx.send(Event::RdpScreen {
            pane,
            screen: screen.clone(),
        })
        .unwrap();
        for (i, (w, h)) in [(800, 600), (640, 480)].into_iter().enumerate() {
            assert!(screen.update(
                w,
                h,
                &[11, 12, 13, 255].repeat(usize::from(w) * usize::from(h))
            ));
            let time = 0.2 + i as f64;
            frame(&mut app, &ctx, time, vec![]);
            let drawn = frame(&mut app, &ctx, time + 0.05, vec![]);
            assert!(has_text(&drawn, source));
            assert!(has_text(&drawn, &format!("{image} {w}×{h}")));
            if i == 1 {
                assert!(!has_text(&drawn, "800×600"));
            }
        }
        state(Stage::Connecting);
        state(Stage::Connected);
        let next = frame(&mut app, &ctx, 2.5, vec![]);
        assert!(has_text(&next, source));
        assert!(!has_text(&next, "640×480"));
    }
}

#[test]
fn the_pane_shows_measured_rate_and_latency_after_they_are_measured() {
    use ptsr_model::rdp::metrics::Reading;
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    let screen = Screen::default();
    assert!(screen.update(80, 60, &[9, 8, 7, 255].repeat(80 * 60)));
    tx.send(Event::RdpScreen { pane, screen }).unwrap();
    let before = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(
        has_text(&before, "Задержка и кадры: не измерено"),
        "no number is shown before anything was measured"
    );
    tx.send(Event::RdpMetrics {
        pane,
        reading: Reading {
            fps: Some(24.0),
            latency_ms: Some(41),
            frames: 120,
        },
    })
    .unwrap();
    let after = frame(&mut app, &ctx, 1.2, vec![]);
    assert!(has_text(&after, "24.0 кадра/с"), "measured rate is shown");
    assert!(
        has_text(&after, "ввод → кадр 41 мс"),
        "measured latency is shown"
    );
    assert!(
        !has_text(&after, "Задержка и кадры: не измерено"),
        "the placeholder does not stay once numbers exist"
    );
    // A frame-only update must not invent a fresh latency: only a frame that
    // follows an input can be measured as one.
    tx.send(Event::RdpMetrics {
        pane,
        reading: Reading {
            fps: Some(24.0),
            latency_ms: Some(41),
            frames: 121,
        },
    })
    .unwrap();
    let later = frame(&mut app, &ctx, 2.2, vec![]);
    assert!(has_text(&later, "ввод → кадр 41 мс"));
    tx.send(Event::RdpMetrics {
        pane,
        reading: Reading {
            fps: None,
            latency_ms: Some(41),
            frames: 121,
        },
    })
    .unwrap();
    let idle = frame(&mut app, &ctx, 5.2, vec![]);
    assert!(has_text(&idle, "кадров/с не измерено"));
    assert!(has_text(&idle, "ввод → кадр 41 мс"));
    assert!(!has_text(&idle, "24.0 кадра/с"));
    tx.send(Event::RdpMetrics {
        pane,
        reading: Reading {
            frames: 122,
            ..Reading::default()
        },
    })
    .unwrap();
    let unmeasured = frame(&mut app, &ctx, 6.2, vec![]);
    assert!(has_text(&unmeasured, "Всего кадров: 122"));
    assert!(!has_text(&unmeasured, "мало для оценки"));
    assert!(!has_text(&unmeasured, "ввод → кадр 41 мс"));
}

#[test]
fn grant_busy_queue_requires_explicit_retry_and_never_replays_a_revoke() {
    use ptsr_model::command_queue::{self, Delivery};
    let (fixture, ctx, _events, _cmd) = fixture_rdp();
    let (tx, commands) = command_queue::channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws.event(Event::Snapshot(fixture.ws.snapshot.clone()));
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let fill = |app: &mut PtsrApp| assert!(app.ws.send(Command::AddFolder("busy".into())));
    let drain = || {
        assert!(matches!(
            commands.recv(),
            Delivery::Command(Command::AddFolder(_))
        ))
    };
    fill(&mut app);
    frame(&mut app, &ctx, 0.1, vec![]);
    super::tests::click_text(&mut app, &ctx, 0.3, "Локальная папка");
    let shot = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&shot, "Запрос папки не отправлен"));
    assert!(!has_text(&shot, "Чтение согласия"));
    assert!(!has_text(&shot, "Диск не передаётся"));
    drain();
    for t in [0.5, 0.6, 0.7] {
        let shot = frame(&mut app, &ctx, t, vec![]);
        assert!(has_text(&shot, "Запрос папки не отправлен"));
        assert!(app.ws.share.pending_id().is_none());
    }
    fill(&mut app);
    drain();
    super::tests::click_text(&mut app, &ctx, 0.9, "Обновить");
    frame(&mut app, &ctx, 1.0, vec![]);
    let request = app.ws.share.pending_id().expect("explicit read");
    assert!(
        matches!(commands.recv(), Delivery::Command(Command::RdpShareStatus { request: r, .. }) if r == request)
    );
    app.ws.event(Event::RdpShare {
        request,
        profile: "rdp".into(),
        root: Some("known-folder".into()),
        error: None,
    });
    let confirmed = frame(&mut app, &ctx, 1.1, vec![]);
    assert!(!has_text(&confirmed, "Запрос папки не отправлен"));
    assert!(has_text(&confirmed, "known-folder"));
    fill(&mut app);
    super::tests::click_text(&mut app, &ctx, 1.3, "Отозвать");
    drain();
    for t in [1.4, 1.5, 1.6] {
        let shot = frame(&mut app, &ctx, t, vec![]);
        assert!(has_text(&shot, "Изменение не отправлено"));
        assert!(has_text(&shot, "known-folder"));
        assert!(app.ws.share.pending_id().is_none());
    }
    fill(&mut app);
    drain();
}

#[test]
fn grant_timeout_shows_unknown_and_refresh_recovers_without_claiming_a_revoke() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.1, vec![]);
    super::tests::click_text(&mut app, &ctx, 0.3, "Локальная папка");
    cmd.try_iter().for_each(drop);
    let late = || std::time::Instant::now() + std::time::Duration::from_secs(60);
    assert!(app.ws.expire_share(late()));
    let shot = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(!has_text(&shot, "Диск не передаётся"));
    assert!(has_text(&shot, "Статус папки неизвестен"));
    super::tests::click_text(&mut app, &ctx, 0.6, "Обновить");
    frame(&mut app, &ctx, 0.7, vec![]);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some("last-fixture".into()),
        error: None,
    })
    .unwrap();
    let shot = frame(&mut app, &ctx, 0.8, vec![]);
    assert!(has_text(&shot, "Диск P:"));
    assert!(!has_text(&shot, "в другом окне"));
    super::tests::click_text(&mut app, &ctx, 1.0, "Отозвать");
    assert!(app.ws.expire_share(late()));
    let shot = frame(&mut app, &ctx, 1.1, vec![]);
    assert!(has_text(&shot, "Последняя известная папка"));
    assert!(has_text(&shot, "last-fixture"));
    assert!(!has_text(&shot, "Диск P:"));
    assert!(!has_text(&shot, "Состояние канала появится"));
}

#[test]
fn read_only_folder_grant_requires_confirmation_before_replacing_access() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.1, vec![]);
    super::tests::click_text(&mut app, &ctx, 0.3, "Локальная папка");
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some("previous-folder".into()),
        error: None,
    })
    .unwrap();
    let shot = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&shot, "Папка (только чтение)"));
    super::tests::click_text(&mut app, &ctx, 0.6, "Папка (только чтение)");
    let shot = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&shot, "Разрешить только чтение"));
    super::tests::click_text(&mut app, &ctx, 0.9, "Отменить выбор папки");
    let shot = frame(&mut app, &ctx, 1.0, vec![]);
    assert!(has_text(&shot, "previous-folder"));
    assert!(!has_text(&shot, "Разрешить только чтение"));
    assert!(cmd.try_iter().next().is_none());
}

#[test]
fn single_file_grant_is_explicit_and_cancel_preserves_the_folder() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.1, vec![]);
    super::tests::click_text(&mut app, &ctx, 0.3, "Локальная папка");
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some("previous-folder".into()),
        error: None,
    })
    .unwrap();
    let shot = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&shot, "Один файл (только чтение)"));
    super::tests::click_text(&mut app, &ctx, 0.6, "Один файл (только чтение)");
    let shot = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&shot, "Разрешить чтение"));
    super::tests::click_text(&mut app, &ctx, 0.9, "Отменить выбор файла");
    let shot = frame(&mut app, &ctx, 1.0, vec![]);
    assert!(has_text(&shot, "previous-folder"));
    assert!(!has_text(&shot, "Разрешить чтение"));
    assert!(cmd.try_iter().next().is_none());
}

#[test]
fn the_grant_page_shows_the_measured_channel_instead_of_the_folder_setting() {
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let mut time = 0.1;
    frame(&mut app, &ctx, time, vec![]);
    time += 0.2;
    let shot = super::tests::click_text(&mut app, &ctx, time, "Локальная папка");
    assert!(
        has_text(&shot, "Чтение согласия"),
        "the page asks the store before claiming anything"
    );
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"));
    assert!(
        has_text(&shot, "Состояние канала появится"),
        "a chosen folder is not a confirmed channel"
    );
    tx.send(Event::RdpDrive {
        profile: "rdp".into(),
        folder: std::path::PathBuf::from("share-fixture"),
        state: Some("wait-capabilities".into()),
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "не подтвердил канал диска"));
    assert!(has_text(&shot, "wait-capabilities"));
    tx.send(Event::RdpDrive {
        profile: "rdp".into(),
        folder: std::path::PathBuf::from("share-fixture"),
        state: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "подтвердил канал диска"));
    assert!(has_text(&shot, "Диск P:"));
    assert!(has_text(&shot, "как диск P:"));
    assert!(
        !has_text(&shot, "wait-capabilities"),
        "an older refusal must not survive the next session"
    );
    // Another profile's verdict belongs to its own page, not this one.
    tx.send(Event::RdpDrive {
        profile: "other".into(),
        folder: std::path::PathBuf::from("share-fixture"),
        state: Some("wait-announce".into()),
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "подтвердил канал диска"));
    assert!(!has_text(&shot, "wait-announce"));
    // A verdict measured with another folder cannot describe this grant, even
    // for the same profile: the page falls back to "not measured yet".
    tx.send(Event::RdpDrive {
        profile: "rdp".into(),
        folder: std::path::PathBuf::from("some-other-folder"),
        state: Some("wait-announce".into()),
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(
        has_text(&shot, "Состояние канала появится"),
        "a folder this page does not show was never measured here"
    );
    assert!(!has_text(&shot, "wait-announce"));
}

/// The revoke on the "Local folder" page, as the user meets it: one click sends
/// one command for the folder that is on screen, the page waits for the store,
/// a refusal keeps the folder with its reason, and a taken revoke leaves no
/// folder and no promise of a channel.
#[test]
fn the_revoke_button_sends_one_command_for_the_folder_and_a_refusal_keeps_it() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let mut time = 0.1;
    frame(&mut app, &ctx, time, vec![]);
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Локальная папка");
    cmd.try_iter().for_each(drop); // the store read the page itself asks for
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"));
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Отозвать");
    let sent: Vec<Command> = cmd.try_iter().collect();
    assert_eq!(sent.len(), 1, "one click, one command");
    match &sent[0] {
        Command::ClearRdpShare { profile, request } => {
            assert_eq!(profile, "rdp");
            assert_eq!(Some(*request), app.ws.share.pending_id());
        }
        _ => panic!("the page sent another command instead of a revoke"),
    }
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(
        has_text(&shot, "Сохранение согласия"),
        "the page waits for the store instead of clearing itself"
    );
    assert!(
        !has_text(&shot, "Чтение согласия"),
        "a revoke is a write, not a read"
    );
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: Some("store is read-only".into()),
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(
        has_text(&shot, "share-fixture"),
        "a refusal keeps the folder"
    );
    assert!(has_text(&shot, "store is read-only"));
    assert!(has_text(&shot, "Без изменений."));
    assert!(has_text(&shot, "Диск P:"));
    assert!(!has_text(&shot, "Статус папки неизвестен"));
    // The same button works again, and this time the store takes the revoke.
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Отозвать");
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: None,
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "Диск не передаётся"));
    assert!(
        !has_text(&shot, "Состояние канала появится"),
        "no folder means no channel to promise"
    );
}

/// A grant can change under an open page. A read that comes back with another
/// folder names the change instead of quietly swapping what is on screen, and a
/// revoke this very page sent is not blamed on another window.
#[test]
fn a_grant_changed_in_another_window_is_named_and_an_own_revoke_is_not() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let mut time = 0.1;
    frame(&mut app, &ctx, time, vec![]);
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Локальная папка");
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"));
    assert!(
        !has_text(&shot, "в другом окне"),
        "a page that saw no change has nothing to explain"
    );
    // Another window revokes the grant; this page only asks again.
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Обновить");
    time += 0.1;
    frame(&mut app, &ctx, time, vec![]);
    let asked: Vec<Command> = cmd.try_iter().collect();
    assert_eq!(asked.len(), 1, "one refresh, one read");
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: None,
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(
        has_text(&shot, "отозвано в другом окне"),
        "a folder that vanished while the page was open is named"
    );
    assert!(has_text(&shot, "Диск не передаётся"));
    // Another window grants a different folder.
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Обновить");
    time += 0.1;
    frame(&mut app, &ctx, time, vec![]);
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("other-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "other-fixture"));
    assert!(
        has_text(&shot, "выдана в другом окне"),
        "a new folder from elsewhere is named too"
    );
    // This page's own revoke is not somebody else's change.
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Отозвать");
    time += 0.1;
    frame(&mut app, &ctx, time, vec![]);
    let sent: Vec<Command> = cmd.try_iter().collect();
    assert_eq!(sent.len(), 1, "one click, one revoke");
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: None,
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "Диск не передаётся"));
    assert!(
        !has_text(&shot, "в другом окне"),
        "a revoke this page sent is not blamed on another window"
    );
}

/// A revoke is not an option while this page's system dialog is still running:
/// the late answer would put the folder back as a fresh write without a new
/// confirmation, so the click produces no command and the page says why.
#[test]
fn the_revoke_is_not_offered_while_the_folder_dialog_is_running() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let mut time = 0.1;
    frame(&mut app, &ctx, time, vec![]);
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Локальная папка");
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"));
    // The dialog counts as running; no window is opened inside the harness.
    match app.dialog.as_mut() {
        Some(Dialog::Profile(form)) => form.pretend_dialog(),
        _ => panic!("the profile dialog must be open"),
    }
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Отозвать");
    let sent: Vec<Command> = cmd.try_iter().collect();
    assert!(
        sent.is_empty(),
        "a revoke must never race the answer of the folder dialog"
    );
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(
        has_text(&shot, "отзыв недоступен"),
        "a grey button is explained instead of staying silent"
    );
    assert!(
        has_text(&shot, "share-fixture"),
        "the folder stays until a real revoke"
    );
}

/// "Refresh" is the only control on the grant page that asks the store again,
/// and that read marks the answer pending: the page drops back to "reading" and
/// the folder picker is disabled. While this page's own system dialog is
/// running, that would hide the very choice being made and make it wait for a
/// second answer — so the click sends no read and the page says why. With no
/// dialog, the same button must still ask exactly once.
#[test]
fn the_refresh_is_not_offered_while_the_folder_dialog_is_running() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    let p = app.ws.snapshot.profiles.last().unwrap().clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    let mut time = 0.1;
    frame(&mut app, &ctx, time, vec![]);
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Локальная папка");
    cmd.try_iter().for_each(drop);
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"));
    // The plain case: one click, one read.
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Обновить");
    time += 0.1;
    frame(&mut app, &ctx, time, vec![]);
    let asked: Vec<Command> = cmd.try_iter().collect();
    assert_eq!(asked.len(), 1, "a refresh must ask the store again");
    match &asked[0] {
        Command::RdpShareStatus { profile, request } => {
            assert_eq!(profile, "rdp");
            assert_eq!(Some(*request), app.ws.share.pending_id());
        }
        _ => panic!("the page sent another command instead of a read"),
    }
    tx.send(Event::RdpShare {
        request: app.ws.share.pending_id().unwrap(),
        profile: "rdp".into(),
        root: Some(std::path::PathBuf::from("share-fixture")),
        error: None,
    })
    .unwrap();
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    assert!(has_text(&shot, "share-fixture"), "the answer came back");
    // The dialog counts as running; no window is opened inside the harness.
    match app.dialog.as_mut() {
        Some(Dialog::Profile(form)) => form.pretend_dialog(),
        _ => panic!("the profile dialog must be open"),
    }
    time += 0.2;
    super::tests::click_text(&mut app, &ctx, time, "Обновить");
    time += 0.1;
    let shot = frame(&mut app, &ctx, time, vec![]);
    let sent: Vec<Command> = cmd.try_iter().collect();
    assert!(
        sent.is_empty(),
        "a read must never race the answer of the folder dialog"
    );
    assert!(
        has_text(&shot, "«Обновить» недоступно"),
        "a grey button is explained instead of staying silent"
    );
    assert!(
        has_text(&shot, "share-fixture"),
        "the folder on screen is not dropped by a refused refresh"
    );
}

fn ended_print(stage: Stage, collect_first: bool, late: bool) {
    use super::tests::click_text;
    use crate::{
        rdp_view::PrintJob,
        state::{Content, RdpOnce},
    };
    let (mut app, ctx, _events, commands) = fixture_rdp();
    let target = app.ws.snapshot.profiles[1].clone();
    let lang = app.ws.snapshot.settings.language;
    app.ws.pick(&target.id);
    app.ws.confirm_rdp_once(target.clone(), RdpOnce::Print);
    let pane = app.ws.active.unwrap();
    let mut opens = commands
        .try_iter()
        .filter(|c| !matches!(c, Command::SaveLayout(_)));
    let Some(Command::ConnectPrintOnce { pane: id, job, .. }) = opens.next() else {
        panic!("missing printer login")
    };
    assert_eq!(id, pane);
    assert!(opens.next().is_none());
    let bytes = [0, 255, 1, 13, 10];
    if !late {
        job.send(bytes.to_vec()).unwrap();
    }
    let pending = |app: &PtsrApp| matches!(&app.ws.tab(pane).unwrap().content,Content::Desktop(d) if d.print.is_some());
    let ready = |app: &PtsrApp| matches!(&app.ws.tab(pane).unwrap().content,Content::Desktop(d) if matches!(&d.print,Some(PrintJob::Ready(v)) if v==&bytes));
    if collect_first {
        frame(&mut app, &ctx, 0.2, vec![]);
        assert!(ready(&app));
    }
    app.ws.event(Event::State {
        pane,
        stage,
        message: String::new(),
    });
    assert_eq!(app.ws.tab(pane).unwrap().stage, stage);
    assert!(pending(&app), "lost printer at teardown");
    if late {
        frame(&mut app, &ctx, 0.3, vec![]);
        assert!(pending(&app) && !ready(&app));
        app.ws.reconnect_rdp(pane);
        assert_eq!(app.ws.active, Some(pane));
        job.send(bytes.to_vec()).unwrap();
    }
    drop(job);
    app.ws.reconnect_rdp(pane);
    app.ws.confirm_restricted_retry(pane, &target);
    assert_eq!(app.ws.active, Some(pane));
    let shown = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(ready(&app));
    assert!(has_text(
        &shown,
        lang.text(
            "Сохраните или сбросьте задание перед повтором.",
            "Save or discard the job before reconnecting."
        )
    ));
    let retry = lang.text("Подключиться снова", "Reconnect");
    click_text(&mut app, &ctx, 1., retry);
    click_text(
        &mut app,
        &ctx,
        1.5,
        lang.text(
            "Повторить без диска и обмена текстом",
            "Reconnect without drive or text sharing",
        ),
    );
    assert!(app.dialog.is_none() && ready(&app));
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::SaveLayout(_)))
    );
    click_text(
        &mut app,
        &ctx,
        2.,
        lang.text("Сбросить задание", "Discard job"),
    );
    assert!(!pending(&app));
    click_text(&mut app, &ctx, 2.5, retry);
    let fresh = app.ws.active.unwrap();
    assert!(fresh > pane && app.ws.tab(pane).is_none());
    let mut opens = commands
        .try_iter()
        .filter(|c| !matches!(c, Command::SaveLayout(_)));
    assert!(
        matches!(opens.next(),Some(Command::ConnectChecked{pane:id,target:p,..}) if id==fresh && p==target)
    );
    assert!(opens.next().is_none());
}

#[test]
fn print_end_before_first_frame() {
    ended_print(Stage::Closed, false, false);
    ended_print(Stage::Failed, false, true);
}

#[test]
fn print_end_after_collection() {
    ended_print(Stage::Failed, true, false);
}

/// D2 user path for text sharing: both directions start off, every direction
/// is chosen explicitly, cancelling sends nothing and saving carries the
/// selected policy for the edited profile only, in both languages and for
/// different profiles.
#[test]
fn text_direction_choice_is_off_by_default_explicit_and_cancelled_cleanly() {
    use crate::forms::ProfileForm;
    let (mut app, ctx, _tx, cmd) = fixture_rdp();
    let mut second = app.ws.snapshot.profiles.last().unwrap().clone();
    second.id = "rdp2".into();
    second.name = "Second fixture".into();
    second.host = "second.invalid".into();
    second.rdp_options.clipboard = Default::default();
    app.ws.snapshot.profiles.push(second);
    let mut now = 0.1;
    for (lang, id) in [(Language::Ru, "rdp"), (Language::En, "rdp2")] {
        app.ws.snapshot.settings.language = lang;
        let mut profile = app
            .ws
            .snapshot
            .profiles
            .iter()
            .find(|p| p.id == id)
            .unwrap()
            .clone();
        profile.rdp_options.clipboard = Default::default();
        let experience = lang.text("Взаимодействие", "Experience");
        let from_local = lang.text(
            "Из системного буфера в сеанс",
            "System clipboard to session",
        );
        let from_remote = lang.text("Из сеанса в системный буфер", "Session to system clipboard");
        let off = lang.text("Канал выключен", "Channel off");
        let to_only = lang.text("Только в сеанс", "To session only");
        let both = lang.text("Оба направления", "Both directions");
        let save_label = lang.text("Сохранить", "Save");
        let cancel = lang.text("Отмена", "Cancel");
        for save in [false, true] {
            app.dialog = Some(Dialog::Profile(ProfileForm::new(
                Some(profile.clone()),
                String::new(),
            )));
            frame(&mut app, &ctx, now, vec![]);
            now += 0.3;
            super::tests::click_text(&mut app, &ctx, now, experience);
            let shot = frame(&mut app, &ctx, now + 0.05, vec![]);
            assert!(has_text(&shot, off), "defaults to off for {id}");
            assert!(has_text(&shot, from_local));
            assert!(has_text(&shot, from_remote));
            now += 0.3;
            super::tests::click_text(&mut app, &ctx, now, from_local);
            let shot = frame(&mut app, &ctx, now + 0.05, vec![]);
            assert!(has_text(&shot, to_only));
            assert!(!has_text(&shot, off));
            now += 0.3;
            super::tests::click_text(&mut app, &ctx, now, from_remote);
            let shot = frame(&mut app, &ctx, now + 0.05, vec![]);
            assert!(has_text(&shot, both));
            now += 0.3;
            if save {
                cmd.try_iter().for_each(drop);
                super::tests::click_text(&mut app, &ctx, now, save_label);
                let saved: Vec<_> = cmd
                    .try_iter()
                    .filter_map(|command| match command {
                        Command::SaveProfile { draft, .. } => Some(draft),
                        _ => None,
                    })
                    .collect();
                assert_eq!(saved.len(), 1, "one Save, one command");
                assert_eq!(saved[0].id.as_deref(), Some(id));
                assert!(saved[0].rdp_options.clipboard.to_remote);
                assert!(saved[0].rdp_options.clipboard.to_local);
            } else {
                cmd.try_iter().for_each(drop);
                super::tests::click_text(&mut app, &ctx, now, cancel);
                frame(&mut app, &ctx, now + 0.05, vec![]);
                assert!(app.dialog.is_none());
                assert!(
                    cmd.try_iter()
                        .all(|command| !matches!(command, Command::SaveProfile { .. })),
                    "Cancel never saves the checked directions"
                );
            }
            now += 0.3;
        }
    }
}

/// D2 user path for files and disks: single-file and read-only grants are
/// explicit confirmations, produce exactly one command for the edited profile,
/// show a write progress label, and ignore another profile's answer, in both
/// languages and for different profiles.
#[test]
fn single_file_and_read_only_folder_grants_confirm_exactly_this_profile() {
    use crate::forms::ProfileForm;
    for (lang, id, other) in [(Language::Ru, "rdp", "rdp2"), (Language::En, "rdp2", "rdp")] {
        let (mut app, ctx, tx, cmd) = fixture_rdp();
        app.ws.snapshot.settings.language = lang;
        let mut second = app.ws.snapshot.profiles.last().unwrap().clone();
        second.id = "rdp2".into();
        second.name = "Second fixture".into();
        second.host = "second.invalid".into();
        app.ws.snapshot.profiles.push(second);
        let profile = app
            .ws
            .snapshot
            .profiles
            .iter()
            .find(|p| p.id == id)
            .unwrap()
            .clone();
        app.dialog = Some(Dialog::Profile(ProfileForm::new(
            Some(profile),
            String::new(),
        )));
        let tab = lang.text("Локальная папка", "Local folder");
        let no_disk = lang.text("Диск не передаётся", "No disk is shared");
        let one_file = lang.text("Один файл (только чтение)", "One file (read only)");
        let allow_read = lang.text("Разрешить чтение", "Allow reading");
        let path_label = lang.text("Абсолютный локальный путь", "Absolute local path");
        let saving = lang.text("Сохранение согласия", "Saving the grant");
        let reading = lang.text("Чтение согласия", "Reading the grant");
        let one_shared = lang.text(
            "Разрешён один файл, только чтение",
            "One file shared, read only",
        );
        let read_only_folder = lang.text("Папка (только чтение)", "Folder (read only)");
        let allow_read_only = lang.text("Разрешить только чтение", "Allow read-only access");
        let folder_shared = lang.text("Разрешена папка, только чтение", "Folder shared, read only");
        let mut t = 0.1;
        frame(&mut app, &ctx, t, vec![]);
        t += 0.2;
        super::tests::click_text(&mut app, &ctx, t, tab);
        cmd.try_iter().for_each(drop); // initial status read
        let read = app.ws.share.pending_id().expect("initial read");
        tx.send(Event::RdpShare {
            request: read,
            profile: other.into(),
            root: Some(std::path::PathBuf::from("foreign-fixture")),
            error: None,
        })
        .unwrap();
        t += 0.1;
        let shot = frame(&mut app, &ctx, t, vec![]);
        assert!(
            !has_text(&shot, "foreign-fixture") && has_text(&shot, reading),
            "another profile's read answer is ignored ({lang:?})"
        );
        tx.send(Event::RdpShare {
            request: read,
            profile: id.into(),
            root: None,
            error: None,
        })
        .unwrap();
        t += 0.2;
        let shot = frame(&mut app, &ctx, t, vec![]);
        assert!(has_text(&shot, no_disk), "no grant for {id}");
        // Single file, read only.
        t += 0.2;
        super::tests::click_text(&mut app, &ctx, t, one_file);
        let shot = frame(&mut app, &ctx, t + 0.05, vec![]);
        assert!(has_text(&shot, allow_read));
        let file = std::env::temp_dir().join(format!("ptsr-d2-{id}-file.txt"));
        let file_text = file.to_string_lossy().into_owned();
        t += 0.3;
        let shot = frame(&mut app, &ctx, t, vec![]);
        let pos = label(&shot, path_label) + egui::Vec2::new(155., 0.);
        click_at(&mut app, &ctx, t + 0.1, pos);
        frame(
            &mut app,
            &ctx,
            t + 0.2,
            vec![egui::Event::Text(file_text.clone())],
        );
        t += 0.4;
        super::tests::click_text(&mut app, &ctx, t, allow_read);
        let sent: Vec<_> = cmd.try_iter().collect();
        assert_eq!(sent.len(), 1, "one confirmation, one write: {sent:?}");
        let waiting = app.ws.share.pending_id().expect("file write in flight");
        match &sent[0] {
            Command::SetRdpFile {
                request,
                profile,
                path,
            } => {
                assert_eq!(*request, waiting);
                assert_eq!(profile, id);
                assert_eq!(path, &file);
            }
            other => panic!("expected SetRdpFile, got {other:?}"),
        }
        t += 0.1;
        let shot = frame(&mut app, &ctx, t, vec![]);
        assert!(has_text(&shot, saving));
        assert!(!has_text(&shot, reading));
        // Another profile's answer is ignored while this profile is waiting.
        tx.send(Event::RdpFileShare {
            request: waiting,
            profile: other.into(),
            path: file.clone(),
            error: None,
        })
        .unwrap();
        t += 0.1;
        let shot = frame(&mut app, &ctx, t, vec![]);
        assert!(
            has_text(&shot, saving),
            "a foreign profile's answer is not presented as this grant"
        );
        tx.send(Event::RdpFileShare {
            request: waiting,
            profile: id.into(),
            path: file.clone(),
            error: None,
        })
        .unwrap();
        t += 0.1;
        let shot = frame(&mut app, &ctx, t, vec![]);
        assert!(has_text(&shot, one_shared));
        assert!(has_text(&shot, &file_text));
        // Read-only folder.
        t += 0.3;
        super::tests::click_text(&mut app, &ctx, t, read_only_folder);
        let shot = frame(&mut app, &ctx, t + 0.05, vec![]);
        assert!(has_text(&shot, allow_read_only));
        let folder = std::env::temp_dir().join(format!("ptsr-d2-{id}-folder"));
        let folder_text = folder.to_string_lossy().into_owned();
        t += 0.3;
        let shot = frame(&mut app, &ctx, t, vec![]);
        let pos = label(&shot, path_label) + egui::Vec2::new(155., 0.);
        click_at(&mut app, &ctx, t + 0.1, pos);
        frame(
            &mut app,
            &ctx,
            t + 0.2,
            vec![egui::Event::Text(folder_text.clone())],
        );
        t += 0.4;
        super::tests::click_text(&mut app, &ctx, t, allow_read_only);
        let sent: Vec<_> = cmd.try_iter().collect();
        assert_eq!(
            sent.len(),
            1,
            "one confirmation, one folder write: {sent:?}"
        );
        let waiting = app.ws.share.pending_id().expect("folder write in flight");
        match &sent[0] {
            Command::SetRdpReadOnlyFolder {
                request,
                profile,
                root,
            } => {
                assert_eq!(*request, waiting);
                assert_eq!(profile, id);
                assert_eq!(root, &folder);
            }
            other => panic!("expected SetRdpReadOnlyFolder, got {other:?}"),
        }
        tx.send(Event::RdpReadOnlyFolder {
            request: waiting,
            profile: id.into(),
            root: folder.clone(),
            error: None,
        })
        .unwrap();
        t += 0.2;
        let shot = frame(&mut app, &ctx, t, vec![]);
        assert!(has_text(&shot, folder_shared));
        assert!(has_text(&shot, &folder_text));
    }
}

/// Correct addressee for text sharing: a saved profile with sharing on cannot
/// be moved to another destination without turning both directions off first;
/// after that the same edit saves normally, in both languages.
#[test]
fn moving_text_sharing_to_another_destination_requires_fresh_consent() {
    use crate::forms::ProfileForm;
    use ptsr_model::rdp::clipboard::Policy;
    for lang in [Language::Ru, Language::En] {
        let (mut app, ctx, _tx, cmd) = fixture_rdp();
        app.ws.snapshot.settings.language = lang;
        let mut profile = app.ws.snapshot.profiles.last().unwrap().clone();
        profile.rdp_options.clipboard = Policy {
            to_remote: true,
            to_local: true,
        };
        let original_host = profile.host.clone();
        app.dialog = Some(Dialog::Profile(ProfileForm::new(
            Some(profile),
            String::new(),
        )));
        let experience = lang.text("Взаимодействие", "Experience");
        let general = lang.text("Общие", "General");
        let both = lang.text("Оба направления", "Both directions");
        let off = lang.text("Канал выключен", "Channel off");
        let from_local = lang.text(
            "Из системного буфера в сеанс",
            "System clipboard to session",
        );
        let from_remote = lang.text("Из сеанса в системный буфер", "Session to system clipboard");
        let save_label = lang.text("Сохранить", "Save");
        let refused = lang.text("назначения", "destination");
        let mut t = 0.1;
        frame(&mut app, &ctx, t, vec![]);
        t += 0.2;
        super::tests::click_text(&mut app, &ctx, t, experience);
        let shot = frame(&mut app, &ctx, t + 0.05, vec![]);
        assert!(has_text(&shot, both));
        t += 0.3;
        super::tests::click_text(&mut app, &ctx, t, general);
        t += 0.3;
        let shot = frame(&mut app, &ctx, t, vec![]);
        let pos = label(&shot, &original_host);
        click_at(&mut app, &ctx, t + 0.1, pos);
        let end = |pressed| egui::Event::Key {
            key: Key::End,
            physical_key: Some(Key::End),
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        frame(&mut app, &ctx, t + 0.15, vec![end(true)]);
        frame(
            &mut app,
            &ctx,
            t + 0.2,
            vec![end(false), egui::Event::Text(".other".into())],
        );
        t += 0.4;
        let shot = frame(&mut app, &ctx, t, vec![]);
        assert!(
            has_text(&shot, refused),
            "moving active sharing to a new destination is refused ({lang:?})"
        );
        cmd.try_iter().for_each(drop);
        super::tests::click_text(&mut app, &ctx, t + 0.2, save_label);
        assert!(
            cmd.try_iter()
                .all(|command| !matches!(command, Command::SaveProfile { .. })),
            "the blocked form must not save"
        );
        // Turn both directions off and save the same destination change.
        t += 0.6;
        super::tests::click_text(&mut app, &ctx, t, experience);
        super::tests::click_text(&mut app, &ctx, t + 0.3, from_local);
        super::tests::click_text(&mut app, &ctx, t + 0.6, from_remote);
        let shot = frame(&mut app, &ctx, t + 0.7, vec![]);
        assert!(has_text(&shot, off));
        super::tests::click_text(&mut app, &ctx, t + 0.9, save_label);
        let saved: Vec<_> = cmd
            .try_iter()
            .filter_map(|command| match command {
                Command::SaveProfile { draft, .. } => Some(draft),
                _ => None,
            })
            .collect();
        assert_eq!(saved.len(), 1, "sharing off lets the edit save");
        assert_eq!(saved[0].host, format!("{original_host}.other"));
        assert!(!saved[0].rdp_options.clipboard.to_remote);
        assert!(!saved[0].rdp_options.clipboard.to_local);
    }
}

/// Live revocation is scoped to the pane that owns the access, never its
/// neighbour or the profile: stopping one pane's text sharing or drive leaves
/// the other pane's state and controls intact, and every caption is localized.
#[test]
fn live_stop_is_pane_scoped_and_localized_in_both_languages() {
    use ptsr_model::rdp::DriveAccess::{SingleFile, WritableFolder};
    use ptsr_model::rdp::clipboard::Policy;
    for lang in [Language::Ru, Language::En] {
        let (mut app, ctx, tx, cmd) = fixture_rdp();
        app.ws.snapshot.settings.language = lang;
        let mut panes = Vec::new();
        for (i, access) in [WritableFolder, SingleFile].into_iter().enumerate() {
            app.pick_profile("rdp", true);
            let pane = app.ws.active.unwrap();
            panes.push(pane);
            tx.send(Event::State {
                pane,
                stage: Stage::Connected,
                message: String::new(),
            })
            .unwrap();
            tx.send(Event::RdpScreen {
                pane,
                screen: Screen::default(),
            })
            .unwrap();
            tx.send(Event::RdpDriveAccess {
                pane,
                access: Some(access),
            })
            .unwrap();
            tx.send(Event::RdpTextAccess {
                pane,
                policy: if i == 0 {
                    Policy {
                        to_remote: true,
                        to_local: true,
                    }
                } else {
                    Policy {
                        to_remote: false,
                        to_local: true,
                    }
                },
                ready: true,
            })
            .unwrap();
        }
        let drive_rw = format!(
            "{} P: {}",
            lang.text("Сейчас", "Now"),
            lang.text("папка, чтение и запись", "folder, read and write")
        );
        let drive_file = format!(
            "{} P: {}",
            lang.text("Сейчас", "Now"),
            lang.text("один файл, только чтение", "one file, read only")
        );
        let text_both = lang.text(
            "Буфер сейчас: оба направления",
            "Clipboard now: both directions",
        );
        let text_recv = lang.text(
            "Буфер сейчас: только из сеанса",
            "Clipboard now: from session only",
        );
        let text_off = lang.text("Буфер сейчас: выключен", "Clipboard now: off");
        let stop_text = lang.text("Остановить обмен текстом", "Stop text sharing");
        let stop_drive = lang.text("Отключить P:", "Disconnect P:");
        app.ws.focus(panes[0]);
        let first = frame(&mut app, &ctx, 0.2, vec![]);
        assert!(has_text(&first, text_both) && has_text(&first, &drive_rw));
        cmd.try_iter().for_each(drop);
        super::tests::click_text(&mut app, &ctx, 0.6, stop_text);
        let sent: Vec<_> = cmd
            .try_iter()
            .filter_map(|command| match command {
                Command::StopRdpText { pane } => Some(pane),
                _ => None,
            })
            .collect();
        assert_eq!(sent, [panes[0]], "only the focused pane is stopped");
        tx.send(Event::RdpTextAccess {
            pane: panes[0],
            policy: Policy::default(),
            ready: false,
        })
        .unwrap();
        let after = frame(&mut app, &ctx, 0.8, vec![]);
        assert!(has_text(&after, text_off) && !has_text(&after, stop_text));
        app.ws.focus(panes[1]);
        let other = frame(&mut app, &ctx, 1.0, vec![]);
        assert!(has_text(&other, text_recv) && has_text(&other, &drive_file));
        assert!(has_text(&other, stop_drive) && has_text(&other, stop_text));
        cmd.try_iter().for_each(drop);
        super::tests::click_text(&mut app, &ctx, 1.4, stop_drive);
        let sent: Vec<_> = cmd
            .try_iter()
            .filter_map(|command| match command {
                Command::StopRdpDrive { pane } => Some(pane),
                _ => None,
            })
            .collect();
        assert_eq!(sent, [panes[1]], "only the focused pane's drive is stopped");
        tx.send(Event::RdpDriveAccess {
            pane: panes[1],
            access: None,
        })
        .unwrap();
        let b_after = frame(&mut app, &ctx, 1.6, vec![]);
        assert!(!has_text(&b_after, &drive_file) && !has_text(&b_after, stop_drive));
        app.ws.focus(panes[0]);
        let a_again = frame(&mut app, &ctx, 1.8, vec![]);
        assert!(
            has_text(&a_again, &drive_rw),
            "stopping the neighbour's drive leaves this pane's drive in place"
        );
    }
}

#[test]
fn security_saved_drive_rejects_replaced_profile() {
    use super::tests::click_text;
    for lang in [Language::Ru, Language::En] {
        let (mut app, ctx, tx, commands) = fixture_rdp();
        app.ws.snapshot.settings.language = lang;
        click_text(&mut app, &ctx, 0.3, lang.text("Безопасность…", "Security…"));
        let Command::ReadSecurityOverview { request } = commands.try_recv().unwrap() else {
            panic!("expected overview")
        };
        tx.send(Event::SecurityOverview {
            request,
            overview: Some(ptsr_model::SecurityOverview {
                ssh_pins: 0,
                rdp_pins: 0,
                drives: ptsr_model::DriveOverview {
                    files: 1,
                    ..Default::default()
                },
                to_remote: 0,
                to_local: 0,
                drafts_used: None,
            }),
        })
        .unwrap();
        let choose = lang.text(
            "Отозвать доступ к файлам и папкам…",
            "Revoke file and folder access…",
        );
        let confirm = lang.text("Подтвердить отзыв", "Confirm revocation");
        click_text(&mut app, &ctx, 0.7, choose);
        let before = frame(&mut app, &ctx, 0.9, vec![]);
        let at = label(&before, confirm);
        let mut book = app.ws.snapshot.clone();
        book.profiles.last_mut().unwrap().host = "replacement.invalid".into();
        tx.send(Event::Snapshot(book)).unwrap();
        click_at(&mut app, &ctx, 1.2, at);
        assert!(commands.try_recv().is_err(), "sent after recipient change");
        let after = frame(&mut app, &ctx, 1.3, vec![]);
        assert!(node(&after, confirm).is_none() && node(&after, choose).is_none());
        assert!(has_text(
            &after,
            lang.text(
                "Сводка недоступна. Повторите запрос.",
                "Overview unavailable. Try again."
            )
        ));
    }
}

#[test]
fn security_lock_requires_a_new_choice() {
    use super::tests::click_text;
    for lang in [Language::Ru, Language::En] {
        let (mut app, ctx, tx, commands) = fixture_rdp();
        app.ws.snapshot.settings.language = lang;
        let center = lang.text("Безопасность…", "Security…");
        let prompt = lang.text("Введите пароль", "Enter password");
        let sample = "synthetic-window-34";
        let input = || vec![egui::Event::Text(sample.to_owned())];
        click_text(&mut app, &ctx, 0.3, center);
        click_text(
            &mut app,
            &ctx,
            0.6,
            lang.text("Блокировка окна…", "Window lock…"),
        );
        frame(&mut app, &ctx, 0.65, vec![]);
        click_text(&mut app, &ctx, 0.9, lang.text("1 мин", "1 min"));
        for time in [1.2, 1.7] {
            click_text(&mut app, &ctx, time, prompt);
            frame(&mut app, &ctx, time + 0.1, input());
        }
        click_text(
            &mut app,
            &ctx,
            2.,
            lang.text("Включить блокировку", "Enable lock"),
        );
        assert!(app.dialog.is_none());
        commands.try_iter().for_each(drop);
        let profile = app.ws.snapshot.profiles.last_mut().unwrap();
        profile.rdp_options.clipboard.to_remote = true;
        profile.tags.push("synthetic-content-marker".into());
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: format!("fixture.invalid {sample} synthetic-content-marker"),
        })
        .unwrap();
        tx.send(Event::RdpScreen {
            pane,
            screen: Screen::default(),
        })
        .unwrap();
        tx.send(Event::RdpDriveAccess {
            pane,
            access: Some(ptsr_model::rdp::DriveAccess::SingleFile),
        })
        .unwrap();
        click_text(&mut app, &ctx, 3., center);
        let request = commands
            .try_iter()
            .find_map(|cmd| match cmd {
                Command::ReadSecurityOverview { request } => Some(request),
                _ => None,
            })
            .unwrap();
        tx.send(Event::SecurityOverview {
            request,
            overview: Some(ptsr_model::SecurityOverview {
                ssh_pins: 0,
                rdp_pins: 0,
                drives: Default::default(),
                to_remote: 1,
                to_local: 0,
                drafts_used: None,
            }),
        })
        .unwrap();
        let unknown = lang.text(
            "Панелей без данных об обмене: 1",
            "Panes without sharing status: 1",
        );
        let overview = frame(&mut app, &ctx, 3.4, vec![]);
        label(&overview, unknown);
        label(&overview, lang.text("На сервер: 1", "To server: 1"));
        tx.send(Event::RdpTextAccess {
            pane,
            policy: Default::default(),
            ready: false,
        })
        .unwrap();
        let off = frame(&mut app, &ctx, 3.6, vec![]);
        assert!(!has_text(&off, unknown));
        label(&off, lang.text("На сервер: 1", "To server: 1"));
        // Draw only the diagnostics body, not the workspace behind the modal.
        let diagnostic_ctx = egui::Context::default();
        diagnostic_ctx.enable_accesskit();
        let report = diagnostic_ctx.run_ui(Default::default(), |ui| {
            crate::tools::Tool::Diagnostics { pane }.draw(ui, lang, &app.ws);
        });
        label(&report, "Remote fixture");
        let markers = [sample, "fixture.invalid", "synthetic-content-marker"];
        for marker in markers {
            assert!(!has_text(&report, marker));
            let tree = report.platform_output.accesskit_update.as_ref().unwrap();
            assert!(tree.nodes.iter().all(|(_, n)| {
                [n.label(), n.value(), n.description()]
                    .into_iter()
                    .flatten()
                    .all(|text| !text.contains(marker))
            }));
        }
        for (time, choose, confirm) in [
            (
                4.,
                lang.text(
                    "Отключить P: во всех панелях…",
                    "Disconnect P: in all panes…",
                ),
                lang.text("Подтвердить отключение P:", "Confirm disconnecting P:"),
            ),
            (
                70.,
                lang.text("Отключить обмен текстом…", "Disable text sharing…"),
                lang.text("Подтвердить отключение", "Confirm disabling"),
            ),
        ] {
            click_text(&mut app, &ctx, time, choose);
            let before = frame(&mut app, &ctx, time + 0.1, vec![]);
            let pos = label(&before, confirm);
            let locked = frame(
                &mut app,
                &ctx,
                time + 61.,
                vec![
                    mouse(pos, PointerButton::Primary, true),
                    mouse(pos, PointerButton::Primary, false),
                ],
            );
            assert!(has_text(
                &locked,
                lang.text("PTSR заблокирован", "PTSR locked")
            ));
            assert!(!has_text(&locked, confirm) && node(&locked, confirm).is_none());
            click_text(&mut app, &ctx, time + 62., prompt);
            let masked = frame(&mut app, &ctx, time + 62.1, input());
            assert!(!has_text(&masked, sample));
            click_text(
                &mut app,
                &ctx,
                time + 62.5,
                lang.text("Разблокировать", "Unlock"),
            );
            let back = frame(&mut app, &ctx, time + 63., vec![]);
            assert_no_overview_requests(&commands);
            assert!(!has_text(&back, confirm), "confirmation survived idle lock");
            assert!(has_text(&back, choose));
            let size = Vec2::new(410., 850.);
            for (at, action) in [(time + 64., choose), (time + 65., confirm)] {
                super::tests::frame_at(&mut app, &ctx, at - 0.3, vec![], size);
                let out = super::tests::frame_at(&mut app, &ctx, at - 0.1, vec![], size);
                let (_, button) = node(&out, action).unwrap();
                assert!(!button.is_disabled() && button.supports_action(accesskit::Action::Click));
                let screen = Rect::from_min_size(Pos2::ZERO, size);
                assert!(out.shapes.iter().any(|s| {
                    matches!(&s.shape, egui::Shape::Text(t)
                        if t.galley.job.text == action && !t.galley.elided
                        && s.clip_rect.intersect(screen)
                            .contains_rect(Rect::from_min_size(t.pos, t.galley.size())))
                }));
                assert_no_overview_requests(&commands);
                super::tests::click_at_size(&mut app, &ctx, at, label(&out, action), size);
            }
            let sent: Vec<_> = commands.try_iter().collect();
            let debug = format!("{sent:?}");
            for marker in markers {
                assert!(!debug.contains(marker));
            }
            if time == 4. {
                assert!(matches!(&sent[..], [Command::StopRdpDrive { pane: id }] if *id == pane));
            } else {
                assert!(
                    matches!(&sent[..], [Command::RevokeRdpText { expected, .. }] if expected.len() == 1 && expected[0].id == "rdp")
                );
            }
        }
    }
}

/// Batch revocation in the security center names each affected profile,
/// carries their exact identities in the confirmation command, and is fully
/// localized for both languages. Live panes and saved profiles stay distinct.
#[test]
fn security_center_revokes_saved_permissions_in_both_languages() {
    use ptsr_model::rdp::clipboard::Policy;
    use ptsr_model::{DriveOverview, SecurityOverview};
    for lang in [Language::Ru, Language::En] {
        let (mut app, ctx, tx, cmd) = fixture_rdp();
        app.ws.snapshot.settings.language = lang;
        let mut second = app.ws.snapshot.profiles.last().unwrap().clone();
        second.id = "rdp2".into();
        second.name = "Second fixture".into();
        second.host = "second.invalid".into();
        second.rdp_options.clipboard = Policy {
            to_remote: true,
            to_local: false,
        };
        let first = app.ws.snapshot.profiles.last_mut().unwrap();
        first.rdp_options.clipboard = Policy {
            to_remote: true,
            to_local: true,
        };
        app.ws.snapshot.profiles.push(second);
        frame(&mut app, &ctx, 0.1, vec![]);
        super::tests::click_text(&mut app, &ctx, 0.4, lang.text("Безопасность…", "Security…"));
        let requests: Vec<u64> = cmd
            .try_iter()
            .filter_map(|command| match command {
                Command::ReadSecurityOverview { request } => Some(request),
                _ => None,
            })
            .collect();
        let [request] = requests[..] else {
            panic!("expected one overview read");
        };
        let drives = DriveOverview {
            writable: 1,
            read_only: 2,
            files: 1,
            revision: Default::default(),
        };
        tx.send(Event::SecurityOverview {
            request,
            overview: Some(SecurityOverview {
                ssh_pins: 0,
                rdp_pins: 0,
                drives: drives.clone(),
                to_remote: 2,
                to_local: 1,
                drafts_used: Some(0),
            }),
        })
        .unwrap();
        let ready = frame(&mut app, &ctx, 0.6, vec![]);
        assert!(has_text(
            &ready,
            &format!("{} 2", lang.text("На сервер:", "To server:"))
        ));
        assert!(has_text(
            &ready,
            &format!("{} 1", lang.text("С сервера:", "From server:"))
        ));
        assert!(has_text(
            &ready,
            &format!("{} 2", lang.text("Профилей RDP:", "RDP profiles:"))
        ));
        assert!(has_text(
            &ready,
            &format!("{} 1", lang.text("Папки с записью:", "Writable folders:"))
        ));
        super::tests::click_text(
            &mut app,
            &ctx,
            0.9,
            lang.text("Отключить обмен текстом…", "Disable text sharing…"),
        );
        let confirm = frame(&mut app, &ctx, 1.1, vec![]);
        assert!(has_text(
            &confirm,
            lang.text(
                "Отключить оба направления во всех этих профилях?",
                "Disable both directions in all these profiles?"
            )
        ));
        super::tests::click_text(
            &mut app,
            &ctx,
            1.4,
            lang.text("Подтвердить отключение", "Confirm disabling"),
        );
        let sent: Vec<_> = cmd.try_iter().collect();
        let [Command::RevokeRdpText { request, expected }] = &sent[..] else {
            panic!("expected one text revocation: {sent:?}");
        };
        let mut ids: Vec<_> = expected.iter().map(|p| p.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["rdp", "rdp2"], "both saved recipients are named");
        tx.send(Event::RdpTextRevoked {
            request: *request,
            saved: true,
        })
        .unwrap();
        let done = frame(&mut app, &ctx, 1.6, vec![]);
        assert!(has_text(
            &done,
            lang.text(
                "Обмен текстом отключён в профилях RDP.",
                "Text sharing disabled in saved RDP profiles."
            )
        ));
        // Reopen the overview for the saved folder grants.
        super::tests::click_text(&mut app, &ctx, 1.9, lang.text("Закрыть", "Close"));
        frame(&mut app, &ctx, 2.0, vec![]);
        super::tests::click_text(&mut app, &ctx, 2.3, lang.text("Безопасность…", "Security…"));
        let requests: Vec<u64> = cmd
            .try_iter()
            .filter_map(|command| match command {
                Command::ReadSecurityOverview { request } => Some(request),
                _ => None,
            })
            .collect();
        let [request] = requests[..] else {
            panic!("expected one reopened overview read");
        };
        tx.send(Event::SecurityOverview {
            request,
            overview: Some(SecurityOverview {
                ssh_pins: 0,
                rdp_pins: 0,
                drives: drives.clone(),
                to_remote: 0,
                to_local: 0,
                drafts_used: Some(0),
            }),
        })
        .unwrap();
        frame(&mut app, &ctx, 2.5, vec![]);
        super::tests::click_text(
            &mut app,
            &ctx,
            2.8,
            lang.text(
                "Отозвать доступ к файлам и папкам…",
                "Revoke file and folder access…",
            ),
        );
        frame(&mut app, &ctx, 3.0, vec![]);
        super::tests::click_text(
            &mut app,
            &ctx,
            3.3,
            lang.text("Подтвердить отзыв", "Confirm revocation"),
        );
        let sent: Vec<_> = cmd.try_iter().collect();
        let [Command::RevokeRdpDrives { request, expected }] = &sent[..] else {
            panic!("expected one drive revocation: {sent:?}");
        };
        assert_eq!(
            (expected.writable, expected.read_only, expected.files),
            (1, 2, 1),
            "the command carries the counts the person confirmed"
        );
        tx.send(Event::RdpDrivesRevoked {
            request: *request,
            saved: true,
        })
        .unwrap();
        let done = frame(&mut app, &ctx, 3.5, vec![]);
        assert!(has_text(
            &done,
            lang.text(
                "Сохранённые разрешения на файлы и папки RDP отозваны.",
                "Saved RDP file and folder permissions revoked."
            )
        ));
    }
}

#[test]
fn gateway_sign_in_route_is_not_an_inspected_certificate() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    let pin = format!("RD Gateway SHA256:{}", "ab".repeat(32));
    tx.send(Event::GatewayTrust {
        pane,
        request: 41,
        host: "RD Gateway edge.invalid:443 → node.invalid".into(),
        port: 3389,
        fingerprint: pin.clone(),
        name_mismatch: None,
    })
    .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let prompt = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&prompt, "Сертификат шлюза ещё не проверен"));
    assert!(has_text(&prompt, "edge.invalid:443 → node.invalid:3389"));
    assert!(!has_text(&prompt, "Доверие закрепляет"));
    assert!(cmd.try_recv().is_err());
    click_at(&mut app, &ctx, 0.3, label(&prompt, "Проверить шлюз"));
    assert!(
        matches!(cmd.try_recv().unwrap(), Command::AnswerGatewayTrust {
        pane: p, request: 41, fingerprint, accept: true,
    } if p == pane && fingerprint == pin)
    );
    assert!(cmd.try_recv().is_err());
}

#[test]
fn gateway_sign_in_target_retains_warning_and_can_be_declined() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    let pin = format!("SHA256:{}", "ab".repeat(32));
    tx.send(Event::GatewayTrust {
        pane,
        request: 43,
        host: "node.invalid".into(),
        port: 3389,
        fingerprint: pin.clone(),
        name_mismatch: Some(true),
    })
    .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let prompt = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&prompt, "Проверка сертификата RDP"));
    assert!(has_text(&prompt, "IP не указан в сертификате"));
    assert!(has_text(&prompt, "node.invalid:3389"));
    assert!(cmd.try_recv().is_err());
    click_at(&mut app, &ctx, 0.3, label(&prompt, "Отмена"));
    assert!(
        matches!(cmd.try_recv().unwrap(), Command::AnswerGatewayTrust {
        pane: p, request: 43, fingerprint, accept: false,
    } if p == pane && fingerprint == pin)
    );
    assert!(cmd.try_recv().is_err());
}

#[test]
fn gateway_sign_in_consent_is_separate_and_answers_explicitly() {
    let (mut app, ctx, tx, cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    cmd.try_recv().unwrap();
    tx.send(Event::State {
        pane,
        stage: Stage::Connecting,
        message: "RD Gateway: требуется отдельное подтверждение входа на шлюз…".into(),
    })
    .unwrap();
    tx.send(Event::GatewayLogin {
        pane,
        request: 42,
        host: "gw.invalid".into(),
        port: 443,
    })
    .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let prompt = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&prompt, "Авторизация на RD Gateway"));
    assert!(has_text(&prompt, "gw.invalid:443"));
    assert!(has_text(
        &prompt,
        "Имя и отпечаток шлюза подтверждены провайдером и сверены с маршрутом"
    ));
    assert!(!has_text(&prompt, "Одноразовый запрос пароля"));
    assert!(cmd.try_recv().is_err());
    click_at(&mut app, &ctx, 0.3, label(&prompt, "Войти на шлюз"));
    assert!(matches!(
        cmd.try_recv().unwrap(),
        Command::AnswerGatewayLogin {
            pane: p,
            request: 42,
            accept: true
        } if p == pane
    ));
    assert!(cmd.try_recv().is_err());
}

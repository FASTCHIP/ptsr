use super::*;
use crate::tools::Tool;
use eframe::egui::{Color32, FullOutput, Pos2, RawInput, Rect, Shape};
use ptsr_model::{EditorEncoding, Entry, Snapshot};
use std::sync::mpsc::{Receiver, Sender, channel};

#[path = "ux_checks.rs"]
mod ux_checks;

pub(super) fn fixture() -> (PtsrApp, Sender<Event>, Receiver<Command>) {
    let (tx, command_rx) = channel();
    let (event_tx, rx) = channel();
    let ssh = ProfileMeta {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        id: "ssh-1".into(),
        name: "QA target".into(),
        folder: "Ops/Unix".into(),
        protocol: Protocol::Ssh,
        host: "fixture.invalid".into(),
        port: 22,
        username: "qa".into(),
        has_password: true,
        tags: Vec::new(),
    };
    let snapshot = Snapshot {
        profiles: vec![ssh],
        // Unrelated UI fixtures expect no background monitor commands.
        settings: Settings {
            ssh_metrics: false,
            ..Default::default()
        },
        ..Default::default()
    };
    event_tx.send(Event::Snapshot(snapshot)).unwrap();
    (PtsrApp::new(tx, rx), event_tx, command_rx)
}

#[test]
fn application_idle_lock_precedes_input_and_requires_the_session_password() {
    use egui::Modifiers as M;
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let chord = || {
        vec![
            local_chord(M::CTRL | M::SHIFT, true),
            local_chord(M::NONE, false),
        ]
    };
    click_text(&mut app, &ctx, 0.3, "Безопасность…");
    assert!(matches!(
        commands.try_recv(),
        Ok(Command::ReadSecurityOverview { .. })
    ));
    click_text(&mut app, &ctx, 0.6, "Блокировка окна…");
    assert!(app.dialog.is_some());
    frame(&mut app, &ctx, 0.65, vec![]);
    click_text(&mut app, &ctx, 0.9, "1 мин");
    let input = |s: &str| vec![egui::Event::Text(s.to_owned())];
    let sample = "synthetic-window-1700";
    for i in 0..2 {
        let t = 1.2 + f64::from(i) * 0.5;
        click_text(&mut app, &ctx, t, "Введите пароль");
        let entered = frame(&mut app, &ctx, t + 0.1, input(sample));
        assert!(has_text(&entered, "•") && !has_text(&entered, sample));
    }
    click_text(&mut app, &ctx, 2., "Включить блокировку");
    assert!(app.dialog.is_none());
    // A failed attempt to disable the timer is not an unlock attempt.
    click_text(&mut app, &ctx, 3., "Безопасность…");
    assert!(matches!(
        commands.try_recv(),
        Ok(Command::ReadSecurityOverview { .. })
    ));
    click_text(&mut app, &ctx, 3.4, "Блокировка окна…");
    frame(&mut app, &ctx, 3.5, vec![]);
    click_text(&mut app, &ctx, 4., "Введите пароль");
    frame(&mut app, &ctx, 4.1, input("synthetic-disable-1725"));
    click_text(&mut app, &ctx, 4.5, "Отключить блокировку");
    assert!(has_text(
        &frame(&mut app, &ctx, 4.6, vec![]),
        "Неверный пароль"
    ));
    frame(&mut app, &ctx, 5., plain_key(Key::Escape));
    assert!(app.dialog.is_none());
    let home = frame(
        &mut app,
        &ctx,
        60.,
        vec![egui::Event::PointerMoved(Pos2::new(73., 91.))],
    );
    assert!(has_text(&home, "QA target"));
    events
        .send(Event::Snapshot(app.ws.snapshot.clone()))
        .unwrap();
    assert!(has_text(&frame(&mut app, &ctx, 119.9, vec![]), "QA target"));
    let mut stale = input(sample);
    stale.extend(chord());
    let locked = frame(&mut app, &ctx, 120., stale);
    assert!(has_text(&locked, "PTSR заблокирован"));
    let title = label(&locked, "PTSR заблокирован");
    let panel = rgb(app.ws.snapshot.settings.theme.palette().panel);
    assert!(
        locked.shapes.iter().any(|s| matches!(&s.shape,
            Shape::Rect(r) if r.fill == panel && r.rect.contains(title)
                && r.rect.contains(Pos2::new(1099., 719.)) && s.clip_rect.contains(title)
        )),
        "lock screen missing theme background"
    );
    assert!(!has_text(&locked, "Неверный пароль"), "stale disable error");
    assert!(!has_text(&locked, "QA target") && !has_text(&locked, "•"));
    let mut escape = plain_key(Key::Escape);
    escape.extend(chord());
    assert!(has_text(
        &frame(&mut app, &ctx, 121., escape),
        "PTSR заблокирован"
    ));
    for (time, text) in [(122., "synthetic-wrong-1700"), (130., sample)] {
        click_text(&mut app, &ctx, time, "Введите пароль");
        let masked = frame(&mut app, &ctx, time + 0.1, input(text));
        assert!(has_text(&masked, "•") && !has_text(&masked, text));
        let button = label(&masked, "Разблокировать");
        frame(
            &mut app,
            &ctx,
            time + 0.15,
            vec![egui::Event::PointerMoved(button)],
        );
        let mut submit = click(button);
        submit.extend(chord());
        let release = frame(&mut app, &ctx, time + 0.2, submit);
        assert!(!has_text(&release, "QA target"));
        let next = frame(&mut app, &ctx, time + 0.3, vec![]);
        assert_eq!(has_text(&next, "QA target"), text == sample);
        assert_eq!(has_text(&next, "Неверный пароль"), text != sample);
        assert!(commands.try_recv().is_err());
    }
    frame(&mut app, &ctx, 131., chord());
    assert!(matches!(commands.try_recv(), Ok(Command::OpenLocal { .. })));
    assert!(has_text(
        &frame(&mut app, &ctx, 192., vec![]),
        "PTSR заблокирован"
    ));
}

#[test]
fn security_timer_uses_current_settings_even_while_loading() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let initial = &mut app.ws.snapshot.settings;
    initial.time_login_prompts = true;
    initial.time_interactive = true;
    click_text(&mut app, &ctx, 0.3, "Безопасность…");
    let pending = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&pending, "Очистка ввода выключена"));
    assert!(!has_text(&pending, "Разовые запросы SSH/RDP: да"));
    let Command::ReadSecurityOverview { request } = commands.try_recv().unwrap() else {
        panic!()
    };
    let mut updated = app.ws.snapshot.clone();
    updated.settings.draft_idle_minutes = Some(5);
    updated.settings.time_login_prompts = false;
    app.ws.event(Event::Snapshot(updated.clone()));
    let active = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&active, "5 мин после последней правки"));
    assert!(has_text(&active, "Разовые запросы SSH/RDP: нет"));
    assert!(has_text(&active, "Каждый ответ интерактивного SSH: да"));
    click_text(&mut app, &ctx, 1., "Настроить таймер…");
    app.ws.event(Event::SecurityOverview {
        request,
        overview: None,
    });
    let form = frame(&mut app, &ctx, 1.2, vec![]);
    assert!(has_text(&form, "Очищать несохранённый пароль"));
    click_text(&mut app, &ctx, 1.5, "1 мин");
    click_text(&mut app, &ctx, 1.8, "Отмена");
    assert_eq!(app.ws.snapshot, updated);
    assert!(commands.try_recv().is_err());
}

fn copies(view: &FullOutput) -> Vec<&str> {
    view.platform_output
        .commands
        .iter()
        .filter_map(|command| match command {
            egui::OutputCommand::CopyText(text) => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn live_terminal_theme_follows_app_unless_pinned() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.settings.theme = Theme::Light;
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!()
    };
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::Bytes {
            pane,
            bytes: "xЯπy".as_bytes().to_vec(),
        })
        .unwrap();
    use ptsr_terminal::style::{CursorShape, Theme as T};
    let style = &mut app.ws.tab_mut(pane).unwrap().style;
    style.set_font_size(18).unwrap();
    style.set_cursor(CursorShape::Beam);
    let mut time = 0.2;
    let mut verify = |app: &mut PtsrApp, theme, expected| {
        let mut book = app.ws.snapshot.clone();
        book.settings.theme = theme;
        events.send(Event::Snapshot(book)).unwrap();
        time += 0.1;
        let output = frame(app, &ctx, time, vec![]);
        let at = label(&output, "Я");
        let fill = output.shapes.iter().rev().find_map(|s| match &s.shape {
            Shape::Rect(r) if r.rect.contains(at) && r.rect.width() > 120.0 => Some(r.fill),
            _ => None,
        });
        assert_eq!(fill, Some(rgb(expected)));
        let appearance = app.ws.tab(pane).unwrap().style.resolved();
        assert_eq!(appearance.font_size, 18);
        assert_eq!(appearance.cursor, CursorShape::Beam);
    };
    verify(&mut app, Theme::Dark, ptsr_model::palette::DARK.panel);
    verify(
        &mut app,
        Theme::BlackGreen,
        ptsr_model::palette::BLACK_GREEN.panel,
    );
    app.ws.tab_mut(pane).unwrap().style.set_theme(T::Light);
    verify(&mut app, Theme::Dark, ptsr_model::palette::LIGHT.panel);
    app.ws
        .tab_mut(pane)
        .unwrap()
        .style
        .set_theme(T::ClassicBlack);
    verify(&mut app, Theme::Light, 0);
    app.ws.tab_mut(pane).unwrap().style.follow_theme();
    verify(&mut app, Theme::Dark, ptsr_model::palette::DARK.panel);
}

#[test]
fn security_ssh_copy_follows_the_current_setting_without_reopening() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!()
    };
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::Bytes {
            pane,
            bytes: "xЯπy".as_bytes().to_vec(),
        })
        .unwrap();
    let mut time = 0.2;
    for enabled in [true, false, true] {
        let mut book = app.ws.snapshot.clone();
        book.settings.copy_on_select = enabled;
        events.send(Event::Snapshot(book)).unwrap();
        let mut step = |input| {
            time += 0.05;
            frame(&mut app, &ctx, time, input)
        };
        let view = step(vec![]);
        let a = label(&view, "Я");
        let b = label(&view, "π");
        let mut down = click(a);
        down.pop();
        for input in [
            vec![egui::Event::PointerMoved(a)],
            down,
            vec![egui::Event::PointerMoved(b)],
        ] {
            assert!(copies(&step(input)).is_empty());
        }
        let mut up = click(b);
        up.remove(1);
        let released = step(up);
        assert_eq!(
            copies(&released),
            if enabled { vec!["Яπ"] } else { vec![] },
            "copy_on_select={enabled}"
        );
        assert!(copies(&step(vec![])).is_empty());
        if !enabled {
            let menu = label(&released, "Aa");
            assert!(copies(&step(vec![egui::Event::PointerMoved(menu)])).is_empty());
            assert!(copies(&step(click(menu))).is_empty());
            assert!(copies(&step(vec![])).is_empty());
            let open = step(vec![]);
            let copy = label(&open, "Копировать");
            assert!(copies(&open).is_empty());
            assert!(copies(&step(vec![egui::Event::PointerMoved(copy)])).is_empty());
            assert_eq!(copies(&step(click(copy))), ["Яπ"]);
            assert!(copies(&step(vec![])).is_empty());
        }
        assert_eq!(app.ws.active, Some(pane));
        let term = app.ws.tab_mut(pane).unwrap().term_mut().unwrap();
        assert_eq!(
            [0, 1, 2, 3].map(|col| term.mouse.selected((0, col))),
            [false, true, true, false]
        );
        assert!(
            !commands
                .try_iter()
                .any(|c| matches!(c, Command::Input { .. } | Command::ConnectChecked { .. }))
        );
    }
}

#[test]
fn security_ssh_paste_switch_applies_to_the_open_terminal() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, Pos2::new(700., 400.));
    let paste = |text: &str| vec![egui::Event::Paste(text.into())];
    let inputs = || {
        commands
            .try_iter()
            .filter_map(|c| match c {
                Command::Input { pane, bytes } => Some((pane, bytes)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    frame(&mut app, &ctx, 0.4, paste("abc"));
    assert_eq!(inputs(), [(pane, b"abc".to_vec())]);
    for (time, enable) in [(1., true), (5., false)] {
        click_text(&mut app, &ctx, time, "Безопасность…");
        let pending = frame(&mut app, &ctx, time + 0.2, vec![]);
        assert!(has_text(
            &pending,
            if enable {
                "Вставка SSH: подтверждать переносы строк и табуляцию"
            } else {
                "Вставка SSH: подтверждать всегда"
            }
        ));
        assert!(matches!(
            commands.try_recv(),
            Ok(Command::ReadSecurityOverview { .. })
        ));
        click_text(&mut app, &ctx, time + 0.4, "Настроить вставку…");
        click_text(
            &mut app,
            &ctx,
            time + 0.7,
            "Всегда подтверждать вставку в SSH",
        );
        let mut expected = app.ws.snapshot.settings.clone();
        expected.confirm_all_ssh_pastes = enable;
        click_text(&mut app, &ctx, time + 1., "Сохранить");
        assert!(matches!(commands.try_recv(), Ok(Command::SaveSettings(s)) if s == expected));
        assert!(commands.try_recv().is_err());
        let cases: &[(&str, bool)] = if enable {
            &[("abc", false), ("abc", true)]
        } else {
            &[("a\rb", false), ("a\nb", false), ("a\tb", false)]
        };
        for (i, &(text, approve)) in cases.iter().enumerate() {
            let at = time + 1.5 + i as f64 * 0.8;
            frame(&mut app, &ctx, at - 0.25, vec![]);
            click_at(&mut app, &ctx, at - 0.1, Pos2::new(700., 400.));
            frame(&mut app, &ctx, at, paste(text));
            frame(&mut app, &ctx, at + 0.1, vec![]);
            let prompt = frame(&mut app, &ctx, at + 0.2, vec![]);
            assert!(inputs().is_empty(), "early input {enable}/{i}");
            assert!(
                has_text(&prompt, "Вставить текст"),
                "no prompt {enable}/{i}"
            );
            click_at(
                &mut app,
                &ctx,
                at + 0.3,
                label(
                    &prompt,
                    if approve {
                        "Вставить текст"
                    } else {
                        "Отмена"
                    },
                ),
            );
            frame(&mut app, &ctx, at + 0.4, vec![]);
            if approve {
                assert_eq!(inputs(), [(pane, b"abc".to_vec())]);
            } else {
                assert!(inputs().is_empty());
            }
        }
    }
    click_at(&mut app, &ctx, 9.8, Pos2::new(700., 400.));
    frame(&mut app, &ctx, 10., paste("abc"));
    assert_eq!(inputs(), [(pane, b"abc".to_vec())]);
}

#[test]
fn security_storage_does_not_infer_unlock_from_overview() {
    for lang in [Language::Ru, Language::En] {
        let (mut app, _events, commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        click_text(&mut app, &ctx, 0.3, "Безопасность…");
        app.ws.snapshot.settings.language = lang;
        let Command::ReadSecurityOverview { request } = commands.try_recv().unwrap() else {
            panic!()
        };
        let expected = if cfg!(windows) {
            lang.text(
                "Защита: Windows DPAPI. Доступ не проверялся.",
                "Protection: Windows DPAPI. Access not checked.",
            )
        } else if cfg!(target_os = "linux") {
            lang.text(
                "Защита: Secret Service. Доступ не проверялся.",
                "Protection: Secret Service. Access not checked.",
            )
        } else {
            lang.text(
                "Хранилище недоступно. Пароли не сохраняются.",
                "Storage unavailable. Passwords are not saved.",
            )
        };
        for (i, reply) in [None, Some(None), Some(Some(0))].into_iter().enumerate() {
            if let Some(drafts_used) = reply {
                app.ws.load_security();
                let Command::ReadSecurityOverview { request: next } = commands.try_recv().unwrap()
                else {
                    panic!()
                };
                assert_ne!(request, next);
                app.ws.event(Event::SecurityOverview {
                    request: next,
                    overview: Some(ptsr_model::SecurityOverview {
                        ssh_pins: 0,
                        rdp_pins: 0,
                        drives: Default::default(),
                        to_remote: 0,
                        to_local: 0,
                        drafts_used,
                    }),
                });
            }
            let time = 1. + i as f64;
            frame(&mut app, &ctx, time, vec![]);
            let out = frame(&mut app, &ctx, time + 0.1, vec![]);
            label(&out, expected);
            #[cfg(target_os = "linux")]
            assert!(!inspect(&out).0.iter().any(|(text, _)| {
                text == "Хранилище недоступно. Пароли не сохраняются."
                    || text == "Storage unavailable. Passwords are not saved."
            }));
            assert!(commands.try_recv().is_err());
        }
    }
}

#[test]
fn security_overview_waits_for_a_fresh_reply() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    click_text(&mut app, &ctx, 0.3, "Безопасность…");
    let pending = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&pending, "Чтение сводки…"));
    assert!(!has_text(&pending, "Занято:"));
    let request = || match commands.try_recv().unwrap() {
        Command::ReadSecurityOverview { request } => request,
        _ => panic!("expected overview only"),
    };
    let old = request();
    click_text(&mut app, &ctx, 0.8, "Закрыть");
    click_text(&mut app, &ctx, 1.1, "Безопасность…");
    let current = request();
    assert_ne!(current, old);
    let reply = |request, overview| Event::SecurityOverview { request, overview };
    app.ws.event(reply(old, None));
    assert!(has_text(
        &frame(&mut app, &ctx, 1.3, vec![]),
        "Чтение сводки…"
    ));
    app.ws.event(reply(current, None));
    let error = frame(&mut app, &ctx, 1.5, vec![]);
    assert!(has_text(&error, "Сводка недоступна"));
    assert!(!has_text(&error, "Ключи SSH: 0"));
    click_text(&mut app, &ctx, 1.8, "Обновить");
    let retry = request();
    app.ws.event(reply(
        retry,
        Some(ptsr_model::SecurityOverview {
            ssh_pins: 0,
            rdp_pins: 0,
            drives: Default::default(),
            to_remote: 0,
            to_local: 0,
            drafts_used: Some(0),
        }),
    ));
    app.ws.event(reply(current, None));
    let empty = frame(&mut app, &ctx, 2., vec![]);
    label(&empty, "Ключи SSH: 0");
    label(&empty, "Папки с записью: 0");
    label(&empty, "Папки только для чтения: 0");
    label(&empty, "Отдельные файлы: 0");
    assert!(!has_text(&empty, "Отозвать доступ к файлам и папкам…"));
    label(&empty, "Занято: 0/32");
    assert!(commands.try_recv().is_err());
}

#[test]
fn security_revoke_requires_the_same_profiles_even_with_equal_counts() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let check_actions = |view: &FullOutput, disabled: bool| {
        let nodes = &view
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes;
        for name in ["Настроить таймер…", "Настроить вставку…", "Копирование…"]
        {
            let mut matching = nodes.iter().filter(|(_, node)| node.label() == Some(name));
            assert_eq!(matching.next().unwrap().1.is_disabled(), disabled);
            assert!(matching.next().is_none());
        }
    };
    frame(&mut app, &ctx, 0., vec![]);
    let mut book = app.ws.snapshot.clone();
    let mut profile = book.profiles[0].clone();
    profile.id = "rdp-a".into();
    profile.protocol = Protocol::Rdp;
    profile.rdp_options.clipboard.to_remote = true;
    profile.rdp_options.clipboard.to_local = true;
    book.profiles.push(profile);
    events.send(Event::Snapshot(book.clone())).unwrap();
    click_text(&mut app, &ctx, 0.3, "Безопасность…");
    let Command::ReadSecurityOverview { request } = commands.try_recv().unwrap() else {
        panic!("expected overview");
    };
    events
        .send(Event::SecurityOverview {
            request,
            overview: Some(ptsr_model::SecurityOverview {
                ssh_pins: 0,
                rdp_pins: 0,
                drives: Default::default(),
                to_remote: 1,
                to_local: 1,
                drafts_used: Some(0),
            }),
        })
        .unwrap();
    let ready = frame(&mut app, &ctx, 0.5, vec![]);
    label(&ready, "На сервер: 1");
    label(&ready, "С сервера: 1");
    click_text(&mut app, &ctx, 0.9, "Отключить обмен текстом…");
    let confirm = frame(&mut app, &ctx, 1.1, vec![]);
    label(&confirm, "Профилей RDP: 1");
    label(&confirm, "Подтвердить отключение");
    check_actions(&ready, false);
    check_actions(&confirm, true);
    click_at(&mut app, &ctx, 1.12, label(&confirm, "Копирование…"));
    click_at(&mut app, &ctx, 1.15, label(&confirm, "Настроить вставку…"));
    click_at(&mut app, &ctx, 1.3, label(&confirm, "Настроить таймер…"));
    assert!(commands.try_recv().is_err());
    book.profiles[1].id = "rdp-b".into();
    events.send(Event::Snapshot(book)).unwrap();
    click_text(&mut app, &ctx, 1.5, "Подтвердить отключение");
    let refused = frame(&mut app, &ctx, 1.7, vec![]);
    assert!(has_text(&refused, "Профили изменились"));
    assert!(commands.try_recv().is_err());
}

#[test]
fn protected_draft_confirmation_fits_a_compact_window() {
    let size = Vec2::new(433.0, 280.0);
    let screen = Rect::from_min_size(Pos2::ZERO, size);
    let path = "C:/Documents/Локальные копии/Протоколы/Восстановление/2026/Мой текстовый файл.txt";
    for lang in [Language::Ru, Language::En] {
        let (mut app, _events, commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0.0, vec![]);
        app.ws.snapshot.settings.language = lang;
        app.dialog = Some(Dialog::ConfirmDraft {
            name: "draft-123456.dpapi".into(),
            destination: path.into(),
        });
        for step in 1..5 {
            frame_at(&mut app, &ctx, f64::from(step) / 10.0, vec![], size);
        }
        let shown = frame_at(&mut app, &ctx, 0.5, vec![], size);
        for text in [
            lang.text(
                "Новый файл будет содержать открытый текст. Защищённая копия останется в профиле.",
                "The new file will contain plaintext. The protected copy will remain in the profile.",
            ),
            path,
            lang.text("Сохранить открытый текст", "Save plaintext"),
            lang.text("Отмена", "Cancel"),
        ] {
            assert!(shown.shapes.iter().any(|s| {
                let Shape::Text(t) = &s.shape else {
                    return false;
                };
                let rect = Rect::from_min_size(t.pos, t.galley.size());
                t.galley.job.text == text
                    && !t.galley.elided
                    && s.clip_rect.intersect(screen).contains_rect(rect)
            }), "clipped or missing: {text}");
        }
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn protected_drafts_require_a_fresh_list_from_the_toolbar() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    click_text(&mut app, &ctx, 0.3, "Черновики…");
    let pending = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&pending, "Чтение списка черновиков"));
    assert!(!has_text(&pending, "Сохранить открытый текст"));
    assert!(matches!(commands.try_recv(), Ok(Command::ListDrafts)));
    assert!(commands.try_recv().is_err());
}

#[test]
fn recovery_quota_distinguishes_legacy_from_missing_and_unreadable() {
    for legacy in [Some(31), Some(32), Some(33), None] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0.0, vec![]);
        click_text(&mut app, &ctx, 0.3, "Черновики…");
        assert!(matches!(commands.try_recv(), Ok(Command::ListDrafts)));
        events
            .send(Event::Drafts(legacy.map(|legacy| {
                ptsr_model::DraftInventory {
                    legacy,
                    ignored: 1,
                    protected: Vec::new(),
                }
            })))
            .unwrap();
        frame(&mut app, &ctx, 0.5, vec![]);
        let p = frame(&mut app, &ctx, 0.7, vec![]);
        assert_eq!(has_text(&p, "Нет защищённых черновиков."), legacy.is_some());
        assert_eq!(
            has_text(&p, "Запись на сервер заблокирована"),
            legacy.is_some_and(|n| n >= 32)
        );
        assert_eq!(has_text(&p, "Есть место"), legacy == Some(31));
        if let Some(n) = legacy {
            label(&p, &format!("Занято: {n}/32"));
            label(&p, &format!("Старые копии: {n} · Не учитываются: 1"));
        } else {
            assert!(has_text(&p, "Не удалось прочитать список черновиков"));
            assert!(!has_text(&p, "Занято:"));
        }
    }
}

#[test]
fn protected_drafts_reject_nonlocal_or_ambiguous_destinations() {
    use ptsr_model::draft_destination;
    use std::path::Path;
    for value in [
        "relative",
        "/tmp/a/..",
        "/tmp/name/",
        "/tmp/name/.",
        "/tmp/../name",
        "/tmp/line\nbreak",
    ] {
        assert!(!draft_destination(Path::new(value)));
    }
    #[cfg(windows)]
    for value in [
        r"\\server\share\name",
        r"\\.\NUL",
        r"C:\dir\file:stream",
        r"C:\dir\NUL.txt",
        r"C:\trailing.\name",
        r"C:\dir\..\name",
        r"C:\dir\name\",
    ] {
        assert!(!draft_destination(Path::new(value)));
    }
    let tmp = tempfile::tempdir().unwrap();
    assert!(draft_destination(&tmp.path().join("Мой файл.txt")));
}

#[test]
fn folder_tags_are_edited_on_the_clicked_branch_only_after_confirmation() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let shown = frame(&mut app, &ctx, 0.05, vec![]);
    secondary_click_at(&mut app, &ctx, 0.1, label(&shown, "▱ Unix"));
    frame(&mut app, &ctx, 0.3, vec![]);
    let menu = frame(&mut app, &ctx, 0.4, vec![]);
    click_at(&mut app, &ctx, 0.5, label(&menu, "Метки папки…"));
    frame(&mut app, &ctx, 0.7, vec![]);
    let dialog = frame(&mut app, &ctx, 0.8, vec![]);
    assert!(has_text(&dialog, "Ops/Unix"));
    click_at(&mut app, &ctx, 0.9, label(&dialog, "Отмена"));
    assert!(app.dialog.is_none());
    assert!(commands.try_recv().is_err());
}

#[test]
fn restored_telnet_needs_consent_for_the_same_pane_and_destination() {
    for changed in [false, true] {
        let (mut app, tx, rx) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        let mut book = app.ws.snapshot.clone();
        let profile = &mut book.profiles[0];
        profile.protocol = Protocol::Telnet;
        profile.port = 2323;
        profile.username.clear();
        profile.has_password = false;
        tx.send(Event::Snapshot(book.clone())).unwrap();
        let layout = "ptsr-layout;1;0\n2;1;0,1;ssh-1";
        tx.send(Event::Layout(layout.into())).unwrap();
        frame(&mut app, &ctx, 0.1, vec![]);
        let rendered = frame(&mut app, &ctx, 0.2, vec![]);
        let right = inspect(&rendered)
            .0
            .into_iter()
            .filter(|(s, _)| s == "Подключиться")
            .map(|(_, pos)| pos)
            .max_by(|a, b| a.x.total_cmp(&b.x))
            .unwrap();
        click_at(&mut app, &ctx, 0.3, right);
        assert!(rx.try_recv().is_err(), "dial before Telnet consent");
        frame(&mut app, &ctx, 0.4, vec![]);
        let modal = frame(&mut app, &ctx, 0.5, vec![]);
        label(&modal, "QA target — fixture.invalid:2323");
        if changed {
            book.profiles[0].port += 1;
            tx.send(Event::Snapshot(book.clone())).unwrap();
        }
        let approve = label(&modal, "Подключиться без шифрования");
        click_at(&mut app, &ctx, 0.6, approve);
        if changed {
            assert!(app.ws.notice.contains("назначение изменилось"));
        } else {
            assert!(
                matches!(rx.try_recv(), Ok(Command::ConnectChecked { pane: 2, target, .. }) if target == book.profiles[0])
            );
        }
        assert!(rx.try_recv().is_err());
        assert_eq!(app.ws.layout_record(), layout);
        assert_eq!(app.ws.tab(1).unwrap().stage, Stage::Closed);
    }
}

#[test]
fn template_save_preserves_tag_boundaries_until_the_field_is_edited() {
    for edited in [false, true] {
        let (mut app, _tx, rx) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        let mut source = app.ws.snapshot.profiles[0].clone();
        source.tags = vec!["отдел 7".into(), "a,b".into(), "qa".into()];
        app.dialog = Some(Dialog::Profile(ProfileForm::from_template(&source)));
        frame(&mut app, &ctx, 0.1, vec![]);
        frame(&mut app, &ctx, 0.2, vec![]);
        let text = |s: &str| vec![egui::Event::Text(s.into())];
        let form = frame(&mut app, &ctx, 0.3, text("New"));
        let tags = label(&form, "отдел 7, a,b, qa");
        let host = egui::pos2(tags.x, label(&form, "Удалённый хост *").y);
        click_at(&mut app, &ctx, 0.4, host);
        frame(&mut app, &ctx, 0.5, text("new.invalid"));
        if edited {
            click_at(&mut app, &ctx, 0.6, tags);
            frame(&mut app, &ctx, 0.7, text("x"));
        }
        let form = frame(&mut app, &ctx, 0.8, vec![]);
        click_at(&mut app, &ctx, 0.9, label(&form, "Сохранить"));
        let Command::SaveProfile { draft, .. } = rx.try_recv().unwrap() else {
            panic!("expected only a profile save");
        };
        assert_eq!(draft.id, None);
        assert_eq!(draft.name, "New");
        assert_eq!(draft.host, "new.invalid");
        if edited {
            assert!(draft.tags.iter().any(|tag| tag.contains('x')));
        } else {
            assert_eq!(draft.tags, source.tags);
        }
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn compact_ssh_scroll_reaches_local_folder() {
    let (mut app, tx, rx) = fixture();
    let ctx = egui::Context::default();
    let mut time = 0.;
    let mut step = |app: &mut PtsrApp, events| {
        time += 0.05;
        frame_at(app, &ctx, time, events, MENU_SIZE)
    };
    step(&mut app, vec![]);
    app.ws.snapshot.settings.ssh_metrics = true;
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.unwrap();
    tx.send(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    })
    .unwrap();
    let button = menu_label(&step(&mut app, vec![]), "SFTP").unwrap();
    step(&mut app, vec![egui::Event::PointerMoved(button)]);
    step(&mut app, click(button));
    let request = rx
        .try_iter()
        .find_map(|c| match c {
            Command::ListDir { request, .. } => Some(request),
            _ => None,
        })
        .unwrap();
    tx.send(Event::Directory {
        pane,
        request,
        path: "/".into(),
        entries: (0..40)
            .map(|i| Entry {
                name: format!("row{i:02}"),
                size: None,
                is_dir: false,
                mode: None,
            })
            .collect(),
    })
    .unwrap();
    step(&mut app, vec![]);
    let view = step(&mut app, vec![]);
    let pos = menu_label(&view, "row00").unwrap();
    let mut last = false;
    for _ in 0..45 {
        let view = step(
            &mut app,
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: Vec2::new(0., -1.),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        last |= menu_label(&view, "row39").is_some();
        if last
            && menu_label(&view, "Локальная папка").is_some()
            && menu_label(&view, "Введите путь к папке и нажмите Enter.").is_some()
        {
            assert!(
                rx.try_iter()
                    .all(|c| !matches!(c, Command::ListDir { .. } | Command::Input { .. }))
            );
            return;
        }
    }
    panic!("local folder not reached, last row visible: {last}");
}

#[test]
fn compact_status_keeps_actions_and_opens_full_notice() {
    for lang in [Language::Ru, Language::En] {
        let t = |a, b| lang.text(a, b);
        let (mut app, tx, rx) = fixture();
        let ctx = egui::Context::default();
        let size = Vec2::new(650., 420.) / 1.5;
        frame_at(&mut app, &ctx, 0., vec![], size);
        app.ws.snapshot.settings.language = lang;
        app.ws.snapshot.settings.ui_scale_percent = 150;
        app.ws.snapshot.profiles[0].name = "Very long name ".repeat(12);
        app.pick_profile("ssh-1", true);
        let pane = app.ws.active.unwrap();
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        frame_at(&mut app, &ctx, 0.1, vec![], size);
        let mut ed = crate::editor::Editor::new(pane, 10, "/test.conf".into());
        ed.hidden = true;
        app.ws.editors.push(ed);
        let message = format!("{}END", "Notice detail ".repeat(9));
        app.ws.notice.clone_from(&message);
        frame_at(&mut app, &ctx, 0.2, vec![], size);
        let view = frame_at(&mut app, &ctx, 0.3, vec![], size);
        assert_eq!(view.pixels_per_point, 1.5);
        let [theme, editor, notice, journal] = [
            t("Тема", "Theme"),
            t("Редактор", "Editor"),
            t("Сообщение", "Notice"),
            t("Журнал", "Journal"),
        ]
        .map(|s| visible_label(&view, s, size).unwrap_or_else(|| panic!("not visible: {s}")));
        assert!(theme.x > editor.x && editor.x > notice.x && notice.x > journal.x);
        drop(rx.try_iter().collect::<Vec<_>>());
        click_at_size(&mut app, &ctx, 0.5, notice, size);
        frame_at(&mut app, &ctx, 0.6, vec![], size);
        let opened = frame_at(&mut app, &ctx, 0.7, vec![], size);
        assert!(visible_label(&opened, &message, size).is_some());
        assert!(app.ws.editors[0].hidden && app.dialog.is_none());
        assert!(rx.try_recv().is_err());
    }
}

#[test]
fn compact_ssh_files_and_terminal() {
    for interface in ptsr_model::Interface::ALL {
        for language in [Language::Ru, Language::En] {
            for scale in [150, 125, 100] {
                for metrics in [false, true] {
                    compact_ssh_frame(interface, language, scale, metrics);
                }
            }
        }
    }
}

fn compact_ssh_frame(
    interface: ptsr_model::Interface,
    language: Language,
    scale: u16,
    metrics: bool,
) {
    let (mut app, tx, rx) = fixture();
    let ctx = egui::Context::default();
    let zoom = f32::from(scale) / 100.;
    let size = Vec2::new(650., 420.) / zoom;
    frame_at(&mut app, &ctx, 0., vec![], size);
    let settings = &mut app.ws.snapshot.settings;
    settings.interface = interface;
    settings.language = language;
    settings.ui_scale_percent = scale;
    settings.ssh_metrics = metrics;
    frame_at(&mut app, &ctx, 0.1, vec![], size);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.unwrap();
    let state = |stage| Event::State {
        pane,
        stage,
        message: String::new(),
    };
    tx.send(state(Stage::Connected)).unwrap();
    frame_at(&mut app, &ctx, 0.2, vec![], size);
    tx.send(Event::Bytes {
        pane,
        bytes: b"X".to_vec(),
    })
    .unwrap();
    let view = frame_at(&mut app, &ctx, 0.3, vec![], size);
    assert_eq!(view.pixels_per_point, zoom);
    // Terminal text is painted through the inner viewport clip, after padding.
    let clip = view
        .shapes
        .iter()
        .find(|s| matches!(&s.shape, Shape::Text(t) if t.galley.job.text == "X"))
        .unwrap()
        .clip_rect
        .intersect(Rect::from_min_size(Pos2::ZERO, size));
    let height = clip.height() * zoom;
    let font = egui::FontId::monospace(f32::from(
        app.ws.active_tab().unwrap().style.resolved().font_size,
    ));
    let grid = ctx.fonts_mut(|f| f.row_height(&font)) * f32::from(app.ws.geometry.1) * zoom;
    println!("{interface:?} {language:?} {scale}% metrics={metrics} viewport={height} grid={grid}");
    assert!(height >= 210. && grid >= 210. && grid <= height + 0.1);
    let check = |lists: usize, watches: usize| {
        let mut counts = (0, 0);
        for c in rx.try_iter() {
            match c {
                Command::ListDir { pane: id, path, .. } => {
                    assert_eq!((id, path.as_str()), (pane, "."));
                    counts.0 += 1;
                }
                Command::WatchMetrics { pane: id, enable } => {
                    assert_eq!((id, enable), (pane, true));
                    counts.1 += 1;
                }
                _ => {}
            }
        }
        assert_eq!(counts, (lists, watches));
    };
    check(0, usize::from(metrics));
    let visible = |view: &FullOutput, name: &str| {
        visible_label(view, name, size).unwrap_or_else(|| panic!("missing {name}"))
    };
    let button = visible(&view, "SFTP");
    for name in [
        "PTSR  ▾",
        language.text("Новая сессия", "New session"),
        language.text("Настройки", "Settings"),
    ] {
        assert!((visible(&view, name).y - button.y).abs() < 4.);
    }
    assert!(!app.sidebar);
    for (time, open, lists) in [(0.5, true, 1), (0.7, false, 0), (0.9, true, 0)] {
        click_at_size(&mut app, &ctx, time, button, size);
        let view = frame_at(&mut app, &ctx, time + 0.05, vec![], size);
        assert_eq!(app.sidebar && app.files, open);
        assert_eq!(visible_label(&view, "↻", size).is_some(), open);
        assert_eq!(visible(&view, "SFTP"), button);
        check(lists, 0);
    }
    tx.send(Event::TransferChannelClosed(pane)).unwrap();
    tx.send(state(Stage::Connecting)).unwrap();
    tx.send(state(Stage::Connected)).unwrap();
    frame_at(&mut app, &ctx, 1.1, vec![], size);
    assert!(!app.sidebar);
    check(0, usize::from(metrics));
    frame(&mut app, &ctx, 1.2, vec![]);
    frame(&mut app, &ctx, 1.3, vec![]);
    assert!(app.sidebar && app.files);
    check(1, 0);
}

#[test]
fn ssh_reconnect_in_one_frame_reopens_files_and_only_requested_metrics() {
    for enabled in [true, false] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.snapshot.settings.ssh_metrics = enabled;
        app.pick_profile("ssh-1", true);
        let pane = app.ws.active.unwrap();
        let state = |stage| Event::State {
            pane,
            stage,
            message: String::new(),
        };
        let requests = || {
            let mut lists = Vec::new();
            let mut watches = Vec::new();
            for command in commands.try_iter() {
                match command {
                    Command::ListDir {
                        pane: id,
                        request,
                        path,
                    } => {
                        assert_eq!((id, path.as_str()), (pane, "."));
                        lists.push(request);
                    }
                    Command::WatchMetrics { pane: id, enable } => watches.push((id, enable)),
                    _ => {}
                }
            }
            (lists, watches)
        };
        events.send(state(Stage::Connected)).unwrap();
        frame(&mut app, &ctx, 0.1, vec![]);
        let (initial, watches) = requests();
        assert_eq!(initial.len(), 1);
        assert_eq!(watches, Vec::from_iter(enabled.then_some((pane, true))));
        events.send(Event::TransferChannelClosed(pane)).unwrap();
        events.send(state(Stage::Connecting)).unwrap();
        events.send(state(Stage::Connected)).unwrap();
        frame(&mut app, &ctx, 0.2, vec![]);
        frame(&mut app, &ctx, 0.3, vec![]);
        let (fresh, resumed) = requests();
        assert_eq!((fresh.len(), resumed), (1, watches));
        assert_ne!(fresh, initial);
    }
}

#[test]
fn monitoring_follows_only_the_active_connected_ssh_pane() {
    let (mut app, tx, rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.settings.ssh_metrics = true;
    let mut panes = Vec::new();
    for i in 1..=2 {
        app.pick_profile("ssh-1", true);
        let pane = app.ws.active.unwrap();
        tx.send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
        frame(&mut app, &ctx, i as f64, vec![]);
        let watches = rx
            .try_iter()
            .filter_map(|c| {
                if let Command::WatchMetrics { pane, enable } = c {
                    Some((pane, enable))
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        if let Some(old) = panes.last() {
            assert_eq!(watches, vec![(*old, false), (pane, true)]);
        } else {
            assert_eq!(watches, vec![(pane, true)]);
        }
        panes.push(pane);
    }
    tx.send(Event::Metrics {
        pane: panes[0],
        state: ptsr_model::MetricsState::Timeout,
    })
    .unwrap();
    let picture = frame(&mut app, &ctx, 3., vec![]);
    assert!(!has_text(&picture, "Сервер не ответил"));
    assert!(app.ws.tab(panes[0]).unwrap().metrics.is_none());
    tx.send(Event::Metrics {
        pane: panes[1],
        state: ptsr_model::MetricsState::Unavailable,
    })
    .unwrap();
    let picture = frame(&mut app, &ctx, 4., vec![]);
    assert!(has_text(&picture, "Счётчики Linux недоступны"));
    click_at(&mut app, &ctx, 4.2, label(&picture, "Повторить опрос"));
    assert!(
        rx.try_iter()
            .any(|c| matches!(c,Command::WatchMetrics{pane,enable:true} if pane==panes[1]))
    );
}
#[test]
fn bounded_ui_key_release_cancels_only_its_rdp_pane_and_window_drop_shuts_down() {
    use ptsr_model::{
        command_queue::{self, Delivery},
        rdp::Input,
    };
    let (tx, commands) = command_queue::channel(1);
    let (_events, rx) = channel();
    let mut app = PtsrApp::new(tx, rx);
    let ws = &mut app.ws;
    ws.local();
    let local = ws.active.unwrap();
    assert!(
        matches!(commands.recv(), Delivery::Command(Command::OpenLocal { pane, .. }) if pane == local)
    );
    ws.event(Event::Snapshot(Snapshot {
        profiles: vec![ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: "rdp".into(),
            name: "Fixture".into(),
            folder: String::new(),
            protocol: Protocol::Rdp,
            host: "fixture.invalid".into(),
            port: 3389,
            username: "qa".into(),
            has_password: false,
            tags: Vec::new(),
        }],
        ..Default::default()
    }));
    ws.pick("rdp");
    ws.connect();
    let rdp = ws.active.unwrap();
    assert!(
        matches!(commands.recv(), Delivery::Command(Command::ConnectChecked { pane, .. }) if pane == rdp)
    );
    for pane in [local, rdp] {
        ws.event(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        });
    }
    for down in [true, false] {
        ws.send_rdp(
            rdp,
            vec![Input::Key {
                code: 0x1e,
                extended: false,
                down,
            }],
        );
    }
    assert_eq!(ws.tab(rdp).unwrap().stage, Stage::Failed);
    assert_eq!(ws.tab(local).unwrap().stage, Stage::Connected);
    assert!(!ws.offline);
    assert_eq!(ws.active, Some(rdp));
    assert!(
        matches!(commands.recv(), Delivery::Close { pane, input_rejected: true } if pane == rdp)
    );
    ws.event(Event::State {
        pane: rdp,
        stage: Stage::Connected,
        message: String::new(),
    });
    assert_eq!(ws.tab(rdp).unwrap().stage, Stage::Failed);

    assert!(ws.send(Command::Resize {
        pane: local,
        cols: 81,
        rows: 24
    }));
    ws.local(); // full: an unrelated Click must not take the backend offline
    assert!(!ws.offline);
    assert_eq!(ws.tabs.len(), 2);
    ws.close(local); // full: close must still arrive ahead of normal commands
    assert!(
        matches!(commands.recv(), Delivery::Close { pane, input_rejected: false } if pane == local)
    );
    assert!(ws.send(Command::AddFolder("not dispatched at shutdown".into())));
    drop(app);
    assert!(matches!(commands.recv(), Delivery::Shutdown));
}
pub(super) fn frame(
    app: &mut PtsrApp,
    ctx: &egui::Context,
    time: f64,
    events: Vec<egui::Event>,
) -> FullOutput {
    frame_at(app, ctx, time, events, Vec2::new(1100.0, 720.0))
}
pub(super) fn frame_at(
    app: &mut PtsrApp,
    ctx: &egui::Context,
    time: f64,
    events: Vec<egui::Event>,
    size: Vec2,
) -> FullOutput {
    ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            time: Some(time),
            events,
            ..Default::default()
        },
        |ui| app.show(ui),
    )
}
fn collect(shape: &Shape, text: &mut Vec<(String, Pos2)>, colors: &mut Vec<Color32>) {
    match shape {
        Shape::Vec(items) => {
            for s in items {
                collect(s, text, colors);
            }
        }
        Shape::Text(s) => text.push((
            s.galley.job.text.clone(),
            s.pos + s.galley.rect.center().to_vec2(),
        )),
        Shape::Rect(s) => colors.push(s.fill),
        _ => {}
    }
}
pub(super) fn inspect(output: &FullOutput) -> (Vec<(String, Pos2)>, Vec<Color32>) {
    let mut text = vec![];
    let mut colors = vec![];
    for s in &output.shapes {
        collect(&s.shape, &mut text, &mut colors);
    }
    (text, colors)
}
fn click(pos: Pos2) -> Vec<egui::Event> {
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
pub(super) fn click_at(app: &mut PtsrApp, ctx: &egui::Context, time: f64, pos: Pos2) {
    frame(app, ctx, time - 0.01, vec![egui::Event::PointerMoved(pos)]);
    frame(app, ctx, time, click(pos));
}
pub(super) fn click_at_size(
    app: &mut PtsrApp,
    ctx: &egui::Context,
    time: f64,
    pos: Pos2,
    size: Vec2,
) {
    frame_at(
        app,
        ctx,
        time - 0.01,
        vec![egui::Event::PointerMoved(pos)],
        size,
    );
    frame_at(app, ctx, time, click(pos), size);
}
/// Clicks the widget labelled `name` once the window has stopped moving.
///
/// A modal anchored to the centre re-measures itself for a frame or two after
/// its content arrives, so a position taken from an older frame can land just
/// outside the widget. Coordinates are re-read until the label holds still for
/// two frames; a layout that never settles is reported instead of clicked into
/// the void.
pub(super) fn open_menu(
    app: &mut PtsrApp,
    ctx: &egui::Context,
    time: f64,
    name: &str,
) -> FullOutput {
    let before = frame(app, ctx, time - 0.05, vec![]);
    let pos = label(&before, name);
    click_at(app, ctx, time - 0.03, pos);
    frame(app, ctx, time - 0.01, vec![]);
    frame(app, ctx, time, vec![])
}
pub(super) fn click_text(
    app: &mut PtsrApp,
    ctx: &egui::Context,
    time: f64,
    name: &str,
) -> FullOutput {
    let mut view = frame(app, ctx, time - 0.18, vec![]);
    if matches!(
        name,
        "Черновики…"
            | "Сертификаты RDP…"
            | "Отпечатки SSH…"
            | "RDP: check sound"
            | "RDP: receive print job"
    ) && !has_text(&view, name)
    {
        view = open_menu(app, ctx, time - 0.12, "PTSR  ▾");
    }
    let mut spot = label(&view, name);
    let mut still = 0;
    for step in 0..8 {
        let at = time - 0.11 + 0.01 * step as f64;
        let picture = frame(app, ctx, at, vec![egui::Event::PointerMoved(spot)]);
        let next = label(&picture, name);
        if (next - spot).length() < 0.01 {
            still += 1;
            if still == 2 {
                return frame(app, ctx, time, click(spot));
            }
        } else {
            still = 0;
        }
        spot = next;
    }
    panic!("the layout around {name} did not settle");
}
pub(super) fn text_fonts(output: &FullOutput) -> Vec<(String, egui::FontId)> {
    fn walk(shape: &Shape, out: &mut Vec<(String, egui::FontId)>) {
        match shape {
            Shape::Vec(items) => {
                for item in items {
                    walk(item, out);
                }
            }
            Shape::Text(text) => {
                if let Some(section) = text.galley.job.sections.first() {
                    out.push((text.galley.job.text.clone(), section.format.font_id.clone()));
                }
            }
            _ => {}
        }
    }
    let mut out = vec![];
    for shape in &output.shapes {
        walk(&shape.shape, &mut out);
    }
    out
}
pub(super) fn text_colors(output: &FullOutput) -> Vec<(String, Color32)> {
    fn walk(shape: &Shape, out: &mut Vec<(String, Color32)>) {
        match shape {
            Shape::Vec(items) => {
                for item in items {
                    walk(item, out);
                }
            }
            Shape::Text(text) => {
                let color = text
                    .override_text_color
                    .or_else(|| {
                        text.galley
                            .job
                            .sections
                            .first()
                            .map(|section| section.format.color)
                    })
                    .unwrap_or(text.fallback_color);
                out.push((text.galley.job.text.clone(), color));
            }
            _ => {}
        }
    }
    let mut out = vec![];
    for shape in &output.shapes {
        walk(&shape.shape, &mut out);
    }
    out
}
pub(super) fn label(output: &FullOutput, name: &str) -> Pos2 {
    inspect(output)
        .0
        .into_iter()
        .find(|(s, _)| s == name)
        .unwrap_or_else(|| panic!("missing render label {name}"))
        .1
}
pub(super) fn has_text(output: &FullOutput, text: &str) -> bool {
    inspect(output).0.iter().any(|(s, _)| s.contains(text))
}

fn local_chord(modifiers: egui::Modifiers, pressed: bool) -> egui::Event {
    egui::Event::Key {
        key: Key::T,
        physical_key: Some(Key::T),
        modifiers,
        pressed,
        repeat: false,
    }
}

#[test]
fn local_shortcut_uses_keydown_not_modifiers_at_frame_end() {
    use egui::Modifiers as M;
    let (mut app, _tx, cmd) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let chord = M::CTRL | M::SHIFT;
    for modifiers in [M::CTRL, M::SHIFT, chord | M::ALT, chord | M::MAC_CMD] {
        frame(
            &mut app,
            &ctx,
            0.1,
            vec![local_chord(modifiers, true), local_chord(M::NONE, false)],
        );
        assert!(app.ws.active.is_none());
    }
    frame(
        &mut app,
        &ctx,
        0.2,
        vec![local_chord(chord, true), local_chord(M::NONE, false)],
    );
    let active = app
        .ws
        .active
        .expect("quick key release must still open a tab");
    assert!(matches!(cmd.try_recv(), Ok(Command::OpenLocal {pane,..}) if pane == active));
    assert!(
        !cmd.try_iter()
            .any(|c| matches!(c, Command::OpenLocal { .. } | Command::Input { .. }))
    );
    ctx.input(|i| {
        assert!(!i.events.contains(&local_chord(chord, true)));
        assert!(i.events.contains(&local_chord(M::NONE, false)));
    });
}

#[test]
fn local_shortcut_does_not_repeat_or_steal_another_views_input() {
    let chord = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
    for case in ["dialog", "rdp", "prompt", "previous prompt", "repeat"] {
        let (mut app, _tx, cmd) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.pick("ssh-1");
        match case {
            "dialog" => app.dialog = Some(Dialog::About),
            "rdp" => {
                app.ws.snapshot.profiles[0].protocol = Protocol::Rdp;
                app.ws.connect();
                assert_eq!(app.ws.active_tab().unwrap().protocol, Some(Protocol::Rdp));
            }
            "prompt" => {
                app.ws.connect_interactive();
                let pane = app.ws.active.unwrap();
                app.ws.event(Event::Interactive {
                    pane,
                    round: 1,
                    title: String::new(),
                    instructions: String::new(),
                    fields: vec!["Field".into()],
                });
                assert_eq!(app.ws.active_interactive(), Some((pane, 1)));
            }
            "previous prompt" => app.shown_interactive = Some((1, 1)),
            "repeat" => {
                frame(
                    &mut app,
                    &ctx,
                    0.1,
                    vec![local_chord(egui::Modifiers::NONE, true)],
                );
            }
            _ => unreachable!(),
        }
        let before = app.ws.active;
        let _ = ctx.run_ui(
            RawInput {
                modifiers: chord,
                events: vec![local_chord(chord, true)],
                ..Default::default()
            },
            |ui| app.show(ui),
        );
        assert_eq!(app.ws.active, before, "{case}");
        assert!(
            !cmd.try_iter()
                .any(|c| matches!(c, Command::OpenLocal { .. })),
            "{case}"
        );
    }
}

#[test]
fn find_chord_requires_a_fresh_exact_press() {
    use egui::Modifiers as M;
    let (mut app, _tx, _cmd) = fixture();
    let ctx = egui::Context::default();
    app.ws.local();
    let id = app.ws.active.unwrap();
    frame(&mut app, &ctx, 0., vec![]);
    let chord = M::CTRL | M::SHIFT | M::COMMAND;
    let mut send = |time, modifiers, pressed, expected: bool| {
        let key = egui::Event::Key {
            key: Key::F,
            physical_key: Some(Key::F),
            modifiers,
            pressed,
            repeat: false,
        };
        frame(&mut app, &ctx, time, vec![key]);
        assert_eq!(
            app.ws
                .tab_mut(id)
                .unwrap()
                .term_mut()
                .unwrap()
                .find
                .is_some(),
            expected
        );
        ctx.input(|i| {
            assert_eq!(
                i.events
                    .iter()
                    .any(|e| matches!(e, egui::Event::Key { key: Key::F, .. })),
                !expected
            )
        });
    };
    send(0.1, chord | M::ALT, true, false);
    send(0.2, chord, true, false);
    send(0.3, chord, false, false);
    send(0.4, chord, true, true);
}

#[test]
fn find_repeated_submissions_allow_long_scans_to_finish() {
    use egui::Modifiers as M;
    for submit in [Some(M::NONE), Some(M::SHIFT), None] {
        let (mut app, event, cmd) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.local();
        let id = app.ws.active.unwrap();
        cmd.recv().unwrap();
        event
            .send(Event::State {
                pane: id,
                stage: Stage::Connected,
                message: String::new(),
            })
            .unwrap();
        app.focus_terminal = true;
        frame(&mut app, &ctx, 0.1, vec![]);
        let rows = format!(
            "hit\r\n{}hit\r\n{}hit",
            "row\r\n".repeat(120),
            "row\r\n".repeat(120)
        );
        event
            .send(Event::Bytes {
                pane: id,
                bytes: rows.into_bytes(),
            })
            .unwrap();
        frame(&mut app, &ctx, 0.2, vec![]);
        let key = |key, modifiers| egui::Event::Key {
            key,
            modifiers,
            physical_key: Some(key),
            pressed: true,
            repeat: false,
        };
        frame(&mut app, &ctx, 0.3, vec![key(Key::F, M::CTRL | M::SHIFT)]);
        frame(&mut app, &ctx, 0.4, vec![egui::Event::Text("hit".into())]);
        let output = frame(&mut app, &ctx, 0.5, vec![]);
        let search = label(
            &output,
            app.ws.snapshot.settings.language.text("Искать", "Search"),
        );
        let term = app.ws.tab_mut(id).unwrap().term_mut().unwrap();
        let history = term.screen().scrollback_len();
        assert!(history > 128);
        // Even when the time budget expires, advance processes at least one row.
        let budget = history + usize::from(term.screen().size().0.get()) + 1;
        frame(&mut app, &ctx, 0.6, vec![egui::Event::PointerMoved(search)]);
        for i in 0..budget {
            let events = match submit {
                Some(mods) => vec![key(Key::Enter, mods)],
                None => click(search),
            };
            frame(&mut app, &ctx, 0.7 + i as f64 * 0.05, events);
            let term = app.ws.tab_mut(id).unwrap().term_mut().unwrap();
            let find = term.find.as_ref().unwrap();
            if find.done() {
                break;
            }
            assert!(find.busy());
            if i > 0 {
                assert!(!find.hits.is_empty(), "lost first row: {submit:?}");
            }
        }
        let term = app.ws.tab_mut(id).unwrap().term_mut().unwrap();
        let find = term.find.as_ref().unwrap();
        assert!(find.done(), "{submit:?}");
        assert_eq!(find.hits.len(), 3);
        assert_eq!(
            find.index,
            if submit == Some(M::SHIFT) {
                2
            } else {
                usize::from(submit.is_some())
            }
        );
        assert!(!cmd.try_iter().any(|c| matches!(c, Command::Input { .. })));
    }
}

#[test]
fn find_shortcuts_and_dismissal_do_not_forward_input_into_a_live_pty() {
    let (mut app, event, cmd) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.local();
    let id = app.ws.active.unwrap();
    let _ = cmd.recv().unwrap();
    event
        .send(Event::State {
            pane: id,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    app.focus_terminal = true;
    frame(&mut app, &ctx, 0.1, vec![]);
    event
        .send(Event::Bytes {
            pane: id,
            bytes: b"proof\r\nproof\r\nproof".to_vec(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    cmd.try_iter().for_each(drop);
    let key = |key, modifiers| egui::Event::Key {
        key,
        modifiers,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
    };
    frame(
        &mut app,
        &ctx,
        0.3,
        vec![key(Key::F, egui::Modifiers::CTRL | egui::Modifiers::SHIFT)],
    );
    assert!(
        app.ws
            .tab_mut(id)
            .unwrap()
            .term_mut()
            .unwrap()
            .find
            .is_some()
    );
    frame(&mut app, &ctx, 0.4, vec![egui::Event::Text("proof".into())]);
    let query = &app
        .ws
        .tab_mut(id)
        .unwrap()
        .term_mut()
        .unwrap()
        .find
        .as_ref()
        .unwrap()
        .query;
    assert_eq!(query, "proof");
    frame(
        &mut app,
        &ctx,
        0.5,
        vec![key(Key::Enter, egui::Modifiers::NONE)],
    );
    frame(&mut app, &ctx, 0.6, vec![]);
    let current = |app: &mut PtsrApp| {
        let term = app.ws.tab_mut(id).unwrap().term_mut().unwrap();
        let find = term.find.as_ref().unwrap();
        assert_eq!(find.hits.len(), 3);
        find.index
    };
    assert_eq!(current(&mut app), 0);
    // With only two hits, forward and backward produce the same index.
    use egui::Modifiers as Mods;
    for (time, mods, expected) in [
        (0.65, Mods::SHIFT, 2),
        (0.67, Mods::NONE, 0),
        (0.69, Mods::NONE, 1),
        (0.71, Mods::ALT, 1),
        (0.73, Mods::CTRL, 1),
        (0.75, Mods::ALT | Mods::SHIFT, 1),
        (0.77, Mods::SHIFT, 0),
    ] {
        frame(&mut app, &ctx, time, vec![key(Key::Enter, mods)]);
        assert_eq!(current(&mut app), expected, "{mods:?}");
    }
    // A click beats the opposing Enter; two keyboard directions cancel.
    let lang = app.ws.snapshot.settings.language;
    for (time, button, mods, expected) in [
        (0.78, lang.text("Назад", "Previous match"), Mods::NONE, 2),
        (0.79, lang.text("Вперёд", "Next match"), Mods::SHIFT, 0),
    ] {
        let out = frame(&mut app, &ctx, time - 0.008, vec![]);
        let pos = label(&out, button);
        frame(
            &mut app,
            &ctx,
            time - 0.004,
            vec![egui::Event::PointerMoved(pos)],
        );
        let mut events = click(pos);
        events.push(key(Key::Enter, mods));
        frame(&mut app, &ctx, time, events);
        assert_eq!(current(&mut app), expected, "{button}");
    }
    frame(
        &mut app,
        &ctx,
        0.795,
        vec![key(Key::Enter, Mods::SHIFT), key(Key::Enter, Mods::NONE)],
    );
    assert_eq!(current(&mut app), 0);
    frame(
        &mut app,
        &ctx,
        0.8,
        vec![
            key(Key::Escape, egui::Modifiers::NONE),
            egui::Event::Text("search-tail".into()),
        ],
    );
    assert!(
        app.ws
            .tab_mut(id)
            .unwrap()
            .term_mut()
            .unwrap()
            .find
            .is_none()
    );
    assert!(
        !cmd.try_iter().any(|c| matches!(c, Command::Input { .. })),
        "a find event leaked into the PTY"
    );
    frame(&mut app, &ctx, 0.9, vec![]);
    frame(
        &mut app,
        &ctx,
        1.0,
        vec![egui::Event::Text("direct".into())],
    );
    assert_eq!(
        cmd.try_iter()
            .filter(|c| matches!(c,Command::Input{pane,bytes}if *pane==id&&bytes==b"direct"))
            .count(),
        1
    );
}

const MENU_SIZE: Vec2 = Vec2::new(433., 280.);

fn menu_label(view: &FullOutput, name: &str) -> Option<Pos2> {
    visible_label(view, name, MENU_SIZE)
}

fn visible_label(view: &FullOutput, name: &str, size: Vec2) -> Option<Pos2> {
    fn center(shape: &Shape, clip: Rect, name: &str) -> Option<Pos2> {
        match shape {
            Shape::Vec(items) => items.iter().find_map(|s| center(s, clip, name)),
            Shape::Text(t) if t.galley.job.text == name => {
                let r = t.galley.rect.translate(t.pos.to_vec2());
                clip.contains_rect(r).then(|| r.center())
            }
            _ => None,
        }
    }
    let screen = Rect::from_min_size(Pos2::ZERO, size);
    view.shapes
        .iter()
        .find_map(|s| center(&s.shape, screen.intersect(s.clip_rect), name))
}

#[test]
fn profile_command_icons_activate_their_own_label() {
    for lang in [Language::Ru, Language::En] {
        let t = |a, b| lang.text(a, b);
        for (command, title) in [
            (
                t("Импорт", "Import"),
                t("Импорт подключений", "Import sessions"),
            ),
            (
                t("Экспорт", "Export"),
                t("Экспорт подключений", "Export sessions"),
            ),
        ] {
            let (mut app, _events, commands) = fixture();
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut time = 0.;
            let mut step = |app: &mut PtsrApp, events| {
                time += 0.05;
                frame_at(app, &ctx, time, events, MENU_SIZE)
            };
            step(&mut app, vec![]);
            app.ws.snapshot.settings.language = lang;
            let view = step(&mut app, vec![]);
            let menu = menu_label(&view, "PTSR  ▾").unwrap();
            step(&mut app, vec![egui::Event::PointerMoved(menu)]);
            step(&mut app, click(menu));
            let root = step(&mut app, vec![]);
            let profiles = menu_label(&root, t("Профили", "Profiles")).unwrap();
            let flyout = step(&mut app, vec![egui::Event::PointerMoved(profiles)]);
            let text = menu_label(&flyout, command).expect("first hover opens submenu");
            let tree = flyout.platform_output.accesskit_update.as_ref().unwrap();
            let mut nodes = tree
                .nodes
                .iter()
                .filter(|(_, n)| n.label() == Some(command));
            let (_, node) = nodes.next().unwrap();
            assert!(nodes.next().is_none() && node.supports_action(egui::accesskit::Action::Click));
            let b = node.bounds().unwrap();
            let icon = flyout
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    Shape::LineSegment {
                        points: [a, bp], ..
                    } if a.x == bp.x
                        && (a.y - bp.y).abs() > 4.
                        && a.x >= b.x0 as f32
                        && a.x < text.x
                        && (a.y + bp.y - 2. * text.y).abs() < 6.
                        && s.clip_rect.contains(*a)
                        && s.clip_rect.contains(*bp) =>
                    {
                        Some(a.lerp(*bp, 0.5))
                    }
                    _ => None,
                })
                .expect("vector shaft inside button");
            let mut down = click(icon);
            let up = down.pop().unwrap();
            step(&mut app, down);
            assert!(!app.ws.exchange.opened());
            step(&mut app, vec![up]);
            assert!(app.ws.exchange.opened());
            step(&mut app, vec![]);
            let form = step(&mut app, vec![]);
            assert!(inspect(&form).0.iter().any(|(label, _)| label == title));
            assert!(commands.try_recv().is_err());
        }
    }
}

#[test]
fn compact_menu_submenu_and_keyboard() {
    for language in [Language::Ru, Language::En] {
        let profiles = language.text("Профили", "Profiles");
        let sessions = language.text("Сессии", "Sessions");
        let about = language.text("О приложении", "About");
        for action in [Some(Key::Enter), Some(Key::Space), None] {
            let (mut app, _events, commands) = fixture();
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut time = 0.;
            let mut step = |app: &mut PtsrApp, events| {
                time += 0.05;
                frame_at(app, &ctx, time, events, MENU_SIZE)
            };
            step(&mut app, vec![]);
            app.ws.snapshot.settings.language = language;
            app.ws.snapshot.profiles[0].protocol = Protocol::Rdp;
            app.ws.pick("ssh-1");
            app.sidebar = false;
            let mut view = step(&mut app, vec![]);
            for name in ["PTSR  ▾", profiles, sessions] {
                let pos = menu_label(&view, name)
                    .unwrap_or_else(|| panic!("clipped {name} {:?}", inspect(&view).0));
                let hover = step(&mut app, vec![egui::Event::PointerMoved(pos)]);
                assert_eq!(menu_label(&hover, name), Some(pos));
                // Click immediately after the first hover, even for a newly measured submenu.
                step(&mut app, click(pos));
                step(&mut app, vec![]);
                view = step(&mut app, vec![]);
                if action.is_some() {
                    break;
                }
            }
            if let Some(key) = action {
                assert!(menu_label(&view, about).is_none());
                for _ in 0..40 {
                    step(&mut app, plain_key(Key::Tab));
                    let mut release = plain_key(Key::Tab);
                    if let egui::Event::Key { pressed, .. } = &mut release[0] {
                        *pressed = false;
                    }
                    view = step(&mut app, release);
                    let tree = view.platform_output.accesskit_update.as_ref().unwrap();
                    if tree
                        .nodes
                        .iter()
                        .any(|(id, node)| *id == tree.focus && node.label() == Some(about))
                    {
                        break;
                    }
                }
                for _ in 0..8 {
                    view = step(&mut app, vec![]);
                }
                let tree = view.platform_output.accesskit_update.as_ref().unwrap();
                assert!(
                    tree.nodes
                        .iter()
                        .any(|(id, node)| *id == tree.focus && node.label() == Some(about)),
                    "Tab did not reach {about}"
                );
                assert!(
                    menu_label(&view, about).is_some(),
                    "focused but clipped {about}"
                );
                step(&mut app, plain_key(key));
                assert!(matches!(app.dialog, Some(Dialog::About)));
            } else {
                assert!(app.sidebar && !app.files && app.dialog.is_none());
                assert!(menu_label(&view, profiles).is_none());
            }
            assert_eq!(app.ws.snapshot.settings.language, language);
            assert!(commands.try_recv().is_err());
        }
    }
}

#[test]
fn compact_menu_reaches_rdp_and_tail_commands() {
    for language in [Language::Ru, Language::En] {
        for interface in ptsr_model::Interface::ALL {
            let t = |a, b| language.text(a, b);
            let about = t("О приложении", "About");
            let tone = t("RDP: отправить тестовый сигнал", "RDP: send test tone");
            let switch = t("Язык: Русский", "Language: English");
            let drafts = t("Черновики…", "Drafts…");
            let duplex = t("RDP: звук в обе стороны", "RDP: two-way sound check");
            let reader = t("RDP: проверить считыватель", "RDP: check reader");
            let restricted = t(
                "RDP: без диска и обмена текстом",
                "RDP: no drive or text sharing",
            );
            for target in [about, tone, duplex, reader, restricted, switch, drafts] {
                let (mut app, _tx, commands) = fixture();
                let ctx = egui::Context::default();
                let mut time = 0.;
                let mut step = |app: &mut PtsrApp, events| {
                    time += 0.05;
                    frame_at(app, &ctx, time, events, MENU_SIZE)
                };
                step(&mut app, vec![]);
                app.ws.snapshot.settings.interface = interface;
                app.ws.snapshot.settings.language = language;
                app.ws.snapshot.profiles[0].protocol = Protocol::Rdp;
                app.ws.pick("ssh-1");
                let mut expected = app.ws.snapshot.settings.clone();
                let top = step(&mut app, vec![]);
                for name in [t("Новая сессия", "New session"), t("Настройки", "Settings")]
                {
                    assert!(menu_label(&top, name).is_some(), "clipped {name}");
                }
                let start = menu_label(&top, "PTSR  ▾").unwrap();
                step(&mut app, vec![egui::Event::PointerMoved(start)]);
                step(&mut app, click(start));
                step(&mut app, vec![]);
                let mut shown = step(&mut app, vec![]);
                if menu_label(&shown, target).is_none() {
                    let over =
                        menu_label(&shown, t("Профили", "Profiles")).unwrap() + Vec2::new(0., 95.);
                    step(
                        &mut app,
                        vec![
                            egui::Event::PointerMoved(over),
                            egui::Event::MouseWheel {
                                unit: egui::MouseWheelUnit::Line,
                                delta: Vec2::new(0., -15.),
                                phase: egui::TouchPhase::Move,
                                modifiers: egui::Modifiers::NONE,
                            },
                        ],
                    );
                    for _ in 0..15 {
                        shown = step(&mut app, vec![]);
                    }
                }
                let pos = menu_label(&shown, target).unwrap_or_else(|| {
                    panic!(
                        "inaccessible {target} {interface:?}: {:?}",
                        inspect(&shown).0
                    )
                });
                let hovered = step(&mut app, vec![egui::Event::PointerMoved(pos)]);
                assert_eq!(menu_label(&hovered, target), Some(pos));
                step(&mut app, click(pos));
                if target == about {
                    assert!(matches!(app.dialog, Some(Dialog::About)));
                } else if target == restricted {
                    assert!(
                        matches!(&app.dialog,Some(Dialog::RdpRestricted(p)) if p == &app.ws.snapshot.profiles[0])
                    );
                } else if target == reader {
                    assert!(
                        matches!(&app.dialog,Some(Dialog::ReaderOnce(p)) if p == &app.ws.snapshot.profiles[0])
                    );
                } else if target == duplex {
                    assert!(
                        matches!(&app.dialog,Some(Dialog::DuplexOnce(p)) if p == &app.ws.snapshot.profiles[0])
                    );
                } else if target == tone {
                    assert!(
                        matches!(&app.dialog,Some(Dialog::ToneOnce(p)) if p == &app.ws.snapshot.profiles[0])
                    );
                } else if target == switch {
                    expected.language = if language == Language::En {
                        Language::Ru
                    } else {
                        Language::En
                    };
                    assert!(app.dialog.is_none());
                    assert!(
                        matches!(commands.try_recv(),Ok(Command::SaveSettings(s)) if s == expected)
                    );
                } else {
                    assert!(matches!(app.dialog, Some(Dialog::Drafts)));
                    assert!(matches!(commands.try_recv(), Ok(Command::ListDrafts)));
                }
                assert_eq!(app.ws.snapshot.settings, expected);
                assert!(commands.try_recv().is_err());
            }
        }
    }
}

#[test]
fn interface_picker_on_minimum_window_changes_only_layout() {
    use ptsr_model::{Interface, UiFontWeight};
    let size = Vec2::new(650.0, 420.0) / 1.5;
    for language in [Language::Ru, Language::En] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        let mut expected = Settings {
            language,
            theme: Theme::BlackGreen,
            ui_font_weight: UiFontWeight::Bold,
            ui_scale_percent: 150,
            ..Default::default()
        };
        events
            .send(Event::Snapshot(Snapshot {
                settings: expected.clone(),
                ..Default::default()
            }))
            .unwrap();
        let mut time = 0.0;
        let mut press = |app: &mut PtsrApp, name: &str| {
            for _ in 0..3 {
                time += 0.05;
                frame_at(app, &ctx, time, vec![], size);
            }
            time += 0.05;
            let view = frame_at(app, &ctx, time, vec![], size);
            let pos = label(&view, name);
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            assert!(
                view.shapes.iter().any(|s| {
                    let Shape::Text(text) = &s.shape else {
                        return false;
                    };
                    let rect = text.galley.rect.translate(text.pos.to_vec2());
                    text.galley.job.text == name
                        && screen.intersect(s.clip_rect).contains_rect(rect)
                }),
                "clipped {name} at {pos:?}"
            );
            time += 0.1;
            click_at_size(app, &ctx, time, pos, size);
        };
        for mode in [
            Interface::ClassicPro,
            Interface::Workspace,
            Interface::Graphite,
        ] {
            press(&mut app, language.text("Настройки", "Settings"));
            press(&mut app, expected.interface.name());
            press(&mut app, mode.name());
            assert_eq!(app.ws.snapshot.settings, expected);
            assert!(commands.try_recv().is_err());
            press(&mut app, language.text("Сохранить", "Save"));
            expected.interface = mode;
            assert!(app.dialog.is_none());
            assert_eq!(app.ws.snapshot.settings, expected);
            assert!(matches!(commands.try_recv(), Ok(Command::SaveSettings(s)) if s == expected));
            assert!(commands.try_recv().is_err());
        }
    }
}

#[test]
fn quick_theme_button_keeps_each_interface_and_its_commands() {
    use ptsr_model::Interface;
    for interface in Interface::ALL {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        let mut expected = Settings {
            interface,
            ui_font_weight: ptsr_model::UiFontWeight::Bold,
            ui_scale_percent: 125,
            ..Default::default()
        };
        events
            .send(Event::Snapshot(Snapshot {
                settings: expected.clone(),
                ..Default::default()
            }))
            .unwrap();
        frame(&mut app, &ctx, 0.0, vec![]);
        let mut time = 0.5;
        for theme in [Theme::Dark, Theme::BlackGreen, Theme::Light] {
            click_text(&mut app, &ctx, time, "Тема");
            expected.theme = theme;
            assert!(matches!(commands.try_recv(), Ok(Command::SaveSettings(s)) if s == expected));
            let view = frame(&mut app, &ctx, time + 0.1, vec![]);
            assert_eq!(app.ws.snapshot.settings, expected);
            assert_eq!(has_text(&view, ">_"), interface == Interface::Workspace);
            assert_eq!(
                has_text(&view, "Боковая панель"),
                interface == Interface::ClassicPro
            );
            assert!(inspect(&view).1.contains(&rgb(theme.palette().toolbar_bg)));
            assert!(commands.try_recv().is_err());
            time += 0.5;
        }
    }
}

#[test]
fn quick_theme_cycles_without_touching_other_settings() {
    let (mut app, _, commands) = fixture();
    let original = Settings {
        ui_scale_percent: 125,
        ui_font_weight: ptsr_model::UiFontWeight::Bold,
        font_size: 19,
        ..Settings::default()
    };
    app.ws.snapshot.settings = original.clone();
    for theme in [Theme::Dark, Theme::BlackGreen, Theme::Light] {
        app.set_theme();
        let expected = Settings {
            theme,
            ..original.clone()
        };
        assert_eq!(app.ws.snapshot.settings, expected);
        assert!(matches!(commands.try_recv().unwrap(),Command::SaveSettings(s) if s==expected));
    }
}
#[test]
fn frames_render_both_palettes_languages_and_click_tree_once() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let light = frame(&mut app, &ctx, 0.05, vec![]);
    assert!(has_text(&light, "Сессии пользователя"));
    assert!(
        inspect(&light)
            .1
            .contains(&rgb(Theme::Light.palette().toolbar_bg))
    );
    assert!(
        !ctx.tessellate(light.shapes.clone(), light.pixels_per_point)
            .is_empty()
    );
    click_at(&mut app, &ctx, 0.1, label(&light, "Тема"));
    assert!(
        matches!(commands.try_recv().unwrap(),Command::SaveSettings(s) if s.theme==Theme::Dark)
    );
    let dark = frame(&mut app, &ctx, 0.15, vec![]);
    assert!(
        inspect(&dark)
            .1
            .contains(&rgb(Theme::Dark.palette().toolbar_bg))
    );
    let dark = open_menu(&mut app, &ctx, 0.38, "PTSR  ▾");
    click_at(&mut app, &ctx, 0.45, label(&dark, "Язык: Русский"));
    assert!(
        matches!(commands.try_recv().unwrap(),Command::SaveSettings(s) if s.language==Language::En && s.theme==Theme::Dark)
    );
    let english = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&english, "User sessions"));
    let row = label(&english, "QA target");
    click_at(&mut app, &ctx, 1.2, row);
    assert_eq!(app.ws.selected.as_deref(), Some("ssh-1"));
    assert!(commands.try_recv().is_err());
    click_at(&mut app, &ctx, 1.3, row);
    assert!(
        matches!(commands.try_recv().unwrap(),Command::ConnectChecked{target,..} if target.id=="ssh-1")
    );
    assert!(commands.try_recv().is_err());
}

#[test]
fn challenge_default_cancel_and_failed_connection_remain_separate() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("not a connect")
    };
    events
        .send(Event::Trust {
            name_mismatch: false,
            pane,
            host: "fixture.invalid".into(),
            port: 22,
            fingerprint: "SHA256:fixture".into(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let trust = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&trust, "SHA256:fixture"));
    events
        .send(Event::Password {
            pane,
            label: "premature QA password".into(),
        })
        .unwrap();
    let still_trust = frame(&mut app, &ctx, 0.25, vec![]);
    assert!(!has_text(&still_trust, "Использовать файл ключа SSH"));
    assert_eq!(app.ws.challenges.len(), 1);
    let enter = egui::Event::Key {
        key: Key::Enter,
        physical_key: Some(Key::Enter),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    frame(&mut app, &ctx, 0.3, vec![enter]);
    assert!(
        matches!(commands.try_recv().unwrap(),Command::AnswerTrust{pane:p,accept:false,..} if pane==p)
    );
    assert_ne!(app.ws.tab(pane).unwrap().stage, Stage::Connected);
    events
        .send(Event::State {
            pane,
            stage: Stage::Failed,
            message: "QA backend refused trust".into(),
        })
        .unwrap();
    let failed = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&failed, "QA backend refused trust"));
    assert!(commands.try_recv().is_err());
}

#[test]
fn sftp_correlates_pane_and_request_and_vt_replies_only_to_owner() {
    let (mut app, _events, commands) = fixture();
    app.ws.poll();
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("not a connect")
    };
    app.ws.list(pane, ".".into());
    assert!(commands.try_recv().is_err());
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.list(pane, "/one".into());
    app.ws.list(pane, "/two".into());
    let Command::ListDir { request: stale, .. } = commands.try_recv().unwrap() else {
        panic!("not a list")
    };
    let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
        panic!("not a list")
    };
    let entries = vec![Entry {
        name: "log.txt".into(),
        is_dir: false,
        size: Some(12),
        mode: None,
    }];
    app.ws.event(Event::Directory {
        pane,
        request: stale,
        path: "/one".into(),
        entries: vec![],
    });
    app.ws.event(Event::Directory {
        pane: pane + 999,
        request,
        path: "/wrong".into(),
        entries: vec![],
    });
    assert_eq!(app.ws.tab(pane).unwrap().sftp.pending, Some(request));
    app.ws.event(Event::Directory {
        pane,
        request,
        path: "/two".into(),
        entries: entries.clone(),
    });
    assert_eq!(app.ws.tab(pane).unwrap().sftp.entries, entries);
    app.ws.event(Event::Bytes {
        pane,
        bytes: b"\x1b[3;9H\x1b[6".to_vec(),
    });
    assert!(commands.try_recv().is_err());
    app.ws.event(Event::Bytes {
        pane,
        bytes: b"n".to_vec(),
    });
    assert!(
        matches!(commands.try_recv().unwrap(),Command::Input{pane:p,bytes} if pane==p && bytes==b"\x1b[3;9R")
    );
    app.ws.close(pane);
    assert!(matches!(commands.try_recv().unwrap(),Command::Close(p) if pane==p));
    app.ws.event(Event::Bytes {
        pane,
        bytes: b"\x1b[6n".to_vec(),
    });
    assert!(commands.try_recv().is_err());
}

#[test]
fn password_is_masked_in_render_and_never_appears_in_command_debug() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("not a connect")
    };
    events
        .send(Event::Password {
            pane,
            label: "QA prompt".into(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let prompt = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&prompt, "Одноразовый запрос пароля"));
    // The prompt must accept typing without a preparatory click.
    let masked = frame(
        &mut app,
        &ctx,
        0.4,
        vec![egui::Event::Text("qa-secret-unique".into())],
    );
    assert!(!has_text(&masked, "qa-secret-unique"));
    assert!(has_text(&masked, "•"));
    click_at(&mut app, &ctx, 0.8, label(&masked, "Отправить"));
    let command = commands.try_recv().unwrap();
    assert!(!format!("{command:?}").contains("qa-secret-unique"));
    assert!(
        matches!(command,Command::AnswerPassword{pane:p,answer} if pane==p && answer.expose()=="qa-secret-unique")
    );
    assert_ne!(app.ws.tab(pane).unwrap().stage, Stage::Connected);
    assert!(app.challenge_secret.empty());
}

#[test]
fn password_focus_paints_caret_and_full_border_and_does_not_trap_tab() {
    for theme in [Theme::Light, Theme::Dark, Theme::BlackGreen] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.snapshot.settings.theme = theme;
        app.pick_profile("ssh-1", true);
        let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
            panic!()
        };
        events
            .send(Event::Password {
                pane,
                label: "fixture".into(),
            })
            .unwrap();
        frame(&mut app, &ctx, 0.1, vec![]);
        frame(&mut app, &ctx, 0.2, vec![]);
        let shown = frame(&mut app, &ctx, 0.29, vec![]);
        let u = shown.platform_output.accesskit_update.as_ref().unwrap();
        let (id, n) = u
            .nodes
            .iter()
            .find(|(_, n)| n.role() == egui::accesskit::Role::PasswordInput)
            .unwrap();
        assert_eq!(u.focus, *id);
        assert!(n.value().is_none());
        let edge = shown
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Rect(r)
                    if r.rect.size() == Vec2::new(222., 24.)
                        && r.stroke.width == 2.
                        && r.stroke.color == rgb(theme.palette().accent) =>
                {
                    assert!(s.clip_rect.contains_rect(r.rect));
                    Some(r.rect)
                }
                _ => None,
            })
            .expect("whole focused field border");
        let caret = |out: &FullOutput| {
            out.shapes.iter().find_map(|s| match &s.shape {
                Shape::LineSegment { points, stroke }
                    if points[0].x == points[1].x
                        && edge.contains(points[0])
                        && edge.contains(points[1])
                        && stroke.width == 2. =>
                {
                    Some(points[0].x)
                }
                _ => None,
            })
        };
        let x = caret(&shown).expect("empty field caret");
        let typed = frame(&mut app, &ctx, 0.3, vec![egui::Event::Text("xyz".into())]);
        assert!(caret(&typed).unwrap() > x + 10.);
        assert!(!has_text(&typed, "xyz"));
        frame(&mut app, &ctx, 0.4, plain_key(Key::Tab));
        let blurred = frame(
            &mut app,
            &ctx,
            0.5,
            vec![egui::Event::Text("ignore".into())],
        );
        assert!(caret(&blurred).is_none());
        assert_eq!(app.challenge_secret.take().expose(), "xyz");
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn login_prompt_idle_timeout_keeps_optional_entry_distinct_from_expiry() {
    for (minutes, enabled, typed) in [
        (Some(1), true, false),
        (Some(1), false, true),
        (None, true, true),
        (Some(1), true, true),
        (Some(5), true, true),
    ] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.snapshot.settings.draft_idle_minutes = minutes;
        app.ws.snapshot.settings.time_login_prompts = enabled;
        app.pick_profile("ssh-1", true);
        let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
            panic!("expected SSH")
        };
        events
            .send(Event::Password {
                pane,
                label: "QA prompt".into(),
            })
            .unwrap();
        frame(&mut app, &ctx, 0.1, vec![]);
        click_text(&mut app, &ctx, 0.5, "Использовать файл ключа SSH");
        let form = frame(&mut app, &ctx, 0.9, vec![]);
        let pos = label(&form, "Абсолютный локальный путь") + Vec2::new(155., 0.);
        click_at(&mut app, &ctx, 1., pos);
        // Only path metadata is used. Intercept the command before any I/O.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        frame(
            &mut app,
            &ctx,
            1.2,
            vec![egui::Event::Text(path.to_string_lossy().into_owned())],
        );
        click_text(&mut app, &ctx, 2., "Введите пароль");
        if typed {
            for time in [3., 55.] {
                frame(&mut app, &ctx, time, vec![egui::Event::Text("a".into())]);
            }
        }
        let end = 55. + 60. * f64::from(minutes.unwrap_or(1));
        let before = frame(&mut app, &ctx, end - 0.1, vec![]);
        assert_eq!(
            inspect(&before).0.iter().filter(|(s, _)| s == "•").count(),
            if typed { 2 } else { 0 }
        );
        let mut down = click(label(&before, "Отправить"));
        let up = down.split_off(2);
        frame(&mut app, &ctx, end - 0.05, down);
        let after = frame(&mut app, &ctx, end, up);
        let expected = if enabled && minutes.is_some() && typed {
            assert!(commands.try_recv().is_err(), "stale Send accepted");
            assert!(app.challenge_secret.empty() && app.challenge_key.is_some());
            assert!(has_text(&after, "После простоя повторите ввод"));
            assert_eq!(app.ws.challenges.len(), 1);
            click_text(&mut app, &ctx, end + 1., "Отправить");
            assert!(commands.try_recv().is_err());
            click_text(&mut app, &ctx, end + 2., "Введите пароль");
            frame(
                &mut app,
                &ctx,
                end + 3.,
                vec![egui::Event::Text("b".into())],
            );
            click_text(&mut app, &ctx, end + 4., "Отправить");
            Some("b")
        } else {
            typed.then_some("aa")
        };
        assert!(
            matches!(commands.try_recv(), Ok(Command::AnswerKeyFile { pane: p, path: file, saved: None, passphrase }) if p == pane && file == path && passphrase.as_ref().map(|s| s.expose()) == expected)
        );
        assert!(commands.try_recv().is_err() && app.ws.challenges.is_empty());
    }
}

#[test]
fn draft_idle_timeout_blocks_stale_save_until_fresh_input() {
    for account in [true, false] {
        for minutes in [None, Some(1), Some(5)] {
            let (mut app, _events, commands) = fixture();
            let ctx = egui::Context::default();
            frame(&mut app, &ctx, 0., vec![]);
            app.ws.snapshot.settings.draft_idle_minutes = minutes;
            let p = app.ws.snapshot.profiles[0].clone();
            app.dialog = Some(if account {
                Dialog::Account(crate::forms::AccountForm::new(Some(
                    ptsr_model::AccountMeta {
                        id: "a1".into(),
                        name: "Sample".into(),
                        username: "qa".into(),
                    },
                )))
            } else {
                Dialog::Profile(ProfileForm::new(Some(p), String::new()))
            });
            frame(&mut app, &ctx, 0.5, vec![]);
            if !account {
                click_text(&mut app, &ctx, 1., "Не менять");
                frame(&mut app, &ctx, 1.5, vec![]);
                click_text(&mut app, &ctx, 2., "Ввести вручную");
            }
            click_text(&mut app, &ctx, 3., "Введите пароль");
            let type_at = |app: &mut PtsrApp, time, s: &str| {
                frame(app, &ctx, time, vec![egui::Event::Text(s.into())])
            };
            assert!(has_text(&type_at(&mut app, 4., "a"), "•"));
            type_at(&mut app, 50., "b");
            let end = 50. + 60. * f64::from(minutes.unwrap_or(5));
            let before = frame(&mut app, &ctx, end - 0.1, vec![]);
            assert_eq!(
                inspect(&before).0.iter().filter(|(s, _)| s == "•").count(),
                2
            );
            let mut down = click(label(&before, "Сохранить"));
            let up = down.split_off(2);
            frame(&mut app, &ctx, end - 0.05, down);
            let after = frame(&mut app, &ctx, end, up);
            let expected = if minutes.is_some() {
                assert!(commands.try_recv().is_err(), "stale Save accepted");
                assert!(has_text(&after, "Введите пароль") && !has_text(&after, "•"));
                assert!(has_text(&after, "После простоя введите пароль заново"));
                click_text(&mut app, &ctx, end + 1., "Сохранить");
                assert!(commands.try_recv().is_err());
                click_text(&mut app, &ctx, end + 2., "Введите пароль");
                type_at(&mut app, end + 3., "c");
                click_text(&mut app, &ctx, end + 4., "Сохранить");
                "c"
            } else {
                "ab"
            };
            match commands.try_recv().unwrap() {
                Command::EditAccount {
                    id,
                    name,
                    username,
                    password: Some(value),
                } if account => {
                    assert!(
                        id == "a1"
                            && name == "Sample"
                            && username == "qa"
                            && value.expose() == expected
                    );
                }
                Command::SaveProfile {
                    draft,
                    password: ptsr_model::PasswordChange::New(value),
                } if !account => {
                    assert!(
                        draft.name == "QA target"
                            && draft.username == "qa"
                            && value.expose() == expected
                    );
                }
                _ => panic!("wrong save mode"),
            }
            assert!(commands.try_recv().is_err());
        }
    }
}

#[test]
fn draft_reveal_expires_without_extending_on_repaint() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    frame(&mut app, &ctx, 0., vec![]);
    let p = app.ws.snapshot.profiles[0].clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.5, vec![]);
    click_text(&mut app, &ctx, 1., "Не менять");
    frame(&mut app, &ctx, 1.5, vec![]);
    click_text(&mut app, &ctx, 2., "Ввести вручную");
    frame(&mut app, &ctx, 2.5, vec![]);
    let input = "Яж";
    let field = frame(&mut app, &ctx, 3., vec![egui::Event::Text(input.into())]);
    let (caption, _) = inspect(&field)
        .0
        .into_iter()
        .find(|(s, _)| s.starts_with("Показать"))
        .unwrap();
    let check = |out: &FullOutput, visible: bool| {
        let glyphs: String = inspect(out)
            .0
            .into_iter()
            .filter(|(s, _)| matches!(s.as_str(), "Я" | "ж" | "•"))
            .map(|(s, _)| s)
            .collect();
        assert!(glyphs == if visible { input } else { "••" });
        let nodes = &out.platform_output.accesskit_update.as_ref().unwrap().nodes;
        let flag = &nodes
            .iter()
            .find(|(_, n)| n.label() == Some(&caption))
            .unwrap()
            .1;
        assert_eq!(flag.toggled(), Some(visible.into()));
    };
    check(&field, false);
    let shown = click_text(&mut app, &ctx, 4., &caption);
    check(&frame(&mut app, &ctx, 13.9, vec![]), true);
    let expired = frame(&mut app, &ctx, 14., vec![]);
    assert!(
        has_text(&expired, "•"),
        "not masked at the ten-second deadline"
    );
    check(&expired, false);
    check(&shown, true);
    check(&click_text(&mut app, &ctx, 15., &caption), true);
    check(&click_text(&mut app, &ctx, 16., &caption), false);
    assert!(commands.try_recv().is_err());
}

#[test]
fn session_form_groups_follow_the_protocol() {
    for lang in [Language::Ru, Language::En] {
        let (mut app, _events, commands) = fixture();
        let ctx = egui::Context::default();
        let t = |a, b| lang.text(a, b);
        let size = Vec2::new(1120., 720.);
        let mut time = 0.;
        let mut step = |app: &mut PtsrApp, events| {
            time += 0.05;
            frame_at(app, &ctx, time, events, size)
        };
        step(&mut app, vec![]);
        app.ws.snapshot.settings.language = lang;
        app.new_profile();
        let sign_in = t("Вход", "Sign-in");
        let hit = |out: &FullOutput, name: &str| {
            visible_label(out, name, size).unwrap_or_else(|| panic!("not visible: {name}"))
        };
        for (protocol, next) in [("SSH", "Telnet"), ("Telnet", "RDP"), ("RDP", "SSH")] {
            for _ in 0..4 {
                step(&mut app, vec![]);
            }
            let view = step(&mut app, vec![]);
            let mut rows = vec![
                t("Профиль", "Profile"),
                t("Протокол", "Protocol"),
                t("Имя в списке подключений", "Connection display name"),
                t("Метки", "Tags"),
                t("Адрес сервера", "Server address"),
                t("Удалённый хост *", "Remote host *"),
                t("Порт *", "Port *"),
            ];
            if protocol == "Telnet" {
                assert!(!has_text(&view, sign_in));
                assert!(!has_text(&view, t("Пользователь *", "Username *")));
            } else {
                rows.extend([
                    sign_in,
                    t("Пользователь *", "Username *"),
                    t("Пароль", "Password"),
                ]);
            }
            let ys: Vec<_> = rows.iter().map(|name| hit(&view, name).y).collect();
            assert!(
                ys.windows(2).all(|pair| pair[0] < pair[1]),
                "{protocol}: {ys:?}"
            );
            let pos = hit(&view, protocol);
            step(&mut app, vec![egui::Event::PointerMoved(pos)]);
            step(&mut app, click(pos));
            let menu = step(&mut app, vec![]);
            let choice = hit(&menu, next);
            step(&mut app, click(choice));
        }
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn session_form_scroll_keeps_actions_in_view() {
    for lang in [Language::Ru, Language::En] {
        let (mut app, _events, commands) = fixture();
        let ctx = egui::Context::default();
        let t = |a, b| lang.text(a, b);
        let mut time = 0.;
        let mut step = |app: &mut PtsrApp, events| {
            time += 0.05;
            frame_at(app, &ctx, time, events, MENU_SIZE)
        };
        step(&mut app, vec![]);
        app.ws.snapshot.settings.language = lang;
        app.new_profile();
        let hit = |out: &FullOutput, name: &str| {
            visible_label(out, name, MENU_SIZE).unwrap_or_else(|| panic!("clipped: {name}"))
        };
        for _ in 0..6 {
            step(&mut app, vec![]);
        }
        let top = step(&mut app, vec![]);
        let over = hit(
            &top,
            t("Имя в списке подключений", "Connection display name"),
        );
        let save = t("Сохранить", "Save");
        let cancel = t("Отмена", "Cancel");
        let footer = |view: &FullOutput| [hit(view, save), hit(view, cancel)];
        let anchor = footer(&top);
        step(
            &mut app,
            vec![
                egui::Event::PointerMoved(over),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line,
                    delta: Vec2::new(0., -15.),
                    phase: egui::TouchPhase::Move,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        for _ in 0..15 {
            step(&mut app, vec![]);
        }
        let bottom = step(&mut app, vec![]);
        hit(&bottom, t("Пользователь *", "Username *"));
        hit(&bottom, t("Пароль", "Password"));
        assert_eq!(footer(&bottom), anchor);
        step(&mut app, click(anchor[1]));
        assert!(app.dialog.is_none());
        step(&mut app, vec![]);
        app.new_profile();
        for _ in 0..6 {
            step(&mut app, vec![]);
        }
        let again = step(&mut app, vec![egui::Event::Text("Demo".into())]);
        hit(&again, t("Профиль", "Profile"));
        hit(&again, "Demo");
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn session_form_focus_starts_at_name_then_moves_to_manual_password() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let p = app.ws.snapshot.profiles[0].clone();
    app.dialog = Some(Dialog::Profile(ProfileForm::new(Some(p), String::new())));
    frame(&mut app, &ctx, 0.1, vec![]);
    frame(&mut app, &ctx, 0.2, vec![]);
    let initial = frame(
        &mut app,
        &ctx,
        0.3,
        vec![egui::Event::Text("-edited".into())],
    );
    click_at(&mut app, &ctx, 0.4, label(&initial, "Не менять"));
    frame(&mut app, &ctx, 0.5, vec![]);
    let menu = frame(&mut app, &ctx, 0.6, vec![]);
    click_at(&mut app, &ctx, 0.7, label(&menu, "Ввести вручную"));
    frame(&mut app, &ctx, 0.8, vec![]);
    let typed = frame(
        &mut app,
        &ctx,
        0.9,
        vec![egui::Event::Text("qa-mask".into())],
    );
    assert!(has_text(&typed, "•"));
    assert!(!has_text(&typed, "qa-mask"));
    click_at(&mut app, &ctx, 1.0, label(&typed, "Сохранить"));
    assert!(
        matches!(commands.try_recv(),Ok(Command::SaveProfile{draft,password:ptsr_model::PasswordChange::New(s)}) if draft.name.contains("-edited") && s.expose()=="qa-mask")
    );
}

#[test]
fn telnet_needs_explicit_confirmation_and_never_uses_ssh_prompts_or_files() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let mut profile = app.ws.snapshot.profiles[0].clone();
    profile.id = "telnet".into();
    profile.protocol = Protocol::Telnet;
    profile.name = "Manual Telnet".into();
    profile.port = 23;
    app.ws.snapshot.profiles.push(profile);
    app.pick_profile("telnet", true);
    frame(&mut app, &ctx, 0.1, vec![]);
    let warning = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&warning, "открытым текстом"));
    assert!(commands.try_recv().is_err());
    click_at(
        &mut app,
        &ctx,
        0.4,
        label(&warning, "Подключиться без шифрования"),
    );
    let Command::ConnectChecked { pane, target, .. } = commands.try_recv().unwrap() else {
        panic!("expected a connection")
    };
    assert_eq!(target.id, "telnet");
    assert!(commands.try_recv().is_err());
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    events
        .send(Event::Password {
            pane,
            label: "not SSH".into(),
        })
        .unwrap();
    let connected = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(!has_text(&connected, "Одноразовый запрос пароля"));
    assert!(!has_text(&connected, "SFTP"));
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { pane: p, .. } if p == pane))
    );
    frame(
        &mut app,
        &ctx,
        0.6,
        vec![egui::Event::Text("manual".into())],
    );
    assert!(
        matches!(commands.try_recv().unwrap(), Command::Input { pane: p, bytes } if p == pane && bytes == b"manual")
    );
}

#[test]
fn ssh_automatically_lists_once_and_failed_list_can_be_retried() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    assert!(commands.try_recv().is_err());
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    let waiting = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&waiting, "Запрос каталога"));
    let Command::ListDir {
        pane: p,
        request,
        path,
    } = commands.try_recv().unwrap()
    else {
        panic!("expected automatic list")
    };
    assert_eq!((p, path.as_str()), (pane, "."));
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { .. }))
    );
    events
        .send(Event::DirectoryError {
            pane,
            request: request + 999,
            message: "stale error".into(),
        })
        .unwrap();
    events
        .send(Event::DirectoryError {
            pane: pane + 999,
            request,
            message: "foreign error".into(),
        })
        .unwrap();
    let waiting = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(has_text(&waiting, "Запрос каталога"));
    assert!(!has_text(&waiting, "error"));
    events
        .send(Event::DirectoryError {
            pane,
            request,
            message: "fixture permission denied".into(),
        })
        .unwrap();
    let refused = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&refused, "fixture permission denied"));
    assert!(!has_text(&refused, "Запрос каталога"));
    assert!(commands.try_recv().is_err());
    click_at(&mut app, &ctx, 0.55, label(&refused, "↻"));
    let Command::ListDir {
        pane: p,
        request: new,
        path,
    } = commands.try_recv().unwrap()
    else {
        panic!("expected retry")
    };
    assert_eq!((p, path.as_str()), (pane, "."));
    assert_ne!(request, new);
    events
        .send(Event::Directory {
            pane,
            request: new,
            path: "/fixture".into(),
            entries: vec![Entry {
                name: "unknown.txt".into(),
                size: None,
                is_dir: false,
                mode: None,
            }],
        })
        .unwrap();
    let listed = frame(&mut app, &ctx, 0.6, vec![]);
    file_cells(&listed, "unknown.txt", "—");
    assert!(!has_text(&listed, "SFTP error"));
    app.ws.local();
    let no_files = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(!has_text(&no_files, "SFTP"));
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::OpenLocal { .. }))
    );
}

#[test]
fn saved_key_choice_forgets_removed_entry_even_if_file_still_exists() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!()
    };
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    assert!(file.is_file());
    let first = format!(
        "ptsr-keys;1\nE\t1\ted25519\t{}\tAlpha\t\t/unused\n",
        "A".repeat(43)
    );
    let both = format!(
        "{first}E\t2\ted25519\t{}\tBravo\t\t{}\nD\t1\n",
        "B".repeat(43),
        file.display()
    );
    events.send(Event::Keys(Some(both))).unwrap();
    events
        .send(Event::Password {
            pane,
            label: "QA".into(),
        })
        .unwrap();
    let mut now = 0.1;
    let mut draw = |app: &mut PtsrApp, name: &str| {
        now += 0.2;
        frame(app, &ctx, now, vec![]);
        let view = frame(app, &ctx, now + 0.01, vec![]);
        if !name.is_empty() {
            click_at(app, &ctx, now + 0.02, label(&view, name));
        }
        view
    };
    draw(&mut app, "Использовать файл ключа SSH");
    draw(&mut app, "Bravo");
    let path = file.to_str().unwrap();
    assert!(has_text(&draw(&mut app, ""), path));
    draw(&mut app, "Выбрать вручную");
    assert!(!has_text(&draw(&mut app, ""), path));
    draw(&mut app, "Bravo");
    assert!(has_text(&draw(&mut app, ""), path));
    events.send(Event::Keys(Some(first))).unwrap();
    let after = draw(&mut app, "Отправить");
    assert!(!has_text(&after, path) && !has_text(&after, "Bravo"));
    assert!(has_text(&draw(&mut app, ""), "Абсолютный локальный путь"));
    assert!(commands.try_recv().is_err());
}

#[test]
fn ssh_key_option_only_during_password_event_and_is_bound_to_its_pane() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH")
    };
    app.ws.local();
    assert!(matches!(
        commands.try_recv().unwrap(),
        Command::OpenLocal { .. }
    ));
    let before = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(!has_text(&before, "Использовать файл ключа SSH"));
    events
        .send(Event::Password {
            pane,
            label: "post-pin QA".into(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    let prompt = frame(&mut app, &ctx, 0.3, vec![]);
    click_at(
        &mut app,
        &ctx,
        0.4,
        label(&prompt, "Использовать файл ключа SSH"),
    );
    let form = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&form, "Парольная фраза (необязательно)"));
    let ctx2 = &ctx;
    let path_label = label(&form, "Абсолютный локальный путь");
    click_at(&mut app, ctx2, 0.6, path_label + Vec2::new(155.0, 0.0));
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    frame(
        &mut app,
        ctx2,
        0.7,
        vec![egui::Event::Text(path.to_string_lossy().into_owned())],
    );
    click_at(&mut app, ctx2, 0.9, label(&form, "Введите пароль"));
    let masked = frame(
        &mut app,
        ctx2,
        1.0,
        vec![egui::Event::Text("optional-fixture-secret".into())],
    );
    assert!(!has_text(&masked, "optional-fixture-secret"));
    assert!(has_text(&masked, "•"));
    click_at(&mut app, ctx2, 1.2, label(&masked, "Отправить"));
    let command = commands.try_recv().unwrap();
    assert_eq!(format!("{command:?}"), "AnswerKeyFile");
    assert!(
        matches!(command, Command::AnswerKeyFile { pane: p, path: f, saved: None, passphrase: Some(s) } if p == pane && f == path && s.expose() == "optional-fixture-secret")
    );
    assert!(app.challenge_key.is_none() && app.challenge_secret.empty());
}

#[test]
fn settings_categories_share_a_draft_until_save_or_cancel() {
    for lang in [Language::Ru, Language::En] {
        let t = |a, b| lang.text(a, b);
        let (mut app, _events, commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.snapshot.settings.language = lang;
        let original = app.ws.snapshot.settings.clone();
        ctx.enable_accesskit();
        let selected = |out: &FullOutput, name: &str, value: bool| {
            let nodes = &out.platform_output.accesskit_update.as_ref().unwrap().nodes;
            let node = &nodes
                .iter()
                .find(|(_, n)| n.label() == Some(name))
                .unwrap_or_else(|| panic!("missing {name}"))
                .1;
            assert_eq!(node.toggled(), Some(value.into()), "{name}");
        };
        let mut time = 0.;
        let mut press = |app: &mut PtsrApp, name: &str| {
            let mut step = |events| {
                time += 0.05;
                frame(app, &ctx, time, events)
            };
            let view = step(vec![]);
            let pos = visible_label(&view, name, Vec2::new(1100., 720.))
                .unwrap_or_else(|| panic!("clipped {name}"));
            step(vec![egui::Event::PointerMoved(pos)]);
            step(click(pos));
            for _ in 0..4 {
                step(vec![]);
            }
            step(vec![])
        };
        let appearance = t("Оформление", "Appearance");
        let terminal = t("Терминал", "Terminal");
        let ssh = t("Параметры SSH", "SSH options");
        let width = t("Ширина боковой панели", "Sidebar width");
        let size = t("Размер шрифта терминала", "Terminal font size");
        let metrics = t("Метрики SSH", "SSH host metrics");
        for save in [false, true] {
            let first = press(&mut app, t("Настройки", "Settings"));
            for name in [appearance, terminal, ssh, width] {
                assert!(has_text(&first, name), "missing category or field: {name}");
            }
            assert!(!has_text(&first, size) && !has_text(&first, metrics));
            press(&mut app, "Workspace");
            let second = press(&mut app, terminal);
            assert!(has_text(&second, size));
            assert!(!has_text(&second, width) && !has_text(&second, metrics));
            selected(&second, "14", true);
            selected(&second, "20", false);
            press(&mut app, "14");
            let changed = press(&mut app, "20");
            selected(&changed, "20", true);
            selected(&changed, "14", false);
            let third = press(&mut app, ssh);
            assert!(has_text(&third, metrics));
            selected(&third, metrics, false);
            assert!(!has_text(&third, width) && !has_text(&third, size));
            press(&mut app, metrics);
            let again = press(&mut app, terminal);
            selected(&again, "20", true);
            selected(&press(&mut app, ssh), metrics, true);
            assert_eq!(app.ws.snapshot.settings, original);
            assert!(commands.try_recv().is_err());
            if save {
                press(&mut app, t("Сохранить", "Save"));
                let expected = Settings {
                    interface: ptsr_model::Interface::Workspace,
                    font_size: 20,
                    ssh_metrics: true,
                    ..original.clone()
                };
                assert!(
                    matches!(commands.try_recv(), Ok(Command::SaveSettings(s)) if s == expected)
                );
                assert_eq!(app.ws.snapshot.settings, expected);
            } else {
                press(&mut app, t("Отмена", "Cancel"));
                assert_eq!(app.ws.snapshot.settings, original);
            }
            assert!(commands.try_recv().is_err());
            assert!(app.dialog.is_none());
        }
    }
}

#[test]
fn ssh_paste_confirmation_is_an_opt_in_setting() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let home = frame(&mut app, &ctx, 0.05, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&home, "Настройки"));
    let appearance = frame(&mut app, &ctx, 0.16, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&appearance, "Параметры SSH"));
    let dialog = frame(&mut app, &ctx, 0.25, vec![]);
    let choice = "Всегда подтверждать вставку в SSH";
    assert!(has_text(&dialog, choice), "missing SSH paste setting");
    click_at(&mut app, &ctx, 0.3, label(&dialog, choice));
    let edited = frame(&mut app, &ctx, 0.4, vec![]);
    click_at(&mut app, &ctx, 0.5, label(&edited, "Сохранить"));
    let saved = commands
        .try_iter()
        .find_map(|command| match command {
            Command::SaveSettings(s) => Some(s),
            _ => None,
        })
        .expect("saved SSH paste setting");
    assert_eq!(
        saved,
        Settings {
            confirm_all_ssh_pastes: true,
            ssh_metrics: false,
            ..Default::default()
        }
    );
}

#[test]
fn appearance_settings_apply_black_green_scale_and_weight_then_reset_on_minimal_window() {
    use ptsr_model::UiFontWeight;
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.local();
    let pane = app.ws.active.unwrap();
    assert!(
        matches!(commands.try_recv().unwrap(), Command::OpenLocal { pane: p, .. } if p == pane)
    );
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    let home = frame(&mut app, &ctx, 0.05, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&home, "Настройки"));
    let dialog = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&dialog, "Масштаб интерфейса"));
    assert!(has_text(&dialog, "Толщина шрифта"));
    click_at(&mut app, &ctx, 0.3, label(&dialog, "Светлая"));
    let themes = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&themes, "Чёрно-зелёная"));
    click_at(&mut app, &ctx, 0.5, label(&themes, "Чёрно-зелёная"));
    let chosen_theme = frame(&mut app, &ctx, 0.6, vec![]);
    click_at(&mut app, &ctx, 0.7, label(&chosen_theme, "100%"));
    let scales = frame(&mut app, &ctx, 0.8, vec![]);
    assert!(has_text(&scales, "150%"));
    click_at(&mut app, &ctx, 0.9, label(&scales, "150%"));
    let chosen_scale = frame(&mut app, &ctx, 1.0, vec![]);
    click_at(&mut app, &ctx, 1.1, label(&chosen_scale, "Обычный"));
    let weights = frame(&mut app, &ctx, 1.2, vec![]);
    assert!(has_text(&weights, "Жирный"));
    click_at(&mut app, &ctx, 1.3, label(&weights, "Жирный"));
    let chosen_weight = frame(&mut app, &ctx, 1.4, vec![]);
    click_at(&mut app, &ctx, 1.5, label(&chosen_weight, "Сохранить"));
    let saved = commands
        .try_iter()
        .find_map(|command| match command {
            Command::SaveSettings(settings) => Some(settings),
            Command::Resize { .. } => None,
            other => panic!("unexpected command {other:?}"),
        })
        .expect("saved appearance settings");
    assert_eq!(saved.theme, Theme::BlackGreen);
    assert_eq!(saved.ui_scale_percent, 150);
    assert_eq!(saved.ui_font_weight, UiFontWeight::Bold);
    assert_eq!(saved.font_size, 14);
    assert_eq!(saved.copy_on_select, Settings::default().copy_on_select);
    assert_eq!(app.ws.tabs.len(), 1, "the terminal tab survived settings");
    assert_eq!(app.ws.tab(pane).unwrap().stage, Stage::Connected);

    frame(&mut app, &ctx, 1.6, vec![]);
    frame(&mut app, &ctx, 1.7, vec![]);
    assert_eq!(ctx.zoom_factor(), 1.5);
    assert!((ctx.pixels_per_point() - 1.5).abs() < 0.001);
    let dark_green = Theme::BlackGreen.palette();
    let applied_style = ctx.style_of(egui::Theme::Dark);
    assert_eq!(
        applied_style.visuals.override_text_color,
        Some(rgb(dark_green.text))
    );
    assert_eq!(applied_style.visuals.panel_fill, rgb(dark_green.panel));

    // 150% of the 650x420 minimum window leaves ~433x280 logical points.
    let small = Vec2::new(650.0 / 1.5, 420.0 / 1.5);
    frame_at(&mut app, &ctx, 2.0, vec![], small);
    let small_frame = frame_at(&mut app, &ctx, 2.1, vec![], small);
    assert!(has_text(&small_frame, "Настройки"));
    click_at_size(&mut app, &ctx, 2.2, label(&small_frame, "Настройки"), small);
    let dialog = frame_at(&mut app, &ctx, 2.3, vec![], small);
    assert!(has_text(&dialog, "Сбросить оформление"));
    assert!(has_text(&dialog, "Сохранить"));
    click_at_size(
        &mut app,
        &ctx,
        2.4,
        label(&dialog, "Сбросить оформление"),
        small,
    );
    let reset = frame_at(&mut app, &ctx, 2.5, vec![], small);
    click_at_size(&mut app, &ctx, 2.6, label(&reset, "Сохранить"), small);
    let saved = commands
        .try_iter()
        .find_map(|command| match command {
            Command::SaveSettings(settings) => Some(settings),
            Command::Resize { .. } => None,
            other => panic!("unexpected command {other:?}"),
        })
        .expect("reset appearance settings");
    assert_eq!(saved.ui_scale_percent, 100);
    assert_eq!(saved.ui_font_weight, UiFontWeight::Regular);
    assert_eq!(saved.theme, Theme::BlackGreen);
    assert_eq!(saved.font_size, 14);
    frame_at(&mut app, &ctx, 2.7, vec![], small);
    frame_at(&mut app, &ctx, 2.8, vec![], small);
    assert_eq!(ctx.zoom_factor(), 1.0);
}

#[test]
fn appearance_scale_applies_once_without_reconnect_and_keeps_terminal_font_and_ansi_palette() {
    use ptsr_model::UiFontWeight;
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.local();
    let pane = app.ws.active.unwrap();
    assert!(
        matches!(commands.try_recv().unwrap(), Command::OpenLocal { pane: p, .. } if p == pane)
    );
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    events
        .send(Event::Bytes {
            pane,
            bytes: b"\x1b[31mR\x1b[0m".to_vec(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    commands.try_iter().for_each(drop);
    let mut settings = app.ws.snapshot.settings.clone();
    settings.theme = Theme::BlackGreen;
    settings.ui_scale_percent = 150;
    settings.ui_font_weight = UiFontWeight::Bold;
    app.ws.settings(settings.clone());
    assert!(
        matches!(commands.try_recv().unwrap(), Command::SaveSettings(saved)
            if saved.ui_scale_percent == 150 && saved.theme == Theme::BlackGreen)
    );
    for step in 0..4 {
        let output = frame(&mut app, &ctx, 0.2 + step as f64 * 0.1, vec![]);
        if step == 3 {
            assert!(has_text(&output, "R"));
            let (_, font) = text_fonts(&output)
                .into_iter()
                .find(|(text, _)| text == "R")
                .expect("terminal glyph");
            assert_eq!(font.size, 14.0);
            assert_eq!(font.family, egui::FontFamily::Monospace);
            assert!(
                text_colors(&output)
                    .iter()
                    .any(|(text, color)| text == "R" && *color == rgb(0xcd3131)),
                "ANSI red survives the theme change"
            );
            assert!(
                inspect(&output).1.contains(&rgb(0x000000)),
                "black-green panel is painted"
            );
        }
    }
    assert_eq!(ctx.zoom_factor(), 1.5, "zoom is absolute, not compounded");
    assert!(
        !commands.try_iter().any(|command| matches!(
            command,
            Command::ConnectChecked { .. } | Command::ConnectInteractive { .. }
        )),
        "appearance changes never reconnect a session"
    );
    assert_eq!(app.ws.snapshot.settings.font_size, 14);
    assert_eq!(app.ws.tabs.len(), 1);
    assert_eq!(app.ws.active, Some(pane));

    settings.ui_scale_percent = 80;
    app.ws.settings(settings);
    assert!(
        matches!(commands.try_recv().unwrap(), Command::SaveSettings(saved) if saved.ui_scale_percent == 80)
    );
    frame(&mut app, &ctx, 0.7, vec![]);
    frame(&mut app, &ctx, 0.8, vec![]);
    assert!((ctx.zoom_factor() - 0.8).abs() < 0.001);
    assert!((ctx.pixels_per_point() - 0.8).abs() < 0.001);
    assert_eq!(app.ws.snapshot.settings.font_size, 14);
}

#[test]
fn black_green_visuals_distinguish_text_selection_focus_and_inactive_widgets() {
    let palette = Theme::BlackGreen.palette();
    assert_eq!((palette.panel, palette.text), (0x000000, 0x32965a));
    let style = visual(Theme::BlackGreen, palette);
    assert!(style.visuals.dark_mode);
    assert_eq!(style.visuals.override_text_color, Some(rgb(0x32965a)));
    assert_eq!(style.visuals.panel_fill, rgb(0x000000));
    assert_eq!(style.visuals.window_fill, rgb(0x000000));
    assert_ne!(style.visuals.selection.bg_fill, rgb(0x32965a));
    assert_ne!(style.visuals.selection.stroke.color, rgb(0x32965a));
    assert_ne!(
        style.visuals.widgets.hovered.bg_fill,
        style.visuals.widgets.inactive.bg_fill
    );
    assert_ne!(
        style.visuals.widgets.active.bg_fill,
        style.visuals.widgets.inactive.bg_fill
    );
    assert_ne!(
        style.visuals.widgets.noninteractive.bg_stroke.color,
        rgb(0x32965a)
    );

    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.snapshot.settings.theme = Theme::BlackGreen;
    frame(&mut app, &ctx, 0.05, vec![]);
    let rendered = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&rendered, "Сессии пользователя"));
    assert!(inspect(&rendered).1.contains(&rgb(0x000000)));
    assert!(
        text_colors(&rendered)
            .iter()
            .any(|(_, color)| *color == rgb(0x32965a))
    );
}

#[test]
fn black_green_keeps_hardcoded_warning_text_readable_on_black() {
    fn luminance(color: Color32) -> f32 {
        let channel = |value: u8| {
            let value = f32::from(value) / 255.0;
            if value <= 0.03928 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(color.r()) + 0.7152 * channel(color.g()) + 0.0722 * channel(color.b())
    }
    fn contrast(a: Color32, b: Color32) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.snapshot.settings.theme = Theme::BlackGreen;
    let mut telnet = app.ws.snapshot.profiles[0].clone();
    telnet.protocol = Protocol::Telnet;
    telnet.port = 23;
    app.dialog = Some(Dialog::Telnet(telnet));
    frame(&mut app, &ctx, 0.05, vec![]);
    let dialog = frame(&mut app, &ctx, 0.1, vec![]);
    let (_, warning) = text_colors(&dialog)
        .into_iter()
        .find(|(text, _)| text.starts_with("Telnet не шифрует трафик"))
        .expect("plaintext warning");
    assert_eq!(warning, Color32::LIGHT_RED);
    assert!(
        contrast(warning, rgb(0x000000)) >= 4.5,
        "hardcoded warning stays readable on the black-green panel"
    );
    assert!(contrast(Color32::WHITE, Color32::BLACK) >= 4.5);
}

#[test]
fn explorer_drop_targets_the_folder_row_under_the_pointer() {
    use crate::app::sidebar::drop_dir;
    let row = |top: f32, dir: &str| {
        (
            Rect::from_min_size(Pos2::new(10.0, top), egui::vec2(180.0, 20.0)),
            dir.to_string(),
        )
    };
    let targets = vec![row(0.0, "/a"), row(20.0, "/a/b"), row(40.0, "/c")];
    let listed = "/";
    // Innermost row under the cursor wins even though the outer row was
    // registered first and shares the same x-range.
    assert_eq!(drop_dir(&targets, Pos2::new(20.0, 25.0), listed), "/a/b");
    // Later-drawn rows win on overlap, matching the paint order.
    let overlap = vec![
        (
            Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(100.0, 40.0)),
            "/outer".to_string(),
        ),
        (
            Rect::from_min_size(Pos2::new(0.0, 0.0), egui::vec2(100.0, 20.0)),
            "/inner".to_string(),
        ),
    ];
    assert_eq!(drop_dir(&overlap, Pos2::new(50.0, 10.0), listed), "/inner");
    assert_eq!(drop_dir(&overlap, Pos2::new(50.0, 30.0), listed), "/outer");
    // A pointer outside every row, inside the listing, keeps the listed
    // directory instead of falling back to the remote root.
    assert_eq!(drop_dir(&targets, Pos2::new(500.0, 500.0), listed), "/");
}

fn drop126_input(at: f64, point: Option<Pos2>, path: &std::path::Path, drop_now: bool) -> RawInput {
    RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100., 720.))),
        time: Some(at),
        events: point.map(egui::Event::PointerMoved).into_iter().collect(),
        hovered_files: vec![egui::HoveredFile {
            path: Some(path.into()),
            ..Default::default()
        }],
        dropped_files: if drop_now {
            vec![egui::DroppedFile {
                path: Some(path.into()),
                ..Default::default()
            }]
        } else {
            vec![]
        },
        ..Default::default()
    }
}
fn drop126_rows(app: &mut PtsrApp, pane: PaneId) {
    let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
    let row = |name: &str, is_dir| Entry {
        name: name.into(),
        is_dir,
        size: Some(5),
        mode: None,
    };
    tree.entries = vec![row("box", true), row("cover.bin", false)];
    tree.branches
        .insert("/test/box".into(), vec![row("child.bin", false)]);
    tree.branch_listings.insert("/test/box".into(), 318);
    tree.selection = Some(("/test/box".into(), None));
}
#[test]
fn drop126_name_and_size_use_containing_directory() {
    for (name, expected) in [("cover.bin", "/test"), ("child.bin", "/test/box")] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        drop126_rows(&mut app, pane);
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("upload.bin");
        std::fs::write(&local, b"payload").unwrap();
        let pic = frame(&mut app, &ctx, 0.2, vec![]);
        let cells = file_cells(&pic, name, "5 Б");
        for (i, p) in [cells.0, cells.1].into_iter().enumerate() {
            let t = 0.3 + i as f64;
            let _ = ctx.run_ui(drop126_input(t, Some(p), &local, false), |ui| app.show(ui));
            assert!(
                commands
                    .try_iter()
                    .all(|c| matches!(c, Command::Resize { .. }))
            );
            let _ = ctx.run_ui(drop126_input(t + 0.1, Some(p), &local, true), |ui| {
                app.show(ui)
            });
            let sent: Vec<_> = commands
                .try_iter()
                .filter_map(|c| {
                    if let Command::Upload { pane, dir, local } = c {
                        Some((pane, dir, local))
                    } else {
                        None
                    }
                })
                .collect();
            assert_eq!(sent, vec![(pane, expected.to_string(), local.clone())]);
        }
    }
}
#[test]
fn drop126_fresh_file_hit_after_crossing_folder_requires_stable_layout() {
    for changed in [false, true] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        drop126_rows(&mut app, pane);
        let tmp = tempfile::tempdir().unwrap();
        let local = tmp.path().join("upload.bin");
        std::fs::write(&local, b"q").unwrap();
        let pic = frame(&mut app, &ctx, 0.2, vec![]);
        let _ = ctx.run_ui(
            drop126_input(0.3, Some(label(&pic, "▱ box")), &local, false),
            |ui| app.show(ui),
        );
        if changed {
            app.ws.tab_mut(pane).unwrap().sftp.entries[0].name = "renamed".into();
        }
        let _ = ctx.run_ui(
            drop126_input(0.4, Some(label(&pic, "cover.bin")), &local, true),
            |ui| app.show(ui),
        );
        let uploads: Vec<_> = commands
            .try_iter()
            .filter_map(|c| match c {
                Command::Upload { dir, .. } => Some(dir),
                _ => None,
            })
            .collect();
        if changed {
            assert!(uploads.is_empty())
        } else {
            assert_eq!(uploads, ["/test"])
        }
    }
}
#[test]
fn drop126_conflict_stays_visible_after_another_transfer() {
    use ptsr_model::{TransferKind, TransferState};
    for (lang, conflict, done) in [
        (Language::Ru, "уже есть", "готово"),
        (Language::En, "exists", "done"),
    ] {
        let (mut app, ctx, _events, _commands, pane) = comparison_fixture();
        app.ws.snapshot.settings.language = lang;
        for (transfer, name, result) in [
            (1, "a.txt", TransferState::AlreadyExists),
            (2, "b.txt", TransferState::Done),
        ] {
            for state in [TransferState::Queued, TransferState::Running, result] {
                app.ws.event(Event::TransferUpdate {
                    pane,
                    transfer,
                    kind: TransferKind::Upload,
                    name: name.into(),
                    state,
                });
            }
        }
        let out = frame(&mut app, &ctx, 0.2, vec![]);
        assert!(has_text(&out, &format!("{conflict} · a.txt")));
        assert!(has_text(&out, &format!("{done} · b.txt")));
    }
}
#[test]
fn drop126_stationary_hover_never_covers_or_moves_names() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    drop126_rows(&mut app, pane);
    let tmp = tempfile::tempdir().unwrap();
    let local = tmp.path().join("upload.bin");
    std::fs::write(&local, b"payload").unwrap();
    let pic = frame(&mut app, &ctx, 0.2, vec![]);
    let folder = label(&pic, "▱ box");
    let child = label(&pic, "child.bin");
    let other = label(&pic, "cover.bin");
    for i in 0..12 {
        let p = (i % 2 == 0).then_some(folder);
        let now = ctx.run_ui(
            drop126_input(0.3 + i as f64 * 0.1, p, &local, false),
            |ui| app.show(ui),
        );
        assert_eq!(label(&now, "▱ box"), folder);
        assert_eq!(label(&now, "child.bin"), child);
        assert_eq!(label(&now, "cover.bin"), other);
        assert!(
            label(&now, "↓ /test/box").y < folder.y - 8.,
            "preview must stay above the listing"
        );
    }
    let _ = ctx.run_ui(drop126_input(1.7, None, &local, true), |ui| app.show(ui));
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { .. })),
        "no fresh point: no upload"
    );
}

#[test]
fn explorer_drop_uploads_into_the_hovered_folder_and_skips_non_files() {
    use std::path::PathBuf;
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
        panic!("expected automatic list")
    };
    events
        .send(Event::Directory {
            pane,
            request,
            path: "/srv".into(),
            entries: vec![
                Entry {
                    name: "logs".into(),
                    size: None,
                    is_dir: true,
                    mode: None,
                },
                Entry {
                    name: "readme.txt".into(),
                    size: Some(3),
                    is_dir: false,
                    mode: None,
                },
            ],
        })
        .unwrap();
    let listed = frame(&mut app, &ctx, 0.3, vec![]);
    let folder = label(&listed, "▱ logs");

    // Synthetic local files: one regular file and one directory that must be
    // ignored instead of being queued as an upload.
    let sandbox = std::env::temp_dir().join(format!("ptsr-drop-{}", std::process::id()));
    std::fs::create_dir_all(&sandbox).unwrap();
    let local = sandbox.join("payload.txt");
    std::fs::write(&local, b"drop").unwrap();
    let nested = sandbox.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let drain_uploads = |commands: &Receiver<Command>| {
        let mut uploads = vec![];
        while let Ok(command) = commands.try_recv() {
            match command {
                Command::Upload { pane, dir, local } => uploads.push((pane, dir, local)),
                Command::Resize { .. } => {}
                other => panic!("unexpected command {other:?}"),
            }
        }
        uploads
    };
    let drop_with_events = |app: &mut PtsrApp,
                            time: f64,
                            pos: Pos2,
                            files: Vec<PathBuf>,
                            mut events: Vec<egui::Event>| {
        events.push(egui::Event::PointerMoved(pos));
        ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100.0, 720.0))),
                time: Some(time),
                events,
                hovered_files: files
                    .first()
                    .map(|p| egui::HoveredFile {
                        path: Some(p.clone()),
                        mime: String::new(),
                    })
                    .into_iter()
                    .collect(),
                dropped_files: files
                    .into_iter()
                    .map(|p| egui::DroppedFile {
                        path: Some(p),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            },
            |ui| app.show(ui),
        )
    };

    let drop_files =
        |app: &mut PtsrApp, time, pos, files| drop_with_events(app, time, pos, files, vec![]);
    // Raw file events bypass ordinary widget interaction. Neither an open
    // dialog nor the disabled background of a separate modal accepts a drop.
    app.dialog = Some(Dialog::settings(&app.ws.snapshot.settings));
    frame(&mut app, &ctx, 0.31, vec![]);
    let blocked = drop_files(&mut app, 0.32, folder, vec![local.clone()]);
    assert!(matches!(app.dialog, Some(Dialog::Settings(_))));
    assert!(drain_uploads(&commands).is_empty(), "drop behind settings");
    assert!(!has_text(&blocked, "↓ /srv/logs"));
    let closing = drop_with_events(
        &mut app,
        0.33,
        folder,
        vec![local.clone()],
        plain_key(Key::Escape),
    );
    assert!(app.dialog.is_none());
    assert!(drain_uploads(&commands).is_empty(), "drop during dismissal");
    assert!(!has_text(&closing, "↓ /srv/logs"));
    app.ws.exchange.open(crate::exchange::Direction::Import);
    let blocked = drop_files(&mut app, 0.34, folder, vec![local.clone()]);
    assert!(app.dialog.is_none() && app.ws.exchange.opened());
    assert!(drain_uploads(&commands).is_empty(), "disabled sidebar");
    assert!(!has_text(&blocked, "↓ /srv/logs"));
    app.ws.exchange.disconnected();
    frame(&mut app, &ctx, 0.35, vec![]);
    assert!(drain_uploads(&commands).is_empty(), "no replay after close");

    // Hovering with files highlights the row the drop would land in.
    let hovered = drop_files(&mut app, 0.4, folder, vec![local.clone()]);
    assert!(has_text(&hovered, "↓ /srv/logs"));
    let uploads = drain_uploads(&commands);
    assert_eq!(uploads.len(), 1, "one drop sends one upload");
    assert_eq!(
        (uploads[0].0, uploads[0].1.as_str(), uploads[0].2.as_path()),
        (pane, "/srv/logs", local.as_path())
    );

    #[cfg(any(unix, windows))]
    {
        let linked = crate::state::linked_test_folder(&sandbox).join("payload.txt");
        std::fs::write(sandbox.join("other/payload.txt"), b"wrong").unwrap();
        assert_eq!(std::fs::read(&linked).unwrap(), b"wrong");
        let mixed = drop_files(&mut app, 0.45, folder, vec![linked, local.clone()]);
        assert!(has_text(&mixed, "↓ /srv/logs"));
        let uploads = drain_uploads(&commands);
        assert_eq!(uploads.len(), 1, "only the ordinary file uploads");
        assert_eq!(
            (uploads[0].0, uploads[0].1.as_str(), uploads[0].2.as_path()),
            (pane, "/srv/logs", local.as_path())
        );
    }

    // An external drop carries paths, not coordinates. A previous frame's
    // folder hover must not authorize delivery (even if egui kept the point).
    for (time, events) in [
        (0.46, vec![egui::Event::PointerGone]),
        (0.47, vec![]),
        (
            0.48,
            [
                vec![egui::Event::PointerMoved(folder)],
                plain_key(Key::Escape),
            ]
            .concat(),
        ),
    ] {
        let raw = |events| RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100., 720.))),
            events,
            ..Default::default()
        };
        let over = ctx.run_ui(
            RawInput {
                time: Some(time - 0.005),
                hovered_files: vec![egui::HoveredFile::default()],
                ..raw(vec![egui::Event::PointerMoved(folder)])
            },
            |ui| app.show(ui),
        );
        assert!(has_text(&over, "↓ /srv/logs"));
        let _ = ctx.run_ui(
            RawInput {
                time: Some(time),
                dropped_files: vec![egui::DroppedFile {
                    path: Some(local.clone()),
                    ..Default::default()
                }],
                ..raw(events)
            },
            |ui| app.show(ui),
        );
        let uploads = drain_uploads(&commands);
        assert!(uploads.is_empty(), "lost or stale drop: {uploads:?}");
    }
    let away = drop_files(
        &mut app,
        0.49,
        Pos2::new(1080.0, 700.0),
        vec![local.clone()],
    );
    assert!(!has_text(&away, "↓ /srv"));
    assert!(drain_uploads(&commands).is_empty());
    // Only an explicit background point inside the remote listing uses /srv.
    let background = folder.lerp(label(&listed, "readme.txt"), 0.5);
    drop_files(&mut app, 0.5, background, vec![local.clone()]);
    let uploads = drain_uploads(&commands);
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].1, "/srv");
    drop_files(&mut app, 0.6, folder, vec![nested]);
    assert!(drain_uploads(&commands).is_empty());

    app.ws.list(pane, "/next".into());
    assert!(matches!(commands.try_recv(), Ok(Command::ListDir { .. })));
    let pending = drop_files(&mut app, 0.7, folder, vec![local]);
    assert!(!has_text(&pending, "↓ /srv"));
    assert!(drain_uploads(&commands).is_empty(), "stale destination");
    std::fs::remove_dir_all(&sandbox).unwrap();
}

#[test]
fn appearance_settings_labels_use_english_terms() {
    use ptsr_model::UiFontWeight;
    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.snapshot.settings.language = Language::En;
    app.dialog = Some(Dialog::settings(&app.ws.snapshot.settings));
    frame(&mut app, &ctx, 0.1, vec![]);
    let dialog = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&dialog, "Interface scale"));
    assert!(has_text(&dialog, "Font weight"));
    assert!(has_text(&dialog, "Reset appearance"));
    assert!(has_text(&dialog, "Regular"));
    assert!(has_text(&dialog, "100%"));
    click_at(&mut app, &ctx, 0.1, label(&dialog, "Light"));
    let themes = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&themes, "Black & green"));
    click_at(&mut app, &ctx, 0.3, label(&themes, "Black & green"));
    let chosen = frame(&mut app, &ctx, 0.4, vec![]);
    click_at(&mut app, &ctx, 0.5, label(&chosen, "Regular"));
    let weights = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(has_text(&weights, "Light weight"));
    assert!(has_text(&weights, "Bold"));
    assert!(!has_text(&weights, "Сбросить оформление"));
    assert_eq!(
        app.ws.snapshot.settings.ui_font_weight,
        UiFontWeight::Regular
    );
}

#[test]
fn sftp_delete_asks_for_confirmation_and_cancel_sends_no_command() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
        panic!("expected automatic list")
    };
    events
        .send(Event::Directory {
            pane,
            request,
            path: "/srv".into(),
            entries: vec![
                Entry {
                    name: "logs".into(),
                    size: None,
                    is_dir: true,
                    mode: None,
                },
                Entry {
                    name: "readme.txt".into(),
                    size: Some(3),
                    is_dir: false,
                    mode: None,
                },
            ],
        })
        .unwrap();
    let listed = frame(&mut app, &ctx, 0.3, vec![]);
    let row = file_cells(&listed, "readme.txt", "3 Б").0;
    assert!(
        !inspect(&listed)
            .0
            .iter()
            .any(|(s, p)| s == "×" && (p.y - row.y).abs() < 4.)
    );
    secondary_click_at(&mut app, &ctx, 0.35, row);
    let menu = frame(&mut app, &ctx, 0.38, vec![]);
    click_at(&mut app, &ctx, 0.4, label(&menu, "Удалить…"));
    let Some(Dialog::RemoveSelection {
        pane: dialog_pane,
        selection,
    }) = app.dialog.as_ref()
    else {
        panic!("delete button must open the confirmation")
    };
    assert_eq!(
        (*dialog_pane, selection.listing, selection.root.as_str()),
        (pane, request, "/srv")
    );
    let [target] = selection.targets.as_slice() else {
        panic!("expected one file")
    };
    assert_eq!(
        (
            target.parent.as_str(),
            target.entry.name.as_str(),
            target.entry.is_dir,
            target.entry.size
        ),
        ("/srv", "readme.txt", false, Some(3))
    );
    let expected = selection.clone();
    // The button only asks: nothing may leave the client before confirmation.
    while let Ok(command) = commands.try_recv() {
        assert!(
            matches!(command, Command::Resize { .. }),
            "delete button sent {command:?} before confirmation"
        );
    }
    // Cancel closes the dialog and still sends nothing.
    let asked = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&asked, "readme.txt"));
    let cancel = label(&asked, "Отмена");
    click_at(&mut app, &ctx, 0.6, cancel);
    assert!(app.dialog.is_none(), "cancel must close the dialog");
    while let Ok(command) = commands.try_recv() {
        assert!(
            matches!(command, Command::Resize { .. }),
            "cancel sent {command:?}"
        );
    }
    // Confirming sends exactly one delete for the entry the row showed.
    let listed = frame(&mut app, &ctx, 0.7, vec![]);
    let row = file_cells(&listed, "readme.txt", "3 Б").0;
    click_at(&mut app, &ctx, 0.8, row);
    frame(
        &mut app,
        &ctx,
        0.85,
        vec![egui::Event::Key {
            key: Key::Delete,
            physical_key: Some(Key::Delete),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
    );
    assert!(
        matches!(&app.dialog, Some(Dialog::RemoveSelection { pane: p, selection }) if *p == pane && *selection == expected)
    );
    let asked = frame(&mut app, &ctx, 0.9, vec![]);
    let delete = label(&asked, "Удалить");
    click_at(&mut app, &ctx, 1.0, delete);
    let mut deletes = vec![];
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::DeleteSelection { pane, selection } => {
                assert_eq!(selection, expected);
                let [target] = selection.targets.as_slice() else {
                    panic!("expected one file")
                };
                deletes.push((
                    pane,
                    target.parent.clone(),
                    target.entry.name.clone(),
                    target.entry.is_dir,
                ));
            }
            Command::Resize { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(
        deletes,
        vec![(pane, "/srv".to_string(), "readme.txt".into(), false)]
    );
    assert!(app.dialog.is_none());
}

#[test]
fn sftp_delete_confirmation_is_disabled_without_a_live_session() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.dialog = Some(Dialog::RemoveSelection {
        pane: 7,
        selection: ptsr_model::RemovalSelection {
            root: "/srv".into(),
            listing: 9,
            targets: vec![ptsr_model::RemovalTarget {
                parent: "/srv".into(),
                parent_listing: 9,
                entry: Entry {
                    name: "readme.txt".into(),
                    size: Some(3),
                    mode: None,
                    is_dir: false,
                },
            }],
        },
    });
    frame(&mut app, &ctx, 0.1, vec![]);
    let shown = frame(&mut app, &ctx, 0.15, vec![]);
    assert!(
        has_text(&shown, "Сессия больше не подключена."),
        "{:?}",
        inspect(&shown)
            .0
            .iter()
            .map(|(s, _)| s.clone())
            .collect::<Vec<_>>()
    );
    let delete = label(&shown, "Удалить");
    click_at(&mut app, &ctx, 0.2, delete);
    assert!(
        app.dialog.is_some(),
        "a disabled Delete must not close the confirmation"
    );
    while let Ok(command) = commands.try_recv() {
        assert!(
            matches!(command, Command::Resize { .. }),
            "disabled dialog sent {command:?}"
        );
    }
}

/// The editor window paints the detected mode, lets the user pick another one
/// and never changes the draft bytes while doing it.
#[test]
fn editors_limit_reopen_and_reverse_replies_are_isolated() {
    use ptsr_model::{EditorReply, SecretText};
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(
            command,
            Command::Resize { .. } | Command::ListDir { .. }
        ));
    }
    let mut ids = Vec::new();
    for i in 0..ptsr_model::MAX_EDITOR_DOCUMENTS {
        app.ws.open_editor(pane, format!("/{i}.ini"));
        let Command::OpenText { doc, .. } = commands.try_recv().unwrap() else {
            panic!("expected OpenText")
        };
        ids.push(doc);
    }
    app.ws.open_editor(pane, "/1.ini".into());
    app.ws.open_editor(pane, "/overflow.ini".into());
    assert_eq!(app.ws.editors.len(), ptsr_model::MAX_EDITOR_DOCUMENTS);
    assert!(commands.try_recv().is_err());
    for (i, &doc) in ids.iter().enumerate().rev() {
        app.ws.event(Event::Editor {
            pane,
            doc,
            reply: EditorReply::Opened {
                text: SecretText::new(format!("value={i}")),
                encoding: EditorEncoding::Utf8,
            },
        });
    }
    for (i, e) in app.ws.editors.iter().enumerate() {
        assert_eq!(e.body().unwrap().expose(), format!("value={i}"));
    }
}
#[test]
fn sftp_editor_detects_and_switches_syntax_without_changing_the_draft() {
    use ptsr_model::{EditorReply, SecretText};
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(
            command,
            Command::Resize { .. } | Command::ListDir { .. }
        ));
    }
    app.ws.open_editor(pane, "/srv/app.yaml".into());
    let Command::OpenText { doc, .. } = commands.try_recv().unwrap() else {
        panic!("opening the editor must send OpenText")
    };
    let body = "name: value # c\n- port: 22\n";
    events
        .send(Event::Editor {
            pane,
            doc,
            reply: EditorReply::Opened {
                text: SecretText::new(body.into()),
                encoding: EditorEncoding::Utf8,
            },
        })
        .unwrap();
    // A brand-new `egui::Window` needs one sizing pass before its shapes exist.
    frame(&mut app, &ctx, 0.25, vec![]);
    let shown = frame(&mut app, &ctx, 0.3, vec![]);
    let editor = app.ws.editors.first().expect("editor stays open");
    assert_eq!(editor.mode().label(), "YAML", "detected from the path");
    // The highlighted text edit paints the exact draft, in several colours.
    let colours = painted_colours(&shown, body).unwrap_or_else(|| {
        panic!(
            "draft must be painted; texts: {:?}",
            inspect(&shown)
                .0
                .iter()
                .map(|(s, _)| s.clone())
                .collect::<Vec<_>>()
        )
    });
    assert!(
        colours.len() >= 3,
        "expected keyword/key/comment colours, got {colours:?}"
    );
    // Manual choice: YAML combobox -> Python.
    let combo = label(&shown, "YAML");
    click_at(&mut app, &ctx, 0.4, combo);
    let opened = frame(&mut app, &ctx, 0.5, vec![]);
    let json = label(&opened, "JSON");
    // The popup is a scrolled list: pick a row that is actually inside its clip rect.
    click_at(&mut app, &ctx, 0.6, json);
    let picked = frame(&mut app, &ctx, 0.7, vec![]);
    let editor = app.ws.editors.first().expect("editor stays open");
    assert_eq!(editor.mode().label(), "JSON", "manual override applies");
    assert_eq!(
        editor.body().expect("draft").expose(),
        body,
        "switching the mode must not rewrite the draft"
    );
    painted_colours(&picked, body).expect("draft must still be painted");
    while let Ok(command) = commands.try_recv() {
        assert!(
            matches!(command, Command::Resize { .. }),
            "switching syntax sent {command:?}"
        );
    }
}

fn secondary_click_at(app: &mut PtsrApp, ctx: &egui::Context, time: f64, pos: Pos2) {
    let button = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    frame(app, ctx, time - 0.01, vec![egui::Event::PointerMoved(pos)]);
    frame(app, ctx, time, vec![button(true), button(false)]);
}

/// The folder row opens its actions on right click; nothing is sent until the
/// user answers the dialog it opens.
#[test]
fn folder_context_menu_opens_rename_and_sends_nothing_by_itself() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let shown = frame(&mut app, &ctx, 0.05, vec![]);
    let row = label(&shown, "▱ Unix");
    secondary_click_at(&mut app, &ctx, 0.1, row);
    let mut opened = None;
    for step in 0..6 {
        let f = frame(&mut app, &ctx, 0.2 + f64::from(step) * 0.05, vec![]);
        if has_text(&f, "Переименовать…") {
            opened = Some(f);
            break;
        }
    }
    let opened = opened.unwrap_or_else(|| {
        panic!(
            "folder context menu did not open; texts: {:?}",
            inspect(&frame(&mut app, &ctx, 1.0, vec![]))
                .0
                .iter()
                .map(|(s, _)| s.clone())
                .collect::<Vec<_>>()
        )
    });
    // The row is now the selected folder, not a profile.
    assert_eq!(app.folder, "Ops/Unix");
    let rename = label(&opened, "Переименовать…");
    click_at(&mut app, &ctx, 1.1, rename);
    let Some(Dialog::RenameFolder { path, name }) = app.dialog.as_ref() else {
        panic!("rename must open the dialog with the current name");
    };
    assert_eq!((path.as_str(), name.as_str()), ("Ops/Unix", "Unix"));
    while let Ok(command) = commands.try_recv() {
        assert!(
            matches!(command, Command::Resize { .. }),
            "menu sent {command:?} before confirmation"
        );
    }
}

/// Both duplicate actions live in the tree's context menu: one click sends one
/// command for exactly the clicked node, and the source row is never mutated
/// locally — the store answers with a fresh snapshot.
#[test]
fn tree_context_menu_duplicates_one_folder_and_one_connection() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let shown = frame(&mut app, &ctx, 0.05, vec![]);
    let folder_row = label(&shown, "▱ Unix");
    secondary_click_at(&mut app, &ctx, 0.1, folder_row);
    let mut menu = None;
    for step in 0..6 {
        let f = frame(&mut app, &ctx, 0.2 + f64::from(step) * 0.05, vec![]);
        if has_text(&f, "Дублировать папку") {
            menu = Some(f);
            break;
        }
    }
    let menu = menu.unwrap_or_else(|| panic!("folder menu without duplicate action"));
    let duplicate_folder = label(&menu, "Дублировать папку");
    click_at(&mut app, &ctx, 0.6, duplicate_folder);
    let mut sent = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if !matches!(command, Command::Resize { .. }) {
            sent.push(command);
        }
    }
    assert_eq!(sent.len(), 1, "one click, one command: {sent:?}");
    assert!(
        matches!(&sent[0], Command::DuplicateFolder(path) if path == "Ops/Unix"),
        "one click must copy exactly the clicked folder: {sent:?}"
    );

    // The copied row is not invented locally: before the store answers, the tree
    // still holds one connection.
    let after = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(!has_text(&after, "Unix (copy)"));

    let row = label(&after, "QA target");
    secondary_click_at(&mut app, &ctx, 0.8, row);
    let mut menu = None;
    for step in 0..6 {
        let f = frame(&mut app, &ctx, 0.9 + f64::from(step) * 0.05, vec![]);
        if has_text(&f, "Дублировать") {
            menu = Some(f);
            break;
        }
    }
    let menu = menu.unwrap_or_else(|| panic!("connection menu without duplicate action"));
    let duplicate = label(&menu, "Дублировать");
    click_at(&mut app, &ctx, 1.2, duplicate);
    let mut sent = Vec::new();
    while let Ok(command) = commands.try_recv() {
        if !matches!(command, Command::Resize { .. }) {
            sent.push(command);
        }
    }
    assert_eq!(sent.len(), 1, "one click, one command: {sent:?}");
    assert!(
        matches!(&sent[0], Command::DuplicateProfile(id) if id == "ssh-1"),
        "one click must copy exactly the clicked connection: {sent:?}"
    );
    assert!(app.dialog.is_none(), "duplicate opens no dialog");
}

/// Dragging a folder onto another folder sends one move for that subtree and
/// keeps the selection on it; a drop into its own subtree or onto a taken name
/// is refused here with a notice instead of a command that cannot succeed.
#[test]
fn tree_folder_drop_moves_the_subtree_and_refuses_unsafe_targets() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let profiles = app.ws.snapshot.profiles.clone();
    app.ws.event(Event::Snapshot(Snapshot {
        profiles: profiles.clone(),
        folders: vec!["Ops".into(), "Ops/Unix".into(), "Archive".into()],
        ..Default::default()
    }));
    app.folder = "Ops/Unix".into();
    app.folded.insert("Ops/Unix".into());
    let drain = || {
        let mut sent = Vec::new();
        while let Ok(command) = commands.try_recv() {
            if !matches!(command, Command::Resize { .. }) {
                sent.push(command);
            }
        }
        sent
    };
    app.drop_folder("Ops/Unix", "Archive", Language::Ru);
    let sent = drain();
    assert_eq!(sent.len(), 1, "one drop, one command: {sent:?}");
    assert!(
        matches!(&sent[0], Command::MoveFolder { path, parent }
            if path == "Ops/Unix" && parent == "Archive"),
        "{sent:?}"
    );
    // The selected folder and its collapse state follow the moved subtree.
    assert_eq!(app.folder, "Archive/Unix");
    assert!(app.folded.contains("Archive/Unix"));
    // Dropping onto the folder that already holds it is a quiet no-op.
    app.drop_folder("Archive/Unix", "Archive", Language::Ru);
    assert!(drain().is_empty());
    // A drop inside its own subtree cannot succeed: a notice, no command.
    app.ws.notice.clear();
    app.drop_folder("Archive/Unix", "Archive/Unix/Inner", Language::Ru);
    assert!(drain().is_empty());
    assert!(app.ws.notice.contains("внутрь"), "{}", app.ws.notice);
    // A target path that already exists is also refused before sending.
    app.ws.notice.clear();
    app.ws.event(Event::Snapshot(Snapshot {
        profiles,
        folders: vec![
            "Ops".into(),
            "Ops/Unix".into(),
            "Archive".into(),
            "Archive/Unix".into(),
        ],
        ..Default::default()
    }));
    app.drop_folder("Ops/Unix", "Archive", Language::Ru);
    assert!(drain().is_empty());
    assert!(
        app.ws.notice.contains("уже существует"),
        "{}",
        app.ws.notice
    );
}

/// Renaming keeps the same folder selected under its new path, refuses the
/// unchanged or untrimmed name, and sends one command with the typed segment.
#[test]
fn folder_rename_sends_one_name_and_follows_the_selection() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.folder = "Ops/Unix".into();
    app.dialog = Some(Dialog::RenameFolder {
        path: "Ops/Unix".into(),
        name: "Unix".into(),
    });
    frame(&mut app, &ctx, 0.08, vec![]);
    let shown = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&shown, "Переименовать папку"));
    // An unchanged name would be a no-op; the button stays disabled.
    let same = label(&shown, "Переименовать");
    click_at(&mut app, &ctx, 0.2, same);
    assert!(app.dialog.is_some(), "unchanged name must not send");
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(command, Command::Resize { .. }), "{command:?}");
    }
    let Some(Dialog::RenameFolder { name, .. }) = app.dialog.as_mut() else {
        panic!("dialog stays open");
    };
    name.clear();
    name.push_str(" Servers ");
    let typed = frame(&mut app, &ctx, 0.3, vec![]);
    // Leading/trailing spaces are not a legal segment: still disabled.
    let spaced = label(&typed, "Переименовать");
    click_at(&mut app, &ctx, 0.4, spaced);
    assert!(app.dialog.is_some(), "untrimmed name must not send");
    let Some(Dialog::RenameFolder { name, .. }) = app.dialog.as_mut() else {
        panic!("dialog stays open");
    };
    name.clear();
    name.push_str("Servers");
    let ready = frame(&mut app, &ctx, 0.5, vec![]);
    let rename = label(&ready, "Переименовать");
    click_at(&mut app, &ctx, 0.6, rename);
    let mut sent = vec![];
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::RenameFolder { path, name } => sent.push((path, name)),
            Command::Resize { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(sent, vec![("Ops/Unix".to_string(), "Servers".to_string())]);
    assert!(app.dialog.is_none());
    assert_eq!(app.folder, "Ops/Servers", "selection follows the rename");
}

#[test]
fn create_folder_waits_for_a_live_session_list() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.dialog = Some(Dialog::Folder(" Ops/New ".into()));
    let warning = "Список подключений сейчас недоступен.";
    for (time, ready, offline) in [(0.3, false, false), (0.6, true, true)] {
        app.ws.ready = ready;
        app.ws.offline = offline;
        frame(&mut app, &ctx, time - 0.2, vec![]);
        let shot = click_text(&mut app, &ctx, time, "Создать");
        assert!(
            !commands
                .try_iter()
                .any(|c| matches!(c, Command::AddFolder(_)))
        );
        assert!(has_text(&shot, warning));
        assert!(matches!(&app.dialog, Some(Dialog::Folder(s)) if s == " Ops/New "));
    }
    app.ws.offline = false;
    let shot = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(!has_text(&shot, warning));
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::AddFolder(_)))
    );
    click_text(&mut app, &ctx, 1., "Создать");
    assert!(app.dialog.is_none());
    let sent: Vec<_> = commands
        .try_iter()
        .filter_map(|c| match c {
            Command::AddFolder(s) => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(sent, ["Ops/New"]);
}

#[test]
fn disconnected_folder_drafts_are_cancellable_but_not_submittable() {
    for rename in [false, true] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        app.dialog = Some(if rename {
            Dialog::RenameFolder {
                path: "Ops/Unix".into(),
                name: "Draft".into(),
            }
        } else {
            Dialog::Folder("Draft".into())
        });
        frame(&mut app, &ctx, 0.1, vec![]);
        drop(events);
        frame(&mut app, &ctx, 0.2, vec![]);
        assert!(app.ws.offline);
        let shot = click_text(
            &mut app,
            &ctx,
            0.5,
            if rename {
                "Переименовать"
            } else {
                "Создать"
            },
        );
        assert!(has_text(&shot, "Список подключений сейчас недоступен."));
        assert!(
            matches!(&app.dialog,Some(Dialog::Folder(name) | Dialog::RenameFolder {name,..}) if name == "Draft")
        );
        click_text(&mut app, &ctx, 0.8, "Отмена");
        assert!(app.dialog.is_none());
        app.dialog = Some(Dialog::delete_folder(&app.ws.snapshot, "Ops"));
        frame(&mut app, &ctx, 1., vec![]);
        assert!(app.dialog.is_none());
        assert!(!commands.try_iter().any(|c| matches!(
            c,
            Command::AddFolder(_) | Command::RenameFolder { .. } | Command::DeleteFolder { .. }
        )));
    }
}

#[test]
fn bulk_preview_from_sidebar_cancels_then_sends_only_the_displayed_changes() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let mut first = app.ws.snapshot.profiles[0].clone();
    first.has_password = false;
    first.tags = vec!["qa".into()];
    let mut second = first.clone();
    second.id = "ssh-2".into();
    second.name = "Second".into();
    second.folder = "Lab".into();
    second.port = 2222;
    let mut third = first.clone();
    third.id = "ssh-3".into();
    third.name = "Third".into();
    third.tags.clear();
    let original = vec![first, second, third];
    app.ws.snapshot.profiles = original.clone();
    app.ws.pick("ssh-1");
    for id in ["ssh-2", "ssh-3"] {
        app.ws.pick_click(
            &[],
            id,
            crate::state::ClickMods {
                toggle: true,
                extend: false,
            },
        );
    }
    let edit = |app: &mut PtsrApp, port| {
        let Some(Dialog::GroupEdit(form)) = &mut app.dialog else {
            panic!("expected batch form")
        };
        form.set_fields(" Ops\\Unix/ ", "#QA, qa", port);
    };
    let check = |out: &FullOutput| {
        assert!(has_text(out, "Изменятся профили: 2 из 3"));
        assert!(has_text(out, "Папка: 1 · Метки: 1 · Порт: 1 · Шлюз: 0"));
    };
    click_text(&mut app, &ctx, 0.3, "Групповая правка (3)");
    edit(&mut app, "22");
    frame(&mut app, &ctx, 0.4, vec![]);
    check(&frame(&mut app, &ctx, 0.5, vec![]));
    click_text(&mut app, &ctx, 0.7, "Отмена");
    assert!(app.dialog.is_none());
    assert_eq!(app.ws.snapshot.profiles, original);
    assert!(commands.try_recv().is_err());
    click_text(&mut app, &ctx, 1.0, "Групповая правка (3)");
    frame(&mut app, &ctx, 1.1, vec![]);
    assert!(has_text(
        &frame(&mut app, &ctx, 1.2, vec![]),
        "Нет изменений"
    ));
    edit(&mut app, "2222");
    frame(&mut app, &ctx, 1.3, vec![]);
    let before = frame(&mut app, &ctx, 1.4, vec![]);
    assert!(has_text(&before, "Изменятся профили: 3 из 3"));
    let pos = label(&before, "Применить");
    let mut press = click(pos);
    let release = press.pop().unwrap();
    frame(&mut app, &ctx, 1.5, press);
    assert!(commands.try_recv().is_err());
    // Update between press and release: the command must match the final frame.
    edit(&mut app, "22");
    check(&frame(&mut app, &ctx, 1.6, vec![release]));
    assert!(app.dialog.is_none());
    let Command::SaveGroup { drafts } = commands.try_recv().unwrap() else {
        panic!("expected group save")
    };
    assert_eq!(drafts.len(), 2);
    for (draft, source) in drafts.iter().zip(&original[1..]) {
        assert_eq!(draft.id.as_ref(), Some(&source.id));
        assert_eq!(draft.name, source.name);
        assert_eq!(draft.host, source.host);
        assert_eq!(draft.username, source.username);
        assert_eq!(draft.port, 22);
        assert_eq!(draft.folder, "Ops/Unix");
        assert_eq!(draft.tags, ["qa"]);
        assert!(draft.gateway.is_none());
    }
    assert!(commands.try_recv().is_err());
}

#[test]
fn bulk_preview_disables_invalid_and_equivalent_edits_and_retries_busy() {
    use ptsr_model::command_queue::{self, Delivery};
    let (mut initial, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut initial, &ctx, 0.0, vec![]);
    let (tx, commands) = command_queue::channel(1);
    let (_events, rx) = channel();
    let mut app = PtsrApp::new(tx, rx);
    let mut snapshot = initial.ws.snapshot.clone();
    snapshot.settings.language = Language::En;
    let mut other = snapshot.profiles[0].clone();
    other.id = "second".into();
    other.name = "Second".into();
    snapshot.profiles.push(other);
    app.ws.event(Event::Snapshot(snapshot));
    let profiles = &app.ws.snapshot.profiles;
    app.dialog = Some(Dialog::GroupEdit(crate::forms::GroupEditForm::new(
        profiles, profiles,
    )));
    let ctx = egui::Context::default();
    let edit = |app: &mut PtsrApp, tags, port| {
        let Some(Dialog::GroupEdit(form)) = &mut app.dialog else {
            panic!("lost draft")
        };
        form.set_fields("Ops/Unix/", tags, port);
    };
    for (i, (tags, port, message)) in [
        ("", "22", "No changes"),
        ("qa", "0", "The port must be a number"),
        ("#", "22", "A tag cannot be empty"),
        ("qa", "2222", "saved password"),
    ]
    .into_iter()
    .enumerate()
    {
        let t = i as f64;
        edit(&mut app, tags, port);
        frame(&mut app, &ctx, t, vec![]);
        assert!(
            has_text(&frame(&mut app, &ctx, t + 0.1, vec![]), message),
            "{message}"
        );
        click_text(&mut app, &ctx, t + 0.3, "Apply");
        assert!(matches!(app.dialog, Some(Dialog::GroupEdit(_))));
    }
    assert!(app.ws.send(Command::AddFolder("busy".into())));
    edit(&mut app, "qa", "22");
    frame(&mut app, &ctx, 4.0, vec![]);
    click_text(&mut app, &ctx, 4.3, "Apply");
    let busy = frame(&mut app, &ctx, 4.4, vec![]);
    assert!(has_text(&busy, "Changes not sent"));
    assert!(has_text(
        &busy,
        "Folder: 0 · Tags: 2 · Port: 0 · Gateway: 0"
    ));
    assert!(matches!(
        commands.recv(),
        Delivery::Command(Command::AddFolder(_))
    ));
    frame(&mut app, &ctx, 4.5, vec![]);
    assert!(app.dialog.is_some());
    click_text(&mut app, &ctx, 4.8, "Apply");
    assert!(app.dialog.is_none());
    assert!(!app.ws.send(Command::AddFolder("probe".into())));
    assert!(
        matches!(commands.recv(), Delivery::Command(Command::SaveGroup { drafts })
        if drafts.len() == 2 && drafts.iter().all(|d| d.tags == ["qa"] && d.port == 22))
    );
}

#[test]
fn folder_drafts_survive_a_busy_queue_until_explicit_retry() {
    use ptsr_model::command_queue::{self, Delivery};
    let (initial, _events, _commands) = fixture();
    for rename in [true, false] {
        let (tx, commands) = command_queue::channel(1);
        let (_events, rx) = channel();
        let mut app = PtsrApp::new(tx, rx);
        app.ws.event(Event::Snapshot(initial.ws.snapshot.clone()));
        let ctx = egui::Context::default();
        app.folder = "Ops/Unix".into();
        app.dialog = Some(if rename {
            Dialog::RenameFolder {
                path: app.folder.clone(),
                name: "Servers".into(),
            }
        } else {
            Dialog::Folder(" Ops/New ".into())
        });
        let button = if rename {
            "Переименовать"
        } else {
            "Создать"
        };
        let fill = |app: &mut PtsrApp| assert!(app.ws.send(Command::AddFolder("busy".into())));
        let drain = || {
            assert!(
                matches!(commands.recv(), Delivery::Command(Command::AddFolder(s)) if s == "busy")
            )
        };
        fill(&mut app);
        frame(&mut app, &ctx, 0.1, vec![]);
        click_text(&mut app, &ctx, 0.3, button);
        assert!(app.ws.notice.contains("Служба занята"));
        assert_eq!(app.folder, "Ops/Unix");
        match &app.dialog {
            Some(Dialog::RenameFolder { path, name }) if rename => {
                assert_eq!(path, "Ops/Unix");
                assert_eq!(name, "Servers");
            }
            Some(Dialog::Folder(path)) if !rename => assert_eq!(path, " Ops/New "),
            _ => panic!("lost folder draft"),
        }
        drain();
        frame(&mut app, &ctx, 0.4, vec![]);
        fill(&mut app);
        drain();
        click_text(&mut app, &ctx, 0.7, button);
        assert!(app.dialog.is_none());
        assert!(!app.ws.send(Command::AddFolder("probe".into())));
        match commands.recv() {
            Delivery::Command(Command::RenameFolder { path, name }) if rename => {
                assert_eq!(path, "Ops/Unix");
                assert_eq!(name, "Servers");
                assert_eq!(app.folder, "Ops/Servers");
            }
            Delivery::Command(Command::AddFolder(path)) if !rename => assert_eq!(path, "Ops/New"),
            _ => panic!("unexpected command"),
        }
    }
}

#[test]
fn folder_delete_rejects_replaced_child_even_when_counts_match() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.ws.snapshot.folders = vec!["Ops".into(), "Ops/Unix".into(), "Ops/Empty".into()];
    app.folder = "Ops".into();
    app.ws.selected = None;
    click_text(&mut app, &ctx, 0.3, "Удалить");
    frame(&mut app, &ctx, 0.4, vec![]);
    let shown = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(has_text(&shown, "Сессии: 1 · Папки: 3 (включая эту)"));
    let delete = label(&shown, "Удалить папку");
    let mut changed = app.ws.snapshot.clone();
    changed.profiles[0].id = "replacement".into();
    events.send(Event::Snapshot(changed)).unwrap();
    let stale = frame(&mut app, &ctx, 0.7, click(delete));
    let next = frame(&mut app, &ctx, 0.8, vec![]);
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::DeleteFolder { .. })),
        "stale confirmation sent"
    );
    for out in [&stale, &next] {
        assert!(has_text(out, Language::Ru.deletion_refused()));
    }
    assert!(has_text(&shown, "Ops/Empty") && has_text(&shown, "Ops/Unix · QA target"));
}

/// The delete confirmation states how much goes away and sends one subtree
/// deletion only after the explicit press.
#[test]
fn folder_delete_states_the_scope_and_sends_one_subtree_command() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.folder = "Ops".into();
    app.ws.snapshot.folders = vec!["Ops".into(), "Ops/Unix".into()];
    app.dialog = Some(Dialog::delete_folder(&app.ws.snapshot, "Ops"));
    frame(&mut app, &ctx, 0.08, vec![]);
    let shown = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(
        has_text(&shown, "Сессии: 1 · Папки: 2 (включая эту)"),
        "scope must name what is removed; texts: {:?}",
        inspect(&shown)
            .0
            .iter()
            .map(|(s, _)| s.clone())
            .collect::<Vec<_>>()
    );
    assert!(has_text(
        &shown,
        "Файлы и сеансы на серверах не затрагиваются."
    ));
    let cancel = label(&shown, "Отмена");
    click_at(&mut app, &ctx, 0.2, cancel);
    assert!(app.dialog.is_none(), "cancel closes without deleting");
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(command, Command::Resize { .. }), "{command:?}");
    }
    assert_eq!(app.folder, "Ops");
    app.dialog = Some(Dialog::delete_folder(&app.ws.snapshot, "Ops"));
    frame(&mut app, &ctx, 0.28, vec![]);
    let shown = frame(&mut app, &ctx, 0.3, vec![]);
    let delete = label(&shown, "Удалить папку");
    click_at(&mut app, &ctx, 0.4, delete);
    let mut sent = vec![];
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::DeleteFolder { expected } => {
                assert!(expected.matches(&app.ws.snapshot));
                sent.push(expected.path);
            }
            Command::Resize { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(sent, vec!["Ops".to_string()]);
    assert!(app.dialog.is_none());
    assert_eq!(app.folder, "", "deleted folder is no longer selected");
}

/// Folder actions stay disabled while the store cannot be written.
#[test]
fn folder_dialogs_refuse_to_send_without_a_ready_store() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.ready = false;
    app.ws.snapshot.folders = vec!["Ops".into(), "Ops/Unix".into()];
    app.dialog = Some(Dialog::delete_folder(&app.ws.snapshot, "Ops"));
    frame(&mut app, &ctx, 0.08, vec![]);
    let shown = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(has_text(&shown, "Список подключений сейчас недоступен."));
    let delete = label(&shown, "Удалить папку");
    click_at(&mut app, &ctx, 0.2, delete);
    assert!(app.dialog.is_some());
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(command, Command::Resize { .. }), "{command:?}");
    }
}

#[test]
fn folder_helpers_count_the_subtree_and_move_the_selection() {
    assert!(super::sidebar::folder_within("Ops/Unix", "Ops"));
    assert!(super::sidebar::folder_within("Ops", "Ops"));
    assert!(!super::sidebar::folder_within("Opsy", "Ops"));
    assert!(!super::sidebar::folder_within("Ops", "Ops/Unix"));
    assert_eq!(
        super::sidebar::folder_after_rename("Ops/Unix", "Ops", "Servers"),
        "Servers/Unix"
    );
    assert_eq!(
        super::sidebar::folder_after_rename("Ops", "Ops", "Servers"),
        "Servers"
    );
    assert_eq!(
        super::sidebar::folder_after_rename("Other", "Ops", "X"),
        "Other"
    );
    assert_eq!(super::sidebar::folder_after_delete("Ops/Unix", "Ops"), "");
    assert_eq!(
        super::sidebar::folder_after_delete("Ops/Unix/child", "Ops/Unix"),
        "Ops"
    );
    assert_eq!(super::sidebar::folder_after_delete("Other", "Ops"), "Other");
    let profile = |id: &str, folder: &str| ProfileMeta {
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        id: id.into(),
        name: id.into(),
        folder: folder.into(),
        protocol: Protocol::Ssh,
        host: "fixture.invalid".into(),
        port: 22,
        username: "qa".into(),
        has_password: false,
        tags: Vec::new(),
    };
    let folders = vec!["Empty".to_string()];
    let profiles = vec![
        profile("p1", "Ops/Unix/deep"),
        profile("p2", "Ops"),
        profile("p3", "Other"),
    ];
    assert_eq!(
        super::sidebar::folder_usage(&folders, &profiles, "Ops"),
        (2, 3),
        "two sessions and three implicit folders under Ops"
    );
    assert_eq!(
        super::sidebar::folder_usage(&folders, &profiles, "Empty"),
        (0, 1)
    );
    assert!(crate::forms::folder_segment_ok("Servers"));
    assert!(!crate::forms::folder_segment_ok(""));
    assert!(!crate::forms::folder_segment_ok(" Servers"));
    assert!(!crate::forms::folder_segment_ok("a/b"));
    assert!(!crate::forms::folder_segment_ok(".."));
    assert!(!crate::forms::folder_segment_ok("a\tb"));
}

/// Colours of the single galley that paints exactly `text`.
fn painted_colours(output: &FullOutput, text: &str) -> Option<Vec<Color32>> {
    fn walk(shape: &Shape, text: &str, out: &mut Option<Vec<Color32>>) {
        match shape {
            Shape::Vec(items) => {
                for item in items {
                    walk(item, text, out);
                }
            }
            Shape::Text(text_shape) if text_shape.galley.job.text == text => {
                *out = Some(
                    text_shape
                        .galley
                        .job
                        .sections
                        .iter()
                        .map(|section| section.format.color)
                        .collect(),
                );
            }
            _ => {}
        }
    }
    let mut out = None;
    for shape in &output.shapes {
        walk(&shape.shape, text, &mut out);
    }
    out
}

#[test]
fn ssh_paste_confirmation_expires_before_the_replacement_pty_can_receive_input() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    let state = |stage| Event::State {
        pane,
        stage,
        message: String::new(),
    };
    events.send(state(Stage::Connected)).unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, Pos2::new(700., 400.));
    let paste = || vec![egui::Event::Paste("one\ntwo".into())];
    frame(&mut app, &ctx, 0.3, paste());
    frame(&mut app, &ctx, 0.4, vec![]);
    let shown = frame(&mut app, &ctx, 0.5, vec![]);
    let destination = format!("SSH · #{pane} · fixture.invalid:22 · QA target");
    assert!(visible_label(&shown, &destination, Vec2::new(1100., 720.)).is_some());
    let mut changed = app.ws.snapshot.clone();
    changed.profiles[0].port = 2222;
    events.send(Event::Snapshot(changed)).unwrap();
    let shown = frame(&mut app, &ctx, 0.55, vec![]);
    assert_eq!(app.ws.snapshot.profiles[0].port, 2222);
    assert!(visible_label(&shown, &destination, Vec2::new(1100., 720.)).is_some());
    assert!(!has_text(&shown, "one\\ntwo"));
    let target = label(&shown, "Вставить текст");
    let mut gesture = click(target);
    let release = gesture.pop().unwrap();
    frame(&mut app, &ctx, 0.6, gesture);
    let inputs = || {
        commands
            .try_iter()
            .filter_map(|cmd| match cmd {
                Command::Input { pane, bytes } => Some((pane, bytes)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert!(inputs().is_empty());
    // No intervening disconnected frame or tab switch to clear the dialog.
    events.send(Event::TransferChannelClosed(pane)).unwrap();
    events.send(state(Stage::Connecting)).unwrap();
    events.send(state(Stage::Connected)).unwrap();
    let replaced = frame(&mut app, &ctx, 0.7, vec![release]);
    assert!(app.ws.tab(pane).unwrap().connected_ssh());
    assert!(inputs().is_empty(), "old paste reached replacement PTY");
    assert!(!has_text(&replaced, "Вставить текст"));

    click_at(&mut app, &ctx, 0.9, Pos2::new(700., 400.));
    events
        .send(Event::Bytes {
            pane,
            bytes: b"\x1b[?2004h".to_vec(),
        })
        .unwrap();
    frame(&mut app, &ctx, 1.0, paste());
    frame(&mut app, &ctx, 1.1, vec![]);
    let fresh = frame(&mut app, &ctx, 1.2, vec![]);
    assert!(inputs().is_empty());
    click_at(&mut app, &ctx, 1.3, label(&fresh, "Вставить текст"));
    frame(&mut app, &ctx, 1.4, vec![]);
    assert_eq!(inputs(), [(pane, b"\x1b[200~one\ntwo\x1b[201~".to_vec())]);
}

#[test]
fn journal_checked_dialog_cannot_authorize_a_replacement_ssh_session() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    let state = |stage| Event::State {
        pane,
        stage,
        message: String::new(),
    };
    events.send(state(Stage::Connected)).unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let live = frame(&mut app, &ctx, 0.2, vec![]);
    click_at(&mut app, &ctx, 0.3, label(&live, "Журнал"));
    frame(&mut app, &ctx, 0.4, vec![]);
    let prompt = frame(&mut app, &ctx, 0.5, vec![]);
    let mark = label(&prompt, "Я согласен на запись фактов этого сеанса");
    click_at(&mut app, &ctx, 0.6, mark);
    assert!(matches!(
        app.dialog,
        Some(Dialog::Journal { consent: true, .. })
    ));
    events.send(Event::TransferChannelClosed(pane)).unwrap();
    events.send(state(Stage::Connecting)).unwrap();
    events.send(state(Stage::Connected)).unwrap();
    let replaced = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(app.ws.tab(pane).unwrap().connected_ssh());
    assert!(!has_text(&replaced, "Начать запись"));
    assert!(has_text(
        &replaced,
        "Сеанс SSH недоступен. Запись невозможна."
    ));
    // The modal recenters after losing the checkbox and start button.
    let settled = frame(&mut app, &ctx, 0.8, vec![]);
    click_at(&mut app, &ctx, 0.9, label(&settled, "Отмена"));
    assert!(app.dialog.is_none() && !app.ws.recording(pane));
}

#[test]
fn journal_end_disables_stale_consent_but_allows_cancel() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    let state = |stage| Event::State {
        pane,
        stage,
        message: String::new(),
    };
    events.send(state(Stage::Connected)).unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    app.dialog = Some(Dialog::Journal {
        pane,
        generation: app.ws.tab(pane).unwrap().ssh_generation,
        consent: true,
    });
    frame(&mut app, &ctx, 0.2, vec![]);
    let live = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(has_text(&live, "Начать запись"));
    events.send(state(Stage::Closed)).unwrap();
    frame(&mut app, &ctx, 0.4, vec![]);
    let ended = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(!has_text(&ended, "Начать запись") && !has_text(&ended, "Запись идёт."));
    assert!(has_text(&ended, "Сеанс SSH недоступен. Запись невозможна."));
    click_at(&mut app, &ctx, 0.6, label(&ended, "Отмена"));
    assert!(app.dialog.is_none() && !app.ws.recording(pane));
}

#[test]
fn socks_dialog_controls_only_its_own_pane_proxy() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    while commands.try_recv().is_ok() {}
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: String::new(),
        local: String::new(),
    }));
    frame(&mut app, &ctx, 0.3, vec![]);
    let shown = frame(&mut app, &ctx, 0.35, vec![]);
    assert!(
        has_text(&shown, "Запустить SOCKS5"),
        "{:?}",
        inspect(&shown).0
    );
    let start = label(&shown, "Запустить SOCKS5");
    click_at(&mut app, &ctx, 0.4, start);
    let mut sent = vec![];
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::SocksTunnel { pane: p, enable } => sent.push((p, enable)),
            Command::Resize { .. } | Command::ListDir { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(sent, vec![(pane, true)]);

    // The port published by this pane's session is shown, and only stopping
    // that proxy leaves the dialog with one command.
    events
        .send(Event::SocksStatus {
            pane,
            port: Some(5050),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.5, vec![]);
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: String::new(),
        local: String::new(),
    }));
    frame(&mut app, &ctx, 0.55, vec![]);
    let shown = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(
        has_text(&shown, "socks5://127.0.0.1:5050"),
        "{:?}",
        inspect(&shown).0
    );
    let stop = label(&shown, "Остановить SOCKS5");
    click_at(&mut app, &ctx, 0.7, stop);
    let mut sent = vec![];
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::SocksTunnel { pane: p, enable } => sent.push((p, enable)),
            Command::Resize { .. } | Command::ListDir { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(sent, vec![(pane, false)]);
}

#[test]
fn socks_start_is_disabled_before_the_pane_is_connected() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    while commands.try_recv().is_ok() {}
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: String::new(),
        local: String::new(),
    }));
    frame(&mut app, &ctx, 0.15, vec![]);
    let shown = frame(&mut app, &ctx, 0.2, vec![]);
    let start = label(&shown, "Запустить SOCKS5");
    click_at(&mut app, &ctx, 0.3, start);
    while let Ok(command) = commands.try_recv() {
        assert!(
            !matches!(command, Command::SocksTunnel { .. }),
            "a disabled button started the proxy"
        );
    }
}

#[test]
fn diagnostics_dialog_opens_for_the_active_pane_and_shows_its_own_counters() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    frame(&mut app, &ctx, 0.1, vec![]);
    events
        .send(Event::State {
            pane,
            stage: Stage::Connected,
            message: String::new(),
        })
        .unwrap();
    frame(&mut app, &ctx, 0.2, vec![]);
    while commands.try_recv().is_ok() {}
    {
        let term = app.ws.tab_mut(pane).unwrap().term_mut().unwrap();
        term.received_bytes = 4321;
        term.sent_bytes = 21;
    }
    let shown = open_menu(&mut app, &ctx, 0.3, "Ещё");
    let open = label(&shown, "Диагностика");
    click_at(&mut app, &ctx, 0.4, open);
    let shown = frame(&mut app, &ctx, 0.5, vec![]);
    let (texts, _) = inspect(&shown);
    assert!(
        texts
            .iter()
            .any(|(s, _)| s == "Вывод, полученный этой панелью: 4321 Б"),
        "{texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|(s, _)| s == "Ввод, отправленный в канал: 21 Б"),
        "{texts:?}"
    );
    assert!(
        has_text(&shown, "это не скорость сети"),
        "the report must name what the numbers do not measure: {texts:?}"
    );
    // Reading the report is passive: no input, resize or SFTP command follows.
    while let Ok(command) = commands.try_recv() {
        assert!(matches!(command, Command::Resize { .. }), "{command:?}");
    }
}

#[test]
fn diagnostics_reports_rdp_numbers_as_unavailable_not_zero() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.event(Event::Snapshot(Snapshot {
        profiles: vec![ProfileMeta {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            gateway: None,
            id: "rdp-1".into(),
            name: "QA desktop".into(),
            folder: String::new(),
            protocol: Protocol::Rdp,
            host: "fixture.invalid".into(),
            port: 3389,
            username: "qa".into(),
            has_password: false,
            tags: Vec::new(),
        }],
        ..Default::default()
    }));
    app.ws.pick("rdp-1");
    app.ws.connect();
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected RDP connect")
    };
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    assert!(matches!(
        app.ws.tab(pane).unwrap().content,
        crate::state::Content::Desktop(_)
    ));
    app.dialog = Some(Dialog::Tools(Tool::Diagnostics { pane }));
    frame(&mut app, &ctx, 0.2, vec![]);
    let shown = frame(&mut app, &ctx, 0.3, vec![]);
    let (texts, _) = inspect(&shown);
    assert!(
        has_text(&shown, "недоступно — клиент не измеряет канал"),
        "{texts:?}"
    );
    assert!(
        has_text(&shown, "недоступно — не запрашивается"),
        "{texts:?}"
    );
    assert!(
        !texts.iter().any(|(s, _)| s.contains("0 Б")),
        "an unmeasured channel must not be rendered as zero: {texts:?}"
    );
}

fn plain_key(key: Key) -> Vec<egui::Event> {
    modified_key(key, egui::Modifiers::NONE)
}
fn modified_key(key: Key, modifiers: egui::Modifiers) -> Vec<egui::Event> {
    vec![egui::Event::Key {
        key,
        modifiers,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
    }]
}

#[test]
fn tree_arrows_walk_the_visible_rows_and_never_connect() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "QA target"));
    assert_eq!(app.ws.selected.as_deref(), Some("ssh-1"));
    while commands.try_recv().is_ok() {}

    frame(&mut app, &ctx, 0.2, plain_key(Key::ArrowUp));
    assert_eq!(app.ws.selected, None, "a folder row is not a connection");
    assert_eq!(app.folder, "Ops/Unix");
    frame(&mut app, &ctx, 0.3, plain_key(Key::ArrowUp));
    assert_eq!(app.folder, "Ops");
    frame(&mut app, &ctx, 0.4, plain_key(Key::End));
    assert_eq!(app.ws.selected.as_deref(), Some("ssh-1"));
    assert_eq!(app.folder, "Ops/Unix");
    frame(&mut app, &ctx, 0.5, plain_key(Key::Home));
    assert_eq!(app.folder, "Ops");
    assert_eq!(app.ws.selected, None);
    frame(&mut app, &ctx, 0.6, plain_key(Key::ArrowDown));
    frame(&mut app, &ctx, 0.7, plain_key(Key::ArrowDown));
    assert_eq!(app.ws.selected.as_deref(), Some("ssh-1"));
    // Home/End/arrows only move the cursor: the row is picked, not opened.
    assert!(
        !commands.try_iter().any(|command| matches!(
            command,
            Command::ConnectChecked { .. } | Command::ConnectInteractive { .. }
        )),
        "walking the tree must not open a session"
    );
    assert_eq!(app.ws.tabs.len(), 0);
}

fn left_press(app: &mut PtsrApp, ctx: &egui::Context, time: f64) {
    let mut keys = plain_key(Key::ArrowLeft);
    frame(app, ctx, time, keys.clone());
    if let egui::Event::Key { pressed, .. } = &mut keys[0] {
        *pressed = false;
    }
    frame(app, ctx, time + 0.02, keys);
}

#[test]
fn left_on_folded_profile_folder_selects_parent_without_connecting() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "▱ Unix"));
    assert_eq!(app.folder, "Ops/Unix");
    left_press(&mut app, &ctx, 0.2);
    assert!(app.folded.contains("Ops/Unix"));
    assert_eq!(app.folder, "Ops/Unix");
    left_press(&mut app, &ctx, 0.3);
    assert_eq!(app.folder, "Ops");
    assert!(app.folded.contains("Ops/Unix"));
    assert!(!app.folded.contains("Ops"));
    assert!(app.ws.selected.is_none() && app.ws.tabs.is_empty());
    left_press(&mut app, &ctx, 0.4);
    assert!(app.folded.contains("Ops"));
    assert!(!commands.try_iter().any(|c| matches!(
        c,
        Command::ConnectChecked { .. } | Command::ConnectInteractive { .. }
    )));
}

#[test]
fn pending_branch_right_keeps_request_left_cancels_and_retry_ignores_late_reply() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let folder = |name: &str| Entry {
        name: name.into(),
        is_dir: true,
        size: None,
        mode: None,
    };
    app.ws.tab_mut(pane).unwrap().sftp.entries = vec![folder("a")];
    let listing = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&listing, "▱ a"));
    let requests = || {
        commands
            .try_iter()
            .filter_map(|cmd| match cmd {
                Command::ListDir {
                    pane: p,
                    path,
                    request,
                } => {
                    assert_eq!(p, pane);
                    assert_eq!(path, "/test/a");
                    Some(request)
                }
                Command::Resize { .. } => None,
                _ => panic!("unexpected command during expansion"),
            })
            .collect::<Vec<_>>()
    };
    for (time, mods) in [(0.25, egui::Modifiers::ALT), (0.27, egui::Modifiers::SHIFT)] {
        frame(&mut app, &ctx, time, modified_key(Key::ArrowRight, mods));
        assert!(requests().is_empty());
        assert!(app.ws.tab(pane).unwrap().sftp.branch_pending.is_none());
    }
    frame(&mut app, &ctx, 0.3, plain_key(Key::ArrowRight));
    let pending = app
        .ws
        .tab(pane)
        .unwrap()
        .sftp
        .branch_pending
        .clone()
        .unwrap();
    assert_eq!(requests(), [pending.0]);
    for (time, mods) in [(0.33, egui::Modifiers::ALT), (0.36, egui::Modifiers::SHIFT)] {
        frame(&mut app, &ctx, time, modified_key(Key::ArrowLeft, mods));
        assert_eq!(
            app.ws.tab(pane).unwrap().sftp.branch_pending.as_ref(),
            Some(&pending)
        );
        assert!(requests().is_empty());
    }
    frame(&mut app, &ctx, 0.4, plain_key(Key::ArrowRight));
    assert_eq!(
        app.ws.tab(pane).unwrap().sftp.branch_pending.as_ref(),
        Some(&pending)
    );
    left_press(&mut app, &ctx, 0.5);
    assert!(app.ws.tab(pane).unwrap().sftp.branch_pending.is_none());
    assert!(requests().is_empty());
    frame(&mut app, &ctx, 0.6, plain_key(Key::ArrowRight));
    let retry = app
        .ws
        .tab(pane)
        .unwrap()
        .sftp
        .branch_pending
        .clone()
        .unwrap();
    assert_ne!(retry.0, pending.0);
    assert_eq!(requests(), [retry.0]);
    let reply = |request, name| Event::Directory {
        pane,
        request,
        path: "/test/a".into(),
        entries: vec![folder(name)],
    };
    app.ws.event(reply(pending.0, "stale"));
    let tree = &app.ws.tab(pane).unwrap().sftp;
    assert_eq!(tree.branch_pending.as_ref(), Some(&retry));
    assert!(tree.branches.is_empty());
    app.ws.event(reply(retry.0, "current"));
    let listing = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(has_text(&listing, "▱ current") && !has_text(&listing, "▱ stale"));
    assert!(requests().is_empty());
}

#[test]
fn pending_branch_left_only_cancels_its_own_row() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let folder = |name: &str| Entry {
        name: name.into(),
        is_dir: true,
        size: None,
        mode: None,
    };
    let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
    tree.entries = vec![folder("a")];
    tree.branches
        .insert("/test/a".into(), vec![folder("b"), folder("bb")]);
    tree.branch_listings.insert("/test/a".into(), 318);
    let listing = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&listing, "▱ b"));
    frame(&mut app, &ctx, 0.3, plain_key(Key::ArrowRight));
    let pending = app
        .ws
        .tab(pane)
        .unwrap()
        .sftp
        .branch_pending
        .clone()
        .unwrap();
    assert_eq!(pending.1, "/test/a/b");
    frame(&mut app, &ctx, 0.4, plain_key(Key::ArrowDown));
    assert_eq!(
        app.ws.tab(pane).unwrap().sftp.selection,
        Some(("/test/a/bb".into(), None))
    );
    left_press(&mut app, &ctx, 0.5);
    let tree = &app.ws.tab(pane).unwrap().sftp;
    assert_eq!(tree.selection, Some(("/test/a".into(), None)));
    assert_eq!(tree.branch_pending.as_ref(), Some(&pending));
    frame(&mut app, &ctx, 0.6, plain_key(Key::ArrowDown));
    assert_eq!(
        app.ws.tab(pane).unwrap().sftp.selection,
        Some((pending.1, None))
    );
    left_press(&mut app, &ctx, 0.7);
    let tree = &app.ws.tab(pane).unwrap().sftp;
    assert!(tree.branch_pending.is_none());
    assert!(tree.branches.contains_key("/test/a"));
    assert_eq!(
        commands
            .try_iter()
            .filter(|c| matches!(c, Command::ListDir { .. }))
            .count(),
        1
    );
}

#[test]
fn left_on_folded_remote_folder_selects_parent_without_listing() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let folder = |name: &str| Entry {
        name: name.into(),
        is_dir: true,
        size: None,
        mode: None,
    };
    let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
    tree.entries = vec![folder("a")];
    tree.branches.insert("/test/a".into(), vec![folder("b")]);
    tree.branches.insert("/test/a/b".into(), vec![folder("c")]);
    tree.branch_listings.insert("/test/a".into(), 318);
    tree.branch_listings.insert("/test/a/b".into(), 319);
    let listing = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&listing, "▱ b"));
    assert_eq!(
        app.ws.tab(pane).unwrap().sftp.selection,
        Some(("/test/a/b".into(), None))
    );
    left_press(&mut app, &ctx, 0.3);
    let tree = &app.ws.tab(pane).unwrap().sftp;
    assert!(!tree.branches.contains_key("/test/a/b"));
    assert!(!tree.branch_listings.contains_key("/test/a/b"));
    assert_eq!(tree.branch_listings.get("/test/a"), Some(&318));
    assert!(tree.branches.contains_key("/test/a"));
    left_press(&mut app, &ctx, 0.4);
    let tree = &app.ws.tab(pane).unwrap().sftp;
    assert_eq!(tree.selection, Some(("/test/a".into(), None)));
    assert!(tree.branches.contains_key("/test/a"));
    left_press(&mut app, &ctx, 0.5);
    assert!(app.ws.tab(pane).unwrap().sftp.branches.is_empty());
    assert!(app.ws.tab(pane).unwrap().sftp.branch_listings.is_empty());
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::ListDir { .. } | Command::OpenText { .. }))
    );
}

#[test]
fn tree_arrows_collapse_and_expand_the_folder_under_the_cursor() {
    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "▱ Ops"));
    assert_eq!(app.folder, "Ops");

    let exact = |output: &FullOutput, text: &str| inspect(output).0.iter().any(|(s, _)| s == text);
    for (time, mods) in [(0.15, egui::Modifiers::ALT), (0.17, egui::Modifiers::SHIFT)] {
        let output = frame(&mut app, &ctx, time, modified_key(Key::ArrowLeft, mods));
        assert!(!app.folded.contains("Ops"));
        assert!(exact(&output, "QA target"));
    }
    frame(&mut app, &ctx, 0.2, plain_key(Key::ArrowLeft));
    let collapsed = frame(&mut app, &ctx, 0.3, vec![]);
    assert!(app.folded.contains("Ops"));
    assert!(!exact(&collapsed, "QA target"), "children are hidden");
    assert!(!has_text(&collapsed, "▱ Unix"));

    frame(&mut app, &ctx, 0.4, plain_key(Key::ArrowRight));
    let expanded = frame(&mut app, &ctx, 0.5, vec![]);
    assert!(!app.folded.contains("Ops"));
    assert!(exact(&expanded, "QA target"));

    // Enter on a folder toggles it in place, exactly like the square +/−.
    frame(&mut app, &ctx, 0.6, plain_key(Key::Enter));
    let toggled = frame(&mut app, &ctx, 0.7, vec![]);
    assert!(app.folded.contains("Ops"));
    assert!(!exact(&toggled, "QA target"));
}

#[test]
fn profile_rows_keep_enter_f2_and_delete_on_the_keyboard_cursor() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "QA target"));
    assert_eq!(app.ws.selected.as_deref(), Some("ssh-1"));
    // A click only selects the row; Enter is what opens the connection.
    assert!(
        !commands.try_iter().any(|command| matches!(
            command,
            Command::ConnectChecked { .. } | Command::ConnectInteractive { .. }
        )),
        "a single click must not connect"
    );
    frame(&mut app, &ctx, 0.2, plain_key(Key::Enter));
    assert!(
        commands.try_iter().any(|command| matches!(
            command,
            Command::ConnectChecked { .. } | Command::ConnectInteractive { .. }
        )),
        "Enter on the focused row must open the connection"
    );
}

#[test]
fn f2_edits_the_focused_connection_without_saving_it() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "QA target"));
    while commands.try_recv().is_ok() {}
    frame(&mut app, &ctx, 0.2, plain_key(Key::F2));
    assert!(
        matches!(app.dialog, Some(Dialog::Profile(_))),
        "F2 must open the connection editor for the focused row"
    );
    assert!(
        !commands.try_iter().any(|command| matches!(
            command,
            Command::SaveProfile { .. } | Command::DeleteProfile(_)
        )),
        "opening the editor must not save or delete anything"
    );
}

#[test]
fn deletion_confirmation_identifies_the_target_and_rejects_a_changed_snapshot() {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "QA target"));
    frame(&mut app, &ctx, 0.2, plain_key(Key::Delete));
    frame(&mut app, &ctx, 0.3, vec![]);
    let shown = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&shown, "Подтвердить удаление"));
    for field in [
        "Папка: Ops/Unix",
        "SSH · fixture.invalid:22",
        "Пользователь: qa",
    ] {
        assert!(has_text(&shown, field), "missing deletion detail: {field}");
    }
    let mut changed = app.ws.snapshot.clone();
    changed.profiles[0].port = 2222;
    events.send(Event::Snapshot(changed)).unwrap();
    let refused = frame(
        &mut app,
        &ctx,
        0.5,
        click(label(&shown, "Подтвердить удаление")),
    );
    assert!(has_text(&refused, "Запись изменилась"));
    assert!(!has_text(&refused, "Подтвердить удаление"));
    let next = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(
        has_text(&next, "Запись изменилась"),
        "refusal dismissed by the stale click"
    );
    assert!(commands.try_recv().is_err());
}

#[test]
fn delete_asks_before_removing_the_focused_connection() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let first = frame(&mut app, &ctx, 0.0, vec![]);
    click_at(&mut app, &ctx, 0.1, label(&first, "QA target"));
    while commands.try_recv().is_ok() {}
    // Move to the folder row and back, so the cursor really is keyboard-driven.
    frame(&mut app, &ctx, 0.2, plain_key(Key::ArrowUp));
    frame(&mut app, &ctx, 0.3, plain_key(Key::ArrowDown));
    frame(&mut app, &ctx, 0.4, plain_key(Key::Delete));
    match &app.dialog {
        Some(Dialog::DeleteProfile(profile)) => {
            assert_eq!(profile, &app.ws.snapshot.profiles[0]);
        }
        _ => panic!("Delete must ask first"),
    }
    assert!(
        !commands
            .try_iter()
            .any(|command| matches!(command, Command::DeleteProfile(_))),
        "the row must survive until the confirmation is accepted"
    );
}

fn comparison_fixture() -> (
    PtsrApp,
    egui::Context,
    Sender<Event>,
    Receiver<Command>,
    PaneId,
) {
    let (mut app, events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    frame(&mut app, &ctx, 0.05, vec![]);
    let request = commands
        .try_iter()
        .find_map(|cmd| match cmd {
            Command::ListDir { request, .. } => Some(request),
            _ => None,
        })
        .expect("initial list");
    app.ws.event(Event::Directory {
        pane,
        request,
        path: "/test".into(),
        entries: vec![],
    });
    app.files = true;
    (app, ctx, events, commands, pane)
}

#[cfg(windows)]
#[test]
fn explorer_refusal_retires_only_the_unbound_destination() {
    let (mut app, _, _events, commands, pane) = comparison_fixture();
    // The fixture can still have resize notifications after its initial listing.
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { .. }))
    );
    let make = || crate::explorer::Export::new("/test", "file.bin").unwrap();
    let offer = make();
    let first = offer.local.clone();
    let reject = |pane, local| Event::DownloadRefused {
        pane,
        local,
        message: "full".into(),
    };
    app.ws.tab_mut(pane).unwrap().sftp.export = Some(offer);
    app.ws.event(reject(pane + 1, first.clone()));
    app.ws
        .event(reject(pane, std::path::PathBuf::from("other/file.bin")));
    app.ws.event(Event::Transfer {
        pane,
        message: "full".into(),
    });
    assert!(
        app.ws
            .tab(pane)
            .unwrap()
            .sftp
            .export
            .as_ref()
            .unwrap()
            .awaiting(&first)
    );
    app.ws.event(reject(pane, first.clone()));
    let tree = &app.ws.tab(pane).unwrap().sftp;
    assert!(tree.export.is_none() && tree.transfers.is_empty());
    assert_eq!(tree.message, "full");
    assert!(!first.parent().unwrap().exists());
    let retry = make();
    let local = retry.local.clone();
    app.ws.tab_mut(pane).unwrap().sftp.export = Some(retry);
    app.ws.event(reject(pane, first));
    app.ws.event(Event::TransferUpdate {
        pane,
        transfer: 9,
        kind: ptsr_model::TransferKind::Download,
        name: "file.bin".into(),
        state: ptsr_model::TransferState::Queued,
    });
    app.ws.event(Event::DownloadTarget {
        pane,
        transfer: 9,
        local: local.clone(),
    });
    app.ws.event(reject(pane, local.clone()));
    let export = app.ws.tab(pane).unwrap().sftp.export.as_ref().unwrap();
    assert_eq!(export.local, local);
    assert!(!export.awaiting(&local));
    assert!(commands.try_recv().is_err());
}

#[cfg(windows)]
#[test]
fn sftp125_external_drag_begins_on_file_without_local_folder() {
    for cancel in [false, true] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        let name = "virtual.bin";
        app.ws.tab_mut(pane).unwrap().sftp.entries.push(Entry {
            name: name.into(),
            size: Some(5),
            is_dir: false,
            mode: None,
        });
        let pic = frame(&mut app, &ctx, 0.2, vec![]);
        let pos = file_cells(&pic, name, "5 Б").0;
        frame(&mut app, &ctx, 0.3, vec![egui::Event::PointerMoved(pos)]);
        let mut press = click(pos);
        press.pop();
        frame(&mut app, &ctx, 0.4, press);
        assert!(app.ws.tab(pane).unwrap().sftp.export.is_none());
        let mut events = vec![egui::Event::PointerMoved(pos + Vec2::new(16., 1.))];
        if cancel {
            events.push(egui::Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            });
        }
        frame(&mut app, &ctx, 0.5, events);
        let tree = &app.ws.tab(pane).unwrap().sftp;
        assert!(tree.local.folder.is_none());
        assert_eq!(
            tree.export.as_ref().map(|p| p.source.as_str()),
            if cancel {
                None
            } else {
                Some("/test/virtual.bin")
            }
        );
        for c in commands.try_iter() {
            assert!(matches!(c, Command::Resize { .. }), "cancel={cancel} {c:?}");
        }
    }
}

#[cfg(windows)]
#[test]
fn explorer_preparation_needs_a_listed_file_and_an_explicit_click() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let name = "отчёт 1.txt";
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    remote.selection = Some(("/test".into(), Some(name.into())));
    assert!(remote.local.folder.is_none());
    click_text(&mut app, &ctx, 0.4, "Для Проводника");
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { .. }))
    );
    app.ws.tab_mut(pane).unwrap().sftp.entries.push(Entry {
        name: name.into(),
        size: Some(4),
        mode: None,
        is_dir: false,
    });
    click_text(&mut app, &ctx, 0.9, "Для Проводника");
    let Command::Download {
        pane: target,
        dir,
        name: file,
        local,
    } = commands.try_recv().unwrap()
    else {
        panic!("expected a download")
    };
    assert_eq!(target, pane);
    assert_eq!(dir, "/test");
    assert_eq!(file, name);
    assert_eq!(local.file_name().unwrap(), name);
    assert!(!local.exists());
    let parent = local.parent().unwrap();
    assert!(parent.is_absolute() && parent.is_dir());
    assert!(commands.try_recv().is_err());
    use ptsr_model::{TransferKind, TransferState};
    let update = |id, state| Event::TransferUpdate {
        pane,
        transfer: id,
        name: name.into(),
        kind: TransferKind::Download,
        state,
    };
    app.ws.event(update(41, TransferState::Queued));
    app.ws.event(Event::DownloadTarget {
        pane,
        transfer: 41,
        local: parent.join("other"),
    });
    app.ws.event(update(41, TransferState::Done));
    let pending = frame(&mut app, &ctx, 1.0, vec![]);
    assert!(has_text(&pending, "Запрошена временная копия"));
    app.ws.event(update(42, TransferState::Queued));
    app.ws.event(Event::DownloadTarget {
        pane,
        transfer: 42,
        local: local.clone(),
    });
    app.ws.event(update(42, TransferState::Running));
    let bytes = b"\x00\xff\r\n";
    std::fs::write(&local, bytes).unwrap();
    let received = parent.join(format!("{name}.received"));
    let running = frame(&mut app, &ctx, 1.1, vec![]);
    assert!(has_text(&running, "Отменить подготовку"));
    app.ws.event(update(42, TransferState::Done));
    let mut time = 1.2;
    let wait = |app: &mut PtsrApp, time: &mut f64, text: &str| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        loop {
            *time += 0.04;
            let out = frame(app, &ctx, *time, vec![]);
            if has_text(&out, text) {
                break label(&out, text);
            }
            assert!(
                std::time::Instant::now() < deadline,
                "missing {text}: {:?}",
                inspect(&out).0
            );
            std::thread::sleep(std::time::Duration::from_millis(30));
        }
    };
    let pos = wait(&mut app, &mut time, "Перетащите в Проводник");
    let rejected = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1100., 720.))),
            time: Some(time + 0.01),
            dropped_files: vec![egui::DroppedFile {
                path: Some(local.clone()),
                ..Default::default()
            }],
            ..Default::default()
        },
        |ui| app.show(ui),
    );
    assert!(has_text(&rejected, "Перетащите в Проводник"));
    assert!(
        commands
            .try_iter()
            .all(|c| !matches!(c, Command::Upload { .. }))
    );
    assert!(!received.exists());
    assert!(std::fs::write(&local, b"oops").is_err());
    let mut press = click(pos);
    press.pop();
    frame(&mut app, &ctx, time + 0.1, press);
    assert!(!received.exists());
    frame(
        &mut app,
        &ctx,
        time + 0.2,
        vec![egui::Event::PointerMoved(pos + Vec2::new(32., 0.))],
    );
    // Headless tests must not enter OLE. The prepared source is tested
    // separately with independent streams; a modal start failure is not a copy.
    let failed = frame(&mut app, &ctx, time + 0.3, vec![]);
    assert!(has_text(&failed, "Не удалось начать перетаскивание"));
    assert!(!has_text(&failed, "Копия передана"));
    assert!(!received.exists());
    assert_eq!(std::fs::read(&local).unwrap(), bytes);
    drop(app);
    assert!(!parent.exists());
}

#[test]
fn sync_busy_blocks_the_target_but_not_its_neighbour() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let local = tempfile::tempdir().unwrap();
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    assert!(
        remote
            .local
            .open(&local.path().to_string_lossy(), Language::Ru)
    );
    remote.sync_pending = Some(42);
    let size = Vec2::new(1200., 1400.);
    let compare = |app: &mut PtsrApp, time| {
        let shot = frame_at(app, &ctx, time - 0.02, vec![], size);
        click_at_size(app, &ctx, time, label(&shot, "⇄ Сравнить"), size);
        commands
            .try_iter()
            .filter(|c| !matches!(c, Command::Resize { .. }))
            .collect::<Vec<_>>()
    };
    for (i, target) in [
        Some("/test"),
        Some("/test/"),
        Some("//./test"),
        Some("/dir/../test"),
        None,
    ]
    .into_iter()
    .enumerate()
    {
        app.ws.tab_mut(pane).unwrap().sftp.sync_target = target.map(|p| (p.into(), 1));
        assert!(compare(&mut app, 0.3 + i as f64 * 0.5).is_empty());
        assert!(!app.ws.compare_dirs(pane, local.path().to_owned()));
        assert!(commands.try_recv().is_err());
    }
    app.ws.tab_mut(pane).unwrap().sftp.sync_target = Some(("/test2".into(), 1));
    assert!(
        matches!(compare(&mut app, 3.0).as_slice(), [Command::CompareDirs { path, .. }] if path == "/test")
    );
    assert_eq!(app.ws.tab(pane).unwrap().sftp.sync_pending, Some(42));
}

// Short visible names, but enough escaped bytes and destination text to
// exercise the limit on the complete record, independently of the row cap.
fn forward_size_record(bytes: usize) -> String {
    let mut text = String::from("ptsr-forward;1\n");
    let fixed = "r00 local a%25b 1 1234 22 \n";
    let padding = bytes - text.len() - 32 * fixed.len();
    for i in 0..32 {
        let host = "x".repeat(padding / 32 + usize::from(i < padding % 32));
        text.push_str(&format!("r{i:02} local a%25b 1 1234 22 {host}\n"));
    }
    assert_eq!(text.len(), bytes);
    assert_eq!(
        ptsr_model::ForwardList::parse(&text).unwrap().render(),
        text
    );
    text
}

#[test]
fn forward_size_toggle_counts_the_canonical_lf_but_still_allows_removal() {
    use crate::forms::ForwardsEdit;
    for bytes in [8192, 8193] {
        let (mut app, _events, commands) = fixture();
        let text = forward_size_record(bytes);
        app.ws.event(Event::Forwards(text.trim_end().into()));
        app.ws.forwards_edit(ForwardsEdit::ToggleAuto("r00".into()));
        assert_eq!(app.ws.forwards.text().unwrap(), text);
        if bytes == 8192 {
            assert!(app.ws.forwards_pending);
            assert!(
                matches!(commands.try_recv(),Ok(Command::SaveForwards(s)) if s == text.replacen(" 1 "," 0 ",1))
            );
        } else {
            assert!(!app.ws.forwards_pending && commands.try_recv().is_err());
            assert!(app.ws.notice.contains("8192"));
            app.ws.forwards_edit(ForwardsEdit::Remove("r00".into()));
            assert!(
                matches!(commands.try_recv(),Ok(Command::SaveForwards(s)) if s.len()<8192 && !s.contains("r00 "))
            );
        }
    }
}

#[test]
fn forward_size_long_list_keeps_save_reachable_and_preserves_rejected_fields() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.unwrap();
    let text = forward_size_record(8192);
    app.ws.event(Event::Forwards(text.clone()));
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: "2200".into(),
        local: "4500".into(),
    }));
    frame(&mut app, &ctx, 0.1, vec![]);
    let shown = frame(&mut app, &ctx, 0.2, vec![]);
    let save = label(&shown, "Сохранить правило");
    assert!((0.0..720.0).contains(&save.y), "save at {save:?}");
    while commands.try_recv().is_ok() {}
    click_at(&mut app, &ctx, 0.3, save);
    let refused = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(has_text(&refused, "8192 байт"));
    assert!(matches!(
        &app.dialog,
        Some(Dialog::Tools(Tool::Tunnel { port, local, .. })) if port == "2200" && local == "4500"
    ));
    assert_eq!(app.ws.forwards.text().unwrap(), text);
    assert!(!app.ws.forwards_pending);
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::SaveForwards(_)))
    );
}

#[test]
fn forward_size_scroll_to_last_rule_keeps_the_form_fixed_and_deletes_only_that_rule() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.unwrap();
    let mut text = String::from("ptsr-forward;1\n");
    for i in 0..64 {
        text.push_str(&format!("r{i:02} socks proxy{i:02} 0 1080 0\n"));
    }
    app.ws.event(Event::Forwards(text.clone()));
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: String::new(),
        local: String::new(),
    }));
    frame(&mut app, &ctx, 0.1, vec![]);
    let top = frame(&mut app, &ctx, 0.2, vec![]);
    let save = label(&top, "Сохранить правило");
    let first = label(&top, "Автозапуск");
    assert!(has_text(&top, "proxy00") && !has_text(&top, "proxy63"));
    frame(
        &mut app,
        &ctx,
        0.3,
        vec![
            egui::Event::PointerMoved(first),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: Vec2::new(0., -100.),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            },
        ],
    );
    for i in 4..10 {
        frame(&mut app, &ctx, f64::from(i) / 10., vec![]);
    }
    let bottom = frame(&mut app, &ctx, 1., vec![]);
    assert!(has_text(&bottom, "proxy63") && !has_text(&bottom, "proxy00"));
    assert_eq!(label(&bottom, "Сохранить правило"), save);
    // The sidebar behind the modal also has a Delete button.
    let rows = inspect(&bottom).0;
    let last = rows
        .iter()
        .find(|(s, _)| s.starts_with("proxy63 ·"))
        .unwrap()
        .1;
    let delete = rows
        .iter()
        .find(|(s, pos)| s == "Удалить" && pos.x > last.x && (pos.y - last.y).abs() < 2.)
        .unwrap()
        .1;
    while commands.try_recv().is_ok() {}
    click_at(&mut app, &ctx, 1.1, delete);
    let expected = text.strip_suffix("r63 socks proxy63 0 1080 0\n").unwrap();
    assert!(matches!(commands.try_recv(), Ok(Command::SaveForwards(s)) if s == expected));
    assert!(commands.try_recv().is_err());
}

#[test]
fn forward_disk_conflict_clears_auto_start_and_renders_a_locked_list() {
    use crate::forms::ForwardsEdit;
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.unwrap();
    while commands.try_recv().is_ok() {}
    app.ws.event(Event::Forwards(
        "ptsr-forward;1\nrule-a socks proxy 1 1080 0\n".into(),
    ));
    app.ws.forwards_edit(ForwardsEdit::Remove("rule-a".into()));
    assert!(matches!(commands.try_recv(), Ok(Command::SaveForwards(_))));
    assert!(app.ws.forwards_pending);
    app.ws.event(Event::ForwardsUnavailable);
    assert!(!app.ws.forwards_pending && app.ws.forwards.loaded() && !app.ws.forwards.readable());
    assert!(app.ws.forwards.autostart(pane).is_empty());
    app.ws.forwards_edit(ForwardsEdit::Add(
        ptsr_model::ForwardRule::new(
            "rule-b",
            ptsr_model::ForwardKind::Socks,
            "proxy",
            false,
            1080,
            0,
            "",
        )
        .unwrap(),
    ));
    assert!(commands.try_recv().is_err());
    app.dialog = Some(Dialog::Tools(Tool::Tunnel {
        pane,
        port: String::new(),
        local: String::new(),
    }));
    frame(&mut app, &ctx, 0.1, vec![]);
    let shown = frame(&mut app, &ctx, 0.2, vec![]);
    assert!(has_text(&shown, "Изменения и автозапуск отключены"));
    assert!(!has_text(&shown, "Сохранённых правил нет"));
}

#[test]
fn forward_ack_busy_and_delay_keep_the_last_confirmed_autostart() {
    use crate::forms::ForwardsEdit;
    use ptsr_model::command_queue::{self, Delivery};
    let (tx, commands) = command_queue::channel(1);
    let (_events, rx) = std::sync::mpsc::channel();
    let mut app = PtsrApp::new(tx, rx);
    app.ws
        .event(Event::Snapshot(fixture().0.ws.snapshot.clone()));
    let saved = "ptsr-forward;1\nrule-a socks proxy 1 1080 0\n";
    app.ws.event(Event::Forwards(saved.into()));
    assert!(app.ws.send(Command::AddFolder("busy".into())));
    app.ws.forwards_edit(ForwardsEdit::Remove("rule-a".into()));
    assert_eq!(app.ws.forwards.autostart(7).len(), 1);
    assert!(app.ws.notice.contains("Служба занята"));
    assert!(matches!(
        commands.recv(),
        Delivery::Command(Command::AddFolder(_))
    ));
    for refused in [true, false] {
        app.ws
            .forwards_edit(ForwardsEdit::ToggleAuto("rule-a".into()));
        assert!(!app.ws.send(Command::AddFolder("probe".into())));
        let Delivery::Command(Command::SaveForwards(text)) = commands.recv() else {
            panic!("missing save")
        };
        assert!(text.contains("rule-a socks proxy 0 1080 0"));
        assert_eq!(app.ws.forwards.autostart(7).len(), 1);
        app.ws.forwards_edit(ForwardsEdit::Remove("rule-a".into()));
        assert!(app.ws.send(Command::AddFolder("probe".into())));
        assert!(matches!(
            commands.recv(),
            Delivery::Command(Command::AddFolder(_))
        ));
        app.ws
            .event(Event::Forwards(if refused { saved.into() } else { text }));
        assert_eq!(app.ws.forwards.autostart(7).len(), usize::from(refused));
    }
}

#[test]
fn remote_navigation_blocks_comparison_until_a_fresh_listing() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let local = tempfile::tempdir().unwrap();
    assert!(
        app.ws
            .tab_mut(pane)
            .unwrap()
            .sftp
            .local
            .open(&local.path().to_string_lossy(), Language::Ru)
    );
    let size = Vec2::new(1200., 1400.);
    let compare = |app: &mut PtsrApp, time| {
        let shot = frame_at(app, &ctx, time - 0.02, vec![], size);
        click_at_size(app, &ctx, time, label(&shot, "⇄ Сравнить"), size);
        commands
            .try_iter()
            .find(|c| !matches!(c, Command::Resize { .. }))
    };
    let navigate = |app: &mut PtsrApp| {
        app.ws.list(pane, "/new".into());
        let Some(Command::ListDir { request, .. }) = commands
            .try_iter()
            .find(|c| !matches!(c, Command::Resize { .. }))
        else {
            panic!("expected a list request")
        };
        request
    };
    let blocked = |app: &mut PtsrApp, time| {
        assert!(
            compare(app, time).is_none(),
            "button compared the previous directory"
        );
        assert!(!app.ws.compare_dirs(pane, local.path().to_owned()));
        assert!(commands.try_recv().is_err());
    };
    let first = navigate(&mut app);
    blocked(&mut app, 0.3);
    app.ws.event(Event::DirectoryError {
        pane,
        request: first,
        message: String::new(),
    });
    blocked(&mut app, 0.6);
    let expired = navigate(&mut app);
    app.ws.tab_mut(pane).unwrap().sftp.deadline = Some(std::time::Instant::now());
    app.ws.poll();
    assert!(!app.ws.tab(pane).unwrap().sftp.list_error.is_empty());
    blocked(&mut app, 0.9);
    let retry = navigate(&mut app);
    let listing = |request| Event::Directory {
        pane,
        request,
        path: "/new".into(),
        entries: vec![],
    };
    app.ws.event(listing(expired));
    assert_eq!(app.ws.tab(pane).unwrap().sftp.pending, Some(retry));
    blocked(&mut app, 1.2);
    app.ws.event(listing(retry));
    assert!(
        matches!(compare(&mut app,1.5), Some(Command::CompareDirs {path, local:dir, ..}) if path == "/new" && dir == local.path())
    );
}

fn select_address() -> egui::Event {
    egui::Event::Key {
        key: Key::A,
        physical_key: Some(Key::A),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
    }
}

#[test]
fn address_enter_requires_a_fresh_plain_press_on_both_sides() {
    use egui::Modifiers as M;
    let tmp = tempfile::tempdir().unwrap();
    for local in [false, true] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        let size = Vec2::new(1200., 1400.);
        let shot = frame_at(&mut app, &ctx, 0.2, vec![], size);
        let button = |text: &str| {
            let mut rows: Vec<_> = inspect(&shot)
                .0
                .into_iter()
                .filter_map(|(s, pos)| (s == text).then_some(pos))
                .collect();
            rows.sort_by(|a, b| a.y.total_cmp(&b.y));
            rows[usize::from(local)]
        };
        let field = button("↑").lerp(button("↻"), 0.5);
        let target = if local {
            tmp.path().to_string_lossy().into_owned()
        } else {
            "/target".into()
        };
        click_at_size(&mut app, &ctx, 0.3, field, size);
        frame_at(
            &mut app,
            &ctx,
            0.4,
            vec![select_address(), egui::Event::Text(target.clone())],
            size,
        );
        let enter = |modifiers, pressed| {
            vec![egui::Event::Key {
                key: Key::Enter,
                physical_key: Some(Key::Enter),
                modifiers,
                pressed,
                repeat: false,
            }]
        };
        let mut time = 0.5;
        for mods in [M::SHIFT, M::ALT, M::CTRL | M::COMMAND] {
            for keys in [enter(mods, true), enter(M::NONE, true)] {
                frame_at(&mut app, &ctx, time, keys, size);
                let remote = &app.ws.tab(pane).unwrap().sftp;
                if local {
                    assert_eq!(remote.local.address, target);
                    assert!(remote.local.folder.is_none(), "{mods:?}");
                } else {
                    assert_eq!(remote.address, target);
                    assert!(remote.pending.is_none(), "{mods:?}");
                }
                assert!(
                    commands
                        .try_iter()
                        .all(|c| matches!(c, Command::Resize { .. }))
                );
                // A single-line edit can surrender focus even on a rejected Enter.
                click_at_size(&mut app, &ctx, time + 0.1, field, size);
                time += 0.3;
            }
            frame_at(&mut app, &ctx, time, enter(M::NONE, false), size);
            time += 0.1;
        }
        frame_at(&mut app, &ctx, time, plain_key(Key::Enter), size);
        if local {
            assert_eq!(
                app.ws.tab(pane).unwrap().sftp.local.folder.as_deref(),
                Some(tmp.path())
            );
        } else {
            assert!(
                matches!(commands.try_recv(), Ok(Command::ListDir {pane: id, path, ..}) if id == pane && path == target)
            );
        }
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn editing_remote_address_blocks_drops_and_retires_late_listings() {
    for pending in [false, true] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("payload.txt");
        std::fs::write(&file, b"sample").unwrap();
        let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
        assert!(
            remote
                .local
                .open(&dir.path().to_string_lossy(), Language::Ru)
        );
        remote.selection = Some((remote.path.clone(), None));
        remote.compare = Some(crate::state::CompareView {
            request: 42,
            path: remote.path.clone(),
            ..Default::default()
        });
        remote.sync_pending = Some(99);
        // The fixture stops consuming commands at the automatic ListDir.
        assert!(
            commands
                .try_iter()
                .all(|c| matches!(c, Command::Resize { .. }))
        );
        let late = if pending {
            app.ws.list(pane, "/late".into());
            let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
                panic!()
            };
            Some(request)
        } else {
            None
        };
        let size = Vec2::new(1200., 1400.);
        let shot = frame_at(&mut app, &ctx, 0.2, vec![], size);
        let field = label(&shot, "↑").lerp(label(&shot, "↻"), 0.5);
        click_at_size(&mut app, &ctx, 0.3, field, size);
        let _ = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                time: Some(0.4),
                events: vec![select_address(), egui::Event::Text("/new".into())],
                dropped_files: vec![egui::DroppedFile {
                    path: Some(file),
                    ..Default::default()
                }],
                ..Default::default()
            },
            |ui| app.show(ui),
        );
        let remote = &app.ws.tab(pane).unwrap().sftp;
        assert_eq!(remote.address, "/new");
        assert!(
            commands
                .try_iter()
                .all(|c| matches!(c, Command::Resize { .. }))
        );
        assert!(!remote.listing_ready() && remote.pending.is_none() && remote.deadline.is_none());
        assert!(remote.selection.is_none() && remote.compare.is_none());
        assert_eq!(remote.sync_pending, Some(99));
        assert_eq!(remote.local.folder.as_deref(), Some(dir.path()));
        let listing = |request, path: &str| Event::Directory {
            pane,
            request,
            path: path.into(),
            entries: vec![],
        };
        if let Some(old) = late {
            app.ws.event(listing(old, "/late"));
            assert_eq!(app.ws.tab(pane).unwrap().sftp.address, "/new");
        }
        frame_at(&mut app, &ctx, 0.5, plain_key(Key::Enter), size);
        let Command::ListDir { request, path, .. } = commands.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(path, "/new");
        assert!(commands.try_recv().is_err());
        app.ws.event(listing(request, &path));
        let remote = &app.ws.tab(pane).unwrap().sftp;
        assert!(remote.listing_ready() && remote.path == path);
    }
}

#[test]
fn empty_remote_draft_survives_switching_panes() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let size = Vec2::new(1200., 1400.);
    let shot = frame_at(&mut app, &ctx, 0.2, vec![], size);
    let field = label(&shot, "↑").lerp(label(&shot, "↻"), 0.5);
    click_at_size(&mut app, &ctx, 0.3, field, size);
    let mut keys = vec![select_address()];
    keys.extend(plain_key(Key::Backspace));
    frame_at(&mut app, &ctx, 0.4, keys, size);
    assert!(app.ws.tab(pane).unwrap().sftp.address.is_empty());
    app.ws.set_active(None);
    app.sync_files();
    app.ws.focus(pane);
    app.sync_files();
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::ListDir { .. }))
    );
    assert!(app.ws.tab(pane).unwrap().sftp.address.is_empty());
    let mut keys = vec![egui::Event::Text("/fresh".into())];
    keys.extend(plain_key(Key::Enter));
    frame_at(&mut app, &ctx, 0.5, keys, size);
    assert!(matches!(commands.try_recv(), Ok(Command::ListDir {path, ..}) if path == "/fresh"));
}

#[test]
fn editing_local_address_retires_targets_before_enter() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let root = tempfile::tempdir().unwrap();
    let child = root.path().join("child");
    std::fs::create_dir(&child).unwrap();
    std::fs::write(root.path().join("old.txt"), b"old").unwrap();
    std::fs::write(child.join("new.txt"), b"new").unwrap();
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    assert!(
        remote
            .local
            .open(&root.path().to_string_lossy(), Language::Ru)
    );
    assert!(remote.local.select("old.txt"));
    remote.local.truncated = true;
    remote.local.skipped = 1;
    remote.compare = Some(crate::state::CompareView {
        request: 42,
        path: remote.path.clone(),
        local: remote.local.address.clone(),
        ..Default::default()
    });
    let size = Vec2::new(1200., 1400.);
    let shot = frame_at(&mut app, &ctx, 0.2, vec![], size);
    let bottom = |label: &str| {
        inspect(&shot)
            .0
            .into_iter()
            .filter(|(s, _)| s == label)
            .map(|(_, pos)| pos)
            .max_by(|a, b| a.y.total_cmp(&b.y))
            .unwrap()
    };
    let field = bottom("↑").lerp(bottom("↻"), 0.5);
    click_at_size(&mut app, &ctx, 0.3, field, size);
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    assert!(remote.local.selected_file().is_some() && remote.sync_offer(42).is_some());
    remote.sync_pending = Some(99);
    let address = child.to_string_lossy().into_owned();
    let edited = frame_at(
        &mut app,
        &ctx,
        0.4,
        vec![select_address(), egui::Event::Text(address.clone())],
        size,
    );
    let remote = &app.ws.tab(pane).unwrap().sftp;
    let local = &remote.local;
    assert_eq!(local.address, address);
    assert!(local.folder.is_none() && local.entries.is_empty() && local.selected.is_none());
    assert!(local.error.is_empty() && !local.truncated && local.skipped == 0);
    assert!(local.selected_file().is_none() && local.save_target("other.txt").is_none());
    assert!(remote.compare.is_none());
    assert_eq!(remote.sync_pending, Some(99));
    assert!(has_text(&edited, "Синхронизация…"));
    frame_at(&mut app, &ctx, 0.5, plain_key(Key::Enter), size);
    let local = &app.ws.tab(pane).unwrap().sftp.local;
    assert_eq!(local.folder.as_ref(), Some(&child));
    assert_eq!(local.entries.len(), 1);
    assert_eq!(local.entries[0].name, "new.txt");
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { .. }))
    );
}

#[test]
fn local_navigation_invalidates_offers_and_ignores_late_comparisons() {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let sandbox = tempfile::tempdir().unwrap();
    let root = sandbox.path().to_path_buf();
    let child = root.join("child");
    std::fs::create_dir(&child).unwrap();
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    assert!(remote.local.open(&root.to_string_lossy(), Language::Ru));
    let size = Vec2::new(1200., 1400.);
    let press = |app: &mut PtsrApp, time: f64, name: &str| {
        let shot = frame_at(app, &ctx, time - 0.02, vec![], size);
        // Both toolbars use the same arrows. Choose the local one below.
        let pos = inspect(&shot)
            .0
            .into_iter()
            .filter(|(s, _)| s == name)
            .map(|(_, pos)| pos)
            .max_by(|a, b| a.y.total_cmp(&b.y))
            .expect("local control");
        click_at_size(app, &ctx, time, pos, size);
    };
    let compare = |app: &mut PtsrApp| {
        let local = app.ws.tab(pane).unwrap().sftp.local.folder.clone().unwrap();
        assert!(app.ws.compare_dirs(pane, local));
        let command = commands
            .try_iter()
            .find(|c| !matches!(c, Command::Resize { .. }));
        let Some(Command::CompareDirs {
            request,
            local,
            path,
            ..
        }) = command
        else {
            panic!("expected comparison");
        };
        let reply = Event::Compared {
            pane,
            request,
            path,
            local: local.to_string_lossy().into_owned(),
            lines: vec![Line {
                name: "sample".into(),
                verdict: Verdict::OnlyLocal,
                local_size: Some(1),
                remote_size: None,
                remote_file: false,
                remote_dir: false,
            }],
            skipped: 0,
        };
        (request, reply)
    };
    let (old, result) = compare(&mut app);
    app.ws.event(result);
    press(&mut app, 0.3, "child");
    let remote = &app.ws.tab(pane).unwrap().sftp;
    assert_eq!(remote.local.selected.as_deref(), Some("child"));
    assert!(remote.compare.is_some());
    press(&mut app, 0.4, "child");
    assert_eq!(
        app.ws.tab(pane).unwrap().sftp.local.folder.as_ref(),
        Some(&child)
    );
    assert!(!app.ws.sync_local(pane, old, vec!["sample".into()]));
    for (time, action, invalid) in [(1., "↑", false), (2., "↻", false), (3., "↻", true)] {
        let (request, late) = compare(&mut app);
        if invalid {
            let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
            remote.local.address = "relative".into();
            remote.sync_pending = Some(99);
        }
        press(&mut app, time, action);
        app.ws.event(late);
        let remote = &app.ws.tab(pane).unwrap().sftp;
        assert!(remote.compare_pending.is_none() && remote.compare.is_none());
        assert_eq!(remote.local.folder.as_ref(), (!invalid).then_some(&root));
        assert!(!app.ws.sync_local(pane, request, vec!["sample".into()]));
    }
    assert_eq!(app.ws.tab(pane).unwrap().sftp.sync_pending, Some(99));
    let shot = frame_at(&mut app, &ctx, 3.1, vec![], size);
    assert!(has_text(&shot, "Синхронизация…"));
    assert!(!has_text(&shot, "Отправить локальные"));
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    remote.sync_pending = None;
    assert!(remote.local.open(&root.to_string_lossy(), Language::Ru));
    let (fresh, result) = compare(&mut app);
    app.ws.event(result);
    press(&mut app, 4., "⇧ Отправить локальные…");
    let Some(Dialog::Sync {
        comparison,
        local,
        rows,
        ..
    }) = &app.dialog
    else {
        panic!("expected a fresh offer")
    };
    assert_eq!(*comparison, fresh);
    assert_eq!(local, &root);
    assert_eq!(rows, &[(String::from("sample"), true)]);
    assert!(
        !commands
            .try_iter()
            .any(|c| matches!(c, Command::SyncLocal { .. }))
    );
}

#[test]
fn sync_banner_follows_the_confirmed_target_not_the_current_listing() {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    let target = format!("/root/{}/\n\u{202e}отчёт", "я".repeat(300));
    remote.path = target.clone();
    remote.compare = Some(crate::state::CompareView {
        request: 42,
        path: target.clone(),
        local: "drafts".into(),
        lines: ["first", "second"]
            .map(|name| Line {
                name: name.into(),
                verdict: Verdict::OnlyLocal,
                local_size: Some(1),
                remote_size: None,
                remote_file: false,
                remote_dir: false,
            })
            .into(),
        ..Default::default()
    });
    assert!(app.ws.sync_local(
        pane,
        42,
        vec!["first".into(), "first".into(), "second".into()]
    ));
    app.ws.list(pane, "/other".into());
    let mut sent = commands
        .try_iter()
        .filter(|cmd| !matches!(cmd, Command::Resize { .. }));
    assert!(
        matches!(sent.next(), Some(Command::SyncLocal {path,names,..}) if path == target && names.len()==2)
    );
    let Some(Command::ListDir { request, .. }) = sent.next() else {
        panic!("missing navigation")
    };
    app.ws.event(Event::Directory {
        pane,
        request,
        path: "/other".into(),
        entries: vec![],
    });
    let size = Vec2::new(1200., 1400.);
    for (time, lang, prefix) in [(0.4, Language::Ru, "Синхр."), (2.0, Language::En, "Sync")] {
        app.ws.snapshot.settings.language = lang;
        let shot = frame_at(&mut app, &ctx, time, vec![], size);
        let banner = format!("{prefix} 2 → …яяяя/��отчёт");
        assert!(has_text(&shot, &banner));
        let pos = label(&shot, &banner);
        frame_at(
            &mut app,
            &ctx,
            time + 0.1,
            vec![egui::Event::PointerMoved(pos)],
            size,
        );
        frame_at(&mut app, &ctx, time + 0.9, vec![], size);
        let tip = frame_at(&mut app, &ctx, time + 1.1, vec![], size);
        assert!(has_text(&tip, &format!("…{}/��отчёт", "я".repeat(248))));
    }
    let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
    assert_eq!(remote.path, "/other");
    assert_eq!(remote.sync_target.take(), Some((target, 2)));
    assert!(has_text(
        &frame_at(&mut app, &ctx, 3.4, vec![], size),
        "Synchronising…"
    ));
    assert!(!sent.any(|cmd| matches!(cmd, Command::SyncLocal { .. })));
}

#[test]
fn sync_dialog_rechecks_the_exact_offer_before_sending() {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let view = crate::state::CompareView {
        request: 42,
        path: "/test".into(),
        local: "drafts".into(),
        lines: ["first", "second"]
            .map(|name| Line {
                name: name.into(),
                verdict: Verdict::OnlyLocal,
                local_size: Some(1),
                remote_size: None,
                remote_file: false,
                remote_dir: false,
            })
            .into(),
        ..Default::default()
    };
    app.dialog = Some(Dialog::Sync {
        pane,
        comparison: view.request,
        path: view.path.clone(),
        local: view.local.clone().into(),
        rows: vec![("first".into(), true), ("second".into(), true)],
    });
    frame(&mut app, &ctx, 0.1, vec![]);
    let mut time = 0.4;
    for case in [
        "list", "error", "compare", "sync", "missing", "id", "path", "pane", "local",
    ] {
        let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
        remote.pending = (case == "list").then_some(43);
        remote.list_error = if case == "error" {
            "retry".into()
        } else {
            String::new()
        };
        remote.compare_pending = (case == "compare").then_some(44);
        remote.sync_pending = (case == "sync").then_some(45);
        remote.path = if case == "pane" {
            "/elsewhere".into()
        } else {
            view.path.clone()
        };
        let mut current = view.clone();
        match case {
            "id" => current.request += 1,
            "path" => current.path = "/other".into(),
            "local" => current.local = "other".into(),
            _ => {}
        }
        remote.compare = (case != "missing").then_some(current);
        app.ws.notice.clear();
        let shot = click_text(&mut app, &ctx, time, "Отправить 2");
        assert!(has_text(&shot, "Сравнение устарело"), "{case}");
        assert!(app.ws.notice.is_empty(), "controller was called: {case}");
        assert!(matches!(app.dialog, Some(Dialog::Sync { .. })));
        assert!(
            !commands
                .try_iter()
                .any(|c| matches!(c, Command::SyncLocal { .. }))
        );
        time += 0.3;
    }
    app.ws.snapshot.settings.language = Language::En;
    let shot = click_text(&mut app, &ctx, time, "first");
    assert!(has_text(&shot, "Comparison is stale"));
    app.ws.tab_mut(pane).unwrap().sftp.compare = Some(view);
    click_text(&mut app, &ctx, time + 0.4, "Send 1");
    assert!(app.dialog.is_none());
    let mut sent = commands
        .try_iter()
        .filter(|c| matches!(c, Command::SyncLocal { .. }));
    assert!(
        matches!(sent.next(), Some(Command::SyncLocal { pane: id, path, local, names, .. })
        if id == pane && path == "/test" && local == std::path::Path::new("drafts") && names == ["second"])
    );
    assert!(sent.next().is_none());
}

#[test]
fn comparison_selection_refreshes_each_completed_target_once() {
    use ptsr_model::{TransferKind, TransferState};
    let (mut app, _ctx, _events, _commands, pane) = comparison_fixture();
    let root = tempfile::tempdir().unwrap();
    assert!(
        app.ws
            .tab_mut(pane)
            .unwrap()
            .sftp
            .local
            .open(root.path().to_str().unwrap(), Language::En)
    );
    let update = |transfer: u64, state| Event::TransferUpdate {
        pane,
        transfer,
        state,
        kind: TransferKind::Download,
        name: transfer.to_string(),
    };
    for id in 1..=2 {
        app.ws.event(update(id, TransferState::Queued));
        app.ws.event(Event::DownloadTarget {
            pane,
            transfer: id,
            local: root.path().join(id.to_string()),
        });
    }
    let count = |app: &PtsrApp| app.ws.tab(pane).unwrap().sftp.local.entries.len();
    for id in 1..=2 {
        app.ws.event(update(id, TransferState::Running));
        std::fs::write(root.path().join(id.to_string()), b"bytes").unwrap();
        if id == 2 {
            app.ws.event(update(1, TransferState::Done));
        }
        assert_eq!(count(&app), id as usize - 1);
        app.ws.event(update(id, TransferState::Done));
        assert_eq!(count(&app), id as usize);
    }
}

#[test]
fn comparison_download_refresh_tracks_transfer_not_basename() {
    use ptsr_model::{TransferKind, TransferState};
    let (mut app, _ctx, _events, _commands, pane) = comparison_fixture();
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let local = &mut app.ws.tab_mut(pane).unwrap().sftp.local;
    assert!(local.open(a.path().to_str().unwrap(), Language::En));
    let update = |transfer, state| Event::TransferUpdate {
        pane,
        transfer,
        state,
        kind: TransferKind::Download,
        name: "same".into(),
    };
    for (id, folder) in [(7, &a), (8, &b)] {
        app.ws.event(update(id, TransferState::Queued));
        app.ws.event(Event::DownloadTarget {
            pane,
            transfer: id,
            local: folder.path().join("same"),
        });
    }
    let count = |app: &PtsrApp| app.ws.tab(pane).unwrap().sftp.local.entries.len();
    std::fs::write(a.path().join("same"), b"a").unwrap();
    std::fs::write(b.path().join("same"), b"b").unwrap();
    app.ws.event(update(8, TransferState::Done));
    assert_eq!(count(&app), 0);
    app.ws.event(update(7, TransferState::Done));
    assert_eq!(count(&app), 1);
    std::fs::write(a.path().join("another"), b"new").unwrap();
    app.ws.event(update(7, TransferState::Done));
    assert_eq!(count(&app), 1);
}

#[test]
fn comparison_bytes_ru() {
    comparison_bytes(Language::Ru);
}
#[test]
fn comparison_bytes_en() {
    comparison_bytes(Language::En);
}
fn comparison_bytes(lang: Language) {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    app.ws.snapshot.settings.language = lang;
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let install = |app: &mut PtsrApp, request, folder: &std::path::Path| {
        let local = folder.to_str().unwrap();
        let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
        assert!(tree.local.open(local, lang));
        tree.compare_pending = Some(request);
        app.ws.event(Event::Compared {
            pane,
            request,
            path: "/test".into(),
            local: local.into(),
            skipped: 1,
            lines: [
                ("alias", Verdict::CaseAlias),
                ("dir", Verdict::Same),
                ("empty", Verdict::MetaDiffers),
                ("unknown", Verdict::Same),
                ("../bad", Verdict::Same),
            ]
            .into_iter()
            .map(|(name, verdict)| Line {
                name: name.into(),
                verdict,
                local_size: Some(0),
                remote_size: (name != "unknown").then_some(0),
                remote_file: name != "dir",
                remote_dir: name == "dir",
            })
            .collect(),
        });
    };
    let size = Vec2::new(1200., 1600.);
    let action = lang.text("Сверить байты", "Check bytes");
    let mut time = 0.1;
    let mut view = |app: &mut PtsrApp, press: bool| {
        time += 1.;
        for i in 0..3 {
            frame_at(app, &ctx, time - 0.4 + i as f64 * 0.1, vec![], size);
        }
        let out = frame_at(app, &ctx, time - 0.1, vec![], size);
        if press {
            click_at_size(
                app,
                &ctx,
                time,
                visible_label(&out, action, size).unwrap(),
                size,
            );
        }
        out
    };
    install(&mut app, 41, a.path());
    let first = view(&mut app, false);
    let row = visible_label(&first, "META  empty", size).unwrap();
    let buttons: Vec<_> = inspect(&first)
        .0
        .into_iter()
        .filter(|(s, _)| s == action)
        .collect();
    assert_eq!(buttons.len(), 1, "one eligible file pair");
    assert!((buttons[0].1.y - row.y).abs() < 3.);
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { .. } | Command::SaveLayout(_)))
    );
    let check = |app: &mut PtsrApp, folder: &std::path::Path, out: FullOutput| {
        assert!(visible_label(&out, lang.text("Сверяем…", "Checking…"), size).is_some());
        let mut queued = commands
            .try_iter()
            .filter(|c| !matches!(c, Command::Resize { .. } | Command::SaveLayout(_)));
        let Some(Command::CheckPair {
            pane: p,
            request,
            pair,
        }) = queued.next()
        else {
            panic!("expected one pair check")
        };
        assert_eq!(
            (
                p,
                pair.path.as_str(),
                pair.name.as_str(),
                pair.local.as_path(),
                pair.length
            ),
            (pane, "/test", "empty", folder, 0)
        );
        assert!(queued.next().is_none());
        assert_eq!(
            app.ws
                .tab(pane)
                .unwrap()
                .sftp
                .compare
                .as_ref()
                .unwrap()
                .conflicts(),
            2
        );
        request
    };
    view(&mut app, true);
    let out = view(&mut app, false);
    let old = check(&mut app, a.path(), out);
    install(&mut app, 42, b.path());
    app.ws.check_pair(pane, 41, "empty".into());
    view(&mut app, true);
    app.ws.event(Event::PairChecked {
        pane,
        request: old,
        equal: Some(true),
    });
    let out = view(&mut app, false);
    let current = check(&mut app, b.path(), out);
    assert_ne!(old, current);
    app.ws.event(Event::PairChecked {
        pane,
        request: current,
        equal: Some(false),
    });
    assert!(has_text(
        &view(&mut app, false),
        lang.text("Байты различаются", "Bytes differ")
    ));
    view(&mut app, true);
    app.ws.event(Event::PairChecked {
        pane,
        request: current,
        equal: Some(true),
    });
    let out = view(&mut app, false);
    let retry = check(&mut app, b.path(), out);
    assert_ne!(current, retry);
    app.ws.event(Event::PairChecked {
        pane,
        request: retry,
        equal: None,
    });
    assert!(has_text(
        &view(&mut app, false),
        lang.text("Не проверено", "Not verified")
    ));
    use ptsr_model::command_queue::{self, Delivery};
    let (tx, queue) = command_queue::channel(1);
    let (_events, rx) = channel();
    let mut bounded = PtsrApp::new(tx, rx);
    bounded.ws.event(Event::Snapshot(app.ws.snapshot.clone()));
    bounded.ws.tabs = std::mem::take(&mut app.ws.tabs);
    bounded.ws.groups = std::mem::take(&mut app.ws.groups);
    bounded.ws.active = Some(pane);
    bounded.files = true;
    assert!(bounded.ws.send(Command::AddFolder("filler".into())));
    view(&mut bounded, true);
    assert!(
        bounded
            .ws
            .notice
            .contains(lang.text("Служба занята", "Backend busy"))
    );
    assert!(matches!(queue.recv(),Delivery::Command(Command::AddFolder(f)) if f=="filler"));
    assert!(has_text(
        &view(&mut bounded, false),
        lang.text("Не проверено", "Not verified")
    ));
    if !bounded.ws.send(Command::AddFolder("probe".into())) {
        assert!(matches!(
            queue.recv(),
            Delivery::Command(Command::Resize { .. } | Command::SaveLayout(_))
        ));
        assert!(bounded.ws.send(Command::AddFolder("probe".into())));
    }
    assert!(matches!(queue.recv(),Delivery::Command(Command::AddFolder(f)) if f=="probe"));
    view(&mut bounded, true);
    assert!(!bounded.ws.send(Command::AddFolder("full".into())));
    assert!(
        matches!(queue.recv(),Delivery::Command(Command::CheckPair{pair,..}) if pair.local==b.path() && pair.name=="empty")
    );
}

#[test]
fn comparison_selection_ru() {
    comparison_selection(Language::Ru);
}
#[test]
fn comparison_selection_en() {
    comparison_selection(Language::En);
}
fn comparison_selection(lang: Language) {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    app.ws.snapshot.settings.language = lang;
    let a = tempfile::tempdir().unwrap();
    let install = |app: &mut PtsrApp, request| {
        let local = a.path().to_str().unwrap();
        let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
        assert!(tree.local.open(local, lang));
        tree.compare_pending = Some(request);
        app.ws.event(Event::Compared {
            pane,
            request,
            path: "/test".into(),
            local: local.into(),
            skipped: 1,
            lines: [
                ("alias", Verdict::CaseAlias),
                ("clash", Verdict::KindDiffers),
                ("a-dir", Verdict::OnlyRemote),
                ("../escape", Verdict::OnlyRemote),
                ("one.bin", Verdict::OnlyRemote),
                ("two.bin", Verdict::OnlyRemote),
                ("skip.bin", Verdict::OnlyRemote),
            ]
            .into_iter()
            .map(|(name, verdict)| Line {
                name: name.into(),
                verdict,
                local_size: None,
                remote_size: None,
                remote_file: name != "a-dir",
                remote_dir: name == "a-dir",
            })
            .collect(),
        });
    };
    let size = Vec2::new(1200., 1600.);
    let mut time = 0.1;
    let mut view = |app: &mut PtsrApp, button: &str| {
        time += 1.;
        for i in 0..3 {
            frame_at(app, &ctx, time - 0.4 + i as f64 * 0.1, vec![], size);
        }
        let out = frame_at(app, &ctx, time - 0.1, vec![], size);
        if !button.is_empty() {
            let pos =
                visible_label(&out, button, size).unwrap_or_else(|| panic!("missing {button}"));
            click_at_size(app, &ctx, time, pos, size);
        }
        out
    };
    let quiet = || {
        assert!(
            commands
                .try_iter()
                .all(|c| matches!(c, Command::Resize { .. } | Command::SaveLayout(_)))
        )
    };
    let offer = lang.text("Выбрать файлы…", "Select files…");
    let confirm = lang.text("Скачать выбранные", "Download selected");
    let cancel = lang.text("Отмена", "Cancel");
    install(&mut app, 41);
    view(&mut app, offer);
    let empty = view(&mut app, confirm);
    for name in ["alias", "clash", "../escape", "a-dir"] {
        assert!(visible_label(&empty, name, size).is_none());
    }
    assert!(app.dialog.is_some());
    quiet();
    view(&mut app, "one.bin");
    view(&mut app, "two.bin");
    let selected = view(&mut app, cancel);
    assert!(has_text(&selected, lang.text("Выбрано: 2", "Selected: 2")));
    assert!(app.dialog.is_none());
    quiet();
    view(&mut app, offer);
    view(&mut app, "two.bin");
    install(&mut app, 42);
    let stale = view(&mut app, confirm);
    assert!(has_text(
        &stale,
        lang.text("Сравнение устарело", "Comparison is stale")
    ));
    quiet();
    view(&mut app, cancel);
    view(&mut app, offer);
    view(&mut app, "one.bin");
    view(&mut app, "two.bin");
    let taken = a.path().join("two.bin");
    std::fs::write(&taken, b"keep").unwrap();
    view(&mut app, confirm);
    quiet();
    assert!(app.dialog.is_some());
    assert_eq!(std::fs::read(&taken).unwrap(), b"keep");
    std::fs::remove_file(taken).unwrap();
    app.ws.tab_mut(pane).unwrap().sftp.pending = Some(81);
    view(&mut app, confirm);
    quiet();
    let other = tempfile::tempdir().unwrap();
    let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
    tree.pending = None;
    tree.local.folder = Some(other.path().to_owned());
    view(&mut app, confirm);
    quiet();
    app.ws.tab_mut(pane).unwrap().sftp.local.folder = Some(a.path().to_owned());
    app.ws.active = None;
    assert!(!app.ws.download_selection(pane, 42, vec!["one.bin".into()]));
    quiet();
    app.ws.active = Some(pane);
    use ptsr_model::command_queue::{self, Delivery};
    let (tx, queue) = command_queue::channel(1);
    let (_events, rx) = channel();
    let mut bounded = PtsrApp::new(tx, rx);
    bounded.ws.event(Event::Snapshot(app.ws.snapshot.clone()));
    bounded.ws.tabs = std::mem::take(&mut app.ws.tabs);
    bounded.ws.groups = std::mem::take(&mut app.ws.groups);
    bounded.ws.active = Some(pane);
    bounded.files = true;
    bounded.dialog = app.dialog.take();
    assert!(bounded.ws.send(Command::AddFolder("filler".into())));
    view(&mut bounded, confirm);
    assert!(bounded.dialog.is_some());
    assert!(
        bounded
            .ws
            .notice
            .contains(lang.text("Служба занята", "Backend busy"))
    );
    assert!(matches!(
        queue.recv(),
        Delivery::Command(Command::AddFolder(_))
    ));
    let probe = |app: &mut PtsrApp| {
        if !app.ws.send(Command::AddFolder("probe".into())) {
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::Resize { .. } | Command::SaveLayout(_))
            ));
            assert!(app.ws.send(Command::AddFolder("probe".into())));
        }
        assert!(matches!(
            queue.recv(),
            Delivery::Command(Command::AddFolder(_))
        ));
    };
    let mut last = None;
    for refusal in [Some("full".to_string()), None] {
        let check = view(&mut bounded, "");
        probe(&mut bounded);
        assert!(has_text(&check, lang.text("Выбрано: 2", "Selected: 2")));
        view(&mut bounded, confirm);
        assert!(bounded.dialog.is_none());
        assert!(!bounded.ws.send(Command::AddFolder("full".into())));
        let Delivery::Command(Command::DownloadSelection {
            pane: p,
            request,
            dir,
            folder,
            names,
        }) = queue.recv()
        else {
            panic!("expected one selection")
        };
        assert_eq!(
            (p, dir.as_str(), folder.as_path()),
            (pane, "/test", a.path())
        );
        assert_eq!(names, ["one.bin", "two.bin"]);
        if let Some(old) = last {
            assert_ne!(request, old);
            bounded.ws.event(Event::SelectionAdmission {
                pane,
                request: old,
                refusal: Some("late".into()),
            });
        }
        assert!(!has_text(&view(&mut bounded, ""), offer));
        probe(&mut bounded);
        let rejected = refusal.is_some();
        bounded.ws.event(Event::SelectionAdmission {
            pane,
            request,
            refusal,
        });
        if rejected {
            last = Some(request);
            view(&mut bounded, offer);
        } else {
            assert!(!has_text(&view(&mut bounded, ""), offer));
            probe(&mut bounded);
        }
    }
}

#[test]
fn comparison_download_ru() {
    comparison_download(Language::Ru);
}

#[test]
fn comparison_download_en() {
    comparison_download(Language::En);
}

fn comparison_download(lang: Language) {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    app.ws.snapshot.settings.language = lang;
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let install = |app: &mut PtsrApp, request, folder: &std::path::Path| {
        let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
        let local = folder.to_str().unwrap();
        assert!(tree.local.open(local, lang));
        tree.compare_pending = Some(request);
        app.ws.event(Event::Compared {
            pane,
            request,
            path: "/test".into(),
            local: local.into(),
            skipped: 1,
            lines: [
                ("alias", Verdict::CaseAlias),
                ("clash", Verdict::KindDiffers),
                ("a-dir", Verdict::OnlyRemote),
                ("one.bin", Verdict::OnlyRemote),
            ]
            .into_iter()
            .map(|(name, verdict)| Line {
                name: name.into(),
                verdict,
                local_size: None,
                remote_size: None,
                remote_file: name != "a-dir",
                remote_dir: name == "a-dir",
            })
            .collect(),
        });
    };
    let size = Vec2::new(1200., 1600.);
    let offer = lang.text("Скачать…", "Download…");
    let confirm = lang.text("Скачать", "Download");
    let cancel = lang.text("Отмена", "Cancel");
    let mut time = 0.1;
    let mut view = |app: &mut PtsrApp, action: Option<&str>| {
        time += 1.;
        for i in 0..3 {
            frame_at(app, &ctx, time - 0.4 + i as f64 * 0.1, vec![], size);
        }
        let out = frame_at(app, &ctx, time - 0.1, vec![], size);
        if let Some(label) = action {
            let pos = visible_label(&out, label, size).unwrap_or_else(|| panic!("missing {label}"));
            click_at_size(app, &ctx, time, pos, size);
        }
        out
    };
    let quiet = || {
        assert!(
            commands
                .try_iter()
                .all(|c| matches!(c, Command::Resize { .. }))
        )
    };
    install(&mut app, 41, a.path());
    let first = view(&mut app, None);
    let row = visible_label(&first, "REMOTE  one.bin", size).unwrap();
    let buttons: Vec<_> = inspect(&first)
        .0
        .into_iter()
        .filter(|(s, _)| s == offer)
        .collect();
    assert_eq!(buttons.len(), 1, "one eligible remote file");
    assert!((buttons[0].1.y - row.y).abs() < 3.);
    view(&mut app, Some(offer));
    let modal = view(&mut app, Some(cancel));
    assert!(has_text(&modal, "/test/one.bin"));
    assert!(has_text(&modal, a.path().join("one.bin").to_str().unwrap()));
    assert!(app.dialog.is_none());
    quiet();
    view(&mut app, Some(offer));
    install(&mut app, 42, b.path());
    let stale = view(&mut app, Some(confirm));
    assert!(has_text(
        &stale,
        lang.text("Сравнение устарело", "Comparison is stale")
    ));
    quiet();
    view(&mut app, Some(cancel));
    view(&mut app, Some(offer));
    let target = b.path().join("one.bin");
    std::fs::write(&target, b"keep").unwrap();
    view(&mut app, Some(confirm));
    quiet();
    assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    assert!(!a.path().join("one.bin").exists());
    view(&mut app, Some(cancel));
    install(&mut app, 43, a.path());
    view(&mut app, Some(offer));
    // Same paths and name, but no longer the snapshot being confirmed.
    install(&mut app, 44, a.path());
    view(&mut app, Some(confirm));
    quiet();
    view(&mut app, Some(cancel));
    view(&mut app, Some(offer));
    quiet();
    use ptsr_model::command_queue::{self, Delivery};
    let (tx, queue) = command_queue::channel(1);
    let (_events, rx) = channel();
    let mut bounded = PtsrApp::new(tx, rx);
    bounded.ws.event(Event::Snapshot(app.ws.snapshot.clone()));
    bounded.ws.tabs = std::mem::take(&mut app.ws.tabs);
    bounded.ws.groups = std::mem::take(&mut app.ws.groups);
    bounded.ws.active = Some(pane);
    bounded.files = true;
    bounded.dialog = app.dialog.take();
    assert!(bounded.ws.send(Command::AddFolder("filler".into())));
    view(&mut bounded, Some(confirm));
    assert!(
        bounded
            .ws
            .notice
            .contains(lang.text("Служба занята", "Backend busy"))
    );
    assert!(bounded.dialog.is_some());
    assert!(matches!(queue.recv(), Delivery::Command(Command::AddFolder(f)) if f=="filler"));
    view(&mut bounded, None);
    if !bounded.ws.send(Command::AddFolder("probe".into())) {
        let pending = queue.recv();
        assert!(
            matches!(
                pending,
                Delivery::Command(Command::Resize { .. } | Command::SaveLayout(_))
            ),
            "unexpected retry {pending:?}"
        );
        assert!(bounded.ws.send(Command::AddFolder("probe".into())));
    }
    assert!(matches!(queue.recv(), Delivery::Command(Command::AddFolder(f)) if f=="probe"));
    assert!(!a.path().join("one.bin").exists());
    view(&mut bounded, Some(confirm));
    assert!(bounded.dialog.is_none());
    assert!(!bounded.ws.send(Command::AddFolder("full".into())));
    let Delivery::Command(Command::Download {
        pane: p,
        dir,
        name,
        local,
    }) = queue.recv()
    else {
        panic!("expected a single download");
    };
    assert_eq!((p, dir.as_str(), name.as_str()), (pane, "/test", "one.bin"));
    assert_eq!(local, a.path().join("one.bin"));
}

#[test]
fn sftp_incomplete_comparison_never_claims_no_conflicts() {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, _commands, pane) = comparison_fixture();
    for (n, (verdict, skipped, incomplete)) in [
        (Verdict::Same, 0, false),
        (Verdict::Unverifiable, 0, true),
        (Verdict::Same, 1, true),
        (Verdict::SizeDiffers, 1, true),
    ]
    .into_iter()
    .enumerate()
    {
        let remote = &mut app.ws.tab_mut(pane).unwrap().sftp;
        remote.path = "/test".into();
        remote.compare = Some(crate::state::CompareView {
            path: remote.path.clone(),
            skipped,
            lines: vec![Line {
                name: "file".into(),
                verdict,
                local_size: Some(1),
                remote_size: Some(1),
                remote_file: true,
                remote_dir: false,
            }],
            only_conflicts: true,
            ..Default::default()
        });
        let shot = frame_at(
            &mut app,
            &ctx,
            n as f64 + 0.1,
            vec![],
            Vec2::new(1200., 1400.),
        );
        assert!(has_text(&shot, "Только конфликты"));
        assert_eq!(has_text(&shot, "Конфликтов нет"), !incomplete, "{n}");
        assert_eq!(has_text(&shot, "Сравнение неполное"), incomplete, "{n}");
        assert!(!has_text(&shot, "Отправить локальные"));
        app.ws.snapshot.settings.language = Language::En;
        let en = frame_at(
            &mut app,
            &ctx,
            n as f64 + 0.2,
            vec![],
            Vec2::new(1200., 1400.),
        );
        assert_eq!(has_text(&en, "Incomplete comparison"), incomplete);
        assert_eq!(has_text(&en, "No conflicts."), !incomplete);
        app.ws.snapshot.settings.language = Language::Ru;
    }
}

fn file_cells(view: &FullOutput, name: &str, size: &str) -> (Pos2, Pos2) {
    let left = label(view, name);
    let right = inspect(view)
        .0
        .into_iter()
        .find(|(s, p)| s == size && (p.y - left.y).abs() <= 1. && p.x > left.x)
        .expect("size next to file name")
        .1;
    (left, right)
}

#[test]
fn sftp_size_column_menu_uses_the_nested_row_not_the_selected_twin() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
    let file = Entry {
        name: "same.txt".into(),
        size: Some(5),
        is_dir: false,
        mode: None,
    };
    tree.entries = vec![
        Entry {
            name: "sub".into(),
            size: None,
            is_dir: true,
            mode: None,
        },
        file.clone(),
    ];
    tree.branches.insert("/test/sub".into(), vec![file]);
    tree.branch_listings.insert("/test/sub".into(), 318);
    tree.selection = Some(("/test".into(), Some("same.txt".into())));
    let view = frame(&mut app, &ctx, 0.1, vec![]);
    let mut sizes: Vec<_> = inspect(&view)
        .0
        .into_iter()
        .filter_map(|(s, p)| (s == "5 Б").then_some(p))
        .collect();
    sizes.sort_by(|a, b| a.y.total_cmp(&b.y));
    assert_eq!(sizes.len(), 2);
    assert!((sizes[0].x - sizes[1].x).abs() <= 1. && sizes[0].y < sizes[1].y);
    secondary_click_at(&mut app, &ctx, 0.2, sizes[0]);
    let menu = frame(&mut app, &ctx, 0.3, vec![]);
    click_at(&mut app, &ctx, 0.4, label(&menu, "Удалить…"));
    frame(&mut app, &ctx, 0.5, vec![]);
    let ask = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(visible_label(&ask, "/test/sub/same.txt", Vec2::new(1100., 720.)).is_some());
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { .. }))
    );
    click_at(&mut app, &ctx, 0.7, label(&ask, "Удалить"));
    let sent: Vec<_> = commands.try_iter().collect();
    assert!(
        matches!(sent.as_slice(), [Command::DeleteSelection {pane:p,selection}] if *p==pane && selection.root=="/test" && Some(selection.listing)==app.ws.tab(pane).unwrap().sftp.listing && matches!(selection.targets.as_slice(), [row] if row.parent=="/test/sub" && row.parent_listing==318 && row.entry.name=="same.txt" && !row.entry.is_dir && row.entry.size==Some(5)))
    );
}

#[test]
fn sftp_size_column_is_aligned_and_selects_the_right_file() {
    for lang in [Language::Ru, Language::En] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        app.ws.snapshot.settings.language = lang;
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("local.txt"), b"test").unwrap();
        assert!(
            app.ws
                .tab_mut(pane)
                .unwrap()
                .sftp
                .local
                .open(&folder.path().to_string_lossy(), lang)
        );
        let long = "very-long-name-".repeat(15);
        let rows = [
            ("a", Some(0), lang.text("0 Б", "0 B")),
            ("unknown.txt", None, "—"),
            (long.as_str(), Some(1536), lang.text("1.5 КиБ", "1.5 KiB")),
        ];
        app.ws.tab_mut(pane).unwrap().sftp.entries = rows
            .iter()
            .map(|&(name, size, _)| Entry {
                name: name.into(),
                size,
                is_dir: false,
                mode: None,
            })
            .collect();
        frame(&mut app, &ctx, 0.1, vec![]);
        let view = frame(&mut app, &ctx, 0.2, vec![]);
        let cell = |text: &str| {
            view.shapes
                .iter()
                .find_map(|s| {
                    if let Shape::Text(t) = &s.shape
                        && t.galley.job.text == text
                    {
                        let rect = t.galley.rect.translate(t.pos.to_vec2());
                        assert!(s.clip_rect.contains_rect(rect));
                        Some(rect)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| panic!("missing cell {text}"))
        };
        let local = cell(lang.text("4 Б", "4 B"));
        assert!(cell("local.txt").right() < local.left());
        let right = cell(rows[0].2).right();
        for (i, (name, _, size)) in rows.into_iter().enumerate() {
            let (left, value) = (cell(name), cell(size));
            assert!(
                left.right() < value.left() && (left.center().y - value.center().y).abs() <= 1.
            );
            assert!((right - value.right()).abs() <= 1.);
            click_at(&mut app, &ctx, 1.0 + i as f64, value.center());
            assert_eq!(
                app.ws.tab(pane).unwrap().sftp.selection,
                Some(("/test".into(), Some(name.into())))
            );
        }
        click_at(&mut app, &ctx, 4., local.center());
        assert_eq!(
            app.ws.tab(pane).unwrap().sftp.local.selected.as_deref(),
            Some("local.txt")
        );
        assert!(
            commands
                .try_iter()
                .all(|c| matches!(c, Command::Resize { .. }))
        );
    }
}

#[test]
fn listing_enter_only_opens_a_fresh_unmodified_row() {
    use egui::Modifiers;
    for is_dir in [false, true] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        app.ws.tab_mut(pane).unwrap().sftp.entries = vec![Entry {
            name: "note".into(),
            is_dir,
            size: Some(5),
            mode: None,
        }];
        let listing = frame(&mut app, &ctx, 0.1, vec![]);
        let pos = if is_dir {
            label(&listing, "▱ note")
        } else {
            file_cells(&listing, "note", "5 Б").1
        };
        click_at(&mut app, &ctx, 0.2, pos);
        let opens = || {
            commands
                .try_iter()
                .filter_map(|cmd| match cmd {
                    Command::ListDir { pane, path, .. } => Some((true, pane, path)),
                    Command::OpenText { pane, path, .. } => Some((false, pane, path)),
                    Command::Resize { .. } => None,
                    _ => panic!("unexpected command in listing"),
                })
                .collect::<Vec<_>>()
        };
        assert!(opens().is_empty());
        let mut time = 0.3;
        let mut enter = |modifiers, pressed| {
            time += 0.05;
            frame(
                &mut app,
                &ctx,
                time,
                vec![egui::Event::Key {
                    key: Key::Enter,
                    physical_key: Some(Key::Enter),
                    modifiers,
                    pressed,
                    repeat: false,
                }],
            );
        };
        for mods in [
            Modifiers::CTRL | Modifiers::COMMAND,
            Modifiers::ALT,
            Modifiers::SHIFT,
        ] {
            enter(mods, true);
            assert!(opens().is_empty(), "{mods:?}");
            // Release the modifier while still holding Enter: this is a repeat.
            enter(Modifiers::NONE, true);
            assert!(opens().is_empty(), "held Enter");
            enter(Modifiers::NONE, false);
            assert!(opens().is_empty());
        }
        enter(Modifiers::NONE, true);
        assert_eq!(opens(), [(is_dir, pane, "/test/note".into())]);
    }
}

#[test]
fn sftp_arrows_select_rows_and_enter_opens_them() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.poll();
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.list(pane, "/srv".into());
    let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
        panic!("expected a listing request")
    };
    app.ws.event(Event::Directory {
        pane,
        request,
        path: "/srv".into(),
        entries: vec![
            Entry {
                name: "logs".into(),
                is_dir: true,
                size: None,
                mode: None,
            },
            Entry {
                name: "notes.txt".into(),
                is_dir: false,
                size: Some(5),
                mode: None,
            },
        ],
    });
    app.files = true;
    let listing = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(
        &mut app,
        &ctx,
        0.2,
        file_cells(&listing, "notes.txt", "5 Б").0,
    );
    let selection = |app: &PtsrApp| app.ws.tab(pane).unwrap().sftp.selection.clone();
    assert_eq!(
        selection(&app),
        Some(("/srv".into(), Some("notes.txt".into())))
    );

    frame(&mut app, &ctx, 0.3, plain_key(Key::ArrowUp));
    assert_eq!(selection(&app), Some(("/srv/logs".into(), None)));
    frame(&mut app, &ctx, 0.4, plain_key(Key::ArrowDown));
    assert_eq!(
        selection(&app),
        Some(("/srv".into(), Some("notes.txt".into())))
    );

    // Right on the folder row expands it through the pane's own branch loader,
    // Enter closes it again. An embedded editor takes over the whole window, so
    // the listing keys are exercised while the editor is still closed.
    frame(&mut app, &ctx, 0.5, plain_key(Key::ArrowUp));
    assert_eq!(selection(&app), Some(("/srv/logs".into(), None)));
    frame(&mut app, &ctx, 0.6, plain_key(Key::ArrowRight));
    assert!(
        commands.try_iter().any(|command| matches!(
            command,
            Command::ListDir { pane: p, path, .. } if p == pane && path == "/srv/logs"
        )),
        "Right must expand the folder under the cursor"
    );
    let pending = app
        .ws
        .tab(pane)
        .unwrap()
        .sftp
        .branch_pending
        .as_ref()
        .map(|(id, ..)| *id)
        .expect("the expansion asked the server");
    app.ws.event(Event::Directory {
        pane,
        request: pending,
        path: "/srv/logs".into(),
        entries: vec![Entry {
            name: "today.log".into(),
            is_dir: false,
            size: Some(2),
            mode: None,
        }],
    });
    let expanded = frame(&mut app, &ctx, 0.65, vec![]);
    assert!(has_text(&expanded, "today.log"));
    frame(&mut app, &ctx, 0.7, plain_key(Key::ArrowLeft));
    let collapsed = frame(&mut app, &ctx, 0.75, vec![]);
    assert!(
        !has_text(&collapsed, "today.log"),
        "Left collapses it again"
    );

    // Enter on a file opens the text editor, nothing else.
    frame(&mut app, &ctx, 0.8, plain_key(Key::ArrowDown));
    assert_eq!(
        selection(&app),
        Some(("/srv".into(), Some("notes.txt".into())))
    );
    frame(&mut app, &ctx, 0.9, plain_key(Key::Enter));
    assert!(
        commands.try_iter().any(|command| matches!(
            command,
            Command::OpenText { pane: p, path, .. } if p == pane && path == "/srv/notes.txt"
        )),
        "Enter must open the row through the same path as a double click"
    );
    assert_eq!(app.ws.editors.len(), 1);
}

#[test]
fn tree_end_arrow_up_and_home_walk_a_thousand_rows_without_connecting() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    let base = app.ws.snapshot.profiles[0].clone();
    app.ws.snapshot.profiles = (0..1000)
        .map(|i| ProfileMeta {
            id: format!("row-{i:04}"),
            name: format!("Session {i:04}"),
            ..base.clone()
        })
        .collect();
    let first = frame(&mut app, &ctx, 0.1, vec![]);
    assert!(
        inspect(&first)
            .0
            .iter()
            .filter(|(s, _)| s.starts_with("Session "))
            .count()
            < 100
    );
    click_at(&mut app, &ctx, 0.2, label(&first, "Session 0000"));
    assert_eq!(app.ws.selected.as_deref(), Some("row-0000"));
    while commands.try_recv().is_ok() {}

    frame(&mut app, &ctx, 0.3, plain_key(Key::End));
    frame(&mut app, &ctx, 0.36, vec![]);
    let last = frame(&mut app, &ctx, 0.4, vec![]);
    assert_eq!(app.ws.selected.as_deref(), Some("row-0999"));
    assert_eq!(app.folder, "Ops/Unix");
    assert!(
        has_text(&last, "Session 0999"),
        "End must scroll to the tail"
    );

    frame(&mut app, &ctx, 0.5, plain_key(Key::ArrowUp));
    let previous = frame(&mut app, &ctx, 0.6, vec![]);
    assert_eq!(app.ws.selected.as_deref(), Some("row-0998"));
    assert!(has_text(&previous, "Session 0998"));

    frame(&mut app, &ctx, 0.7, plain_key(Key::Home));
    frame(&mut app, &ctx, 0.76, vec![]);
    let head = frame(&mut app, &ctx, 0.8, vec![]);
    assert_eq!(app.ws.selected, None, "Home lands on the first folder row");
    assert_eq!(app.folder, "Ops");
    assert!(
        has_text(&head, "Session 0000"),
        "Home must scroll back to top"
    );

    assert!(commands.try_iter().next().is_none());
}

#[test]
fn ctrl_k_opens_search_on_home_but_preserves_terminal_input() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    let ctrl_k = |repeat| egui::Event::Key {
        key: Key::K,
        modifiers: egui::Modifiers::CTRL,
        physical_key: Some(Key::K),
        pressed: true,
        repeat,
    };
    frame(&mut app, &ctx, 0., vec![]);
    app.sidebar = false;
    frame(&mut app, &ctx, 0.1, vec![ctrl_k(false)]);
    assert!(app.sidebar && ctx.memory(|m| m.has_focus(egui::Id::new("session-filter"))));
    frame(&mut app, &ctx, 0.3, vec![egui::Event::Text("QA".into())]);
    assert_eq!(app.query, "QA");
    assert!(commands.try_recv().is_err());
    app.sidebar = false;
    frame(&mut app, &ctx, 0.35, vec![ctrl_k(true)]);
    assert!(!app.sidebar);
    let mut release = ctrl_k(false);
    if let egui::Event::Key { pressed, .. } = &mut release {
        *pressed = false;
    }
    frame(&mut app, &ctx, 0.36, vec![release]);
    app.ws.local();
    app.sidebar = false;
    frame(&mut app, &ctx, 0.4, vec![ctrl_k(false)]);
    assert!(!app.sidebar);
}

#[test]
fn closing_a_connected_pane_keeps_the_session_duration() {
    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.expect("active pane");
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.close(pane);
    let ms = app
        .ws
        .durations
        .get("ssh-1")
        .expect("a connected session records its duration");
    assert!(ms < 60_000, "the fixture closes immediately: {ms} ms");
}

#[test]
fn closing_a_pane_that_never_connected_records_no_duration() {
    let (mut app, _events, _commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.expect("active pane");
    app.ws.event(Event::State {
        pane,
        stage: Stage::Failed,
        message: "refused".into(),
    });
    app.ws.close(pane);
    assert_eq!(app.ws.durations.get("ssh-1"), None);
}

#[test]
fn saved_forward_rules_autostart_one_rule_per_kind_on_connect() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.pick_profile("ssh-1", true);
    let pane = app.ws.active.expect("active pane");
    while commands.try_recv().is_ok() {}
    // Two local rules and one socks rule are all marked auto-start; the
    // transport runs one tunnel of each kind, so only the first local rule
    // may be started.
    let text = "ptsr-forward;1\nrule-a local a 1 2201 2201 127.0.0.1\nrule-b local b 1 2202 2202 127.0.0.1\nrule-c socks c 1 1080 0\n";
    app.ws.event(Event::Forwards(text.to_string()));
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    let mut locals = vec![];
    let mut socks = 0;
    while let Ok(command) = commands.try_recv() {
        match command {
            Command::LocalTunnel {
                pane: p,
                remote_port,
                local_port,
            } => locals.push((p, remote_port, local_port)),
            Command::SocksTunnel { pane: p, enable } => {
                assert_eq!(p, pane);
                assert!(enable);
                socks += 1;
            }
            Command::Resize { .. } | Command::ListDir { .. } => {}
            other => panic!("unexpected command {other:?}"),
        }
    }
    assert_eq!(locals, vec![(pane, Some(2201), Some(2201))]);
    assert_eq!(socks, 1, "one SOCKS proxy per pane");
}

#[test]
fn forward_edits_wait_for_the_stored_list_and_never_rewrite_a_foreign_file() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    while commands.try_recv().is_ok() {}
    let rule = ptsr_model::ForwardRule::new(
        "fwd-1",
        ptsr_model::ForwardKind::Local,
        "db",
        false,
        2222,
        2201,
        "127.0.0.1",
    )
    .expect("valid rule");
    // No record has been delivered yet: a click must not write an empty list
    // over the rules this process has never read.
    app.ws
        .forwards_edit(crate::forms::ForwardsEdit::Add(rule.clone()));
    assert!(
        commands.try_recv().is_err(),
        "nothing is written before the store delivers its record"
    );
    assert!(!app.ws.notice.is_empty());

    app.ws.event(Event::Forwards(String::new()));
    app.ws.forwards_edit(crate::forms::ForwardsEdit::Add(rule));
    let saved = match commands.try_recv() {
        Ok(Command::SaveForwards(text)) => text,
        other => panic!("expected SaveForwards, got {other:?}"),
    };
    assert!(
        saved.contains("fwd-1 local db 0 2222 2201 127.0.0.1"),
        "{saved}"
    );

    // A file this client cannot parse is shown read-only and never rewritten:
    // adding a rule to it must not produce a save of the (empty) list this
    // process managed to parse out of a foreign file.
    app.ws.event(Event::Forwards("hello\n".to_string()));
    app.ws.forwards_edit(crate::forms::ForwardsEdit::Add(
        ptsr_model::ForwardRule::new(
            "fwd-2",
            ptsr_model::ForwardKind::Socks,
            "proxy",
            false,
            1080,
            0,
            "",
        )
        .expect("valid rule"),
    ));
    assert!(
        commands.try_recv().is_err(),
        "an unreadable file is never rewritten"
    );
    assert!(
        app.ws.notice.contains("не читается") || app.ws.notice.contains("unreadable"),
        "the refusal is explained: {}",
        app.ws.notice
    );
}

#[test]
fn pulling_a_remote_file_to_the_local_pane_proposes_a_download_and_asks_first() {
    pull_to_local("notes.txt", true, |_, _| {});
}

#[test]
fn pulling_a_remote_file_rechecks_the_destination_on_release() {
    // Valid on the remote side, but not a safe local leaf.
    pull_to_local("notes:txt", false, |_, _| {});
    pull_to_local("notes.txt", false, |sftp, _| {
        std::fs::create_dir(sftp.local.folder.as_ref().unwrap().join("notes.txt")).unwrap();
    });
}

#[test]
fn pulling_a_remote_file_requires_the_local_folder_at_release() {
    for replace in [false, true] {
        pull_to_local("notes.txt", false, |sftp, _| {
            let folder = sftp.local.folder.as_ref().unwrap();
            std::fs::remove_dir(folder).unwrap();
            if replace {
                std::fs::write(folder, b"not a folder").unwrap();
            }
        });
    }
}

#[test]
fn pulling_a_remote_file_rejects_a_stale_listing() {
    pull_to_local("notes.txt", false, |sftp, _| sftp.pending = Some(88));
    pull_to_local("notes.txt", false, |sftp, _| sftp.path = "/other".into());
    pull_to_local("notes.txt", false, |sftp, _| sftp.entries.clear());
    pull_to_local("notes.txt", false, |sftp, _| {
        sftp.local.folder = Some(sftp.local.folder.as_ref().unwrap().join("other"));
    });
}

#[test]
fn pulling_a_remote_file_rejects_another_panes_identical_row() {
    pull_to_local("notes.txt", false, |_, ctx| {
        let mut drag = egui::DragAndDrop::take_payload::<sidebar::DragNode>(ctx).unwrap();
        let sidebar::DragNode::RemoteFile { pane, .. } = std::sync::Arc::make_mut(&mut drag) else {
            panic!("expected a remote file");
        };
        *pane += 1;
        egui::DragAndDrop::set_payload(ctx, (*drag).clone());
    });
}

fn pull_to_local(
    leaf: &str,
    accept: bool,
    before_release: impl FnOnce(&mut crate::state::Sftp, &egui::Context),
) {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.poll();
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.list(pane, "/srv".into());
    let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
        panic!("expected a listing request")
    };
    app.ws.event(Event::Directory {
        pane,
        request,
        path: "/srv".into(),
        entries: vec![
            Entry {
                name: "logs".into(),
                is_dir: true,
                size: None,
                mode: None,
            },
            Entry {
                name: leaf.into(),
                is_dir: false,
                size: Some(5),
                mode: None,
            },
        ],
    });
    let folder = std::env::temp_dir().join(format!(
        "ptsr-drag-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir(&folder).unwrap();
    let sftp = &mut app.ws.tab_mut(pane).unwrap().sftp;
    sftp.local.folder = Some(folder.clone());
    sftp.selection = Some(("/srv/logs".into(), None));
    app.files = true;
    let mut time = 0.1;
    let mut step = |app: &mut PtsrApp, events| {
        time += 0.05;
        frame(app, &ctx, time, events)
    };
    let press = |pos: Pos2, pressed: bool| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let pic = step(&mut app, vec![]);
    // Baseline: whatever the pane asked for up to here (listing, local folder)
    // is not part of the gesture under test.
    while commands.try_recv().is_ok() {}
    let zone = label(&pic, "Локальная папка");
    let drop_at = Pos2::new(zone.x + 30., zone.y + 20.);
    let (name, size) = file_cells(&pic, leaf, "5 Б");
    let file = if accept { size } else { name };
    step(&mut app, vec![egui::Event::PointerMoved(file)]);
    step(&mut app, vec![press(file, true)]);
    step(
        &mut app,
        vec![egui::Event::PointerMoved(Pos2::new(
            file.x + 8.,
            file.y + 8.,
        ))],
    );
    step(&mut app, vec![egui::Event::PointerMoved(drop_at)]);
    step(&mut app, vec![]);
    assert!(
        app.dialog.is_none(),
        "a drag in flight must not open the transfer dialog"
    );
    assert!(
        matches!(egui::DragAndDrop::payload::<sidebar::DragNode>(&ctx).as_deref(),
        Some(sidebar::DragNode::RemoteFile { pane: source, name, root, dir, folder: dest }) if *source == pane && name == leaf && root == "/srv" && dir == "/srv" && dest == &folder)
    );
    before_release(&mut app.ws.tab_mut(pane).unwrap().sftp, &ctx);
    step(&mut app, vec![press(drop_at, false)]);
    assert!(commands.try_recv().is_err(), "release must not transfer");
    if !accept {
        assert!(app.dialog.is_none(), "unexpected proposal for {leaf}");
        if folder.is_file() {
            assert_eq!(std::fs::read(&folder).unwrap(), b"not a folder");
            std::fs::remove_file(folder).unwrap();
        } else if folder.try_exists().unwrap() {
            std::fs::remove_dir_all(folder).unwrap();
        }
        return;
    }
    let target = folder.join(leaf);
    match &app.dialog {
        Some(Dialog::Transfer {
            pane: at,
            dir,
            name,
            local,
        }) => {
            assert_eq!(*at, pane);
            assert_eq!(dir, "/srv");
            assert_eq!(name.as_deref(), Some(leaf));
            assert_eq!(local.path().as_ref(), Some(&target));
        }
        _ => panic!("expected the transfer dialog"),
    }
    step(&mut app, vec![]);
    let modal = step(&mut app, vec![]);
    assert!(commands.try_recv().is_err());
    step(&mut app, click(label(&modal, "Передать")));
    assert!(
        matches!(commands.try_recv(), Ok(Command::Download { pane: at, dir, name, local })
        if at == pane && dir == "/srv" && name == leaf && local == target)
    );
    assert!(commands.try_recv().is_err());
    assert!(!target.exists());
    std::fs::remove_dir(folder).unwrap();

    // A folder row has no recursive download, so it stays undraggable.
    app.dialog = None;
    while commands.try_recv().is_ok() {}
    let fresh = step(&mut app, vec![]);
    let dir_row = label(&fresh, "▱ logs");
    step(&mut app, vec![egui::Event::PointerMoved(dir_row)]);
    step(&mut app, vec![press(dir_row, true)]);
    step(
        &mut app,
        vec![egui::Event::PointerMoved(Pos2::new(
            dir_row.x + 8.,
            dir_row.y + 8.,
        ))],
    );
    step(&mut app, vec![egui::Event::PointerMoved(drop_at)]);
    step(&mut app, vec![press(drop_at, false)]);
    assert!(
        app.dialog.is_none(),
        "a folder row must not start a download"
    );
    assert!(commands.try_recv().is_err());
}

#[test]
fn a_taken_download_destination_is_refused_before_any_command_and_a_fresh_name_is_not() {
    let (mut app, _events, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0.0, vec![]);
    app.ws.poll();
    app.pick_profile("ssh-1", true);
    let Command::ConnectChecked { pane, .. } = commands.try_recv().unwrap() else {
        panic!("expected SSH connect")
    };
    app.ws.event(Event::State {
        pane,
        stage: Stage::Connected,
        message: String::new(),
    });
    app.ws.list(pane, "/srv".into());
    let Command::ListDir { request, .. } = commands.try_recv().unwrap() else {
        panic!("expected a listing request")
    };
    app.ws.event(Event::Directory {
        pane,
        request,
        path: "/srv".into(),
        entries: vec![Entry {
            name: "notes.txt".into(),
            is_dir: false,
            size: Some(5),
            mode: None,
        }],
    });
    app.files = true;
    let dir = std::env::temp_dir().join(format!(
        "ptsr-download-dialog-{}-{}",
        std::process::id(),
        line!()
    ));
    std::fs::create_dir_all(&dir).expect("scratch folder");
    let taken = dir.join("Notes.txt");
    std::fs::write(&taken, b"an older document").expect("existing document");

    // A name that is already taken: the dialog explains the refusal and the
    // confirm button stays dead, so no command and no byte leaves the window.
    app.dialog = Some(Dialog::Transfer {
        pane,
        dir: "/srv".into(),
        name: Some("notes.txt".into()),
        local: crate::picker::Selection::chosen(taken.clone()),
    });
    frame(&mut app, &ctx, 0.2, vec![]);
    let pic = frame(&mut app, &ctx, 0.25, vec![]);
    let rendered: Vec<String> = inspect(&pic).0.into_iter().map(|(s, _)| s).collect();
    assert!(
        has_text(&pic, "уже есть") || has_text(&pic, "already taken"),
        "a taken destination is explained: dialog={} offline={} {:?}",
        app.dialog.is_some(),
        app.ws.offline,
        rendered
    );
    let confirm = label(&pic, "Передать");
    while commands.try_recv().is_ok() {}
    frame(&mut app, &ctx, 0.3, click(confirm));
    while let Ok(command) = commands.try_recv() {
        assert!(
            !matches!(command, Command::Download { .. }),
            "a taken destination sent {command:?}"
        );
    }
    assert_eq!(
        std::fs::read(&taken).expect("document intact"),
        b"an older document",
        "the existing document is never replaced"
    );

    // A typed directory suffix must not become a fresh filename after
    // normalisation, even when the path does not exist yet.
    let fresh = dir.join("fresh.txt");
    let invalid = format!("{}/.", fresh.display());
    app.dialog = Some(Dialog::Transfer {
        pane,
        dir: "/srv".into(),
        name: Some("notes.txt".into()),
        local: crate::picker::Selection::suggest(std::path::Path::new(&invalid)),
    });
    frame(&mut app, &ctx, 0.32, vec![]);
    let pic = frame(&mut app, &ctx, 0.34, vec![]);
    frame(&mut app, &ctx, 0.36, click(label(&pic, "Передать")));
    assert!(
        commands
            .try_iter()
            .all(|c| !matches!(c, Command::Download { .. }))
    );
    assert!(matches!(app.dialog, Some(Dialog::Transfer { .. })));

    #[cfg(any(unix, windows))]
    {
        let linked = crate::state::linked_test_folder(&dir);
        std::fs::write(dir.join("other/report.txt"), b"other").unwrap();
        for (i, name, file) in [
            (0, Some("notes.txt"), "fresh.txt"),
            (1, Some("notes.txt"), "report.txt"),
            (2, None, "report.txt"),
        ] {
            app.dialog = Some(Dialog::Transfer {
                pane,
                dir: "/srv".into(),
                name: name.map(str::to_owned),
                local: crate::picker::Selection::chosen(linked.join(file)),
            });
            let time = 0.37 + f64::from(i) * 0.01;
            frame(&mut app, &ctx, time, vec![]);
            let pic = frame(&mut app, &ctx, time + 0.002, vec![]);
            frame(&mut app, &ctx, time + 0.005, click(label(&pic, "Передать")));
            assert!(
                commands
                    .try_iter()
                    .all(|c| !matches!(c, Command::Download { .. } | Command::Upload { .. })),
                "{i}"
            );
            assert!(matches!(app.dialog, Some(Dialog::Transfer { .. })));
            assert!(has_text(&pic, "обычную папку") || has_text(&pic, "regular folder"));
        }
        assert_eq!(
            std::fs::read(dir.join("other/report.txt")).unwrap(),
            b"other"
        );
    }

    // The same dialog with a fresh name still offers the transfer, and only the
    // click sends it; the dialog itself creates nothing.
    app.dialog = Some(Dialog::Transfer {
        pane,
        dir: "/srv".into(),
        name: Some("notes.txt".into()),
        local: crate::picker::Selection::suggest(&fresh),
    });
    let pic = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(
        !has_text(&pic, "уже есть") && !has_text(&pic, "already taken"),
        "a fresh name is not refused"
    );
    let confirm = label(&pic, "Передать");
    while commands.try_recv().is_ok() {}
    frame(&mut app, &ctx, 0.5, click(confirm));
    let mut sent = None;
    while let Ok(command) = commands.try_recv() {
        if let Command::Download { local, .. } = command {
            sent = Some(local);
        }
    }
    assert_eq!(
        sent,
        Some(fresh.clone()),
        "a fresh destination is sent only after the click"
    );
    assert!(!fresh.exists(), "the dialog itself writes no file");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn comparison_folder_ru() {
    comparison_folder(Language::Ru);
}
#[test]
fn comparison_folder_en() {
    comparison_folder(Language::En);
}
fn comparison_folder(lang: Language) {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    app.ws.snapshot.settings.language = lang;
    let a = tempfile::tempdir().unwrap();
    let install = |app: &mut PtsrApp, request| {
        let local = a.path().to_str().unwrap();
        let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
        assert!(tree.local.open(local, lang));
        tree.compare_pending = Some(request);
        app.ws.event(Event::Compared {
            pane,
            request,
            path: "/test".into(),
            local: local.into(),
            skipped: 1,
            lines: [
                ("alias", Verdict::CaseAlias),
                ("clash", Verdict::KindDiffers),
                ("a-dir", Verdict::OnlyRemote),
                ("../escape", Verdict::OnlyRemote),
                ("one.bin", Verdict::OnlyRemote),
                ("two.bin", Verdict::OnlyRemote),
                ("skip.bin", Verdict::OnlyRemote),
            ]
            .into_iter()
            .map(|(name, verdict)| Line {
                name: name.into(),
                verdict,
                local_size: None,
                remote_size: None,
                remote_file: name != "a-dir",
                remote_dir: name == "a-dir",
            })
            .collect(),
        });
    };
    let size = Vec2::new(1200., 1600.);
    let mut time = 0.1;
    let mut view = |app: &mut PtsrApp, button: &str| {
        time += 1.;
        for i in 0..3 {
            frame_at(app, &ctx, time - 0.4 + i as f64 * 0.1, vec![], size);
        }
        let out = frame_at(app, &ctx, time - 0.1, vec![], size);
        if !button.is_empty() {
            let pos =
                visible_label(&out, button, size).unwrap_or_else(|| panic!("missing {button}"));
            click_at_size(app, &ctx, time, pos, size);
        }
        out
    };
    let quiet = || {
        assert!(
            commands
                .try_iter()
                .all(|c| matches!(c, Command::Resize { .. } | Command::SaveLayout(_)))
        )
    };
    let offer = lang.text("Скачать папку…", "Download folder…");
    let confirm = lang.text("Скачать папку", "Download folder");
    let cancel = lang.text("Отмена", "Cancel");
    install(&mut app, 41);
    view(&mut app, offer);
    let dialog = view(&mut app, cancel);
    assert!(has_text(&dialog, "/test/a-dir"));
    let target = a.path().join("a-dir");
    assert!(has_text(&dialog, target.to_str().unwrap()));
    assert!(app.dialog.is_none() && !target.exists());
    quiet();
    view(&mut app, offer);
    install(&mut app, 42);
    let stale = view(&mut app, confirm);
    assert!(has_text(
        &stale,
        lang.text("Сравнение устарело", "Comparison is stale")
    ));
    quiet();
    view(&mut app, cancel);
    view(&mut app, offer);
    std::fs::create_dir(&target).unwrap();
    view(&mut app, confirm);
    quiet();
    assert!(app.dialog.is_some());
    std::fs::remove_dir(&target).unwrap();
    app.ws.tab_mut(pane).unwrap().sftp.pending = Some(81);
    view(&mut app, confirm);
    quiet();
    app.ws.tab_mut(pane).unwrap().sftp.pending = None;
    let other = tempfile::tempdir().unwrap();
    app.ws.tab_mut(pane).unwrap().sftp.local.folder = Some(other.path().to_owned());
    view(&mut app, confirm);
    quiet();
    app.ws.tab_mut(pane).unwrap().sftp.local.folder = Some(a.path().to_owned());
    use ptsr_model::command_queue::{self, Delivery};
    let (tx, queue) = command_queue::channel(1);
    let (_events, rx) = channel();
    let mut bounded = PtsrApp::new(tx, rx);
    bounded.ws.event(Event::Snapshot(app.ws.snapshot.clone()));
    bounded.ws.tabs = std::mem::take(&mut app.ws.tabs);
    bounded.ws.groups = std::mem::take(&mut app.ws.groups);
    bounded.ws.active = Some(pane);
    bounded.files = true;
    bounded.dialog = app.dialog.take();
    assert!(bounded.ws.send(Command::AddFolder("filler".into())));
    view(&mut bounded, confirm);
    assert!(
        bounded
            .ws
            .notice
            .contains(lang.text("Служба занята", "Backend busy"))
    );
    assert!(bounded.dialog.is_some());
    assert!(matches!(queue.recv(), Delivery::Command(Command::AddFolder(f)) if f=="filler"));
    view(&mut bounded, "");
    if !bounded.ws.send(Command::AddFolder("probe".into())) {
        let pending = queue.recv();
        assert!(
            matches!(
                pending,
                Delivery::Command(Command::Resize { .. } | Command::SaveLayout(_))
            ),
            "unexpected retry {pending:?}"
        );
        assert!(bounded.ws.send(Command::AddFolder("probe".into())));
    }
    assert!(matches!(queue.recv(), Delivery::Command(Command::AddFolder(f)) if f=="probe"));
    assert!(!a.path().join("a-dir").exists());
    view(&mut bounded, confirm);
    assert!(bounded.dialog.is_none());
    assert!(!bounded.ws.send(Command::AddFolder("full".into())));
    let Delivery::Command(Command::DownloadFolder {
        pane: p,
        dir,
        name,
        local,
    }) = queue.recv()
    else {
        panic!("expected a folder download");
    };
    assert_eq!((p, dir.as_str(), name.as_str()), (pane, "/test", "a-dir"));
    assert_eq!(local, a.path().join("a-dir"));
}

#[test]
fn comparison_batch_bytes_ru() {
    comparison_batch_bytes(Language::Ru);
}
#[test]
fn comparison_batch_bytes_en() {
    comparison_batch_bytes(Language::En);
}
fn comparison_batch_bytes(lang: Language) {
    use ptsr_model::compare::{Line, Verdict};
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    app.ws.snapshot.settings.language = lang;
    let a = tempfile::tempdir().unwrap();
    let install = |app: &mut PtsrApp, request| {
        let local = a.path().to_str().unwrap();
        let tree = &mut app.ws.tab_mut(pane).unwrap().sftp;
        assert!(tree.local.open(local, lang));
        tree.compare_pending = Some(request);
        app.ws.event(Event::Compared {
            pane,
            request,
            path: "/test".into(),
            local: local.into(),
            skipped: 1,
            lines: [
                ("alias", Verdict::CaseAlias),
                ("dir", Verdict::Same),
                ("wrong", Verdict::Same),
                ("unknown", Verdict::Same),
                ("zero", Verdict::Same),
                ("first", Verdict::MetaDiffers),
                ("second", Verdict::MetaDiffers),
                ("huge", Verdict::MetaDiffers),
                ("link", Verdict::Same),
            ]
            .into_iter()
            .map(|(name, verdict)| Line {
                name: name.into(),
                verdict,
                local_size: Some(match name {
                    "zero" => 0,
                    "huge" => u64::MAX,
                    _ => 7,
                }),
                remote_size: (name != "unknown").then_some(match name {
                    "zero" => 0,
                    "huge" => u64::MAX,
                    _ => 7,
                }),
                remote_file: !matches!(name, "dir" | "link"),
                remote_dir: matches!(name, "dir" | "wrong"),
            })
            .collect(),
        });
    };
    let size = Vec2::new(1200., 1600.);
    let mut time = 0.1;
    let mut view = |app: &mut PtsrApp, button: &str| {
        time += 1.;
        for i in 0..3 {
            frame_at(app, &ctx, time - 0.4 + i as f64 * 0.1, vec![], size);
        }
        let out = frame_at(app, &ctx, time - 0.1, vec![], size);
        if !button.is_empty() {
            let pos =
                visible_label(&out, button, size).unwrap_or_else(|| panic!("missing {button}"));
            click_at_size(app, &ctx, time, pos, size);
        }
        out
    };
    let quiet = || {
        assert!(
            commands
                .try_iter()
                .all(|c| matches!(c, Command::Resize { .. } | Command::SaveLayout(_)))
        )
    };
    let offer = lang.text("Выбрать пары…", "Select pairs…");
    let confirm = lang.text("Сверить выбранные", "Check selected");
    let cancel = lang.text("Отмена", "Cancel");
    install(&mut app, 41);
    view(&mut app, offer);
    let empty = view(&mut app, confirm);
    assert!(app.dialog.is_some());
    for name in ["alias", "dir", "wrong", "unknown", "link"] {
        assert!(visible_label(&empty, name, size).is_none());
    }
    quiet();
    view(&mut app, "first");
    view(&mut app, "huge");
    view(&mut app, confirm);
    assert!(app.dialog.is_some());
    quiet();
    view(&mut app, "huge");
    view(&mut app, "zero");
    let shown = view(&mut app, cancel);
    assert!(has_text(
        &shown,
        lang.text("Выбрано: 2 · 7 Б", "Selected: 2 · 7 B")
    ));
    assert!(has_text(&shown, "/test") && has_text(&shown, a.path().to_str().unwrap()));
    quiet();
    view(&mut app, lang.text("Только конфликты", "Only conflicts"));
    view(&mut app, offer);
    let filtered = view(&mut app, "first");
    assert!(visible_label(&filtered, "zero", size).is_none());
    install(&mut app, 42);
    let stale = view(&mut app, confirm);
    assert!(has_text(
        &stale,
        lang.text("Сравнение устарело", "Comparison is stale")
    ));
    quiet();
    view(&mut app, cancel);
    view(&mut app, lang.text("Только конфликты", "Only conflicts"));
    let next = |name: &str| {
        let mut q = commands
            .try_iter()
            .filter(|c| !matches!(c, Command::Resize { .. } | Command::SaveLayout(_)));
        let Some(Command::CheckPair {
            pane: p,
            request,
            pair,
        }) = q.next()
        else {
            panic!("expected one request")
        };
        assert_eq!(
            (
                p,
                pair.name.as_str(),
                pair.length,
                pair.path.as_str(),
                pair.local.as_path()
            ),
            (
                pane,
                name,
                if name == "zero" { 0 } else { 7 },
                "/test",
                a.path()
            )
        );
        assert!(q.next().is_none());
        request
    };
    let result = |request, equal| Event::PairChecked {
        pane,
        request,
        equal,
    };
    for invalid in [
        vec!["first", "first"],
        vec!["huge", "zero"],
        vec!["first", "wrong"],
    ] {
        assert!(
            !app.ws
                .check_selection(pane, 42, invalid.into_iter().map(String::from).collect())
        );
    }
    quiet();
    for round in 0..3 {
        for label in [offer, "zero", "second", "first", confirm] {
            view(&mut app, label);
        }
        assert!(app.dialog.is_none());
        let first = next("first");
        app.ws.event(result(first, Some(true)));
        let second = next("second");
        assert_ne!(first, second);
        app.ws.event(result(first, None));
        quiet();
        if round == 0 {
            view(&mut app, lang.text("Остановить очередь", "Stop queue"));
            app.ws.event(result(second, Some(false)));
            let stopped = view(&mut app, "");
            assert!(has_text(
                &stopped,
                lang.text("Байты совпали", "Bytes match")
            ));
            assert!(has_text(&stopped, lang.text("Остановлено", "Stopped")));
            quiet();
            install(&mut app, 43);
            app.ws.event(result(second, Some(true)));
            assert!(!has_text(
                &view(&mut app, ""),
                lang.text("Байты совпали", "Bytes match")
            ));
            quiet();
        } else if round == 1 {
            app.ws.event(result(second, None));
            let zero = next("zero");
            app.ws.event(result(zero, Some(false)));
            let done = view(&mut app, "");
            assert!(has_text(
                &done,
                lang.text(
                    "Совпали: 1 · Различаются: 1 · Не проверено: 1",
                    "Match: 1 · Differ: 1 · Not verified: 1"
                )
            ));
            quiet();
        } else {
            app.ws.list(pane, "/other".into());
            assert!(matches!(commands.try_recv(), Ok(Command::ListDir { .. })));
            app.ws.event(result(second, Some(true)));
            quiet();
        }
    }
    // Real FIFO backpressure on both initial dispatch and continuation.
    use ptsr_model::command_queue::{self, Delivery};
    let (tx, queue) = command_queue::channel(1);
    let (_events, rx) = channel();
    let mut bounded = PtsrApp::new(tx, rx);
    bounded.ws.event(Event::Snapshot(app.ws.snapshot.clone()));
    bounded.ws.tabs = std::mem::take(&mut app.ws.tabs);
    bounded.ws.groups = std::mem::take(&mut app.ws.groups);
    bounded.ws.active = Some(pane);
    bounded.files = true;
    let tree = &mut bounded.ws.tab_mut(pane).unwrap().sftp;
    tree.pending = None;
    tree.deadline = None;
    tree.address = tree.path.clone();
    install(&mut bounded, 44);
    let start = |app: &mut PtsrApp| {
        app.ws
            .check_selection(pane, 44, vec!["first".into(), "second".into()])
    };
    let fill = |app: &mut PtsrApp| app.ws.send(Command::AddFolder("probe".into()));
    let drain =
        || assert!(matches!(queue.recv(),Delivery::Command(Command::AddFolder(s)) if s=="probe"));
    assert!(fill(&mut bounded));
    assert!(!start(&mut bounded));
    drain();
    assert!(start(&mut bounded));
    let Delivery::Command(Command::CheckPair { request, pair, .. }) = queue.recv() else {
        panic!("missing first")
    };
    assert_eq!(pair.name, "first");
    assert!(fill(&mut bounded));
    bounded.ws.event(result(request, Some(true)));
    assert!(
        bounded
            .ws
            .notice
            .contains(lang.text("Служба занята", "Backend busy"))
    );
    drain();
    let stopped = view(&mut bounded, "");
    assert!(has_text(&stopped, lang.text("Остановлено", "Stopped")));
    assert_eq!(
        bounded
            .ws
            .tab(pane)
            .unwrap()
            .sftp
            .compare
            .as_ref()
            .unwrap()
            .bytes
            .counts(),
        (1, 0, 1)
    );
    if !fill(&mut bounded) {
        assert!(matches!(
            queue.recv(),
            Delivery::Command(Command::Resize { .. } | Command::SaveLayout(_))
        ));
        assert!(fill(&mut bounded));
    }
    drain();
}

#[test]
fn compact_center_snapshot() {
    for lang in [Language::En, Language::Ru] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.snapshot.settings.language = lang;
        let title = lang.text("Безопасность…", "Security…");
        let close = lang.text("Закрыть", "Close");
        click_text(&mut app, &ctx, 0.3, title);
        let read = || match commands.try_recv().unwrap() {
            Command::ReadSecurityOverview { request } => request,
            _ => panic!(),
        };
        let first = read();
        click_text(&mut app, &ctx, 0.6, close);
        click_text(&mut app, &ctx, 0.9, title);
        let second = read();
        assert_ne!(first, second);
        let mut updated = app.ws.snapshot.clone();
        updated.settings.draft_idle_minutes = Some(5);
        updated.settings.time_login_prompts = true;
        events.send(Event::Snapshot(updated.clone())).unwrap();
        events
            .send(Event::SecurityOverview {
                request: first,
                overview: None,
            })
            .unwrap();
        let pending = frame(&mut app, &ctx, 1.1, vec![]);
        assert!(has_text(
            &pending,
            lang.text("Чтение сводки…", "Reading overview…")
        ));
        let active = lang.text(
            "Очистка ввода: 5 мин после последней правки",
            "Clear input: 5 min after the last edit",
        );
        assert!(has_text(&pending, active));
        events
            .send(Event::SecurityOverview {
                request: second,
                overview: None,
            })
            .unwrap();
        let size = Vec2::new(433., 280.);
        let bounds = Rect::from_min_size(Pos2::ZERO, size);
        let timer = lang.text("Настроить таймер…", "Configure timer…");
        for (i, t) in [1.2, 1.3, 1.4].into_iter().enumerate() {
            let out = frame_at(&mut app, &ctx, t, vec![], size);
            assert!(copies(&out).is_empty());
            let mut seen = Vec::new();
            for name in [timer, close, lang.text("Обновить", "Refresh")] {
                let mut status = "absent";
                for item in &out.shapes {
                    if let Shape::Text(text) = &item.shape
                        && text.galley.job.text == name
                    {
                        let rect = Rect::from_min_size(text.pos, text.galley.size());
                        status = if item.clip_rect.intersect(bounds).contains_rect(rect) {
                            "visible"
                        } else {
                            "clipped"
                        };
                    }
                }
                seen.push(status);
            }
            assert_eq!(seen[1], "visible", "close clipped after shrink");
            assert_eq!(seen[0], "visible");
            if i > 0 {
                assert_eq!(out.platform_output.num_completed_passes, 1);
            }
        }
        let wide = frame(&mut app, &ctx, 1.6, vec![]);
        let settled = frame(&mut app, &ctx, 1.7, vec![]);
        for view in [&wide, &settled] {
            assert!(copies(view).is_empty());
        }
        assert!(has_text(&settled, active));
        assert!(has_text(
            &settled,
            lang.text("Сводка недоступна.", "Overview unavailable.")
        ));
        click_text(&mut app, &ctx, 2., timer);
        click_text(&mut app, &ctx, 2.3, lang.text("Отмена", "Cancel"));
        assert_eq!(app.ws.snapshot, updated);
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn compact_center_access_and_scroll() {
    use egui::accesskit::{Action, ActionRequest, Role, TreeId};
    let small = Vec2::new(433., 280.);
    let button = |out: &FullOutput, name: &str| {
        let mut found = out
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Button && n.label() == Some(name));
        let (id, node) = found.next().unwrap_or_else(|| panic!("no button: {name}"));
        assert!(
            found.next().is_none() && !node.is_disabled() && node.supports_action(Action::Click)
        );
        let r = node.bounds().unwrap();
        (
            *id,
            Rect::from_min_max(
                Pos2::new(r.x0 as f32, r.y0 as f32),
                Pos2::new(r.x1 as f32, r.y1 as f32),
            ),
        )
    };
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    for lang in [Language::En, Language::Ru] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.snapshot.settings.language = lang;
        let close = lang.text("Закрыть", "Close");
        let refresh = lang.text("Обновить", "Refresh");
        click_text(&mut app, &ctx, 0.3, lang.text("Безопасность…", "Security…"));
        let read = || match commands.try_recv().unwrap() {
            Command::ReadSecurityOverview { request } => request,
            _ => panic!(),
        };
        let first = read();
        let out = frame(&mut app, &ctx, 0.6, vec![]);
        let (_, wide) = button(&out, close);
        let pos = wide.center();
        frame(&mut app, &ctx, 0.7, vec![egui::Event::PointerMoved(pos)]);
        frame(&mut app, &ctx, 0.8, vec![press(pos, true)]);
        events
            .send(Event::SecurityOverview {
                request: first,
                overview: None,
            })
            .unwrap();
        let shrunk = frame_at(&mut app, &ctx, 0.9, vec![], small);
        let screen = Rect::from_min_size(Pos2::ZERO, small);
        let (_, r) = button(&shrunk, close);
        assert!(screen.contains_rect(r), "held close offscreen: {r:?}");
        assert!(!r.contains(pos));
        let mut time = 1.;
        let mut step = |app: &mut PtsrApp, events| {
            time += 0.08;
            frame_at(app, &ctx, time, events, small)
        };
        let released = step(&mut app, vec![press(pos, false)]);
        assert_eq!(button(&released, close).1, r);
        assert!(matches!(app.dialog, Some(Dialog::Security(_))) && commands.try_recv().is_err());
        let visible = |out: &FullOutput| {
            out.shapes.iter().any(|s|matches!(&s.shape,Shape::Text(t) if t.galley.job.text==refresh && !t.galley.elided && s.clip_rect.intersect(screen).contains_rect(Rect::from_min_size(t.pos,t.galley.size()))))
        };
        assert!(!visible(&released));
        let mut view = released;
        for _ in 0..15 {
            view = step(
                &mut app,
                vec![
                    egui::Event::PointerMoved(Pos2::new(190., 110.)),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: Vec2::new(0., -4.),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
            );
            if visible(&view) {
                break;
            }
        }
        assert!(visible(&view), "refresh unreachable");
        for _ in 0..10 {
            view = step(&mut app, vec![]);
        }
        assert!(visible(&view));
        let (_, area) = button(&view, refresh);
        assert!(screen.contains_rect(area));
        let at = area.center();
        step(&mut app, vec![egui::Event::PointerMoved(at)]);
        step(&mut app, vec![press(at, true)]);
        step(&mut app, vec![press(at, false)]);
        let second = read();
        assert_ne!(first, second);
        assert!(commands.try_recv().is_err());
        events
            .send(Event::SecurityOverview {
                request: first,
                overview: None,
            })
            .unwrap();
        let last = step(&mut app, vec![]);
        let (target_node, area) = button(&last, close);
        assert!(screen.contains_rect(area));
        step(
            &mut app,
            vec![egui::Event::AccessKitActionRequest(ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node,
                data: None,
            })],
        );
        assert!(app.dialog.is_none(), "AccessKit close");
        events
            .send(Event::SecurityOverview {
                request: second,
                overview: None,
            })
            .unwrap();
        step(&mut app, vec![]);
        assert!(app.dialog.is_none() && commands.try_recv().is_err());
    }
}

#[test]
fn compact_center_release_frame() {
    use egui::accesskit::Role;
    let rect = |out: &FullOutput, name: &str| {
        let mut nodes = out
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .filter(|(_, n)| n.role() == Role::Button && n.label() == Some(name));
        let (id, node) = nodes.next().unwrap();
        assert!(nodes.next().is_none() && !node.is_disabled());
        let r = node.bounds().unwrap();
        (
            *id,
            Rect::from_min_max(
                Pos2::new(r.x0 as f32, r.y0 as f32),
                Pos2::new(r.x1 as f32, r.y1 as f32),
            ),
        )
    };
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    for lang in [Language::En, Language::Ru] {
        for (width, height, key) in [(800., 720., Key::Enter), (433., 280., Key::Space)] {
            for mouse in [false, true] {
                let (mut app, events, commands) = fixture();
                let ctx = egui::Context::default();
                ctx.enable_accesskit();
                frame(&mut app, &ctx, 0., vec![]);
                app.ws.snapshot.settings.language = lang;
                let close = lang.text("Закрыть", "Close");
                let small = Vec2::new(width, height);
                click_text(&mut app, &ctx, 0.3, lang.text("Безопасность…", "Security…"));
                let Command::ReadSecurityOverview { request } = commands.try_recv().unwrap() else {
                    panic!()
                };
                let (_, wide) = rect(&frame(&mut app, &ctx, 0.6, vec![]), close);
                let pos = wide.center();
                frame(
                    &mut app,
                    &ctx,
                    0.7,
                    vec![egui::Event::PointerMoved(pos), press(pos, true)],
                );
                events
                    .send(Event::SecurityOverview {
                        request,
                        overview: None,
                    })
                    .unwrap();
                let screen = Rect::from_min_size(Pos2::ZERO, small);
                let out = frame_at(&mut app, &ctx, 0.8, vec![press(pos, false)], small);
                assert!(
                    matches!(app.dialog, Some(Dialog::Security(_))),
                    "closed on resize and release {width}"
                );
                let (id, button) = rect(&out, close);
                assert!(screen.contains_rect(button) && !button.contains(pos));
                let mut time = 0.9;
                let mut step = |app: &mut PtsrApp, events| {
                    time += 0.06;
                    frame_at(app, &ctx, time, events, small)
                };
                if mouse {
                    let pos = button.center();
                    assert!(!button.contains(Pos2::new(280., 210.)));
                    step(
                        &mut app,
                        vec![egui::Event::PointerMoved(pos), press(pos, true)],
                    );
                    step(
                        &mut app,
                        vec![
                            press(pos, false),
                            egui::Event::PointerMoved(Pos2::new(280., 210.)),
                        ],
                    );
                    assert!(app.dialog.is_none(), "valid release then move");
                    assert!(commands.try_recv().is_err());
                    continue;
                }
                let mut focused = false;
                for _ in 0..20 {
                    step(&mut app, plain_key(Key::Tab));
                    let mut up = plain_key(Key::Tab);
                    if let egui::Event::Key { pressed, .. } = &mut up[0] {
                        *pressed = false;
                    }
                    let view = step(&mut app, up);
                    if view
                        .platform_output
                        .accesskit_update
                        .as_ref()
                        .unwrap()
                        .focus
                        == id
                    {
                        assert_eq!(rect(&view, close).0, id);
                        focused = true;
                        break;
                    }
                }
                assert!(focused, "keyboard did not reach Close");
                step(&mut app, plain_key(key));
                assert!(app.dialog.is_none(), "keyboard close");
                assert!(commands.try_recv().is_err());
            }
        }
    }
}

#[test]
fn compact_center_refresh_tracks_visible_release() {
    use crate::state::SecurityState;
    use egui::accesskit::Role;
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    for lang in [Language::En, Language::Ru] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        frame(&mut app, &ctx, 0., vec![]);
        app.ws.snapshot.settings.language = lang;
        app.ws.snapshot.settings.draft_idle_minutes = None;
        let title = lang.text("Безопасность…", "Security…");
        let refresh = lang.text("Обновить", "Refresh");
        let rect = |view: &FullOutput| {
            let mut nodes = view
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .filter(|(_, n)| n.role() == Role::Button && n.label() == Some(refresh));
            let (_, n) = nodes.next().unwrap();
            assert!(nodes.next().is_none() && !n.is_disabled());
            let r = n.bounds().unwrap();
            let area = Rect::from_min_max(
                Pos2::new(r.x0 as f32, r.y0 as f32),
                Pos2::new(r.x1 as f32, r.y1 as f32),
            );
            assert!(view.shapes.iter().any(|s|matches!(&s.shape,Shape::Text(t) if t.galley.job.text==refresh && !t.galley.elided && s.clip_rect.contains_rect(Rect::from_min_size(t.pos,t.galley.size())))));
            area
        };
        let read = || match commands.try_recv().unwrap() {
            Command::ReadSecurityOverview { request } => request,
            _ => panic!(),
        };
        click_text(&mut app, &ctx, 0.3, title);
        let old = read();
        click_text(&mut app, &ctx, 0.6, lang.text("Закрыть", "Close"));
        click_text(&mut app, &ctx, 0.9, title);
        let now = read();
        assert_ne!(old, now);
        let reply = |request| {
            events
                .send(Event::SecurityOverview {
                    request,
                    overview: None,
                })
                .unwrap()
        };
        reply(now);
        frame(&mut app, &ctx, 1.1, vec![]);
        let at = rect(&frame(&mut app, &ctx, 1.2, vec![])).center();
        frame(
            &mut app,
            &ctx,
            1.3,
            vec![egui::Event::PointerMoved(at), press(at, true)],
        );
        let mut snapshot = app.ws.snapshot.clone();
        snapshot.settings.draft_idle_minutes = Some(5);
        events.send(Event::Snapshot(snapshot)).unwrap();
        let next = rect(&frame(&mut app, &ctx, 1.4, vec![press(at, false)]));
        assert!(!next.contains(at));
        assert!(
            commands.try_recv().is_err() && matches!(app.ws.security, SecurityState::Unavailable),
            "refresh moved before release"
        );
        let pos = rect(&frame(&mut app, &ctx, 1.5, vec![])).center();
        frame(
            &mut app,
            &ctx,
            1.6,
            vec![egui::Event::PointerMoved(pos), press(pos, true)],
        );
        frame(
            &mut app,
            &ctx,
            1.7,
            vec![press(pos, false), egui::Event::PointerMoved(at)],
        );
        let fresh = read();
        assert!(fresh != now && fresh != old);
        reply(old);
        let waiting = frame(&mut app, &ctx, 1.8, vec![]);
        assert!(matches!(app.ws.security,SecurityState::Loading(id) if id==fresh));
        assert!(
            has_text(&waiting, lang.text("Чтение сводки…", "Reading overview…"))
                && !has_text(&waiting, refresh)
        );
        reply(fresh);
        let done = frame(&mut app, &ctx, 1.9, vec![]);
        assert!(
            matches!(app.ws.security, SecurityState::Unavailable) && commands.try_recv().is_err()
        );
        assert!(has_text(
            &done,
            lang.text(
                "Сводка недоступна. Повторите запрос.",
                "Overview unavailable. Try again."
            )
        ));
    }
}

#[test]
fn compact_center_navigation_tracks_release_and_retries_busy() {
    use egui::accesskit::Role;
    use ptsr_model::command_queue::{self, Delivery};
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    for lang in [Language::En, Language::Ru] {
        for (slot, label) in [
            lang.text("Ключи серверов SSH", "SSH host keys"),
            lang.text("Сертификаты RDP", "RDP certificates"),
            lang.text("Черновики", "Drafts"),
        ]
        .into_iter()
        .enumerate()
        {
            let (tx, queue) = command_queue::channel(1);
            let (events, rx) = channel();
            let mut app = PtsrApp::new(tx, rx);
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            app.ws.snapshot.settings.language = lang;
            app.ws.snapshot.settings.draft_idle_minutes = None;
            let rect = |view: &FullOutput| {
                let mut nodes = view
                    .platform_output
                    .accesskit_update
                    .as_ref()
                    .unwrap()
                    .nodes
                    .iter()
                    .filter(|(_, n)| n.role() == Role::Button && n.label() == Some(label));
                let (_, n) = nodes.next().unwrap();
                assert!(nodes.next().is_none() && !n.is_disabled());
                let r = n.bounds().unwrap();
                assert!(view.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.job.text==label && !t.galley.elided && s.clip_rect.contains_rect(Rect::from_min_size(t.pos,t.galley.size())))));
                Rect::from_min_max(
                    Pos2::new(r.x0 as f32, r.y0 as f32),
                    Pos2::new(r.x1 as f32, r.y1 as f32),
                )
            };
            let marker = |app: &mut PtsrApp| app.ws.send(Command::AddFolder("barrier".into()));
            let drain = || {
                assert!(
                    matches!(queue.recv(),Delivery::Command(Command::AddFolder(s)) if s=="barrier")
                )
            };
            events
                .send(Event::Snapshot(app.ws.snapshot.clone()))
                .unwrap();
            frame(&mut app, &ctx, 0., vec![]);
            click_text(&mut app, &ctx, 0.3, lang.text("Безопасность…", "Security…"));
            assert!(!marker(&mut app));
            let Delivery::Command(Command::ReadSecurityOverview { request }) = queue.recv() else {
                panic!()
            };

            events
                .send(Event::SecurityOverview {
                    request,
                    overview: None,
                })
                .unwrap();
            frame(&mut app, &ctx, 0.5, vec![]);
            let at = rect(&frame(&mut app, &ctx, 0.6, vec![])).center();
            frame(
                &mut app,
                &ctx,
                0.7,
                vec![egui::Event::PointerMoved(at), press(at, true)],
            );
            let mut snapshot = app.ws.snapshot.clone();
            snapshot.settings.draft_idle_minutes = Some(5);
            events.send(Event::Snapshot(snapshot)).unwrap();
            let moved = rect(&frame(&mut app, &ctx, 0.8, vec![press(at, false)]));
            assert!(!moved.contains(at));
            assert!(marker(&mut app), "moved navigation accepted: {slot}");
            assert!(matches!(app.dialog, Some(Dialog::Security(_))));
            let click = |app: &mut PtsrApp, time: f64| {
                let pos = rect(&frame(app, &ctx, time, vec![])).center();
                frame(
                    app,
                    &ctx,
                    time + 0.1,
                    vec![egui::Event::PointerMoved(pos), press(pos, true)],
                );
                frame(
                    app,
                    &ctx,
                    time + 0.2,
                    vec![press(pos, false), egui::Event::PointerMoved(at)],
                );
            };
            events.send(Event::Notice("navigation".into())).unwrap();
            click(&mut app, 1.0);
            assert!(matches!(&app.dialog, Some(Dialog::Security(f)) if f.read_busy));
            assert_eq!(app.ws.notice, "navigation");
            drain();
            frame(&mut app, &ctx, 1.4, vec![]);
            assert!(marker(&mut app));
            drain();
            click(&mut app, 1.6);
            assert_eq!(app.ws.notice, "navigation");
            assert!(!marker(&mut app));
            let Delivery::Command(cmd) = queue.recv() else {
                panic!()
            };
            assert!(matches!(
                (slot, cmd),
                (0, Command::ListSshPins) | (1, Command::ListRdpPins) | (2, Command::ListDrafts)
            ));
            assert!(match &app.dialog {
                Some(Dialog::Trust(form)) => slot < 2 && form.ssh == (slot == 0),
                Some(Dialog::Drafts) => slot == 2,
                _ => false,
            });
            frame(&mut app, &ctx, 2., vec![]);
            assert!(marker(&mut app));
            drain();
        }
    }
}

#[test]
fn compact_center_busy_is_visible_outside_scroll_and_clears_on_retry() {
    use crate::state::{DraftList, SecurityState};
    use ptsr_model::command_queue::{self, Delivery};
    let small = Vec2::new(433., 280.);
    let screen = Rect::from_min_size(Pos2::ZERO, small);
    let press = |pos, pressed| egui::Event::PointerButton {
        pos,
        pressed,
        button: egui::PointerButton::Primary,
        modifiers: egui::Modifiers::NONE,
    };
    for lang in [Language::En, Language::Ru] {
        let close = lang.text("Закрыть", "Close");
        let busy = lang.text(
            "Служба занята. Повторите действие.",
            "Backend busy. Try again.",
        );
        for (slot, label) in [
            lang.text("Ключи серверов SSH", "SSH host keys"),
            lang.text("Сертификаты RDP", "RDP certificates"),
            lang.text("Черновики", "Drafts"),
            lang.text("Обновить", "Refresh"),
        ]
        .into_iter()
        .enumerate()
        {
            let (tx, q) = command_queue::channel(1);
            let (send, rx) = channel();
            let mut app = PtsrApp::new(tx, rx);
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            app.ws.snapshot.settings.language = lang;
            send.send(Event::Snapshot(app.ws.snapshot.clone())).unwrap();
            frame(&mut app, &ctx, 0., vec![]);
            click_text(&mut app, &ctx, 0.3, lang.text("Безопасность…", "Security…"));
            let Delivery::Command(Command::ReadSecurityOverview { request }) = q.recv() else {
                panic!()
            };
            send.send(Event::SecurityOverview {
                request,
                overview: None,
            })
            .unwrap();
            let mut time = 0.6;
            let mut step = |app: &mut PtsrApp, e| {
                time += 0.08;
                frame_at(app, &ctx, time, e, small)
            };
            let text = |v: &FullOutput, name: &str| {
                v.shapes.iter().find_map(|s| {
                    let Shape::Text(t) = &s.shape else {
                        return None;
                    };
                    let r = Rect::from_min_size(t.pos, t.galley.size());
                    (t.galley.job.text == name
                        && !t.galley.elided
                        && s.clip_rect.intersect(screen).contains_rect(r))
                    .then_some(r)
                })
            };
            let footer = |v: &FullOutput| {
                let row = text(v, close).unwrap();
                v.shapes.iter().any(|s|matches!(&s.shape,Shape::Text(t) if t.galley.job.text==busy && !t.galley.elided && {let r=Rect::from_min_size(t.pos,t.galley.size());r.left()>row.right() && (r.center().y-row.center().y).abs()<6. && s.clip_rect.intersect(screen).contains_rect(r)}))
            };
            let scroll=|app:&mut PtsrApp,dy,step:&mut dyn FnMut(&mut PtsrApp,Vec<egui::Event>)->FullOutput|{for _ in 0..8{step(app,vec![egui::Event::PointerMoved(Pos2::new(190.,110.)),egui::Event::MouseWheel{unit:egui::MouseWheelUnit::Line,delta:Vec2::new(0.,dy),phase:egui::TouchPhase::Move,modifiers:egui::Modifiers::NONE}]);}for _ in 0..8{step(app,vec![]);}step(app,vec![])};
            let mut v = scroll(&mut app, -4., &mut step);
            assert!(!footer(&v));
            send.send(Event::Notice("other operation".into())).unwrap();
            assert!(app.ws.send(Command::AddFolder("barrier".into())));
            let click=|app:&mut PtsrApp,v:&FullOutput,step:&mut dyn FnMut(&mut PtsrApp,Vec<egui::Event>)->FullOutput|{let at=text(v,label).unwrap_or_else(||panic!("not visible: {label}")).center();step(app,vec![egui::Event::PointerMoved(at)]);step(app,vec![press(at,true)]);step(app,vec![press(at,false)])};
            let rejected = click(&mut app, &v, &mut step);
            assert_eq!(app.ws.notice, "other operation");
            assert!(matches!(app.dialog, Some(Dialog::Security(_))));
            assert!(
                matches!(app.ws.security, SecurityState::Unavailable)
                    && !matches!(app.ws.drafts, DraftList::Loading)
            );
            assert!(footer(&rejected), "missing modal busy: {slot}");
            assert!(matches!(q.recv(),Delivery::Command(Command::AddFolder(x)) if x=="barrier"));

            let top = scroll(&mut app, 4., &mut step);
            assert!(footer(&top) && text(&top, label).is_none());
            v = scroll(&mut app, -4., &mut step);
            assert!(footer(&v));
            assert!(app.ws.send(Command::ListRdpPins));
            assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
            let retried = click(&mut app, &v, &mut step);
            assert!(!footer(&retried));
            assert_eq!(app.ws.notice, "other operation");
            assert!(!app.ws.send(Command::ListRdpPins));
            let Delivery::Command(cmd) = q.recv() else {
                panic!()
            };
            match (slot, cmd) {
                (0, Command::ListSshPins) | (1, Command::ListRdpPins) => {
                    assert!(matches!(&app.dialog,Some(Dialog::Trust(form)) if form.ssh==(slot==0)))
                }
                (2, Command::ListDrafts) => assert!(matches!(app.dialog, Some(Dialog::Drafts))),
                (3, Command::ReadSecurityOverview { request: second }) => assert!(
                    request != second
                        && matches!(app.ws.security,SecurityState::Loading(id) if id==second)
                ),
                _ => panic!("wrong retry"),
            }
        }
    }
}

#[test]
fn compact_center_first_busy_is_scoped_to_one_opening() {
    use crate::state::SecurityState;
    use ptsr_model::command_queue::{self, Delivery};
    for lang in [Language::En, Language::Ru] {
        let title = lang.text("Безопасность…", "Security…");
        let busy = lang.text(
            "Служба занята. Повторите действие.",
            "Backend busy. Try again.",
        );
        let close = lang.text("Закрыть", "Close");
        let small = Vec2::new(433., 280.);
        let in_modal = |v: &FullOutput| {
            let rect = |name: &str| {
                v.shapes.iter().find_map(|s| {
                    let Shape::Text(t) = &s.shape else {
                        return None;
                    };
                    let r = Rect::from_min_size(t.pos, t.galley.size());
                    (t.galley.job.text == name
                        && !t.galley.elided
                        && s.clip_rect
                            .intersect(Rect::from_min_size(Pos2::ZERO, small))
                            .contains_rect(r))
                    .then_some(r)
                })
            };
            let button = rect(close).expect("close visible");
            rect(busy).is_some_and(|r| {
                r.left() > button.right() && (r.center().y - button.center().y).abs() < 6.
            })
        };
        for disconnect in [true, false] {
            let (tx, q) = command_queue::channel(1);
            let (send, rx) = channel();
            let mut app = PtsrApp::new(tx, rx);
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            app.ws.snapshot.settings.language = lang;
            send.send(Event::Snapshot(app.ws.snapshot.clone())).unwrap();
            frame(&mut app, &ctx, 0., vec![]);
            send.send(Event::Notice("other operation".into())).unwrap();
            assert!(app.ws.send(Command::AddFolder("opening".into())));
            click_text(&mut app, &ctx, 0.3, title);
            assert!(matches!(q.recv(),Delivery::Command(Command::AddFolder(s)) if s=="opening"));
            assert_eq!(app.ws.notice, "other operation");
            assert!(matches!(app.ws.security, SecurityState::Unavailable));

            let compact = frame_at(&mut app, &ctx, 0.6, vec![], small);
            assert!(in_modal(&compact), "first opening lacks busy feedback");
            assert!(app.ws.send(Command::ListRdpPins));
            if disconnect {
                drop(send);
                let lost = frame_at(&mut app, &ctx, 0.7, vec![], small);
                assert!(app.ws.offline && app.dialog.is_none() && !has_text(&lost, busy));
                continue;
            }
            assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
            frame(&mut app, &ctx, 0.7, vec![]);
            click_text(&mut app, &ctx, 1., close);
            assert!(app.dialog.is_none());
            click_text(&mut app, &ctx, 1.4, title);
            let SecurityState::Loading(request) = app.ws.security else {
                panic!("reopen not loading")
            };
            assert!(
                matches!(q.recv(),Delivery::Command(Command::ReadSecurityOverview{request:id}) if id==request)
            );
            assert!(!in_modal(&frame_at(&mut app, &ctx, 1.7, vec![], small)));
            send.send(Event::SecurityOverview {
                request,
                overview: None,
            })
            .unwrap();
            assert!(!in_modal(&frame_at(&mut app, &ctx, 1.8, vec![], small)));
            assert!(matches!(app.ws.security, SecurityState::Unavailable));
            assert!(app.ws.send(Command::ListRdpPins));
            assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
        }
    }
}

#[test]
fn compact_center_retry_preserves_other_notices() {
    use crate::state::SecurityState;
    use ptsr_model::command_queue::{self, Delivery};
    for lang in [Language::En, Language::Ru] {
        let title = lang.text("Безопасность…", "Security…");
        let close = lang.text("Закрыть", "Close");
        let busy = lang.text(
            "Служба занята. Повторите действие.",
            "Backend busy. Try again.",
        );
        for (prior, later) in [
            ("", None),
            ("unrelated", None),
            ("", Some("newer")),
            ("", Some(busy)),
        ] {
            let (tx, q) = command_queue::channel(1);
            let (send, rx) = channel();
            let mut app = PtsrApp::new(tx, rx);
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            app.ws.snapshot.settings.language = lang;
            send.send(Event::Snapshot(app.ws.snapshot.clone())).unwrap();
            send.send(Event::Notice(prior.into())).unwrap();
            frame(&mut app, &ctx, 0., vec![]);
            assert!(app.ws.send(Command::AddFolder("marker".into())));
            click_text(&mut app, &ctx, 0.3, title);
            assert!(matches!(q.recv(),Delivery::Command(Command::AddFolder(s)) if s=="marker"));
            assert!(matches!(&app.dialog,Some(Dialog::Security(form)) if form.read_busy));
            click_text(&mut app, &ctx, 0.7, close);
            if let Some(message) = later {
                send.send(Event::Notice(message.into())).unwrap();
            }
            frame(&mut app, &ctx, 1., vec![]);
            click_text(&mut app, &ctx, 1.4, title);
            let SecurityState::Loading(request) = app.ws.security else {
                panic!("reopen not loading")
            };
            assert!(
                matches!(q.recv(),Delivery::Command(Command::ReadSecurityOverview{request:id}) if id==request)
            );
            let expected = later.unwrap_or(prior);
            assert_eq!(app.ws.notice, expected, "stale center busy after retry");
            send.send(Event::SecurityOverview {
                request,
                overview: None,
            })
            .unwrap();
            frame(&mut app, &ctx, 1.8, vec![]);
            click_text(&mut app, &ctx, 2., close);
            assert!(app.dialog.is_none());
            let shot = frame(&mut app, &ctx, 2.4, vec![]);
            assert_eq!(app.ws.notice, expected);
            assert_eq!(has_text(&shot, busy), expected == busy);
            if !expected.is_empty() {
                assert!(has_text(&shot, expected));
            }
            assert!(app.ws.send(Command::ListRdpPins));
            assert!(!app.ws.send(Command::ListSshPins));
            assert_eq!(app.ws.notice, busy);
            assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
        }
    }
}

#[test]
fn compact_center_busy_follows_language_and_ignores_old_overview() {
    use crate::state::SecurityState;
    use ptsr_model::command_queue::{self, Delivery};
    let busy = |lang: Language| {
        lang.text(
            "Служба занята. Повторите действие.",
            "Backend busy. Try again.",
        )
    };
    for (from, to) in [(Language::En, Language::Ru), (Language::Ru, Language::En)] {
        for ssh in [true, false] {
            let (tx, q) = command_queue::channel(1);
            let (send, rx) = channel();
            let mut app = PtsrApp::new(tx, rx);
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            app.ws.snapshot.settings.language = from;
            send.send(Event::Snapshot(app.ws.snapshot.clone())).unwrap();
            frame(&mut app, &ctx, 0., vec![]);
            let title = from.text("Безопасность…", "Security…");
            click_text(&mut app, &ctx, 0.3, title);
            let Delivery::Command(Command::ReadSecurityOverview { request }) = q.recv() else {
                panic!()
            };
            click_text(&mut app, &ctx, 0.7, from.text("Закрыть", "Close"));
            send.send(Event::Notice("other operation".into())).unwrap();
            assert!(app.ws.send(Command::AddFolder("held".into())));
            click_text(&mut app, &ctx, 1.1, title);
            let small = Vec2::new(433., 280.);
            let first = frame_at(&mut app, &ctx, 1.4, vec![], small);
            assert!(has_text(&first, busy(from)));
            let mut next = app.ws.snapshot.clone();
            next.settings.language = to;
            send.send(Event::Snapshot(next)).unwrap();
            let switched = frame_at(&mut app, &ctx, 1.5, vec![], small);
            assert!(!has_text(&switched, busy(from)));
            let visible=switched.shapes.iter().any(|s| matches!(&s.shape, Shape::Text(t) if t.galley.job.text==busy(to) && !t.galley.elided && s.clip_rect.intersect(Rect::from_min_size(Pos2::ZERO,small)).contains_rect(Rect::from_min_size(t.pos,t.galley.size()))));
            assert!(visible, "translated busy clipped");
            assert!(matches!(q.recv(),Delivery::Command(Command::AddFolder(x)) if x=="held"));
            let label = if ssh {
                to.text("Ключи серверов SSH", "SSH host keys")
            } else {
                to.text("Сертификаты RDP", "RDP certificates")
            };
            frame(&mut app, &ctx, 1.7, vec![]);
            let at = crate::app::tests::label(&frame(&mut app, &ctx, 1.8, vec![]), label);
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            frame(&mut app, &ctx, 1.9, vec![egui::Event::PointerMoved(at)]);
            frame(&mut app, &ctx, 2., vec![press(true)]);
            send.send(Event::SecurityOverview {
                request,
                overview: Some(ptsr_model::SecurityOverview {
                    ssh_pins: 7,
                    rdp_pins: 8,
                    drives: Default::default(),
                    to_remote: 0,
                    to_local: 0,
                    drafts_used: Some(1),
                }),
            })
            .unwrap();
            let release = frame(&mut app, &ctx, 2.1, vec![press(false)]);
            assert!(
                matches!(app.ws.security, SecurityState::Unavailable),
                "stale overview accepted"
            );
            assert!(matches!(&app.dialog,Some(Dialog::Trust(form)) if form.ssh==ssh));
            assert!(
                !has_text(&release, busy(to)),
                "busy retained on list transition"
            );
            assert!(matches!(
                (ssh, q.recv()),
                (true, Delivery::Command(Command::ListSshPins))
                    | (false, Delivery::Command(Command::ListRdpPins))
            ));
            let list = frame(&mut app, &ctx, 2.2, vec![]);
            assert!(!has_text(&list, busy(from)) && !has_text(&list, busy(to)));
            assert_eq!(app.ws.notice, "other operation");
            assert!(app.ws.send(Command::ListRdpPins));
            assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
        }
    }
}

#[test]
fn compact_center_change_language_during_list_press() {
    use ptsr_model::command_queue::{self, Delivery};
    let titles = |lang: Language| {
        [
            lang.text("Ключи серверов SSH", "SSH host keys"),
            lang.text("Сертификаты RDP", "RDP certificates"),
            lang.text("Черновики", "Drafts"),
        ]
    };
    let rects = |view: &FullOutput, lang| {
        titles(lang).map(|name| {
            view.shapes
                .iter()
                .find_map(|s| {
                    let Shape::Text(t) = &s.shape else {
                        return None;
                    };
                    let r = Rect::from_min_size(t.pos, t.galley.size());
                    (t.galley.job.text == name && !t.galley.elided && s.clip_rect.contains_rect(r))
                        .then_some(r)
                })
                .unwrap()
        })
    };
    for (from, to) in [(Language::En, Language::Ru), (Language::Ru, Language::En)] {
        for i in [0, 1] {
            let (tx, q) = command_queue::channel(1);
            let (send, rx) = channel();
            let mut app = PtsrApp::new(tx, rx);
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let switch = |app: &PtsrApp, lang| {
                let mut snap = app.ws.snapshot.clone();
                snap.settings.language = lang;
                send.send(Event::Snapshot(snap)).unwrap();
            };
            switch(&app, from);
            frame(&mut app, &ctx, 0., vec![]);
            assert!(app.ws.send(Command::ListRdpPins));
            click_text(&mut app, &ctx, 0.3, from.text("Безопасность…", "Security…"));
            assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
            let positions = |app: &mut PtsrApp, t: f64, lang| {
                switch(app, lang);
                frame(app, &ctx, t, vec![]);
                rects(&frame(app, &ctx, t + 0.1, vec![]), lang)
            };
            let after = positions(&mut app, 0.6, to);
            let before = positions(&mut app, 1., from);
            let (src, dst) = if from == Language::En {
                (i + 1, i)
            } else {
                (i, i + 1)
            };
            let overlap = before[src].intersect(after[dst]);
            assert!(overlap.is_positive(), "no overlap {before:?} -> {after:?}");
            let at = overlap.center();
            let press = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(&mut app, &ctx, 1.3, vec![egui::Event::PointerMoved(at)]);
            frame(&mut app, &ctx, 1.4, vec![press(true)]);
            switch(&app, to);
            let release = frame(&mut app, &ctx, 1.5, vec![press(false)]);
            assert!(
                matches!(app.dialog, Some(Dialog::Security(_))),
                "list moved before release"
            );
            assert!(rects(&release, to)[dst].contains(at));
            assert!(has_text(
                &release,
                to.text(
                    "Служба занята. Повторите действие.",
                    "Backend busy. Try again."
                )
            ));
            assert!(app.ws.send(Command::ListRdpPins));
            assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
            click_text(&mut app, &ctx, 2., titles(to)[dst]);
            assert!(!app.ws.send(Command::ListRdpPins));
            assert!(matches!(
                (dst, q.recv()),
                (0, Delivery::Command(Command::ListSshPins))
                    | (1, Delivery::Command(Command::ListRdpPins))
                    | (2, Delivery::Command(Command::ListDrafts))
            ));
        }
    }
}

#[test]
fn compact_center_current_overview_during_close_press() {
    for (from, to) in [(Language::En, Language::Ru), (Language::Ru, Language::En)] {
        let mut destination = None;
        for ssh in [false, true] {
            let (mut app, events, commands) = fixture();
            let ctx = egui::Context::default();
            frame(&mut app, &ctx, 0., vec![]);
            let mut book = app.ws.snapshot.clone();
            let mut p = book.profiles[0].clone();
            p.id = "rdp-current".into();
            p.protocol = Protocol::Rdp;
            p.rdp_options.clipboard.to_remote = true;
            p.rdp_options.clipboard.to_local = true;
            book.settings.language = from;
            book.profiles.push(p);
            events.send(Event::Snapshot(book.clone())).unwrap();
            frame(&mut app, &ctx, 0.1, vec![]);
            click_text(&mut app, &ctx, 0.4, from.text("Безопасность…", "Security…"));
            let Command::ReadSecurityOverview { request } = commands.try_recv().unwrap() else {
                panic!("overview")
            };
            let pending = frame(&mut app, &ctx, 0.6, vec![]);
            assert!(has_text(
                &pending,
                from.text("Чтение сводки…", "Reading overview…")
            ));
            let at = label(&pending, from.text("Закрыть", "Close"));
            let edge = |pressed, pos| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(&mut app, &ctx, 0.7, vec![egui::Event::PointerMoved(at)]);
            frame(&mut app, &ctx, 0.8, vec![edge(true, at)]);
            book.settings.language = to;
            events.send(Event::Snapshot(book)).unwrap();
            events
                .send(Event::SecurityOverview {
                    request,
                    overview: Some(ptsr_model::SecurityOverview {
                        ssh_pins: 7,
                        rdp_pins: 3,
                        drives: Default::default(),
                        to_remote: 1,
                        to_local: 1,
                        drafts_used: Some(2),
                    }),
                })
                .unwrap();
            let drop_at = destination.unwrap_or(at - egui::vec2(0., 100.));
            let released = frame(
                &mut app,
                &ctx,
                0.9,
                vec![egui::Event::PointerMoved(drop_at), edge(false, drop_at)],
            );
            assert!(
                matches!(app.dialog, Some(Dialog::Security(_))),
                "overview moved navigation"
            );
            let disable = to.text("Отключить обмен текстом…", "Disable text sharing…");
            let confirm = to.text("Подтвердить отключение", "Confirm disabling");
            let point = label(&released, disable);
            if ssh {
                assert_eq!(point, drop_at);
            } else {
                destination = Some(point);
            }
            for view in [released, frame(&mut app, &ctx, 1., vec![])] {
                assert!(
                    has_text(&view, to.text("Ключи SSH: 7", "SSH keys: 7")),
                    "current counts"
                );
                assert!(!has_text(&view, confirm));
                assert!(commands.try_recv().is_err());
            }
            click_text(&mut app, &ctx, 1.4, disable);
            let ask = frame(&mut app, &ctx, 1.6, vec![]);
            label(&ask, confirm);
            assert!(commands.try_recv().is_err());
            click_text(&mut app, &ctx, 2., to.text("Отмена", "Cancel"));
            let cancelled = frame(&mut app, &ctx, 2.2, vec![]);
            assert!(!has_text(&cancelled, confirm), "explicit cancel");
            label(&cancelled, disable);
            assert!(
                app.ws
                    .snapshot
                    .profiles
                    .last()
                    .unwrap()
                    .rdp_options
                    .clipboard
                    .to_remote
            );
            assert!(
                app.ws
                    .snapshot
                    .profiles
                    .last()
                    .unwrap()
                    .rdp_options
                    .clipboard
                    .to_local
            );
            assert!(commands.try_recv().is_err());
            click_text(
                &mut app,
                &ctx,
                2.6,
                if ssh {
                    to.text("Ключи серверов SSH", "SSH host keys")
                } else {
                    to.text("Сертификаты RDP", "RDP certificates")
                },
            );
            assert!(matches!(
                (ssh, commands.try_recv()),
                (true, Ok(Command::ListSshPins)) | (false, Ok(Command::ListRdpPins))
            ));
            assert!(commands.try_recv().is_err());
        }
    }
}

#[test]
fn compact_center_drive_cancel_across_language_change() {
    for (from, to) in [(Language::En, Language::Ru), (Language::Ru, Language::En)] {
        let mut destination = None;
        for measure in [true, false] {
            let (mut app, events, commands) = fixture();
            let ctx = egui::Context::default();
            frame(&mut app, &ctx, 0., vec![]);
            let mut book = app.ws.snapshot.clone();
            book.settings.language = from;
            events.send(Event::Snapshot(book.clone())).unwrap();
            frame(&mut app, &ctx, 0.1, vec![]);
            click_text(&mut app, &ctx, 0.4, from.text("Безопасность…", "Security…"));
            let Command::ReadSecurityOverview { request } = commands.try_recv().unwrap() else {
                panic!("overview")
            };
            let drives = ptsr_model::DriveOverview {
                writable: 1,
                read_only: 2,
                files: 3,
                ..Default::default()
            };
            events
                .send(Event::SecurityOverview {
                    request,
                    overview: Some(ptsr_model::SecurityOverview {
                        ssh_pins: 7,
                        rdp_pins: 3,
                        drives: drives.clone(),
                        to_remote: 0,
                        to_local: 0,
                        drafts_used: Some(2),
                    }),
                })
                .unwrap();
            frame(&mut app, &ctx, 0.6, vec![]);
            let revoke = |lang: Language| {
                lang.text(
                    "Отозвать доступ к файлам и папкам…",
                    "Revoke file and folder access…",
                )
            };
            let confirm = |lang: Language| lang.text("Подтвердить отзыв", "Confirm revocation");
            click_text(&mut app, &ctx, 1., revoke(from));
            let pending = frame(&mut app, &ctx, 1.2, vec![]);
            let at = label(&pending, from.text("Отмена", "Cancel"));
            let before = label(&pending, confirm(from));
            let edge = |pressed, pos| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(&mut app, &ctx, 1.3, vec![egui::Event::PointerMoved(at)]);
            frame(&mut app, &ctx, 1.4, vec![edge(true, at)]);
            book.settings.language = to;
            events.send(Event::Snapshot(book)).unwrap();
            let end = destination.unwrap_or(before);
            let released = frame(
                &mut app,
                &ctx,
                1.5,
                vec![egui::Event::PointerMoved(end), edge(false, end)],
            );
            let target = label(&released, confirm(to));
            assert_ne!(before, target);
            assert!(commands.try_recv().is_err(), "revocation without consent");
            if measure {
                destination = Some(target);
                continue;
            }
            assert_eq!(end, target);
            let after = frame(&mut app, &ctx, 1.6, vec![]);
            label(&after, confirm(to));
            assert!(commands.try_recv().is_err());
            click_text(&mut app, &ctx, 2., to.text("Отмена", "Cancel"));
            let cancelled = frame(&mut app, &ctx, 2.2, vec![]);
            assert!(
                !has_text(&cancelled, confirm(to)),
                "cancel did not disarm drives"
            );
            label(&cancelled, revoke(to));
            click_text(&mut app, &ctx, 2.6, revoke(to));
            label(&frame(&mut app, &ctx, 2.8, vec![]), confirm(to));
            assert!(commands.try_recv().is_err());
            click_text(&mut app, &ctx, 3.2, confirm(to));
            let Command::RevokeRdpDrives {
                request: new,
                expected,
            } = commands.try_recv().unwrap()
            else {
                panic!("wrong command")
            };
            assert_ne!(request, new);
            assert_eq!(
                (expected.writable, expected.read_only, expected.files),
                (1, 2, 3)
            );
            assert!(std::sync::Arc::ptr_eq(&drives.revision, &expected.revision));
            frame(&mut app, &ctx, 3.3, vec![]);
            assert!(commands.try_recv().is_err());
        }
    }
}

#[test]
fn compact_center_drive_reopen_ignores_old_save() {
    for lang in [Language::En, Language::Ru] {
        for early in [false, true] {
            for saved in [true, false] {
                let (mut app, events, commands) = fixture();
                let ctx = egui::Context::default();
                frame(&mut app, &ctx, 0., vec![]);
                let mut book = app.ws.snapshot.clone();
                book.settings.language = lang;
                events.send(Event::Snapshot(book)).unwrap();
                frame(&mut app, &ctx, 0.1, vec![]);
                let open = |app: &mut PtsrApp, t| {
                    click_text(app, &ctx, t, lang.text("Безопасность…", "Security…"));
                    let Command::ReadSecurityOverview { request } = commands.try_recv().unwrap()
                    else {
                        panic!("overview")
                    };
                    assert!(commands.try_recv().is_err());
                    request
                };
                let show = |app: &mut PtsrApp, request, drives: &ptsr_model::DriveOverview, t| {
                    events
                        .send(Event::SecurityOverview {
                            request,
                            overview: Some(ptsr_model::SecurityOverview {
                                ssh_pins: 7,
                                rdp_pins: 3,
                                drives: drives.clone(),
                                to_remote: 0,
                                to_local: 0,
                                drafts_used: Some(2),
                            }),
                        })
                        .unwrap();
                    frame(app, &ctx, t, vec![]);
                };
                let saving = lang.text("Сохранение…", "Saving…");
                let revoke = |app: &mut PtsrApp, drives: &ptsr_model::DriveOverview, t: f64| {
                    let out = frame(app, &ctx, t, vec![]);
                    for (caption, count) in [
                        (
                            lang.text("Папки с записью:", "Writable folders:"),
                            drives.writable,
                        ),
                        (
                            lang.text("Папки только для чтения:", "Read-only folders:"),
                            drives.read_only,
                        ),
                        (lang.text("Отдельные файлы:", "Single files:"), drives.files),
                    ] {
                        label(&out, &format!("{caption} {count}"));
                    }
                    click_text(
                        app,
                        &ctx,
                        t + 0.4,
                        lang.text(
                            "Отозвать доступ к файлам и папкам…",
                            "Revoke file and folder access…",
                        ),
                    );
                    assert!(commands.try_recv().is_err());
                    click_text(
                        app,
                        &ctx,
                        t + 0.8,
                        lang.text("Подтвердить отзыв", "Confirm revocation"),
                    );
                    let Command::RevokeRdpDrives { request, expected } =
                        commands.try_recv().unwrap()
                    else {
                        panic!("revoke")
                    };
                    assert_eq!(
                        (expected.writable, expected.read_only, expected.files),
                        (drives.writable, drives.read_only, drives.files)
                    );
                    assert!(
                        std::sync::Arc::ptr_eq(&expected.revision, &drives.revision),
                        "wrong drive revision"
                    );
                    label(&frame(app, &ctx, t + 1., vec![]), saving);
                    assert!(commands.try_recv().is_err());
                    request
                };
                let a = ptsr_model::DriveOverview {
                    writable: 1,
                    read_only: 2,
                    files: 3,
                    ..Default::default()
                };
                let b = ptsr_model::DriveOverview {
                    writable: 3,
                    read_only: 1,
                    files: 2,
                    ..Default::default()
                };
                assert!(!std::sync::Arc::ptr_eq(&a.revision, &b.revision));
                let first = open(&mut app, 0.4);
                show(&mut app, first, &a, 0.6);
                let old = revoke(&mut app, &a, 0.8);
                click_text(&mut app, &ctx, 2.2, lang.text("Закрыть", "Close"));
                assert!(app.dialog.is_none() && commands.try_recv().is_err());
                let second = open(&mut app, 2.7);
                assert_ne!(first, second);
                if !early {
                    show(&mut app, second, &b, 2.9);
                }
                events
                    .send(Event::RdpDrivesRevoked {
                        request: old,
                        saved,
                    })
                    .unwrap();
                let late = frame(&mut app, &ctx, 3., vec![]);
                if early {
                    label(&late, lang.text("Чтение сводки…", "Reading overview…"));
                    show(&mut app, second, &b, 3.2);
                } else {
                    label(
                        &late,
                        lang.text("Папки с записью: 3", "Writable folders: 3"),
                    );
                }
                assert!(commands.try_recv().is_err());
                let fresh = revoke(&mut app, &b, 3.4);
                assert_ne!(fresh, old);
                events
                    .send(Event::RdpDrivesRevoked {
                        request: old,
                        saved,
                    })
                    .unwrap();
                assert!(
                    has_text(&frame(&mut app, &ctx, 4.6, vec![]), saving),
                    "late save consumed retry"
                );
                events
                    .send(Event::RdpDrivesRevoked {
                        request: fresh,
                        saved: !saved,
                    })
                    .unwrap();
                let final_frame = frame(&mut app, &ctx, 4.8, vec![]);
                label(
                    &final_frame,
                    if saved {
                        lang.text(
                            "Не удалось сохранить. Обновите сводку и проверьте профили.",
                            "Could not save. Refresh the overview and check the profiles.",
                        )
                    } else {
                        lang.text(
                            "Сохранённые разрешения на файлы и папки RDP отозваны.",
                            "Saved RDP file and folder permissions revoked.",
                        )
                    },
                );
                assert!(commands.try_recv().is_err());
            }
        }
    }
}

#[test]
fn compact_center_drive_busy_requires_new_consent() {
    use crate::state::SecurityState;
    use ptsr_model::command_queue::{self, Delivery};
    for lang in [Language::En, Language::Ru] {
        let (tx, q) = command_queue::channel(1);
        let (send, rx) = channel();
        let mut app = PtsrApp::new(tx, rx);
        let ctx = egui::Context::default();
        app.ws.snapshot.settings.language = lang;
        send.send(Event::Snapshot(app.ws.snapshot.clone())).unwrap();
        frame(&mut app, &ctx, 0., vec![]);
        let barrier = |app: &mut PtsrApp| {
            assert!(app.ws.send(Command::ListRdpPins), "implicit retry");
            assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
        };
        let read = |app: &mut PtsrApp, t, title| {
            click_text(app, &ctx, t, title);
            let Delivery::Command(Command::ReadSecurityOverview { request }) = q.recv() else {
                panic!("read")
            };
            request
        };
        let overview = |request, drives| {
            send.send(Event::SecurityOverview {
                request,
                overview: Some(ptsr_model::SecurityOverview {
                    ssh_pins: 7,
                    rdp_pins: 3,
                    drives,
                    to_local: 0,
                    to_remote: 0,
                    drafts_used: Some(2),
                }),
            })
            .unwrap()
        };
        let revoke = lang.text(
            "Отозвать доступ к файлам и папкам…",
            "Revoke file and folder access…",
        );
        let confirm = lang.text("Подтвердить отзыв", "Confirm revocation");
        let refresh = lang.text("Обновить", "Refresh");
        let a = ptsr_model::DriveOverview {
            writable: 1,
            read_only: 2,
            files: 3,
            ..Default::default()
        };
        let b = ptsr_model::DriveOverview {
            writable: 3,
            read_only: 1,
            files: 2,
            ..Default::default()
        };
        assert!(!std::sync::Arc::ptr_eq(&a.revision, &b.revision));
        let mut req = read(&mut app, 0.3, lang.text("Безопасность…", "Security…"));
        for start in [0.6, 2.6] {
            overview(req, a.clone());
            frame(&mut app, &ctx, start, vec![]);
            click_text(&mut app, &ctx, start + 0.3, revoke);
            assert!(app.ws.send(Command::ListSshPins));
            click_text(&mut app, &ctx, start + 0.7, confirm);
            assert!(
                matches!(app.ws.security, SecurityState::Refused),
                "busy must abandon consent"
            );
            assert!(matches!(q.recv(), Delivery::Command(Command::ListSshPins)));
            for i in 0..3 {
                let out = frame(&mut app, &ctx, start + 1. + f64::from(i) * 0.1, vec![]);
                label(
                    &out,
                    lang.text(
                        "Не удалось сохранить. Обновите сводку и проверьте профили.",
                        "Could not save. Refresh the overview and check the profiles.",
                    ),
                );
                assert!(!has_text(&out, confirm));
                barrier(&mut app);
            }
            let old = req;
            req = read(&mut app, start + 1.6, refresh);
            assert_ne!(old, req);
            overview(old, a.clone());
            label(
                &frame(&mut app, &ctx, start + 1.8, vec![]),
                lang.text("Чтение сводки…", "Reading overview…"),
            );
            barrier(&mut app);
        }
        overview(req, b.clone());
        let latest = frame(&mut app, &ctx, 4.6, vec![]);
        for text in [
            lang.text("Папки с записью: 3", "Writable folders: 3"),
            lang.text("Папки только для чтения: 1", "Read-only folders: 1"),
            lang.text("Отдельные файлы: 2", "Single files: 2"),
        ] {
            label(&latest, text);
        }
        assert!(!has_text(&latest, confirm));
        barrier(&mut app);
        click_text(&mut app, &ctx, 5., revoke);
        barrier(&mut app);
        click_text(&mut app, &ctx, 5.4, confirm);
        let Delivery::Command(Command::RevokeRdpDrives { request, expected }) = q.recv() else {
            panic!("retry")
        };
        assert!(
            std::sync::Arc::ptr_eq(&expected.revision, &b.revision),
            "retry revision"
        );
        assert_eq!(
            (expected.writable, expected.read_only, expected.files),
            (3, 1, 2)
        );
        assert!(matches!(app.ws.security,SecurityState::Saving(r) if r==request));
        send.send(Event::RdpDrivesRevoked {
            request,
            saved: true,
        })
        .unwrap();
        label(
            &frame(&mut app, &ctx, 5.7, vec![]),
            lang.text(
                "Сохранённые разрешения на файлы и папки RDP отозваны.",
                "Saved RDP file and folder permissions revoked.",
            ),
        );
        barrier(&mut app);
    }
}

#[test]
fn compact_center_drive_disconnect_abandons_confirmation() {
    use crate::state::SecurityState;
    use ptsr_model::command_queue::{self, Delivery};
    for lang in [Language::En, Language::Ru] {
        for admitted in [false, true] {
            let (tx, q) = command_queue::channel(1);
            let (send, rx) = channel();
            let mut app = PtsrApp::new(tx, rx);
            let ctx = egui::Context::default();
            app.ws.snapshot.settings.language = lang;
            send.send(Event::Snapshot(app.ws.snapshot.clone())).unwrap();
            frame(&mut app, &ctx, 0., vec![]);
            let read = |app: &mut PtsrApp, t, title| {
                click_text(app, &ctx, t, title);
                let Delivery::Command(Command::ReadSecurityOverview { request }) = q.recv() else {
                    panic!("read")
                };
                request
            };
            let overview = |request, drives| {
                send.send(Event::SecurityOverview {
                    request,
                    overview: Some(ptsr_model::SecurityOverview {
                        ssh_pins: 7,
                        rdp_pins: 3,
                        drives,
                        to_local: 0,
                        to_remote: 0,
                        drafts_used: Some(2),
                    }),
                })
                .unwrap()
            };
            let revoke = lang.text(
                "Отозвать доступ к файлам и папкам…",
                "Revoke file and folder access…",
            );
            let confirm = lang.text("Подтвердить отзыв", "Confirm revocation");
            let refresh = lang.text("Обновить", "Refresh");
            let a = ptsr_model::DriveOverview {
                writable: 1,
                read_only: 2,
                files: 3,
                ..Default::default()
            };
            let req = read(&mut app, 0.3, lang.text("Безопасность…", "Security…"));
            overview(req, a.clone());
            frame(&mut app, &ctx, 0.6, vec![]);
            click_text(&mut app, &ctx, 0.9, revoke);
            assert!(app.ws.send(Command::ListSshPins));
            click_text(&mut app, &ctx, 1.3, confirm);
            assert!(matches!(app.ws.security, SecurityState::Refused));
            assert!(!app.ws.offline);
            assert!(matches!(q.recv(), Delivery::Command(Command::ListSshPins)));
            let next = read(&mut app, 1.7, refresh);
            assert_ne!(next, req);
            overview(next, a.clone());
            frame(&mut app, &ctx, 2., vec![]);
            click_text(&mut app, &ctx, 2.3, revoke);
            if admitted {
                click_text(&mut app, &ctx, 2.7, confirm);
                let Delivery::Command(Command::RevokeRdpDrives { request, expected }) = q.recv()
                else {
                    panic!("revoke")
                };
                assert!(std::sync::Arc::ptr_eq(&expected.revision, &a.revision));
                assert!(matches!(app.ws.security,SecurityState::Saving(r) if r==request));
                drop(send);
            } else {
                drop(q);
                click_text(&mut app, &ctx, 2.7, confirm);
                send.send(Event::RdpDrivesRevoked {
                    request: req,
                    saved: true,
                })
                .unwrap();
                overview(next, a.clone());
            }
            for i in 0..3 {
                let out = frame(&mut app, &ctx, 3. + f64::from(i) * 0.1, vec![]);
                assert!(app.ws.offline && app.dialog.is_none());
                assert!(
                    matches!(app.ws.security, SecurityState::Unavailable),
                    "stale operation after disconnect: admitted={admitted}"
                );
                label(
                    &out,
                    lang.text("Служба отключена.", "Backend disconnected."),
                );
                for text in [
                    revoke,
                    confirm,
                    refresh,
                    lang.text(
                        "Сохранённые разрешения на файлы и папки RDP отозваны.",
                        "Saved RDP file and folder permissions revoked.",
                    ),
                    lang.text(
                        "Не удалось сохранить. Обновите сводку и проверьте профили.",
                        "Could not save. Refresh the overview and check the profiles.",
                    ),
                ] {
                    assert!(!has_text(&out, text), "stale action {text}");
                }
            }
        }
    }
}

#[test]
fn compact_center_text_loss_during_read_or_reconfirmation() {
    use crate::state::SecurityState;
    use ptsr_model::command_queue::{self, Delivery};
    #[derive(Copy, Clone, Debug)]
    enum Loss {
        Read,
        Refresh,
        Consent,
        Submit,
        Pending,
        Reply,
    }
    for lang in [Language::En, Language::Ru] {
        for loss in [
            Loss::Read,
            Loss::Refresh,
            Loss::Consent,
            Loss::Submit,
            Loss::Pending,
            Loss::Reply,
        ] {
            let (mut seed, _events, _commands) = fixture();
            seed.ws.poll();
            let mut book = seed.ws.snapshot.clone();
            book.settings.language = lang;
            let mut target = book.profiles[0].clone();
            target.protocol = Protocol::Rdp;
            target.id = "synthetic-rdp".into();
            target.rdp_options.clipboard.to_remote = true;
            target.rdp_options.clipboard.to_local = false;
            book.profiles.push(target.clone());
            let (tx, q) = command_queue::channel(1);
            let (send, rx) = channel();
            let mut app = PtsrApp::new(tx, rx);
            let ctx = egui::Context::default();
            send.send(Event::Snapshot(book.clone())).unwrap();
            frame(&mut app, &ctx, 0., vec![]);
            let revoke = lang.text("Отключить обмен текстом…", "Disable text sharing…");
            let confirm = lang.text("Подтвердить отключение", "Confirm disabling");
            let refresh = lang.text("Обновить", "Refresh");
            let reading = lang.text("Чтение сводки…", "Reading overview…");
            let read = |app: &mut PtsrApp, t, title| {
                click_text(app, &ctx, t, title);
                let Delivery::Command(Command::ReadSecurityOverview { request }) = q.recv() else {
                    panic!("read")
                };
                assert!(matches!(app.ws.security,SecurityState::Loading(r) if r==request));
                request
            };
            let overview = |request| Event::SecurityOverview {
                request,
                overview: Some(ptsr_model::SecurityOverview {
                    ssh_pins: 7,
                    rdp_pins: 3,
                    drives: Default::default(),
                    to_local: 0,
                    to_remote: 1,
                    drafts_used: None,
                }),
            };
            let first = read(&mut app, 0.3, lang.text("Безопасность…", "Security…"));
            if matches!(loss, Loss::Read) {
                label(&frame(&mut app, &ctx, 0.5, vec![]), reading);
                drop(send);
            } else {
                send.send(overview(first)).unwrap();
                frame(&mut app, &ctx, 0.6, vec![]);
                click_text(&mut app, &ctx, 0.9, revoke);
                assert!(app.ws.send(Command::ListSshPins));
                click_text(&mut app, &ctx, 1.3, confirm);
                assert!(matches!(app.ws.security, SecurityState::Refused) && !app.ws.offline);
                assert!(matches!(q.recv(), Delivery::Command(Command::ListSshPins)));
                let second = read(&mut app, 1.7, refresh);
                assert_ne!(second, first);
                send.send(overview(first)).unwrap();
                label(&frame(&mut app, &ctx, 1.8, vec![]), reading);
                if matches!(loss, Loss::Refresh) {
                    drop(send);
                } else {
                    send.send(overview(second)).unwrap();
                    frame(&mut app, &ctx, 2., vec![]);
                    click_text(&mut app, &ctx, 2.3, revoke);
                    label(&frame(&mut app, &ctx, 2.4, vec![]), confirm);
                    assert!(app.ws.send(Command::ListSshPins));
                    assert!(matches!(q.recv(), Delivery::Command(Command::ListSshPins)));
                    match loss {
                        Loss::Consent => drop(send),
                        Loss::Submit => {
                            drop(q);
                            click_text(&mut app, &ctx, 2.7, confirm);
                            send.send(Event::RdpTextRevoked {
                                request: first,
                                saved: true,
                            })
                            .unwrap();
                            send.send(overview(second)).unwrap();
                        }
                        Loss::Pending | Loss::Reply => {
                            click_text(&mut app, &ctx, 2.7, confirm);
                            let Delivery::Command(Command::RevokeRdpText { request, expected }) =
                                q.recv()
                            else {
                                panic!("text")
                            };
                            assert!(expected == [target.clone()]);
                            assert!(
                                matches!(app.ws.security,SecurityState::Saving(r) if r==request)
                            );
                            if matches!(loss, Loss::Reply) {
                                send.send(Event::RdpTextRevoked {
                                    request,
                                    saved: true,
                                })
                                .unwrap();
                            }
                            drop(send);
                        }
                        _ => unreachable!(),
                    }
                }
            }
            for i in 0..3 {
                let out = frame(&mut app, &ctx, 3. + f64::from(i) * 0.1, vec![]);
                assert!(app.ws.offline && app.dialog.is_none());
                assert!(
                    matches!(app.ws.security, SecurityState::Unavailable),
                    "stale center {loss:?}"
                );
                assert!(app.ws.snapshot.profiles == book.profiles);
                label(
                    &out,
                    lang.text("Служба отключена.", "Backend disconnected."),
                );
                for text in [
                    reading,
                    revoke,
                    confirm,
                    refresh,
                    lang.text("Сохранение…", "Saving…"),
                    lang.text(
                        "Обмен текстом отключён в профилях RDP.",
                        "Text sharing disabled in saved RDP profiles.",
                    ),
                    lang.text(
                        "Сводка недоступна. Повторите запрос.",
                        "Overview unavailable. Try again.",
                    ),
                ] {
                    assert!(!has_text(&out, text), "obsolete {text}");
                }
            }
        }
    }
}

#[test]
fn compact_center_text_reconfirm_tracks_identity_not_totals() {
    use crate::state::SecurityState;
    use ptsr_model::command_queue::{self, Delivery};
    for lang in [Language::En, Language::Ru] {
        for revert in [false, true] {
            let (mut seed, _events, _commands) = fixture();
            seed.ws.poll();
            let mut book = seed.ws.snapshot.clone();
            book.settings.language = lang;
            let mut target = book.profiles[0].clone();
            target.protocol = Protocol::Rdp;
            target.id = "synthetic-rdp-A".into();
            target.rdp_options.clipboard.to_remote = true;
            target.rdp_options.clipboard.to_local = false;
            book.profiles.push(target.clone());
            let mut replacement = book.clone();
            replacement.profiles.last_mut().unwrap().id = "synthetic-rdp-B".into();
            let (tx, q) = command_queue::channel(1);
            let (send, rx) = channel();
            let mut app = PtsrApp::new(tx, rx);
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            send.send(Event::Snapshot(book.clone())).unwrap();
            frame(&mut app, &ctx, 0., vec![]);
            let revoke = lang.text("Отключить обмен текстом…", "Disable text sharing…");
            let confirm = lang.text("Подтвердить отключение", "Confirm disabling");
            let refresh = lang.text("Обновить", "Refresh");
            let changed = lang.text(
                "Профили изменились. Обновите сводку.",
                "Profiles changed. Refresh the overview.",
            );
            let empty = |app: &mut PtsrApp| {
                assert!(app.ws.send(Command::ListSshPins));
                assert!(matches!(q.recv(), Delivery::Command(Command::ListSshPins)));
            };
            let load = |app: &mut PtsrApp, t, title| {
                click_text(app, &ctx, t, title);
                let Delivery::Command(Command::ReadSecurityOverview { request }) = q.recv() else {
                    panic!("read")
                };
                send.send(Event::SecurityOverview {
                    request,
                    overview: Some(ptsr_model::SecurityOverview {
                        ssh_pins: 7,
                        rdp_pins: 3,
                        drives: Default::default(),
                        to_local: 0,
                        to_remote: 1,
                        drafts_used: None,
                    }),
                })
                .unwrap();
                let out = frame(app, &ctx, t + 0.15, vec![]);
                label(&out, revoke);
                assert!(!has_text(&out, confirm));
                empty(app);
                request
            };
            let first = load(&mut app, 0.3, lang.text("Безопасность…", "Security…"));
            click_text(&mut app, &ctx, 0.8, revoke);
            assert!(app.ws.send(Command::ListSshPins));
            click_text(&mut app, &ctx, 1.2, confirm);
            assert!(matches!(app.ws.security, SecurityState::Refused));
            assert!(matches!(q.recv(), Delivery::Command(Command::ListSshPins)));
            let second = load(&mut app, 1.6, refresh);
            assert_ne!(first, second);
            click_text(&mut app, &ctx, 2., revoke);
            let ask = frame(&mut app, &ctx, 2.2, vec![]);
            let pos = label(&ask, confirm);
            let edge = |pressed| egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: Default::default(),
            };
            frame(&mut app, &ctx, 2.3, vec![egui::Event::PointerMoved(pos)]);
            frame(&mut app, &ctx, 2.4, vec![edge(true)]);
            empty(&mut app);
            send.send(Event::Snapshot(replacement.clone())).unwrap();
            if revert {
                send.send(Event::Snapshot(book.clone())).unwrap();
            }
            let current = if revert { book } else { replacement };
            let released = frame(&mut app, &ctx, 2.5, vec![edge(false)]);
            for out in [released, frame(&mut app, &ctx, 2.6, vec![])] {
                assert!(has_text(&out, changed), "missing stale warning");
                label(&out, lang.text("Профилей RDP: 1", "RDP profiles: 1"));
                label(&out, lang.text("На сервер: 1", "To server: 1"));
                label(&out, lang.text("С сервера: 0", "From server: 0"));
                let mut nodes = out
                    .platform_output
                    .accesskit_update
                    .as_ref()
                    .unwrap()
                    .nodes
                    .iter()
                    .filter(|(_, n)| {
                        n.role() == egui::accesskit::Role::Button && n.label() == Some(confirm)
                    });
                assert!(nodes.next().unwrap().1.is_disabled() && nodes.next().is_none());
                empty(&mut app);
            }
            assert!(
                matches!(&app.ws.security,SecurityState::Ready{stale:true,targets,..} if targets.as_slice()==[target])
            );
            assert!(app.ws.snapshot.profiles == current.profiles);
            app.ws.revoke_rdp_text();
            empty(&mut app);
            let third = load(&mut app, 3., refresh);
            assert_ne!(second, third);
            click_text(&mut app, &ctx, 3.4, revoke);
            empty(&mut app);
            let fresh = frame(&mut app, &ctx, 3.6, vec![]);
            label(&fresh, confirm);
            assert!(!has_text(&fresh, changed));
            click_text(&mut app, &ctx, 4., confirm);
            let Delivery::Command(Command::RevokeRdpText { request, expected }) = q.recv() else {
                panic!("renewed")
            };
            assert!(expected == [current.profiles.last().unwrap().clone()]);
            assert!(matches!(app.ws.security,SecurityState::Saving(r) if r==request));
            empty(&mut app);
        }
    }
}

#[test]
fn compact_center_text_reconfirm_tracks_direction_pairs() {
    center_reconfirm(0..3);
}
#[test]
fn compact_center_text_pending_snapshot() {
    center_reconfirm(3..4);
}
#[test]
fn compact_center_text_pending_reopened() {
    center_reconfirm(4..6);
}
#[test]
fn compact_center_text_reopen_busy() {
    center_reconfirm(6..8);
}
#[test]
fn compact_center_text_busy_loading() {
    center_reconfirm(8..12);
}
#[test]
fn compact_center_text_busy_reopen() {
    center_reconfirm(12..20);
}
#[test]
fn compact_center_text_late_confirm() {
    center_reconfirm(20..24);
}
#[test]
fn compact_center_text_late_identity() {
    center_reconfirm(24..28);
}
#[test]
fn compact_center_text_keyboard_reconsent() {
    center_reconfirm(28..32);
}
#[test]
fn compact_center_text_reverse_scroll() {
    center_reconfirm(32..36);
}
#[test]
fn compact_center_text_refocus_busy() {
    center_reconfirm(36..40);
}
#[test]
fn compact_center_text_unique_alert() {
    center_reconfirm(40..44);
}
fn center_alert_bounds(
    v: &FullOutput,
    id: egui::accesskit::NodeId,
    changed: &str,
    drafts: &str,
) -> (bool, f64) {
    let tree = v.platform_output.accesskit_update.as_ref().unwrap();
    let labels: Vec<_> = tree
        .nodes
        .iter()
        .filter(|(_, n)| {
            n.role() == egui::accesskit::Role::Label
                && (n.label() == Some(changed) || n.value() == Some(changed))
        })
        .collect();
    assert_eq!(labels.len(), 1, "accessible warnings");
    assert!(!labels[0].1.is_hidden());
    let a = labels[0].1.bounds().unwrap();
    let b = tree
        .nodes
        .iter()
        .find(|(i, _)| *i == id)
        .unwrap()
        .1
        .bounds()
        .unwrap();
    let d = tree
        .nodes
        .iter()
        .find(|(_, n)| n.role() == egui::accesskit::Role::Button && n.label() == Some(drafts))
        .unwrap()
        .1
        .bounds()
        .unwrap();
    assert!(
        a.x1 <= b.x0 || a.x0 >= b.x1 || a.y1 <= b.y0 || a.y0 >= b.y1,
        "overlap"
    );
    (a.y1 <= d.y0, b.y0 - d.y0)
}
fn center_reconfirm(modes: std::ops::Range<u8>) {
    use crate::state::SecurityState;
    use ptsr_model::command_queue::{self, Delivery};
    for lang in [Language::En, Language::Ru] {
        for mode in modes.clone() {
            let revert = mode == 1;
            let (mut seed, _events, _commands) = fixture();
            seed.ws.poll();
            let mut book = seed.ws.snapshot.clone();
            book.settings.language = lang;
            let mut target = book.profiles[0].clone();
            target.protocol = Protocol::Rdp;
            target.id = "synthetic-rdp-A".into();
            target.rdp_options.clipboard.to_remote = true;
            target.rdp_options.clipboard.to_local = false;
            let mut other = target.clone();
            other.id = "other-rdp".into();
            other.rdp_options.clipboard.to_remote = false;
            other.rdp_options.clipboard.to_local = true;
            book.profiles.extend([target.clone(), other.clone()]);
            let mut replacement = book.clone();
            if mode == 2 {
                replacement.profiles[0].name.push_str("-unrelated");
            } else {
                for p in replacement.profiles.iter_mut().rev().take(2) {
                    let c = &mut p.rdp_options.clipboard;
                    std::mem::swap(&mut c.to_remote, &mut c.to_local);
                }
            }
            let (tx, q) = command_queue::channel(1);
            let (send, rx) = channel();
            let mut app = PtsrApp::new(tx, rx);
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            send.send(Event::Snapshot(book.clone())).unwrap();
            frame(&mut app, &ctx, 0., vec![]);
            let revoke = lang.text("Отключить обмен текстом…", "Disable text sharing…");
            let confirm = lang.text("Подтвердить отключение", "Confirm disabling");
            let refresh = lang.text("Обновить", "Refresh");
            let changed = lang.text(
                "Профили изменились. Обновите сводку.",
                "Profiles changed. Refresh the overview.",
            );
            let empty = |app: &mut PtsrApp| {
                assert!(app.ws.send(Command::ListSshPins));
                assert!(matches!(q.recv(), Delivery::Command(Command::ListSshPins)));
            };
            let load = |app: &mut PtsrApp, t, title| {
                click_text(app, &ctx, t, title);
                let Delivery::Command(Command::ReadSecurityOverview { request }) = q.recv() else {
                    panic!("read")
                };
                send.send(Event::SecurityOverview {
                    request,
                    overview: Some(ptsr_model::SecurityOverview {
                        ssh_pins: 7,
                        rdp_pins: 3,
                        drives: Default::default(),
                        to_local: 1,
                        to_remote: 1,
                        drafts_used: None,
                    }),
                })
                .unwrap();
                let out = frame(app, &ctx, t + 0.15, vec![]);
                label(&out, revoke);
                assert!(!has_text(&out, confirm));
                empty(app);
                request
            };
            let first = load(&mut app, 0.3, lang.text("Безопасность…", "Security…"));
            click_text(&mut app, &ctx, 0.8, revoke);
            assert!(app.ws.send(Command::ListSshPins));
            click_text(&mut app, &ctx, 1.2, confirm);
            assert!(matches!(app.ws.security, SecurityState::Refused));
            assert!(matches!(q.recv(), Delivery::Command(Command::ListSshPins)));
            let second = load(&mut app, 1.6, refresh);
            assert_ne!(first, second);
            click_text(&mut app, &ctx, 2., revoke);
            let ask = frame(&mut app, &ctx, 2.2, vec![]);
            let pos = label(&ask, confirm);
            let edge = |pressed| egui::Event::PointerButton {
                pos,
                pressed,
                button: egui::PointerButton::Primary,
                modifiers: Default::default(),
            };
            frame(&mut app, &ctx, 2.3, vec![egui::Event::PointerMoved(pos)]);
            frame(&mut app, &ctx, 2.4, vec![edge(true)]);
            empty(&mut app);
            if mode >= 3 {
                frame(&mut app, &ctx, 2.5, vec![edge(false)]);
                let Delivery::Command(Command::RevokeRdpText { request, expected }) = q.recv()
                else {
                    panic!("reconfirm")
                };
                assert!(expected == [target.clone(), other.clone()]);
                let saving = lang.text("Сохранение…", "Saving…");
                let done = lang.text(
                    "Обмен текстом отключён в профилях RDP.",
                    "Text sharing disabled in saved RDP profiles.",
                );
                let refused = lang.text(
                    "Не удалось сохранить. Обновите сводку и проверьте профили.",
                    "Could not save. Refresh the overview and check the profiles.",
                );
                send.send(Event::Snapshot(replacement.clone())).unwrap();
                let pending = frame(&mut app, &ctx, 2.6, vec![]);
                label(&pending, saving);
                assert!(!has_text(&pending, confirm) && !has_text(&pending, done));
                assert!(app.ws.snapshot.profiles == replacement.profiles);
                assert!(matches!(app.ws.security,SecurityState::Saving(r) if r==request));
                empty(&mut app);
                if mode == 3 {
                    send.send(Event::RdpTextRevoked {
                        request,
                        saved: false,
                    })
                    .unwrap();
                    let reply = frame(&mut app, &ctx, 2.8, vec![]);
                    label(&reply, refused);
                    assert!(!has_text(&reply, done));
                    assert!(matches!(app.ws.security, SecurityState::Refused));
                    assert!(app.ws.snapshot.profiles == replacement.profiles);
                    empty(&mut app);
                    continue;
                }
                click_text(&mut app, &ctx, 3., lang.text("Закрыть", "Close"));
                assert!(app.dialog.is_none());
                empty(&mut app);
                if mode >= 6 {
                    assert!(app.ws.send(Command::ListSshPins));
                    click_text(&mut app, &ctx, 3.5, lang.text("Безопасность…", "Security…"));
                    let unavailable = lang.text(
                        "Сводка недоступна. Повторите запрос.",
                        "Overview unavailable. Try again.",
                    );
                    let check_busy = |app: &PtsrApp, out: &egui::FullOutput| {
                        assert!(
                            matches!(app.ws.security, SecurityState::Unavailable),
                            "busy state replaced"
                        );
                        label(out, unavailable);
                        label(out, refresh);
                        for text in [saving, done, refused, revoke, confirm] {
                            assert!(!has_text(out, text));
                        }
                    };
                    let blocked = frame(&mut app, &ctx, 3.7, vec![]);
                    check_busy(&app, &blocked);
                    assert!(matches!(q.recv(), Delivery::Command(Command::ListSshPins)));
                    if mode >= 8 {
                        click_text(&mut app, &ctx, 4., refresh);
                        let Delivery::Command(Command::ReadSecurityOverview { request: fresh }) =
                            q.recv()
                        else {
                            panic!("missing refresh")
                        };
                        assert!(![first, second, request].contains(&fresh));
                        let reading = lang.text("Чтение сводки…", "Reading overview…");
                        let old_ssh = lang.text("Ключи SSH: 7", "SSH keys: 7");
                        let old_rdp = lang.text("Сертификаты RDP: 3", "RDP certificates: 3");
                        let ssh = lang.text("Ключи SSH: 13", "SSH keys: 13");
                        let rdp = lang.text("Сертификаты RDP: 5", "RDP certificates: 5");
                        let reply = |request, ssh_pins, rdp_pins| Event::SecurityOverview {
                            request,
                            overview: Some(ptsr_model::SecurityOverview {
                                ssh_pins,
                                rdp_pins,
                                drives: Default::default(),
                                to_local: 1,
                                to_remote: 1,
                                drafts_used: None,
                            }),
                        };
                        if mode >= 12 {
                            let reading_now = frame(&mut app, &ctx, 4.2, vec![]);
                            label(&reading_now, reading);
                            click_text(&mut app, &ctx, 4.5, lang.text("Закрыть", "Close"));
                            assert!(app.dialog.is_none());
                            empty(&mut app);
                            click_text(&mut app, &ctx, 5., lang.text("Безопасность…", "Security…"));
                            let Delivery::Command(Command::ReadSecurityOverview {
                                request: current,
                            }) = q.recv()
                            else {
                                panic!("missing second read")
                            };
                            assert!(![first, second, request, fresh].contains(&current));
                            let fail = |request| Event::SecurityOverview {
                                request,
                                overview: None,
                            };
                            if mode >= 20 {
                                send.send(fail(current)).unwrap();
                                let blocked = frame(&mut app, &ctx, 5.2, vec![]);
                                check_busy(&app, &blocked);
                                empty(&mut app);
                                click_text(&mut app, &ctx, 5.5, refresh);
                                let Delivery::Command(Command::ReadSecurityOverview {
                                    request: last,
                                }) = q.recv()
                                else {
                                    panic!("last refresh")
                                };
                                assert!(![first, second, request, fresh, current].contains(&last));
                                send.send(reply(last, 13, 5)).unwrap();
                                let ok = frame(&mut app, &ctx, 5.7, vec![]);
                                for t in [ssh, rdp, revoke] {
                                    label(&ok, t);
                                }
                                empty(&mut app);
                                click_text(&mut app, &ctx, 6., revoke);
                                let ask = frame(&mut app, &ctx, 6.2, vec![]);
                                let point = label(&ask, confirm);
                                let press = |pressed| egui::Event::PointerButton {
                                    pos: point,
                                    pressed,
                                    button: egui::PointerButton::Primary,
                                    modifiers: Default::default(),
                                };
                                frame(&mut app, &ctx, 6.3, vec![egui::Event::PointerMoved(point)]);
                                frame(&mut app, &ctx, 6.4, vec![press(true)]);
                                empty(&mut app);
                                let saved = mode & 1 != 0;
                                let mut old = [
                                    if mode & 2 == 0 {
                                        reply(fresh, 7, 3)
                                    } else {
                                        fail(fresh)
                                    },
                                    Event::RdpTextRevoked {
                                        request,
                                        saved: !saved,
                                    },
                                ];
                                if saved {
                                    old.reverse();
                                }
                                if mode >= 24 {
                                    let index = replacement.profiles.len() - 1 - usize::from(saved);
                                    replacement.profiles[index].id = "fresh-id-only".into();
                                    let [early, late] = old;
                                    send.send(early).unwrap();
                                    send.send(Event::Snapshot(replacement.clone())).unwrap();
                                    send.send(late).unwrap();
                                } else {
                                    for e in old {
                                        send.send(e).unwrap();
                                    }
                                }
                                let release = frame(&mut app, &ctx, 6.5, vec![press(false)]);
                                for t in [done, refused, old_ssh, old_rdp, unavailable] {
                                    assert!(!has_text(&release, t));
                                }
                                if mode >= 24 {
                                    let blocked = |out: &egui::FullOutput| {
                                        assert!(has_text(out, changed), "missing stale warning");
                                        let buttons: Vec<_> = out
                                            .platform_output
                                            .accesskit_update
                                            .as_ref()
                                            .unwrap()
                                            .nodes
                                            .iter()
                                            .filter(|(_, n)| {
                                                n.role() == egui::accesskit::Role::Button
                                                    && n.label() == Some(confirm)
                                            })
                                            .collect();
                                        assert_eq!(buttons.len(), 1);
                                        assert!(buttons[0].1.is_disabled());
                                    };
                                    blocked(&release);
                                    assert!(app.ws.snapshot.profiles == replacement.profiles);
                                    empty(&mut app);
                                    click_text(&mut app, &ctx, 6.8, confirm);
                                    let stale = frame(&mut app, &ctx, 7., vec![]);
                                    blocked(&stale);
                                    empty(&mut app);
                                    if mode >= 28 {
                                        let size = Vec2::new(
                                            match mode {
                                                41 => 468.,
                                                42 => 520.,
                                                43 => 640.,
                                                _ => 433.,
                                            },
                                            280.,
                                        );
                                        let mut time = 7.1;
                                        let mut step = |app: &mut PtsrApp, e| {
                                            time += 0.08;
                                            frame_at(app, &ctx, time, e, size)
                                        };
                                        let key = |key| {
                                            let mut e = plain_key(key);
                                            e.push(egui::Event::Key {
                                                key,
                                                physical_key: Some(key),
                                                pressed: false,
                                                repeat: false,
                                                modifiers: Default::default(),
                                            });
                                            e
                                        };
                                        let full = |v: &FullOutput, n: &str| {
                                            v.shapes.iter().any(|s|matches!(&s.shape,Shape::Text(t) if t.galley.job.text==n && !t.galley.elided && s.clip_rect.intersect(Rect::from_min_size(Pos2::ZERO,size)).contains_rect(Rect::from_min_size(t.pos,t.galley.size()))))
                                        };
                                        let close = lang.text("Закрыть", "Close");
                                        let reverse = mode >= 32;
                                        let mut select =
                                            |app: &mut PtsrApp, name: &str, stale: bool| {
                                                let mut anchored = false;
                                                let mut saw = false;
                                                let mut trace = vec![];
                                                for _ in 0..18 {
                                                    let mut keys = key(Key::Tab);
                                                    if anchored {
                                                        for e in &mut keys {
                                                            if let egui::Event::Key {
                                                                modifiers,
                                                                ..
                                                            } = e
                                                            {
                                                                modifiers.shift = true;
                                                            }
                                                        }
                                                    }
                                                    step(app, keys);
                                                    let mut view = step(app, vec![]);
                                                    for _ in 0..6 {
                                                        view = step(app, vec![]);
                                                    }
                                                    empty(app);
                                                    let tree = view
                                                        .platform_output
                                                        .accesskit_update
                                                        .as_ref()
                                                        .unwrap();
                                                    saw |= full(&view, changed);
                                                    let focus = tree
                                                        .nodes
                                                        .iter()
                                                        .find(|(id, _)| *id == tree.focus)
                                                        .and_then(|(_, n)| n.label());
                                                    trace.push((
                                                        focus.unwrap_or("-").to_owned(),
                                                        visible_label(&view, name, size).is_some(),
                                                        saw,
                                                    ));
                                                    if reverse && stale && !anchored {
                                                        if focus == Some(close) {
                                                            assert!(full(&view, close));
                                                            anchored = true;
                                                            saw = false;
                                                        }
                                                        continue;
                                                    }
                                                    if focus == Some(name) {
                                                        assert!(
                                                            full(&view, name),
                                                            "elided or clipped {trace:?}"
                                                        );
                                                        assert!(
                                                            visible_label(&view, name, size)
                                                                .is_some(),
                                                            "hidden target {trace:?}"
                                                        );
                                                        assert!(
                                                            !stale || saw,
                                                            "hidden warning {trace:?}"
                                                        );
                                                        if anchored {
                                                            let id = tree.focus;
                                                            let wheel = |delta| {
                                                                vec![egui::Event::PointerMoved(egui::pos2(200.,120.)),egui::Event::MouseWheel{unit:egui::MouseWheelUnit::Line,delta:Vec2::new(0.,delta),phase:egui::TouchPhase::Move,modifiers:Default::default()}]
                                                            };
                                                            if mode >= 36 {
                                                                let focused = |v: &FullOutput| {
                                                                    v.platform_output
                                                                        .accesskit_update
                                                                        .as_ref()
                                                                        .unwrap()
                                                                        .focus
                                                                };
                                                                let single = |v: &FullOutput| {
                                                                    let n=v.shapes.iter().filter(|s|matches!(&s.shape,Shape::Text(t) if t.galley.job.text==changed && s.clip_rect.intersect(Rect::from_min_size(Pos2::ZERO,size)).intersects(Rect::from_min_size(t.pos,t.galley.size())))).count();
                                                                    assert!(
                                                                        n <= 1,
                                                                        "duplicate warning"
                                                                    );
                                                                };
                                                                let mut positions = [false; 2];
                                                                let mut distance = None;
                                                                for _ in 0..15 {
                                                                    let moved =
                                                                        step(app, wheel(0.35));
                                                                    single(&moved);
                                                                    for _ in 0..4 {
                                                                        let v = step(app, vec![]);
                                                                        single(&v);
                                                                        if mode >= 40 {
                                                                            let (above, gap) =
                                                                                center_alert_bounds(
                                                                                    &v,
                                                                                    id,
                                                                                    changed,
                                                                                    lang.text(
                                                                                        "Черновики",
                                                                                        "Drafts",
                                                                                    ),
                                                                                );
                                                                            positions
                                                                                [usize::from(
                                                                                    above,
                                                                                )] = true;
                                                                            let initial = *distance
                                                                                .get_or_insert(gap);
                                                                            assert!(
                                                                                (initial - gap)
                                                                                    .abs()
                                                                                    <= 1.,
                                                                                "Refresh moved relative to Drafts {initial} {gap}"
                                                                            );
                                                                        }
                                                                        assert_eq!(focused(&v), id);
                                                                    }
                                                                }
                                                                if mode >= 40 {
                                                                    assert_eq!(
                                                                        positions,
                                                                        [true, true],
                                                                        "no boundary crossing"
                                                                    );
                                                                }
                                                                step(app, wheel(18.));
                                                                for _ in 0..15 {
                                                                    step(app, vec![]);
                                                                }
                                                                let away = step(app, vec![]);
                                                                assert!(!full(&away, name));
                                                                assert_eq!(focused(&away), id);
                                                                step(app, key(Key::Tab));
                                                                let footer = step(app, vec![]);
                                                                assert_ne!(focused(&footer), id);
                                                                assert!(
                                                                    footer
                                                                        .platform_output
                                                                        .accesskit_update
                                                                        .as_ref()
                                                                        .unwrap()
                                                                        .nodes
                                                                        .iter()
                                                                        .any(|(i, n)| *i
                                                                            == focused(&footer)
                                                                            && n.label()
                                                                                == Some(close))
                                                                );
                                                                let mut reverse_key = key(Key::Tab);
                                                                for e in &mut reverse_key {
                                                                    if let egui::Event::Key {
                                                                        modifiers,
                                                                        ..
                                                                    } = e
                                                                    {
                                                                        modifiers.shift = true;
                                                                    }
                                                                }
                                                                step(app, reverse_key);
                                                                for _ in 0..12 {
                                                                    step(app, vec![]);
                                                                }
                                                                let v = step(app, vec![]);
                                                                assert_eq!(focused(&v), id);
                                                                single(&v);
                                                                assert!(
                                                                    full(&v, name)
                                                                        && full(&v, changed),
                                                                    "lost refocus warning"
                                                                );
                                                                let anchor =
                                                                    visible_label(&v, name, size)
                                                                        .unwrap();
                                                                let mut press = click(anchor);
                                                                let release = press.pop().unwrap();
                                                                if mode >= 40 {
                                                                    let down = step(app, press);
                                                                    assert_eq!(focused(&down), id);
                                                                    assert_eq!(
                                                                        visible_label(
                                                                            &down, name, size
                                                                        ),
                                                                        Some(anchor)
                                                                    );
                                                                    empty(app);
                                                                }

                                                                assert!(
                                                                    app.ws
                                                                        .send(Command::ListSshPins)
                                                                );
                                                                let busy =
                                                                    step(app, key(Key::Enter));
                                                                assert!(matches!(
                                                                    q.recv(),
                                                                    Delivery::Command(
                                                                        Command::ListSshPins
                                                                    )
                                                                ));
                                                                let notice=lang.text("Служба занята. Повторите действие.","Backend busy. Try again.");
                                                                assert_eq!(
                                                                    visible_label(
                                                                        &busy, name, size
                                                                    )
                                                                    .unwrap(),
                                                                    anchor,
                                                                    "refresh shifted before busy"
                                                                );
                                                                assert!(matches!(
                                                                    app.ws.security,
                                                                    SecurityState::Unavailable
                                                                ));
                                                                for v in [
                                                                    busy,
                                                                    step(app, vec![]),
                                                                    step(app, vec![]),
                                                                ] {
                                                                    empty(app);
                                                                    single(&v);
                                                                    assert_eq!(
                                                                        focused(&v),
                                                                        id,
                                                                        "lost busy focus"
                                                                    );
                                                                    assert!(
                                                                        full(&v, notice),
                                                                        "missing busy"
                                                                    );
                                                                    assert!(
                                                                        full(&v, name),
                                                                        "hidden refresh after busy"
                                                                    );
                                                                }
                                                                if mode >= 40 {
                                                                    let up =
                                                                        step(app, vec![release]);
                                                                    assert!(matches!(app.ws.security,SecurityState::Unavailable),"held release retried refresh");
                                                                    empty(app);
                                                                    assert!(full(&up, notice));
                                                                    assert_eq!(focused(&up), id);
                                                                    if mode >= 42 {
                                                                        let target = visible_label(
                                                                            &up, name, size,
                                                                        )
                                                                        .unwrap();
                                                                        step(app,vec![egui::Event::PointerMoved(target)]);
                                                                        step(app, click(target));
                                                                        assert!(!matches!(app.ws.security,SecurityState::Unavailable),"fresh click blocked");
                                                                        return;
                                                                    }
                                                                }
                                                                step(app, key(Key::Enter));
                                                                return;
                                                            }
                                                            for (delta, want) in
                                                                [(18., false), (-18., true)]
                                                            {
                                                                step(app, wheel(delta));
                                                                for i in 0..18 {
                                                                    let v = step(app, vec![]);
                                                                    empty(app);
                                                                    assert_eq!(
                                                                        v.platform_output
                                                                            .accesskit_update
                                                                            .as_ref()
                                                                            .unwrap()
                                                                            .focus,
                                                                        id
                                                                    );
                                                                    assert!(full(&v, close));
                                                                    if i >= 12 {
                                                                        assert_eq!(
                                                                            full(&v, name),
                                                                            want,
                                                                            "manual scroll {trace:?}"
                                                                        );
                                                                    }
                                                                }
                                                            }
                                                        }
                                                        step(app, key(Key::Enter));
                                                        return;
                                                    }
                                                }
                                                panic!("unreachable {name} {trace:?}");
                                            };
                                        select(&mut app, refresh, true);
                                        assert!(
                                            matches!(app.ws.security, SecurityState::Loading(_)),
                                            "no keyboard refresh"
                                        );
                                        let Delivery::Command(Command::ReadSecurityOverview {
                                            request: again,
                                        }) = q.recv()
                                        else {
                                            panic!("wrong keyboard command")
                                        };
                                        assert!(
                                            ![first, second, request, fresh, current, last]
                                                .contains(&again)
                                        );
                                        empty(&mut app);
                                        send.send(reply(again, 13, 5)).unwrap();
                                        select(&mut app, revoke, false);
                                        empty(&mut app);
                                        select(&mut app, confirm, false);
                                        assert!(
                                            matches!(app.ws.security, SecurityState::Saving(_)),
                                            "no keyboard consent"
                                        );
                                        let Delivery::Command(Command::RevokeRdpText {
                                            request: new,
                                            expected,
                                        }) = q.recv()
                                        else {
                                            panic!("wrong keyboard consent")
                                        };
                                        assert!(
                                            ![first, second, request, fresh, current, last, again]
                                                .contains(&new)
                                        );
                                        assert!(
                                            expected
                                                == replacement.profiles
                                                    [replacement.profiles.len() - 2..],
                                            "wrong keyboard targets"
                                        );
                                        empty(&mut app);
                                        continue;
                                    }
                                    let refreshed = load(&mut app, 7.2, refresh);
                                    assert!(
                                        ![first, second, request, fresh, current, last]
                                            .contains(&refreshed)
                                    );
                                    click_text(&mut app, &ctx, 7.6, revoke);
                                    let renewed = frame(&mut app, &ctx, 7.8, vec![]);
                                    label(&renewed, confirm);
                                    assert!(!has_text(&renewed, changed));
                                    empty(&mut app);
                                    click_text(&mut app, &ctx, 8., confirm);
                                    assert!(matches!(app.ws.security, SecurityState::Saving(_)));
                                    let Delivery::Command(Command::RevokeRdpText {
                                        request: new,
                                        expected,
                                    }) = q.recv()
                                    else {
                                        panic!("new consent")
                                    };
                                    assert!(
                                        ![first, second, request, fresh, current, last, refreshed]
                                            .contains(&new)
                                    );
                                    assert!(
                                        expected
                                            == replacement.profiles
                                                [replacement.profiles.len() - 2..]
                                    );
                                    assert!(
                                        matches!(app.ws.security,SecurityState::Saving(r) if r==new)
                                    );
                                    empty(&mut app);
                                    send.send(Event::RdpTextRevoked {
                                        request: new,
                                        saved: false,
                                    })
                                    .unwrap();
                                    label(&frame(&mut app, &ctx, 8.3, vec![]), refused);
                                    assert!(app.ws.snapshot.profiles == replacement.profiles);
                                    empty(&mut app);
                                    continue;
                                }
                                assert!(
                                    matches!(app.ws.security, SecurityState::Saving(_)),
                                    "lost confirmation"
                                );
                                let Delivery::Command(Command::RevokeRdpText {
                                    request: new,
                                    expected,
                                }) = q.recv()
                                else {
                                    panic!("missing revoke")
                                };
                                assert!(
                                    ![first, second, request, fresh, current, last].contains(&new)
                                );
                                assert!(
                                    expected
                                        == replacement.profiles[replacement.profiles.len() - 2..],
                                    "wrong revoke targets"
                                );
                                assert!(expected != [target.clone(), other.clone()]);
                                assert!(
                                    matches!(app.ws.security,SecurityState::Saving(r) if r==new)
                                );
                                label(&frame(&mut app, &ctx, 6.6, vec![]), saving);
                                empty(&mut app);
                                if saved {
                                    for p in &mut replacement.profiles {
                                        p.rdp_options.clipboard.to_remote = false;
                                        p.rdp_options.clipboard.to_local = false;
                                    }
                                    send.send(Event::Snapshot(replacement.clone())).unwrap();
                                }
                                send.send(Event::RdpTextRevoked {
                                    request: new,
                                    saved,
                                })
                                .unwrap();
                                let end = frame(&mut app, &ctx, 6.7, vec![]);
                                label(&end, if saved { done } else { refused });
                                assert!(!has_text(&end, if saved { refused } else { done }));
                                assert!(app.ws.snapshot.profiles == replacement.profiles);
                                empty(&mut app);
                                continue;
                            }
                            let rejected = mode & 2 != 0;
                            let mut replies = [
                                if mode & 1 == 0 {
                                    reply(fresh, 7, 3)
                                } else {
                                    fail(fresh)
                                },
                                if rejected {
                                    fail(current)
                                } else {
                                    reply(current, 13, 5)
                                },
                            ];
                            let latest_first = mode >= 16;
                            if latest_first {
                                replies.reverse();
                            }
                            for (i, event) in replies.into_iter().enumerate() {
                                send.send(event).unwrap();
                                let out = frame(&mut app, &ctx, 5.2 + i as f64 * 0.1, vec![]);
                                for text in [old_ssh, old_rdp, saving, done, refused, confirm] {
                                    assert!(!has_text(&out, text), "obsolete summary");
                                }
                                if i == 0 && !latest_first {
                                    assert!(
                                        matches!(app.ws.security,SecurityState::Loading(r) if r==current),
                                        "lost reopened request"
                                    );
                                    label(&out, reading);
                                    for text in [ssh, rdp, revoke, unavailable] {
                                        assert!(!has_text(&out, text));
                                    }
                                } else if rejected {
                                    check_busy(&app, &out);
                                    for text in [reading, ssh, rdp] {
                                        assert!(!has_text(&out, text));
                                    }
                                } else {
                                    for text in [ssh, rdp, revoke] {
                                        label(&out, text);
                                    }
                                    assert!(
                                        !has_text(&out, reading) && !has_text(&out, unavailable)
                                    );
                                }
                                assert!(app.ws.snapshot.profiles == replacement.profiles);
                                empty(&mut app);
                            }
                            continue;
                        }
                        let mut late = [
                            Event::RdpTextRevoked {
                                request,
                                saved: mode % 2 == 0,
                            },
                            reply(second, 7, 3),
                        ];
                        if mode >= 10 {
                            late.reverse();
                        }
                        for (i, event) in late.into_iter().enumerate() {
                            send.send(event).unwrap();
                            let out = frame(&mut app, &ctx, 4.2 + i as f64 * 0.1, vec![]);
                            assert!(
                                matches!(app.ws.security,SecurityState::Loading(r) if r==fresh),
                                "lost active refresh"
                            );
                            label(&out, reading);
                            for text in [
                                old_ssh,
                                old_rdp,
                                ssh,
                                rdp,
                                saving,
                                done,
                                refused,
                                revoke,
                                confirm,
                                unavailable,
                            ] {
                                assert!(!has_text(&out, text));
                            }
                            empty(&mut app);
                        }
                        send.send(reply(fresh, 13, 5)).unwrap();
                        let out = frame(&mut app, &ctx, 4.5, vec![]);
                        for text in [ssh, rdp, revoke] {
                            label(&out, text);
                        }
                        for text in [
                            old_ssh,
                            old_rdp,
                            reading,
                            done,
                            refused,
                            saving,
                            unavailable,
                            confirm,
                        ] {
                            assert!(!has_text(&out, text));
                        }
                        assert!(app.ws.snapshot.profiles == replacement.profiles);
                        empty(&mut app);
                        continue;
                    }
                    send.send(Event::RdpTextRevoked {
                        request,
                        saved: mode == 6,
                    })
                    .unwrap();
                    let late = frame(&mut app, &ctx, 3.8, vec![]);
                    check_busy(&app, &late);
                    empty(&mut app);
                    let still = frame(&mut app, &ctx, 3.9, vec![]);
                    check_busy(&app, &still);
                    empty(&mut app);
                    let fresh = load(&mut app, 4.1, refresh);
                    assert!(![first, second, request].contains(&fresh));
                    let out = frame(&mut app, &ctx, 4.4, vec![]);
                    for text in [done, refused, unavailable, saving] {
                        assert!(!has_text(&out, text));
                    }
                    label(&out, revoke);
                    assert!(app.ws.snapshot.profiles == replacement.profiles);
                    empty(&mut app);
                    continue;
                }
                let next = load(&mut app, 3.5, lang.text("Безопасность…", "Security…"));
                assert_ne!(next, request);
                click_text(&mut app, &ctx, 4., revoke);
                click_text(&mut app, &ctx, 4.4, confirm);
                let Delivery::Command(Command::RevokeRdpText {
                    request: new,
                    expected,
                }) = q.recv()
                else {
                    panic!("second send")
                };
                assert_ne!(new, request);
                assert!(expected == replacement.profiles[replacement.profiles.len() - 2..]);
                send.send(Event::RdpTextRevoked {
                    request,
                    saved: mode == 4,
                })
                .unwrap();
                let late = frame(&mut app, &ctx, 4.6, vec![]);
                assert!(
                    matches!(app.ws.security,SecurityState::Saving(r) if r==new),
                    "stale reply took over"
                );
                label(&late, saving);
                assert!(!has_text(&late, done) && !has_text(&late, refused));
                empty(&mut app);
                if mode == 5 {
                    for p in &mut replacement.profiles {
                        p.rdp_options.clipboard.to_remote = false;
                        p.rdp_options.clipboard.to_local = false;
                    }
                    send.send(Event::Snapshot(replacement.clone())).unwrap();
                }
                send.send(Event::RdpTextRevoked {
                    request: new,
                    saved: mode == 5,
                })
                .unwrap();
                let reply = frame(&mut app, &ctx, 4.8, vec![]);
                label(&reply, if mode == 5 { done } else { refused });
                assert!(!has_text(&reply, if mode == 5 { refused } else { done }));
                assert!(app.ws.snapshot.profiles == replacement.profiles);
                empty(&mut app);
                continue;
            }
            send.send(Event::Snapshot(replacement.clone())).unwrap();
            if revert {
                send.send(Event::Snapshot(book.clone())).unwrap();
            }
            let current = if revert { book } else { replacement };
            let released = frame(&mut app, &ctx, 2.5, vec![edge(false)]);
            if mode == 2 {
                assert!(!has_text(&released, changed));
                assert!(app.ws.snapshot.profiles == current.profiles);
                let Delivery::Command(Command::RevokeRdpText { request, expected }) = q.recv()
                else {
                    panic!("unrelated snapshot blocked consent")
                };
                assert!(expected == [target, other]);
                assert!(matches!(app.ws.security,SecurityState::Saving(r) if r==request));
                empty(&mut app);
                continue;
            }
            for out in [released, frame(&mut app, &ctx, 2.6, vec![])] {
                assert!(has_text(&out, changed), "missing stale warning");
                label(&out, lang.text("Профилей RDP: 2", "RDP profiles: 2"));
                label(&out, lang.text("На сервер: 1", "To server: 1"));
                label(&out, lang.text("С сервера: 1", "From server: 1"));
                let mut nodes = out
                    .platform_output
                    .accesskit_update
                    .as_ref()
                    .unwrap()
                    .nodes
                    .iter()
                    .filter(|(_, n)| {
                        n.role() == egui::accesskit::Role::Button && n.label() == Some(confirm)
                    });
                assert!(nodes.next().unwrap().1.is_disabled() && nodes.next().is_none());
                empty(&mut app);
            }
            assert!(
                matches!(&app.ws.security,SecurityState::Ready{stale:true,targets,..} if targets.as_slice()==[target,other])
            );
            assert!(app.ws.snapshot.profiles == current.profiles);
            app.ws.revoke_rdp_text();
            empty(&mut app);
            let third = load(&mut app, 3., refresh);
            assert_ne!(second, third);
            click_text(&mut app, &ctx, 3.4, revoke);
            empty(&mut app);
            let fresh = frame(&mut app, &ctx, 3.6, vec![]);
            label(&fresh, confirm);
            assert!(!has_text(&fresh, changed));
            click_text(&mut app, &ctx, 4., confirm);
            let Delivery::Command(Command::RevokeRdpText { request, expected }) = q.recv() else {
                panic!("renewed")
            };
            assert!(expected == current.profiles[current.profiles.len() - 2..]);
            assert!(matches!(app.ws.security,SecurityState::Saving(r) if r==request));
            empty(&mut app);
        }
    }
}

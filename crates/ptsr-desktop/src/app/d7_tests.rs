use super::tests::has_text;
use super::*;
use egui::{Context, FullOutput, RawInput, Rect, accesskit};

fn frame(ctx: &Context, events: Vec<egui::Event>, show: impl FnMut(&mut Ui)) -> FullOutput {
    ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(320., 830.),
            )),
            events,
            ..Default::default()
        },
        show,
    )
}

fn profile(
    ctx: &Context,
    form: &mut ProfileForm,
    lang: Language,
    events: Vec<egui::Event>,
) -> FullOutput {
    frame(ctx, events, |ui| {
        assert!(
            form.ui(ui, lang, &[], &[], &Default::default(), &Default::default())
                .is_none()
        );
    })
}

#[test]
fn d7_host_receives_only_current_saved_profile_and_connected_pane() {
    use super::tests::{fixture, frame_at};
    use crate::{ProviderPanel, ProviderTarget};
    struct Capture(Sender<ProviderTarget>);
    impl ProviderPanel for Capture {
        fn show(&mut self, ui: &mut Ui, _: Language, target: ProviderTarget) -> bool {
            self.0.send(target).unwrap();
            ui.label("Host offer");
            true
        }
        fn end_pass(&mut self) {}
    }
    let (mut app, _events, commands) = fixture();
    let ctx = Context::default();
    ctx.enable_accesskit();
    let size = Vec2::new(1120., 720.);
    let (tx, seen) = std::sync::mpsc::channel();
    app.provider = Some(Box::new(Capture(tx)));
    frame_at(&mut app, &ctx, 0., vec![], size);
    let saved = app.ws.snapshot.profiles[0].clone();
    app.ws.pick(&saved.id);
    app.dialog = Some(Dialog::Profile(ProfileForm::new(
        Some(saved.clone()),
        String::new(),
    )));
    for i in 1..5 {
        frame_at(&mut app, &ctx, f64::from(i) * 0.1, vec![], size);
    }
    let shown = frame_at(&mut app, &ctx, 0.5, vec![], size);
    assert!(has_text(&shown, "Host offer"));
    let targets: Vec<_> = seen.try_iter().collect();
    assert!(!targets.is_empty());
    assert!(targets.iter().all(|t| matches!(t, ProviderTarget::Profile{id,protocol,revision,..} if *id == saved.id && *protocol == saved.protocol && *revision == app.ws.book_epoch)));
    app.ws.unpick();
    let hidden = frame_at(&mut app, &ctx, 0.6, vec![], size);
    assert!(!has_text(&hidden, "Host offer"));
    assert!(seen.try_recv().is_err());
    assert!(commands.try_recv().is_err());

    let mut tabs = panes();
    let tab = &mut tabs[1];
    tab.ssh_generation = 17;
    let mut status = |tab: &Tab, events| {
        frame(&ctx, events, |ui| {
            ui.horizontal(|ui| {
                PtsrApp::session_status(
                    ui,
                    Language::En,
                    Some(tab),
                    true,
                    "",
                    app.provider.as_deref_mut(),
                )
            });
        })
    };
    let out = status(tab, vec![]);
    status(tab, vec![click(&out, "Connected")]);
    status(tab, vec![]);
    let live = status(tab, vec![]);
    assert!(has_text(&live, "Host offer"));
    let targets: Vec<_> = seen.try_iter().collect();
    assert!(!targets.is_empty());
    assert!(targets.iter().all(|t| *t
        == ProviderTarget::Session {
            pane: tab.id,
            generation: 17
        }));
    tab.stage = Stage::Closed;
    let closed = status(tab, vec![]);
    assert!(!has_text(&closed, "Host offer"));
    assert!(seen.try_recv().is_err());
}

#[test]
fn d7_retry_changes_menu_and_delivery_address_in_one_poll() {
    use super::tests::{fixture, frame_at};
    use crate::{ProviderPanel, ProviderTarget};
    struct Probe(Sender<ProviderTarget>);
    impl ProviderPanel for Probe {
        fn show(&mut self, _: &mut Ui, _: Language, target: ProviderTarget) -> bool {
            self.0.send(target).unwrap();
            true
        }
        fn end_pass(&mut self) {}
    }
    for protocol in [Protocol::Rdp, Protocol::Ssh] {
        let (mut app, events, _commands) = fixture();
        let ctx = Context::default();
        ctx.enable_accesskit();
        let mut time = 0.;
        let mut step = |app: &mut PtsrApp, input| {
            time += 0.05;
            frame_at(app, &ctx, time, input, Vec2::new(1120., 720.))
        };
        step(&mut app, vec![]);
        let (tx, seen) = std::sync::mpsc::channel();
        app.provider = Some(Box::new(Probe(tx)));
        app.ws.snapshot.settings.language = Language::En;
        let p = &mut app.ws.snapshot.profiles[0];
        p.protocol = protocol;
        p.port = protocol.default_port();
        let id = p.id.clone();
        app.pick_profile(&id, true);
        let pane = app.ws.active.unwrap();
        let state = |stage| {
            events
                .send(Event::State {
                    pane,
                    stage,
                    message: String::new(),
                })
                .unwrap();
        };
        state(Stage::Connected);
        step(&mut app, vec![]);
        let first = step(&mut app, vec![]);
        let open = button(&first, "Connected", false);
        step(&mut app, vec![activation(open)]);
        step(&mut app, vec![]);
        state(Stage::Connected);
        step(&mut app, vec![]);
        let targets = seen.try_iter().collect::<Vec<_>>();
        assert!(!targets.is_empty());
        assert!(targets.iter().all(|t| *t
            == ProviderTarget::Session {
                pane,
                generation: 0
            }));
        if protocol == Protocol::Ssh {
            events.send(Event::TransferChannelClosed(pane)).unwrap();
        }
        state(Stage::Connecting);
        state(Stage::Connecting);
        state(Stage::Connected);
        let next = step(&mut app, vec![]);
        let fresh = button(&next, "Connected", false);
        assert_ne!(open, fresh, "{protocol:?}: reused the retired menu");
        step(&mut app, vec![activation(open)]);
        assert!(seen.try_recv().is_err());
        step(&mut app, vec![activation(fresh)]);
        step(&mut app, vec![]);
        let targets = seen.try_iter().collect::<Vec<_>>();
        assert!(!targets.is_empty());
        assert!(targets.iter().all(|t| *t
            == ProviderTarget::Session {
                pane,
                generation: 1
            }));
    }
}

#[test]
fn d7_protocol_switch_revokes_review_in_both_layouts() {
    use super::tests::{click_at_size, fixture, frame_at, label};
    for size in [Vec2::new(433., 280.), Vec2::new(1120., 720.)] {
        for lang in [Language::En, Language::Ru] {
            let (mut app, _events, commands) = fixture();
            let ctx = Context::default();
            ctx.enable_accesskit();
            let open = lang.text("Об условиях входа", "About certificate login");
            let cancel = lang.text("Отмена просмотра входа", "Cancel login review");
            let node = |out: &FullOutput, name: &str| {
                out.platform_output
                    .accesskit_update
                    .as_ref()
                    .unwrap()
                    .nodes
                    .iter()
                    .find_map(|(id, n)| (n.label() == Some(name)).then_some(*id))
            };
            let mut time = 0.;
            let settle = |app: &mut PtsrApp, time: &mut f64| {
                for _ in 0..10 {
                    *time += 0.05;
                    frame_at(app, &ctx, *time, vec![], size);
                }
                *time += 0.05;
                frame_at(app, &ctx, *time, vec![], size)
            };
            frame_at(&mut app, &ctx, time, vec![], size);
            app.ws.snapshot.settings.language = lang;
            app.new_profile();
            let ssh = settle(&mut app, &mut time);
            let old = node(&ssh, open).unwrap();
            time += 0.05;
            frame_at(&mut app, &ctx, time, vec![activation(old)], size);
            let review = settle(&mut app, &mut time);
            assert!(node(&review, cancel).is_some());
            let over = label(&review, cancel);
            time += 0.05;
            frame_at(
                &mut app,
                &ctx,
                time,
                vec![
                    egui::Event::PointerMoved(over),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: Vec2::new(0., 30.),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                size,
            );
            let mut view = settle(&mut app, &mut time);
            for (from, to) in [("SSH", "Telnet"), ("Telnet", "RDP")] {
                time += 0.1;
                click_at_size(&mut app, &ctx, time, label(&view, from), size);
                let menu = settle(&mut app, &mut time);
                time += 0.1;
                click_at_size(&mut app, &ctx, time, label(&menu, to), size);
                view = settle(&mut app, &mut time);
                assert!(has_text(&view, to));
                assert!(node(&view, cancel).is_none());
                if to == "Telnet" {
                    assert!(node(&view, open).is_none());
                    assert!(!has_text(
                        &view,
                        lang.text("Вход по сертификату", "Certificate login")
                    ));
                }
            }
            let current = node(&view, open).unwrap();
            assert_ne!(old, current);
            time += 0.05;
            frame_at(&mut app, &ctx, time, vec![activation(old)], size);
            let fresh = settle(&mut app, &mut time);
            assert_eq!(node(&fresh, open), Some(current));
            assert!(node(&fresh, cancel).is_none());
            assert!(commands.try_recv().is_err());
        }
    }
}

#[test]
fn d7_compact_dialog_review_preserves_fields_footer_and_focus() {
    use super::tests::{click_at_size, fixture, frame_at};
    const SIZE: Vec2 = Vec2::new(433., 280.);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, SIZE);
    let visible = |out: &FullOutput, name: &str| {
        out.shapes.iter().find_map(|s| {
            let egui::Shape::Text(text) = &s.shape else {
                return None;
            };
            let rect = text.galley.rect.translate(text.pos.to_vec2());
            (text.galley.job.text == name && screen.intersect(s.clip_rect).contains_rect(rect))
                .then(|| rect.center())
        })
    };
    let hit = |out: &FullOutput, name: &str| {
        visible(out, name).unwrap_or_else(|| panic!("clipped: {name}"))
    };
    for lang in [Language::En, Language::Ru] {
        let (mut app, _events, commands) = fixture();
        let ctx = Context::default();
        ctx.enable_accesskit();
        let t = |a, b| lang.text(a, b);
        let open = t("Об условиях входа", "About certificate login");
        let cancel = t("Отмена просмотра входа", "Cancel login review");
        let footer = |view: &FullOutput| {
            [
                hit(view, t("Сохранить", "Save")),
                hit(view, t("Отмена", "Cancel")),
            ]
        };
        let mut time = 0.;
        let settle = |app: &mut PtsrApp, time: &mut f64| {
            for _ in 0..15 {
                *time += 0.05;
                frame_at(app, &ctx, *time, vec![], SIZE);
            }
            *time += 0.05;
            frame_at(app, &ctx, *time, vec![], SIZE)
        };
        frame_at(&mut app, &ctx, time, vec![], SIZE);
        app.ws.snapshot.settings.language = lang;
        app.new_profile();
        let top = settle(&mut app, &mut time);
        let anchor = footer(&top);
        let over = hit(
            &top,
            t("Имя в списке подключений", "Connection display name"),
        );
        let scroll = |app: &mut PtsrApp, time: &mut f64, lines| {
            *time += 0.05;
            frame_at(
                app,
                &ctx,
                *time,
                vec![
                    egui::Event::PointerMoved(over),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: Vec2::new(0., lines),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                SIZE,
            );
            settle(app, time)
        };
        let bottom = scroll(&mut app, &mut time, -15.);
        let check_bottom = |view: &FullOutput| {
            hit(view, t("Пользователь *", "Username *"));
            hit(view, t("Пароль", "Password"));
            assert_eq!(footer(view), anchor);
        };
        check_bottom(&bottom);
        let info = scroll(&mut app, &mut time, 2.);
        hit(
            &info,
            t(
                "Недоступно: PTSR не поддерживает вход с личным сертификатом.",
                "Unavailable: PTSR does not support login with a personal certificate.",
            ),
        );
        time += 0.1;
        click_at_size(&mut app, &ctx, time, hit(&info, open), SIZE);
        let review = settle(&mut app, &mut time);
        assert_eq!(footer(&review), anchor);
        focused(&review, cancel);
        check_bottom(&scroll(&mut app, &mut time, -15.));
        let expanded = scroll(&mut app, &mut time, 2.);
        time += 0.1;
        click_at_size(&mut app, &ctx, time, hit(&expanded, cancel), SIZE);
        let back = settle(&mut app, &mut time);
        focused(&back, open);
        assert_eq!(footer(&back), anchor);
        assert!(!has_text(&back, cancel));
        check_bottom(&scroll(&mut app, &mut time, -15.));
        assert!(matches!(app.dialog, Some(Dialog::Profile(_))));
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn d7_late_review_choice_belongs_only_to_the_original_form() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let lang = Language::En;
    let mut first = ProfileForm::new(None, String::new());
    profile(&ctx, &mut first, lang, vec![]);
    let original = profile(&ctx, &mut first, lang, vec![]);
    let open = "About certificate login";
    let stale = click(&original, open);
    let mut second = ProfileForm::new(None, String::new());
    profile(&ctx, &mut second, lang, vec![]);
    profile(&ctx, &mut second, lang, vec![stale]);
    let fresh = profile(&ctx, &mut second, lang, vec![]);
    assert!(
        !has_text(&fresh, "Confirm certificate login"),
        "late choice followed replacement"
    );
    assert_ne!(button(&original, open, false), button(&fresh, open, false));
    profile(&ctx, &mut second, lang, vec![click(&fresh, open)]);
    let review = profile(&ctx, &mut second, lang, vec![]);
    button(&review, "Confirm certificate login", true);
}

#[test]
fn d7_profile_only_explains_certificate_login() {
    for (lang, login, sign) in [
        (Language::Ru, "Вход по сертификату", "Подписать документ"),
        (Language::En, "Certificate login", "Sign document"),
    ] {
        let ctx = Context::default();
        ctx.enable_accesskit();
        let mut form = ProfileForm::new(None, String::new());
        profile(&ctx, &mut form, lang, vec![]);
        let out = profile(&ctx, &mut form, lang, vec![]);
        assert!(has_text(&out, login), "missing {login}");
        assert!(!has_text(&out, sign));
        assert!(has_text(
            &out,
            lang.text(
                "не поддерживает вход с личным сертификатом",
                "does not support login with a personal certificate"
            )
        ));
        let open = lang.text("Об условиях входа", "About certificate login");
        let confirm = lang.text(
            "Подтвердить вход по сертификату",
            "Confirm certificate login",
        );
        let cancel = lang.text("Отмена просмотра входа", "Cancel login review");
        profile(&ctx, &mut form, lang, vec![click(&out, open)]);
        for _ in 0..24 {
            profile(&ctx, &mut form, lang, vec![]);
        }
        let review = profile(&ctx, &mut form, lang, vec![]);
        focused(&review, cancel);
        button(&review, confirm, true);
        assert!(has_text(
            &review,
            lang.text("Сохранение профиля", "Saving the profile")
        ));
        assert!(has_text(
            &review,
            lang.text(
                "к настройкам профиля без подключения",
                "to profile settings without connecting"
            )
        ));
        profile(&ctx, &mut form, lang, vec![click(&review, cancel)]);
        let dismissed = profile(&ctx, &mut form, lang, vec![]);
        focused(&dismissed, open);
        assert!(!has_text(&dismissed, confirm));
    }
}

fn focused(out: &FullOutput, name: &str) {
    let id = button(out, name, false);
    assert_eq!(
        out.platform_output.accesskit_update.as_ref().unwrap().focus,
        id,
        "{name}"
    );
    assert!(out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(text)
        if text.galley.job.text == name && s.clip_rect.contains_rect(text.galley.rect.translate(text.pos.to_vec2())))), "clipped: {name}");
}

fn button(out: &FullOutput, name: &str, disabled: bool) -> accesskit::NodeId {
    let nodes = &out.platform_output.accesskit_update.as_ref().unwrap().nodes;
    let (id, node) = nodes
        .iter()
        .find(|(_, n)| n.label() == Some(name) && n.role() == accesskit::Role::Button)
        .unwrap_or_else(|| {
            panic!(
                "missing button {name}: {:?}",
                nodes
                    .iter()
                    .filter_map(|(_, n)| n.label())
                    .collect::<Vec<_>>()
            )
        });
    assert_eq!(node.is_disabled(), disabled, "{name}");
    if !disabled {
        assert!(node.supports_action(accesskit::Action::Click));
    }
    let b = node.bounds().unwrap();
    assert!(
        b.x0 >= 0. && b.x1 <= 320. && b.y0 >= 0. && b.y1 <= 830.,
        "{name}: {b:?}"
    );
    *id
}

fn click(out: &FullOutput, name: &str) -> egui::Event {
    activation(button(out, name, false))
}

fn activation(target_node: accesskit::NodeId) -> egui::Event {
    egui::Event::AccessKitActionRequest(accesskit::ActionRequest {
        action: accesskit::Action::Click,
        target_tree: accesskit::TreeId::ROOT,
        target_node,
        data: None,
    })
}

#[test]
fn d7_disabled_controls_cannot_accept_or_carry_consent() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let lang = Language::En;
    let mut form = ProfileForm::new(None, String::new());
    profile(&ctx, &mut form, lang, vec![]);
    let out = profile(&ctx, &mut form, lang, vec![]);
    profile(
        &ctx,
        &mut form,
        lang,
        vec![click(&out, "About certificate login")],
    );
    let review = profile(&ctx, &mut form, lang, vec![]);
    let disabled = button(&review, "Confirm certificate login", true);
    profile(&ctx, &mut form, lang, vec![activation(disabled)]);
    let refused = profile(&ctx, &mut form, lang, vec![]);
    button(&refused, "Confirm certificate login", true);
    assert!(has_text(&refused, "Unavailable:"));
    let mut replacement = ProfileForm::new(None, String::new());
    let fresh = profile(&ctx, &mut replacement, lang, vec![]);
    button(&fresh, "About certificate login", false);
    assert!(!has_text(&fresh, "Confirm certificate login"));

    let tabs = panes();
    let out = open_info(&ctx, &tabs[0], lang);
    session(
        &ctx,
        &tabs[0],
        lang,
        vec![click(&out, "About digital signing")],
    );
    let review = session(&ctx, &tabs[0], lang, vec![]);
    let disabled = button(&review, "Confirm document signing", true);
    session(&ctx, &tabs[0], lang, vec![activation(disabled)]);
    let refused = session(&ctx, &tabs[0], lang, vec![]);
    button(&refused, "Confirm document signing", true);
    assert!(has_text(&refused, "No document selected"));
    let switched = session(&ctx, &tabs[1], lang, vec![activation(disabled)]);
    assert!(!has_text(&switched, "Confirm document signing"));
}

fn session(ctx: &Context, tab: &Tab, lang: Language, events: Vec<egui::Event>) -> FullOutput {
    frame(ctx, events, |ui| {
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.horizontal(|ui| PtsrApp::session_status(ui, lang, Some(tab), true, "", None));
        });
    })
}

fn open_info(ctx: &Context, tab: &Tab, lang: Language) -> FullOutput {
    let out = session(ctx, tab, lang, vec![]);
    session(
        ctx,
        tab,
        lang,
        vec![click(&out, stage_name(lang, tab.stage))],
    );
    session(ctx, tab, lang, vec![]);
    session(ctx, tab, lang, vec![])
}

fn panes() -> Vec<Tab> {
    let (tx, commands) = std::sync::mpsc::channel::<Command>();
    let mut ws = Workspace::new(tx, std::sync::mpsc::channel().1);
    ws.restore_layout("ptsr-layout;1;0\n1;0;0;\n1;0;1;");
    assert!(commands.try_recv().is_err());
    assert_eq!(ws.tabs.len(), 2);
    for tab in &mut ws.tabs {
        tab.stage = Stage::Connected;
        tab.protocol = Some(Protocol::Ssh);
        tab.title = "Synthetic".into();
    }
    std::mem::take(&mut ws.tabs)
}

#[test]
fn d7_session_signing_is_disabled_and_review_can_be_cancelled() {
    for lang in [Language::En, Language::Ru] {
        let ctx = Context::default();
        ctx.enable_accesskit();
        let tabs = panes();
        let tab = &tabs[0];
        let out = open_info(&ctx, tab, lang);
        assert!(has_text(
            &out,
            lang.text("Подписать документ", "Sign document")
        ));
        assert!(!has_text(
            &out,
            lang.text("Вход по сертификату", "Certificate login")
        ));
        assert!(has_text(
            &out,
            lang.text(
                "нет функции подписи документов ЭЦП",
                "does not support digital document signing"
            )
        ));
        let open = lang.text("Об условиях подписи", "About digital signing");
        let confirm = lang.text("Подтвердить подпись документа", "Confirm document signing");
        let cancel = lang.text("Отмена просмотра подписи", "Cancel signing review");
        session(&ctx, tab, lang, vec![click(&out, open)]);
        // Let the bottom popup reposition after its content height changes.
        session(&ctx, tab, lang, vec![]);
        session(&ctx, tab, lang, vec![]);
        let review = session(&ctx, tab, lang, vec![]);
        focused(&review, cancel);
        assert!(has_text(
            &review,
            lang.text("Документ не выбран", "No document selected")
        ));
        assert!(has_text(
            &review,
            lang.text(
                "к сведениям о сеансе без отключения",
                "to session details without disconnecting"
            )
        ));
        button(&review, confirm, true);
        session(&ctx, tab, lang, vec![click(&review, cancel)]);
        session(&ctx, tab, lang, vec![]);
        session(&ctx, tab, lang, vec![]);
        let dismissed = session(&ctx, tab, lang, vec![]);
        focused(&dismissed, open);
        assert!(!has_text(&dismissed, confirm));
    }
}

#[test]
fn d7_same_tab_new_generation_rejects_old_open_and_cancel() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let lang = Language::En;
    let mut tabs = panes();
    let tab = &mut tabs[0];
    let open = "About digital signing";
    let cancel = "Cancel signing review";
    let original = open_info(&ctx, tab, lang);
    let late_open = click(&original, open);
    session(&ctx, tab, lang, vec![click(&original, open)]);
    let old_review = session(&ctx, tab, lang, vec![]);
    let late_cancel = click(&old_review, cancel);

    tab.ssh_generation += 1;
    let current = open_info(&ctx, tab, lang);
    assert!(!has_text(&current, cancel));
    assert_ne!(
        button(&current, open, false),
        button(&original, open, false)
    );
    session(&ctx, tab, lang, vec![late_open]);
    let untouched = session(&ctx, tab, lang, vec![]);
    assert!(!has_text(&untouched, cancel));
    session(&ctx, tab, lang, vec![click(&untouched, open)]);
    session(&ctx, tab, lang, vec![late_cancel]);
    let review = session(&ctx, tab, lang, vec![]);
    focused(&review, cancel);
    session(&ctx, tab, lang, vec![click(&review, cancel)]);
    let back = session(&ctx, tab, lang, vec![]);
    focused(&back, open);
    assert!(has_text(&back, "Synthetic"));
    assert!(!has_text(&back, cancel));
    assert_eq!(tab.stage, Stage::Connected);
}

#[test]
fn d7_review_does_not_follow_tabs_or_survive_disconnect() {
    let ctx = Context::default();
    ctx.enable_accesskit();
    let mut tabs = panes();
    let lang = Language::En;
    let out = open_info(&ctx, &tabs[0], lang);
    session(
        &ctx,
        &tabs[0],
        lang,
        vec![click(&out, "About digital signing")],
    );
    let review = session(&ctx, &tabs[0], lang, vec![]);
    button(&review, "Confirm document signing", true);
    let other = open_info(&ctx, &tabs[1], lang);
    button(&other, "About digital signing", false);
    assert!(!has_text(&other, "Confirm document signing"));
    let back = open_info(&ctx, &tabs[0], lang);
    button(&back, "About digital signing", false);
    assert!(!has_text(&back, "Confirm document signing"));
    tabs[1].stage = Stage::Closed;
    let closed = open_info(&ctx, &tabs[1], lang);
    assert!(has_text(&closed, "Synthetic"));
    assert!(!has_text(&closed, "Sign document"));
}

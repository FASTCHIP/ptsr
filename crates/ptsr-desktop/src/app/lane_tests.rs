//! Cache-invalidation and virtualized-row bounds. Row counts stay identical across
//! snapshots, so only the epoch can expose a stale index.
use super::tests::{fixture, frame, inspect};
use super::visible::rows;
use super::*;
use eframe::egui::{Pos2 as EPos2, RawInput, Rect, Vec2 as EVec2};

fn tree_text(app: &mut PtsrApp, ctx: &egui::Context, time: f64) -> Vec<String> {
    let out = frame(app, ctx, time, vec![]);
    inspect(&out).0.into_iter().map(|(t, _)| t).collect()
}

fn snapshot_in(app: &PtsrApp, folder: &str, names: &[&str]) -> ptsr_model::Snapshot {
    let template = app.ws.snapshot.profiles[0].clone();
    let mut snapshot = app.ws.snapshot.clone();
    snapshot.folders.clear();
    snapshot.profiles = names
        .iter()
        .enumerate()
        .map(|(i, name)| ProfileMeta {
            id: format!("p{i}"),
            name: (*name).into(),
            folder: folder.into(),
            ..template.clone()
        })
        .collect();
    snapshot
}

#[test]
fn dynamic_groups_menu_keeps_search_private() {
    use super::tests::{click_at, label};
    let (mut app, _tx, rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    app.query = "unrelated text".into();
    let before = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&before, "Группы"));
    let menu = frame(&mut app, &ctx, 0.6, vec![]);
    click_at(&mut app, &ctx, 0.7, label(&menu, "Создать группу"));
    let form = tree_text(&mut app, &ctx, 1.1);
    assert!(form.iter().any(|s| s == "Метка"));
    assert_eq!(form.iter().filter(|s| *s == "unrelated text").count(), 1);
    assert_eq!(app.query, "unrelated text");
    assert!(rx.try_recv().is_err());
}

#[test]
fn favorites_filter_is_independent_of_text_and_does_not_connect() {
    use super::tests::{click_at, label};
    let (mut app, tx, rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let book = snapshot_in(&app, "Ops", &["North", "South"]);
    tx.send(Event::Snapshot(book)).unwrap();
    app.query = "north".into();
    let before = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&before, "Избранное"));
    let empty = frame(&mut app, &ctx, 0.6, vec![]);
    assert!(
        inspect(&empty)
            .0
            .iter()
            .any(|(s, _)| s == "Нет подходящих сессий")
    );
    assert_eq!(app.query, "north");
    click_at(&mut app, &ctx, 0.8, label(&empty, "Избранное"));
    let restored = tree_text(&mut app, &ctx, 1.2);
    assert!(restored.iter().any(|s| s == "North"));
    assert!(!restored.iter().any(|s| s == "South"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn home_search_filters_each_section_without_touching_the_tree() {
    use super::tests::{click_at, label};
    let (mut app, tx, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let mut book = snapshot_in(&app, "Ops/Sub", &["Twin", "Twin", "Other"]);
    book.folder_tags.insert("Ops".into(), vec!["Blue".into()]);
    book.profiles[1].port = 2222;
    book.favorites.insert("p1".into());
    app.ws.recent = vec!["p1".into(), "p2".into()];
    app.query = "Other".into();
    tx.send(Event::Snapshot(book.clone())).unwrap();
    let before = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&before, "Быстрый поиск…"));
    frame(
        &mut app,
        &ctx,
        0.4,
        vec![egui::Event::Text("tWin #BLUE".into())],
    );
    let result = tree_text(&mut app, &ctx, 0.5);
    let ports = |text: &[String]| {
        text.iter()
            .filter(|s| s.starts_with("Twin    "))
            .map(|s| s.ends_with(":2222"))
            .collect::<Vec<_>>()
    };
    assert_eq!(ports(&result), [true, true, false, true]);
    assert!(!result.iter().any(|s| s.starts_with("Other    ")));
    assert_eq!(app.query, "Other");
    book.favorites = ["p0".to_string()].into();
    tx.send(Event::Snapshot(book)).unwrap();
    assert_eq!(
        ports(&tree_text(&mut app, &ctx, 0.6)),
        [true, false, false, true]
    );
    app.ws.recent = vec!["p0".into(), "p1".into()];
    assert_eq!(
        ports(&tree_text(&mut app, &ctx, 0.7)),
        [false, true, false, false, true]
    );
    frame(
        &mut app,
        &ctx,
        0.8,
        vec![egui::Event::Text(" absent".into())],
    );
    let empty = tree_text(&mut app, &ctx, 0.9);
    assert!(ports(&empty).is_empty());
    assert!(empty.iter().any(|s| s == "Нет совпадений"));
    assert!(app.ws.tabs.is_empty() && commands.try_recv().is_err());
}

#[test]
fn tree_rebuilds_folder_rows_when_counts_are_unchanged() {
    let (mut app, tx, _rx) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);

    tx.send(Event::Snapshot(snapshot_in(&app, "Old", &["Alpha One"])))
        .unwrap();
    let first = tree_text(&mut app, &ctx, 0.1);
    assert!(first.iter().any(|t| t.contains("Old")), "{first:?}");
    assert!(first.iter().any(|t| t == "Alpha One"), "{first:?}");

    // Same folder count, same profile count: only the epoch may invalidate the index.
    tx.send(Event::Snapshot(snapshot_in(&app, "New", &["Beta One"])))
        .unwrap();
    let second = tree_text(&mut app, &ctx, 0.2);
    assert!(second.iter().any(|t| t.contains("New")), "{second:?}");
    assert!(
        !second.iter().any(|t| t.contains("Old")),
        "stale folder row: {second:?}"
    );
    assert!(second.iter().any(|t| t == "Beta One"), "{second:?}");
    assert!(
        !second.iter().any(|t| t == "Alpha One"),
        "stale session row: {second:?}"
    );
}

#[test]
fn shift_click_includes_offscreen_favorites_in_tree_order() {
    use super::tests::{click_at, label};
    use egui::{Modifiers, PointerButton, TouchPhase};
    let (mut app, tx, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let mut book = snapshot_in(&app, "", &["Node"]);
    let template = book.profiles[0].clone();
    book.profiles = (0..10_000)
        .map(|i| ProfileMeta {
            id: format!("p{i}"),
            name: format!("Node {i:04}"),
            ..template.clone()
        })
        .collect();
    let expected: Vec<_> = (0..10_000).step_by(100).map(|i| format!("p{i}")).collect();
    book.favorites = expected.iter().cloned().collect();
    tx.send(Event::Snapshot(book)).unwrap();
    let view = frame(&mut app, &ctx, 0.1, vec![]);
    click_at(&mut app, &ctx, 0.2, label(&view, "Избранное"));
    let top = frame(&mut app, &ctx, 0.4, vec![]);
    assert!(app.favorites_only);
    let first = label(&top, "Node 0000");
    click_at(&mut app, &ctx, 0.6, first);
    assert_eq!(app.ws.selected.as_deref(), Some("p0"));
    frame(
        &mut app,
        &ctx,
        0.7,
        vec![egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: EVec2::new(0., -10000.),
            phase: TouchPhase::Move,
            modifiers: Modifiers::NONE,
        }],
    );
    let bottom = frame(&mut app, &ctx, 0.9, vec![]);
    let pos = label(&bottom, "Node 9900");
    frame(&mut app, &ctx, 1., vec![egui::Event::PointerMoved(pos)]);
    let modifiers = Modifiers::SHIFT;
    let events = [true, false].map(|pressed| egui::Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers,
    });
    let _ = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(EPos2::ZERO, EVec2::new(1100., 720.))),
            time: Some(1.1),
            modifiers,
            events: events.into(),
            ..Default::default()
        },
        |ui| app.show(ui),
    );
    assert_eq!(app.ws.selected.as_deref(), Some("p9900"));
    assert_eq!(app.ws.selection.len(), expected.len());
    assert_eq!(app.ws.selection.ids(), expected);
    assert!(app.ws.tabs.is_empty() && commands.try_recv().is_err());
}

#[test]
fn ten_thousand_sessions_keep_filter_and_tree_navigation_bounded() {
    use super::tests::{click_at, label};
    use super::visible::BUILT;

    let (mut app, tx, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let template = app.ws.snapshot.profiles[0].clone();
    let mut snapshot = app.ws.snapshot.clone();
    snapshot.profiles = (0..10_000)
        .map(|i| ProfileMeta {
            name: format!("Node {i:04}"),
            id: format!("p{i}"),
            folder: String::new(),
            ..template.clone()
        })
        .collect();
    tx.send(Event::Snapshot(snapshot)).unwrap();
    frame(&mut app, &ctx, 0.1, vec![]);
    let filter = egui::Id::new("session-filter");
    ctx.memory_mut(|m| m.request_focus(filter));
    frame(&mut app, &ctx, 0.2, vec![egui::Event::Text("Node".into())]);
    assert_eq!(app.query, "Node");
    let mut peak = 0;
    let mut press = |app: &mut PtsrApp, time, key| {
        let event = |pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        BUILT.set(0);
        let start = std::time::Instant::now();
        frame(app, &ctx, time, vec![event(true)]);
        let elapsed = start.elapsed();
        let built = BUILT.get();
        println!(
            "{time} {key:?} rows={built} selected={:?} {elapsed:?}",
            app.ws.selected
        );
        assert!(built > 0);
        peak = peak.max(built);
        frame(app, &ctx, time + 0.01, vec![event(false)]);
        frame(app, &ctx, time + 0.02, vec![])
    };
    press(&mut app, 0.3, Key::Home);
    frame(&mut app, &ctx, 0.35, vec![egui::Event::Text(" ".into())]);
    assert_eq!(app.query, " Node");
    let top = press(&mut app, 0.4, Key::End);
    assert!(ctx.memory(|m| m.has_focus(filter)));
    assert!(app.ws.selected.is_none());
    click_at(&mut app, &ctx, 0.5, label(&top, "Node 0000"));
    assert_eq!(app.ws.selected.as_deref(), Some("p0"));
    let tail = press(&mut app, 0.6, Key::End);
    assert_eq!(app.ws.selected.as_deref(), Some("p9999"));
    let bottom = label(&tail, "Node 9999");
    assert!((0.0..720.0).contains(&bottom.y));
    let prev = press(&mut app, 0.7, Key::ArrowUp);
    assert_eq!(app.ws.selected.as_deref(), Some("p9998"));
    assert!(label(&prev, "Node 9998").y < bottom.y);
    let head = press(&mut app, 0.8, Key::Home);
    assert_eq!(app.ws.selected.as_deref(), Some("p0"));
    assert_eq!(label(&head, "Node 0000").y, label(&top, "Node 0000").y);
    press(&mut app, 0.9, Key::ArrowDown);
    assert_eq!(app.ws.selected.as_deref(), Some("p1"));
    assert!(app.ws.tabs.is_empty() && commands.try_recv().is_err());
    assert!(peak < 150, "tree and Home built {peak} rows in one frame");
}

fn rows_frame(height: f32, len: usize, keep: Option<usize>) -> (Vec<usize>, f32) {
    let ctx = egui::Context::default();
    let mut drawn = Vec::new();
    let mut bottom = 0.0f32;
    let _ = ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(EPos2::ZERO, EVec2::new(400.0, height))),
            ..Default::default()
        },
        |ui| {
            rows(ui, len, keep, |ui, i| {
                drawn.push(i);
                ui.add(Button::new(format!("row {i}")).min_size(EVec2::new(380.0, 20.0)));
            });
            bottom = ui.min_rect().bottom();
        },
    );
    (drawn, bottom)
}

#[test]
fn rows_skip_offscreen_rows_but_reserve_their_height() {
    let (short, short_bottom) = rows_frame(400.0, 2, None);
    assert_eq!(short, vec![0, 1]);
    let step = short_bottom / 2.0;
    assert!(step > 10.0 && step.is_finite(), "step {step}");

    let (drawn, bottom) = rows_frame(400.0, 200, None);
    assert_eq!(drawn.first(), Some(&0), "first row is always drawn");
    assert!(
        drawn.len() < 60,
        "expected a virtualized window, drew {} rows",
        drawn.len()
    );
    let expected = step * 200.0;
    assert!(
        (bottom - expected).abs() <= expected * 0.1,
        "reserved {bottom} is not within 10% of {expected} for skipped rows"
    );
}

#[test]
fn rows_keep_only_the_selected_offscreen_row() {
    let (drawn, bottom) = rows_frame(400.0, 200, Some(150));
    assert!(drawn.contains(&150), "kept row missing: {drawn:?}");
    assert!(
        drawn.len() < 60,
        "keep must not disable virtualization: {}",
        drawn.len()
    );
    let (plain, plain_bottom) = rows_frame(400.0, 200, None);
    assert!(
        (bottom - plain_bottom).abs() < 1.0,
        "keep changed reserved height {bottom} vs {plain_bottom}"
    );
    assert!(plain.len() + 1 >= drawn.len());
}

#[test]
fn rows_below_the_threshold_are_all_drawn_and_an_empty_list_allocates_nothing() {
    let (drawn, _) = rows_frame(400.0, 20, None);
    assert_eq!(drawn, (0..20).collect::<Vec<_>>());

    let (empty, bottom) = rows_frame(400.0, 0, Some(3));
    assert!(empty.is_empty(), "{empty:?}");
    assert!(bottom <= 1.0, "empty list allocated {bottom}");
}

#[test]
fn book122_protocol_and_port_filters_do_not_match_names_or_logins() {
    let (mut app, tx, commands) = fixture();
    let ctx = egui::Context::default();
    frame(&mut app, &ctx, 0., vec![]);
    let mut s = snapshot_in(&app, "Отдел/Сеть", &["Резерв", "Резерв", "Резерв"]);
    s.folder_tags.insert("Отдел".into(), vec!["WEST".into()]);
    s.profiles[1].protocol = Protocol::Rdp;
    s.profiles[1].port = 3389;
    s.profiles[0].username = "rdp".into();
    s.profiles[2].port = 3389;
    for lang in [ptsr_model::Language::Ru, ptsr_model::Language::En] {
        s.settings.language = lang;
        tx.send(Event::Snapshot(s.clone())).unwrap();
        frame(&mut app, &ctx, 0.1, vec![]);
        for (text, want) in [
            ("#West реЗерв proto:RDP port:3389", vec![1]),
            ("протокол:ssh порт:3389 #west", vec![2]),
            ("port:0", vec![]),
            ("port:65536", vec![]),
            ("proto:xyz", vec![]),
            ("ПОРТ:22", vec![0]),
            ("port:3389", vec![1, 2]),
            ("rdp", vec![0, 1]),
        ] {
            let mut home = sidebar::HomeIndex::default();
            home.refresh(&app.ws, text);
            assert_eq!(home.saved, want, "{text}");
            app.query = text.into();
            frame(&mut app, &ctx, 0.2, vec![]);
            let profiles = &app.ws.snapshot.profiles;
            let expected: Vec<_> = want.iter().map(|&i| profiles[i].id.clone()).collect();
            assert_eq!(
                app.book_index.selection_order(profiles, None),
                expected,
                "tree {text}"
            );
            assert!(app.ws.tabs.is_empty());
        }
    }
    assert!(
        commands
            .try_iter()
            .all(|c| matches!(c, Command::Resize { .. }))
    );
}

#[test]
fn book122_accounts_filter_and_key_removal_are_bound_to_the_visible_identity() {
    use super::tests::{click_text, has_text};
    for lang in [ptsr_model::Language::Ru, ptsr_model::Language::En] {
        for layout in ptsr_model::Interface::ALL {
            let (mut app, tx, commands) = fixture();
            let ctx = egui::Context::default();
            let t = |a, b| lang.text(a, b);
            frame(&mut app, &ctx, 0., vec![]);
            let mut s = app.ws.snapshot.clone();
            s.settings.language = lang;
            s.settings.interface = layout;
            s.accounts = [("a", "Иван"), ("b", "Пётр")]
                .into_iter()
                .map(|(id, username)| ptsr_model::AccountMeta {
                    id: id.into(),
                    name: "Server".into(),
                    username: username.into(),
                })
                .collect();
            tx.send(Event::Snapshot(s)).unwrap();
            frame(&mut app, &ctx, 0.1, vec![]);
            app.dialog = Some(Dialog::Accounts);
            app.account_query = "несуществующий".into();
            frame(&mut app, &ctx, 0.2, vec![]);
            assert!(has_text(
                &frame(&mut app, &ctx, 0.3, vec![]),
                t("Совпадений нет", "No matches")
            ));
            click_text(&mut app, &ctx, 0.6, t("Очистить", "Clear"));
            assert!(app.account_query.is_empty());
            app.account_query = " ПЁТР ".into();
            let out = frame(&mut app, &ctx, 0.7, vec![]);
            assert!(has_text(&out, "Пётр") && !has_text(&out, "Иван"));
            click_text(&mut app, &ctx, 1., t("Удалить", "Delete"));
            assert!(matches!(&app.dialog,Some(Dialog::DeleteAccount(a)) if a.id=="b"));
            assert!(commands.try_recv().is_err());
            let list = |suffix: &str| {
                format!(
                    "ptsr-keys;1\nE\t1\ted25519\t{}\tAlpha\t\t/unused/a\nE\t2\ted25519\t{}\tBeta\tСевер{suffix}\t/unused/b\nD\t1\n",
                    "A".repeat(43),
                    "B".repeat(43)
                )
            };
            tx.send(Event::Keys(Some(list("")))).unwrap();
            app.dialog = Some(Dialog::Keys(crate::forms::KeysForm {
                query: "СЕВЕР".into(),
                ..Default::default()
            }));
            for i in 0..4 {
                frame(&mut app, &ctx, 1.1 + i as f64 / 20., vec![]);
            }
            let view = frame(&mut app, &ctx, 1.35, vec![]);
            assert!(has_text(&view, "Beta") && !has_text(&view, "Alpha"));
            let armed = |a: &PtsrApp| matches!(&a.dialog,Some(Dialog::Keys(f)) if f.removal.as_ref().is_some_and(|x|x.id==2));
            let del = t("Удалить", "Delete");
            let confirm = t("Подтвердить удаление", "Confirm deletion");
            click_text(&mut app, &ctx, 1.6, del);
            assert!(armed(&app));
            assert!(commands.try_recv().is_err());
            tx.send(Event::Keys(Some(list("2")))).unwrap();
            frame(&mut app, &ctx, 1.7, vec![]);
            assert!(!armed(&app));
            click_text(&mut app, &ctx, 2., del);
            assert!(armed(&app));
            let Some(Dialog::Keys(f)) = &mut app.dialog else {
                panic!()
            };
            f.query = "/unused/a".into();
            frame(&mut app, &ctx, 2.1, vec![]);
            assert!(!armed(&app));
            let Some(Dialog::Keys(f)) = &mut app.dialog else {
                panic!()
            };
            f.query = "B".repeat(43);
            click_text(&mut app, &ctx, 2.4, del);
            assert!(armed(&app));
            click_text(&mut app, &ctx, 2.7, t("Отмена", "Cancel"));
            assert!(!armed(&app) && app.dialog.is_some());
            assert!(commands.try_recv().is_err());
            click_text(&mut app, &ctx, 3., del);
            click_text(&mut app, &ctx, 3.3, confirm);
            let Command::SaveKeys(text) = commands.try_recv().unwrap() else {
                panic!("expected SaveKeys")
            };
            let keys = ptsr_model::keys::KeyList::parse(&text).unwrap();
            assert_eq!(keys.len(), 1);
            assert_eq!(keys.default_id(), Some(1));
            assert!(keys.get(2).is_none());
            assert!(!app.ws.keys.loaded());
            assert!(commands.try_recv().is_err());
            assert!(app.ws.tabs.is_empty());
        }
    }
}

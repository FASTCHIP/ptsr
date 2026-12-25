use super::*;
use egui::Modifiers;

#[test]
fn toolbar_neighbours_stay_visible_for_a_connected_session() {
    for lang in [Language::Ru, Language::En] {
        for layout in ptsr_model::Interface::ALL {
            let (mut app, ctx, _events, _commands, _pane) = comparison_fixture();
            ctx.enable_accesskit();
            app.ws.snapshot.settings.interface = layout;
            app.ws.snapshot.settings.language = lang;
            app.ws.snapshot.settings.ui_font_weight = ptsr_model::UiFontWeight::Bold;
            let mut time = 0.25;
            for width in [
                433., 510., 540., 650., 651., 765., 805., 930., 944., 1060., 1100., 1333.,
            ] {
                let size = Vec2::new(width, if width == 433. { 280. } else { 550. });
                time += 0.1;
                frame_at(&mut app, &ctx, time, vec![], size);
                time += 0.1;
                let view = frame_at(&mut app, &ctx, time, vec![], size);
                let mut shown = Vec::new();
                for (_, n) in &view
                    .platform_output
                    .accesskit_update
                    .as_ref()
                    .unwrap()
                    .nodes
                {
                    if n.role() != egui::accesskit::Role::Button {
                        continue;
                    }
                    let Some(b) = n.bounds() else { continue };
                    if b.y0 < 2. || b.y0 > 17. {
                        continue;
                    }
                    let name = n.label().unwrap_or("?");
                    assert!(
                        b.x0 >= 0. && b.x1 <= f64::from(width) + 0.01,
                        "{layout:?} {lang:?} {width} {name} {b:?}"
                    );
                    assert!(
                        shown
                            .iter()
                            .all(|(left, right)| *right <= b.x0 + 0.01 || b.x1 <= *left + 0.01),
                        "toolbar overlap {width} {layout:?} {name}"
                    );
                    shown.push((b.x0, b.x1));
                }
                assert!(shown.len() >= 3, "{layout:?} {width} {shown:?}");
                if width <= 650. {
                    assert!(
                        visible_label(&view, "SFTP", size).is_some(),
                        "SFTP missing for {width} {layout:?}"
                    );
                }
            }
        }
    }
}

fn rows(app: &mut PtsrApp, pane: PaneId) {
    let t = &mut app.ws.tab_mut(pane).unwrap().sftp;
    let entry = |name: &str, d| Entry {
        name: name.into(),
        is_dir: d,
        mode: Some(if d { 0o40755 } else { 0o100600 }),
        size: Some(if d { 0 } else { 7 }),
    };
    t.entries = vec![
        entry("logs", true),
        entry("tools", true),
        entry("a.txt", false),
        entry("b.txt", false),
        entry("c.txt", false),
    ];
    t.branches
        .insert("/test/logs".into(), vec![entry("child.txt", false)]);
    t.branch_listings.insert("/test/logs".into(), 117);
}
fn pick(app: &mut PtsrApp, ctx: &egui::Context, at: f64, name: &str, mods: Modifiers) {
    let view = frame(app, ctx, at - 0.05, vec![]);
    let pos = visible_label(&view, name, egui::vec2(1100., 720.))
        .unwrap_or_else(|| panic!("row {name} not visible"));
    frame(app, ctx, at - 0.02, vec![egui::Event::PointerMoved(pos)]);
    let mut events = click(pos);
    for e in &mut events {
        if let egui::Event::PointerButton { modifiers, .. } = e {
            *modifiers = mods;
        }
    }
    // The modifier can already be released at the end of the frame.
    frame(app, ctx, at, events);
}
fn without_resize(rx: &Receiver<Command>) -> Vec<Command> {
    rx.try_iter()
        .filter(|c| !matches!(c, Command::Resize { .. }))
        .collect()
}
fn marked(app: &PtsrApp, pane: PaneId) -> Vec<&str> {
    app.ws
        .tab(pane)
        .unwrap()
        .sftp
        .marked
        .iter()
        .map(String::as_str)
        .collect()
}
#[test]
fn mixed_ctrl_shift_delete_cancel_confirm_and_refresh() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    rows(&mut app, pane);
    pick(&mut app, &ctx, 0.2, "▱ tools", Modifiers::NONE);
    pick(&mut app, &ctx, 0.7, "b.txt", Modifiers::CTRL);
    assert_eq!(marked(&app, pane), ["/test/b.txt", "/test/tools"]);
    pick(&mut app, &ctx, 1.2, "b.txt", Modifiers::CTRL);
    assert_eq!(marked(&app, pane), ["/test/tools"]);
    pick(&mut app, &ctx, 1.7, "b.txt", Modifiers::SHIFT);
    assert_eq!(
        marked(&app, pane),
        ["/test/a.txt", "/test/b.txt", "/test/tools"]
    );
    frame(&mut app, &ctx, 1.85, plain_key(Key::Delete));
    frame(&mut app, &ctx, 1.9, vec![]);
    let view = frame(&mut app, &ctx, 2., vec![]);
    for txt in [
        "/test/a.txt",
        "/test/b.txt",
        "/test/tools/",
        "Удалить с содержимым",
    ] {
        assert!(
            visible_label(&view, txt, egui::vec2(1100., 720.)).is_some(),
            "missing: {txt}"
        );
    }
    assert!(!has_text(&view, "/test/c.txt"));
    assert!(without_resize(&commands).is_empty());
    click_at(&mut app, &ctx, 2.1, label(&view, "Отмена"));
    assert!(app.dialog.is_none());
    assert!(without_resize(&commands).is_empty());
    let listed = frame(&mut app, &ctx, 2.4, vec![]);
    click_at(&mut app, &ctx, 2.5, label(&listed, "Удалить (3)"));
    frame(&mut app, &ctx, 2.6, vec![]);
    let shown = frame(&mut app, &ctx, 2.7, vec![]);
    click_at(&mut app, &ctx, 2.8, label(&shown, "Удалить с содержимым"));
    let sent = without_resize(&commands);
    let [
        Command::DeleteSelection {
            pane: id,
            selection,
        },
    ] = sent.as_slice()
    else {
        panic!("expected one selection {sent:?}")
    };
    assert_eq!((*id, selection.root.as_str()), (pane, "/test"));
    assert_eq!(
        selection
            .targets
            .iter()
            .map(|t| t.entry.name.as_str())
            .collect::<Vec<_>>(),
        ["tools", "a.txt", "b.txt"]
    );
    let finish = |listing| Event::RemovalFinished {
        pane,
        root: "/test".into(),
        listing,
        message: "partial outcome".into(),
    };
    app.ws.event(finish(selection.listing + 1));
    assert!(without_resize(&commands).is_empty());
    app.ws.event(finish(selection.listing));
    app.ws.event(finish(selection.listing));
    let reload = without_resize(&commands);
    assert!(
        matches!(reload.as_slice(),[Command::ListDir{pane:p,path,..}] if *p==pane && path=="/test")
    );
    assert!(marked(&app, pane).is_empty());
    assert_eq!(app.ws.tab(pane).unwrap().sftp.message, "partial outcome");
}
#[test]
fn range_uses_expanded_order_and_discards_collapsed_targets() {
    let (mut app, ctx, _events, commands, pane) = comparison_fixture();
    rows(&mut app, pane);
    pick(&mut app, &ctx, 0.2, "a.txt", Modifiers::NONE);
    pick(&mut app, &ctx, 0.7, "child.txt", Modifiers::SHIFT);
    assert_eq!(
        marked(&app, pane),
        ["/test/a.txt", "/test/logs/child.txt", "/test/tools"]
    );
    pick(
        &mut app,
        &ctx,
        1.2,
        "c.txt",
        Modifiers::CTRL | Modifiers::SHIFT,
    );
    assert_eq!(
        marked(&app, pane),
        [
            "/test/a.txt",
            "/test/b.txt",
            "/test/c.txt",
            "/test/logs/child.txt",
            "/test/tools"
        ]
    );
    app.ws.tab_mut(pane).unwrap().sftp.collapse("/test/logs");
    assert_eq!(
        marked(&app, pane),
        ["/test/a.txt", "/test/b.txt", "/test/c.txt", "/test/tools"]
    );
    pick(&mut app, &ctx, 1.7, "a.txt", Modifiers::NONE);
    pick(&mut app, &ctx, 2.2, "a.txt", Modifiers::CTRL);
    assert!(marked(&app, pane).is_empty());
    frame(&mut app, &ctx, 2.4, plain_key(Key::Delete));
    assert!(app.dialog.is_none());
    assert!(without_resize(&commands).is_empty());
}
#[test]
fn menu_keeps_selected_files_but_an_unmarked_folder_is_one_explicit_target() {
    for (name, expected) in [("a.txt", vec!["a.txt", "c.txt"]), ("▱ logs", vec!["logs"])] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        rows(&mut app, pane);
        pick(&mut app, &ctx, 0.2, "a.txt", Modifiers::NONE);
        pick(&mut app, &ctx, 0.7, "c.txt", Modifiers::CTRL);
        let view = frame(&mut app, &ctx, 0.9, vec![]);
        secondary_click_at(&mut app, &ctx, 1., label(&view, name));
        let menu = frame(&mut app, &ctx, 1.1, vec![]);
        click_at(&mut app, &ctx, 1.2, label(&menu, "Удалить…"));
        let Some(Dialog::RemoveSelection { selection, .. }) = &app.dialog else {
            panic!("missing confirmation")
        };
        assert_eq!(
            selection
                .targets
                .iter()
                .map(|t| t.entry.name.as_str())
                .collect::<Vec<_>>(),
            expected
        );
        frame(&mut app, &ctx, 1.3, vec![]);
        let ask = frame(&mut app, &ctx, 1.4, vec![]);
        assert!(without_resize(&commands).is_empty());
        let action = if expected.len() == 1 {
            "Удалить с содержимым"
        } else {
            "Удалить выбранное"
        };
        click_at(&mut app, &ctx, 1.5, label(&ask, action));
        let sent = without_resize(&commands);
        assert!(
            matches!(sent.as_slice(),[Command::DeleteSelection{selection,..}] if selection.targets.len()==expected.len())
        );
    }
}
#[test]
fn stale_removal_dialog_cannot_follow_a_refresh_or_a_reconnect() {
    for which in 0..3 {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        rows(&mut app, pane);
        pick(&mut app, &ctx, 0.2, "▱ logs", Modifiers::NONE);
        frame(&mut app, &ctx, 0.35, plain_key(Key::Delete));
        assert!(matches!(&app.dialog, Some(Dialog::RemoveSelection { .. })));
        match which {
            0 => app.ws.tab_mut(pane).unwrap().sftp.entries[0].is_dir = false,
            1 => app.ws.tab_mut(pane).unwrap().sftp.listing = Some(99999),
            _ => app.ws.event(Event::TransferChannelClosed(pane)),
        }
        frame(&mut app, &ctx, 0.45, vec![]);
        let ask = frame(&mut app, &ctx, 0.55, vec![]);
        if app.dialog.is_some() {
            assert!(has_text(&ask, "Список или сеанс изменился"));
            click_at(&mut app, &ctx, 0.65, label(&ask, "Удалить с содержимым"));
        }
        assert!(
            commands
                .try_iter()
                .all(|c| !matches!(c, Command::DeleteSelection { .. } | Command::Delete { .. }))
        );
    }
}
#[test]
fn accounts_is_one_click_in_both_languages_all_layouts_and_at_small_widths() {
    for lang in [Language::Ru, Language::En] {
        for layout in ptsr_model::Interface::ALL {
            for width in [433., 650., 690., 940., 1100.] {
                let (mut app, _events, commands) = fixture();
                let ctx = egui::Context::default();
                ctx.enable_accesskit();
                let size = Vec2::new(width, if width == 433. { 280. } else { 600. });
                frame_at(&mut app, &ctx, 0., vec![], size);
                app.ws.snapshot.settings.interface = layout;
                app.ws.snapshot.settings.language = lang;
                app.account_query = "old".into();
                frame_at(&mut app, &ctx, 0.1, vec![], size);
                let shown = frame_at(&mut app, &ctx, 0.2, vec![], size);
                let title = lang.text("Учётные записи", "Accounts");
                let tree = shown.platform_output.accesskit_update.as_ref().unwrap();
                let nodes: Vec<_> = tree
                    .nodes
                    .iter()
                    .filter(|(_, n)| {
                        n.label() == Some(title)
                            && n.supports_action(egui::accesskit::Action::Click)
                    })
                    .collect();
                assert_eq!(nodes.len(), 1, "{width} {layout:?} {title}");
                let b = nodes[0].1.bounds().unwrap();
                assert!(b.x0 >= 0. && b.x1 <= f64::from(width) && b.y1 <= 55. && b.width() >= 18.);
                if width >= 1100. {
                    assert!(visible_label(&shown, title, size).is_some());
                }
                let pt = Pos2::new((b.x0 + b.x1) as f32 * 0.5, (b.y0 + b.y1) as f32 * 0.5);
                click_at_size(&mut app, &ctx, 0.3, pt, size);
                assert!(
                    matches!(app.dialog, Some(Dialog::Accounts)),
                    "{width} {layout:?} {title}"
                );
                assert!(app.account_query.is_empty());
                let open = frame_at(&mut app, &ctx, 0.45, vec![], size);
                assert!(has_text(
                    &open,
                    lang.text("Книга учётных записей", "Account book")
                ));
                assert!(commands.try_recv().is_err());
            }
        }
    }
}
#[test]
fn session_rows_have_visible_separators_in_tree_and_home_in_every_palette() {
    for theme in [Theme::Light, Theme::Dark, Theme::BlackGreen] {
        let (mut app, events, commands) = fixture();
        let ctx = egui::Context::default();
        frame(&mut app, &ctx, 0., vec![]);
        let mut book = app.ws.snapshot.clone();
        book.settings.theme = theme;
        let mut other = book.profiles[0].clone();
        other.name = "Second QA".into();
        other.id = "ssh-2".into();
        book.profiles.push(other);
        events.send(Event::Snapshot(book)).unwrap();
        frame(&mut app, &ctx, 0.1, vec![]);
        let shown = frame(&mut app, &ctx, 0.2, vec![]);
        let texts = inspect(&shown).0;
        for (one, two) in [
            ("QA target", "Second QA"),
            (
                "QA target    qa@fixture.invalid:22",
                "Second QA    qa@fixture.invalid:22",
            ),
        ] {
            let pos = |n: &str| {
                texts
                    .iter()
                    .find(|(s, _)| s == n)
                    .unwrap_or_else(|| panic!("missing row {n}"))
                    .1
            };
            let a = pos(one);
            let b = pos(two);
            assert!(a.y < b.y);
            let divider=shown.shapes.iter().any(|c|matches!(&c.shape,Shape::LineSegment{points:[l,r],stroke} if l.y==r.y && l.y>a.y && l.y<b.y && l.x<a.x && r.x>a.x && r.x-l.x>100. && stroke.color.a()>35 && c.clip_rect.contains(Pos2::new(a.x,l.y))));
            assert!(divider, "{theme:?}: {one} at {a:?} {b:?}");
        }
        click_at(&mut app, &ctx, 0.35, label(&shown, "Second QA"));
        assert_eq!(app.ws.selected.as_deref(), Some("ssh-2"));
        assert!(commands.try_recv().is_err());
    }
}

#[test]
fn single_file_confirm_is_bound_to_the_listing_and_entry() {
    for case in [
        "refreshed-and-resized",
        "new-listing",
        "metadata",
        "nested",
        "pending",
        "fresh",
    ] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        rows(&mut app, pane);
        let nested = case == "nested";
        let leaf = if nested { "child.txt" } else { "a.txt" };
        let parent = if nested { "/test/logs" } else { "/test" };
        let expected = format!("{parent}/{leaf}");
        let old_listing = app.ws.tab(pane).unwrap().sftp.listing.unwrap();
        pick(&mut app, &ctx, 0.2, leaf, Modifiers::NONE);
        frame(&mut app, &ctx, 0.35, plain_key(Key::Delete));
        frame(&mut app, &ctx, 0.42, vec![]);
        let first = frame(&mut app, &ctx, 0.55, vec![]);
        assert!(has_text(&first, &expected));
        assert!(without_resize(&commands).is_empty());
        match case {
            "metadata" => app.ws.tab_mut(pane).unwrap().sftp.entries[2].size = Some(8),
            "nested" => app.ws.tab_mut(pane).unwrap().sftp.collapse(parent),
            "fresh" => {}
            _ => {
                let mut entries = app.ws.tab(pane).unwrap().sftp.entries.clone();
                app.ws.list(pane, "/test".into());
                let sent = without_resize(&commands);
                let [
                    Command::ListDir {
                        pane: p,
                        request,
                        path,
                    },
                ] = sent.as_slice()
                else {
                    panic!("expected one refresh")
                };
                assert_eq!((*p, path.as_str()), (pane, "/test"));
                assert_ne!(*request, old_listing);
                if case != "pending" {
                    if case == "refreshed-and-resized" {
                        entries[2].size = Some(8);
                    }
                    app.ws.event(Event::Directory {
                        pane,
                        request: *request,
                        path: path.clone(),
                        entries,
                    });
                }
            }
        }
        frame(&mut app, &ctx, 0.66, vec![]);
        let view = frame(&mut app, &ctx, 0.8, vec![]);
        click_at(&mut app, &ctx, 0.92, label(&view, "Удалить"));
        let sent = without_resize(&commands);
        if case == "fresh" {
            let [
                Command::DeleteSelection {
                    pane: id,
                    selection,
                },
            ] = sent.as_slice()
            else {
                panic!("confirmation lost its snapshot")
            };
            assert_eq!(
                (*id, selection.listing, selection.root.as_str()),
                (pane, old_listing, "/test")
            );
            let [row] = selection.targets.as_slice() else {
                panic!("single file only")
            };
            assert_eq!(
                (
                    row.parent.as_str(),
                    row.entry.name.as_str(),
                    row.entry.is_dir,
                    row.entry.size,
                    row.entry.mode
                ),
                (parent, leaf, false, Some(7), Some(0o100600))
            );
            assert!(app.dialog.is_none());
        } else {
            assert!(
                sent.is_empty(),
                "stale single file escaped confirmation: {case}: {sent:?}"
            );
            assert!(app.dialog.is_some() && has_text(&view, "Список или сеанс изменился"));
        }
    }
}

#[test]
fn branch_refresh_retires_confirmed_child_without_changing_the_root() {
    for refresh in [true, false] {
        let (mut app, ctx, _events, commands, pane) = comparison_fixture();
        rows(&mut app, pane);
        let branch = "/test/logs";
        let root_id = app.ws.tab(pane).unwrap().sftp.listing.unwrap();
        let reload = |app: &mut PtsrApp| {
            let entries = app.ws.tab(pane).unwrap().sftp.branches[branch].clone();
            app.ws.refresh_dir(pane, branch.into());
            let sent = without_resize(&commands);
            let [
                Command::ListDir {
                    pane: id,
                    request,
                    path,
                },
            ] = sent.as_slice()
            else {
                panic!("expected a single branch request")
            };
            assert_eq!((*id, path.as_str()), (pane, branch));
            app.ws.event(Event::Directory {
                pane,
                request: *request,
                path: path.clone(),
                entries,
            });
            *request
        };
        let shown_id = reload(&mut app);
        pick(&mut app, &ctx, 0.3, "child.txt", Modifiers::NONE);
        frame(&mut app, &ctx, 0.5, plain_key(Key::Delete));
        let opened = frame(&mut app, &ctx, 0.7, vec![]);
        assert!(has_text(&opened, "/test/logs/child.txt") && without_resize(&commands).is_empty());
        if refresh {
            assert_ne!(reload(&mut app), shown_id);
        }
        assert_eq!(app.ws.tab(pane).unwrap().sftp.listing, Some(root_id));
        frame(&mut app, &ctx, 0.85, vec![]);
        let view = frame(&mut app, &ctx, 1.0, vec![]);
        click_at(&mut app, &ctx, 1.2, label(&view, "Удалить"));
        let sent = without_resize(&commands);
        if refresh {
            assert!(sent.is_empty(), "stale branch command: {sent:?}");
            assert!(app.dialog.is_some() && has_text(&view, "Список или сеанс изменился"));
        } else {
            let [
                Command::DeleteSelection {
                    pane: id,
                    selection,
                },
            ] = sent.as_slice()
            else {
                panic!("one fresh command")
            };
            assert_eq!((*id, selection.listing), (pane, root_id));
            let [target] = selection.targets.as_slice() else {
                panic!("only the selected child")
            };
            assert_eq!(target.parent_listing, shown_id);
            assert_eq!(
                (target.parent.as_str(), target.entry.name.as_str()),
                (branch, "child.txt")
            );
        }
    }
}

use super::*;
use crate::rdp_delivery::{Direction::*, Inbox, Receipt, Sample};
use ptsr_model::rdp::{DriveAccess::*, clipboard::Policy};

#[test]
fn file_clip_ui_checked_login_selection_confirmation_and_revocation() {
    use ptsr_model::rdp::clipboard::files::*;
    let (mut app, ctx, tx, commands) = fixture_rdp();
    app.ws.pick("rdp");
    select(&mut app, &ctx, 0.4, "PTSR  ▾");
    frame(&mut app, &ctx, 0.5, vec![]);
    select(&mut app, &ctx, 0.8, "Файл RDP…");
    let out = frame(&mut app, &ctx, 1.0, vec![]);
    assert!(!has_text(&out, "Подключить разово"));
    select(&mut app, &ctx, 1.3, "Разрешить предложение файла");
    select(&mut app, &ctx, 1.6, "Разрешить приём файла");
    select(&mut app, &ctx, 1.9, "Подключить разово");
    let pane = app.ws.active.unwrap();
    let mut link = commands
        .try_iter()
        .find_map(|c| match c {
            Command::PrepareFileClip { pane: p, link, .. } if p == pane => Some(link),
            _ => None,
        })
        .unwrap();
    assert!(
        matches!(commands.try_recv(), Ok(Command::ConnectChecked { pane: p, .. }) if p == pane)
    );
    connect(&tx, pane);
    let mut view = FileView {
        generation: Generation::default(),
        policy: link.policy(),
        state: FileState::Idle,
    };
    assert!(view.policy.send && view.policy.receive);
    link.publish(Some(view.clone()), None);
    let item = MemoryFile {
        name: "data.bin".into(),
        bytes: vec![0, 255, 1],
    };
    assert!(app.attach_rdp_file(pane, item));
    assert!(app.take_rdp_attachment(pane).is_none());
    select(&mut app, &ctx, 2.3, "Выбрать вложение");
    assert!(link.decision(false).is_none());
    select(&mut app, &ctx, 2.6, "Предложить один раз");
    let FileAction::Offer(file) = link.decision(false).unwrap().action else {
        panic!("expected one selection");
    };
    assert!(file.bytes == [0, 255, 1]);
    assert!(app.take_rdp_attachment(pane).is_none());
    let remote = || MemoryFile {
        name: "remote.bin".into(),
        bytes: vec![8, 13, 21, 34],
    };
    view.generation = Generation::default();
    view.state = FileState::Offered;
    link.publish(Some(view.clone()), Some(file));
    assert!(app.take_rdp_attachment(pane).is_none());
    select(&mut app, &ctx, 2.9, "Запросить имя и размер");
    let inspect = link.decision(false).unwrap();
    assert!(matches!(inspect.action, FileAction::Inspect));
    view.state = FileState::Confirm {
        name: remote().name,
        size: remote().bytes.len(),
    };
    link.publish(Some(view.clone()), None);
    select(&mut app, &ctx, 3.2, "Принять в память");
    let confirm = link.decision(false).unwrap();
    assert!(matches!(confirm.action, FileAction::Accept));
    assert!(confirm.generation == inspect.generation);
    view.state = FileState::Complete;
    link.publish(Some(view), Some(remote()));
    assert!(app.take_rdp_attachment(pane).is_none());
    select(&mut app, &ctx, 3.5, "Забрать в память");
    let collect = link.decision(false).unwrap();
    assert!(matches!(collect.action, FileAction::Collect));
    assert!(app.take_rdp_attachment(pane).is_none());
    link.publish(None, Some(remote()));
    let out = frame(&mut app, &ctx, 3.6, vec![]);
    assert!(has_text(&out, "Получено в память"));
    assert!(!has_text(&out, "Выбрать вложение"));
    assert!(!has_text(&out, "Предложить один раз"));
    let received = app.take_rdp_attachment(pane).unwrap();
    assert!(received.name == remote().name && received.bytes == remote().bytes);
    assert!(app.take_rdp_attachment(pane).is_none());
    link.publish(None, Some(remote()));
    assert!(app.take_rdp_attachment(pane).is_none());
    assert!(link.decision(false).is_none());
    select(&mut app, &ctx, 3.9, "Отключить файлы RDP");
    assert!(!link.policy().enabled());
}

#[cfg(windows)]
#[test]
fn file_clip_drop_needs_fresh_position_and_two_confirmations() {
    use ptsr_model::rdp::clipboard::files::*;
    let (mut app, ctx, tx, commands) = fixture_rdp();
    app.pick_profile("rdp", true);
    let other = app.ws.active.unwrap();
    app.ws.pick("rdp");
    select(&mut app, &ctx, 0.4, "PTSR  ▾");
    frame(&mut app, &ctx, 0.5, vec![]);
    select(&mut app, &ctx, 0.8, "Файл RDP…");
    select(&mut app, &ctx, 1.3, "Разрешить предложение файла");
    select(&mut app, &ctx, 1.6, "Подключить разово");
    let pane = app.ws.active.unwrap();
    assert_ne!(pane, other);
    let mut link = commands
        .try_iter()
        .find_map(|c| match c {
            Command::PrepareFileClip { pane: p, link, .. } if p == pane => Some(link),
            _ => None,
        })
        .unwrap();
    assert!(link.policy().send && !link.policy().receive);
    connect(&tx, pane);
    let mut view = FileView {
        generation: Generation::default(),
        policy: link.policy(),
        state: FileState::Idle,
    };
    link.publish(Some(view.clone()), None);
    let own = crate::rdp_delivery::file_clip::drop_fixture();
    let path = own.path().join("sample.bin");
    std::fs::write(&path, [1, 0, 255]).unwrap();
    let zone = "⇩ Перетащите один файл RDP (до 4 МиБ)";
    let initial = frame(&mut app, &ctx, 2.2, vec![]);
    assert!(has_text(&initial, zone));
    assert!(!has_text(&initial, "Только из памяти"));
    let read = "Прочитать в память";
    let offer = "Предложить один раз";
    let pos = label(&frame(&mut app, &ctx, 2.3, vec![]), zone);
    let moved = || vec![egui::Event::PointerMoved(pos)];
    let drop_at = |app: &mut PtsrApp, time, events, focused, count| {
        ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(1100.0, 720.0))),
                time: Some(time),
                focused,
                events,
                dropped_files: vec![
                    egui::DroppedFile {
                        path: Some(path.clone()),
                        ..Default::default()
                    };
                    count
                ],
                ..Default::default()
            },
            |ui| app.show(ui),
        )
    };
    frame(&mut app, &ctx, 2.4, moved());
    drop_at(&mut app, 2.5, vec![], true, 1);
    drop_at(&mut app, 2.6, moved(), true, 2);
    let idle = frame(&mut app, &ctx, 2.7, vec![]);
    assert!(has_text(&idle, zone) && !has_text(&idle, read));
    drop_at(&mut app, 2.8, moved(), false, 1);
    assert!(!has_text(&frame(&mut app, &ctx, 2.9, vec![]), read));
    let await_confirmation = |app: &mut PtsrApp, start: f64| {
        assert!((1..100).any(|n| {
            let out = frame(app, &ctx, start + f64::from(n) * 0.001, vec![]);
            assert!(!has_text(&out, offer));
            has_text(&out, read)
        }));
    };
    drop_at(&mut app, 3.0, moved(), true, 1);
    await_confirmation(&mut app, 3.0);
    app.ws.focus(other);
    app.ws.focus(pane);
    assert!(!has_text(&frame(&mut app, &ctx, 3.2, vec![]), read));
    drop_at(&mut app, 3.3, moved(), true, 1);
    await_confirmation(&mut app, 3.3);
    view.generation = Generation::default();
    link.publish(Some(view), None);
    assert!(!has_text(&frame(&mut app, &ctx, 3.5, vec![]), read));
    drop_at(&mut app, 3.6, moved(), true, 1);
    await_confirmation(&mut app, 3.6);
    assert!(link.decision(false).is_none());
    select(&mut app, &ctx, 4.0, read);
    assert!((1..100).any(|n| {
        let out = frame(&mut app, &ctx, 4.0 + f64::from(n) * 0.01, vec![]);
        has_text(&out, offer)
    }));
    assert!(app.take_rdp_attachment(pane).is_none());
    assert!(link.decision(false).is_none());
    select(&mut app, &ctx, 5.2, offer);
    assert!(link.decision(true).is_none());
    let FileAction::Offer(file) = link.decision(false).unwrap().action else {
        panic!("expected a local file");
    };
    assert!(file.name == "sample.bin" && file.bytes == [1, 0, 255]);
    assert!(link.decision(false).is_none());
    assert!(app.take_rdp_attachment(pane).is_none());
    tx.send(Event::State {
        pane,
        stage: Stage::Connecting,
        message: String::new(),
    })
    .unwrap();
    frame(&mut app, &ctx, 5.4, vec![]);
    assert!(!link.policy().enabled());
}

fn connect(tx: &Sender<Event>, pane: PaneId) {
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
}

fn text_access(tx: &Sender<Event>, pane: PaneId, to_remote: bool, to_local: bool, ready: bool) {
    tx.send(Event::RdpTextAccess {
        pane,
        policy: Policy {
            to_remote,
            to_local,
        },
        ready,
    })
    .unwrap();
}

fn select(app: &mut PtsrApp, ctx: &egui::Context, time: f64, action: &str) {
    let out = frame(app, ctx, time - 0.1, vec![]);
    click_at(app, ctx, time, label(&out, action));
}

fn file() -> Sample {
    Sample::File {
        name: "example.bin".into(),
        bytes: vec![0, 255, 4, 33],
    }
}

fn resource() -> Sample {
    Sample::Resource {
        name: "элемент.bin".into(),
        bytes: vec![1, 0, 7, 0, 3],
    }
}

fn text() -> Sample {
    Sample::Text("Тест 🦀".into())
}

#[test]
fn busy_stop_withdraws_only_matching_partial_delivery_without_claiming_admission() {
    for (make, action, stop, unrelated, pending) in [
        (
            text as fn() -> Sample,
            "Принять текст",
            "Остановить обмен текстом",
            "Отключить P:",
            "Остановка обмена текстом не подтверждена",
        ),
        (
            file,
            "Принять файл",
            "Отключить P:",
            "Остановить обмен текстом",
            "Отключение P: не подтверждено",
        ),
        (
            resource,
            "Принять в P:",
            "Отключить P:",
            "Остановить обмен текстом",
            "Отключение P: не подтверждено",
        ),
    ] {
        let (source, ctx, _events, _commands) = fixture_rdp();
        // The synthetic open command occupies the only slot; no worker runs.
        let (sender, _queue) = ptsr_model::command_queue::channel(1);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut app = PtsrApp::new(sender, rx);
        app.ws.event(Event::Snapshot(source.ws.snapshot.clone()));
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        connect(&tx, pane);
        text_access(&tx, pane, false, true, true);
        tx.send(Event::RdpDriveAccess {
            pane,
            access: Some(WritableFolder),
        })
        .unwrap();
        let mut old = app.offer_rdp_sample(pane, FromSession, make()).unwrap();
        select(&mut app, &ctx, 0.5, action);
        let receipt = old.receive(&mut app, 0, 2).unwrap();
        select(&mut app, &ctx, 1.0, unrelated);
        assert_eq!(old.confirmed_progress(&mut app), Some(receipt));
        app.ws.notice.clear();
        select(&mut app, &ctx, 1.5, stop);
        assert!(app.ws.notice.contains("Служба занята"));
        assert!(!old.is_attached());
        assert!(!has_text(&frame(&mut app, &ctx, 1.6, vec![]), pending));
        assert_eq!(old.receive(&mut app, 2, 99), None);
        assert!(old.take().is_none());
        let mut fresh = app.offer_rdp_sample(pane, FromSession, make()).unwrap();
        assert_eq!(fresh.receive(&mut app, 0, 99), None);
        select(&mut app, &ctx, 2.0, action);
        assert_eq!(
            fresh.receive(&mut app, 0, 99).unwrap().accepted,
            receipt.total
        );
        assert!(fresh.take() == Some(make()));
    }
}

#[test]
fn delayed_release_after_tab_switch_cannot_confirm_replacement() {
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let other = app.ws.active.unwrap();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    connect(&tx, pane);
    text_access(&tx, pane, true, false, true);
    let mut old = app.offer_rdp_sample(pane, ToSession, text()).unwrap();
    let out = frame(&mut app, &ctx, 0.3, vec![]);
    let pos = label(&out, "Отправить текст");
    frame(&mut app, &ctx, 0.4, vec![egui::Event::PointerMoved(pos)]);
    frame(
        &mut app,
        &ctx,
        0.5,
        vec![mouse(pos, PointerButton::Primary, true)],
    );
    app.ws.focus(other);
    assert!(!old.is_attached());
    app.ws.focus(pane);
    let mut new = app.offer_rdp_sample(pane, ToSession, text()).unwrap();
    assert_ne!(old.receiver_id(), new.receiver_id());
    frame(
        &mut app,
        &ctx,
        0.6,
        vec![mouse(pos, PointerButton::Primary, false)],
    );
    assert!(old.receive(&mut app, 0, 100).is_none());
    assert!(new.receive(&mut app, 0, 100).is_none());
    select(&mut app, &ctx, 1.0, "Отправить текст");
    assert!(new.receive(&mut app, 0, 100).is_some());
    assert!(new.take() == Some(text()));
    assert!(old.take().is_none());
}

#[test]
fn independent_receivers_all_modes_cancel_then_deliver_only_selected_item() {
    let (mut a, ctx_a, tx_a, _cmd_a) = fixture_rdp();
    let (mut b, ctx_b, tx_b, _cmd_b) = fixture_rdp();
    b.ws.snapshot.settings.language = Language::En;
    for (app, tx) in [(&mut a, &tx_a), (&mut b, &tx_b)] {
        app.pick_profile("rdp", true);
        connect(tx, app.ws.active.unwrap());
    }
    let pane = a.ws.active.unwrap();
    assert_eq!(b.ws.active, Some(pane));
    let mut time = 0.5;
    for (access, direction, ru, en) in [
        (None, ToSession, "Отправить текст", "Send text"),
        (None, FromSession, "Принять текст", "Receive text"),
        (Some(SingleFile), ToSession, "Отправить файл", "Send file"),
        (
            Some(ReadOnlyFolder),
            ToSession,
            "Отправить из P:",
            "Send from P:",
        ),
        (
            Some(WritableFolder),
            ToSession,
            "Отправить файл",
            "Send file",
        ),
        (
            Some(WritableFolder),
            FromSession,
            "Принять файл",
            "Receive file",
        ),
        (
            Some(WritableFolder),
            ToSession,
            "Отправить из P:",
            "Send from P:",
        ),
        (
            Some(WritableFolder),
            FromSession,
            "Принять в P:",
            "Receive into P:",
        ),
    ] {
        let make = |tag: u8| {
            let name = format!("item-{tag}.bin");
            let bytes = vec![tag, 0, 255, tag];
            match en {
                "Send text" | "Receive text" => Sample::Text(format!("Я:{tag}")),
                "Send file" | "Receive file" => Sample::File { name, bytes },
                _ => Sample::Resource { name, bytes },
            }
        };
        for tx in [&tx_a, &tx_b] {
            text_access(
                tx,
                pane,
                direction == ToSession,
                direction == FromSession,
                true,
            );
            tx.send(Event::RdpDriveAccess { pane, access }).unwrap();
        }
        let mut left = a.offer_rdp_sample(pane, direction, make(1)).unwrap();
        let mut right = b.offer_rdp_sample(pane, direction, make(2)).unwrap();
        assert_ne!(left.receiver_id(), right.receiver_id());
        let out_a = frame(&mut a, &ctx_a, time - 0.2, vec![]);
        let out_b = frame(&mut b, &ctx_b, time - 0.2, vec![]);
        label(
            &out_a,
            &format!("Вкладка {pane} · получатель #{}", left.receiver_id()),
        );
        label(
            &out_b,
            &format!("Tab {pane} · receiver #{}", right.receiver_id()),
        );
        if access.is_some() {
            label(&out_a, "item-1.bin");
            label(&out_b, "item-2.bin");
        }
        assert_eq!(left.confirmed_progress(&mut a), None);
        select(&mut a, &ctx_a, time, ru);
        assert_eq!(left.confirmed_progress(&mut a).unwrap().accepted, 0);
        assert_eq!(right.confirmed_progress(&mut b), None);
        select(&mut b, &ctx_b, time, en);
        assert_eq!(left.confirmed_progress(&mut b), None);
        assert_eq!(right.confirmed_progress(&mut b).unwrap().accepted, 0);
        assert_eq!(left.receive(&mut b, 0, 4), None);
        assert_eq!(right.receive(&mut a, 0, 4), None);
        assert_eq!(left.receive(&mut a, 0, 1).unwrap().accepted, 1);
        assert_eq!(right.receive(&mut b, 0, 2).unwrap().accepted, 2);
        assert!(has_text(
            &frame(&mut a, &ctx_a, time + 0.1, vec![]),
            "Подтверждено байт: 1/4"
        ));
        assert!(has_text(
            &frame(&mut b, &ctx_b, time + 0.1, vec![]),
            "Bytes acknowledged: 2/4"
        ));
        select(&mut a, &ctx_a, time + 0.4, "Отменить передачу");
        assert!(!left.is_attached());
        assert!(right.is_attached());
        assert_eq!(left.confirmed_progress(&mut a), None);
        assert_eq!(right.confirmed_progress(&mut b).unwrap().accepted, 2);
        let mut fresh = a.offer_rdp_sample(pane, direction, make(3)).unwrap();
        assert!(fresh.receive(&mut a, 0, 4).is_none());
        select(&mut a, &ctx_a, time + 0.8, ru);
        assert_eq!(fresh.receive(&mut a, 0, 1).unwrap().accepted, 1);
        assert_eq!(left.receive(&mut a, 1, 3), None);
        assert!(!left.cancel(&mut a));
        assert!(left.take().is_none());
        assert_eq!(right.receive(&mut b, 2, 2).unwrap().accepted, 4);
        assert!(right.take() == Some(make(2)));
        assert!(fresh.take().is_none());
        assert_eq!(fresh.receive(&mut a, 1, 3).unwrap().accepted, 4);
        assert!(fresh.take() == Some(make(3)));
        select(&mut a, &ctx_a, time + 1.2, "Готово");
        select(&mut b, &ctx_b, time + 1.2, "Done");
        time += 2.;
    }
}

#[test]
fn drive_reconnect_invalidates_receipt_before_new_access_and_click() {
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    connect(&tx, pane);
    let grant = || {
        tx.send(Event::RdpDriveAccess {
            pane,
            access: Some(WritableFolder),
        })
        .unwrap();
    };
    grant();
    let mut time = 0.5;
    for (direction, make, action) in [
        (ToSession, file as fn() -> Sample, "Отправить файл"),
        (FromSession, file, "Принять файл"),
        (ToSession, resource, "Отправить из P:"),
        (FromSession, resource, "Принять в P:"),
    ] {
        let mut old = app.offer_rdp_sample(pane, direction, make()).unwrap();
        select(&mut app, &ctx, time, action);
        let receipt = old.receive(&mut app, 0, 2).unwrap();
        assert_eq!(old.confirmed_progress(&mut app), Some(receipt));
        connect(&tx, pane);
        assert_eq!(old.confirmed_progress(&mut app), None);
        assert!(!old.is_attached());
        assert!(app.offer_rdp_sample(pane, direction, make()).is_none());
        grant();
        let mut new = app.offer_rdp_sample(pane, direction, make()).unwrap();
        assert_eq!(new.confirmed_progress(&mut app), None);
        assert_eq!(new.receive(&mut app, 0, 2), None);
        select(&mut app, &ctx, time + 0.5, action);
        assert_eq!(new.receive(&mut app, 0, 2), Some(receipt));
        assert_eq!(old.receive(&mut app, receipt.accepted, 99), None);
        assert!(old.take().is_none());
        assert_eq!(new.confirmed_progress(&mut app), Some(receipt));
        assert_eq!(
            new.receive(&mut app, 2, 99).unwrap().accepted,
            receipt.total
        );
        assert!(new.take() == Some(make()));
        select(&mut app, &ctx, time + 1.0, "Готово");
        time += 1.5;
    }
}

#[test]
fn lost_receiver_releases_partial_transfer_without_reusing_consent() {
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    connect(&tx, pane);
    tx.send(Event::RdpDriveAccess {
        pane,
        access: Some(WritableFolder),
    })
    .unwrap();
    let mut first = app.offer_rdp_sample(pane, FromSession, resource()).unwrap();
    select(&mut app, &ctx, 0.5, "Принять в P:");
    assert_eq!(first.receive(&mut app, 0, 3).unwrap().accepted, 3);
    assert!(first.take().is_none());
    drop(first);
    let mut next = app
        .offer_rdp_sample(pane, FromSession, resource())
        .expect("a vanished receiver must not occupy the pane");
    assert!(next.receive(&mut app, 3, 2).is_none());
    assert!(next.receive(&mut app, 0, 5).is_none());
    select(&mut app, &ctx, 1.0, "Принять в P:");
    assert_eq!(next.receive(&mut app, 0, 5).unwrap().accepted, 5);
    assert!(next.take() == Some(resource()));
}

#[test]
fn two_tabs_both_directions_only_after_per_item_click_and_receiver_ack() {
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    let panes = [(); 2].map(|_| {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        connect(&tx, pane);
        text_access(&tx, pane, true, true, true);
        tx.send(Event::RdpDriveAccess {
            pane,
            access: Some(WritableFolder),
        })
        .unwrap();
        pane
    });
    assert_ne!(panes[0], panes[1]);
    let mut time = 0.5;
    let mut previous: Option<Inbox> = None;
    for (index, pane) in panes.into_iter().enumerate() {
        app.ws.focus(pane);
        assert!(
            app.offer_rdp_sample(panes[1 - index], ToSession, text())
                .is_none()
        );
        for (direction, make, action, total) in [
            (
                ToSession,
                text as fn() -> Sample,
                "Отправить текст",
                "Тест 🦀".len(),
            ),
            (FromSession, text, "Принять текст", "Тест 🦀".len()),
            (ToSession, file, "Отправить файл", 4),
            (FromSession, file, "Принять файл", 4),
            (ToSession, resource, "Отправить из P:", 5),
            (FromSession, resource, "Принять в P:", 5),
        ] {
            let mut inbox = app.offer_rdp_sample(pane, direction, make()).unwrap();
            assert!(app.offer_rdp_sample(pane, direction, make()).is_none());
            assert_eq!(inbox.receive(&mut app, 0, total), None);
            select(&mut app, &ctx, time, action);
            if let Some(old) = &mut previous {
                assert_eq!(old.receive(&mut app, 0, total), None);
                assert!(!old.cancel(&mut app));
                assert!(old.take().is_none());
            }
            assert_eq!(inbox.receive(&mut app, 0, 0), None);
            assert_eq!(inbox.receive(&mut app, 1, total), None);
            assert_eq!(
                inbox.receive(&mut app, 0, 1),
                Some(Receipt { accepted: 1, total })
            );
            assert_eq!(inbox.receive(&mut app, 0, total), None);
            assert!(inbox.take().is_none());
            let out = frame(&mut app, &ctx, time + 0.1, vec![]);
            assert!(has_text(&out, &format!("Подтверждено байт: 1/{total}")));
            assert_eq!(
                inbox.receive(&mut app, 1, usize::MAX),
                Some(Receipt {
                    accepted: total,
                    total
                })
            );
            assert_eq!(inbox.receive(&mut app, total, 1), None);
            assert!(!inbox.cancel(&mut app));
            assert!(inbox.take() == Some(make()));
            assert!(inbox.take().is_none());
            select(&mut app, &ctx, time + 0.5, "Готово");
            previous = Some(inbox);
            time += 1.0;
        }
    }
}

#[test]
fn cancellation_after_partial_ack_and_stale_handle_cannot_publish() {
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    connect(&tx, pane);
    tx.send(Event::RdpDriveAccess {
        pane,
        access: Some(WritableFolder),
    })
    .unwrap();
    app.ws.snapshot.settings.language = Language::En;
    for (time, direction, action) in [
        (0.5, ToSession, "Send file"),
        (2., FromSession, "Receive file"),
    ] {
        let mut inbox = app.offer_rdp_sample(pane, direction, file()).unwrap();
        select(&mut app, &ctx, time, action);
        assert_eq!(
            inbox.receive(&mut app, 0, 2),
            Some(Receipt {
                accepted: 2,
                total: 4
            })
        );
        select(&mut app, &ctx, time + 0.5, "Cancel transfer");
        assert_eq!(inbox.receive(&mut app, 2, 2), None);
        assert!(inbox.take().is_none());
        let mut replacement = app.offer_rdp_sample(pane, direction, file()).unwrap();
        assert!(!inbox.cancel(&mut app));
        assert_eq!(replacement.receive(&mut app, 0, 4), None);
        assert!(replacement.cancel(&mut app));
    }
}

#[test]
fn default_off_read_only_single_file_and_direction_checks() {
    let (mut app, _ctx, tx, _cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    connect(&tx, pane);
    for direction in [ToSession, FromSession] {
        for sample in [text(), file(), resource()] {
            assert!(app.offer_rdp_sample(pane, direction, sample).is_none());
        }
    }
    text_access(&tx, pane, true, true, false);
    assert!(app.offer_rdp_sample(pane, ToSession, text()).is_none());
    for outgoing in [true, false] {
        text_access(&tx, pane, outgoing, !outgoing, true);
        for direction in [ToSession, FromSession] {
            let offer = app.offer_rdp_sample(pane, direction, text());
            assert_eq!(offer.is_some(), outgoing == (direction == ToSession));
            if let Some(inbox) = offer {
                assert!(inbox.cancel(&mut app));
            }
        }
    }
    for value in [
        String::new(),
        "a\0b".into(),
        "x".repeat(ptsr_model::rdp::clipboard::MAX_TEXT_BYTES),
    ] {
        assert!(
            app.offer_rdp_sample(pane, FromSession, Sample::Text(value))
                .is_none()
        );
    }
    for mode in [ReadOnlyFolder, SingleFile] {
        tx.send(Event::RdpDriveAccess {
            pane,
            access: Some(mode),
        })
        .unwrap();
        assert!(app.offer_rdp_sample(pane, FromSession, file()).is_none());
        assert!(
            app.offer_rdp_sample(pane, FromSession, resource())
                .is_none()
        );
        let (yes, no) = if mode == SingleFile {
            (file(), resource())
        } else {
            (resource(), file())
        };
        assert!(app.offer_rdp_sample(pane, ToSession, no).is_none());
        assert!(
            app.offer_rdp_sample(pane, ToSession, yes)
                .unwrap()
                .cancel(&mut app)
        );
    }
}

#[test]
fn queued_revocation_reconnect_and_admitted_stop_discard_pending_bytes() {
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    connect(&tx, pane);
    text_access(&tx, pane, true, true, true);
    for (step, time) in [0.5, 1.5, 2.5].into_iter().enumerate() {
        let mut inbox = app.offer_rdp_sample(pane, FromSession, text()).unwrap();
        select(&mut app, &ctx, time, "Принять текст");
        assert!(inbox.receive(&mut app, 0, 2).is_some());
        match step {
            0 => {
                for _ in 0..256 {
                    text_access(&tx, pane, true, true, true);
                }
                text_access(&tx, pane, false, false, false);
                assert_eq!(inbox.receive(&mut app, 2, 99), None);
            }
            1 => {
                tx.send(Event::State {
                    pane,
                    stage: Stage::Connecting,
                    message: String::new(),
                })
                .unwrap();
                connect(&tx, pane);
            }
            _ => select(&mut app, &ctx, time + 0.4, "Остановить обмен текстом"),
        }
        assert_eq!(inbox.receive(&mut app, 2, 99), None);
        assert!(app.offer_rdp_sample(pane, FromSession, text()).is_none());
        text_access(&tx, pane, true, true, true);
        assert_eq!(inbox.receive(&mut app, 2, 99), None);
        assert!(inbox.take().is_none());
    }
    assert!(app.offer_rdp_sample(pane, FromSession, text()).is_none());
}

#[test]
fn independent_windows_same_pane_number_do_not_share_inboxes() {
    let (mut a, ctx_a, tx_a, _cmd_a) = fixture_rdp();
    let (mut b, ctx_b, tx_b, _cmd_b) = fixture_rdp();
    for (app, tx) in [(&mut a, &tx_a), (&mut b, &tx_b)] {
        app.pick_profile("rdp", true);
        let pane = app.ws.active.unwrap();
        connect(tx, pane);
        text_access(tx, pane, true, true, true);
    }
    let pane = a.ws.active.unwrap();
    assert_eq!(b.ws.active, Some(pane));
    for (time, direction, action) in [
        (0.5, ToSession, "Отправить текст"),
        (2., FromSession, "Принять текст"),
    ] {
        let mut left = a
            .offer_rdp_sample(pane, direction, Sample::Text("left".into()))
            .unwrap();
        let mut right = b
            .offer_rdp_sample(pane, direction, Sample::Text("right".into()))
            .unwrap();
        select(&mut a, &ctx_a, time, action);
        select(&mut b, &ctx_b, time, action);
        assert_eq!(left.receive(&mut b, 0, 10), None);
        assert_eq!(right.receive(&mut a, 0, 10), None);
        assert!(!left.cancel(&mut b));
        assert!(left.receive(&mut a, 0, 10).is_some());
        assert!(right.take().is_none());
        assert!(right.receive(&mut b, 0, 10).is_some());
        assert!(left.take() == Some(Sample::Text("left".into())));
        assert!(right.take() == Some(Sample::Text("right".into())));
        select(&mut a, &ctx_a, time + 0.5, "Готово");
        select(&mut b, &ctx_b, time + 0.5, "Готово");
    }
}

#[test]
fn resource_loses_consent_on_focus_change_access_change_or_stop() {
    let (mut app, ctx, tx, _cmd) = fixture_rdp();
    app.pick_profile("rdp", true);
    let other = app.ws.active.unwrap();
    app.pick_profile("rdp", true);
    let pane = app.ws.active.unwrap();
    connect(&tx, pane);
    for (step, time) in [0.5, 1.5, 2.5].into_iter().enumerate() {
        tx.send(Event::RdpDriveAccess {
            pane,
            access: Some(WritableFolder),
        })
        .unwrap();
        let mut inbox = app.offer_rdp_sample(pane, FromSession, resource()).unwrap();
        select(&mut app, &ctx, time, "Принять в P:");
        assert!(inbox.receive(&mut app, 0, 3).is_some());
        match step {
            0 => {
                app.ws.focus(other);
                app.ws.focus(pane);
            }
            1 => {
                for access in [ReadOnlyFolder, WritableFolder] {
                    tx.send(Event::RdpDriveAccess {
                        pane,
                        access: Some(access),
                    })
                    .unwrap();
                }
            }
            _ => select(&mut app, &ctx, time + 0.4, "Отключить P:"),
        }
        assert_eq!(inbox.receive(&mut app, 3, 2), None);
        assert!(inbox.take().is_none());
    }
    assert!(
        app.offer_rdp_sample(pane, FromSession, resource())
            .is_none()
    );
    text_access(&tx, pane, true, false, true);
    assert!(app.offer_rdp_sample(pane, ToSession, text()).is_some());
}

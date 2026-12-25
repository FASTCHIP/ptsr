use super::*;
use ptsr_model::{Entry, RemovalSelection, RemovalTarget};
fn open(extra: &[&str]) -> (tempfile::TempDir, peer::Peer, App) {
    let temp = tempfile::tempdir().unwrap();
    let flags = [&["--delete-fixture", "--batch-fixture"][..], extra].concat();
    let server = peer::Peer::new_flags(None, &flags);
    let port = server.port;
    let app = App::new(&temp.path().join("vault"));
    app.snapshot();
    app.send(Command::CreateAccount {
        name: "qa delete".into(),
        username: "synthetic".into(),
        password: SecretText::new("fixture-only".into()),
    });
    let acc = app.snapshot().accounts.remove(0).id;
    app.send(Command::SaveProfile {
        draft: draft(Protocol::Ssh, port),
        password: PasswordChange::FromAccount(acc),
    });
    let id = app.snapshot().profiles.remove(0).id;
    open_ssh(&app, 1, &id);
    let Event::Trust { fingerprint, .. } = app.until(|e| matches!(e, Event::Trust { pane: 1, .. }))
    else {
        unreachable!()
    };
    app.send(Command::AnswerTrust {
        pane: 1,
        fingerprint,
        accept: true,
    });
    no_question_connected(&app, 1);
    (temp, server, app)
}
fn listing(app: &App, path: &str, request: u64) -> Vec<Entry> {
    app.send(Command::ListDir {
        pane: 1,
        request,
        path: path.to_owned(),
    });
    let Event::Directory {
        entries,
        path: actual,
        ..
    } = app.until(|e| matches!(e,Event::Directory{request:id,..} if *id==request))
    else {
        unreachable!()
    };
    assert_eq!(actual, path);
    entries
}
fn pick(rows: &[Entry], parent: &str, parent_listing: u64, name: &str) -> RemovalTarget {
    RemovalTarget {
        parent: parent.into(),
        parent_listing,
        entry: rows.iter().find(|r| r.name == name).unwrap().clone(),
    }
}
fn send(app: &App, selection: RemovalSelection) -> String {
    let id = selection.listing;
    app.send(Command::DeleteSelection { pane: 1, selection });
    let Event::RemovalFinished { root, message, .. } =
        app.until(|e| matches!(e,Event::RemovalFinished{pane:1,listing,..} if *listing==id))
    else {
        unreachable!()
    };
    assert_eq!(root, "/trash");
    message
}
fn group(app: &App, id: u64, names: &[&str]) -> RemovalSelection {
    let rows = listing(app, "/trash", id);
    RemovalSelection {
        root: "/trash".into(),
        listing: id,
        targets: names
            .iter()
            .map(|name| pick(&rows, "/trash", id, name))
            .collect(),
    }
}
#[test]
fn ux_recursive_delete_mixed_leaves_unselected_siblings_and_link_target() {
    let (_temp, mut server, app) = open(&[]);
    let mut sel = group(&app, 10, &["empty", "full", "file.txt"]);
    let nested = listing(&app, "/trash/full", 11);
    sel.targets
        .push(pick(&nested, "/trash/full", 11, "child.txt"));
    let msg = send(&app, sel.clone());
    let state = server.status();
    assert_eq!(state["deletes"], 7, "{msg}");
    assert_eq!(state["removeRequests"], 7);
    assert!(msg.ends_with(": 7"), "{msg}");
    let left = listing(&app, "/trash", 12);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].name, "full-old");
    assert!(
        state["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "/outside")
    );
    for key in ["directories", "files"] {
        assert!(
            state[key]
                .as_array()
                .unwrap()
                .iter()
                .all(|p| !p.as_str().unwrap().starts_with("/trash/full/"))
        );
    }
    assert!(!send(&app, sel).ends_with(": 7"));
    assert_eq!(server.status()["removeRequests"], 7);
}
#[test]
fn ux_recursive_delete_single_directory_and_no_unrelated_changes() {
    let (_temp, mut server, app) = open(&[]);
    let msg = send(&app, group(&app, 15, &["full"]));
    assert!(msg.ends_with(": 5"), "{msg}");
    let rows = listing(&app, "/trash", 16);
    assert_eq!(
        rows.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
        ["empty", "file.txt", "full-old"]
    );
    let state = server.status();
    assert_eq!(state["deletes"], 5);
    assert_eq!(state["removeRequests"], 5);
}
#[test]
fn ux_delete_stale_listing_bad_paths_wrong_type_and_replay_are_rejected() {
    let (_temp, mut server, app) = open(&[]);
    let mut sel = group(&app, 20, &["empty", "file.txt"]);
    listing(&app, "/trash", 21);
    assert!(!send(&app, sel.clone()).is_empty());
    assert_eq!(server.status()["removeRequests"], 0);
    sel.listing = 21;
    for target in &mut sel.targets {
        target.parent_listing = 21;
    }
    for case in 0..6 {
        let mut bad = sel.clone();
        match case {
            0 => bad.targets[0].entry.name = "../outside".into(),
            1 => bad.targets[1].parent = "/trash/..".into(),
            2 => bad.targets[1].entry.is_dir = true,
            3 => bad.targets[1].entry.size = Some(123),
            4 => bad.targets.push(bad.targets[0].clone()),
            _ => bad.targets[1].parent = "/trash-old".into(),
        }
        assert!(!send(&app, bad).is_empty());
        assert_eq!(server.status()["removeRequests"], 0);
    }
    server.request("delete-mutate 1");
    assert_eq!(server.status()["removeRequests"], 0);
    let sel = group(&app, 22, &["file.txt"]);
    let msg = send(&app, sel.clone());
    assert!(msg.contains("0/1"), "{msg}");
    assert_eq!(server.status()["removeRequests"], 0);
    assert!(!send(&app, sel).is_empty());
    assert_eq!(server.status()["removeRequests"], 0);
}
#[test]
fn ux_recursive_delete_stops_at_refusal_reports_partial_and_never_retries() {
    let (_temp, mut server, app) = open(&["--deny-nested"]);
    let sel = group(&app, 30, &["empty", "full"]);
    let msg = send(&app, sel.clone());
    assert!(
        msg.contains("1/6") && msg.ends_with("/trash/full/deeper/child.txt"),
        "{msg}"
    );
    let state = server.status();
    assert_eq!(state["deletes"], 1);
    assert_eq!(state["removeRequests"], 2);
    assert!(
        state["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x == "/trash/full/deeper/child.txt")
    );
    assert!(!send(&app, sel).is_empty());
    assert_eq!(server.status()["removeRequests"], 2);
    let rows = listing(&app, "/trash", 31);
    assert!(rows.iter().any(|x| x.name == "full"));
    assert!(!rows.iter().any(|x| x.name == "empty"));
}

#[test]
fn ux_single_file_expired_confirmation_and_replay_never_reach_remove() {
    let (_temp, mut server, app) = open(&[]);
    let stale = group(&app, 70, &["file.txt"]);
    let fresh = group(&app, 71, &["file.txt"]);
    let mut same_listing = stale.targets.clone();
    assert_eq!(same_listing[0].parent_listing, 70);
    same_listing[0].parent_listing = 71;
    assert_eq!(same_listing, fresh.targets);
    assert!(!send(&app, stale).ends_with(": 1"));
    assert_eq!(server.status()["removeRequests"], 0);
    let mut wrong = fresh.clone();
    wrong.targets[0].entry.size = Some(fresh.targets[0].entry.size.unwrap() + 1);
    assert!(!send(&app, wrong).ends_with(": 1"));
    assert_eq!(server.status()["removeRequests"], 0);
    let before = server.status();
    let message = send(&app, fresh.clone());
    assert!(message.ends_with(": 1"), "{message}");
    let done = server.status();
    assert_eq!(done["deletes"], 1);
    assert_eq!(done["removeRequests"], 1);
    assert_eq!(done["directories"], before["directories"]);
    let files = |state: &serde_json::Value| {
        state["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p.as_str().unwrap().to_string())
            .collect::<std::collections::BTreeSet<_>>()
    };
    let mut expected = files(&before);
    assert!(expected.remove("/trash/file.txt"));
    assert_eq!(files(&done), expected);
    assert!(!send(&app, fresh).ends_with(": 1"));
    assert_eq!(server.status()["removeRequests"], 1);
}

#[test]
fn ux_same_child_after_branch_refresh_needs_a_new_confirmation() {
    let (_temp, mut server, app) = open(&[]);
    let dir = "/trash/full";
    let root = listing(&app, "/trash", 70);
    let before = listing(&app, dir, 71);
    let stale = RemovalSelection {
        root: "/trash".into(),
        listing: 70,
        targets: vec![pick(&before, dir, 71, "child.txt")],
    };
    let after = listing(&app, dir, 72);
    // Even matching name, size, mode and timestamp do not reauthorize a new listing.
    assert_eq!(before, after);
    let outcome = send(&app, stale.clone());
    assert_eq!(
        server.status()["removeRequests"],
        0,
        "old branch reached REMOVE: {outcome}"
    );
    let mut cross = stale.clone();
    cross.targets.push(pick(&root, "/trash", 70, "file.txt"));
    assert!(!send(&app, cross).is_empty());
    assert_eq!(server.status()["removeRequests"], 0);
    let fresh = RemovalSelection {
        root: "/trash".into(),
        listing: 70,
        targets: vec![pick(&after, dir, 72, "child.txt")],
    };
    let message = send(&app, fresh.clone());
    assert!(message.ends_with(": 1"), "{message}");
    assert_eq!(server.status()["removeRequests"], 1);
    assert!(!send(&app, fresh).is_empty());
    assert_eq!(server.status()["removeRequests"], 1);
    let left = listing(&app, "/trash", 73);
    assert!(left.iter().any(|e| e.name == "file.txt"));
    assert!(listing(&app, dir, 74).iter().all(|e| e.name != "child.txt"));
}

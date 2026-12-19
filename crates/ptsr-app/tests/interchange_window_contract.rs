use ptsr_app::start;
use ptsr_model::{
    Command, Event,
    command_queue::CommandSender,
    interchange::{Operation, ResultEvent, Source},
};
use std::{path::Path, sync::mpsc::Receiver, time::Duration};
fn send(tx: &CommandSender, op: Operation) {
    tx.send(Command::Interchange(op)).unwrap()
}
fn read(rx: &Receiver<Event>) -> ResultEvent {
    loop {
        if let Event::Interchange(result) = rx
            .recv_timeout(Duration::from_secs(8))
            .expect("interchange completed")
        {
            return result;
        }
    }
}
fn source(path: &Path, names: &[&str]) {
    let rows=names.iter().map(|name|serde_json::json!({"name":name,"folder":"Imported","protocol":"ssh","host":"127.0.0.1","port":22,"username":"synthetic"})).collect::<Vec<_>>();
    std::fs::write(
        path,
        serde_json::to_vec(
            &serde_json::json!({"format":"ptsr-sessions-v1","sessions":rows,"folders":["Extra"]}),
        )
        .unwrap(),
    )
    .unwrap();
}
#[test]
fn preview_preserves_tag_boundaries_and_original_order() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("source.json");
    source(&path, &["Same", "Same", "Same"]);
    let mut json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    json["folder_tags"] = serde_json::json!({"Extra": ["a, b", "два слова"]});
    json["sessions"][0]["tags"] = serde_json::json!(["a, b", "Два слова", "\"test\""]);
    json["sessions"][1]["tags"] = serde_json::json!(["a", "b", "Два слова", "\"test\""]);
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let (tx, rx, backend) = start(&tmp.path().join("destination")).unwrap();
    send(
        &tx,
        Operation::Preview {
            request: 1,
            path,
            format: Source::NativeJson,
        },
    );
    let ResultEvent::Preview {
        request: 1,
        rows,
        folder_tags,
        ..
    } = read(&rx)
    else {
        panic!("missing preview")
    };
    assert_eq!(folder_tags["Extra"], ["a, b", "два слова"]);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].tags, ["a, b", "Два слова", "\"test\""]);
    assert_eq!(rows[1].tags, ["a", "b", "Два слова", "\"test\""]);
    assert!(rows[2].tags.is_empty());
    drop((tx, rx));
    backend.join().unwrap();
}

#[cfg(windows)]
#[test]
fn protected_local_preview_rejects_stale_and_consumed_requests() {
    use ptsr_model::interchange::ExportFormat;
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("source.json");
    source(&input, &["First", "Second"]);
    let db = temp.path().join("source");
    let file = temp.path().join("backup.ptsr");
    let (tx, rx, backend) = start(&db).unwrap();
    send(
        &tx,
        Operation::Preview {
            request: 1,
            path: input.clone(),
            format: Source::NativeJson,
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Preview { request: 1, .. }));
    let apply = |request, selected| Operation::Apply {
        request,
        selected,
        selected_folders: vec![0],
    };
    send(&tx, apply(1, vec![0, 1]));
    assert!(matches!(read(&rx), ResultEvent::Applied { added: 2, .. }));
    let export = |request| Operation::Export {
        request,
        path: file.clone(),
        format: ExportFormat::LocalProtected,
    };
    send(&tx, export(2));
    assert!(matches!(read(&rx), ResultEvent::Exported { request: 2 }));
    let bytes = std::fs::read(&file).unwrap();
    send(&tx, export(3));
    assert!(matches!(
        read(&rx),
        ResultEvent::Rejected { request: 3, .. }
    ));
    assert!(std::fs::read(&file).unwrap() == bytes);
    drop((tx, rx));
    backend.join().unwrap();
    let dest = temp.path().join("destination");
    let (tx, rx, backend) = start(&dest).unwrap();
    let preview = |request| Operation::Preview {
        request,
        path: file.clone(),
        format: Source::LocalProtected,
    };
    send(
        &tx,
        Operation::Preview {
            request: 1,
            path: input,
            format: Source::LocalProtected,
        },
    );
    assert!(matches!(
        read(&rx),
        ResultEvent::Rejected { request: 1, .. }
    ));
    for request in 2..=5 {
        send(&tx, preview(request));
        assert!(
            matches!(read(&rx),ResultEvent::Preview{request:r,rows,..} if r==request && rows.len()==2)
        );
        match request {
            2 => {
                send(&tx, Operation::Cancel { request });
                send(&tx, apply(2, vec![0]));
                assert!(matches!(
                    read(&rx),
                    ResultEvent::Rejected { request: 2, .. }
                ));
            }
            3 => {
                send(&tx, apply(3, vec![0, 2]));
                assert!(matches!(
                    read(&rx),
                    ResultEvent::Rejected { request: 3, .. }
                ));
            }
            _ => (),
        }
    }
    std::fs::remove_file(file).unwrap();
    send(&tx, Operation::Cancel { request: 4 });
    send(&tx, apply(4, vec![0]));
    assert!(matches!(
        read(&rx),
        ResultEvent::Rejected { request: 4, .. }
    ));
    send(&tx, apply(5, vec![1]));
    send(&tx, apply(5, vec![0]));
    assert!(matches!(
        read(&rx),
        ResultEvent::Applied {
            request: 5,
            added: 1,
            folders_added: 1,
        }
    ));
    assert!(matches!(
        read(&rx),
        ResultEvent::Rejected { request: 5, .. }
    ));
    drop((tx, rx));
    backend.join().unwrap();
    let book = ptsr_profiles::Store::open(&dest).unwrap().snapshot();
    assert_eq!(book.profiles.len(), 1);
    assert_eq!(book.profiles[0].name, "Second");
    assert!(book.folders.iter().any(|f| f == "Extra"));
}

#[test]
fn invalid_folder_does_not_commit_a_valid_profile_or_consume_the_next_preview() {
    let tmp = tempfile::tempdir().unwrap();
    let input = tmp.path().join("source.json");
    source(&input, &["Skip"]);
    let dest = tmp.path().join("dest");
    let (tx, rx, h) = start(&dest).unwrap();
    for request in 1..=2 {
        send(
            &tx,
            Operation::Preview {
                request,
                path: input.clone(),
                format: Source::NativeJson,
            },
        );
        assert!(
            matches!(read(&rx), ResultEvent::Preview{request:r,folders,..} if r==request && folders==["Extra"])
        );
        send(
            &tx,
            Operation::Apply {
                request: 1,
                selected: vec![0],
                selected_folders: if request == 1 { vec![0, 1] } else { vec![0] },
            },
        );
        assert!(matches!(
            read(&rx),
            ResultEvent::Rejected { request: 1, .. }
        ));
    }
    std::fs::remove_file(input).unwrap();
    send(
        &tx,
        Operation::Apply {
            request: 2,
            selected: vec![],
            selected_folders: vec![0],
        },
    );
    assert!(
        matches!(rx.recv_timeout(Duration::from_secs(8)).unwrap(), Event::Snapshot(s) if s.profiles.is_empty() && s.folders==["Extra"])
    );
    assert!(matches!(
        read(&rx),
        ResultEvent::Applied {
            request: 2,
            added: 0,
            folders_added: 1
        }
    ));
    drop((tx, rx));
    h.join().unwrap();
    let book = ptsr_profiles::Store::open(&dest).unwrap().snapshot();
    assert!(book.profiles.is_empty());
    assert_eq!(book.folders, ["Extra"]);
}

#[test]
fn selection_is_explicit_frozen_one_use_and_export_is_metadata_only() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("source.json");
    source(&input, &["Keep One", "Skip Two"]);
    let db = temp.path().join("profile");
    let (tx, rx, backend) = start(&db).unwrap();
    assert!(matches!(rx.recv().unwrap(), Event::Snapshot(_)));
    send(
        &tx,
        Operation::Preview {
            request: 1,
            path: input.clone(),
            format: Source::NativeJson,
        },
    );
    let p = read(&rx);
    assert!(!format!("{p:?}").contains("secret-must-not-leak"));
    let ResultEvent::Preview { rows, folders, .. } = p else {
        panic!("no preview")
    };
    assert_eq!(rows.len(), 2);
    assert_eq!(folders, ["Extra"]);
    send(
        &tx,
        Operation::Apply {
            request: 2,
            selected: vec![0],
            selected_folders: vec![0],
        },
    );
    assert!(matches!(
        read(&rx),
        ResultEvent::Rejected { request: 2, .. }
    ));
    source(&input, &["Changed after preview"]);
    send(
        &tx,
        Operation::Apply {
            request: 1,
            selected: vec![0],
            selected_folders: vec![],
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Applied { added: 1, .. }));
    send(
        &tx,
        Operation::Apply {
            request: 1,
            selected: vec![1],
            selected_folders: vec![0],
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Rejected { .. }));
    let out = temp.path().join("export.json");
    send(
        &tx,
        Operation::Export {
            format: ptsr_model::interchange::ExportFormat::NativeJson,
            request: 3,
            path: out.clone(),
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Exported { request: 3 }));
    let saved = std::fs::read_to_string(&out).unwrap();
    for s in [
        "secret-must-not-leak",
        "another-secret",
        "privateKey",
        "Changed after preview",
        "Skip Two",
        "Extra",
    ] {
        assert!(!saved.contains(s));
    }
    assert!(saved.contains("Keep One"));
    send(
        &tx,
        Operation::Export {
            format: ptsr_model::interchange::ExportFormat::NativeJson,
            request: 4,
            path: out.clone(),
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Rejected { .. }));
    assert_eq!(saved, std::fs::read_to_string(&out).unwrap());
    send(
        &tx,
        Operation::Preview {
            request: 5,
            path: out,
            format: Source::NativeJson,
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Preview { .. }));
    send(
        &tx,
        Operation::Apply {
            request: 5,
            selected: vec![0],
            selected_folders: vec![],
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Applied { added: 0, .. }));
    source(&input, &["Cancelled source"]);
    send(
        &tx,
        Operation::Preview {
            request: 6,
            path: input,
            format: Source::NativeJson,
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Preview { request: 6, .. }));
    send(&tx, Operation::Cancel { request: 6 });
    send(
        &tx,
        Operation::Apply {
            request: 6,
            selected: vec![0],
            selected_folders: vec![0],
        },
    );
    assert!(matches!(read(&rx), ResultEvent::Rejected { .. }));
    drop(tx);
    drop(rx);
    backend.join().unwrap();
    let s = ptsr_profiles::Store::open(&db).unwrap();
    assert_eq!(s.snapshot().profiles.len(), 1);
    assert!(!s.snapshot().profiles[0].has_password);
    assert!(s.ssh_pin("127.0.0.1", 22).unwrap().is_none());
}

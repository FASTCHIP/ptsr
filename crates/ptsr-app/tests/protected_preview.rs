use ptsr_app::start;
use ptsr_model::{
    Command, Event,
    interchange::{Operation, ResultEvent, Source},
};
use std::{fs, time::Duration};

#[test]
fn partial_local_copy_cannot_replace_or_reuse_a_preview() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("isolated");
    let path = tmp.path().join("synthetic.ptsr");
    let (tx, rx, backend) = start(&root).unwrap();
    let submit = |op| {
        tx.send(Command::Interchange(op)).unwrap();
        loop {
            if let Event::Interchange(reply) = rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                break reply;
            }
        }
    };
    fs::write(
        &path,
        br#"{"format":"ptsr-sessions-v1","sessions":[],"folders":["before"]}"#,
    )
    .unwrap();
    let preview = |request, format| Operation::Preview {
        request,
        path: path.clone(),
        format,
    };
    assert!(
        matches!(submit(preview(1, Source::NativeJson)), ResultEvent::Preview { request: 1, folders, .. } if folders == ["before"])
    );
    for (request, bytes) in [
        (2, &b"PTSRLOC1\x04\x00"[..]),
        (3, &b"PTSRLOC1\x04\x00\x00\x00xy"[..]),
    ] {
        fs::write(&path, bytes).unwrap();
        let ResultEvent::Rejected {
            request: id,
            message,
            preview_issue,
        } = submit(preview(request, Source::LocalProtected))
        else {
            panic!("expected a refusal")
        };
        assert_eq!(id, request);
        use ptsr_model::interchange::PreviewIssue;
        assert_eq!(
            preview_issue,
            Some(if cfg!(any(windows, target_os = "linux")) {
                PreviewIssue::ProtectedCopy
            } else {
                PreviewIssue::StorageUnavailable
            })
        );
        assert!(!message.contains("synthetic") && !message.contains("PTSRLOC1"));
        for n in [1, request] {
            assert!(
                matches!(submit(Operation::Apply { request: n, selected: vec![], selected_folders: vec![0] }), ResultEvent::Rejected { request: r, .. } if r == n)
            );
        }
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    fs::remove_file(&path).unwrap();
    assert!(
        matches!(submit(preview(4, Source::LocalProtected)),ResultEvent::Rejected { request:4,preview_issue:Some(ptsr_model::interchange::PreviewIssue::FileAccess),message } if !message.contains("synthetic"))
    );
    assert!(matches!(
        submit(preview(5, Source::NativeJson)),
        ResultEvent::Rejected {
            request: 5,
            preview_issue: Some(ptsr_model::interchange::PreviewIssue::FileAccess),
            ..
        }
    ));
    drop((tx, rx));
    backend.join().unwrap();
    let snap = ptsr_profiles::Store::open(&root).unwrap().snapshot();
    assert!(snap.profiles.is_empty() && snap.folders.is_empty());

    // A restart must not revive the abandoned selection or disable a fresh one.
    let (tx, rx, backend) = start(&root).unwrap();
    let apply = |request| Operation::Apply {
        request,
        selected: vec![],
        selected_folders: vec![0],
    };
    let send = |op| tx.send(Command::Interchange(op)).unwrap();
    let receive = || rx.recv_timeout(Duration::from_secs(5)).unwrap();
    send(apply(1));
    loop {
        if let Event::Interchange(reply) = receive() {
            assert!(matches!(reply, ResultEvent::Rejected { request: 1, .. }));
            break;
        }
    }
    fs::write(
        &path,
        br#"{"format":"ptsr-sessions-v1","sessions":[],"folders":["recovered"]}"#,
    )
    .unwrap();
    send(preview(6, Source::NativeJson));
    assert!(
        matches!(receive(), Event::Interchange(ResultEvent::Preview { request: 6, folders, .. }) if folders == ["recovered"])
    );
    fs::remove_file(&path).unwrap();
    send(Operation::Cancel { request: 3 });
    send(apply(3));
    assert!(matches!(
        receive(),
        Event::Interchange(ResultEvent::Rejected { request: 3, .. })
    ));
    send(apply(6));
    assert!(
        matches!(receive(), Event::Snapshot(book) if book.folders == ["recovered"] && book.profiles.is_empty())
    );
    assert!(matches!(
        receive(),
        Event::Interchange(ResultEvent::Applied {
            request: 6,
            added: 0,
            folders_added: 1
        })
    ));
    send(apply(6));
    assert!(matches!(
        receive(),
        Event::Interchange(ResultEvent::Rejected { request: 6, .. })
    ));
    drop((tx, rx));
    backend.join().unwrap();
    let book = ptsr_profiles::Store::open(&root).unwrap().snapshot();
    assert_eq!(book.folders, ["recovered"]);
    assert!(book.profiles.is_empty() && !path.exists());
}

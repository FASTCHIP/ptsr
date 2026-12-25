use super::*;

#[test]
fn cancel_generation_and_disconnect_drop_staging() {
    let (mut c, mut peer) = pair(false, true);
    let late = inspect(&mut c, &mut peer);
    let old = c.file_view().unwrap().generation;
    decide(&mut c, FileAction::Cancel).unwrap();
    step(&mut c, &announce());
    assert!(decide(&mut c, FileAction::Inspect).is_none());
    assert!(c.process(&late).unwrap().is_empty());
    let stale = FileCommand {
        generation: old,
        action: FileAction::Inspect,
    };
    assert!(c.file_command(stale).is_none());
    for mode in 0..3 {
        peer.offset = 0;
        let req = begin(&mut c, &mut peer);
        let generation = c.file_view().unwrap().generation;
        let first = step(&mut c, &step(&mut peer, &req));
        let second = step(&mut c, &step(&mut peer, &first));
        let late = step(&mut peer, &second);
        match mode {
            0 => {
                decide(&mut c, FileAction::Cancel).unwrap();
            }
            1 => {
                step(&mut c, &announce());
            }
            _ => c.stop_files(),
        }
        assert!(c.process(&late).unwrap().is_empty());
        assert!(c.take_file(&generation).is_none());
    }
    assert!(c.file_view().is_none());
}

#[test]
fn rejects_bad_descriptors_and_replies() {
    let (mut c, mut peer) = pair(false, true);
    for (at, byte) in [
        (2, 2),
        (8, 2),
        (12, 4),
        (48, 16),
        (76, 1),
        (86, 47),
        (83, 1),
    ] {
        let mut d = inspect(&mut c, &mut peer);
        d[at] = byte;
        assert!(c.process(&d).unwrap().is_empty());
        assert!(decide(&mut c, FileAction::Accept).is_none());
    }
    for at in [2, 4, 8, 12, 19] {
        let req = begin(&mut c, &mut peer);
        let mut reply = step(&mut peer, &req);
        reply[at] ^= 3;
        assert!(c.process(&reply).unwrap().is_empty());
        assert!(matches!(c.file_view().unwrap().state, FileState::Idle));
    }
    let req = begin(&mut c, &mut peer);
    let range = step(&mut c, &step(&mut peer, &req));
    let short = frame(9, 1, &range[8..13]);
    assert!(c.process(&short).unwrap().is_empty());
    assert!(matches!(c.file_view().unwrap().state, FileState::Idle));
}

#[test]
fn refuses_invalid_requests_and_revoked_offer() {
    let (mut c, mut peer) = pair(true, false);
    assert_eq!(step(&mut c, &announce()), frame(3, 2, &[]));
    let fail = frame(9, 2, &17u32.to_le_bytes());
    let size = ask(17, 1, 0, 8);
    assert_eq!(step(&mut c, &size), fail);
    for at in [2, 12, 16, 20, 24, 28] {
        offer(&mut c, &mut peer);
        let mut bad = size.clone();
        bad[at] ^= 1;
        assert_eq!(step(&mut c, &bad), fail);
    }
    for (offset, count) in [(0, 0), (1, 8), (0, 65537), (usize::MAX, 1)] {
        offer(&mut c, &mut peer);
        step(&mut c, &size);
        assert_eq!(step(&mut c, &ask(17, 2, offset, count)), fail);
    }
    offer(&mut c, &mut peer);
    step(&mut c, &size);
    step(&mut c, &ask(17, 2, 0, 8));
    let cancel = one(decide(&mut c, FileAction::Cancel).unwrap());
    assert_eq!(cancel, frame(2, 0, &[]));
    assert_eq!(step(&mut c, &ask(17, 2, 8, 8)), fail);
}

#[test]
fn text_does_not_authorize_files() {
    let mut c = Cliprdr::new(Policy {
        to_local: true,
        to_remote: true,
    });
    let mut peer = Peer::default();
    for msg in peer.start().unwrap() {
        for reply in c.process(&msg.encode_unframed_pdu().unwrap()).unwrap() {
            peer.process(&reply.encode_unframed_pdu().unwrap()).unwrap();
        }
    }
    assert_eq!(peer.flags & 12, 0);
    assert!(c.file_view().is_none());
    assert_eq!(step(&mut c, &ask(1, 1, 0, 8)), frame(9, 2, &[1, 0, 0, 0]));
    let (mut c, _) = pair(false, true);
    let file = MemoryFile {
        name: "data.bin".into(),
        bytes: vec![1],
    };
    assert!(decide(&mut c, FileAction::Offer(file)).is_none());
}

#[test]
fn untagged_text_reply_cannot_become_a_descriptor() {
    let mut c = Cliprdr::with_files(
        Policy {
            to_remote: false,
            to_local: true,
        },
        FilePolicy {
            send: false,
            receive: true,
        },
    );
    for msg in Peer::default().start().unwrap() {
        c.process(&msg.encode_unframed_pdu().unwrap()).unwrap();
    }
    let text = clipboard::format_list(&[13]);
    assert_eq!(c.process(&text).unwrap().len(), 2);
    step(&mut c, &announce());
    assert!(decide(&mut c, FileAction::Inspect).is_none());
    c.process(&frame(5, 1, &description(100))).unwrap();
    assert!(c.take_incoming().is_none());
    assert!(decide(&mut c, FileAction::Accept).is_none());
    assert!(decide(&mut c, FileAction::Inspect).is_some());
    c.stop_files();
    assert_eq!(step(&mut c, &text), frame(3, 2, &[]));
    c.process(&frame(5, 1, &description(100))).unwrap();
    assert!(c.take_incoming().is_none());
    assert_eq!(c.process(&text).unwrap().len(), 2);
}

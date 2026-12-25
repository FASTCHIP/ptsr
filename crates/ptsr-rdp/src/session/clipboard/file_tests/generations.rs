use super::*;

#[test]
fn text_during_receive_and_before_take() {
    let mut c = Cliprdr::with_files(
        Policy {
            to_remote: true,
            to_local: true,
        },
        FilePolicy {
            send: true,
            receive: true,
        },
    );
    let mut peer = Peer {
        source: vec![5, 0, 3],
        ..Peer::default()
    };
    for msg in peer.start().unwrap() {
        c.process(&msg.encode_unframed_pdu().unwrap()).unwrap();
    }
    let req = begin(&mut c, &mut peer);
    let generation = c.file_view().unwrap().generation;
    assert!(c.offer("").is_err());
    let range = step(&mut c, &step(&mut peer, &req));
    c.offer("local").unwrap();
    assert_eq!(c.announce().len(), 1);
    c.process(&step(&mut peer, &range)).unwrap();
    assert!(c.offer("").is_err());
    assert!(c.take_file(&generation).unwrap().bytes == peer.source);
}

#[test]
fn retired_response_does_not_abort_new_stream() {
    let (mut c, mut peer) = pair(false, true);
    peer.source.truncate(20);
    let req = begin(&mut c, &mut peer);
    let late = step(&mut peer, &req);
    decide(&mut c, FileAction::Cancel).unwrap();
    let new = begin(&mut c, &mut peer);
    let generation = c.file_view().unwrap().generation;
    c.process(&late).unwrap();
    c.process(&frame(9, 2, &late[8..12])).unwrap();
    let range = step(&mut c, &step(&mut peer, &new));
    c.process(&step(&mut peer, &range)).unwrap();
    assert!(c.take_file(&generation).unwrap().bytes == peer.source);
}

#[test]
fn cancelled_list_and_withdrawal_cannot_ack_replacement() {
    let (mut c, mut peer) = pair(true, false);
    let file = || {
        FileAction::Offer(MemoryFile {
            name: "Я.bin".into(),
            bytes: peer.source.clone(),
        })
    };
    let first = one(decide(&mut c, file()).unwrap());
    let replacement = file();
    let late = step(&mut peer, &first);
    let cancel = one(decide(&mut c, FileAction::Cancel).unwrap());
    assert_eq!(cancel, frame(2, 0, &[]));
    let list = one(decide(&mut c, replacement).unwrap());
    let ack = step(&mut peer, &list);
    let request = frame(4, 0, &peer.format.to_le_bytes());
    for stale in [late, frame(3, 2, &[])] {
        c.process(&stale).unwrap();
        assert!(step(&mut c, &request) == frame(5, 2, &[]));
    }
    c.process(&ack).unwrap();
    peer.process(&step(&mut c, &request)).unwrap();
}

#[test]
fn descriptor_size_allows_direct_range() {
    let (mut c, mut peer) = pair(true, false);
    peer.source.truncate(20);
    offer(&mut c, &mut peer);
    peer.stream = 77;
    peer.process(&step(&mut c, &ask(77, 2, 0, 20))).unwrap();
    assert!(peer.received == peer.source);
}

#[test]
fn file_clip_session_panel_drives_svc_and_collects_once() {
    let policy = FilePolicy {
        send: true,
        receive: true,
    };
    let (mut panel, link) = file_pair(policy).unwrap();
    let mut c = Cliprdr::for_session(Policy::default(), Some(link)).unwrap();
    let mut peer = Peer {
        source: vec![0, 7, 255],
        ..Peer::default()
    };
    for msg in peer.start().unwrap() {
        for reply in c.process(&msg.encode_unframed_pdu().unwrap()).unwrap() {
            peer.process(&reply.encode_unframed_pdu().unwrap()).unwrap();
        }
    }
    let mut click = |c: &mut Cliprdr, action| {
        assert!(c.poll_panel(false).is_empty());
        assert!(panel.take().is_none());
        let generation = panel.view().unwrap().generation;
        assert!(panel.submit(FileCommand { generation, action }));
        c.poll_panel(false)
    };
    let ack = step(&mut c, &announce());
    peer.process(&ack).unwrap();
    let request = one(click(&mut c, FileAction::Inspect));
    c.process(&step(&mut peer, &request)).unwrap();
    let size = one(click(&mut c, FileAction::Accept));
    let range = step(&mut c, &step(&mut peer, &size));
    c.process(&step(&mut peer, &range)).unwrap();
    assert!(click(&mut c, FileAction::Collect).is_empty());
    let file = panel.take().unwrap();
    assert!(file.bytes == peer.source && panel.take().is_none());
    assert!(c.poll_panel(false).is_empty());
    assert!(panel.take().is_none());
    let generation = panel.view().unwrap().generation;
    assert!(panel.submit(FileCommand {
        generation,
        action: FileAction::Offer(MemoryFile {
            name: file.name,
            bytes: vec![1, 2, 3],
        }),
    }));
    let list = one(c.poll_panel(false));
    assert!(panel.take().is_none());
    c.process(&step(&mut peer, &list)).unwrap();
    let request = frame(4, 0, &peer.format.to_le_bytes());
    peer.process(&step(&mut c, &request)).unwrap();
    drop(panel);
    assert_eq!(step(&mut c, &ask(3, 2, 0, 3)), frame(9, 2, &[3, 0, 0, 0]));
}

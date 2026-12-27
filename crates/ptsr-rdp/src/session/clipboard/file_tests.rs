use super::*;
use clipboard::files::*;

#[derive(Debug, Default)]
struct Peer {
    flags: u32,
    format: u32,
    received: Vec<u8>,
    source: Vec<u8>,
    stream: u32,
    offset: usize,
}

ironrdp_svc::impl_as_any!(Peer);
impl ironrdp_svc::SvcServerProcessor for Peer {}

impl SvcProcessor for Peer {
    fn channel_name(&self) -> ChannelName {
        CHANNEL_NAME
    }

    fn start(&mut self) -> ironrdp_pdu::PduResult<Vec<SvcMessage>> {
        Ok(vec![
            SvcMessage::from(vec![
                7, 0, 0, 0, 16, 0, 0, 0, 1, 0, 0, 0, 1, 0, 12, 0, 2, 0, 0, 0, 14, 0, 0, 0,
            ]),
            SvcMessage::from(vec![1, 0, 0, 0, 0, 0, 0, 0]),
        ])
    }

    fn process(&mut self, p: &[u8]) -> ironrdp_pdu::PduResult<Vec<SvcMessage>> {
        assert_eq!(read(p, 4) as usize, p.len() - 8);
        let body = &p[8..];
        let reply = match &p[..4] {
            [7, 0, 0, 0] => {
                self.flags = read(p, 20);
                return Ok(vec![]);
            }
            [2, 0, 4, 0] => {
                assert_eq!(body.len(), 36);
                self.format = read(body, 0);
                assert!((0xc000..=0xffff).contains(&self.format));
                assert!(body[4..].starts_with(b"FileGroupDescriptorW\0"));
                frame(3, 1, &[])
            }
            [5, 0, 1, 0] => {
                assert!(body == description(self.source.len()));
                return Ok(vec![]);
            }
            [9, 0, 1, 0] => {
                assert_eq!(read(body, 0), self.stream);
                if self.stream == 71 {
                    assert_eq!(body[4..], (self.source.len() as u64).to_le_bytes());
                } else {
                    self.received.extend(&body[4..]);
                }
                return Ok(vec![]);
            }
            [3, 0, 1, 0] => return Ok(vec![]),
            [4, 0, 0, 0] => {
                assert_eq!(body, 0xd731u32.to_le_bytes());
                frame(5, 1, &description(self.source.len()))
            }
            [8, 0, 0, 0] => {
                assert_eq!(body.len(), 24);
                let id = read(body, 0);
                assert_ne!(id, self.stream);
                self.stream = id;
                assert_eq!(read(body, 4), 0);
                assert_eq!(read(body, 16), 0);
                assert_eq!(read(body, 12) as usize, self.offset);
                let count = read(body, 20) as usize;
                let mut answer = id.to_le_bytes().to_vec();
                match read(body, 8) {
                    1 => {
                        assert_eq!((self.offset, count), (0, 8));
                        answer.extend((self.source.len() as u64).to_le_bytes());
                    }
                    2 => {
                        assert!((1..=65536).contains(&count));
                        answer.extend(&self.source[self.offset..self.offset + count]);
                        self.offset += count;
                    }
                    _ => panic!("unexpected flags"),
                }
                frame(9, 1, &answer)
            }
            _ => panic!("unexpected PDU"),
        };
        Ok(vec![SvcMessage::from(reply)])
    }
}

#[test]
fn file_stream_negotiates_with_receiver() {
    let mut client = Cliprdr::with_files(
        Policy::default(),
        FilePolicy {
            send: true,
            receive: false,
        },
    );
    let mut peer = Peer::default();
    for msg in peer.start().unwrap() {
        for reply in client.process(&msg.encode_unframed_pdu().unwrap()).unwrap() {
            peer.process(&reply.encode_unframed_pdu().unwrap()).unwrap();
        }
    }
    assert_eq!(peer.flags & 12, 12);
}

fn read(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn frame(kind: u8, flags: u8, body: &[u8]) -> Vec<u8> {
    let mut p = vec![kind, 0, flags, 0];
    p.extend((body.len() as u32).to_le_bytes());
    p.extend(body);
    p
}

fn description(size: usize) -> Vec<u8> {
    let mut body = vec![0; 596];
    body[0] = 1;
    body[4] = 68;
    body[40] = 128;
    body[72..76].copy_from_slice(&(size as u32).to_le_bytes());
    body[76..86].copy_from_slice(&[0x2f, 4, 46, 0, 98, 0, 105, 0, 110, 0]);
    body
}

fn announce() -> Vec<u8> {
    let mut list = vec![49, 215, 0, 0];
    list.extend(b"FileGroupDescriptorW");
    list.resize(36, 0);
    frame(2, 4, &list)
}

fn ask(id: u32, kind: u32, offset: usize, count: usize) -> Vec<u8> {
    let fields = [id, 0, kind, offset as u32, 0, count as u32];
    let body: Vec<_> = fields.into_iter().flat_map(u32::to_le_bytes).collect();
    frame(8, 0, &body)
}

fn one(mut v: Vec<SvcMessage>) -> Vec<u8> {
    assert_eq!(v.len(), 1);
    v.pop().unwrap().encode_unframed_pdu().unwrap()
}

fn step(channel: &mut impl SvcProcessor, p: &[u8]) -> Vec<u8> {
    one(channel.process(p).unwrap())
}

fn decide(c: &mut Cliprdr, action: FileAction) -> Option<Vec<SvcMessage>> {
    c.file_command(FileCommand {
        generation: c.file_view()?.generation,
        action,
    })
}

fn pair(send: bool, receive: bool) -> (Cliprdr, Peer) {
    let mut c = Cliprdr::with_files(Policy::default(), FilePolicy { send, receive });
    let mut peer = Peer {
        source: (0..135731).map(|i| (i % 251) as u8).collect(),
        ..Peer::default()
    };
    for msg in peer.start().unwrap() {
        for reply in c.process(&msg.encode_unframed_pdu().unwrap()).unwrap() {
            peer.process(&reply.encode_unframed_pdu().unwrap()).unwrap();
        }
    }
    (c, peer)
}

fn offer(c: &mut Cliprdr, peer: &mut Peer) {
    let action = FileAction::Offer(MemoryFile {
        name: "Я.bin".into(),
        bytes: peer.source.clone(),
    });
    let list = one(decide(c, action).unwrap());
    let ack = step(peer, &list);
    assert!(c.process(&ack).unwrap().is_empty());
    assert!(peer.received.is_empty());
    let request = frame(4, 0, &peer.format.to_le_bytes());
    assert!(peer.process(&step(c, &request)).unwrap().is_empty());
}

fn inspect(c: &mut Cliprdr, peer: &mut Peer) -> Vec<u8> {
    let ack = step(c, &announce());
    assert!(peer.process(&ack).unwrap().is_empty());
    assert!(decide(c, FileAction::Accept).is_none());
    let request = one(decide(c, FileAction::Inspect).unwrap());
    step(peer, &request)
}

fn begin(c: &mut Cliprdr, peer: &mut Peer) -> Vec<u8> {
    let d = inspect(c, peer);
    assert!(c.process(&d).unwrap().is_empty());
    let FileState::Confirm { name, size } = c.file_view().unwrap().state else {
        panic!("missing confirmation");
    };
    assert!(name == "Я.bin" && size == peer.source.len());
    one(decide(c, FileAction::Accept).unwrap())
}

#[test]
fn file_stream_indexed_batch_over_memory_limit() {
    use std::io::{Read, Write};
    #[derive(Clone, Default)]
    struct Check(std::sync::Arc<std::sync::atomic::AtomicUsize>);
    impl Write for Check {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            assert!(bytes.len() <= BLOCK && bytes.iter().all(|v| *v == 97));
            self.0
                .fetch_add(bytes.len(), std::sync::atomic::Ordering::SeqCst);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (mut send, _) = pair(true, false);
    let (mut recv, _) = pair(false, true);
    let files = [("test.txt", 83usize), ("файл.bin", LIMIT + 13)];
    let src = files
        .iter()
        .map(|(name, n)| StreamSource {
            name: name.to_string(),
            size: *n,
            input: Box::new(std::io::repeat(97).take(*n as u64)),
        })
        .collect();
    let offer = one(decide(&mut send, FileAction::Share(src)).unwrap());
    let ack = step(&mut recv, &offer);
    assert!(send.process(&ack).unwrap().is_empty());
    let request = one(decide(&mut recv, FileAction::Inspect).unwrap());
    let desc = step(&mut send, &request);
    assert!(recv.process(&desc).unwrap().is_empty());
    assert!(matches!(recv.file_view().unwrap().state,FileState::Batch(ref v) if v.len()==2));
    for i in [1, 0] {
        let count = Check::default();
        let mut req = one(decide(
            &mut recv,
            FileAction::ReceiveTo {
                index: i,
                sink: Box::new(count.clone()),
            },
        )
        .unwrap());
        loop {
            assert_eq!(read(&req, 12), i as u32);
            let response = step(&mut send, &req);
            let more = recv.process(&response).unwrap();
            if more.is_empty() {
                break;
            }
            req = one(more);
        }
        assert_eq!(
            count.0.load(std::sync::atomic::Ordering::SeqCst),
            files[i].1
        );
        assert!(
            matches!(recv.file_view().unwrap().state,FileState::Staged{index,size} if index==i && size==files[i].1)
        );
        assert!(decide(&mut recv, FileAction::Saved).unwrap().is_empty());
        assert!(
            decide(
                &mut recv,
                FileAction::ReceiveTo {
                    index: i,
                    sink: Box::new(std::io::sink())
                }
            )
            .is_none()
        );
    }
    assert!(matches!(send.file_view().unwrap().state, FileState::Idle));
    assert!(matches!(recv.file_view().unwrap().state, FileState::Idle));
}

#[test]
fn file_stream_both_receivers_compare_exact_bytes_once() {
    let (mut c, mut peer) = pair(true, true);
    offer(&mut c, &mut peer);
    peer.stream = 71;
    peer.process(&step(&mut c, &ask(71, 1, 0, 8))).unwrap();
    while peer.received.len() < peer.source.len() {
        peer.stream += 1;
        let offset = peer.received.len();
        let count = (peer.source.len() - offset).min(32000);
        let req = ask(peer.stream, 2, offset, count);
        peer.process(&step(&mut c, &req)).unwrap();
    }
    assert!(peer.received == peer.source);
    let fail = frame(9, 2, &90u32.to_le_bytes());
    assert_eq!(step(&mut c, &ask(90, 2, 0, 1)), fail);

    peer.source.reverse();
    let mut req = begin(&mut c, &mut peer);
    let generation = c.file_view().unwrap().generation;
    loop {
        assert!(c.take_file(&generation).is_none());
        let reply = step(&mut peer, &req);
        let next = c.process(&reply).unwrap();
        if next.is_empty() {
            break;
        }
        req = one(next);
    }
    let file = c.take_file(&generation).unwrap();
    assert!(file.name == "Я.bin" && file.bytes == peer.source);
    assert!(c.take_file(&generation).is_none());
}

mod generations;
mod rejection;
#[test]
fn explorer_metadata_and_final_block_are_interoperable() {
    let (mut c, mut peer) = pair(true, true);
    let mut desc = inspect(&mut c, &mut peer);
    desc[12..16].copy_from_slice(&0x4064_u32.to_le_bytes());
    desc[48] = 0x21;
    assert!(c.process(&desc).unwrap().is_empty());
    assert!(matches!(
        c.file_view().unwrap().state,
        FileState::Confirm { size: 135731, .. }
    ));
    decide(&mut c, FileAction::Cancel).unwrap();
    for attr in [0x10, 0x04, 0x02, 0x400, 0x81, 0x20 | 0x10] {
        let mut d = inspect(&mut c, &mut peer);
        d[48..52].copy_from_slice(&u32::to_le_bytes(attr));
        assert!(c.process(&d).unwrap().is_empty());
        assert!(decide(&mut c, FileAction::Accept).is_none());
    }
    offer(&mut c, &mut peer);
    for (i, piece) in peer.source.chunks(65536).enumerate() {
        let ack = step(&mut c, &ask(125 + i as u32, 2, i * 65536, 65536));
        assert_eq!(ack[2], 1);
        assert!(ack[12..] == *piece);
    }
    assert_eq!(step(&mut c, &ask(411, 2, 0, 8))[2], 2);
}

#[test]
fn file_clip_receipts_bound_to_one_attempt_and_no_replay() {
    let (panel, link) = file_pair(FilePolicy {
        send: true,
        receive: true,
    })
    .unwrap();
    let (mut client, mut peer) = pair(true, true);
    client.panel = Some(link);
    client.poll_panel(false);
    let old = panel.view().unwrap().generation;
    peer.source.truncate(45000);
    offer(&mut client, &mut peer);
    client.poll_panel(false);
    let first = panel.view().unwrap().generation;
    assert_eq!(panel.progress(&old), None);
    assert_eq!(
        panel.progress(&first),
        Some(FileProgress::Sending(0, 45000))
    );
    let p = step(&mut client, &ask(91, 2, 0, 32000));
    assert!(p[12..] == peer.source[..32000]);
    client.poll_panel(false);
    assert_eq!(
        panel.progress(&first),
        Some(FileProgress::Sending(32000, 45000))
    );
    let p = step(&mut client, &ask(92, 2, 32000, 32000));
    assert!(p[12..] == peer.source[32000..]);
    client.poll_panel(false);
    let end = panel.view().unwrap().generation;
    assert_eq!(panel.progress(&first), None);
    assert_eq!(panel.progress(&end), Some(FileProgress::Served(45000)));
    let q = begin(&mut client, &mut peer);
    client.poll_panel(false);
    let active = panel.view().unwrap().generation;
    assert_eq!(panel.progress(&end), None);
    assert_eq!(
        panel.progress(&active),
        Some(FileProgress::Receiving(0, 45000))
    );
    let range = step(&mut client, &step(&mut peer, &q));
    let id = &range[8..12];
    client.process(&frame(9, 2, id)).unwrap();
    client.poll_panel(false);
    assert_eq!(
        panel.progress(&panel.view().unwrap().generation),
        Some(FileProgress::Interrupted)
    );
    assert_eq!(panel.progress(&active), None);
}

#[derive(Clone, Default)]
struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        assert!((1..=BLOCK).contains(&data.len()));
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn via_panel(c: &mut Cliprdr, panel: &mut FilePanel, action: FileAction) -> Vec<SvcMessage> {
    assert!(c.poll_panel(false).is_empty());
    let generation = panel.view().unwrap().generation;
    assert!(panel.submit(FileCommand { generation, action }));
    assert!(panel.view().is_none());
    c.poll_panel(false)
}

fn check_received(bytes: &[u8], source: &[u8]) {
    assert_eq!(bytes.len(), source.len());
    assert!(bytes == source);
    // Independent SHA-256 references for byte i = i % 251, not historical payloads.
    let expected = match source.len() {
        4_194_304 => "a117210941a0b00dcb2d8577e680d84b6fa0eaf760d2afc654c953b9859d54fa",
        8_388_621 => "f9cf8e24e7f07f24e5f3e62d7e5dd884bbc00a4ba173d697e88bb60efbd33809",
        _ => return,
    };
    let mut hex = String::new();
    for b in ring::digest::digest(&ring::digest::SHA256, bytes).as_ref() {
        use std::fmt::Write;
        write!(hex, "{b:02x}").unwrap();
    }
    assert_eq!(hex, expected);
}

#[test]
fn panel_file_both_directions_exact_ranges_tail_and_receiver_hashes() {
    for size in [BLOCK - 1, BLOCK, BLOCK + 1, LIMIT, LIMIT + 1, 8_388_621] {
        let (mut c, mut peer) = pair(true, true);
        let (mut panel, link) = file_pair(c.file_view().unwrap().policy).unwrap();
        c.panel = Some(link);
        peer.source = (0..size).map(|i| (i % 251) as u8).collect();
        let memory = || {
            FileAction::Offer(MemoryFile {
                name: "Я.bin".into(),
                bytes: peer.source.clone(),
            })
        };
        if size == LIMIT + 1 {
            assert!(decide(&mut c, memory()).is_none());
        }
        let action = if size == LIMIT {
            memory()
        } else {
            FileAction::Share(vec![StreamSource {
                name: "Я.bin".into(),
                size,
                input: Box::new(std::io::Cursor::new(peer.source.clone())),
            }])
        };
        let list = one(via_panel(&mut c, &mut panel, action));
        c.process(&step(&mut peer, &list)).unwrap();
        let request = frame(4, 0, &peer.format.to_le_bytes());
        peer.process(&step(&mut c, &request)).unwrap();
        peer.stream = 71;
        peer.process(&step(&mut c, &ask(71, 1, 0, 8))).unwrap();
        for at in (0..size).step_by(BLOCK) {
            peer.stream += 1;
            let reply = step(&mut c, &ask(peer.stream, 2, at, BLOCK));
            peer.process(&reply).unwrap();
            assert_eq!(peer.received.len(), (at + BLOCK).min(size));
        }
        check_received(&peer.received, &peer.source);
        assert_eq!(
            step(&mut c, &ask(1, 2, 0, 1)),
            frame(9, 2, &1u32.to_le_bytes())
        );

        let desc = inspect(&mut c, &mut peer);
        c.process(&desc).unwrap();
        if size > LIMIT {
            assert!(decide(&mut c, FileAction::Accept).is_none());
        }
        let sink = Capture::default();
        let receive = if size == LIMIT {
            FileAction::Accept
        } else {
            FileAction::ReceiveTo {
                index: 0,
                sink: Box::new(sink.clone()),
            }
        };
        let query = one(via_panel(&mut c, &mut panel, receive));
        let mut next = c.process(&step(&mut peer, &query)).unwrap();
        for at in (0..size).step_by(BLOCK) {
            let range = one(next);
            assert_eq!(read(&range, 20) as usize, at);
            assert_eq!(read(&range, 28) as usize, BLOCK.min(size - at));
            next = c.process(&step(&mut peer, &range)).unwrap();
        }
        assert!(next.is_empty());
        assert!(panel.take().is_none());
        if size == LIMIT {
            assert!(via_panel(&mut c, &mut panel, FileAction::Collect).is_empty());
            check_received(&panel.take().unwrap().bytes, &peer.source);
            assert!(c.poll_panel(false).is_empty());
        } else {
            check_received(&sink.0.lock().unwrap(), &peer.source);
            assert!(matches!(
                c.file_view().unwrap().state,
                FileState::Staged { index: 0, size: n } if n == size
            ));
            assert!(via_panel(&mut c, &mut panel, FileAction::Saved).is_empty());
            assert!(decide(&mut c, FileAction::Saved).is_none());
        }
        assert!(matches!(panel.view().unwrap().state, FileState::Idle));
    }
}

#[test]
fn revoked_share_stops_before_the_last_range() {
    let (mut c, mut peer) = pair(true, false);
    peer.source.truncate(BLOCK + 13);
    let (mut panel, link) = file_pair(c.file_view().unwrap().policy).unwrap();
    c.panel = Some(link);
    let share = FileAction::Share(vec![StreamSource {
        name: "Я.bin".into(),
        size: peer.source.len(),
        input: Box::new(std::io::Cursor::new(peer.source.clone())),
    }]);
    let list = one(via_panel(&mut c, &mut panel, share));
    c.process(&step(&mut peer, &list)).unwrap();
    let descriptor = frame(4, 0, &peer.format.to_le_bytes());
    peer.process(&step(&mut c, &descriptor)).unwrap();
    peer.stream = 72;
    peer.process(&step(&mut c, &ask(72, 2, 0, BLOCK))).unwrap();
    assert!(peer.received == peer.source[..BLOCK]);
    drop(panel);
    let refused = frame(9, 2, &73u32.to_le_bytes());
    assert_eq!(step(&mut c, &ask(73, 2, BLOCK, 13)), refused);
    assert!(c.file_view().is_none());
}

#[test]
fn partial_stream_short_reply_cancel_or_revoke_retires_the_last_range() {
    for mode in ["short", "cancel", "revoke"] {
        let (mut c, mut peer) = pair(false, true);
        peer.source.truncate(BLOCK + 13);
        let (mut panel, link) = file_pair(c.file_view().unwrap().policy).unwrap();
        c.panel = Some(link);
        let desc = inspect(&mut c, &mut peer);
        c.process(&desc).unwrap();
        let sink = Capture::default();
        let receive = FileAction::ReceiveTo {
            index: 0,
            sink: Box::new(sink.clone()),
        };
        let query = one(via_panel(&mut c, &mut panel, receive));
        let first = step(&mut c, &step(&mut peer, &query));
        let tail = step(&mut c, &step(&mut peer, &first));
        let late = step(&mut peer, &tail);
        let generation = panel.view().unwrap().generation;
        match mode {
            "short" => {
                let short = frame(9, 1, &late[8..late.len() - 1]);
                assert!(c.process(&short).unwrap().is_empty());
            }
            "cancel" => {
                assert!(panel.submit(FileCommand {
                    generation: generation.clone(),
                    action: FileAction::Cancel,
                }));
            }
            _ => drop(panel),
        }
        assert!(c.process(&late).unwrap().is_empty());
        assert!(sink.0.lock().unwrap().as_slice() == &peer.source[..BLOCK]);
        let stale = FileCommand {
            generation,
            action: FileAction::Saved,
        };
        assert!(c.file_command(stale).is_none());
        if mode == "revoke" {
            assert!(c.file_view().is_none());
        } else {
            assert!(matches!(c.file_view().unwrap().state, FileState::Idle));
        }
    }
}

#[test]
fn stream_metadata_checks_count_and_total_without_reading_payloads() {
    for (count, first, valid) in [
        (1, 0, false),
        (32, 1, true),
        (33, 1, false),
        (2, MAX_STREAM - 1, true),
        (2, MAX_STREAM, false),
    ] {
        let names: FileList = (0..count)
            .map(|i| (format!("{i}.bin"), if i == 0 { first } else { 1 }))
            .collect();
        let desc = wire::descriptors(&names);
        assert_eq!(wire::metadata_list(&desc[8..]).is_some(), valid);
        let files = names
            .into_iter()
            .map(|(name, size)| StreamSource {
                name,
                size,
                input: Box::new(std::io::empty()),
            })
            .collect();
        let (mut c, _) = pair(true, false);
        assert_eq!(decide(&mut c, FileAction::Share(files)).is_some(), valid);
    }
}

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

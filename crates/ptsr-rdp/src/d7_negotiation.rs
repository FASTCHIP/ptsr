use super::*;
use std::io::Cursor;
struct Duplex {
    server: Cursor<Vec<u8>>,
    client: Vec<u8>,
}
impl Read for Duplex {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.server.read(data)
    }
}
impl Write for Duplex {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.client.extend(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn peer(flags: u8, protocol: u8) -> Duplex {
    Duplex {
        server: Cursor::new(vec![
            3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, flags, 8, 0, protocol, 0, 0, 0,
        ]),
        client: Vec::new(),
    }
}
#[test]
fn d7_mode_is_requested_once_and_not_inferred_from_the_server() {
    let protocol = SecurityProtocol::SSL | SecurityProtocol::HYBRID;
    let mut old = peer(8, 2);
    negotiate_request(&mut old, protocol).unwrap();
    assert_eq!(old.client[12], 0);
    let mut card = peer(8, 2);
    negotiate_mode(&mut card, protocol, true).unwrap();
    assert_eq!(card.client[12], 1);
    card.client[12] = 0;
    assert_eq!(card.client, old.client);
    for (flags, protocol_id) in [(0, 2), (0x10, 2), (8, 1), (8, 8)] {
        let mut rejected = peer(flags, protocol_id);
        assert!(negotiate_mode(&mut rejected, protocol, true).is_err());
        assert_eq!(rejected.client.len(), old.client.len());
        assert_eq!(rejected.client[12], 1);
    }
}

use ptsr_model::rdp::clipboard::files::{MemoryFile, valid};

pub const SIZE: u32 = 1;
pub const RANGE: u32 = 2;
const FORMAT: &[u8] = b"FileGroupDescriptorW";

pub fn word(p: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(p[at..at + 4].try_into().unwrap())
}

pub fn packet(kind: u16, flags: u16, body: &[u8]) -> Vec<u8> {
    let mut p = kind.to_le_bytes().to_vec();
    p.extend(flags.to_le_bytes());
    p.extend((body.len() as u32).to_le_bytes());
    p.extend(body);
    p
}

// Short format names, CB_ASCII_NAMES: the registered name fits in 32 bytes.
pub fn list(id: u32) -> Vec<u8> {
    let mut body = [0; 36];
    body[..4].copy_from_slice(&id.to_le_bytes());
    body[4..4 + FORMAT.len()].copy_from_slice(FORMAT);
    packet(2, 4, &body)
}

pub fn format(body: &[u8]) -> Option<u32> {
    if body.len() > 256 * 36 || !body.len().is_multiple_of(36) {
        return None;
    }
    let (all, _) = body.as_chunks::<36>();
    let mut entries = all.iter();
    let entry = entries.find(|e| e[4..].split(|b| *b == 0).next() == Some(FORMAT))?;
    let id = word(entry, 0);
    if !(0xc000..=0xffff).contains(&id)
        || entries.any(|e| e[4..].starts_with(FORMAT))
        || all.iter().filter(|e| word(*e, 0) == id).count() != 1
    {
        return None;
    }
    Some(id)
}

// cItems followed by one 592-byte FILEDESCRIPTORW. Require explicit
// FD_ATTRIBUTES | FD_FILESIZE and only a normal, non-reparse file.
pub fn descriptor(file: &MemoryFile) -> Vec<u8> {
    let mut body = vec![0; 596];
    body[0] = 1;
    body[4] = 0x44;
    body[40] = 0x80;
    body[72..76].copy_from_slice(&(file.bytes.len() as u32).to_le_bytes());
    let (units, _) = body[76..].as_chunks_mut::<2>();
    for (out, unit) in units.iter_mut().zip(file.name.encode_utf16()) {
        out.copy_from_slice(&unit.to_le_bytes());
    }
    packet(5, 1, &body)
}

pub fn metadata(body: &[u8]) -> Option<(String, usize)> {
    if body.len() != 596
        || word(body, 0) != 1
        || word(body, 4) != 0x44
        || word(body, 40) != 0x80
        || word(body, 68) != 0
    {
        return None;
    }
    let size = word(body, 72) as usize;
    let units: Vec<_> = body[76..]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let end = units.iter().position(|u| *u == 0)?;
    if units[end..].iter().any(|u| *u != 0) {
        return None;
    }
    let name = String::from_utf16(&units[..end]).ok()?;
    valid(&name, size).then_some((name, size))
}

pub fn request(id: u32, kind: u32, offset: usize, count: usize) -> Vec<u8> {
    let words = [id, 0, kind, offset as u32, 0, count as u32];
    let body: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    packet(8, 0, &body)
}

pub fn response(id: u32, data: Option<&[u8]>) -> Vec<u8> {
    let mut body = id.to_le_bytes().to_vec();
    body.extend(data.unwrap_or_default());
    packet(9, if data.is_some() { 1 } else { 2 }, &body)
}

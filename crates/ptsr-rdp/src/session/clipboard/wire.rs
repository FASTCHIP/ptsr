use ptsr_model::rdp::clipboard::files::{FileList, MAX_BATCH, checked_list};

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

// The remote name is display data only; never use it as a local path.
pub fn descriptors(files: &[(String, usize)]) -> Vec<u8> {
    let mut body = (files.len() as u32).to_le_bytes().to_vec();
    for (name, size) in files {
        let mut row = [0u8; 592];
        row[0] = 0x44;
        row[36] = 0x80;
        row[68..72].copy_from_slice(&(*size as u32).to_le_bytes());
        for (out, unit) in row[72..]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .zip(name.encode_utf16())
        {
            out.copy_from_slice(&unit.to_le_bytes());
        }
        body.extend_from_slice(&row);
    }
    packet(5, 1, &body)
}
pub fn metadata_list(body: &[u8]) -> Option<FileList> {
    if body.len() < 4 {
        return None;
    }
    let count = word(body, 0) as usize;
    if !(1..=MAX_BATCH).contains(&count) || body.len() != 4 + count * 592 {
        return None;
    }
    let mut rows = Vec::with_capacity(count);
    for row in body[4..].as_chunks::<592>().0 {
        if word(row, 0) & 0x44 != 0x44
            || word(row, 0) & !0x8000_407c != 0
            || !matches!(word(row, 36), 0x80 | 0x01 | 0x20 | 0x21)
            || word(row, 64) != 0
        {
            return None;
        }
        let units: Vec<_> = row[72..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| u16::from_le_bytes([p[0], p[1]]))
            .collect();
        let end = units.iter().position(|v| *v == 0)?;
        if units[end..].iter().any(|u| *u != 0) {
            return None;
        }
        rows.push((
            String::from_utf16(&units[..end]).ok()?,
            word(row, 68) as usize,
        ));
    }
    checked_list(&rows)?;
    Some(rows)
}
pub fn indexed(index: usize, id: u32, kind: u32, offset: usize, count: usize) -> Vec<u8> {
    let mut msg = request(id, kind, offset, count);
    msg[12..16].copy_from_slice(&(index as u32).to_le_bytes());
    msg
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

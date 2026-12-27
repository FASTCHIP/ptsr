//! Only interface 0 / alt 0 of the PTSR lab bulk pair. Opaque pipe
//! addresses are interpreted inside this one DVC, never as OS handles.
use super::*;
const CONFIG_HANDLE: u32 = 0x101;
pub(super) const IN: u32 = 0xffff_0001;
pub(super) const OUT: u32 = 0xffff_0002;
const MAX: usize = 16 * 1024;
fn word(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}
fn interface(b: &[u8]) -> Option<()> {
    if b.len() != 36
        || word(b, 0)? != ((2 << 16) | 36)
        || word(b, 4)? & 0xffff != 0
        || word(b, 8)? != 2
    {
        return None;
    }
    for i in [12, 24] {
        if !matches!(word(b, i)? & 0xffff, 0 | 64) || word(b, i + 8)? != 0 {
            return None;
        }
    }
    Some(())
}
fn selected(callback: u32, message: u32, request: u32, configuration: bool) -> DvcMessage {
    let len = if configuration { 72 } else { 64 };
    let mut words = vec![PROXY | callback, message, 0x102, request, len, len, 0];
    if configuration {
        words.extend([CONFIG_HANDLE, 1]);
    }
    words.extend([
        56,
        0x0002_54ff,
        0x201,
        2,
        0x0081_0040,
        2,
        IN,
        MAX as u32,
        0,
        0x0002_0040,
        2,
        OUT,
        MAX as u32,
        0,
        0,
        0,
    ]);
    packet(&words)
}
impl Link {
    pub(super) fn extended(&mut self, payload: &[u8]) -> Option<()> {
        let callback = self.callback?;
        if !self.bulk
            || self.permit.state() != State::Open
            || self.pending.is_some()
            || self.draining.is_some()
            || self.reply.is_some()
            || word(payload, 0)? != DEVICE_ID
        {
            return None;
        }
        let msg = word(payload, 4)?;
        let op = word(payload, 8)?;
        let size = word(payload, 12)? as usize;
        let urb = payload.get(16..16 + size)?;
        let id = word(urb, 4)?;
        let hdr = word(urb, 0)?;
        if hdr as u16 as usize != size || id > 0x7fff_ffff {
            return None;
        }
        let length = word(payload, 16 + size)? as usize;
        let data = payload.get(20 + size..)?;
        match (op, hdr >> 16, size) {
            (0x105, 0, 84) | (0x105, 1, 48) if data.is_empty() && length == 0 => {
                let config = hdr >> 16 == 0;
                if config {
                    if word(urb, 8)? & 255 == 0
                        || word(urb, 12)? != 1
                        || urb.get(52..)? != fixture::BULK_CONFIG
                    {
                        return None;
                    }
                    interface(urb.get(16..52)?)?;
                } else {
                    if !self.configured || word(urb, 8)? != CONFIG_HANDLE {
                        return None;
                    }
                    interface(urb.get(12..)?)?;
                }
                self.configured = true;
                self.reply = Some((self.device?, vec![selected(callback, msg, id, config)]));
            }
            (0x105 | 0x106, 9, 16) if self.configured && (1..=MAX).contains(&length) => {
                let pipe = word(urb, 8)?;
                let flags = word(urb, 12)?;
                let input = op == 0x105;
                if !(if input {
                    pipe == IN && matches!(flags, 1 | 3) && data.is_empty()
                } else {
                    pipe == OUT && flags == 0 && data.len() == length
                }) {
                    return None;
                }
                let endpoint = self.endpoint.as_ref()?;
                let transfer = endpoint.bulk(input, length, data)?;
                self.pending = Some(Pending {
                    message: msg,
                    request: id,
                    read: None,
                    length,
                    transfer,
                    bulk: Some((input, flags == 3, std::time::Instant::now())),
                });
            }
            _ => return None,
        }
        Some(())
    }
}

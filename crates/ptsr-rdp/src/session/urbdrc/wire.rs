//! MS-RDPEUSB 2.2.1, 2.2.4.2, 2.2.7.2–3 and 2.2.11.
use std::num::NonZeroU128;

use ironrdp_core::{Encode, EncodeResult, WriteCursor};
use ironrdp_dvc::{DvcEncode, DvcMessage};

pub(super) const PROXY: u32 = 0x4000_0000;
pub(super) const DEVICE_ID: u32 = PROXY | 4;

struct Packet(Vec<u8>);
impl Encode for Packet {
    fn encode(&self, dst: &mut WriteCursor<'_>) -> EncodeResult<()> {
        self.0.encode(dst)
    }
    fn size(&self) -> usize {
        self.0.len()
    }
    fn name(&self) -> &'static str {
        "URBDRC"
    }
}
impl DvcEncode for Packet {}

fn bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

pub(super) fn packet(words: &[u32]) -> DvcMessage {
    Box::new(Packet(bytes(words)))
}

pub(super) fn add_device(container: NonZeroU128, bulk: bool) -> DvcMessage {
    let mut out = bytes(&[PROXY | 1, 2, 0x101, 1, DEVICE_ID & !PROXY]);
    let hex = format!("{container:032X}");
    let guid = format!(
        "{{{}-{}-{}-{}-{}}}\0",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    );
    // All four strings are bounded ASCII, including the MULTI_SZ terminators.
    for field in [
        format!("PTSR_{hex}\0").as_str(),
        if bulk {
            "USB\\VID_1209&PID_0002&REV_0100\0USB\\VID_1209&PID_0002\0\0"
        } else {
            "USB\\VID_1209&PID_0001&REV_0100\0USB\\VID_1209&PID_0001\0\0"
        },
        if bulk {
            "USB\\Class_FF&SubClass_54&Prot_02\0\0"
        } else {
            "USB\\Class_FF&SubClass_54&Prot_01\0\0"
        },
        &guid,
    ] {
        out.extend((field.len() as u32).to_le_bytes());
        out.extend(field.encode_utf16().flat_map(u16::to_le_bytes));
    }
    out.extend(bytes(&[28, 1, 0x500, 0x110, 0, 0, 0]));
    Box::new(Packet(out))
}

pub(super) fn completion(
    callback: u32,
    message: u32,
    request: u32,
    data: Option<&[u8]>,
) -> DvcMessage {
    // TS_URB_RESULT_HEADER only. No data denotes a matching CANCEL_REQUEST:
    // USBD_STATUS_CANCELED and HRESULT_FROM_WIN32(ERROR_CANCELLED).
    if let Some(data) = data {
        let mut out = bytes(&[
            PROXY | callback,
            message,
            0x101,
            request,
            8,
            8,
            0,
            0,
            data.len() as u32,
        ]);
        out.extend(data);
        Box::new(Packet(out))
    } else {
        packet(&[
            PROXY | callback,
            message,
            0x102,
            request,
            8,
            8,
            0xc001_0000,
            0x8007_04c7,
            0,
        ])
    }
}

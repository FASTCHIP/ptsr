//! Explicit Linux local metadata copies only. Never cache the key or unlock a collection.
use super::{Error, ImportPreview, MAX_FILE, MetadataExport, Result, native_preview};
use crate::vault::linux::{self, Purpose};
use ring::aead::{AES_256_GCM, NONCE_LEN};
use zeroize::Zeroizing;

// Different from DPAPI. The version and purpose are authenticated, not user input.
const MAGIC: &[u8; 8] = b"PTSRLNX1";
const BINDING: &[u8] = b"PTSRLNX1:LocalMetadata";

pub(super) fn encode(data: &MetadataExport) -> Result<Vec<u8>> {
    let bytes = Zeroizing::new(crate::storage::encode_bounded(data)?);
    let size = MAGIC.len() + NONCE_LEN + bytes.len() + AES_256_GCM.tag_len();
    if size > MAX_FILE as usize {
        return Err(Error::Limit);
    }
    let sealed = linux::seal(Purpose::Metadata, BINDING, bytes)?;
    let mut output = Vec::with_capacity(size);
    output.extend_from_slice(MAGIC);
    output.extend_from_slice(&sealed);
    Ok(output)
}

pub(super) fn preview(input: &[u8]) -> Result<ImportPreview> {
    let sealed = input
        .strip_prefix(MAGIC)
        .filter(|b| b.len() > NONCE_LEN + AES_256_GCM.tag_len())
        .ok_or(Error::InvalidProtectedCopy)?;
    let json = linux::open(Purpose::Metadata, BINDING, sealed).map_err(|err| match err {
        Error::VaultUnavailable => err,
        _ => Error::InvalidProtectedCopy,
    })?;
    native_preview(&json)
}

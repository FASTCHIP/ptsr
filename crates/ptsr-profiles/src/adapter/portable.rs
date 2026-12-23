//! Password-protected transfer of PTSR metadata, independent of OS vault keys.
use super::{
    Error, ImportPreview, MAX_FILE, MetadataExport, Result, native_preview, read_selected,
    selected_path,
};
use std::path::Path;
use zeroize::Zeroizing;

fn check_passphrase(passphrase: &str) -> Result<()> {
    if passphrase.len() > 1024 || passphrase.trim().chars().take(12).count() < 12 {
        return Err(Error::InvalidInput("transfer passphrase"));
    }
    Ok(())
}

/// Encrypt a metadata snapshot outside the store lock. Run on a bounded worker.
/// No intermediate plaintext file, fallback to JSON or replacement of an existing file.
pub fn export_portable(path: &Path, data: &MetadataExport, passphrase: &str) -> Result<()> {
    check_passphrase(passphrase)?;
    selected_path(path)?;
    let root = path.parent().ok_or(Error::InvalidInput("export path"))?;
    let file = path.file_name().ok_or(Error::InvalidInput("export path"))?;
    data.validate_source()?;
    let plain = Zeroizing::new(crate::storage::encode_bounded(data)?);
    if plain.len() > MAX_FILE as usize - scryptenc::HEADER_SIZE - scryptenc::TAG_SIZE {
        return Err(Error::Limit);
    }
    let sealed = scryptenc::encrypt(plain.as_slice(), passphrase);
    crate::storage::replace_bytes(root, file, &sealed, false)
}

/// Authenticate the complete file before constructing a selection. Never apply it here.
pub fn preview_portable(path: &Path, passphrase: &str) -> Result<ImportPreview> {
    check_passphrase(passphrase)?;
    let bytes = read_selected(path)?;
    // Do not let an input file choose the worker's memory or CPU budget.
    let cost = scryptenc::Params::new(bytes.as_slice()).map_err(|_| Error::InvalidProtectedCopy)?;
    let expected = scryptenc::scrypt::Params::recommended();
    if (cost.log_n(), cost.r(), cost.p()) != (expected.log_n(), expected.r(), expected.p()) {
        return Err(Error::InvalidProtectedCopy);
    }
    let plain = Zeroizing::new(
        scryptenc::decrypt(bytes.as_slice(), passphrase)
            .map_err(|_| Error::InvalidProtectedCopy)?,
    );
    native_preview(&plain).map_err(|_| Error::InvalidProtectedCopy)
}

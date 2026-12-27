//! User-bound, versioned backup. The archive never supplies path names.
use super::*;
use crate::adapter::{read_selected, selected_path};
use std::fs;
use zeroize::Zeroizing;

const MAGIC: &[u8] = b"PTSRBAK1";
const BINDING: &[u8] = b"PTSR.LocalProfileBackup.v1";
const PARTS: [&str; 5] = [
    DB_FILE,
    "macros-v1.json",
    LAYOUT_FILE,
    FORWARDS_FILE,
    KEYS_FILE,
];
const MAX: usize = 16 * 1024 * 1024;

#[cfg(windows)]
fn protect(input: Zeroizing<Vec<u8>>) -> Result<Vec<u8>> {
    windows_dpapi::encrypt_data(&input, windows_dpapi::Scope::User, Some(BINDING))
        .map_err(|_| Error::VaultUnavailable)
}
#[cfg(windows)]
fn unprotect(input: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    windows_dpapi::decrypt_data(input, windows_dpapi::Scope::User, Some(BINDING))
        .map(Zeroizing::new)
        .map_err(|_| Error::InvalidProtectedCopy)
}
#[cfg(target_os = "linux")]
fn protect(input: Zeroizing<Vec<u8>>) -> Result<Vec<u8>> {
    use crate::vault::linux::{self, Purpose};
    linux::seal(Purpose::Metadata, BINDING, input)
}
#[cfg(target_os = "linux")]
fn unprotect(input: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    use crate::vault::linux::{self, Purpose};
    linux::open(Purpose::Metadata, BINDING, input)
}
#[cfg(not(any(windows, target_os = "linux")))]
fn protect(_: Zeroizing<Vec<u8>>) -> Result<Vec<u8>> {
    Err(Error::VaultUnavailable)
}
#[cfg(not(any(windows, target_os = "linux")))]
fn unprotect(_: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    Err(Error::VaultUnavailable)
}

fn directory(path: &Path) -> Result<()> {
    use std::path::Component;
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(Error::InvalidInput("local directory"));
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return Err(Error::InvalidInput("local drive"));
    }
    for p in path.ancestors() {
        let meta = fs::symlink_metadata(p)?;
        if !meta.is_dir() || storage::reparse(&meta) {
            return Err(Error::InvalidInput("local directory"));
        }
    }
    Ok(())
}
fn archive_file(path: &Path) -> Result<&Path> {
    selected_path(path)?;
    if path.extension().and_then(|v| v.to_str()) != Some("ptsrbak") {
        return Err(Error::InvalidInput(".ptsrbak"));
    }
    let parent = path
        .parent()
        .ok_or(Error::InvalidInput("archive directory"))?;
    directory(parent)?;
    Ok(parent)
}
fn open_archive(blob: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let data = blob
        .strip_prefix(MAGIC)
        .filter(|b| !b.is_empty())
        .ok_or(Error::InvalidProtectedCopy)?;
    let plain = unprotect(data)?;
    if plain.len() > MAX || !plain.starts_with(MAGIC) {
        return Err(Error::InvalidProtectedCopy);
    }
    Ok(plain)
}
impl Store {
    fn documents(&self) -> Result<()> {
        self.check_unchanged()?;
        self.shelf.unchanged(&self.root)?;
        if self.layout_record().is_none()
            || self.forward_record().is_none()
            || self.key_record.is_none()
            || load_key_record(&self.root) != self.key_record
        {
            return Err(Error::InvalidStore);
        }
        Ok(())
    }
    /// A synthetic marker only; no saved secret is returned or sent to the UI.
    pub fn check_profile_protection(&self) -> Result<()> {
        let marker = b"PTSR profile vault probe";
        let wrapped = protect(Zeroizing::new(marker.to_vec()))?;
        if unprotect(&wrapped)?.as_slice() != marker {
            return Err(Error::VaultUnavailable);
        }
        self.documents()
    }
    pub fn backup_existing_profile(source: &Path, destination: &Path) -> Result<()> {
        directory(source)?;
        if !PARTS.iter().any(|name| source.join(name).is_file()) {
            return Err(Error::NotFound);
        }
        Self::open(source)?.backup_profile(destination)
    }
    /// Backup carries opaque protected records, not the OS vault, trust pins or device grants.
    pub fn backup_profile(&self, destination: &Path) -> Result<()> {
        let parent = archive_file(destination)?;
        let name = destination
            .file_name()
            .ok_or(Error::InvalidInput("archive"))?;
        self.documents()?;
        let mut db = self.db.clone();
        for profile in &mut db.profiles {
            profile.fields.rdp_options.clipboard = Default::default();
        }
        let mut data = Zeroizing::new(MAGIC.to_vec());
        for item in PARTS {
            let bytes = if item == DB_FILE {
                Some(storage::encode_bounded(&db)?)
            } else {
                storage::read_raw(&self.root.join(item))?
            };
            if data.len() + 4 + bytes.as_ref().map_or(0, Vec::len) > MAX {
                return Err(Error::Limit);
            }
            data.extend_from_slice(
                &bytes
                    .as_ref()
                    .map_or(u32::MAX, |v| v.len() as u32)
                    .to_le_bytes(),
            );
            if let Some(v) = bytes {
                data.extend_from_slice(&v);
            }
        }
        let sealed = protect(data.clone())?;
        if sealed.len() > MAX - MAGIC.len() {
            return Err(Error::Limit);
        }
        let mut blob = MAGIC.to_vec();
        blob.extend_from_slice(&sealed);
        if open_archive(&blob)? != data {
            return Err(Error::InvalidProtectedCopy);
        }
        self.documents()?;
        storage::replace_bytes(parent, name, &blob, false)?;
        if read_selected(destination)?.as_slice() != blob {
            return Err(Error::ChangedOnDisk);
        }
        Ok(())
    }
    /// Restore into a newly allocated sibling; never merge or overwrite a live profile.
    pub fn restore_profile(archive: &Path, parent: &Path) -> Result<PathBuf> {
        archive_file(archive)?;
        directory(parent)?;
        let data = open_archive(&read_selected(archive)?)?;
        let mut tail = &data[MAGIC.len()..];
        let mut entries = Vec::new();
        for item in PARTS {
            let (len, rest) = tail
                .split_first_chunk::<4>()
                .ok_or(Error::InvalidProtectedCopy)?;
            let size = u32::from_le_bytes(*len);
            tail = rest;
            if size == u32::MAX && item != DB_FILE {
                continue;
            }
            let (bytes, rest) = tail
                .split_at_checked(size as usize)
                .ok_or(Error::InvalidProtectedCopy)?;
            entries.push((item, bytes));
            tail = rest;
        }
        if !tail.is_empty() {
            return Err(Error::InvalidProtectedCopy);
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix("ptsr-restored-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let stage = builder.tempdir_in(parent)?;
        for (name, bytes) in entries {
            storage::replace_bytes(stage.path(), name, bytes, false)?;
        }
        {
            let fresh = Self::open(stage.path())?;
            fresh.documents()?;
            if fresh
                .db
                .profiles
                .iter()
                .any(|p| p.fields.rdp_options.clipboard != Default::default())
            {
                return Err(Error::InvalidProtectedCopy);
            }
        }
        Ok(stage.keep())
    }
}
#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn profile_backup_reopens_in_new_directory_and_rejects_tampering() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("source");
        let out = root.path().join("archive.ptsrbak");
        let mut book = Store::open(&dir).unwrap();
        let row = book
            .save_macro(
                "Recovery".into(),
                SecretText::new("echo archive-proof".into()),
            )
            .unwrap();
        book.check_profile_protection().unwrap();
        book.backup_profile(&out).unwrap();
        assert!(book.backup_profile(&out).is_err());
        let restored = Store::restore_profile(&out, root.path()).unwrap();
        assert_ne!(restored, dir);
        let copy = Store::open(&restored).unwrap();
        assert!(
            copy.use_macro(&row.id, |body| body == "echo archive-proof")
                .unwrap()
        );
        let mut bytes = fs::read(&out).unwrap();
        assert!(!bytes.windows(8).any(|s| s == b"Recovery"));
        let mid = bytes.len() / 2;
        bytes[mid] ^= 1;
        fs::write(&out, bytes).unwrap();
        assert!(Store::restore_profile(&out, root.path()).is_err());
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 3);
    }
}

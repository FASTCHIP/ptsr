//! File-picker boundary for metadata interchange. No default paths, registry reads or transport.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    path::Path,
};

use ptsr_model::{ProfileDraft, Protocol};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{Error, MetadataExport, Result, Store, data::*};

mod portable;
pub use portable::{export_portable, preview_portable};

const MAX_FILE: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportFormat {
    NativeJson,
    LocalProtected,
    MobaBookmarks,
    PuttyReg,
}

/// These fields are display data, not commands or shell arguments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImportRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<ptsr_model::SessionIcon>,
    #[serde(skip_serializing_if = "ptsr_model::rdp::Resolution::is_default")]
    pub resolution: ptsr_model::rdp::Resolution,
    #[serde(skip_serializing_if = "ptsr_model::rdp::Options::is_default")]
    pub rdp_options: ptsr_model::rdp::Options,
    pub name: String,
    pub folder: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub username: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

impl From<SessionFields> for ImportRow {
    fn from(f: SessionFields) -> Self {
        Self {
            icon: f.icon,
            resolution: f.resolution,
            rdp_options: f.rdp_options,
            name: f.name,
            folder: f.folder,
            protocol: f.protocol.into(),
            host: f.host,
            port: f.port,
            username: f.username,
            tags: f.tags,
        }
    }
}

impl ImportRow {
    fn fields(&self) -> Result<SessionFields> {
        SessionFields::from_draft(ProfileDraft {
            icon: self.icon,
            resolution: self.resolution,
            rdp_options: self.rdp_options,
            gateway: None,
            id: None,
            name: self.name.clone(),
            folder: self.folder.clone(),
            protocol: self.protocol,
            host: self.host.clone(),
            port: self.port,
            username: self.username.clone(),
            tags: self.tags.clone(),
        })
    }
}

/// Immutable preview: selection uses zero-based indexes into `rows()`, not file line numbers.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ImportPreview {
    rows: Vec<ImportRow>,
    folders: BTreeSet<String>,
    folder_tags: BTreeMap<String, Vec<String>>,
    skipped: usize,
}

impl ImportPreview {
    pub fn rows(&self) -> &[ImportRow] {
        &self.rows
    }

    pub fn source_folders(&self) -> &BTreeSet<String> {
        &self.folders
    }

    /// Own tags only, keyed by the exact declared path, not display order.
    pub fn folder_tags(&self) -> &BTreeMap<String, Vec<String>> {
        &self.folder_tags
    }

    pub fn skipped(&self) -> usize {
        self.skipped
    }

    fn push(&mut self, row: SessionFields) -> Result<()> {
        if self.rows.len() == MAX_ROWS {
            return Err(Error::Limit);
        }
        row.validate()?;
        self.rows.push(row.into());
        Ok(())
    }

    fn add_folder(&mut self, raw: &str) -> Result<()> {
        let folder = folder_path(raw)?;
        if !folder.is_empty() {
            self.folders.insert(folder);
        }
        if self.folders.len() > MAX_ROWS {
            return Err(Error::Limit);
        }
        Ok(())
    }
}

pub(crate) fn selected_path(path: &Path) -> Result<()> {
    let name = path.file_name().and_then(|s| s.to_str());
    if !path.is_absolute()
        || name.is_none_or(|name| {
            // file_name() normalizes trailing separators and `/.`; never export to a different path.
            if !path
                .as_os_str()
                .as_encoded_bytes()
                .ends_with(name.as_bytes())
            {
                return true;
            }
            let name = name.trim_end_matches(['.', ' ']);
            ["profiles-v1.json", "ssh-pins-v1.json", "profiles.lock"]
                .iter()
                .any(|reserved| name.eq_ignore_ascii_case(reserved))
                || (cfg!(windows) && name.contains(':'))
        })
    {
        return Err(Error::InvalidInput("selected file path"));
    }
    Ok(())
}

pub(crate) fn read_selected(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    selected_path(path)?;
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file() || crate::storage::reparse(&meta) {
        return Err(Error::InvalidInput("regular import file"));
    }
    if meta.len() > MAX_FILE {
        return Err(Error::Limit);
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: don't follow a substituted final component.
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || crate::storage::reparse(&meta) {
        return Err(Error::InvalidInput("regular import file"));
    }
    if meta.len() > MAX_FILE {
        return Err(Error::Limit);
    }
    let mut bytes = Zeroizing::new(Vec::new());
    // The limit is a hard I/O cap, not just a pre-open size check.
    (&file).take(meta.len()).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != meta.len() || file.metadata()?.len() != meta.len() {
        return Err(Error::InvalidInput("import file changed while reading"));
    }
    Ok(bytes)
}

/// Parse only the explicitly selected, absolute regular file (maximum 16 MiB).
/// The result retains no raw import content, IDs, options or credentials.
pub fn preview_import_file(path: &Path, format: ImportFormat) -> Result<ImportPreview> {
    let bytes = read_selected(path)?;
    match format {
        ImportFormat::NativeJson => {
            native_preview(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
        }
        ImportFormat::LocalProtected => {
            let json = open_protected(&bytes)?;
            native_preview(&json).map_err(|_| Error::InvalidProtectedCopy)
        }
        ImportFormat::MobaBookmarks => moba(&text_file(&bytes, true)?),
        ImportFormat::PuttyReg => putty(&text_file(&bytes, false)?),
    }
}

fn native_preview(json: &[u8]) -> Result<ImportPreview> {
    let data: MetadataExport = decode_json(json)?;
    data.validate_source()?;
    let mut out = ImportPreview {
        folder_tags: data.folder_tags,
        ..Default::default()
    };
    for folder in data.folders {
        out.add_folder(&folder)?;
    }
    for row in data.sessions {
        out.push(row)?;
    }
    Ok(out)
}

#[cfg(windows)]
mod protected {
    use super::*;
    use windows_dpapi::{Scope, decrypt_data, encrypt_data};

    // Versioned binary envelope: magic, exact LE blob length, user-bound DPAPI blob.
    const MAGIC: &[u8; 8] = b"PTSRLOC1";
    const BINDING: &[u8] = b"PTSR.LocalMetadata.v1";

    pub(super) fn encode(json: Zeroizing<Vec<u8>>) -> Result<Vec<u8>> {
        let blob =
            encrypt_data(&json, Scope::User, Some(BINDING)).map_err(|_| Error::VaultUnavailable)?;
        if blob.is_empty() || blob.len() > MAX_FILE as usize - 12 {
            return Err(Error::Limit);
        }
        let mut bytes = Vec::with_capacity(12 + blob.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&(blob.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&blob);
        Ok(bytes)
    }

    pub(super) fn open(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        let (size, blob) = bytes
            .strip_prefix(MAGIC)
            .and_then(|rest| rest.split_first_chunk::<4>())
            .ok_or(Error::InvalidProtectedCopy)?;
        if blob.is_empty() || u32::from_le_bytes(*size) as usize != blob.len() {
            return Err(Error::InvalidProtectedCopy);
        }
        let json = Zeroizing::new(
            decrypt_data(blob, Scope::User, Some(BINDING))
                .map_err(|_| Error::InvalidProtectedCopy)?,
        );
        if json.len() as u64 > MAX_FILE {
            return Err(Error::Limit);
        }
        Ok(json)
    }
}

#[cfg(target_os = "linux")]
mod protected;

#[cfg(not(any(windows, target_os = "linux")))]
mod protected {
    use super::*;
    pub(super) fn encode(_: Zeroizing<Vec<u8>>) -> Result<Vec<u8>> {
        Err(Error::VaultUnavailable)
    }
    pub(super) fn open(_: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        Err(Error::VaultUnavailable)
    }
}

fn open_protected(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    #[cfg(test)]
    if let Some(open) = recovery_tests::OPEN.get() {
        return open(bytes);
    }
    protected::open(bytes)
}

impl Store {
    /// Atomically insert selected rows; repeated metadata does not change existing rows.
    /// Source-declared folders (including empty ones) are applied only on explicit opt-in.
    pub fn apply_import_preview(
        &mut self,
        preview: &ImportPreview,
        selected: &[usize],
        include_source_folders: bool,
    ) -> Result<usize> {
        let folders = if include_source_folders {
            preview.folders.clone()
        } else {
            BTreeSet::new()
        };
        self.import_selection(preview, selected, folders)
            .map(|(sessions, _)| sessions)
    }

    /// Use the same sorted order as `source_folders()`. Counts are new sessions and
    /// new explicit folder records, not the parents inferred for display.
    pub fn apply_selected_import(
        &mut self,
        preview: &ImportPreview,
        selected: &[usize],
        selected_folders: &[usize],
    ) -> Result<(usize, usize)> {
        if selected_folders.len() > MAX_ROWS {
            return Err(Error::Limit);
        }
        let mut mask = vec![false; preview.folders.len()];
        for &i in selected_folders {
            *mask
                .get_mut(i)
                .ok_or(Error::InvalidInput("folder selection"))? = true;
        }
        let folders = preview
            .folders
            .iter()
            .zip(mask)
            .filter_map(|(path, checked)| checked.then_some(path))
            .cloned()
            .collect();
        self.import_selection(preview, selected, folders)
    }

    fn import_selection(
        &mut self,
        preview: &ImportPreview,
        selected: &[usize],
        folders: BTreeSet<String>,
    ) -> Result<(usize, usize)> {
        if selected.len() > MAX_ROWS || selected.iter().any(|&i| i >= preview.rows.len()) {
            return Err(Error::InvalidInput("import selection"));
        }
        let mut seen = BTreeSet::new();
        let sessions = selected
            .iter()
            .filter(|&&i| seen.insert(i))
            .map(|&i| preview.rows[i].fields())
            .collect::<Result<_>>()?;
        self.import_counted(MetadataExport {
            format: EXPORT_FORMAT.into(),
            folder_tags: preview
                .folder_tags
                .iter()
                .filter(|(path, _)| folders.contains(*path))
                .map(|(path, tags)| (path.clone(), tags.clone()))
                .collect(),
            folders,
            sessions,
        })
    }

    /// A local OS-protected user copy, never a portable or unprotected fallback.
    pub fn export_protected_file(&self, path: &Path) -> Result<()> {
        selected_path(path)?;
        let root = path.parent().ok_or(Error::InvalidInput("export path"))?;
        let file = path.file_name().ok_or(Error::InvalidInput("export path"))?;
        let data = self.export_metadata()?;
        data.validate_source()?;
        let json = Zeroizing::new(crate::storage::encode_bounded(&data)?);
        let encode = protected::encode;
        #[cfg(test)]
        let encode = recovery_tests::ENCODE.get().unwrap_or(encode);
        let bytes = encode(json.clone())?;
        // Reopen independently: the vault may have become unavailable since sealing.
        if open_protected(&bytes)? != json {
            return Err(Error::InvalidProtectedCopy);
        }
        crate::storage::replace_bytes(root, file, &bytes, false)
    }

    /// Write portable metadata to the explicitly selected new file. Never overwrite an existing file.
    pub fn export_metadata_file(&self, path: &Path) -> Result<()> {
        selected_path(path)?;
        let native = self.export_metadata()?;
        let root = path.parent().ok_or(Error::InvalidInput("export path"))?;
        let file = path.file_name().ok_or(Error::InvalidInput("export path"))?;
        crate::storage::replace(root, file, &native, false)?;
        Ok(())
    }
}

fn decode_json<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| Error::InvalidInput("session JSON"))
}

fn decimal_port(s: &str) -> Option<u16> {
    let s = s.trim();
    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn text_file(bytes: &[u8], allow_1251: bool) -> Result<Zeroizing<String>> {
    if let Some(raw) = bytes.strip_prefix(b"\xff\xfe") {
        let (words, tail) = raw.as_chunks::<2>();
        if !tail.is_empty() {
            return Err(Error::InvalidInput("UTF-16LE import text"));
        }
        let mut out = Zeroizing::new(String::new());
        for ch in char::decode_utf16(words.iter().copied().map(u16::from_le_bytes)) {
            out.push(ch.map_err(|_| Error::InvalidInput("UTF-16LE import text"))?);
        }
        return Ok(out);
    }
    let raw = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    if let Ok(text) = std::str::from_utf8(raw) {
        return Ok(Zeroizing::new(text.into()));
    }
    if allow_1251 {
        return Ok(Zeroizing::new(
            raw.iter()
                .map(|&b| match b {
                    0..=127 => char::from(b),
                    192..=255 => char::from_u32(0x410 + u32::from(b - 192)).unwrap_or('\u{fffd}'),
                    _ => CP1251[usize::from(b - 128)],
                })
                .collect(),
        ));
    }
    Err(Error::InvalidInput("import text encoding"))
}

const CP1251: [char; 64] = [
    'Ђ', 'Ѓ', '‚', 'ѓ', '„', '…', '†', '‡', '€', '‰', 'Љ', '‹', 'Њ', 'Ќ', 'Ћ', 'Џ', 'ђ', '‘', '’',
    '“', '”', '•', '–', '—', '\u{fffd}', '™', 'љ', '›', 'њ', 'ќ', 'ћ', 'џ', '\u{a0}', 'Ў', 'ў',
    'Ј', '¤', 'Ґ', '¦', '§', 'Ё', '©', 'Є', '«', '¬', '\u{ad}', '®', 'Ї', '°', '±', 'І', 'і', 'ґ',
    'µ', '¶', '·', 'ё', '№', 'є', '»', 'ј', 'Ѕ', 'ѕ', 'ї',
];

fn moba(text: &str) -> Result<ImportPreview> {
    // A group folder may follow its rows. Collect only sanitized rows until the next section.
    fn finish(
        out: &mut ImportPreview,
        start: usize,
        folder: Option<&str>,
        cloned_folder_bytes: &mut u64,
    ) -> Result<()> {
        if let Some(raw) = folder {
            let folder = folder_path(raw.trim())?;
            *cloned_folder_bytes += folder.len() as u64 * (out.rows.len() - start) as u64;
            if *cloned_folder_bytes > MAX_FILE {
                return Err(Error::Limit);
            }
            out.add_folder(&folder)?;
            for r in &mut out.rows[start..] {
                r.folder.clone_from(&folder);
            }
        }
        Ok(())
    }

    let mut out = ImportPreview::default();
    let (mut found, mut active, mut start, mut folder) = (false, false, 0, None);
    let mut cloned_folder_bytes = 0;
    for line in text.lines() {
        let header = line.trim();
        if let Some(section) = header.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
            if active {
                finish(&mut out, start, folder, &mut cloned_folder_bytes)?;
            }
            let (prefix, suffix) = section.split_once('_').unwrap_or((section, ""));
            active = prefix.eq_ignore_ascii_case("Bookmarks")
                && (section == prefix
                    || (!suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())));
            found |= active;
            start = out.rows.len();
            folder = None;
            continue;
        }
        if !active {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if name.eq_ignore_ascii_case("SubRep") {
            if folder.is_none() {
                folder = Some(value);
            }
            continue;
        }
        let Some((icon, contents)) = value.strip_prefix('#').and_then(|s| s.split_once('#')) else {
            continue;
        };
        if icon.is_empty() || !icon.bytes().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let mut f = contents.split('#').next().unwrap_or_default().split('%');
        let (protocol, default_port) = match f.next() {
            Some("0" | "7") => (ProtocolKey::Ssh, 22),
            Some("1") => (ProtocolKey::Telnet, 23),
            Some("4") => (ProtocolKey::Rdp, 3389),
            _ => {
                out.skipped += 1;
                continue;
            }
        };
        let host = f.next().unwrap_or_default();
        let port = match f.next() {
            None | Some("") => default_port,
            Some(s) => decimal_port(s).unwrap_or_default(),
        };
        let row = SessionFields {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            name: name.trim().into(),
            folder: String::new(),
            protocol,
            host: host.trim().into(),
            port,
            username: f.next().unwrap_or_default().into(),
            tags: Vec::new(),
        };
        if row.validate().is_ok() {
            out.push(row)?;
        } else {
            out.skipped += 1;
        }
    }
    if !found {
        return Err(Error::InvalidInput("MobaXterm bookmarks section"));
    }
    if active {
        finish(&mut out, start, folder, &mut cloned_folder_bytes)?;
    }
    Ok(out)
}

#[derive(Default)]
struct PuttySession<'a> {
    name: &'a str,
    host: Option<String>,
    port: Option<u16>,
    username: Option<String>,
    protocol: Option<String>,
    invalid: bool,
}

impl PuttySession<'_> {
    fn append(self, out: &mut ImportPreview) -> Result<()> {
        let row = SessionFields {
            icon: None,
            resolution: Default::default(),
            rdp_options: Default::default(),
            name: percent_decode(self.name).unwrap_or_default(),
            folder: String::new(),
            protocol: ProtocolKey::Ssh,
            host: self.host.unwrap_or_default(),
            port: self.port.unwrap_or(22),
            username: self.username.unwrap_or_default(),
            tags: Vec::new(),
        };
        if !self.invalid
            && self
                .protocol
                .as_deref()
                .is_none_or(|p| p.eq_ignore_ascii_case("ssh"))
            && row.validate().is_ok()
        {
            out.push(row)?;
        } else {
            out.skipped += 1;
        }
        Ok(())
    }
}

fn percent_decode(text: &str) -> Option<String> {
    let mut bytes = text.bytes();
    let mut decoded = Vec::new();
    while let Some(b) = bytes.next() {
        decoded.push(if b == b'%' {
            let hi = char::from(bytes.next()?).to_digit(16)?;
            let lo = char::from(bytes.next()?).to_digit(16)?;
            (hi * 16 + lo) as u8
        } else {
            b
        });
    }
    String::from_utf8(decoded).ok()
}

fn reg_string(value: &str) -> Option<String> {
    let mut chars = value.strip_prefix('"')?.strip_suffix('"')?.chars();
    let mut decoded = String::new();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next()? {
                c @ ('"' | '\\') => decoded.push(c),
                _ => return None,
            },
            '"' => return None,
            c => decoded.push(c),
        }
    }
    Some(decoded)
}

fn putty(text: &str) -> Result<ImportPreview> {
    const PREFIX: &str = "HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\";
    let mut lines = text.lines();
    if !matches!(
        lines.next().map(str::trim),
        Some("Windows Registry Editor Version 5.00" | "REGEDIT4")
    ) {
        return Err(Error::InvalidInput("PuTTY registry-export file"));
    }
    let mut out = ImportPreview::default();
    let mut found = false;
    let mut session: Option<PuttySession<'_>> = None;
    for line in lines.map(str::trim) {
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if let Some(row) = session.take() {
                row.append(&mut out)?;
            }
            if header
                .get(..PREFIX.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(PREFIX))
            {
                let name = &header[PREFIX.len()..];
                if !name.is_empty() && !name.contains('\\') {
                    found = true;
                    session = Some(PuttySession {
                        name,
                        ..PuttySession::default()
                    });
                }
            }
        } else if let Some(row) = session.as_mut()
            && let Some((key, value)) = line.split_once('=')
        {
            if key.eq_ignore_ascii_case("\"HostName\"") {
                row.host = reg_string(value);
                row.invalid |= row.host.is_none();
            } else if key.eq_ignore_ascii_case("\"UserName\"") {
                row.username = reg_string(value);
                row.invalid |= row.username.is_none();
            } else if key.eq_ignore_ascii_case("\"Protocol\"") {
                row.protocol = reg_string(value);
                row.invalid |= row.protocol.is_none();
            } else if key.eq_ignore_ascii_case("\"PortNumber\"") {
                row.port = value
                    .strip_prefix("dword:")
                    .filter(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .and_then(|s| u16::from_str_radix(s, 16).ok());
                row.invalid |= row.port.is_none();
            }
        }
    }
    if let Some(row) = session {
        row.append(&mut out)?;
    }
    if !found {
        return Err(Error::InvalidInput("PuTTY sessions section"));
    }
    Ok(out)
}

#[cfg(test)]
mod recovery_tests;

#[cfg(test)]
mod nla_tests {
    use super::*;
    use ptsr_model::rdp::Nla;
    use serde_json::json;

    #[test]
    fn d9_native_preview_preserves_nla_without_granting_legacy_ntlm() {
        let mut book = json!({
            "format": EXPORT_FORMAT,
            "folders": [],
            "sessions": [{
                "name": "QA", "folder": "", "protocol": "rdp",
                "host": "desk.lab.invalid", "port": 3389, "username": "qa@LAB.INVALID",
                "rdp_options": {"strict_name": true, "dual_monitor": true}
            }]
        });
        let preview = |book: &serde_json::Value| native_preview(&serde_json::to_vec(book).unwrap());
        for (value, expected) in [
            (None, Nla::ConfirmNtlm),
            (Some(json!("SystemKerberosOnly")), Nla::SystemKerberosOnly),
            (Some(json!("Ntlm")), Nla::Ntlm),
        ] {
            if let Some(value) = value {
                book["sessions"][0]["rdp_options"]["nla"] = value;
            }
            let parsed = preview(&book).unwrap();
            let [row] = parsed.rows() else {
                panic!("expected one preview row");
            };
            let options = row.fields().unwrap().rdp_options;
            assert_eq!(options, row.rdp_options);
            assert!(options.strict_name && options.dual_monitor);
            assert_eq!(options.nla, expected);
        }
        book["sessions"][0]["rdp_options"]["nla"] = json!("Unknown");
        assert!(preview(&book).is_err());
    }
}

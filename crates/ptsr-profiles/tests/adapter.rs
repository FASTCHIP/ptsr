#[cfg(target_os = "linux")]
mod support;
use std::{
    fs,
    path::{Path, PathBuf},
};

use ptsr_model::{PasswordChange, ProfileDraft, Protocol};
use ptsr_profiles::{
    Error, Store,
    adapter::{ImportFormat, preview_import_file},
};
use serde_json::{Value, json};

const KEY: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const SECRET: &str = "never-retain-secret-marker";

fn fixture() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("ptsr-adapter-test-")
        .tempdir()
        .unwrap()
}

fn write(root: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = root.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

#[test]
fn imported_rdp_domain_user_can_save_a_manual_password_and_resolution_then_reopen() {
    #[cfg(target_os = "linux")]
    if !support::child(true) {
        return;
    }
    use ptsr_model::{SecretText, rdp::Resolution};
    let tmp = fixture();
    let root = tmp.path();
    let path = write(
        root,
        "bookmarks.ini",
        b"[Bookmarks]\nQA=#42#4%127.0.0.1%3389%LAB\\tester\n",
    );
    let preview = preview_import_file(&path, ImportFormat::MobaBookmarks).unwrap();
    let mut store = Store::open(&root.join("store")).unwrap();
    assert_eq!(
        store.apply_import_preview(&preview, &[0], false).unwrap(),
        1
    );
    let p = store.snapshot().profiles.remove(0);
    assert!(!p.has_password);
    assert_eq!(p.username, r"LAB\tester");
    let id = p.id.clone();
    let draft = ProfileDraft {
        id: Some(p.id),
        name: p.name,
        folder: p.folder,
        protocol: p.protocol,
        gateway: None,
        icon: None,
        resolution: Resolution::FullHd,
        rdp_options: ptsr_model::rdp::Options {
            strict_name: true,
            depth: ptsr_model::rdp::Depth::Bpp16,
            ..Default::default()
        },
        host: p.host,
        port: p.port,
        username: p.username,
        tags: Vec::new(),
    };
    store
        .save_profile(
            draft,
            PasswordChange::New(SecretText::new("temporary-fixture".into())),
        )
        .unwrap();
    drop(store);
    let store = Store::open(&root.join("store")).unwrap();
    let p = store.snapshot().profiles.remove(0);
    assert!(p.has_password);
    assert_eq!(p.resolution, Resolution::FullHd);
    assert!(p.rdp_options.strict_name);
    assert_eq!(p.rdp_options.depth, ptsr_model::rdp::Depth::Bpp16);
    assert!(
        store
            .with_transport_password(&id, Protocol::Rdp, &p.host, p.port, &p.username, |v| v
                == Some("temporary-fixture"))
            .unwrap()
    );
}
#[test]
fn native_rejects_foreign_formats_and_embedded_secrets() {
    let dir = fixture();
    let path = dir.path().join("book.json");
    for value in [
        json!({"format":"foreign-sessions-v1","folders":[],"sessions":[]}),
        json!({"format":"ptsr-sessions-v1","folders":[],"sessions":[{"name":"example","folder":"","host":"example.invalid","port":22,"username":"test","protocol":"ssh","password":"not-importable"}]}),
    ] {
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
        assert!(preview_import_file(&path, ImportFormat::NativeJson).is_err());
    }
}
#[test]
fn source_style_moba_bookmarks_only_across_encodings() {
    let tmp = fixture();
    // This uses the pinned parser's #icon#kind%host%port%user layout, incl. late SubRep.
    let fixture = format!(
        "[Passwords]\r\nWrong=#11#0%password.invalid%22%{SECRET}\r\n[Bookmarks]\r\nЯ=#12#7%ssh.invalid%%user%{SECRET}#ignored\r\nUnsupported=#3#2%file.invalid%%user\r\nSubRep=Team\\Ops\r\n[Bookmarks_3]\r\nRDP=#4#4%rdp.invalid%%domain\\user#{SECRET}\r\nTelnet=#5#1%tn.invalid%99%\r\nBad=#4#0%invalid.example%70000%user\r\n[Macros]\r\nWrong2=#3#0%macro.invalid%%{SECRET}\r\n"
    );
    let utf8 = write(tmp.path(), "bookmarks.mxtsessions", fixture.as_bytes());
    let utf16_bytes: Vec<_> = [0xff, 0xfe]
        .into_iter()
        .chain(fixture.encode_utf16().flat_map(u16::to_le_bytes))
        .collect();
    let utf16 = write(tmp.path(), "bookmarks-utf16.ini", &utf16_bytes);
    let cp1251_bytes: Vec<_> = fixture
        .chars()
        .map(|ch| {
            if ch == 'Я' {
                0xdf
            } else {
                u8::try_from(u32::from(ch)).unwrap()
            }
        })
        .collect();
    let cp1251 = write(tmp.path(), "bookmarks-cp1251.ini", &cp1251_bytes);
    let a = preview_import_file(&utf8, ImportFormat::MobaBookmarks).unwrap();
    assert_eq!(
        a,
        preview_import_file(&utf16, ImportFormat::MobaBookmarks).unwrap()
    );
    assert_eq!(
        a,
        preview_import_file(&cp1251, ImportFormat::MobaBookmarks).unwrap()
    );
    assert_eq!(a.skipped(), 2);
    assert_eq!(
        a.source_folders().iter().collect::<Vec<_>>(),
        vec!["Team/Ops"]
    );
    let rows = a.rows();
    assert_eq!(
        rows.iter()
            .map(|r| (
                r.name.as_str(),
                r.protocol,
                r.host.as_str(),
                r.port,
                r.username.as_str()
            ))
            .collect::<Vec<_>>(),
        vec![
            ("Я", Protocol::Ssh, "ssh.invalid", 22, "user"),
            ("RDP", Protocol::Rdp, "rdp.invalid", 3389, "domain\\user"),
            ("Telnet", Protocol::Telnet, "tn.invalid", 99, "")
        ]
    );
    assert!(!format!("{a:?}").contains(SECRET));
    let unrelated = write(tmp.path(), "unrelated.ini", b"[Credentials]\nitem=foo\n");
    assert!(preview_import_file(&unrelated, ImportFormat::MobaBookmarks).is_err());
}

#[test]
fn moba_rejects_preview_folder_amplification() {
    let tmp = fixture();
    let segment = "Я".repeat(1000);
    let mut text = format!("[Bookmarks]\nSubRep={segment}/{segment}\n");
    let valid_path = write(tmp.path(), "long-folder.ini", text.as_bytes());
    assert_eq!(
        preview_import_file(&valid_path, ImportFormat::MobaBookmarks)
            .unwrap()
            .source_folders()
            .len(),
        1
    );
    // Stay within the file and row caps; repeated long folder paths exceed the preview cap.
    for i in 0..5000 {
        text.push_str(&format!("row{i}=#1#0%host.invalid%22%name\n"));
    }
    let path = write(tmp.path(), "amplified.ini", text.as_bytes());
    assert!(matches!(
        preview_import_file(&path, ImportFormat::MobaBookmarks),
        Err(Error::Limit)
    ));
}

#[test]
fn parses_selected_putty_reg_file_only_and_never_expands_values() {
    let tmp = fixture();
    let reg = format!(
        r#"Windows Registry Editor Version 5.00

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\Ops%20%F0%9F%94%91]
"HostName"="putty.invalid"
"PortNumber"=dword:000008ae
"UserName"="DOMAIN\\%USERNAME%"
"Protocol"="ssh"
"PublicKeyFile"="{SECRET}.ppk"
"Password"="{SECRET}"
"ProxyCommand"="{SECRET}"
"HostKey"="{SECRET}"
[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\unsupported]
"HostName"="other.invalid"
"Protocol"="telnet"
[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\bad]
"HostName"="%COMPUTERNAME%"
[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\SshHostKeys]
"HostName"="ignored.invalid"
"PortNumber"=dword:00000016
"#
    );
    let path = write(
        tmp.path(),
        "chosen.reg",
        &[0xff, 0xfe]
            .into_iter()
            .chain(reg.encode_utf16().flat_map(u16::to_le_bytes))
            .collect::<Vec<_>>(),
    );
    let preview = preview_import_file(&path, ImportFormat::PuttyReg).unwrap();
    assert_eq!(preview.skipped(), 2);
    assert_eq!(
        serde_json::to_value(preview.rows()).unwrap(),
        json!([{
            "name":"Ops 🔑", "protocol":"ssh", "folder":"", "host":"putty.invalid", "port":2222, "username":"DOMAIN\\%USERNAME%"
        }])
    );
    assert!(preview_import_file(&path, ImportFormat::MobaBookmarks).is_err());
    assert!(!format!("{preview:?}").contains(SECRET));
}

#[test]
fn native_preview_preserves_only_the_selected_profiles_tags_after_restart() {
    let tmp = fixture();
    let root = tmp.path();
    let mut source = Store::open(&root.join("source")).unwrap();
    let draft = |port, tags| ProfileDraft {
        id: None,
        icon: None,
        resolution: Default::default(),
        rdp_options: Default::default(),
        gateway: None,
        name: "Demo".into(),
        folder: "One/Two".into(),
        protocol: Protocol::Ssh,
        host: "host.invalid".into(),
        port,
        username: "qa".into(),
        tags,
    };
    let tags = vec!["отдел 7".to_owned(), "a,b".into(), "смена".into()];
    source
        .save_profiles(vec![draft(22, vec![]), draft(2222, tags.clone())])
        .unwrap();
    let file = root.join("book.json");
    source.export_metadata_file(&file).unwrap();
    let data: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert!(data["sessions"][0].get("tags").is_none());
    assert_eq!(data["sessions"][1]["tags"], json!(tags));
    let preview = preview_import_file(&file, ImportFormat::NativeJson).unwrap();
    fs::remove_file(file).unwrap();
    let target = root.join("target");
    let mut dest = Store::open(&target).unwrap();
    for added in [1, 0] {
        assert_eq!(
            dest.apply_import_preview(&preview, &[1, 1], false).unwrap(),
            added
        );
    }
    drop(dest);
    let rows = Store::open(&target).unwrap().snapshot().profiles;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].port, 2222);
    assert_eq!(rows[0].tags, tags);
}

#[test]
fn declared_folder_selection_is_atomic_and_distinct_from_inferred_parents() {
    let tmp = fixture();
    let file = tmp.path().join("folders.json");
    let data = json!({"format":"ptsr-sessions-v1", "sessions":[],
        "folders":["AA/Leaf", "A/Leaf/Sub", "A", "A/Leaf", "A//Leaf"]});
    fs::write(&file, serde_json::to_vec(&data).unwrap()).unwrap();
    let preview = preview_import_file(&file, ImportFormat::NativeJson).unwrap();
    fs::remove_file(file).unwrap();
    let mut store = Store::open(&tmp.path().join("book")).unwrap();
    assert!(store.apply_selected_import(&preview, &[], &[1, 4]).is_err());
    assert!(store.apply_selected_import(&preview, &[0], &[1]).is_err());
    assert!(store.snapshot().folders.is_empty());
    let mut apply = |indices: &[usize], expected| {
        assert_eq!(
            store.apply_selected_import(&preview, &[], indices).unwrap(),
            (0, expected)
        );
        serde_json::to_value(store.export_metadata().unwrap()).unwrap()["folders"].clone()
    };
    assert_eq!(apply(&[1, 1], 1), json!(["A/Leaf"]));
    assert_eq!(apply(&[1], 0), json!(["A/Leaf"]));
    assert_eq!(apply(&[3, 0], 2), json!(["A", "A/Leaf", "AA/Leaf"]));
    assert_eq!(store.snapshot().folders, ["A", "A/Leaf", "AA", "AA/Leaf"]);
}

#[test]
fn export_rejects_directory_suffix_without_creating_a_normalized_file() {
    let tmp = fixture();
    let root = tmp.path();
    let store = Store::open(&root.join("store")).unwrap();
    let output = root.join("output");
    fs::create_dir(&output).unwrap();
    let file = output.join("book.ptsr");
    for path in [file.join(""), file.join("."), output.join("book.ptsr/.")] {
        assert_ne!(path.as_os_str(), file.as_os_str());
        assert_eq!(path.file_name(), file.file_name());
        assert!(matches!(
            store.export_metadata_file(&path),
            Err(Error::InvalidInput(_))
        ));
        assert!(matches!(
            store.export_protected_file(&path),
            Err(Error::InvalidInput(_))
        ));
        assert!(fs::read_dir(&output).unwrap().next().is_none());
    }
    store.export_metadata_file(&file).unwrap();
    preview_import_file(&file, ImportFormat::NativeJson).unwrap();
    #[cfg(unix)]
    {
        let literal = output.join("book.ptsr\\");
        store.export_metadata_file(&literal).unwrap();
        assert_eq!(fs::read(literal).unwrap(), fs::read(file).unwrap());
    }
}

#[test]
fn native_export_is_metadata_only_and_round_trips() {
    let tmp = fixture();
    let root = tmp.path();
    let store_path = root.join("store");
    let mut store = Store::open(&store_path).unwrap();
    store.add_folder("Empty/Child").unwrap();
    let row = store
        .save_profile(
            ProfileDraft {
                icon: None,
                resolution: Default::default(),
                rdp_options: Default::default(),
                gateway: None,
                id: None,
                name: "Display".into(),
                folder: "One/Two".into(),
                protocol: Protocol::Rdp,
                host: "host.invalid".into(),
                port: 3390,
                username: "some-user".into(),
                tags: Vec::new(),
            },
            PasswordChange::Clear,
        )
        .unwrap();
    store.pin_ssh_key("host.invalid", 22, KEY).unwrap();
    let file = root.join("native.json");
    store.export_metadata_file(&file).unwrap();
    let bytes = fs::read(&file).unwrap();
    let value: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        value,
        serde_json::to_value(store.export_metadata().unwrap()).unwrap()
    );
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(!text.contains(&row.id) && !text.contains(KEY));
    assert!(store.export_metadata_file(&file).is_err());
    assert_eq!(fs::read(&file).unwrap(), bytes);
    let preview = preview_import_file(&file, ImportFormat::NativeJson).unwrap();
    assert_eq!(store.apply_import_preview(&preview, &[0], true).unwrap(), 0);
}

#[cfg(windows)]
#[test]
fn protected_local_copy_has_distinct_binding_and_strict_framing() {
    use windows_dpapi::{Scope, decrypt_data, encrypt_data};
    let tmp = fixture();
    let root = tmp.path();
    let mut store = Store::open(&root.join("source")).unwrap();
    store.add_folder("Only in protected metadata").unwrap();
    store.pin_ssh_key("host.invalid", 22, KEY).unwrap();
    let path = root.join("copy.ptsr");
    let plain = root.join("normal.json");
    store.export_metadata_file(&plain).unwrap();
    store.export_protected_file(&path).unwrap();
    let bytes = fs::read(&path).unwrap();
    assert!(bytes.starts_with(b"PTSRLOC1"));
    assert_eq!(
        u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize,
        bytes.len() - 12
    );
    assert!(!bytes.windows(9).any(|s| s == b"protected"));
    let binding = b"PTSR.LocalMetadata.v1";
    let json =
        zeroize::Zeroizing::new(decrypt_data(&bytes[12..], Scope::User, Some(binding)).unwrap());
    assert!(*json == fs::read(&plain).unwrap());
    assert!(decrypt_data(&bytes[12..], Scope::User, Some(b"PTSR.EditorRecovery.v1")).is_err());
    assert!(preview_import_file(&path, ImportFormat::NativeJson).is_err());
    let mode = ImportFormat::LocalProtected;
    assert!(matches!(
        preview_import_file(&plain, mode),
        Err(Error::InvalidProtectedCopy)
    ));
    assert!(store.export_protected_file(&path).is_err());
    assert!(fs::read(&path).unwrap() == bytes);
    let bad = root.join("invalid.ptsr");
    let mut wrong = bytes[..8].to_vec();
    let blob = encrypt_data(&json, Scope::User, Some(b"PTSR.EditorRecovery.v1")).unwrap();
    wrong.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    wrong.extend_from_slice(&blob);
    let mut extra = bytes.clone();
    extra.push(0);
    for invalid in [
        wrong,
        extra,
        bytes[..11].to_vec(),
        bytes[..bytes.len() - 1].to_vec(),
    ] {
        fs::write(&bad, invalid).unwrap();
        assert!(matches!(
            preview_import_file(&bad, mode),
            Err(Error::InvalidProtectedCopy)
        ));
    }
    for i in [7, 8, bytes.len() - 1] {
        let mut corrupt = bytes.clone();
        corrupt[i] ^= 1;
        fs::write(&bad, corrupt).unwrap();
        assert!(matches!(
            preview_import_file(&bad, mode),
            Err(Error::InvalidProtectedCopy)
        ));
    }
    let file = fs::File::create(&bad).unwrap();
    file.set_len(16 * 1024 * 1024).unwrap();
    assert!(matches!(
        preview_import_file(&bad, mode),
        Err(Error::InvalidProtectedCopy)
    ));
    file.set_len(16 * 1024 * 1024 + 1).unwrap();
    assert!(matches!(preview_import_file(&bad, mode), Err(Error::Limit)));
    assert!(preview_import_file(root, mode).is_err());
    assert!(
        preview_import_file(&path, mode)
            .unwrap()
            .source_folders()
            .contains("Only in protected metadata")
    );
}

#[cfg(not(windows))]
#[test]
fn protected_local_copy_never_falls_back_to_plain_json() {
    #[cfg(target_os = "linux")]
    if !support::child(false) {
        return;
    }
    let tmp = fixture();
    let store = Store::open(&tmp.path().join("source")).unwrap();
    let path = tmp.path().join("book.ptsr");
    assert!(matches!(
        store.export_protected_file(&path),
        Err(Error::VaultUnavailable)
    ));
    assert!(!path.exists());
    store.export_metadata_file(&path).unwrap();
    let preview = preview_import_file(&path, ImportFormat::LocalProtected);
    #[cfg(target_os = "linux")]
    assert!(matches!(preview, Err(Error::InvalidProtectedCopy)));
    #[cfg(not(target_os = "linux"))]
    assert!(matches!(preview, Err(Error::VaultUnavailable)));
}

#[test]
fn selected_file_boundary_is_bounded_and_rejects_live_names_and_bad_json() {
    let tmp = fixture();
    let root = tmp.path();
    let path = write(root, "bounded.json", b"[]");
    let mut padding = vec![b' '; 16 * 1024 * 1024];
    let empty = br#"{"format":"ptsr-sessions-v1","folders":[],"sessions":[]}"#;
    padding[..empty.len()].copy_from_slice(empty);
    fs::write(&path, &padding).unwrap();
    assert!(
        preview_import_file(&path, ImportFormat::NativeJson)
            .unwrap()
            .rows()
            .is_empty()
    );
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .unwrap();
    assert!(matches!(
        preview_import_file(&path, ImportFormat::NativeJson),
        Err(Error::Limit)
    ));
    assert!(preview_import_file(root, ImportFormat::NativeJson).is_err());
    assert!(preview_import_file(Path::new("relative.json"), ImportFormat::NativeJson).is_err());
    let working = write(root, "profiles-v1.json", b"[]");
    assert!(matches!(
        preview_import_file(&working, ImportFormat::NativeJson),
        Err(Error::InvalidInput(_))
    ));
    for raw in [
        r#"{"format":"ptsr-sessions-v1","folders":[],"sessions":[] }{}"#,
        r#"{"version":1,"rows":[],"folders":[],"accounts":[]}"#,
        r#"[{"name":"Bad","protocol":"ssh","cfg":{"host":"host.invalid","port":0}}]"#,
        r#"[{"name":"Bad","protocol":"ssh","cfg":{"host":"host.invalid","port":22,"username":"x\nscript"}}]"#,
        r#"[{"name":"Bad","protocol":"telnet","cfg":{"host":"%ENV%","port":23}}]"#,
    ] {
        fs::write(&path, raw).unwrap();
        assert!(
            matches!(
                preview_import_file(&path, ImportFormat::NativeJson),
                Err(Error::InvalidInput(_))
            ),
            "accepted malformed fixture: {raw}"
        );
    }
}

#[test]
fn own_folder_tags_survive_selection_but_do_not_replace_local_metadata() {
    let tmp = fixture();
    let mut src = Store::open(&tmp.path().join("source")).unwrap();
    for (path, tag) in [("A", "red"), ("A/Sub", "a,b"), ("AA/Sub", "other")] {
        src.add_folder(path).unwrap();
        src.set_folder_tags(path, &[tag.into(), "два слова".into()])
            .unwrap();
    }
    let file = tmp.path().join("export.json");
    src.export_metadata_file(&file).unwrap();
    let preview = preview_import_file(&file, ImportFormat::NativeJson).unwrap();
    fs::remove_file(file).unwrap();
    let root = tmp.path().join("receiver");
    let mut dest = Store::open(&root).unwrap();
    dest.add_folder("AA/Sub").unwrap();
    dest.set_folder_tags("AA/Sub", &["local".into()]).unwrap();
    dest.apply_selected_import(&preview, &[], &[2, 1, 1])
        .unwrap();
    let expected = json!({"A/Sub": ["a,b", "два слова"], "AA/Sub": ["local"]});
    assert_eq!(json!(dest.snapshot().folder_tags), expected);
    // A now exists through its child. A later selection cannot label it.
    dest.apply_selected_import(&preview, &[], &[0, 1, 2])
        .unwrap();
    drop(dest);
    let reopened = Store::open(&root).unwrap();
    assert_eq!(json!(reopened.snapshot().folder_tags), expected);
    let mut fresh = Store::open(&tmp.path().join("fresh")).unwrap();
    fresh
        .import_metadata(src.export_metadata().unwrap())
        .unwrap();
    assert_eq!(fresh.snapshot().folder_tags, src.snapshot().folder_tags);
}

#[test]
fn own_folder_tags_require_valid_declared_keys_even_if_not_selected() {
    let tmp = fixture();
    let file = tmp.path().join("bad.json");
    let mut dest = Store::open(&tmp.path().join("receiver")).unwrap();
    dest.add_folder("A").unwrap();
    let disk = tmp.path().join("receiver/profiles-v1.json");
    let before = fs::read(&disk).unwrap();
    let snapshot = dest.snapshot();
    for (key, tags) in [
        ("A", json!(["not declared"])),
        ("A//Sub", json!(["alias"])),
        ("A/Sub", json!([])),
        ("A/Sub", json!(["#tag"])),
        ("A/Sub", json!(["tag", "tag"])),
        ("A/Sub", json!(["bad\nline"])),
        ("A/Sub", json!(["я".repeat(25)])),
        (
            "A/Sub",
            json!((0..17).map(|i| i.to_string()).collect::<Vec<_>>()),
        ),
    ] {
        let data = json!({"format":"ptsr-sessions-v1", "sessions":[], "folders":["A/Sub","B"],
            "folder_tags": {"B":["ok"], (key):tags}});
        fs::write(&file, serde_json::to_vec(&data).unwrap()).unwrap();
        assert!(preview_import_file(&file, ImportFormat::NativeJson).is_err());
        if let Ok(doc) = serde_json::from_value(data) {
            assert!(dest.import_metadata(doc).is_err());
        }
        assert!(dest.snapshot() == snapshot);
        assert_eq!(fs::read(&disk).unwrap(), before);
    }
    let duplicate = br#"{"format":"ptsr-sessions-v1","sessions":[],"folders":["B"],"folder_tags":{"B":["one"],"B":["two"]}}"#;
    fs::write(&file, duplicate).unwrap();
    assert!(preview_import_file(&file, ImportFormat::NativeJson).is_err());
}

#[test]
fn portable_profiles_require_the_passphrase_and_explicit_restore() {
    use ptsr_profiles::adapter::{export_portable, preview_portable};
    let tmp = fixture();
    let path = tmp.path().join("portable.ptsr");
    let to = tmp.path().join("destination");
    let mut origin = Store::open(&tmp.path().join("source")).unwrap();
    origin.add_folder("Empty").unwrap();
    origin.pin_ssh_key("host.invalid", 22, KEY).unwrap();
    let saved = origin
        .save_profile(
            ProfileDraft {
                icon: None,
                resolution: Default::default(),
                rdp_options: Default::default(),
                gateway: None,
                id: None,
                name: "Display".into(),
                folder: "".into(),
                protocol: Protocol::Ssh,
                host: "host.invalid".into(),
                port: 22,
                username: "some-user".into(),
                tags: vec!["qa".into()],
            },
            PasswordChange::Clear,
        )
        .unwrap();
    let data = origin.export_metadata().unwrap();
    drop(origin);
    let pass = "Только для проверки / example";
    assert!(export_portable(&path, &data, "").is_err());
    assert!(!path.exists());
    export_portable(&path, &data, pass).unwrap();
    let bytes = fs::read(&path).unwrap();
    assert!(!bytes.windows(12).any(|w| w == b"host.invalid"));
    assert!(export_portable(&path, &data, pass).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let mut target = Store::open(&to).unwrap();
    target.add_folder("Local").unwrap();
    let original = fs::read(to.join("profiles-v1.json")).unwrap();
    let truncated = write(tmp.path(), "short.ptsr", &bytes[..bytes.len() - 1]);
    for (file, password) in [(&path, "Different passphrase"), (&truncated, pass)] {
        assert!(matches!(
            preview_portable(file, password),
            Err(Error::InvalidProtectedCopy)
        ));
    }
    let preview = preview_portable(&path, pass).unwrap();
    assert_eq!(preview.rows().len(), 1);
    assert_eq!(preview.rows()[0].tags, ["qa"]);
    assert_eq!(fs::read(to.join("profiles-v1.json")).unwrap(), original);
    fs::remove_file(path).unwrap();
    assert_eq!(
        target.apply_selected_import(&preview, &[0], &[0]).unwrap(),
        (1, 1)
    );
    drop(target);
    let reopened = Store::open(&to).unwrap();
    let book = reopened.snapshot();
    assert_eq!(book.profiles.len(), 1);
    assert_ne!(book.profiles[0].id, saved.id);
    let restored = serde_json::to_value(reopened.export_metadata().unwrap()).unwrap();
    assert_eq!(
        restored["sessions"],
        serde_json::to_value(data).unwrap()["sessions"]
    );
    assert_eq!(restored["folders"], json!(["Empty", "Local"]));
    assert!(!to.join("ssh-pins-v1.json").exists());
}

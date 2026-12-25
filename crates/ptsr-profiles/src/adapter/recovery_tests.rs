use super::*;
use std::cell::Cell;

type Encode = fn(Zeroizing<Vec<u8>>) -> Result<Vec<u8>>;
type Open = fn(&[u8]) -> Result<Zeroizing<Vec<u8>>>;
thread_local! {
    pub(super) static ENCODE: Cell<Option<Encode>> = const { Cell::new(None) };
    pub(super) static OPEN: Cell<Option<Open>> = const { Cell::new(None) };
    static BOOK: std::cell::RefCell<Zeroizing<Vec<u8>>> = Default::default();
}

#[test]
fn vault34_incomplete_copy_is_not_published() {
    let tmp = tempfile::tempdir().unwrap();
    let profile = tmp.path().join("origin");
    let out = tmp.path().join("receiver");
    fs::create_dir(&out).unwrap();
    let destination = out.join("backup.ptsr");
    let mut store = Store::open(&profile).unwrap();
    store.add_folder("SyntheticMarker").unwrap();
    let db = profile.join("profiles-v1.json");
    let before = fs::read(&db).unwrap();
    ENCODE.set(Some(|_| Ok(b"PTSR".to_vec())));
    let result = store.export_protected_file(&destination);
    ENCODE.set(None);
    assert!(!destination.exists());
    assert!(matches!(result, Err(Error::InvalidProtectedCopy)));
    assert_eq!(fs::read_dir(out).unwrap().count(), 0);
    drop(store);
    let reopened = Store::open(&profile).unwrap();
    let data = reopened.export_metadata().unwrap();
    assert!(data.folders.contains("SyntheticMarker"));
    assert_eq!(fs::read(db).unwrap(), before);
}

#[test]
fn vault34_restore_after_outage_and_target_loss() {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin");
    let receiver = tmp.path().join("receiver");
    let db = receiver.join("profiles-v1.json");
    let saved = receiver.join("saved");
    let copy = tmp.path().join("book.ptsr");
    let mut source = Store::open(&origin).unwrap();
    source.add_folder("SyntheticMarker").unwrap();
    let original = fs::read(origin.join("profiles-v1.json")).unwrap();
    let mut target = Store::open(&receiver).unwrap();
    target.add_folder("Neighbor").unwrap();
    let before = fs::read(&db).unwrap();

    // Only the opaque ticket crosses the file boundary.
    ENCODE.set(Some(|json| {
        BOOK.replace(json);
        Ok(b"ticket".to_vec())
    }));
    OPEN.set(Some(|_| Err(Error::VaultUnavailable)));
    assert!(matches!(
        source.export_protected_file(&copy),
        Err(Error::VaultUnavailable)
    ));
    assert!(!copy.exists());
    OPEN.set(Some(|_| Ok(Zeroizing::new(Vec::new()))));
    assert!(matches!(
        source.export_protected_file(&copy),
        Err(Error::InvalidProtectedCopy)
    ));
    assert!(!copy.exists());

    let available: Open = |bytes| {
        assert_eq!(bytes, b"ticket");
        Ok(BOOK.with_borrow(Clone::clone))
    };
    OPEN.set(Some(available));
    source.export_protected_file(&copy).unwrap();
    let neighbor = tmp.path().join("neighbor.ptsr");
    fs::write(&neighbor, b"other").unwrap();
    assert!(matches!(
        source.export_protected_file(&neighbor),
        Err(Error::Io(_))
    ));
    assert_eq!(fs::read(&neighbor).unwrap(), b"other");
    assert_eq!(fs::read(&db).unwrap(), before);
    drop(source);
    let preview = || preview_import_file(&copy, ImportFormat::LocalProtected);
    OPEN.set(Some(|_| Err(Error::VaultUnavailable)));
    assert!(matches!(preview(), Err(Error::VaultUnavailable)));
    OPEN.set(Some(available));
    let book = preview().unwrap();
    fs::rename(&db, &saved).unwrap();
    assert!(matches!(
        target.apply_selected_import(&book, &[], &[0]),
        Err(Error::ChangedOnDisk)
    ));
    assert!(!db.exists());
    fs::write(&db, &original).unwrap();
    assert!(matches!(
        target.apply_selected_import(&book, &[], &[0]),
        Err(Error::ChangedOnDisk)
    ));
    assert_eq!(fs::read(&db).unwrap(), original);
    assert_eq!(fs::read(&saved).unwrap(), before);
    drop(target);
    fs::remove_file(&db).unwrap();
    fs::rename(saved, &db).unwrap();
    let mut target = Store::open(&receiver).unwrap();
    let result = target.apply_selected_import(&book, &[], &[0]).unwrap();
    assert_eq!(result, (0, 1));
    let restored = fs::read(&db).unwrap();
    drop(target);
    let mut reopened = Store::open(&receiver).unwrap();
    let folders = reopened.export_metadata().unwrap().folders;
    assert!(folders.contains("Neighbor") && folders.contains("SyntheticMarker"));
    let repeat = reopened.apply_selected_import(&book, &[], &[0]).unwrap();
    assert_eq!(repeat, (0, 0));
    assert_eq!(fs::read(db).unwrap(), restored);
    assert_eq!(fs::read(copy).unwrap(), b"ticket");
    assert_eq!(fs::read(neighbor).unwrap(), b"other");
    assert_eq!(fs::read(origin.join("profiles-v1.json")).unwrap(), original);
    OPEN.set(None);
    ENCODE.set(None);
}

#[test]
fn vault34_portable_rejection_is_opaque() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("SyntheticMarker.ptsr");
    let store = Store::open(&tmp.path().join("origin")).unwrap();
    let data = store.export_metadata().unwrap();
    assert!(export_portable(&path, &data, "").is_err());
    assert!(!path.exists());
    let plain = crate::storage::encode_bounded(&data).unwrap();
    fs::write(&path, &plain).unwrap();
    assert!(preview_import_file(&path, ImportFormat::NativeJson).is_ok());
    let Err(err) = preview_portable(&path, "SyntheticMarker") else {
        panic!("unexpected plaintext fallback");
    };
    assert!(matches!(err, Error::InvalidProtectedCopy));
    assert!(!err.to_string().contains("SyntheticMarker"));
    assert_eq!(fs::read(path).unwrap(), plain);
}

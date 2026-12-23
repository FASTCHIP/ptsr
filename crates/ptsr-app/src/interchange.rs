//! File previews are frozen in-process, single-use, and never confer network trust.
use crate::routing::{Bus, SharedStore, guard};
use anyhow::{Result, bail};
use ptsr_model::{
    Event,
    interchange::{Operation, PreviewIssue, ResultEvent as Outcome, Row, Source},
};
use ptsr_profiles::adapter::{self, ImportFormat, ImportPreview};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::{runtime::Runtime, sync::Semaphore};
#[derive(Default)]
struct Cache {
    highest: u64,
    current: Option<u64>,
    preview: Option<ImportPreview>,
}
pub(super) struct Importer {
    cache: Arc<Mutex<Cache>>,
    capacity: Arc<Semaphore>,
}
impl Default for Importer {
    fn default() -> Self {
        Self {
            cache: Arc::new(Mutex::new(Cache::default())),
            capacity: Arc::new(Semaphore::new(2)),
        }
    }
}
fn local(path: &Path) -> bool {
    if !path.is_absolute() || path.file_name().is_none() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)|Prefix::VerbatimDisk(_)))
    }
    #[cfg(not(windows))]
    {
        true
    }
}
fn error(bus: &Bus, request: u64, message: impl ToString) -> Result<()> {
    bus.send(Event::Interchange(Outcome::Rejected {
        request,
        message: message.to_string(),
        preview_issue: None,
    }))
}
fn preview_error(request: u64, format: Option<Source>, err: ptsr_profiles::Error) -> Outcome {
    use ptsr_profiles::Error;
    let preview_issue = match &err {
        Error::Io(_) => Some(PreviewIssue::FileAccess),
        Error::VaultUnavailable => Some(PreviewIssue::StorageUnavailable),
        Error::InvalidProtectedCopy if format.is_none() => Some(PreviewIssue::PortableCopy),
        Error::InvalidProtectedCopy if format == Some(Source::LocalProtected) => {
            Some(PreviewIssue::ProtectedCopy)
        }
        _ => None,
    };
    Outcome::Rejected {
        request,
        preview_issue,
        message: err.to_string(),
    }
}
#[test]
fn protected_preview_errors_do_not_echo_file_details() {
    use ptsr_profiles::Error;
    let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "synthetic.ptsr");
    for (error, expected) in [
        (Error::Io(denied), Some(PreviewIssue::FileAccess)),
        (
            Error::VaultUnavailable,
            Some(PreviewIssue::StorageUnavailable),
        ),
        (
            Error::InvalidProtectedCopy,
            Some(PreviewIssue::ProtectedCopy),
        ),
        (Error::InvalidInput("regular import file"), None),
        (Error::Limit, None),
    ] {
        let Outcome::Rejected {
            request,
            preview_issue,
            message,
        } = preview_error(42, Some(Source::LocalProtected), error)
        else {
            panic!()
        };
        assert_eq!(request, 42);
        assert_eq!(preview_issue, expected);
        assert!(!message.contains("synthetic.ptsr"));
    }
}

#[test]
fn busy_preview_rejects_before_access_and_allows_explicit_retry() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(
        ptsr_profiles::Store::open(&dir.path().join("isolated")).unwrap(),
    ));
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let (tx, rx) = std::sync::mpsc::sync_channel(4);
    let bus = Bus(tx);
    let imp = Importer::default();
    let both = imp.capacity.try_acquire_many(2).unwrap();
    let path = dir.path().join("absent.ptsr");
    let preview = |request| {
        imp.handle(
            &rt,
            &bus,
            &store,
            Operation::Preview {
                request,
                path: path.clone(),
                format: Source::LocalProtected,
            },
        )
        .unwrap();
        let Event::Interchange(Outcome::Rejected {
            request: id,
            preview_issue,
            ..
        }) = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap()
        else {
            panic!()
        };
        assert_eq!(id, request);
        preview_issue
    };
    assert_eq!(preview(1), Some(PreviewIssue::Busy));
    drop(both);
    assert_eq!(preview(2), Some(PreviewIssue::FileAccess));
    assert!(!path.exists() && imp.cache.lock().unwrap().preview.is_none());
}

enum PreviewInput {
    File(Source),
    Portable(ptsr_model::SecretText),
}
impl PreviewInput {
    fn read(self, path: &Path) -> ptsr_profiles::Result<ImportPreview> {
        let mode = match self {
            Self::Portable(passphrase) => {
                return adapter::preview_portable(path, passphrase.expose());
            }
            Self::File(Source::LocalProtected) => ImportFormat::LocalProtected,
            Self::File(Source::NativeJson) => ImportFormat::NativeJson,
            Self::File(Source::MobaBookmarks) => ImportFormat::MobaBookmarks,
            Self::File(Source::PuttyReg) => ImportFormat::PuttyReg,
        };
        adapter::preview_import_file(path, mode)
    }
}

impl Importer {
    fn begin(&self, request: u64) -> Result<()> {
        let mut c = guard(&self.cache)?;
        if request <= c.highest {
            bail!("Устаревший запрос / Stale request");
        }
        c.highest = request;
        c.current = Some(request);
        c.preview = None;
        Ok(())
    }
    fn preview(
        &self,
        rt: &Runtime,
        bus: &Bus,
        request: u64,
        path: std::path::PathBuf,
        input: PreviewInput,
    ) -> Result<()> {
        if let Err(e) = self.begin(request) {
            return error(bus, request, e);
        }
        if !local(&path) {
            return error(
                bus,
                request,
                "Требуется локальный файл / Select a local file",
            );
        }
        let Ok(permit) = self.capacity.clone().try_acquire_owned() else {
            return bus.send(Event::Interchange(Outcome::Rejected {
                request,
                message: "Предпросмотр уже выполняется / Preview is busy".into(),
                preview_issue: Some(PreviewIssue::Busy),
            }));
        };
        let cache = self.cache.clone();
        let events = bus.clone();
        rt.spawn_blocking(move || {
            let _bound = permit;
            let format = match &input {
                PreviewInput::File(source) => Some(*source),
                PreviewInput::Portable(_) => None,
            };
            let result = input.read(&path);
            let outcome = {
                let Ok(mut c) = cache.lock() else {
                    return;
                };
                if c.current != Some(request) {
                    return;
                }
                match result {
                    Err(e) => {
                        c.current = None;
                        preview_error(request, format, e)
                    }
                    Ok(p) => {
                        let rows = p
                            .rows()
                            .iter()
                            .map(|r| Row {
                                name: r.name.clone(),
                                folder: r.folder.clone(),
                                protocol: r.protocol,
                                host: r.host.clone(),
                                port: r.port,
                                username: r.username.clone(),
                                tags: r.tags.clone(),
                            })
                            .collect();
                        let outcome = Outcome::Preview {
                            request,
                            rows,
                            folders: p.source_folders().iter().cloned().collect(),
                            folder_tags: p.folder_tags().clone(),
                            skipped: p.skipped(),
                        };
                        c.preview = Some(p);
                        outcome
                    }
                }
            };
            let _ = events.send(Event::Interchange(outcome));
        });
        Ok(())
    }
    pub fn handle(
        &self,
        rt: &Runtime,
        bus: &Bus,
        store: &SharedStore,
        op: Operation,
    ) -> Result<()> {
        match op {
            Operation::Cancel { request } => {
                let mut c = guard(&self.cache)?;
                if c.current == Some(request) {
                    c.current = None;
                    c.preview = None;
                }
                Ok(())
            }
            Operation::Preview {
                request,
                path,
                format,
            } => self.preview(rt, bus, request, path, PreviewInput::File(format)),
            Operation::PreviewPortable {
                request,
                path,
                passphrase,
            } => self.preview(rt, bus, request, path, PreviewInput::Portable(passphrase)),
            Operation::ExportPortable {
                request,
                path,
                passphrase,
            } => {
                if let Err(e) = self.begin(request) {
                    return error(bus, request, e);
                }
                // Exports invalidate pending previews, but never publish a selection.
                guard(&self.cache)?.current = None;
                if !local(&path) {
                    return error(
                        bus,
                        request,
                        "Требуется новый локальный файл / Select a new local file",
                    );
                }
                let Ok(permit) = self.capacity.clone().try_acquire_owned() else {
                    return error(
                        bus,
                        request,
                        "Служба занята. Повторите действие. / Backend busy. Try again.",
                    );
                };
                // Freeze the approved metadata here. No file I/O or password processing under the store lock.
                let snapshot = guard(store)?.export_metadata();
                let data = match snapshot {
                    Ok(data) => data,
                    Err(e) => return error(bus, request, e),
                };
                let events = bus.clone();
                rt.spawn_blocking(move || {
                    let result = adapter::export_portable(&path, &data, passphrase.expose());
                    drop(passphrase);
                    drop(permit);
                    let _ = match result {
                        Ok(()) => events.send(Event::Interchange(Outcome::Exported { request })),
                        Err(e) => error(&events, request, e),
                    };
                });
                Ok(())
            }
            Operation::Apply {
                request,
                selected,
                selected_folders,
            } => {
                let preview = {
                    let mut c = guard(&self.cache)?;
                    if c.current == Some(request) && c.preview.is_some() {
                        c.current = None;
                        c.preview.take()
                    } else {
                        None
                    }
                };
                let Some(p) = preview else {
                    return error(
                        bus,
                        request,
                        "Предпросмотр закрыт или ещё не готов / No matching ready preview",
                    );
                };
                let ((added, folders_added), snap) = {
                    let mut s = guard(store)?;
                    match s.apply_selected_import(&p, &selected, &selected_folders) {
                        Ok(counts) => (counts, s.snapshot()),
                        Err(e) => return error(bus, request, e),
                    }
                };
                bus.send(Event::Snapshot(snap))?;
                bus.send(Event::Interchange(Outcome::Applied {
                    request,
                    added,
                    folders_added,
                }))
            }
            Operation::Export {
                request,
                path,
                format,
            } => {
                use ptsr_model::interchange::ExportFormat;
                if let Err(e) = self.begin(request) {
                    return error(bus, request, e);
                }
                if !local(&path) {
                    return error(
                        bus,
                        request,
                        "Требуется новый локальный файл / Select a new local file",
                    );
                }
                let res = {
                    let book = guard(store)?;
                    match format {
                        ExportFormat::NativeJson => book.export_metadata_file(&path),
                        ExportFormat::LocalProtected => book.export_protected_file(&path),
                    }
                };
                {
                    let mut c = guard(&self.cache)?;
                    c.current = None;
                }
                match res {
                    Ok(()) => bus.send(Event::Interchange(Outcome::Exported { request })),
                    Err(e) => error(bus, request, e),
                }
            }
        }
    }
}

#[test]
fn portable_transfer_requires_consent_and_rejects_stale_previews() {
    use crate::start;
    use ptsr_model::{Command, SecretText, interchange::ResultEvent};
    use ptsr_profiles::Store;
    use std::{fs, time::Duration};
    let tmp = tempfile::tempdir().unwrap();
    let from = tmp.path().join("from");
    let to = tmp.path().join("to");
    let file = tmp.path().join("portable.ptsr");
    let mut origin = Store::open(&from).unwrap();
    origin.add_folder("First").unwrap();
    origin.add_folder("Second").unwrap();
    drop(origin);
    let pass = || SecretText::new("Synthetic transfer sample".into());
    let (tx, rx, backend) = start(&from).unwrap();
    let export = |request| Operation::ExportPortable {
        request,
        path: file.clone(),
        passphrase: pass(),
    };
    tx.send(Command::Interchange(export(1))).unwrap();
    loop {
        if let Event::Interchange(reply) = rx.recv_timeout(Duration::from_secs(90)).unwrap() {
            assert!(matches!(reply, ResultEvent::Exported { request: 1 }));
            break;
        }
    }
    let original = fs::read(&file).unwrap();
    tx.send(Command::Interchange(export(2))).unwrap();
    assert!(matches!(
        rx.recv_timeout(Duration::from_secs(90)).unwrap(),
        Event::Interchange(ResultEvent::Rejected { request: 2, .. })
    ));
    assert_eq!(fs::read(&file).unwrap(), original);
    drop((tx, rx));
    backend.join().unwrap();
    let (tx, rx, backend) = start(&to).unwrap();
    let send = |op| tx.send(Command::Interchange(op)).unwrap();
    let receive = || rx.recv_timeout(Duration::from_secs(90)).unwrap();
    let preview = |request, passphrase| Operation::PreviewPortable {
        request,
        path: file.clone(),
        passphrase,
    };
    let apply = |request| Operation::Apply {
        request,
        selected: vec![],
        selected_folders: vec![1],
    };
    send(preview(
        1,
        SecretText::new("Incorrect example phrase".into()),
    ));
    loop {
        if let Event::Interchange(reply) = receive() {
            assert!(
                matches!(reply,ResultEvent::Rejected{request:1,preview_issue:Some(PreviewIssue::PortableCopy),message} if !message.contains("Incorrect") && !message.contains("portable.ptsr"))
            );
            break;
        }
    }
    send(apply(1));
    assert!(matches!(
        receive(),
        Event::Interchange(ResultEvent::Rejected { request: 1, .. })
    ));
    for id in [2, 3] {
        send(preview(id, pass()));
        assert!(
            matches!(receive(),Event::Interchange(ResultEvent::Preview{request,folders,rows,..}) if request==id && folders==["First","Second"] && rows.is_empty())
        );
        if id == 2 {
            send(Operation::Cancel { request: id });
            send(apply(id));
            assert!(matches!(
                receive(),
                Event::Interchange(ResultEvent::Rejected { request: 2, .. })
            ));
        }
    }
    fs::remove_file(&file).unwrap();
    send(Operation::Cancel { request: 2 });
    send(apply(3));
    assert!(matches!(receive(),Event::Snapshot(s) if s.folders==["Second"]));
    assert!(matches!(
        receive(),
        Event::Interchange(ResultEvent::Applied {
            request: 3,
            added: 0,
            folders_added: 1
        })
    ));
    send(apply(3));
    assert!(matches!(
        receive(),
        Event::Interchange(ResultEvent::Rejected { request: 3, .. })
    ));
    drop((tx, rx));
    backend.join().unwrap();
    assert_eq!(Store::open(&to).unwrap().snapshot().folders, ["Second"]);
}

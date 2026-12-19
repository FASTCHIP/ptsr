//! File contents are requested lazily by the Windows drop target. A drag
//! never moves the remote original or publishes a local staging path.
use crate::{
    app::CommandSink,
    state::{TransferRow, local_child, plain_folder},
};
use eframe::egui::{self, Ui};
use ptsr_model::{Command, Language, PaneId, TransferKind, TransferState};
use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak, mpsc},
    time::Duration,
};
use tempfile::TempDir;
use virtual_file_transfer::{
    FactorySource, SourceReader, TransferEffect, TransferHandle, TransferStatus, VirtualFile,
};

// An export can outlive its tab. Keep the directory registered until the
// last owner (including the drop worker) finishes removing it. Field order
// matters: TempDir drops before Registration, outside the registry lock.
struct Stage {
    _dir: TempDir,
    _registration: Registration,
}

struct Registration(PathBuf);
static STAGES: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn stages() -> std::sync::MutexGuard<'static, Vec<PathBuf>> {
    STAGES.lock().unwrap_or_else(|poison| poison.into_inner())
}

impl Drop for Registration {
    fn drop(&mut self) {
        stages().retain(|dir| dir != &self.0);
    }
}

pub(crate) fn is_staged(path: &Path) -> bool {
    path.parent().is_some_and(|parent| {
        stages()
            .iter()
            .any(|dir| dir == parent || dir.as_os_str().eq_ignore_ascii_case(parent.as_os_str()))
    })
}

pub(crate) struct Export {
    folder: Arc<Stage>,
    pub local: PathBuf,
    pub source: String,
    phase: Phase,
}
enum Phase {
    Submitted,
    Downloading(u64),
    Ready(Arc<Contents>),
    Native(TransferHandle),
    Failed,
}
struct Fetch {
    sender: Weak<CommandSink>,
    pane: PaneId,
    dir: String,
    name: String,
}
struct Contents {
    pin: OnceLock<io::Result<File>>,
    path: PathBuf,
    fetch: Option<Fetch>,
    _stage: Arc<Stage>,
}
fn pin(path: &Path) -> io::Result<File> {
    if !plain_folder(path.parent().ok_or(io::ErrorKind::InvalidInput)?)? {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // Open the reparse point itself; deny replacement and writes while the
    // recipient reads. Do not follow a link substituted for the download.
    let file = OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x0020_0000)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.file_attributes() & 0x400 != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}
impl Contents {
    fn obtain(&self) -> io::Result<File> {
        if let Some(fetch) = &self.fetch {
            let (complete, rx) = mpsc::sync_channel(1);
            let sender = fetch.sender.upgrade().ok_or(io::ErrorKind::NotConnected)?;
            sender
                .send(Command::ExportFile {
                    pane: fetch.pane,
                    dir: fetch.dir.clone(),
                    name: fetch.name.clone(),
                    local: self.path.clone(),
                    complete,
                })
                .map_err(|_| io::ErrorKind::ConnectionAborted)?;
            drop(sender);
            // The lane replies directly, never through an egui frame. A refusal,
            // cancellation or failed transfer drops the sender and wakes us.
            let n = rx
                .recv_timeout(Duration::from_secs(300))
                .map_err(|e| match e {
                    mpsc::RecvTimeoutError::Disconnected => io::ErrorKind::ConnectionAborted,
                    mpsc::RecvTimeoutError::Timeout => io::ErrorKind::TimedOut,
                })?;
            let f = pin(&self.path)?;
            if f.metadata()?.len() != n {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(f)
        } else {
            pin(&self.path)
        }
    }
    fn ensure(&self) -> io::Result<&File> {
        self.pin
            .get_or_init(|| self.obtain())
            .as_ref()
            .map_err(|e| e.kind().into())
    }
    fn lease(self: &Arc<Self>) -> Arc<Lease> {
        let lease = Arc::new(Lease(Mutex::new(Some(self.clone()))));
        OFFERS.with_borrow_mut(|offers| {
            offers.retain(|entry| entry.strong_count() != 0);
            offers.push(Arc::downgrade(&lease));
        });
        lease
    }
    fn offer(self: &Arc<Self>, size: Option<u64>) -> io::Result<VirtualFile> {
        let name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(io::ErrorKind::InvalidInput)?;
        let data = self.lease();
        let file = VirtualFile::new(name, Box::new(FactorySource::new(move || data.reader())))
            .map_err(|_| io::ErrorKind::InvalidInput)?;
        Ok(if let Some(n) = size {
            file.with_size(n)
        } else {
            file
        })
    }
}
// Shell objects may keep the factory and IStream alive after our UI exits.
// Track only this UI thread's offers, never scan or delete by path prefix.
thread_local! {
    static OFFERS: std::cell::RefCell<Vec<Weak<Lease>>> = const { std::cell::RefCell::new(Vec::new()) };
}
struct Lease(Mutex<Option<Arc<Contents>>>);
impl Lease {
    fn current(&self) -> io::Result<Arc<Contents>> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or_else(|| io::ErrorKind::BrokenPipe.into())
    }
    fn reader(self: &Arc<Self>) -> io::Result<SourceReader> {
        // Never hold the lease lock while waiting for the SSH worker.
        self.current()?.ensure()?;
        Ok(SourceReader::seekable(Reader {
            lease: self.clone(),
            offset: 0,
        }))
    }
}

pub(crate) fn shutdown_exports() {
    let offers = OFFERS.take();
    for lease in offers.into_iter().filter_map(|entry| entry.upgrade()) {
        let held = lease.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(held);
    }
}

struct Reader {
    lease: Arc<Lease>,
    offset: u64,
}
impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        use std::os::windows::fs::FileExt;
        // Each stream supplies its own absolute offset on the pinned handle.
        let n = self
            .lease
            .current()?
            .ensure()?
            .seek_read(buf, self.offset)?;
        self.offset += n as u64;
        Ok(n)
    }
}
impl Seek for Reader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let data = self.lease.current()?;
        self.offset = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(delta) => self.offset.checked_add_signed(delta),
            SeekFrom::End(delta) => data.ensure()?.metadata()?.len().checked_add_signed(delta),
        }
        .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.offset)
    }
}
fn release_id() -> egui::Id {
    egui::Id::new("ptsr-native-file-release")
}
pub(crate) fn release_after_drag(ctx: &egui::Context, input: &mut egui::RawInput) {
    if let Some(pos) = ctx.data_mut(|d| d.remove_temp::<egui::Pos2>(release_id())) {
        // OLE consumes the mouse-up. End the egui gesture before processing
        // another real click; never inject OS input.
        input.events.insert(
            0,
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: input.modifiers,
            },
        );
    }
}
fn native(ui: &Ui, data: Arc<Contents>, size: Option<u64>) -> Phase {
    let ctx = ui.ctx();
    egui::DragAndDrop::clear_payload(ctx);
    ctx.stop_dragging();
    let Some(pos) = ui.input(|i| i.pointer.interact_pos()) else {
        return Phase::Failed;
    };
    let Ok(file) = data.offer(size) else {
        return Phase::Failed;
    };
    // Unit tests never enter the OS modal drag loop.
    if cfg!(test) {
        return Phase::Failed;
    }
    let result = virtual_file_transfer::begin_drag(vec![file])
        .map(Phase::Native)
        .unwrap_or(Phase::Failed);

    ctx.data_mut(|d| d.insert_temp(release_id(), pos));
    ctx.request_repaint();
    result
}
impl Export {
    pub fn new(dir: &str, name: &str) -> Option<Self> {
        let folder = tempfile::Builder::new()
            .prefix("ptsr-export-")
            .tempdir()
            .ok()?;
        let local = local_child(folder.path(), name)?;
        if !local.is_absolute() || local.to_str().is_none() {
            return None;
        }
        let registration = Registration(folder.path().to_owned());
        stages().push(registration.0.clone());
        Some(Self {
            folder: Arc::new(Stage {
                _dir: folder,
                _registration: registration,
            }),
            local,
            source: format!("{}/{name}", dir.trim_end_matches('/')),
            phase: Phase::Submitted,
        })
    }
    pub fn awaiting(&self, local: &Path) -> bool {
        matches!(self.phase, Phase::Submitted) && self.local == local
    }
    pub fn bind(&mut self, id: u64, local: &Path, rows: &[TransferRow]) {
        if self.awaiting(local)
            && rows.iter().any(|r| {
                r.id == id
                    && r.kind == TransferKind::Download
                    && r.state == TransferState::Queued
                    && self.local.file_name() == Some(r.name.as_ref())
            })
        {
            self.phase = Phase::Downloading(id);
        }
    }
    pub(crate) fn replaceable(&self) -> bool {
        matches!(
            self.phase,
            Phase::Native(_) | Phase::Failed | Phase::Ready(_)
        )
    }
    fn contents(&self, fetch: Option<Fetch>) -> Arc<Contents> {
        Arc::new(Contents {
            pin: OnceLock::new(),
            path: self.local.clone(),
            fetch,
            _stage: self.folder.clone(),
        })
    }
    pub(crate) fn direct(
        &mut self,
        ui: &Ui,
        sender: Weak<CommandSink>,
        pane: PaneId,
        dir: String,
        name: String,
        size: Option<u64>,
    ) {
        let data = self.contents(Some(Fetch {
            sender,
            pane,
            dir,
            name,
        }));
        self.phase = native(ui, data, size);
    }
    pub fn show(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        rows: &[TransferRow],
        cancel: &mut Option<u64>,
    ) -> bool {
        let t = |a, b| lang.text(a, b);
        if let Phase::Downloading(id) = self.phase {
            match rows.iter().find(|r| r.id == id).map(|r| r.state) {
                Some(TransferState::Done) => {
                    let data = self.contents(None);
                    self.phase = if data.ensure().is_ok() {
                        Phase::Ready(data)
                    } else {
                        Phase::Failed
                    };
                }
                Some(s) if s.active() => (),
                _ => return false,
            }
        }
        ui.add(egui::Label::new(&self.source).truncate())
            .on_hover_text(&self.source);
        match &self.phase {
            Phase::Submitted => {
                ui.small(t("Запрошена временная копия", "Temporary copy requested"));
                return true;
            }
            Phase::Downloading(id) => {
                if ui
                    .small_button(t("Отменить подготовку", "Cancel preparation"))
                    .clicked()
                {
                    *cancel = Some(*id);
                }
                return true;
            }
            Phase::Ready(data) => {
                let handle = ui
                    .push_id(&self.local, |ui| {
                        ui.add(
                            egui::Button::new(t("Перетащите в Проводник", "Drag to Explorer"))
                                .sense(egui::Sense::click_and_drag()),
                        )
                    })
                    .inner;
                if handle.drag_started_by(egui::PointerButton::Primary)
                    && ui.is_enabled()
                    && ui.input(|i| i.pointer.primary_down() && !i.key_pressed(egui::Key::Escape))
                {
                    let size = data.ensure().and_then(File::metadata).ok().map(|m| m.len());
                    self.phase = native(ui, data.clone(), size);
                }
            }
            Phase::Native(handle) => {
                let text = match handle.status() {
                    TransferStatus::Cancelled => return false,
                    TransferStatus::AsyncFinished {
                        succeeded: true,
                        effect: TransferEffect::Copy,
                        ..
                    } => t("Копия передана", "Copy completed"),
                    TransferStatus::Dropped => t(
                        "Получатель принял файл. Завершение не подтверждено.",
                        "Drop accepted; completion unconfirmed.",
                    ),
                    TransferStatus::Pending => {
                        ui.ctx().request_repaint_after(Duration::from_millis(150));
                        t("Передача в Проводник…", "Sending to Explorer…")
                    }
                    _ => t("Передача не завершена", "Transfer incomplete"),
                };
                ui.small(text);
            }
            Phase::Failed => {
                ui.small(t(
                    "Не удалось начать перетаскивание",
                    "Could not start drag",
                ));
            }
        }
        !ui.small_button(t("Закрыть", "Close")).clicked()
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup129_shutdown_retires_deferred_and_open_shell_references() {
        let cancelled = Export::new("/", "cancel.bin").unwrap();
        let completed = Export::new("/", "copy.bin").unwrap();
        let a = cancelled.local.clone();
        let b = completed.local.clone();
        std::fs::write(&b, b"copy").unwrap();
        let unused = cancelled.contents(None).offer(None).unwrap();
        let data = completed.contents(None);
        let mut reader = data.lease().reader().unwrap();
        let sent = data.offer(Some(4)).unwrap();
        drop((data, cancelled, completed));
        assert!(is_staged(&a) && is_staged(&b));
        shutdown_exports();
        assert!(!a.parent().unwrap().exists() && !b.parent().unwrap().exists());
        assert!(!is_staged(&a) && !is_staged(&b));
        assert!(reader.read(&mut [0; 4]).is_err());
        drop((reader, unused, sent));
    }

    #[test]
    fn cleanup129_stream_offsets_are_independent_across_threads() {
        let export = Export::new("/", "positions.bin").unwrap();
        std::fs::write(&export.local, b"0123456789").unwrap();
        let lease = export.contents(None).lease();
        lease.current().unwrap().ensure().unwrap();
        let workers = [0, 5].map(|start| {
            let mut reader = Reader {
                lease: lease.clone(),
                offset: 0,
            };
            std::thread::spawn(move || {
                for _ in 0..128 {
                    reader.seek(SeekFrom::End(start - 10)).unwrap();
                    let mut buf = [0u8; 5];
                    reader.read_exact(&mut buf).unwrap();
                    assert_eq!(&buf, if start == 0 { b"01234" } else { b"56789" });
                    assert!(reader.seek(SeekFrom::Current(-11)).is_err());
                    assert_eq!(reader.stream_position().unwrap(), (start + 5) as u64);
                }
            })
        });
        for worker in workers {
            worker.join().unwrap();
        }
        shutdown_exports();
        assert!(lease.reader().is_err());
    }

    #[test]
    fn retired_exports_follow_the_last_worker_not_the_filename() {
        let a = Export::new("/a", "same.txt").unwrap();
        let b = Export::new("/b", "same.txt").unwrap();
        let worker = a.folder.clone();
        let path = a.local.clone();
        let parent = path.parent().unwrap();
        let mut sibling = parent.as_os_str().to_owned();
        sibling.push("-other");
        drop(a);
        assert!(is_staged(&path));
        assert!(is_staged(&b.local));
        assert!(!is_staged(&PathBuf::from(sibling).join("same.txt")));
        assert!(parent.exists());
        drop(worker);
        assert!(!parent.exists());
        assert!(!is_staged(&path));
        assert!(is_staged(&b.local));
        let other = b.local.clone();
        drop(b);
        assert!(!is_staged(&other));
    }

    #[test]
    fn sftp125_virtual_source_lazy_exactly_once_and_independent_reads() {
        let (tx, rx) = mpsc::channel::<Command>();
        let tx = Arc::new(CommandSink::from(tx));
        let export = Export::new("/nested", "тест.bin").unwrap();
        let path = export.local.clone();
        let data = export.contents(Some(Fetch {
            sender: Arc::downgrade(&tx),
            pane: 7,
            dir: "/nested".into(),
            name: "тест.bin".into(),
        }));
        let offer = data.offer(Some(4)).unwrap();
        assert_eq!(offer.name(), "тест.bin");
        assert_eq!(offer.size(), Some(4));
        drop(offer);
        assert!(rx.try_recv().is_err());
        assert!(!path.exists());
        let bytes = b"\0\xff\r\n";
        let worker = std::thread::spawn(move || {
            let Command::ExportFile {
                pane,
                dir,
                name,
                local,
                complete,
            } = rx.recv_timeout(Duration::from_secs(3)).unwrap()
            else {
                panic!()
            };
            assert_eq!(pane, 7);
            assert_eq!(dir, "/nested");
            assert_eq!(name, "тест.bin");
            std::fs::write(&local, bytes).unwrap();
            complete.send(4).unwrap();
            rx
        });
        let offer = data.lease();
        let mut a = offer.reader().unwrap();
        let mut b = offer.reader().unwrap();
        drop(offer);
        let rx = worker.join().unwrap();
        assert!(rx.try_recv().is_err());
        drop(export);
        drop(data);
        assert!(is_staged(&path));
        assert!(std::fs::write(&path, b"oops").is_err());
        let mut out = [0; 4];
        a.read_exact(&mut out).unwrap();
        assert_eq!(&out, bytes);
        b.read_exact(&mut out).unwrap();
        assert_eq!(&out, bytes);
        drop((a, b));
        assert!(!path.exists());
        assert!(!is_staged(&path));
    }
    #[test]
    fn sftp125_no_delivery_on_refusal_or_size_mismatch() {
        for mismatch in [false, true] {
            let (tx, rx) = mpsc::channel::<Command>();
            let tx = Arc::new(CommandSink::from(tx));
            let export = Export::new("/", "x.bin").unwrap();
            let data = export.contents(Some(Fetch {
                sender: Arc::downgrade(&tx),
                pane: 2,
                dir: "/".into(),
                name: "x.bin".into(),
            }));
            let worker = std::thread::spawn(move || {
                let Command::ExportFile {
                    local, complete, ..
                } = rx.recv_timeout(Duration::from_secs(3)).unwrap()
                else {
                    panic!()
                };
                if mismatch {
                    std::fs::write(local, b"partial").unwrap();
                    complete.send(100).unwrap();
                }
                drop(complete);
                rx
            });
            let offer = data.lease();
            assert!(offer.reader().is_err());
            assert!(offer.reader().is_err());
            assert!(worker.join().unwrap().try_recv().is_err());
        }
    }
}

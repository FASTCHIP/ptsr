//! Local selection and native drops. Only the local picker ever holds a path.
use super::*;
use eframe::egui::{Event, Rect};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::{Mutex, mpsc},
};

#[cfg(windows)]
use std::{
    fs::OpenOptions,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
};
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::{Candidate, inspect, inspect_bound, plain};

#[cfg(windows)]
fn plain(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    // Reject namespace prefixes, UNC, ADS, relative paths and Win32 aliases
    // before even asking for metadata. Do not normalize dot components away.
    text.len() <= 512
        && text.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && text.get(1..3) == Some(":\\")
        && text[3..]
            .split('\\')
            .all(|part| valid(part, 1) || (part.starts_with('.') && valid(&part[1..], 1)))
        && path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| valid(n, 1) && !n.to_ascii_lowercase().ends_with(".lnk"))
}

#[cfg(windows)]
const OPEN_REPARSE: u32 = 0x0020_0000;
#[cfg(windows)]
const DEVICE_REPARSE_OFFLINE: u32 = 0x40 | 0x400 | 0x1000;

#[cfg(windows)]
pub(super) struct Candidate {
    path: PathBuf,
    held: File,
    size: usize,
    modified: u64,
    _parents: Vec<File>,
}

#[cfg(windows)]
fn same_path(path: &Path) -> Option<bool> {
    Some(path.canonicalize().ok()?.to_str()?.strip_prefix(r"\\?\")? == path.to_str()?)
}

#[cfg(windows)]
fn inspect(path: &Path) -> Option<Candidate> {
    inspect_bound(path, LIMIT)
}
#[cfg(windows)]
fn inspect_bound(path: &Path, bound: usize) -> Option<Candidate> {
    const BACKUP_SEMANTICS: u32 = 0x0200_0000;
    if !plain(path) {
        return None;
    }
    let name = path.file_name()?.to_str()?;
    // Walk from the root, refusing junctions and holding the directories
    // without delete sharing until the file has been read from its handle.
    let mut parents = Vec::new();
    let parents_to_check = path.ancestors().skip(1).collect::<Vec<_>>();
    for dir in parents_to_check.into_iter().rev() {
        let handle = OpenOptions::new()
            .access_mode(0x80) // FILE_READ_ATTRIBUTES
            .share_mode(3)
            .custom_flags(OPEN_REPARSE | BACKUP_SEMANTICS)
            .open(dir)
            .ok()?;
        let meta = handle.metadata().ok()?;
        if !meta.is_dir()
            || meta.file_attributes() & DEVICE_REPARSE_OFFLINE != 0
            || !winapi_util::file::typ(&handle).ok()?.is_disk()
        {
            return None;
        }
        if parents.is_empty() && !same_path(dir)? {
            return None;
        }
        parents.push(handle);
    }
    // The drop authorizes metadata only. Pin the object until the user
    // decides; do not request data access yet.
    let held = OpenOptions::new()
        .access_mode(0x80)
        .share_mode(1)
        .custom_flags(OPEN_REPARSE)
        .open(path)
        .ok()?;
    let meta = held.metadata().ok()?;
    let size = usize::try_from(meta.len()).ok()?;
    if size > bound || !stream_valid(name, size) {
        return None;
    }
    let candidate = Candidate {
        path: path.to_owned(),
        held,
        size,
        modified: meta.last_write_time(),
        _parents: parents,
    };
    candidate.check(&candidate.held)?;
    same_path(path)?.then_some(candidate)
}

#[cfg(windows)]
impl Candidate {
    fn check(&self, file: &File) -> Option<()> {
        let meta = file.metadata().ok()?;
        let original = winapi_util::file::information(&self.held).ok()?;
        let current = winapi_util::file::information(file).ok()?;
        (meta.is_file()
            && meta.file_attributes() & DEVICE_REPARSE_OFFLINE == 0
            && meta.len() == self.size as u64
            && meta.last_write_time() == self.modified
            && winapi_util::file::typ(file).ok()?.is_disk()
            && current.number_of_links() == 1
            && current.file_index() != 0
            && current.file_index() == original.file_index()
            && current.volume_serial_number() == original.volume_serial_number())
        .then_some(())
    }

    fn validate_open(&self, file: &File) -> Option<()> {
        self.check(file)
    }
    fn open_stream(&self) -> Option<File> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(OPEN_REPARSE)
            .open(&self.path)
            .ok()?;
        self.check(&file)?;
        same_path(&self.path)?.then_some(file)
    }
    fn read(self) -> Option<MemoryFile> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(OPEN_REPARSE)
            .open(&self.path)
            .ok()?;
        self.check(&file)?;
        if !same_path(&self.path)? {
            return None;
        }
        let mut bytes = Vec::with_capacity(self.size + 1);
        (&file)
            .take(self.size as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        self.check(&file)?;
        let name = self.path.file_name()?.to_str()?.to_owned();
        (bytes.len() == self.size).then_some(MemoryFile { name, bytes })
    }
}

struct Guarded {
    item: Candidate,
    file: File,
}
impl Read for Guarded {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let check = |s: &Guarded| {
            s.item
                .validate_open(&s.file)
                .ok_or(std::io::ErrorKind::InvalidData)
        };
        check(self)?;
        let n = self.file.read(out)?;
        check(self)?;
        Ok(n)
    }
}
// Check the selected file identity at permission time and again for every read.
pub(super) fn group(paths: Vec<PathBuf>) -> Option<Batch> {
    if !(1..=MAX_BATCH).contains(&paths.len()) {
        return None;
    }
    let candidates = paths
        .iter()
        .map(|p| inspect_bound(p, MAX_STREAM))
        .collect::<Option<Vec<_>>>()?;
    let batch = Batch(candidates);
    checked_list(&batch.names()?)?;
    Some(batch)
}
pub(super) struct Batch(Vec<Candidate>);
impl Batch {
    pub(super) fn paths(&self) -> impl Iterator<Item = &Path> {
        self.0.iter().map(|i| i.path.as_path())
    }
    fn names(&self) -> Option<FileList> {
        self.0
            .iter()
            .map(|i| Some((i.path.file_name()?.to_str()?.to_owned(), i.size)))
            .collect()
    }
    pub(super) fn open(self) -> Option<Vec<StreamSource>> {
        let names = self.names()?;
        self.0
            .into_iter()
            .zip(names)
            .map(|(item, (name, size))| {
                let file = item.open_stream()?;
                Some(StreamSource {
                    name,
                    size,
                    input: Box::new(Guarded { item, file }),
                })
            })
            .collect()
    }
}

#[derive(Default)]
pub(super) enum Picker {
    #[default]
    Initial,
    Visible(Rect),
    Choose(Box<crate::picker::Selection>, bool),
    Checking(mpsc::Receiver<Option<Candidate>>),
    Pending(Candidate),
    Reading(mpsc::Receiver<Option<MemoryFile>>),
    Failed,
}

impl Picker {
    pub(super) fn busy(&self) -> bool {
        matches!(
            self,
            Self::Choose(..) | Self::Checking(_) | Self::Pending(_) | Self::Reading(_)
        )
    }

    fn start<T: Send + 'static>(
        job: impl FnOnce() -> Option<T> + Send + 'static,
    ) -> mpsc::Receiver<Option<T>> {
        // A cancelled or replaced panel drops the sole receiver. A stalled
        // open cannot block rendering or accumulate more workers.
        static READER: Mutex<()> = Mutex::new(());
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new().spawn(move || {
            let result = READER.try_lock().ok().and_then(|_guard| job());
            let _ = tx.send(result);
        });
        rx
    }

    pub(super) fn waiting(&self) -> bool {
        matches!(self, Self::Choose(path,_) if path.waiting())
    }

    fn stage_local(path: PathBuf) -> Self {
        if plain(&path) {
            Self::Checking(Self::start(move || inspect(&path)))
        } else {
            Self::Failed
        }
    }

    pub(super) fn show(&mut self, ui: &mut Ui, lang: Language) -> Option<MemoryFile> {
        match self {
            Self::Initial | Self::Visible(_) => {
                if ui
                    .button(lang.text("Выбрать файл…", "Choose file…"))
                    .clicked()
                {
                    *self = Self::Choose(Box::default(), true);
                    return None;
                }
                let zone = ui.label(lang.text(
                    "⇩ Перетащите один файл RDP (до 4 МиБ)",
                    "⇩ Drop one RDP file (up to 4 MiB)",
                ));
                let rect = zone.rect.intersect(ui.clip_rect());
                let ready = matches!(self, Self::Visible(old) if *old == rect);
                *self = Self::Visible(rect);
                if !ready || !ui.rect_contains_pointer(rect) {
                    return None;
                }
                let path = ui.input(|i| {
                    let [drop] = i.raw.dropped_files.as_slice() else {
                        return None;
                    };
                    if !i.focused || drop.bytes.is_some() {
                        return None;
                    }
                    let mut point = None;
                    for event in &i.raw.events {
                        match event {
                            Event::PointerMoved(p) => point = Some(*p),
                            Event::PointerGone
                            | Event::MouseWheel { .. }
                            | Event::Key { .. }
                            | Event::WindowFocused(false)
                            | Event::PointerButton { .. } => return None,
                            _ => {}
                        }
                    }
                    rect.contains(point?)
                        .then_some(drop.path.as_ref()?)
                        .cloned()
                });
                if let Some(path) = path {
                    *self = Self::stage_local(path);
                    ui.ctx().request_repaint();
                }
                return None;
            }
            Self::Choose(picker, focus) => {
                ui.vertical(|ui| picker.source_ui(ui, lang, std::mem::take(focus)));
                let path = picker.path().filter(|p| plain(p));
                if ui
                    .add_enabled(
                        path.is_some(),
                        eframe::egui::Button::new(lang.text("Проверить файл", "Check file")),
                    )
                    .clicked()
                    && let Some(path) = path
                {
                    *self = Self::stage_local(path);
                    ui.ctx().request_repaint();
                    return None;
                }
            }
            Self::Checking(rx) => {
                ui.spinner();
                match rx.try_recv() {
                    Ok(Some(item)) => *self = Self::Pending(item),
                    Err(mpsc::TryRecvError::Empty) => {}
                    _ => *self = Self::Failed,
                }
            }
            Self::Pending(item) => {
                ui.label(format!("{} · {} B", item.path.display(), item.size));
                if ui
                    .button(lang.text("Прочитать в память", "Read into memory"))
                    .clicked()
                    && let Self::Pending(item) = std::mem::take(self)
                {
                    *self = Self::Reading(Self::start(move || item.read()));
                    ui.ctx().request_repaint();
                    return None;
                }
            }
            Self::Reading(rx) => {
                ui.spinner();
                match rx.try_recv() {
                    Ok(Some(file)) => {
                        *self = Self::Initial;
                        ui.ctx().request_repaint();
                        return Some(file);
                    }
                    Err(mpsc::TryRecvError::Empty) => {}
                    _ => *self = Self::Failed,
                }
            }
            Self::Failed => {
                ui.label(lang.text("Файл отклонён", "File rejected"));
            }
        }
        if ui.button(lang.text("Отмена", "Cancel")).clicked() {
            *self = Self::Initial;
        }
        None
    }
}

#[cfg(windows)]
#[test]
fn file_clip_local_rejects_non_files_and_oversize() {
    for rejected in [
        r"\\server\share\example.bin",
        r"\\.\C:\example.bin",
        r"\\?\C:\example.bin",
        r"C:\dir\..\x",
        r"C:\dir\x:stream",
        r"C:\nul.txt",
        r"C:\COM1\x",
        r"C:\shortcut.LNK",
        r"relative.bin",
    ] {
        assert!(!plain(Path::new(rejected)));
    }
    let own = drop_fixture();
    let dir = own.path().join("folder");
    std::fs::create_dir(&dir).unwrap();
    assert!(inspect(&dir).is_none());
    let path = dir.join("sample.bin");
    std::fs::write(&path, []).unwrap();
    assert!(inspect(&path).is_none());
    std::fs::write(&path, vec![7; LIMIT + 1]).unwrap();
    assert!(inspect(&path).is_none());
    std::fs::write(&path, vec![8; LIMIT]).unwrap();
    assert!(inspect(&path).unwrap().read().unwrap().bytes == vec![8; LIMIT]);
    let alias = dir.join("alias.bin");
    std::fs::hard_link(&path, &alias).unwrap();
    assert!(inspect(&alias).is_none());
    assert!(inspect(&path).is_none());
    std::fs::remove_file(alias).unwrap();
    assert!(inspect(&path).is_some());
}

#[cfg(windows)]
#[test]
fn file_clip_local_rejects_replacement_between_drop_and_read() {
    let own = drop_fixture();
    let path = own.path().join("selected.bin");
    let other = own.path().join("replacement.bin");
    std::fs::write(&path, [1, 2, 3]).unwrap();
    std::fs::write(&other, [4, 5, 6]).unwrap();
    let item = inspect(&path).unwrap();
    // Either Windows prevents replacement, or reopening must reject it.
    if std::fs::rename(&other, &path).is_ok() {
        assert!(item.read().is_none());
    } else {
        assert!(item.check(&File::open(&other).unwrap()).is_none());
        assert!(item.read().unwrap().bytes == [1, 2, 3]);
    }
}

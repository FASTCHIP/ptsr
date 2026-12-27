use super::*;
use eframe::egui::{self, Event};
use std::{
    path::PathBuf,
    sync::{Arc, Weak, mpsc},
};
use tempfile::NamedTempFile;

struct Save {
    file: NamedTempFile,
    writer: Weak<std::fs::File>,
    path: PathBuf,
    index: usize,
    size: usize,
}
impl Save {
    fn prepare(path: PathBuf, index: usize, size: usize) -> Option<(Self, FileAction)> {
        if size == 0
            || size > MAX_STREAM
            || crate::forms::valid_local(path.to_str()?)?.as_path() != path
            || path.try_exists().ok()?
            || !crate::forms::has_file_leaf(&path)
        {
            return None;
        }
        let dir = path.parent()?;
        if !crate::state::plain_folder(dir).ok()? {
            return None;
        }
        let file = tempfile::Builder::new()
            .prefix(".ptsr-transfer-")
            .tempfile_in(dir)
            .ok()?;
        let sink = Arc::new(file.as_file().try_clone().ok()?);
        Some((
            Self {
                file,
                writer: Arc::downgrade(&sink),
                path,
                index,
                size,
            },
            FileAction::ReceiveTo {
                index,
                sink: Box::new(sink),
            },
        ))
    }
    fn commit(self) -> bool {
        let Some(dir) = self.path.parent() else {
            return false;
        };
        if !crate::state::plain_folder(dir).unwrap_or(false)
            || !self
                .file
                .as_file()
                .metadata()
                .is_ok_and(|m| m.is_file() && m.len() == self.size as u64)
            || self.file.as_file().sync_all().is_err()
            || self.file.reopen().is_err()
            || !std::fs::symlink_metadata(self.file.path())
                .is_ok_and(|m| m.is_file() && m.len() == self.size as u64)
        {
            return false;
        }
        self.file.persist_noclobber(self.path).is_ok()
    }
}
#[derive(Default)]
pub(super) struct Streaming {
    paths: Vec<PathBuf>,
    picker: Option<crate::picker::Selection>,
    focus: bool,
    checking: Option<mpsc::Receiver<Option<local::Batch>>>,
    batch: Option<local::Batch>,
    save: Option<Save>,
    chosen: Option<(usize, usize)>,
    failed: bool,
    zone: Option<egui::Rect>,
    revision: u64,
}
impl Streaming {
    pub(super) fn busy(&self) -> bool {
        self.picker.is_some()
            || self.batch.is_some()
            || self.checking.is_some()
            || self.save.is_some()
            || self.failed
    }
    pub(super) fn has_transfer(&self) -> bool {
        self.save.is_some()
    }
    pub(super) fn has_writer(&self) -> bool {
        self.save
            .as_ref()
            .is_some_and(|s| s.writer.strong_count() != 0)
    }
    pub(super) fn waiting(&self) -> bool {
        self.picker.as_ref().is_some_and(|p| p.waiting())
    }
    fn check(&mut self) {
        let paths = std::mem::take(&mut self.paths);
        let (tx, rx) = mpsc::sync_channel(1);
        self.picker = None;
        self.checking = Some(rx);
        let _ = std::thread::Builder::new()
            .name("pt-file-group".into())
            .spawn(move || {
                let _ = tx.send(local::group(paths));
            });
    }
    fn select(&mut self, choice: Option<(usize, usize)>) {
        self.picker = Some(Default::default());
        self.focus = true;
        self.chosen = choice;
        self.failed = false;
        self.revision += 1;
    }
    fn drop_area(&mut self, ui: &mut Ui, lang: Language) {
        let zone = ui.label(lang.text(
            "⇩ Перетащите файлы сюда · до 32 шт., всего 2 ГиБ",
            "⇩ Drop files here · 32 max, 2 GiB total",
        ));
        let rect = zone.rect.intersect(ui.clip_rect());
        let stable = self.zone.replace(rect) == Some(rect);
        if !stable || !ui.rect_contains_pointer(rect) {
            return;
        }
        let paths = ui.input(|i| {
            if !i.focused || !(1..=MAX_BATCH).contains(&i.raw.dropped_files.len()) {
                return None;
            }
            let mut point = None;
            for e in &i.raw.events {
                match e {
                    Event::PointerMoved(p) => point = Some(*p),
                    Event::PointerGone
                    | Event::MouseWheel { .. }
                    | Event::Key { .. }
                    | Event::WindowFocused(false)
                    | Event::PointerButton { .. } => return None,
                    _ => {}
                }
            }
            if !rect.contains(point?) {
                return None;
            }
            i.raw
                .dropped_files
                .iter()
                .map(|f| {
                    if f.bytes.is_none() {
                        f.path.clone()
                    } else {
                        None
                    }
                })
                .collect::<Option<Vec<_>>>()
        });
        if let Some(paths) = paths {
            self.paths = paths;
            self.check();
            ui.ctx().request_repaint();
        }
    }
    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        view: &FileView,
        link: &mut FilePanel,
    ) -> bool {
        let t = |a, b| lang.text(a, b);
        let mut submit = |action| {
            link.submit(FileCommand {
                generation: view.generation.clone(),
                action,
            })
        };
        if let FileState::Staged { index, size } = view.state {
            if let Some(save) = self
                .save
                .as_ref()
                .filter(|s| s.index == index && s.size == size)
            {
                ui.label(format!("{} · {size} B", save.path.display()));
                if ui
                    .button(t("Завершить сохранение", "Finish saving"))
                    .clicked()
                {
                    if self.save.take().is_some_and(Save::commit) {
                        submit(FileAction::Saved);
                        *self = Self::default();
                    } else {
                        self.failed = true;
                    }
                    return true;
                }
            } else {
                ui.label(t(
                    "Файл не сохранён. Проверьте путь и место на диске.",
                    "Not saved. Check path and disk space.",
                ));
            }
            if ui.button(t("Отменить приём", "Cancel transfer")).clicked() {
                submit(FileAction::Cancel);
                *self = Self::default();
            }
            return true;
        }
        if matches!(view.state, FileState::Receiving) {
            return false;
        }
        if !self.busy() {
            match &view.state {
                FileState::Idle if view.policy.send => {
                    if ui
                        .button(t("Крупные файлы и группы…", "Large files and groups…"))
                        .clicked()
                    {
                        self.select(None);
                    } else {
                        self.drop_area(ui, lang);
                    }
                    return self.busy();
                }
                FileState::Confirm { name, size } if view.policy.receive => {
                    if ui
                        .button(t("Принять на диск…", "Receive to disk…"))
                        .clicked()
                    {
                        self.select(Some((0, *size)));
                    }
                    if *size > LIMIT {
                        ui.label(format!("{name} · {size} B"));
                        if ui.button(t("Отклонить", "Decline")).clicked() {
                            submit(FileAction::Cancel);
                        }
                        return true;
                    }
                    return self.busy();
                }
                FileState::Batch(rows) if view.policy.receive => {
                    egui::ComboBox::from_id_salt("receive-file")
                        .selected_text(t("Выберите файл…", "Choose a file…"))
                        .show_ui(ui, |ui| {
                            for (n, (name, size)) in rows.iter().enumerate() {
                                if *size != 0 && ui.button(format!("{name} · {size} B")).clicked()
                                {
                                    self.select(Some((n, *size)));
                                    ui.close();
                                }
                            }
                        });
                    if ui
                        .button(t("Отклонить оставшиеся", "Decline remaining"))
                        .clicked()
                    {
                        submit(FileAction::Cancel);
                    }
                    return true;
                }
                _ => return false,
            }
        }
        if self.failed {
            ui.label(t(
                "Не удалось подготовить файлы. Проверьте пути, имена и лимит.",
                "Cannot prepare transfer. Check paths, names and limits.",
            ));
        } else if let Some(rx) = &self.checking {
            ui.spinner();
            match rx.try_recv() {
                Ok(Some(batch)) => {
                    self.checking = None;
                    self.batch = Some(batch);
                    self.revision += 1;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                _ => {
                    self.checking = None;
                    self.failed = true;
                }
            }
        } else if let Some(batch) = &self.batch {
            egui::ScrollArea::vertical().max_height(90.).show(ui, |ui| {
                for p in batch.paths() {
                    ui.label(p.display().to_string());
                }
            });
            if ui
                .button(t("Предложить выбранные разово", "Offer selected once"))
                .clicked()
            {
                if let Some(sources) = self.batch.take().and_then(local::Batch::open)
                    && submit(FileAction::Share(sources))
                {
                    *self = Self::default();
                } else {
                    self.failed = true;
                }
                return true;
            }
        } else if let Some(picker) = &mut self.picker {
            if let Some((index, size)) = self.chosen {
                let name = match &view.state {
                    FileState::Confirm { name, .. } => name.as_str(),
                    FileState::Batch(rows) => rows[index].0.as_str(),
                    _ => return false,
                };
                ui.label(format!("{name} · {size} B"));
                picker.destination_ui(ui, lang, std::mem::take(&mut self.focus));
                if ui
                    .add_enabled(
                        !picker.waiting() && picker.path().is_some(),
                        egui::Button::new(t("Начать приём", "Start receiving")),
                    )
                    .clicked()
                {
                    if let Some((save, action)) =
                        picker.path().and_then(|p| Save::prepare(p, index, size))
                        && submit(action)
                    {
                        self.save = Some(save);
                        self.picker = None;
                    } else {
                        self.failed = true;
                    }
                    return true;
                }
            } else {
                picker.source_ui(ui, lang, std::mem::take(&mut self.focus));
                if !self.paths.is_empty() {
                    ui.label(format!(
                        "{}: {}",
                        t("Выбрано", "Selected"),
                        self.paths.len()
                    ));
                }
                if ui
                    .add_enabled(
                        self.paths.len() < MAX_BATCH
                            && !picker.waiting()
                            && picker.path().is_some(),
                        egui::Button::new(t("Добавить", "Add")),
                    )
                    .clicked()
                    && let Some(path) = picker.path()
                {
                    self.paths.push(path);
                    *picker = Default::default();
                    self.focus = true;
                    self.revision += 1;
                }
                if !self.paths.is_empty()
                    && ui.button(t("Проверить список", "Check list")).clicked()
                {
                    self.check();
                }
            }
        }
        if ui.button(t("Отмена", "Cancel")).clicked() {
            *self = Self::default();
        }
        true
    }
}

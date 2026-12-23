//! Explicit metadata-only file interchange; a preview is a frozen receipt, never a connection.
use crate::picker::Selection;
use eframe::egui::{self, Button, ComboBox, Id, RichText, ScrollArea};
use ptsr_model::{
    Language, Protocol,
    interchange::{Operation, PreviewIssue, ResultEvent, Row, Source},
};
use std::path::PathBuf;
#[derive(Copy, Clone, PartialEq, Eq)]
pub(crate) enum Direction {
    Import,
    Export,
}
struct Choices {
    request: u64,
    rows: Vec<Row>,
    selected: Vec<bool>,
    session_details: Option<usize>,
    folders: Vec<String>,
    folder_tags: std::collections::BTreeMap<String, Vec<String>>,
    folder_selected: Vec<bool>,
    show_folders: bool,
    skipped: usize,
}
struct TransferPhrase {
    path: PathBuf,
    first: crate::forms::Secret,
    repeat: crate::forms::Secret,
    opening: bool,
}
impl TransferPhrase {
    fn ready(&self, dir: Direction) -> bool {
        self.first
            .transfer_ready((dir == Direction::Export).then_some(&self.repeat))
    }
    fn draw(&mut self, ui: &mut egui::Ui, lang: Language, dir: Direction) -> Action {
        let t = |a, b| lang.text(a, b);
        let exporting = dir == Direction::Export;
        ui.heading(t("Пароль переноса PTSR", "PTSR transfer passphrase"));
        ui.add(egui::Label::new(self.path.to_string_lossy()).truncate());
        ui.small(t(
            "От 12 символов, до 1024 байт. Пароль не сохраняется.",
            "At least 12 characters, up to 1024 bytes. Not saved.",
        ));
        let opening = std::mem::take(&mut self.opening);
        self.first.focus_ui(ui, lang, false, opening);
        if exporting {
            ui.label(t("Повторите пароль", "Repeat passphrase"));
            self.repeat.ui(ui, lang, false);
        }
        if self.first.needs_reentry() || self.repeat.needs_reentry() {
            crate::forms::warning(
                ui,
                t(
                    "После простоя введите пароль заново.",
                    "Idle timeout. Re-enter the passphrase.",
                ),
            );
        } else if exporting && !self.repeat.empty() && !self.ready(dir) {
            crate::forms::warning(
                ui,
                t(
                    "Проверьте длину и совпадение паролей.",
                    "Check length and matching passphrases.",
                ),
            );
        }
        let name = if exporting {
            t("Зашифровать", "Encrypt")
        } else {
            t("Расшифровать", "Decrypt")
        };
        ui.horizontal(|ui| {
            if self.first.submit(ui, self.ready(dir), name) {
                Action::SubmitPhrase
            } else if ui.button(t("Отмена", "Cancel")).clicked() {
                Action::Close
            } else {
                Action::None
            }
        })
        .inner
    }
}
enum Phase {
    Phrase(Box<TransferPhrase>),
    ChooseFile,
    Loading(u64),
    Review(Choices),
    // Only the request id survives a failed attempt to queue cancellation.
    CancelPending(u64),
    Writing(u64),
    Added(usize, usize),
    Exported,
}
struct Form {
    direction: Direction,
    file: Selection,
    source: Source,
    protected: bool,
    portable: bool,
    phase: Phase,
    error: Option<String>,
    preview_issue: Option<PreviewIssue>,
}
enum Action {
    None,
    Start(PathBuf),
    SubmitPhrase,
    Apply,
    Close,
}
#[derive(Default)]
pub(crate) struct Exchange {
    seq: u64,
    form: Option<Form>,
}
impl Exchange {
    pub fn opened(&self) -> bool {
        self.form.is_some()
    }
    pub fn open(&mut self, dir: Direction) {
        if self.form.is_none() {
            self.form = Some(Form {
                direction: dir,
                file: Selection::default(),
                source: Source::default(),
                protected: false,
                portable: false,
                phase: Phase::ChooseFile,
                error: None,
                preview_issue: None,
            });
        }
    }
    pub fn expire_draft(&mut self, ctx: &egui::Context, minutes: Option<u8>) {
        if let Some(Form {
            phase: Phase::Phrase(p),
            ..
        }) = &mut self.form
        {
            p.first.expire_idle(ctx, minutes);
            p.repeat.expire_idle(ctx, minutes);
        }
    }
    pub fn disconnected(&mut self) {
        self.form = None;
    }
    pub fn receive(&mut self, reply: ResultEvent) {
        let Some(f) = &mut self.form else {
            return;
        };
        let id = reply.request();
        match (&f.phase, f.direction, reply) {
            (
                Phase::Loading(n),
                Direction::Import,
                ResultEvent::Preview {
                    rows,
                    folders,
                    folder_tags,
                    skipped,
                    ..
                },
            ) if *n == id => {
                f.phase = Phase::Review(Choices {
                    request: id,
                    selected: vec![false; rows.len()],
                    session_details: None,
                    show_folders: rows.is_empty() && !folders.is_empty(),
                    folder_selected: vec![false; folders.len()],
                    rows,
                    folders,
                    folder_tags,
                    skipped,
                });
                f.error = None;
            }
            (
                Phase::Writing(n),
                Direction::Import,
                ResultEvent::Applied {
                    added,
                    folders_added,
                    ..
                },
            ) if *n == id => f.phase = Phase::Added(added, folders_added),
            (Phase::Writing(n), Direction::Export, ResultEvent::Exported { .. }) if *n == id => {
                f.phase = Phase::Exported
            }
            (
                Phase::Loading(n) | Phase::Writing(n),
                _,
                ResultEvent::Rejected {
                    message,
                    preview_issue,
                    ..
                },
            ) if *n == id => {
                f.preview_issue = if matches!(f.phase, Phase::Loading(_)) {
                    preview_issue
                } else {
                    None
                };
                f.phase = Phase::ChooseFile;
                f.error = Some(message);
            }
            _ => (), // A cancelled, duplicated or superseded response is never presented in a different sheet.
        }
    }
    /// Queue admission consumes the preview locally. A full queue does not:
    /// the controller still owns the same frozen preview for an explicit retry.
    pub fn apply_submission(&mut self, request: u64, busy: Option<&str>) {
        if let Some(f) = &mut self.form
            && matches!(&f.phase, Phase::Review(c) if c.request == request)
        {
            f.error = busy.map(str::to_owned);
            if busy.is_none() {
                f.phase = Phase::Writing(request);
            }
        }
    }
    pub fn cancel_admitted(&mut self, request: u64) {
        if let Some(f) = &self.form
            && matches!(f.phase, Phase::CancelPending(id) if id == request)
        {
            self.form = None;
        }
    }
    fn action(&mut self, a: Action) -> Option<Operation> {
        let f = self.form.as_mut()?;
        match a {
            Action::SubmitPhrase => {
                let Phase::Phrase(p) = &mut f.phase else {
                    return None;
                };
                if !p.ready(f.direction) {
                    return None;
                }
                let request = self.seq.checked_add(1)?;
                self.seq = request;
                let passphrase = p.first.take();
                let path = std::mem::take(&mut p.path);
                // Replacing the phase drops the confirmation, even when the queue refuses the command.
                match f.direction {
                    Direction::Import => {
                        f.phase = Phase::Loading(request);
                        Some(Operation::PreviewPortable {
                            request,
                            path,
                            passphrase,
                        })
                    }
                    Direction::Export => {
                        f.phase = Phase::Writing(request);
                        Some(Operation::ExportPortable {
                            request,
                            path,
                            passphrase,
                        })
                    }
                }
            }
            Action::Start(path) if matches!(f.phase, Phase::ChooseFile) => {
                if f.portable {
                    f.error = None;
                    f.preview_issue = None;
                    f.phase = Phase::Phrase(Box::new(TransferPhrase {
                        path,
                        first: Default::default(),
                        repeat: Default::default(),
                        opening: true,
                    }));
                    return None;
                }
                let next = self.seq.checked_add(1)?;
                self.seq = next;
                f.error = None;
                f.preview_issue = None;
                match f.direction {
                    Direction::Import => {
                        f.phase = Phase::Loading(next);
                        Some(Operation::Preview {
                            request: next,
                            path,
                            format: if f.protected {
                                Source::LocalProtected
                            } else {
                                f.source
                            },
                        })
                    }
                    Direction::Export => {
                        use ptsr_model::interchange::ExportFormat;
                        f.phase = Phase::Writing(next);
                        Some(Operation::Export {
                            request: next,
                            path,
                            format: if f.protected {
                                ExportFormat::LocalProtected
                            } else {
                                ExportFormat::NativeJson
                            },
                        })
                    }
                }
            }
            Action::Apply => {
                let Phase::Review(c) = &f.phase else {
                    return None;
                };
                if c.session_details.is_some() || !c.can_apply() {
                    return None;
                }
                let indices = |mask: &[bool]| {
                    mask.iter()
                        .enumerate()
                        .filter_map(|(i, b)| b.then_some(i))
                        .collect()
                };
                Some(Operation::Apply {
                    request: c.request,
                    selected: indices(&c.selected),
                    selected_folders: indices(&c.folder_selected),
                })
            }
            Action::Close if !matches!(f.phase, Phase::Writing(_)) => {
                let request = match &f.phase {
                    Phase::Loading(id) | Phase::CancelPending(id) => *id,
                    Phase::Review(c) => c.request,
                    _ => {
                        self.form = None;
                        return None;
                    }
                };
                // Drop the choices immediately. A late Preview must not re-enable Apply.
                f.phase = Phase::CancelPending(request);
                f.error = None;
                Some(Operation::Cancel { request })
            }
            _ => None,
        }
    }
    pub fn ui(&mut self, ctx: &egui::Context, lang: Language) -> Option<Operation> {
        let form = self.form.as_mut()?;
        let width = (ctx.content_rect().width() - 48.0).clamp(280.0, 640.0);
        let result = egui::Modal::new(Id::new("ptsr-interchange")).show(ctx, |ui| {
            ui.set_min_width(width.min(460.0));
            ui.set_max_width(width);
            form.draw(ui, lang)
        });
        let action = if result.should_close() {
            Action::Close
        } else {
            result.inner
        };
        self.action(action)
    }
}

impl Form {
    fn draw(&mut self, ui: &mut egui::Ui, lang: Language) -> Action {
        let t = |a, b| lang.text(a, b);
        if let Phase::Phrase(p) = &mut self.phase {
            return ui
                .push_id("transfer-phrase", |ui| p.draw(ui, lang, self.direction))
                .inner;
        }
        ui.heading(match self.direction {
            Direction::Import => t("Импорт подключений", "Import sessions"),
            Direction::Export => t("Экспорт подключений", "Export sessions"),
        });
        ui.label(t(
            "Только метаданные. Пароли, ключи и отпечатки доверенных серверов не переносятся.",
            "Metadata only. Passwords, keys and trusted host fingerprints are not transferred.",
        ));
        ui.separator();
        let mut action = Action::None;
        match &mut self.phase {
            Phase::Phrase(_) => unreachable!(),
            Phase::ChooseFile => action = self.choose_file(ui, lang),
            Phase::Loading(_) => {
                ui.spinner();
                ui.label(t("Чтение выбранного файла…", "Reading the selected file…"));
            }
            Phase::Review(choices) => {
                if let Some(message) = &self.error {
                    crate::forms::warning(ui, message);
                }
                return choices.draw(ui, lang);
            }
            Phase::CancelPending(_) => crate::forms::warning(
                ui,
                t(
                    "Служба занята. Нажмите «Отмена» ещё раз.",
                    "Backend busy. Press Cancel again.",
                ),
            ),
            Phase::Writing(_) => {
                ui.spinner();
                ui.label(t("Сохранение…", "Saving…"));
            }
            Phase::Added(n, folders) => {
                ui.strong(format!(
                    "{}: {n}",
                    t("Добавлено подключений", "Sessions added")
                ));
                ui.strong(format!(
                    "{}: {folders}",
                    t("Добавлено папок", "Folders added")
                ));
            }
            Phase::Exported => {
                ui.strong(t("Метаданные экспортированы", "Metadata exported"));
            }
        }
        if !matches!(self.phase, Phase::Writing(_)) {
            let finished = matches!(self.phase, Phase::Added(..) | Phase::Exported);
            let label = if finished {
                t("Готово", "Done")
            } else {
                t("Отмена", "Cancel")
            };
            if ui.button(label).clicked() {
                return Action::Close;
            }
        }
        action
    }

    fn choose_file(&mut self, ui: &mut egui::Ui, lang: Language) -> Action {
        let t = |a, b| lang.text(a, b);
        let importing = self.direction == Direction::Import;
        if let Some(message) = &self.error {
            ui.strong(if importing {
                t("Ошибка импорта", "Import failed")
            } else {
                t("Ошибка экспорта", "Export failed")
            });
            let diagnostic = match self.preview_issue {
                Some(PreviewIssue::Busy) => t(
                    "Предпросмотр занят. Повторите позже.",
                    "Preview busy. Try again later.",
                ),
                Some(PreviewIssue::FileAccess) => t(
                    "Не удалось прочитать файл. Проверьте путь и права доступа.",
                    "Cannot read the file. Check its location and permissions.",
                ),
                Some(PreviewIssue::StorageUnavailable) => t(
                    "Защищённое хранилище ОС недоступно.",
                    "Protected OS storage is unavailable.",
                ),
                Some(PreviewIssue::PortableCopy) if importing && self.portable => t(
                    "Неверный пароль или повреждённая копия.",
                    "Wrong passphrase or damaged copy.",
                ),
                Some(PreviewIssue::ProtectedCopy) if importing && self.protected => t(
                    "Проверьте целостность копии и доступ к хранилищу ОС.",
                    "Check the copy for damage and verify access to OS storage.",
                ),
                _ => message.as_str(),
            };
            crate::forms::warning(ui, diagnostic);
        }
        let before = (self.protected, self.source, self.portable);
        ui.horizontal_wrapped(|ui| {
            ui.label(t("Формат файла", "File format"));
            if self.portable {
                ui.label("PTSR");
            } else if importing && !self.protected {
                select_format(
                    ui,
                    "import-format",
                    &mut self.source,
                    &[
                        (Source::NativeJson, "PTSR JSON"),
                        (Source::MobaBookmarks, "MobaXterm Bookmarks (.ini)"),
                        (Source::PuttyReg, "PuTTY (.reg)"),
                    ],
                );
            } else if !self.protected {
                ui.label("PTSR JSON");
            }
            if !self.protected {
                ui.checkbox(&mut self.portable, t("С паролем", "Passphrase"));
            }
            if !self.portable && cfg!(any(windows, target_os = "linux")) {
                ui.checkbox(
                    &mut self.protected,
                    t("Защищённая копия PTSR", "Protected copy (PTSR)"),
                );
            }
        });
        if before != (self.protected, self.source, self.portable) {
            self.file = Selection::default();
            // The diagnostic and format selector above were painted for the previous file.
            ui.ctx().request_discard("refresh import/export format");
            self.error = None;
            self.preview_issue = None;
        }
        if self.portable {
            ui.small(t(
                "Для переноса между компьютерами. Только метаданные.",
                "For transfer between computers. Metadata only.",
            ));
        } else if self.protected && cfg!(target_os = "linux") {
            ui.small(t(
                "Нужно то же хранилище Secret Service. Не полная резервная копия.",
                "Requires the same Secret Service keyring. Not a full backup.",
            ));
        } else if self.protected {
            ui.small(t(
                "Только для текущего пользователя Windows на этом ПК. Не полная резервная копия.",
                "Only for this Windows user on this PC. Not a full backup.",
            ));
        } else if !importing || self.source == Source::NativeJson {
            ui.small(t("PTSR JSON не зашифрован.", "PTSR JSON is not encrypted."));
        }
        let label = if importing {
            ui.small(t(
                "Будет прочитан только выбранный файл. Соединения открываться не будут.",
                "Only the chosen file is read. No connections will be opened.",
            ));
            t("Предпросмотр файла", "Preview file")
        } else {
            ui.small(t(
                "Выберите новое имя файла. Существующий экспорт не будет перезаписан.",
                "Choose a new file name. An existing export will not be overwritten.",
            ));
            t("Сохранить в новый файл", "Save new file")
        };
        let label = if self.portable {
            t("Далее", "Continue")
        } else {
            label
        };
        let filename = if self.portable {
            "PTSR-transfer.ptsr"
        } else if self.protected {
            "PTSR-local.ptsr"
        } else {
            "PTSR-sessions.json"
        };
        self.file
            .ui(ui, lang, (!importing).then_some(filename), true);
        let path = self.file.path();
        if ui.add_enabled(path.is_some(), Button::new(label)).clicked()
            && let Some(path) = path
        {
            return Action::Start(path);
        }
        Action::None
    }
}

fn select_format<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    selected: &mut T,
    choices: &[(T, &str)],
) {
    let title = choices
        .iter()
        .find(|(v, _)| v == selected)
        .map(|p| p.1)
        .unwrap_or("—");
    ComboBox::from_id_salt(id)
        .selected_text(title)
        .show_ui(ui, |ui| {
            for &(value, label) in choices {
                ui.selectable_value(selected, value, label);
            }
        });
}

impl Choices {
    fn protocol_name(protocol: Protocol) -> &'static str {
        match protocol {
            Protocol::Ssh => "SSH",
            Protocol::Telnet => "Telnet",
            Protocol::Rdp => "RDP",
        }
    }

    fn can_apply(&self) -> bool {
        self.selected.contains(&true) || self.folder_selected.contains(&true)
    }

    fn draw(&mut self, ui: &mut egui::Ui, lang: Language) -> Action {
        let t = |a, b| lang.text(a, b);
        let count = |title: &str, mask: &[bool]| {
            format!(
                "{title}: {}/{}",
                mask.iter().filter(|&&b| b).count(),
                mask.len()
            )
        };
        ui.horizontal_wrapped(|ui| {
            if self.session_details.is_none() {
                ui.selectable_value(
                    &mut self.show_folders,
                    false,
                    count(t("Подключения", "Sessions"), &self.selected),
                );
                if !self.folders.is_empty() {
                    ui.selectable_value(
                        &mut self.show_folders,
                        true,
                        count(t("Папки", "Folders"), &self.folder_selected),
                    );
                }
            }
            ui.label(format!("{}: {}", t("Пропущено", "Skipped"), self.skipped));
        });
        if self.rows.iter().any(|row| row.protocol == Protocol::Rdp) {
            ui.label(t(
                "Разрешения на обмен текстом RDP не переносятся. Включите нужные направления в профиле: Правка → Взаимодействие → Обмен текстом.",
                "RDP clipboard permissions are not imported. Choose directions in the profile: Edit → Experience → Text sharing.",
            ));
        }
        let title = t("Метки", "Tags");
        let height = (ui.ctx().content_rect().height() - 246.).clamp(80., 240.);
        if let Some(i) = self.session_details {
            let row = &self.rows[i];
            let title = t("Адрес и метки", "Address and tags");
            let protocol = Self::protocol_name(row.protocol);
            ui.label(format!("{title} · #{} · {protocol}", i + 1));
            ScrollArea::vertical()
                .id_salt(("import-tags", self.request, i))
                .min_scrolled_height(height)
                .max_height(height)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(format!("{}@{}:{}", row.username, row.host, row.port))
                            .wrap(),
                    );
                    if !row.folder.is_empty() {
                        let folder = t("Папка", "Folder");
                        ui.add(egui::Label::new(format!("{folder}: {}", row.folder)).wrap());
                    }
                    ui.add(egui::Label::new(&row.name).wrap());
                    for (index, tag) in row.tags.iter().enumerate() {
                        ui.add(egui::Label::new(format!("{}. {tag:?}", index + 1)).wrap());
                    }
                });
            return self.review_actions(ui, lang, Some(i));
        }
        ui.horizontal(|ui| {
            let active = if self.show_folders {
                &mut self.folder_selected
            } else {
                &mut self.selected
            };
            if ui.button(t("Выбрать все", "Select all")).clicked() {
                active.fill(true);
            }
            if ui.button(t("Снять выбор", "Clear selection")).clicked() {
                active.fill(false);
            }
        });
        if self.show_folders {
            let height = if self.folder_tags.is_empty() {
                height
            } else {
                ui.label(t(
                    "Метки существующих папок не изменятся.",
                    "Existing folders keep their tags.",
                ));
                (height - ui.spacing().interact_size.y).max(60.)
            };
            // Horizontal scrolling keeps even long paths readable without changing row stride.
            ScrollArea::both()
                .id_salt(("import-folders", self.request))
                .auto_shrink([false, true])
                .min_scrolled_height(height)
                .max_height(height)
                .show_rows(
                    ui,
                    ui.spacing().interact_size.y,
                    self.folders.len(),
                    |ui, range| {
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        for i in range {
                            ui.push_id(("folder", self.request, i), |ui| {
                                let path = &self.folders[i];
                                ui.horizontal(|ui| {
                                    ui.checkbox(&mut self.folder_selected[i], path);
                                    if let Some(tags) = self.folder_tags.get(path) {
                                        ui.label(format!("{title}: {tags:?}"));
                                    }
                                });
                            });
                        }
                    },
                );
        } else {
            self.session_rows(ui, height, title, t("Адрес", "Address"));
        }
        self.review_actions(ui, lang, None)
    }

    // Keep Cancel beside the current action, including when both the RDP
    // notice and the queue warning are visible on a compact display.
    fn review_actions(
        &mut self,
        ui: &mut egui::Ui,
        lang: Language,
        details: Option<usize>,
    ) -> Action {
        let actions = ui.push_id(("import-actions", self.request, details), |ui| {
            ui.horizontal_wrapped(|ui| {
                let mut action = Action::None;
                if details.is_some() {
                    if ui.button(lang.text("К списку", "Back to list")).clicked() {
                        self.session_details = None;
                    }
                } else if ui
                    .add_enabled(
                        self.can_apply(),
                        Button::new(lang.text("Импортировать выбранные", "Import selected")),
                    )
                    .clicked()
                {
                    action = Action::Apply;
                }
                if ui.button(lang.text("Отмена", "Cancel")).clicked() {
                    return Action::Close;
                }
                action
            })
            .inner
        });
        // A centered modal starts with the previous page's height. After
        // leaving a shorter address sheet, center the list before presenting it.
        if ui.ctx().current_pass_index() == 0
            && actions.response.rect.bottom() > ui.clip_rect().bottom()
            && ui.min_rect().height() <= ui.ctx().content_rect().height()
        {
            ui.ctx().request_discard("recenter import preview");
        }
        actions.inner
    }

    fn session_rows(&mut self, ui: &mut egui::Ui, height: f32, title: &str, address: &str) {
        // Keep both lines on the same fixed stride as the virtualized list.
        let line = ui.spacing().interact_size.y.max(
            ui.text_style_height(&egui::TextStyle::Button) + 2. * ui.spacing().button_padding.y,
        );
        let row_height = 2. * line + ui.spacing().item_spacing.y;
        ScrollArea::vertical()
            .id_salt(("import-rows", self.request))
            .min_scrolled_height(height)
            .max_height(height)
            .show_rows(ui, row_height, self.rows.len(), |ui, range| {
                for i in range {
                    let r = &self.rows[i];
                    let proto = Self::protocol_name(r.protocol);
                    ui.push_id((self.request, i), |ui| {
                        let detail = format!(
                            "{proto}   {}@{}:{}   {}",
                            r.username, r.host, r.port, r.folder
                        );
                        ui.horizontal(|ui| {
                            ui.set_min_height(line);
                            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                            // Leave room for the endpoint even if two rows share a long name.
                            let label_width = ui.available_width() * 0.36;
                            ui.scope(|ui| {
                                ui.set_max_width(label_width);
                                ui.checkbox(&mut self.selected[i], &r.name)
                                    .on_hover_text(&r.name);
                            });
                            ui.add(egui::Label::new(RichText::new(&detail).weak()).truncate())
                                .on_hover_text(&detail);
                        });
                        ui.horizontal(|ui| {
                            ui.set_min_height(line);
                            // Quoting each element preserves spaces, commas, quotes and backslashes.
                            if ui.button(format!("{address} #{}", i + 1)).clicked() {
                                self.session_details = Some(i);
                            }
                            let tags = format!("{title}: {:?}", r.tags);
                            if r.tags.is_empty() {
                                ui.weak(tags);
                            } else if ui.add(Button::new(tags).truncate()).clicked() {
                                self.session_details = Some(i);
                            }
                        });
                    });
                }
            });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn protected_local_format_is_visible_in_both_directions() {
        for lang in [Language::Ru, Language::En] {
            for direction in [Direction::Export, Direction::Import] {
                let mut x = Exchange::default();
                x.open(direction);
                let ctx = egui::Context::default();
                for i in 0..3 {
                    let _ = ctx.run_ui(
                        egui::RawInput {
                            time: Some(i as f64),
                            ..Default::default()
                        },
                        |_| {
                            assert!(x.ui(&ctx, lang).is_none());
                        },
                    );
                }
                let output = ctx.run_ui(Default::default(), |_| {
                    assert!(x.ui(&ctx, lang).is_none());
                });
                assert!(output.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text.contains(lang.text("Защищённая копия", "Protected copy")) && s.clip_rect.contains(t.pos))), "no explicit protected format");
            }
        }
    }
    #[cfg(windows)]
    fn import_label(frame: &egui::FullOutput, name: &str, size: egui::Vec2) -> Option<egui::Pos2> {
        frame.shapes.iter().find_map(|s| {
            if let egui::Shape::Text(t) = &s.shape
                && t.galley.job.text == name
            {
                let rect = egui::Rect::from_min_size(t.pos, t.galley.size());
                assert!(
                    s.clip_rect.contains_rect(rect)
                        && egui::Rect::from_min_size(egui::Pos2::ZERO, size).contains_rect(rect),
                    "clipped {name}: {rect:?} clip {:?}",
                    s.clip_rect
                );
                Some(rect.center())
            } else {
                None
            }
        })
    }
    #[cfg(windows)]
    fn import_clicker(
        lang: Language,
        size: egui::Vec2,
    ) -> impl FnMut(&mut Exchange, &str, Option<&str>) -> (egui::FullOutput, Option<Operation>)
    {
        let ctx = egui::Context::default();
        let mut time = 0.;
        let mut draw = move |x: &mut Exchange, events| {
            time += 0.1;
            let mut op = None;
            let output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    events,
                    time: Some(time),
                    ..Default::default()
                },
                |_| {
                    if let Some(s) = x.ui(&ctx, lang) {
                        assert!(op.replace(s).is_none());
                    }
                },
            );
            (output, op)
        };
        move |x: &mut Exchange, name: &str, expected: Option<&str>| {
            for _ in 0..3 {
                assert!(draw(x, vec![]).1.is_none());
            }
            let (before, op) = draw(x, vec![]);
            assert!(op.is_none());
            if name == "@scroll" {
                let fields: Vec<_> = expected.unwrap().lines().collect();
                let back = lang.text("К списку", "Back to list");
                let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
                let visible = |frame: &egui::FullOutput, field: &str| {
                    frame.shapes.iter().find_map(|s| {
                        if let egui::Shape::Text(t) = &s.shape
                            && t.galley.job.text == field
                            && !t.galley.elided
                        {
                            let r = egui::Rect::from_min_size(t.pos, t.galley.size());
                            if rect.contains_rect(r) && s.clip_rect.contains_rect(r) {
                                return Some(r.center());
                            }
                        }
                        None
                    })
                };
                let pos = visible(&before, fields[0]).expect("address sheet did not start at top");
                assert!(visible(&before, fields[3]).is_none());
                let mut seen = [true, false, false, false];
                for _ in 0..28 {
                    let wheel = egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: egui::vec2(0., -16.),
                        phase: egui::TouchPhase::Move,
                        modifiers: egui::Modifiers::NONE,
                    };
                    assert!(
                        draw(x, vec![egui::Event::PointerMoved(pos), wheel])
                            .1
                            .is_none()
                    );
                    let (frame, op) = draw(x, vec![]);
                    assert!(op.is_none() && import_label(&frame, back, size).is_some());
                    for (seen, label) in seen.iter_mut().zip(&fields) {
                        *seen |= visible(&frame, label).is_some();
                    }
                    if seen[3] {
                        assert!(seen.iter().all(|v| *v), "incomplete fields: {seen:?}");
                        return (frame, None);
                    }
                }
                panic!("last tag unreachable {seen:?}");
            }
            if let Some(msg) = expected {
                assert!(import_label(&before, msg, size).is_some(), "{msg}");
                for required in [
                    lang.text("Ошибка импорта", "Import failed"),
                    lang.text("Предпросмотр файла", "Preview file"),
                    lang.text("Отмена", "Cancel"),
                ] {
                    assert!(
                        import_label(&before, required, size).is_some(),
                        "missing {required}"
                    );
                }
            }
            let pos = if let Some((title, detail)) = name.split_once('\n') {
                let address = import_label(&before, detail, size).expect("missing address");
                assert!(before.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text==detail && !t.galley.elided)),"endpoint suffix hidden");
                let mut labels = before
                    .shapes
                    .iter()
                    .filter_map(|s| {
                        if let egui::Shape::Text(t) = &s.shape
                            && t.galley.job.text == title
                        {
                            let rect = egui::Rect::from_min_size(t.pos, t.galley.size());
                            assert!(
                                (!t.galley.elided || (size.x == 433. && rect.width() > 40.))
                                    && s.clip_rect.contains_rect(rect)
                                    && egui::Rect::from_min_size(egui::Pos2::ZERO, size)
                                        .contains_rect(rect)
                            );
                            return Some(rect.center());
                        }
                        None
                    })
                    .filter(|p| p.x < address.x && (p.y - address.y).abs() < 3.);
                let pos = labels.next().expect("no checkbox beside address");
                assert!(labels.next().is_none());
                pos
            } else {
                import_label(&before, name, size).unwrap_or_else(|| panic!("missing {name}"))
            };
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            assert!(draw(x, vec![egui::Event::PointerMoved(pos)]).1.is_none());
            assert!(draw(x, vec![button(true)]).1.is_none());
            draw(x, vec![button(false)])
        }
    }
    #[cfg(windows)]
    #[test]
    fn compact_import_preserves_folder_selection_on_busy_until_cancel_or_retry() {
        use crate::state::Workspace;
        use ptsr_model::{
            Command, Event,
            command_queue::{self, Delivery},
        };
        for lang in [Language::En, Language::Ru] {
            let (tx, queue) = command_queue::channel(1);
            let (events, rx) = std::sync::mpsc::channel();
            let mut ws = Workspace::new(tx, rx);
            ws.snapshot.settings.language = lang;
            let size = egui::vec2(433., 280.);
            let mut click = import_clicker(lang, size);
            let apply = lang.text("Импортировать выбранные", "Import selected");
            let cancel = lang.text("Отмена", "Cancel");
            let busy = lang.text(
                "Служба занята. Повторите действие.",
                "Backend busy. Try again.",
            );
            for id in [1, 2] {
                ws.exchange.open(Direction::Import);
                ws.exchange.form.as_mut().unwrap().file =
                    Selection::chosen(std::env::temp_dir().join("folders.json"));
                let op = click(
                    &mut ws.exchange,
                    lang.text("Предпросмотр файла", "Preview file"),
                    None,
                )
                .1
                .unwrap();
                assert!(ws.send(Command::Interchange(op)));
                assert!(
                    matches!(queue.recv(),Delivery::Command(Command::Interchange(Operation::Preview{request,..})) if request==id)
                );
                let show = |request| {
                    events
                        .send(Event::Interchange(ResultEvent::Preview {
                            request,
                            rows: vec![],
                            folders: vec!["North".into(), "West".into(), "South".into()],
                            folder_tags: Default::default(),
                            skipped: 0,
                        }))
                        .unwrap()
                };
                show(id);
                ws.poll();
                for name in [lang.text("Выбрать все", "Select all"), "West"] {
                    assert!(click(&mut ws.exchange, name, None).1.is_none());
                }
                let chosen = |op: &Operation| matches!(op,Operation::Apply{request,selected,selected_folders} if *request==id && selected.is_empty() && selected_folders==&[0,2]);
                assert!(ws.send(Command::ListRdpPins));
                let op = click(&mut ws.exchange, apply, None).1.unwrap();
                assert!(chosen(&op));
                assert!(!ws.send(Command::Interchange(op)));
                show(1);
                ws.poll();
                assert!(
                    matches!(&ws.exchange.form.as_ref().unwrap().phase,Phase::Review(c) if c.request==id && c.folder_selected==[true,false,true]),
                    "busy lost selected folders"
                );
                if id == 1 {
                    let (frame, op) = click(&mut ws.exchange, cancel, None);
                    assert!(import_label(&frame, busy, size).is_some());
                    assert!(!ws.send(Command::Interchange(op.unwrap())));
                    show(id);
                    ws.poll();
                    assert!(ws.exchange.action(Action::Apply).is_none());
                    assert!(matches!(
                        queue.recv(),
                        Delivery::Command(Command::ListRdpPins)
                    ));
                    let op = click(&mut ws.exchange, cancel, None).1.unwrap();
                    assert!(ws.send(Command::Interchange(op)));
                    assert!(matches!(
                        queue.recv(),
                        Delivery::Command(Command::Interchange(Operation::Cancel { request: 1 }))
                    ));
                    assert!(!ws.exchange.opened());
                } else {
                    ws.exchange.cancel_admitted(1);
                    assert!(matches!(
                        queue.recv(),
                        Delivery::Command(Command::ListRdpPins)
                    ));
                    let (frame, op) = click(&mut ws.exchange, apply, None);
                    assert!(import_label(&frame, busy, size).is_some());
                    assert!(ws.send(Command::Interchange(op.unwrap())));
                    assert!(
                        matches!(queue.recv(),Delivery::Command(Command::Interchange(op)) if chosen(&op))
                    );
                    assert!(matches!(
                        ws.exchange.form.as_ref().unwrap().phase,
                        Phase::Writing(2)
                    ));
                    assert!(ws.exchange.action(Action::Apply).is_none());
                }
            }
        }
    }
    #[cfg(windows)]
    #[test]
    fn compact_import_address_sheet_preserves_selection_on_retry() {
        for (by_folder, by_name) in [(false, false), (true, false), (false, true), (true, true)] {
            address_sheet_retry(by_folder, by_name, false);
            if by_folder && by_name {
                address_sheet_retry(true, true, true);
            }
        }
    }
    #[cfg(windows)]
    fn address_sheet_retry(by_folder: bool, by_name: bool, rdp: bool) {
        use ptsr_model::{
            Command, Event,
            command_queue::{self, Delivery},
        };
        let host = "a-long-label-for-the-compact-session-list.another-long-label-for-the-same-host.example.invalid";
        for lang in [Language::En, Language::Ru] {
            let (sender, queue) = command_queue::channel(1);
            let (events, rx) = std::sync::mpsc::channel();
            let mut ws = crate::state::Workspace::new(sender, rx);
            ws.snapshot.settings.language = lang;
            let size = egui::vec2(433., 280.);
            let mut click = import_clicker(lang, size);
            ws.exchange.open(Direction::Import);
            ws.exchange.form.as_mut().unwrap().file =
                Selection::chosen(std::env::temp_dir().join("details.json"));
            let preview = click(
                &mut ws.exchange,
                lang.text("Предпросмотр файла", "Preview file"),
                None,
            )
            .1
            .unwrap();
            assert!(ws.send(Command::Interchange(preview)));
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::Interchange(Operation::Preview { request: 1, .. }))
            ));
            let title = |port| {
                if by_name {
                    format!(
                        "Same title in a long list of connections with an identical prefix and suffix number {port}"
                    )
                } else {
                    "Twin".to_owned()
                }
            };
            let combined = by_name && by_folder;
            let folder = |port| {
                format!(
                    "Office/{}/Region/Branch-{port}",
                    "SyntheticBranch/".repeat(4)
                )
            };
            let host = if by_name && !combined {
                "test.invalid"
            } else {
                host
            };
            let rows = [2201, 2202].map(|port| Row {
                name: title(port),
                host: host.into(),
                folder: if combined {
                    folder(port)
                } else if by_folder {
                    format!("Office/Region/Branch-{port}")
                } else {
                    String::new()
                },
                tags: if combined {
                    (1..=12).map(|i| format!("site-{port}-{i}")).collect()
                } else if by_folder {
                    vec!["site, alpha".into()]
                } else {
                    vec![]
                },
                protocol: if rdp { Protocol::Rdp } else { Protocol::Ssh },
                port: if rdp {
                    3389
                } else if by_folder || by_name {
                    22
                } else {
                    port
                },
                ..row("Twin")
            });
            events
                .send(Event::Interchange(ResultEvent::Preview {
                    request: 1,
                    rows: rows.into(),
                    folders: vec![],
                    folder_tags: Default::default(),
                    skipped: 0,
                }))
                .unwrap();
            ws.poll();
            let apply = lang.text("Импортировать выбранные", "Import selected");
            let back = lang.text("К списку", "Back to list");
            let busy = lang.text(
                "Служба занята. Повторите действие.",
                "Backend busy. Try again.",
            );
            for (index, port) in [2201, 2202].into_iter().enumerate() {
                let sheet = format!("{} #{}", lang.text("Адрес", "Address"), index + 1);
                let (list, op) = click(&mut ws.exchange, &sheet, None);
                assert!(op.is_none());
                if rdp {
                    assert!(import_label(&list, lang.text("Отмена", "Cancel"), size).is_some());
                    assert!(import_label(&list, apply, size).is_some());
                }
                if combined {
                    let fields = [
                        format!("qa@{host}:{}", if rdp { 3389 } else { 22 }),
                        format!("{}: {}", lang.text("Папка", "Folder"), folder(port)),
                        title(port),
                        format!("12. \"site-{port}-12\""),
                    ];
                    let (frame, op) = click(&mut ws.exchange, "@scroll", Some(&fields.join("\n")));
                    assert!(op.is_none() && import_label(&frame, apply, size).is_none());
                    if index == 1 {
                        assert!(import_label(&frame, busy, size).is_some());
                    }
                    if rdp {
                        let cancel = lang.text("Отмена", "Cancel");
                        let warning = lang.text(
                            "Разрешения на обмен текстом RDP не переносятся. Включите нужные направления в профиле: Правка → Взаимодействие → Обмен текстом.",
                            "RDP clipboard permissions are not imported. Choose directions in the profile: Edit → Experience → Text sharing.",
                        );
                        assert!(
                            import_label(&frame, warning, size).is_some(),
                            "missing RDP notice"
                        );
                        assert!(
                            import_label(&frame, cancel, size).is_some(),
                            "missing sheet cancel"
                        );
                        let heading = format!(
                            "{} · #{} · RDP",
                            lang.text("Адрес и метки", "Address and tags"),
                            index + 1
                        );
                        assert!(import_label(&frame, &heading, size).is_some());
                        if index == 1 {
                            assert!(
                                matches!(&ws.exchange.form.as_ref().unwrap().phase,Phase::Review(c) if c.selected==[true,false] && c.session_details==Some(1))
                            );
                            let op = click(&mut ws.exchange, cancel, None).1.unwrap();
                            assert!(ws.send(Command::Interchange(op)));
                            assert!(matches!(
                                queue.recv(),
                                Delivery::Command(Command::Interchange(Operation::Cancel {
                                    request: 1
                                }))
                            ));
                            assert!(!ws.exchange.opened());
                            break;
                        }
                    }
                    assert!(click(&mut ws.exchange, back, None).1.is_none());
                } else {
                    let (frame, op) = click(&mut ws.exchange, back, None);
                    assert!(op.is_none() && import_label(&frame, apply, size).is_none());
                    let endpoint =
                        format!("qa@{host}:{}", if by_folder || by_name { 22 } else { port });
                    if by_name {
                        let heading = format!(
                            "{} · #{} · SSH",
                            lang.text("Адрес и метки", "Address and tags"),
                            index + 1
                        );
                        assert!(import_label(&frame, &heading, size).is_some());
                        let name = title(port);
                        assert!(import_label(&frame,&name,size).is_some() && frame.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text==name && !t.galley.elided && t.galley.rows.len()>1)),"full name missing from address sheet");
                    }
                    if by_folder {
                        let folder = format!(
                            "{}: Office/Region/Branch-{port}",
                            lang.text("Папка", "Folder")
                        );
                        assert!(
                            import_label(&frame, &folder, size).is_some(),
                            "missing distinct import folder"
                        );
                        assert!(frame.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text==folder && !t.galley.elided)));
                    }
                    assert!(
                        import_label(&frame, &endpoint, size).is_some(),
                        "wrong address in detail sheet"
                    );
                    assert!(frame.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text==endpoint && !t.galley.elided && (by_name || t.galley.rows.len()>1))));
                    if index == 1 {
                        assert!(import_label(&frame, busy, size).is_some());
                    }
                }
                if index == 0 {
                    assert!(click(&mut ws.exchange, &title(port), None).1.is_none());
                    assert!(ws.send(Command::ListRdpPins));
                    let op = click(&mut ws.exchange, apply, None).1.unwrap();
                    assert!(
                        matches!(&op,Operation::Apply{request:1,selected,..} if selected==&[0])
                    );
                    assert!(!ws.send(Command::Interchange(op)));
                    assert!(matches!(
                        queue.recv(),
                        Delivery::Command(Command::ListRdpPins)
                    ));
                }
            }
            if rdp {
                assert!(!ws.exchange.opened());
                continue;
            }
            let Phase::Review(c) = &ws.exchange.form.as_ref().unwrap().phase else {
                panic!()
            };
            assert_eq!(c.selected, [true, false]);
            assert!(ws.send(Command::ListRdpPins));
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::ListRdpPins)
            ));
            let op = click(&mut ws.exchange, apply, None).1.unwrap();
            assert!(ws.send(Command::Interchange(op)));
            assert!(
                matches!(queue.recv(),Delivery::Command(Command::Interchange(Operation::Apply{request:1,selected,selected_folders})) if selected==[0] && selected_folders.is_empty())
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn compact_import_long_twins_keep_distinct_endpoints_after_busy() {
        use crate::state::Workspace;
        use ptsr_model::{
            Command, Event,
            command_queue::{self, Delivery},
        };
        let title =
            "Identical connection title with a long descriptive suffix repeated for both entries";
        for lang in [Language::En, Language::Ru] {
            let (sender, queue) = command_queue::channel(1);
            let (events, rx) = std::sync::mpsc::channel();
            let mut ws = Workspace::new(sender, rx);
            ws.snapshot.settings.language = lang;
            let size = egui::vec2(433., 280.);
            let mut click = import_clicker(lang, size);
            ws.exchange.open(Direction::Import);
            ws.exchange.form.as_mut().unwrap().file =
                Selection::chosen(std::env::temp_dir().join("narrow.json"));
            let preview = click(
                &mut ws.exchange,
                lang.text("Предпросмотр файла", "Preview file"),
                None,
            )
            .1
            .unwrap();
            assert!(ws.send(Command::Interchange(preview)));
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::Interchange(Operation::Preview { request: 1, .. }))
            ));
            let rows = [2201, 2202].map(|port| Row {
                host: "edge.internal.invalid".into(),
                folder: String::new(),
                port,
                ..row(title)
            });
            events
                .send(Event::Interchange(ResultEvent::Preview {
                    request: 1,
                    rows: rows.into(),
                    folders: vec![],
                    folder_tags: Default::default(),
                    skipped: 0,
                }))
                .unwrap();
            ws.poll();
            let label = |port| format!("{title}\nSSH   qa@edge.internal.invalid:{port}   ");
            let apply = lang.text("Импортировать выбранные", "Import selected");
            assert!(click(&mut ws.exchange, &label(2201), None).1.is_none());
            assert!(ws.send(Command::ListRdpPins));
            let op = click(&mut ws.exchange, apply, None).1.unwrap();
            assert!(matches!(&op,Operation::Apply{request:1,selected,..} if selected==&[0]));
            assert!(!ws.send(Command::Interchange(op)));
            for port in [2201, 2202] {
                let (frame, op) = click(&mut ws.exchange, &label(port), None);
                assert!(op.is_none());
                assert!(
                    import_label(
                        &frame,
                        lang.text(
                            "Служба занята. Повторите действие.",
                            "Backend busy. Try again."
                        ),
                        size
                    )
                    .is_some()
                );
            }
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::ListRdpPins)
            ));
            let op = click(&mut ws.exchange, apply, None).1.unwrap();
            assert!(ws.send(Command::Interchange(op)));
            assert!(
                matches!(queue.recv(),Delivery::Command(Command::Interchange(Operation::Apply{request:1,selected,selected_folders})) if selected==[1] && selected_folders.is_empty())
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn compact_import_same_name_retry_selects_by_address() {
        for lang in [Language::En, Language::Ru] {
            let path = std::env::temp_dir().join("twins.json");
            retry_mixed(lang, path.clone(), true, |op| {
                assert!(
                    matches!(op,Operation::Preview{request:1,path:p,format:Source::NativeJson} if path==p)
                );
                let twin = |host: &str| Row {
                    host: host.into(),
                    folder: String::new(),
                    ..row("Twin")
                };
                ResultEvent::Preview {
                    request: 1,
                    rows: vec![twin("first.invalid"), twin("other.invalid")],
                    folders: vec!["North".into(), "South".into()],
                    folder_tags: [("North".into(), vec!["remote".into()])].into(),
                    skipped: 0,
                }
            });
        }
    }

    #[cfg(windows)]
    fn retry_mixed(
        lang: Language,
        path: PathBuf,
        twins: bool,
        preview: impl FnOnce(Operation) -> ResultEvent,
    ) -> Operation {
        use crate::state::Workspace;
        use ptsr_model::{
            Command, Event,
            command_queue::{self, Delivery},
        };
        let (tx, queue) = command_queue::channel(1);
        let (events, rx) = std::sync::mpsc::channel();
        let mut ws = Workspace::new(tx, rx);
        ws.snapshot.settings.language = lang;
        let size = egui::vec2(650., 420.);
        let mut click = import_clicker(lang, size);
        ws.exchange.open(Direction::Import);
        ws.exchange.form.as_mut().unwrap().file = Selection::chosen(path);
        let op = click(
            &mut ws.exchange,
            lang.text("Предпросмотр файла", "Preview file"),
            None,
        )
        .1
        .unwrap();
        assert!(ws.send(Command::Interchange(op)));
        let Delivery::Command(Command::Interchange(op)) = queue.recv() else {
            panic!()
        };
        let (first_name, second_name, first_label, second_label) = if twins {
            (
                "Twin",
                "Twin",
                "Twin\nSSH   qa@first.invalid:22   ",
                "Twin\nSSH   qa@other.invalid:22   ",
            )
        } else {
            ("Old", "New", "Old", "New")
        };
        let reply = preview(op);
        assert!(
            matches!(&reply, ResultEvent::Preview {request:1,rows,folders,skipped:0,..} if rows.len()==2 && rows[0].name==first_name && rows[1].name==second_name && folders==&["North","South"])
        );
        events.send(Event::Interchange(reply)).unwrap();
        ws.poll();
        let apply = lang.text("Импортировать выбранные", "Import selected");
        for name in [
            first_label,
            lang.text("Папки: 0/2", "Folders: 0/2"),
            "South",
        ] {
            assert!(click(&mut ws.exchange, name, None).1.is_none());
        }
        assert!(ws.send(Command::ListRdpPins));
        let first = click(&mut ws.exchange, apply, None).1.unwrap();
        assert!(
            matches!(&first,Operation::Apply{request:1,selected,selected_folders} if selected==&[0] && selected_folders==&[1])
        );
        assert!(!ws.send(Command::Interchange(first)));
        let (frame, op) = click(&mut ws.exchange, "South", None);
        assert!(
            op.is_none()
                && import_label(
                    &frame,
                    lang.text(
                        "Служба занята. Повторите действие.",
                        "Backend busy. Try again."
                    ),
                    size
                )
                .is_some()
        );
        for name in [
            "North",
            lang.text("Подключения: 1/2", "Sessions: 1/2"),
            first_label,
            second_label,
        ] {
            assert!(click(&mut ws.exchange, name, None).1.is_none());
        }
        assert!(matches!(
            queue.recv(),
            Delivery::Command(Command::ListRdpPins)
        ));
        let (_, op) = click(&mut ws.exchange, apply, None);
        assert!(ws.send(Command::Interchange(op.unwrap())));
        assert!(matches!(
            ws.exchange.form.as_ref().unwrap().phase,
            Phase::Writing(1)
        ));
        let Delivery::Command(Command::Interchange(op)) = queue.recv() else {
            panic!()
        };
        assert!(
            matches!(&op,Operation::Apply{request:1,selected,selected_folders} if selected==&[1] && selected_folders==&[0]),
            "mixed retry used stale choices"
        );
        op
    }
    #[cfg(windows)]
    fn mixed_keyboard(lang: Language, cancel: bool) {
        use crate::state::Workspace;
        use ptsr_model::{
            Command,
            command_queue::{self, Delivery},
        };
        let (tx, queue) = command_queue::channel(1);
        let (_events, rx) = std::sync::mpsc::channel();
        let mut ws = Workspace::new(tx, rx);
        ws.snapshot.settings.language = lang;
        let size = egui::vec2(433., 280.);
        ws.exchange.open(Direction::Import);
        let op = ws
            .exchange
            .action(Action::Start(std::env::temp_dir().join("mixed-rdp.json")));
        assert!(matches!(op, Some(Operation::Preview { request: 1, .. })));
        let mut rdp = row("Remote");
        rdp.protocol = Protocol::Rdp;
        rdp.port = 3389;
        ws.exchange.receive(ResultEvent::Preview {
            request: 1,
            rows: vec![row("Shell"), rdp],
            folders: vec!["North".into(), "South".into()],
            folder_tags: [
                ("North".into(), vec!["blue".into()]),
                ("South".into(), vec!["red".into()]),
            ]
            .into(),
            skipped: 0,
        });
        let mut click = import_clicker(lang, size);
        let apply = lang.text("Импортировать выбранные", "Import selected");
        let close = lang.text("Отмена", "Cancel");
        let busy = lang.text(
            "Служба занята. Повторите действие.",
            "Backend busy. Try again.",
        );
        for name in ["Remote", lang.text("Папки: 0/2", "Folders: 0/2"), "North"] {
            assert!(click(&mut ws.exchange, name, None).1.is_none());
        }
        assert!(ws.send(Command::ListRdpPins));
        let op = click(&mut ws.exchange, apply, None).1.unwrap();
        assert!(
            matches!(&op,Operation::Apply{request:1,selected,selected_folders} if selected==&[1] && selected_folders==&[0])
        );
        assert!(!ws.send(Command::Interchange(op)));
        let (out, op) = click(&mut ws.exchange, "North", None);
        assert!(op.is_none());
        for name in [
            busy,
            apply,
            close,
            lang.text(
                "Метки существующих папок не изменятся.",
                "Existing folders keep their tags.",
            ),
            lang.text("Метки: [\"blue\"]", "Tags: [\"blue\"]"),
        ] {
            assert!(import_label(&out, name, size).is_some(), "missing {name}");
        }
        assert!(click(&mut ws.exchange, "South", None).1.is_none());
        assert!(matches!(
            queue.recv(),
            Delivery::Command(Command::ListRdpPins)
        ));
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut time = 0.;
        let mut step = |events| {
            time += 0.1;
            let mut op = None;
            let out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |_| {
                    if let Some(action) = ws.exchange.ui(&ctx, lang) {
                        assert!(op.replace(action).is_none());
                    }
                },
            );
            (out, op)
        };
        let key = |key, pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        for _ in 0..4 {
            assert!(step(vec![]).1.is_none());
        }
        let target = if cancel { close } else { apply };
        let mut reached = false;
        for _ in 0..20 {
            assert!(step(vec![key(egui::Key::Tab, true)]).1.is_none());
            let (out, op) = step(vec![key(egui::Key::Tab, false)]);
            assert!(op.is_none());
            let tree = out.platform_output.accesskit_update.as_ref().unwrap();
            if tree.nodes.iter().any(|(id, node)| {
                *id == tree.focus
                    && node.label() == Some(target)
                    && node.role() == egui::accesskit::Role::Button
                    && !node.is_disabled()
            }) {
                assert!(import_label(&out, target, size).is_some());
                assert!(import_label(&out, busy, size).is_some());
                reached = true;
                break;
            }
        }
        assert!(reached, "Tab missed {target}");
        let op = step(vec![key(egui::Key::Enter, true)])
            .1
            .expect("Enter did not activate focused action");
        assert!(ws.send(Command::Interchange(op)));
        let Delivery::Command(Command::Interchange(actual)) = queue.recv() else {
            panic!()
        };
        if cancel {
            assert!(matches!(actual, Operation::Cancel { request: 1 }) && !ws.exchange.opened());
        } else {
            assert!(
                matches!(actual,Operation::Apply{request:1,selected,selected_folders} if selected==[1] && selected_folders==[1]),
                "keyboard changed folder mask"
            );
        }
    }
    #[cfg(windows)]
    fn review_reverse_navigation(lang: Language, cancel: bool) {
        use crate::state::Workspace;
        use egui::{Key, Modifiers};
        use ptsr_model::{
            Command,
            command_queue::{self, Delivery},
        };
        let (tx, q) = command_queue::channel(1);
        let (_events, rx) = std::sync::mpsc::channel();
        let mut ws = Workspace::new(tx, rx);
        ws.snapshot.settings.language = lang;
        let size = egui::vec2(433., 280.);
        let x = &mut ws.exchange;
        x.open(Direction::Import);
        assert!(matches!(
            x.action(Action::Start("anonymous.json".into())),
            Some(Operation::Preview { request: 1, .. })
        ));
        let mut rdp = row("Remote");
        rdp.protocol = Protocol::Rdp;
        rdp.port = 3389;
        x.receive(ResultEvent::Preview {
            request: 1,
            rows: vec![row("Shell"), rdp],
            folders: vec!["Lab".into(), "Lab/Lab".into()],
            folder_tags: [("Lab".into(), vec!["red".into()])].into(),
            skipped: 0,
        });
        let mut click = import_clicker(lang, size);
        let apply = lang.text("Импортировать выбранные", "Import selected");
        assert!(click(x, "Remote", None).1.is_none());
        let op = click(x, apply, None).1.unwrap();
        assert!(ws.send(Command::ListRdpPins));
        assert!(!ws.send(Command::Interchange(op)));
        let x = &mut ws.exchange;
        assert!(
            click(x, lang.text("Адрес #2", "Address #2"), None)
                .1
                .is_none()
        );
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut t = 0.;
        let mut step = |x: &mut Exchange, key: Option<(Key, bool)>| {
            t += 0.1;
            let mut op = None;
            let modifiers = if matches!(key, Some((Key::Tab, _))) {
                Modifiers::SHIFT
            } else {
                Modifiers::NONE
            };
            let events = key
                .into_iter()
                .map(|(key, pressed)| egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers,
                })
                .collect();
            let out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    time: Some(t),
                    events,
                    modifiers,
                    ..Default::default()
                },
                |_| {
                    if let Some(action) = x.ui(&ctx, lang) {
                        assert!(op.replace(action).is_none());
                    }
                },
            );
            (out, op)
        };
        let back = lang.text("К списку", "Back to list");
        let close = lang.text("Отмена", "Cancel");
        let busy = lang.text(
            "Служба занята. Повторите действие.",
            "Backend busy. Try again.",
        );
        for _ in 0..4 {
            assert!(step(x, None).1.is_none());
        }
        for target in [if cancel { close } else { back }, apply] {
            let mut found = false;
            for _ in 0..20 {
                assert!(step(x, Some((Key::Tab, true))).1.is_none());
                let (out, op) = step(x, Some((Key::Tab, false)));
                assert!(op.is_none());
                let tree = out.platform_output.accesskit_update.as_ref().unwrap();
                if tree.nodes.iter().any(|(id, n)| {
                    *id == tree.focus
                        && n.role() == egui::accesskit::Role::Button
                        && n.label() == Some(target)
                        && !n.is_disabled()
                }) {
                    assert!(
                        import_label(&out, target, size).is_some()
                            && import_label(&out, busy, size).is_some()
                    );
                    found = true;
                    break;
                }
            }
            assert!(found, "reverse navigation missed {target}");
            let (_, op) = step(x, Some((Key::Space, true)));
            if target == back {
                assert!(
                    op.is_none()
                        && matches!(&x.form.as_ref().unwrap().phase,Phase::Review(c) if c.session_details.is_none() && c.selected==[false,true]),
                    "Space did not return to list"
                );
                let (out, op) = step(x, Some((Key::Space, false)));
                assert!(
                    op.is_none()
                        && import_label(&out, apply, size).is_some()
                        && import_label(&out, back, size).is_none()
                );
            } else {
                let op = op.expect("Space did not activate focused button");
                assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
                assert!(ws.send(Command::Interchange(op)));
                let Delivery::Command(Command::Interchange(actual)) = q.recv() else {
                    panic!()
                };
                if cancel {
                    assert!(matches!(actual, Operation::Cancel { request: 1 }));
                } else {
                    assert!(
                        matches!(actual,Operation::Apply{request:1,selected,selected_folders} if selected==[1] && selected_folders.is_empty())
                    );
                }
                return;
            }
        }
        panic!("no final action");
    }
    #[cfg(windows)]
    fn review_scale(lang: Language, mouse: bool) {
        use crate::state::Workspace;
        use egui::{Event, Key, Modifiers};
        use ptsr_model::{
            Command,
            command_queue::{self, Delivery},
        };
        let (tx, q) = command_queue::channel(1);
        let (_events, rx) = std::sync::mpsc::channel();
        let mut ws = Workspace::new(tx, rx);
        ws.snapshot.settings.language = lang;
        let size = egui::vec2(433., 280.);
        let x = &mut ws.exchange;
        x.open(Direction::Import);
        assert!(matches!(
            x.action(Action::Start("anonymous.json".into())),
            Some(Operation::Preview { request: 1, .. })
        ));
        let mut rdp = row("Remote");
        rdp.protocol = Protocol::Rdp;
        rdp.port = 3389;
        x.receive(ResultEvent::Preview {
            request: 1,
            rows: vec![row("Shell"), rdp],
            folders: vec!["Lab".into(), "Lab/Lab".into()],
            folder_tags: [("Lab".into(), vec!["red".into()])].into(),
            skipped: 0,
        });
        let mut click = import_clicker(lang, size);
        let apply = lang.text("Импортировать выбранные", "Import selected");
        assert!(click(x, "Remote", None).1.is_none());
        let op = click(x, apply, None).1.unwrap();
        assert!(ws.send(Command::ListRdpPins));
        assert!(!ws.send(Command::Interchange(op)));
        let x = &mut ws.exchange;
        assert!(
            click(x, lang.text("Адрес #2", "Address #2"), None)
                .1
                .is_none()
        );
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut t = 0.;
        let scale = std::cell::Cell::new(if mouse { 1. } else { 1.5 });
        let mut step = |events: Vec<Event>| {
            t += 0.1;
            let mut op = None;
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                time: Some(t),
                events,
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(scale.get());
            let out = ctx.run_ui(input, |_| {
                if let Some(action) = x.ui(&ctx, lang) {
                    assert!(op.replace(action).is_none(), "duplicate in relayout");
                }
            });
            assert_eq!(out.pixels_per_point, scale.get());
            (out, op)
        };
        let back = lang.text("К списку", "Back to list");
        let close = lang.text("Отмена", "Cancel");
        let busy = lang.text(
            "Служба занята. Повторите действие.",
            "Backend busy. Try again.",
        );
        let key = |key, pressed| {
            vec![Event::Key {
                key,
                physical_key: Some(key),
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]
        };
        let pointer = |pos, pressed| {
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    pressed,
                    button: egui::PointerButton::Primary,
                    modifiers: Modifiers::NONE,
                },
            ]
        };
        let focus = |out: &egui::FullOutput, name: &str| {
            let tree = out.platform_output.accesskit_update.as_ref().unwrap();
            tree.nodes
                .iter()
                .any(|(id, n)| *id == tree.focus && !n.is_disabled() && n.label() == Some(name))
        };
        for _ in 0..4 {
            assert!(step(vec![]).1.is_none());
        }
        if mouse {
            let pos = import_label(&step(vec![]).0, back, size).unwrap();
            for events in [
                vec![Event::PointerMoved(pos)],
                pointer(pos, true),
                pointer(pos, false),
            ] {
                assert!(step(events).1.is_none());
            }
        } else {
            let mut found = false;
            for _ in 0..20 {
                assert!(step(key(Key::Tab, true)).1.is_none());
                let (out, op) = step(key(Key::Tab, false));
                assert!(op.is_none());
                if focus(&out, back) {
                    found = true;
                    break;
                }
            }
            assert!(found);
            assert!(step(key(Key::Space, true)).1.is_none());
        }
        scale.set(if mouse { 1.5 } else { 1. });
        let (out, op) = step(if mouse {
            vec![]
        } else {
            key(Key::Space, false)
        });
        assert!(op.is_none());
        for text in [apply, close, busy] {
            assert!(
                import_label(&out, text, size).is_some(),
                "missing after scale: {text}"
            );
        }
        assert!(import_label(&out, back, size).is_none());
        println!(
            "mouse={mouse} scale={} passes={}",
            scale.get(),
            out.platform_output.num_completed_passes
        );
        for text in [
            lang.text("Снять выбор", "Clear selection"),
            lang.text("Папки: 0/2", "Folders: 0/2"),
        ] {
            for _ in 0..3 {
                assert!(step(vec![]).1.is_none());
            }
            let pos = import_label(&step(vec![]).0, text, size).unwrap();
            for events in [
                vec![Event::PointerMoved(pos)],
                pointer(pos, true),
                pointer(pos, false),
            ] {
                assert!(step(events).1.is_none());
            }
        }
        let mut seen = Vec::new();
        for _ in 0..24 {
            assert!(step(key(Key::Tab, true)).1.is_none());
            let (out, op) = step(key(Key::Tab, false));
            assert!(op.is_none());
            for path in ["Lab", "Lab/Lab"] {
                if focus(&out, path) {
                    assert!(import_label(&out, path, size).is_some());
                    seen.push(path);
                }
            }
            if seen.last() == Some(&"Lab/Lab") {
                break;
            }
        }
        assert_eq!(seen, ["Lab", "Lab/Lab"]);
        assert!(step(key(Key::Space, true)).1.is_none());
        let (out, op) = step(key(Key::Space, false));
        assert!(op.is_none() && focus(&out, "Lab/Lab"));
        assert!(import_label(&out, lang.text("Папки: 1/2", "Folders: 1/2"), size).is_some());
        let pos = import_label(&out, apply, size).unwrap();
        assert!(step(vec![Event::PointerMoved(pos)]).1.is_none());
        assert!(step(pointer(pos, true)).1.is_none());
        let (_, action) = step(pointer(pos, false));
        let action = action.unwrap();
        for _ in 0..3 {
            assert!(step(vec![]).1.is_none());
        }
        assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
        assert!(ws.send(Command::Interchange(action)));
        let Delivery::Command(Command::Interchange(actual)) = q.recv() else {
            panic!()
        };
        assert!(
            matches!(actual,Operation::Apply{request:1,selected,selected_folders} if selected.is_empty() && selected_folders==[1]),
            "folder-only target"
        );
    }
    #[cfg(windows)]
    #[test]
    fn compact_import_mixed_retry_replaces_both_masks_after_busy() {
        for lang in [Language::En, Language::Ru] {
            for cancel in [false, true] {
                mixed_keyboard(lang, cancel);
                review_reverse_navigation(lang, cancel);
                review_scale(lang, cancel);
            }
            let path = std::env::temp_dir().join("mixed.json");
            retry_mixed(lang, path.clone(), false, |op| {
                assert!(
                    matches!(op,Operation::Preview{request:1,path:p,format:Source::NativeJson} if p==path)
                );
                ResultEvent::Preview {
                    request: 1,
                    rows: vec![row("Old"), row("New")],
                    folders: vec!["North".into(), "South".into()],
                    folder_tags: Default::default(),
                    skipped: 0,
                }
            });
        }
    }
    #[cfg(windows)]
    #[test]
    fn compact_import_retries_cancel_only_on_explicit_click_after_busy() {
        use crate::state::Workspace;
        use ptsr_model::{
            Command, Event,
            command_queue::{self, Delivery},
        };
        for lang in [Language::Ru, Language::En] {
            let (tx, queue) = command_queue::channel(1);
            let (events, rx) = std::sync::mpsc::channel();
            let mut ws = Workspace::new(tx, rx);
            ws.snapshot.settings.language = lang;
            let size = egui::vec2(433., 280.);
            let mut click = import_clicker(lang, size);
            let preview = lang.text("Предпросмотр файла", "Preview file");
            let cancel = lang.text("Отмена", "Cancel");
            let busy = lang.text(
                "Служба занята. Нажмите «Отмена» ещё раз.",
                "Backend busy. Press Cancel again.",
            );
            let start = |ws: &mut Workspace, file: &str| {
                ws.exchange.open(Direction::Import);
                let f = ws.exchange.form.as_mut().unwrap();
                assert!(
                    !f.protected
                        && f.file.path().is_none()
                        && f.error.is_none()
                        && f.preview_issue.is_none()
                );
                let path = std::env::temp_dir().join(file);
                f.file = Selection::chosen(path.clone());
                path
            };
            let first = start(&mut ws, "partial.ptsr");
            ws.exchange.form.as_mut().unwrap().protected = true;
            let op = click(&mut ws.exchange, preview, None).1.unwrap();
            assert!(ws.send(Command::Interchange(op)));
            assert!(
                matches!(queue.recv(),Delivery::Command(Command::Interchange(Operation::Preview{request:1,path,format:Source::LocalProtected})) if path==first)
            );
            assert!(ws.send(Command::ListRdpPins));
            for attempt in 0..2 {
                let (frame, op) = click(&mut ws.exchange, cancel, None);
                if attempt == 1 {
                    assert!(import_label(&frame, busy, size).is_some());
                }
                assert!(matches!(op, Some(Operation::Cancel { request: 1 })));
                assert!(!ws.send(Command::Interchange(op.unwrap())));
                assert!(ws.exchange.opened(), "busy dismissed the preview");
                events
                    .send(Event::Interchange(ResultEvent::Preview {
                        request: 1,
                        rows: vec![row("old")],
                        folders: vec![],
                        folder_tags: Default::default(),
                        skipped: 0,
                    }))
                    .unwrap();
                ws.poll();
                assert!(ws.exchange.action(Action::Apply).is_none());
            }
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::ListRdpPins)
            ));
            let (frame, op) = click(&mut ws.exchange, cancel, None);
            assert!(import_label(&frame, busy, size).is_some());
            assert!(ws.send(Command::Interchange(op.unwrap())));
            assert!(!ws.exchange.opened(), "accepted cancel kept the preview");
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::Interchange(Operation::Cancel { request: 1 }))
            ));
            let second = start(&mut ws, "fresh.json");
            let (frame, op) = click(&mut ws.exchange, preview, None);
            assert!(import_label(&frame, busy, size).is_none());
            assert!(ws.send(Command::Interchange(op.unwrap())));
            assert!(
                matches!(queue.recv(),Delivery::Command(Command::Interchange(Operation::Preview{request:2,path,format:Source::NativeJson})) if path==second)
            );
            for (request, name) in [(1, "old"), (2, "fresh")] {
                events
                    .send(Event::Interchange(ResultEvent::Preview {
                        request,
                        rows: vec![row(name)],
                        folders: vec![],
                        folder_tags: Default::default(),
                        skipped: 0,
                    }))
                    .unwrap();
                ws.poll();
                if request == 1 {
                    assert!(matches!(
                        ws.exchange.form.as_ref().unwrap().phase,
                        Phase::Loading(2)
                    ));
                }
            }
            assert!(
                matches!(&ws.exchange.form.as_ref().unwrap().phase, Phase::Review(c) if c.request==2 && c.rows.len()==1 && c.rows[0].name=="fresh")
            );
            assert!(ws.send(Command::ListRdpPins));
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::ListRdpPins)
            ));
        }
    }
    #[cfg(windows)]
    #[test]
    fn compact_import_keeps_failure_retry_and_cancel_reachable() {
        for lang in [Language::En, Language::Ru] {
            let mut x = Exchange::default();
            x.open(Direction::Import);
            let mut click = import_clicker(lang, egui::vec2(433., 280.));
            x.form.as_mut().unwrap().protected = true;
            let file = std::env::temp_dir().join("synthetic.ptsr");
            x.form.as_mut().unwrap().file = Selection::chosen(file.clone());
            let preview = lang.text("Предпросмотр файла", "Preview file");
            let mut warning = None;
            for (id, why, message) in [
                (
                    1,
                    PreviewIssue::ProtectedCopy,
                    lang.text(
                        "Проверьте целостность копии и доступ к хранилищу ОС.",
                        "Check the copy for damage and verify access to OS storage.",
                    ),
                ),
                (
                    2,
                    PreviewIssue::StorageUnavailable,
                    lang.text(
                        "Защищённое хранилище ОС недоступно.",
                        "Protected OS storage is unavailable.",
                    ),
                ),
            ] {
                let (_, op) = click(&mut x, preview, warning);
                assert!(
                    matches!(op,Some(Operation::Preview{request,path,format:Source::LocalProtected}) if request==id && path==file)
                );
                x.receive(ResultEvent::Rejected {
                    request: id,
                    message: "irrelevant".into(),
                    preview_issue: Some(why),
                });
                assert!(x.action(Action::Apply).is_none());
                warning = Some(message);
            }
            assert!(
                click(&mut x, lang.text("Отмена", "Cancel"), warning)
                    .1
                    .is_none()
            );
            assert!(!x.opened());
            x.open(Direction::Import);
            let size = egui::vec2(433., 280.);
            let form = x.form.as_ref().unwrap();
            assert!(
                !form.protected && form.source == Source::NativeJson && form.file.path().is_none()
            );
            assert!(form.error.is_none() && form.preview_issue.is_none());
            let (empty, op) = click(&mut x, preview, None);
            assert!(op.is_none());
            for previous in [
                warning.unwrap(),
                lang.text("Ошибка импорта", "Import failed"),
            ] {
                assert!(import_label(&empty, previous, size).is_none());
            }
            let chosen = std::env::temp_dir().join("other.json");
            x.form.as_mut().unwrap().file = Selection::chosen(chosen.clone());
            assert!(
                matches!(click(&mut x,preview,None).1,Some(Operation::Preview{request:3,path,format:Source::NativeJson}) if path==chosen)
            );
            x.receive(ResultEvent::Rejected {
                request: 2,
                message: "late".into(),
                preview_issue: Some(PreviewIssue::ProtectedCopy),
            });
            assert!(
                matches!(x.form.as_ref().unwrap().phase, Phase::Loading(3)),
                "late failure consumed new selection"
            );
            let cancel = lang.text("Отмена", "Cancel");
            let (out, op) = click(&mut x, cancel, None);
            assert!(
                import_label(
                    &out,
                    lang.text("Чтение выбранного файла…", "Reading the selected file…"),
                    size
                )
                .is_some()
            );
            assert!(matches!(op, Some(Operation::Cancel { request: 3 })));
            x.cancel_admitted(2);
            assert!(x.opened());
            x.receive(ResultEvent::Preview {
                request: 3,
                rows: vec![row("late")],
                folders: vec![],
                folder_tags: Default::default(),
                skipped: 0,
            });
            let (pending, again) = click(&mut x, cancel, None);
            assert!(
                import_label(
                    &pending,
                    lang.text(
                        "Служба занята. Нажмите «Отмена» ещё раз.",
                        "Backend busy. Press Cancel again."
                    ),
                    size
                )
                .is_some()
            );
            assert!(matches!(again, Some(Operation::Cancel { request: 3 })));
            assert!(x.action(Action::Apply).is_none());
            x.cancel_admitted(3);
            assert!(!x.opened());
        }
    }
    #[cfg(windows)]
    #[test]
    fn changing_preview_format_drops_the_old_warning_and_file_in_the_click_frame() {
        for lang in [Language::En, Language::Ru] {
            let mut x = Exchange::default();
            x.open(Direction::Import);
            let mut click = import_clicker(lang, egui::vec2(650., 420.));
            let toggle = lang.text("Защищённая копия PTSR", "Protected copy (PTSR)");
            let preview = lang.text("Предпросмотр файла", "Preview file");
            let storage = lang.text(
                "Защищённое хранилище ОС недоступно.",
                "Protected OS storage is unavailable.",
            );
            let access = lang.text(
                "Не удалось прочитать файл. Проверьте путь и права доступа.",
                "Cannot read the file. Check its location and permissions.",
            );
            let failure = |request, issue| ResultEvent::Rejected {
                request,
                message: "synthetic fallback".into(),
                preview_issue: Some(issue),
            };
            assert!(click(&mut x, toggle, None).1.is_none());
            for (n, format, issue, warning) in [
                (
                    1,
                    Source::LocalProtected,
                    PreviewIssue::StorageUnavailable,
                    storage,
                ),
                (2, Source::NativeJson, PreviewIssue::FileAccess, access),
                (
                    3,
                    Source::LocalProtected,
                    PreviewIssue::StorageUnavailable,
                    storage,
                ),
            ] {
                let file = std::env::temp_dir().join(format!("synthetic-{n}.ptsr"));
                x.form.as_mut().unwrap().file = Selection::chosen(file.clone());
                let (_, op) = click(&mut x, preview, None);
                assert!(
                    matches!(op,Some(Operation::Preview{request,path, format: f}) if request==n && path==file && f==format)
                );
                x.receive(failure(n - 1, PreviewIssue::Busy));
                assert!(matches!(x.form.as_ref().unwrap().phase,Phase::Loading(i) if i==n));
                x.receive(failure(n, issue));
                assert!(x.action(Action::Apply).is_none());
                let (out, op) = click(&mut x, toggle, Some(warning));
                assert!(op.is_none());
                let f = x.form.as_ref().unwrap();
                assert_eq!(f.protected, format != Source::LocalProtected);
                assert!(f.file.path().is_none() && f.error.is_none() && f.preview_issue.is_none());
                assert!(
                    import_label(&out, warning, egui::vec2(650., 420.)).is_none(),
                    "old warning on changed format"
                );
                x.receive(failure(n, issue));
                let (after, op) = click(&mut x, preview, None);
                assert!(
                    op.is_none() && import_label(&after, warning, egui::vec2(650., 420.)).is_none()
                );
            }
        }
    }
    #[test]
    fn protected_preview_busy_is_not_a_damaged_copy() {
        use ptsr_model::{
            Command,
            command_queue::{Delivery, channel},
        };
        for lang in [Language::Ru, Language::En] {
            let (tx, queue) = channel(1);
            let (_events, rx) = std::sync::mpsc::channel();
            let mut ws = crate::state::Workspace::new(tx, rx);
            ws.snapshot.settings.language = lang;
            ws.exchange.open(Direction::Import);
            ws.exchange.form.as_mut().unwrap().protected = true;
            assert!(ws.send(Command::ListRdpPins));
            let op = ws
                .exchange
                .action(Action::Start("synthetic.ptsr".into()))
                .unwrap();
            assert!(!ws.send(Command::Interchange(op)));
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::ListRdpPins)
            ));
            let ctx = egui::Context::default();
            let mut draw = || {
                ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(650., 420.),
                        )),
                        ..Default::default()
                    },
                    |_| assert!(ws.exchange.ui(&ctx, lang).is_none()),
                )
            };
            for _ in 0..3 {
                let _ = draw();
            }
            let out = draw();
            let text = |label: &str| {
                out.shapes
                    .iter()
                    .any(|s| matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text==label))
            };
            assert!(text(lang.text(
                "Служба занята. Повторите действие.",
                "Backend busy. Try again."
            )));
            assert!(
                !text(lang.text(
                    "Проверьте целостность копии и доступ к хранилищу ОС.",
                    "Check the copy for damage and verify access to OS storage."
                )),
                "busy is not corruption"
            );
            assert!(ws.exchange.form.as_ref().unwrap().protected);
            assert!(ws.exchange.action(Action::Apply).is_none());
        }
    }
    #[test]
    fn protected_preview_typed_diagnostics_and_retry_are_isolated() {
        for lang in [Language::Ru, Language::En] {
            let mut x = Exchange::default();
            x.open(Direction::Import);
            x.form.as_mut().unwrap().protected = true;
            let ctx = egui::Context::default();
            let cases = [
                (
                    PreviewIssue::FileAccess,
                    lang.text(
                        "Не удалось прочитать файл. Проверьте путь и права доступа.",
                        "Cannot read the file. Check its location and permissions.",
                    ),
                ),
                (
                    PreviewIssue::StorageUnavailable,
                    lang.text(
                        "Защищённое хранилище ОС недоступно.",
                        "Protected OS storage is unavailable.",
                    ),
                ),
                (
                    PreviewIssue::Busy,
                    lang.text(
                        "Предпросмотр занят. Повторите позже.",
                        "Preview busy. Try again later.",
                    ),
                ),
                (
                    PreviewIssue::ProtectedCopy,
                    lang.text(
                        "Проверьте целостность копии и доступ к хранилищу ОС.",
                        "Check the copy for damage and verify access to OS storage.",
                    ),
                ),
            ];
            for (issue, expected) in cases {
                let Some(Operation::Preview {
                    request,
                    format: Source::LocalProtected,
                    ..
                }) = x.action(Action::Start("synthetic.ptsr".into()))
                else {
                    panic!()
                };
                let rejected = |id, why| ResultEvent::Rejected {
                    request: id,
                    message: "synthetic fallback".into(),
                    preview_issue: Some(why),
                };
                x.receive(rejected(request - 1, PreviewIssue::StorageUnavailable));
                assert!(x.form.as_ref().unwrap().error.is_none());
                x.receive(rejected(request, issue));
                x.receive(rejected(request, PreviewIssue::FileAccess));
                assert!(x.action(Action::Apply).is_none());
                let mut draw = || {
                    ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(650., 420.),
                            )),
                            ..Default::default()
                        },
                        |_| assert!(x.ui(&ctx, lang).is_none()),
                    )
                };
                for _ in 0..3 {
                    let _ = draw();
                }
                let out = draw();
                let labels: Vec<_> = out
                    .shapes
                    .iter()
                    .filter_map(|s| {
                        let egui::Shape::Text(t) = &s.shape else {
                            return None;
                        };
                        let text = t.galley.job.text.as_str();
                        assert_ne!(text, "synthetic fallback");
                        if !cases.iter().any(|(_, label)| *label == text) {
                            return None;
                        }
                        let rect = egui::Rect::from_min_size(t.pos, t.galley.size());
                        assert!(
                            s.clip_rect.contains_rect(rect)
                                && egui::Rect::from_min_size(
                                    egui::Pos2::ZERO,
                                    egui::vec2(650., 420.)
                                )
                                .contains_rect(rect)
                        );
                        Some(text)
                    })
                    .collect();
                assert_eq!(labels, [expected]);
            }
        }
    }
    #[cfg(windows)]
    #[test]
    fn portable_copy_requires_fresh_matching_input_after_busy() {
        use crate::{forms::Secret, state::Workspace};
        use ptsr_model::{
            Command,
            command_queue::{self, Delivery},
        };
        let phrase = "sample portable phrase";
        for lang in [Language::En, Language::Ru] {
            for dir in [Direction::Export, Direction::Import] {
                let size = egui::vec2(433., 280.);
                let mut click = import_clicker(lang, size);
                let (tx, q) = command_queue::channel(1);
                let (_events, rx) = std::sync::mpsc::channel();
                let mut ws = Workspace::new(tx, rx);
                ws.snapshot.settings.language = lang;
                ws.exchange.open(dir);
                let toggle = lang.text("С паролем", "Passphrase");
                let next = lang.text("Далее", "Continue");
                let submit = if dir == Direction::Export {
                    lang.text("Зашифровать", "Encrypt")
                } else {
                    lang.text("Расшифровать", "Decrypt")
                };
                let file = std::env::temp_dir().join("portable.ptsr");
                ws.exchange.form.as_mut().unwrap().file = Selection::chosen(file.clone());
                assert!(click(&mut ws.exchange, toggle, None).1.is_none());
                let f = ws.exchange.form.as_mut().unwrap();
                assert!(f.portable && !f.protected && f.file.path().is_none());
                f.file = Selection::chosen(file.clone());
                for request in [1, 2] {
                    assert!(click(&mut ws.exchange, next, None).1.is_none());
                    let Phase::Phrase(p) = &mut ws.exchange.form.as_mut().unwrap().phase else {
                        panic!()
                    };
                    assert!(p.first.empty() && p.repeat.empty());
                    p.first = Secret::from_test_input(phrase.into());
                    if dir == Direction::Export {
                        p.repeat = Secret::from_test_input("other portable phrase".into());
                        assert!(click(&mut ws.exchange, submit, None).1.is_none());
                        let Phase::Phrase(p) = &mut ws.exchange.form.as_mut().unwrap().phase else {
                            panic!()
                        };
                        p.repeat = Secret::from_test_input(phrase.into());
                    }
                    let (frame, op) = click(&mut ws.exchange, submit, None);
                    assert!(!frame.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t) if t.galley.job.text.contains(phrase))));
                    if request == 1 {
                        assert!(ws.send(Command::ListRdpPins));
                    }
                    assert_eq!(ws.send(Command::Interchange(op.unwrap())), request == 2);
                    if request == 1 {
                        assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
                        let f = ws.exchange.form.as_ref().unwrap();
                        assert!(
                            matches!(f.phase, Phase::ChooseFile) && f.portable && f.error.is_some()
                        );
                    } else {
                        let Delivery::Command(Command::Interchange(op)) = q.recv() else {
                            panic!()
                        };
                        match (dir, op) {
                            (
                                Direction::Import,
                                Operation::PreviewPortable {
                                    request: 2,
                                    path,
                                    passphrase,
                                },
                            )
                            | (
                                Direction::Export,
                                Operation::ExportPortable {
                                    request: 2,
                                    path,
                                    passphrase,
                                },
                            ) => assert!(path == file && passphrase.expose() == phrase),
                            _ => panic!(),
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn protected_preview_refusal_keeps_format_and_explains_retry() {
        for lang in [Language::Ru, Language::En] {
            for protected in [true, false] {
                let mut x = Exchange::default();
                x.open(Direction::Import);
                x.form.as_mut().unwrap().protected = protected;
                let start = || Action::Start("synthetic.ptsr".into());
                let Some(Operation::Preview {
                    request, format, ..
                }) = x.action(start())
                else {
                    panic!()
                };
                assert_eq!(format == Source::LocalProtected, protected);
                x.receive(ResultEvent::Rejected {
                    preview_issue: protected.then_some(PreviewIssue::ProtectedCopy),
                    request,
                    message: "synthetic failure".into(),
                });
                assert!(x.action(Action::Apply).is_none());
                let ctx = egui::Context::default();
                let mut draw = || {
                    ctx.run_ui(
                        egui::RawInput {
                            screen_rect: Some(egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(650., 420.),
                            )),
                            ..Default::default()
                        },
                        |_| assert!(x.ui(&ctx, lang).is_none()),
                    )
                };
                for _ in 0..3 {
                    let _ = draw();
                }
                let out = draw();
                let visible = |label: &str| {
                    out.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.job.text == label && s.clip_rect.contains_rect(egui::Rect::from_min_size(t.pos,t.galley.size()))))
                };
                assert!(visible(lang.text("Отмена", "Cancel")));
                assert_eq!(
                    visible(lang.text(
                        "Проверьте целостность копии и доступ к хранилищу ОС.",
                        "Check the copy for damage and verify access to OS storage."
                    )),
                    protected
                );
                let Some(Operation::Preview {
                    request: next,
                    format: again,
                    ..
                }) = x.action(start())
                else {
                    panic!()
                };
                assert_ne!(request, next);
                assert_eq!(format, again);
                x.receive(ResultEvent::Rejected {
                    preview_issue: None,
                    request,
                    message: "late".into(),
                });
                let f = x.form.as_ref().unwrap();
                assert!(matches!(f.phase, Phase::Loading(n) if n == next) && f.error.is_none());
            }
        }
    }

    fn row(n: &str) -> Row {
        Row {
            name: n.into(),
            folder: "Папка".into(),
            protocol: Protocol::Ssh,
            host: "127.0.0.1".into(),
            port: 22,
            username: "qa".into(),
            tags: Vec::new(),
        }
    }
    #[test]
    fn preview_shows_empty_tag_list_without_selecting() {
        for lang in [Language::Ru, Language::En] {
            let mut x = Exchange::default();
            x.open(Direction::Import);
            let Some(Operation::Preview { request, .. }) = x.action(Action::Start("book".into()))
            else {
                panic!()
            };
            x.receive(ResultEvent::Preview {
                request,
                rows: vec![row("Same")],
                folder_tags: Default::default(),
                folders: vec![],
                skipped: 0,
            });
            let ctx = egui::Context::default();
            let frame = || ctx.run_ui(Default::default(), |_| assert!(x.ui(&ctx, lang).is_none()));
            let output = std::iter::repeat_with(frame).nth(3).unwrap();
            let label = lang.text("Метки: []", "Tags: []");
            assert!(
                output
                    .shapes
                    .iter()
                    .any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if !t.galley.elided && t.galley.rows.len()==1 && t.galley.rows[0].text()==label
                    && s.clip_rect.contains_rect(t.galley.rect.translate(t.pos.to_vec2())))),
                "missing visible tag list"
            );
            assert!(x.action(Action::Apply).is_none());
        }
    }
    #[test]
    fn cancelled_preview_never_selects_or_applies_in_another_sheet() {
        let mut x = Exchange::default();
        x.open(Direction::Import);
        let Some(Operation::Preview { request: first, .. }) = x.action(Action::Start("one".into()))
        else {
            panic!()
        };
        assert!(
            matches!(x.action(Action::Close),Some(Operation::Cancel{request}) if request==first)
        );
        x.cancel_admitted(first + 1);
        assert!(x.opened());
        x.cancel_admitted(first);
        assert!(!x.opened());
        x.open(Direction::Import);
        let Some(Operation::Preview { request, .. }) = x.action(Action::Start("two".into())) else {
            panic!()
        };
        x.receive(ResultEvent::Preview {
            request: first,
            rows: vec![row("stale")],
            folder_tags: Default::default(),
            folders: vec!["Old".into()],
            skipped: 0,
        });
        assert!(matches!(x.form.as_ref().unwrap().phase, Phase::Loading(_)));
        x.receive(ResultEvent::Preview {
            request,
            rows: vec![row("Keep"), row("Discard")],
            folder_tags: Default::default(),
            folders: vec!["A/Leaf".into(), "AA/Leaf".into()],
            skipped: 1,
        });
        assert!(x.action(Action::Apply).is_none());
        let Phase::Review(c) = &mut x.form.as_mut().unwrap().phase else {
            panic!()
        };
        c.selected[0] = true;
        assert!(
            matches!(x.action(Action::Apply),Some(Operation::Apply{request:r,selected,selected_folders}) if r==request && selected==[0] && selected_folders.is_empty())
        );
        x.apply_submission(first, None);
        assert!(matches!(x.form.as_ref().unwrap().phase, Phase::Review(_)));
        x.apply_submission(request, None);
        assert!(x.action(Action::Apply).is_none());
        x.receive(ResultEvent::Exported { request });
        assert!(matches!(x.form.as_ref().unwrap().phase, Phase::Writing(_)));
        x.receive(ResultEvent::Applied {
            request,
            added: 1,
            folders_added: 0,
        });
        assert!(matches!(x.form.as_ref().unwrap().phase, Phase::Added(1, 0)));
    }
    #[test]
    fn folder_only_preview_requires_an_explicit_choice() {
        let mut x = Exchange::default();
        x.open(Direction::Import);
        let Some(Operation::Preview { request, .. }) = x.action(Action::Start("book".into()))
        else {
            panic!()
        };
        x.receive(ResultEvent::Preview {
            request,
            rows: vec![],
            folder_tags: Default::default(),
            folders: vec!["A/Leaf".into(), "AA/Leaf".into()],
            skipped: 0,
        });
        assert!(x.action(Action::Apply).is_none());
        let Phase::Review(c) = &mut x.form.as_mut().unwrap().phase else {
            panic!()
        };
        assert!(c.show_folders);
        c.folder_selected[1] = true;
        assert!(
            matches!(x.action(Action::Apply), Some(Operation::Apply {request:r, selected,selected_folders}) if r==request && selected.is_empty() && selected_folders==[1])
        );
    }
    #[test]
    fn busy_apply_preserves_review_until_admitted_but_rejection_consumes_it() {
        use ptsr_model::{
            Command,
            command_queue::{Delivery, channel},
        };
        for lang in [Language::Ru, Language::En] {
            let (tx, queue) = channel(1);
            let (_events, rx) = std::sync::mpsc::channel();
            let mut ws = crate::state::Workspace::new(tx, rx);
            ws.snapshot.settings.language = lang;
            ws.exchange.open(Direction::Import);
            let Some(Operation::Preview { request, .. }) =
                ws.exchange.action(Action::Start("book".into()))
            else {
                panic!()
            };
            ws.exchange.receive(ResultEvent::Preview {
                request,
                rows: vec![row("A"), row("B")],
                folders: vec!["X".into(), "Y".into()],
                folder_tags: Default::default(),
                skipped: 3,
            });
            let Phase::Review(c) = &mut ws.exchange.form.as_mut().unwrap().phase else {
                panic!()
            };
            c.selected[1] = true;
            c.folder_selected[0] = true;
            c.show_folders = true;
            assert!(ws.send(Command::ListRdpPins));
            for _ in 0..2 {
                let op = ws.exchange.action(Action::Apply).unwrap();
                assert!(!ws.send(Command::Interchange(op)));
                let form = ws.exchange.form.as_ref().unwrap();
                let Phase::Review(c) = &form.phase else {
                    panic!("local busy lost the preview")
                };
                assert!(c.show_folders && c.skipped == 3 && c.request == request);
                assert_eq!(c.selected, [false, true]);
                assert_eq!(c.folder_selected, [true, false]);
                assert_eq!(
                    form.error.as_deref(),
                    Some(lang.text(
                        "Служба занята. Повторите действие.",
                        "Backend busy. Try again."
                    ))
                );
            }
            assert!(matches!(
                queue.recv(),
                Delivery::Command(Command::ListRdpPins)
            ));
            ws.exchange.receive(ResultEvent::Rejected {
                preview_issue: None,
                request,
                message: "late".into(),
            });
            let Phase::Review(c) = &mut ws.exchange.form.as_mut().unwrap().phase else {
                panic!()
            };
            c.folder_selected = vec![false, true];
            let op = ws.exchange.action(Action::Apply).unwrap();
            assert!(ws.send(Command::Interchange(op)));
            assert!(
                matches!(queue.recv(), Delivery::Command(Command::Interchange(Operation::Apply {request:r, selected, selected_folders})) if r==request && selected==[1] && selected_folders==[1])
            );
            assert!(ws.exchange.form.as_ref().unwrap().error.is_none());
            assert!(ws.exchange.action(Action::Apply).is_none());
            assert!(ws.exchange.action(Action::Close).is_none());
            ws.exchange.receive(ResultEvent::Rejected {
                preview_issue: None,
                request,
                message: "invalid".into(),
            });
            let form = ws.exchange.form.as_ref().unwrap();
            assert!(matches!(form.phase, Phase::ChooseFile));
            assert_eq!(form.error.as_deref(), Some("invalid"));
            assert!(ws.exchange.action(Action::Apply).is_none());
        }
    }
    #[test]
    fn cancel_busy_allows_only_explicit_cancellation_until_admission() {
        use ptsr_model::{
            Command,
            command_queue::{Delivery, channel},
        };
        for loading in [true, false] {
            for disconnect in [true, false] {
                let (tx, q) = channel(1);
                let (_events, rx) = std::sync::mpsc::channel();
                let mut ws = crate::state::Workspace::new(tx, rx);
                ws.exchange.open(Direction::Import);
                let Some(Operation::Preview { request, .. }) =
                    ws.exchange.action(Action::Start("one".into()))
                else {
                    panic!()
                };
                let reply = || ResultEvent::Preview {
                    request,
                    rows: vec![row("old")],
                    folders: vec![],
                    folder_tags: Default::default(),
                    skipped: 0,
                };
                if !loading {
                    ws.exchange.receive(reply());
                    let Phase::Review(c) = &mut ws.exchange.form.as_mut().unwrap().phase else {
                        panic!()
                    };
                    c.selected[0] = true;
                    assert!(matches!(
                        ws.exchange.action(Action::Apply),
                        Some(Operation::Apply { .. })
                    ));
                }
                assert!(ws.send(Command::ListRdpPins));
                for _ in 0..2 {
                    let op = ws.exchange.action(Action::Close).unwrap();
                    assert!(matches!(op,Operation::Cancel{request:r} if r==request));
                    assert!(!ws.send(Command::Interchange(op)));
                    assert!(ws.exchange.opened(), "busy cancel lost retry");
                    ws.exchange.receive(reply());
                    ws.exchange.receive(ResultEvent::Rejected {
                        preview_issue: None,
                        request,
                        message: "late".into(),
                    });
                    ws.exchange.open(Direction::Export);
                    for action in [Action::None, Action::Start("other".into()), Action::Apply] {
                        assert!(ws.exchange.action(action).is_none());
                    }
                }
                assert!(matches!(q.recv(), Delivery::Command(Command::ListRdpPins)));
                let op = ws.exchange.action(Action::Close).unwrap();
                if disconnect {
                    drop(q);
                    assert!(!ws.send(Command::Interchange(op)));
                } else {
                    assert!(ws.send(Command::Interchange(op)));
                    assert!(
                        matches!(q.recv(),Delivery::Command(Command::Interchange(Operation::Cancel{request:r})) if r==request)
                    );
                    assert!(ws.exchange.action(Action::Close).is_none());
                }
                assert!(!ws.exchange.opened());
            }
        }
    }
    #[test]
    fn failed_export_is_retryable_and_late_success_does_not_replace_error() {
        let mut x = Exchange::default();
        x.open(Direction::Export);
        let Some(Operation::Export { request, .. }) = x.action(Action::Start("target".into()))
        else {
            panic!()
        };
        x.receive(ResultEvent::Rejected {
            preview_issue: None,
            request,
            message: "exists".into(),
        });
        x.receive(ResultEvent::Exported { request });
        let f = x.form.as_ref().unwrap();
        assert!(matches!(f.phase, Phase::ChooseFile));
        assert_eq!(f.error.as_deref(), Some("exists"));
        let Some(Operation::Export { request: r, .. }) = x.action(Action::Start("fresh".into()))
        else {
            panic!()
        };
        assert!(r > request);
    }
}

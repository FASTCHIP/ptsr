//! Explicit metadata-only file interchange; a preview is a frozen receipt, never a connection.
use crate::picker::Selection;
use eframe::egui::{self, Button, ComboBox, Id, RichText, ScrollArea};
use ptsr_model::{
    Language, Protocol,
    interchange::{Operation, ResultEvent, Row, Source},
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
    tag_details: Option<usize>,
    folders: Vec<String>,
    folder_tags: std::collections::BTreeMap<String, Vec<String>>,
    folder_selected: Vec<bool>,
    show_folders: bool,
    skipped: usize,
}
enum Phase {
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
    phase: Phase,
    error: Option<String>,
}
enum Action {
    None,
    Start(PathBuf),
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
                phase: Phase::ChooseFile,
                error: None,
            });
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
                    tag_details: None,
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
            (Phase::Loading(n) | Phase::Writing(n), _, ResultEvent::Rejected { message, .. })
                if *n == id =>
            {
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
            Action::Start(path) if matches!(f.phase, Phase::ChooseFile) => {
                let next = self.seq.checked_add(1)?;
                self.seq = next;
                f.error = None;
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
                if !c.can_apply() {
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
            Phase::ChooseFile => action = self.choose_file(ui, lang),
            Phase::Loading(_) => {
                ui.spinner();
                ui.label(t("Чтение выбранного файла…", "Reading the selected file…"));
            }
            Phase::Review(choices) => {
                if let Some(message) = &self.error {
                    crate::forms::warning(ui, message);
                }
                action = choices.draw(ui, lang);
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
            crate::forms::warning(ui, message);
        }
        let before = (self.protected, self.source);
        ui.horizontal_wrapped(|ui| {
            ui.label(t("Формат файла", "File format"));
            if importing && !self.protected {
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
            if cfg!(windows) {
                ui.checkbox(
                    &mut self.protected,
                    t("Защищённая копия PTSR", "Protected copy (PTSR)"),
                );
            }
        });
        if before != (self.protected, self.source) {
            self.file = Selection::default();
            self.error = None;
        }
        if self.protected {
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
        let filename = if self.protected {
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
            if self.tag_details.is_none() {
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
        if let Some(i) = self.tag_details {
            let row = &self.rows[i];
            ui.add(egui::Label::new(format!("{title} · #{} · {}", i + 1, row.name)).truncate());
            ScrollArea::vertical()
                .id_salt(("import-tags", self.request, i))
                .min_scrolled_height(height)
                .max_height(height)
                .show(ui, |ui| {
                    for (index, tag) in row.tags.iter().enumerate() {
                        ui.add(egui::Label::new(format!("{}. {tag:?}", index + 1)).wrap());
                    }
                });
            if ui.button(t("К списку", "Back to list")).clicked() {
                self.tag_details = None;
            }
            return Action::None;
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
            self.session_rows(ui, height, title);
        }
        if ui
            .add_enabled(
                self.can_apply(),
                Button::new(t("Импортировать выбранные", "Import selected")),
            )
            .clicked()
        {
            Action::Apply
        } else {
            Action::None
        }
    }

    fn session_rows(&mut self, ui: &mut egui::Ui, height: f32, title: &str) {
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
                    let proto = match r.protocol {
                        Protocol::Ssh => "SSH",
                        Protocol::Telnet => "Telnet",
                        Protocol::Rdp => "RDP",
                    };
                    ui.push_id((self.request, i), |ui| {
                        let detail = format!(
                            "{proto}   {}@{}:{}   {}",
                            r.username, r.host, r.port, r.folder
                        );
                        ui.horizontal(|ui| {
                            ui.set_min_height(line);
                            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
                            ui.checkbox(&mut self.selected[i], &r.name)
                                .on_hover_text(&r.name);
                            ui.add(egui::Label::new(RichText::new(&detail).weak()).truncate())
                                .on_hover_text(&detail);
                        });
                        ui.horizontal(|ui| {
                            ui.set_min_height(line);
                            // Quoting each element preserves spaces, commas, quotes and backslashes.
                            let tags = format!("{title}: {:?}", r.tags);
                            if r.tags.is_empty() {
                                ui.weak(tags);
                            } else if ui.add(Button::new(tags).truncate()).clicked() {
                                self.tag_details = Some(i);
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
    #[cfg(windows)]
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

use super::*;
use crate::state::RdpOnce;
use ptsr_model::{ProfileMeta, Protocol};

#[derive(Default)]
pub(crate) struct Consent(Option<ProfileMeta>, FilePolicy);

pub(crate) struct Panel {
    link: FilePanel,
    destination: Option<Destination>,
    selection: Selection,
    outgoing: Option<MemoryFile>,
    previous: Option<Generation>,
    revision: u64,
    #[cfg(any(windows, target_os = "linux"))]
    picker: local::Picker,
    #[cfg(any(windows, target_os = "linux"))]
    streaming: super::stream::Streaming,
}

impl From<FilePanel> for Panel {
    fn from(link: FilePanel) -> Self {
        Self {
            link,
            destination: None,
            selection: Selection::default(),
            outgoing: None,
            previous: None,
            revision: 0,
            #[cfg(any(windows, target_os = "linux"))]
            picker: local::Picker::default(),
            #[cfg(any(windows, target_os = "linux"))]
            streaming: Default::default(),
        }
    }
}

impl Panel {
    pub(crate) fn cancel_local(&mut self) {
        self.destination = None;
        self.outgoing = None;
        self.selection.clear();
        self.previous = None;
        self.revision += 1;
        #[cfg(any(windows, target_os = "linux"))]
        {
            self.picker = local::Picker::default();
            self.streaming = Default::default();
        }
    }

    fn sync(&mut self, view: &FileView) {
        if self.previous.as_ref() != Some(&view.generation) {
            self.cancel_local();
            self.previous = Some(view.generation.clone());
        }
    }
}

impl PtsrApp {
    pub(crate) fn file_clip_menu(&mut self, ui: &mut Ui, lang: Language) {
        let Some(target) = self.ws.profile().filter(|p| p.protocol == Protocol::Rdp) else {
            return;
        };
        if ui.button(lang.text("Файл RDP…", "RDP file…")).clicked() {
            self.file_consent = Consent(Some(target.clone()), FilePolicy::default());
            ui.close();
        }
    }

    pub fn attach_rdp_file(&mut self, pane: PaneId, file: MemoryFile) -> bool {
        if !valid(&file.name, file.bytes.len()) || self.delivery_view(pane).is_none() {
            return false;
        }
        let Some(panel) = self.ws.file_panels.get_mut(&pane) else {
            return false;
        };
        let Some(view) = panel.link.view() else {
            return false;
        };
        panel.sync(&view);
        if !view.policy.send || !matches!(view.state, FileState::Idle) {
            return false;
        }
        #[cfg(any(windows, target_os = "linux"))]
        if panel.picker.busy() || panel.streaming.busy() {
            return false;
        }
        if panel.outgoing.is_some() || panel.selection.0.is_some() {
            return false;
        }
        panel.outgoing = Some(file);
        panel.revision += 1;
        true
    }

    pub fn take_rdp_attachment(&mut self, pane: PaneId) -> Option<MemoryFile> {
        self.delivery_view(pane)?;
        let panel = self.ws.file_panels.get_mut(&pane)?;
        panel.destination = None;
        panel.link.take()
    }

    pub(crate) fn file_clip_bar(&mut self, ui: &mut Ui, lang: Language) {
        if self.ws.offline {
            self.file_consent = Consent::default();
            self.ws.file_panels.clear();
            return;
        }
        if let Some(target) = self.file_consent.0.clone() {
            if self.ws.profile() != Some(&target) {
                self.file_consent = Consent::default();
                return;
            }
            ui.horizontal_wrapped(|ui| {
                ui.label(format!(
                    "RDP · {} · {}:{}",
                    target.name, target.host, target.port
                ));
                permissions(ui, lang, &mut self.file_consent.1);
                let policy = self.file_consent.1;
                if policy.enabled()
                    && ui
                        .button(lang.text("Подключить разово", "Connect once"))
                        .clicked()
                {
                    self.file_consent = Consent::default();
                    self.ws.confirm_rdp_once(target, RdpOnce::FileClip(policy));
                } else if ui.button(lang.text("Отмена", "Cancel")).clicked() {
                    self.file_consent = Consent::default();
                }
            });
        }
        let Some(pane) = self.ws.active else { return };
        if !self.ws.file_panels.contains_key(&pane) || self.delivery_view(pane).is_none() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            if ui
                .button(lang.text("Отключить файлы RDP", "Disable RDP files"))
                .clicked()
            {
                self.ws.file_panels.remove(&pane);
                return;
            }
            let Some(panel) = self.ws.file_panels.get_mut(&pane) else {
                return;
            };
            if let Some((name, size)) = panel.link.received() {
                ui.label(lang.text("Получено в память", "Received in memory"));
                ui.label(format!("{name} · {size} B"));
                let saved = ui
                    .push_id(("rdp-receive", pane, panel.revision), |ui| {
                        panel.received_ui(ui, lang)
                    })
                    .inner;
                if saved {
                    self.ws.notice = lang.text("Файл RDP сохранён.", "RDP file saved.").into();
                }
                return;
            }
            panel.destination = None;
            // submit hides the view until the worker publishes Receiving. Observe the
            // sink first: the worker can publish and finish between these two checks.
            #[cfg(any(windows, target_os = "linux"))]
            let writing = panel.streaming.has_writer();
            let Some(view) = panel.link.view() else {
                #[cfg(any(windows, target_os = "linux"))]
                if writing {
                    ui.spinner();
                    return;
                }
                panel.cancel_local();
                ui.label(lang.text("Канал не готов", "Channel not ready"));
                return;
            };
            panel.sync(&view);
            let t = |a, b| lang.text(a, b);
            if let Some(progress) = panel.link.progress(&view.generation) {
                let label = match progress {
                    FileProgress::Waiting(size) => format!(
                        "{} · {size} B",
                        t(
                            "Вставьте файл в удалённой папке",
                            "Paste into a remote folder"
                        )
                    ),
                    FileProgress::Sending(done, total) => format!(
                        "{}: {done} / {total} B",
                        t("Отдано каналу", "Served to channel")
                    ),
                    FileProgress::Receiving(done, total) => {
                        format!("{}: {done} / {total} B", t("Принято", "Received"))
                    }
                    FileProgress::Served(n) => format!(
                        "{n} B · {}",
                        t(
                            "Все данные запрошены. Проверьте файл на сервере.",
                            "All bytes requested. Check the remote file."
                        )
                    ),
                    FileProgress::Interrupted => t(
                        "Обмен прерван или формат не поддерживается. Повторите копирование.",
                        "Transfer interrupted or unsupported format. Copy again.",
                    )
                    .into(),
                };
                ui.label(label);
            } else if matches!(view.state, FileState::Idle) && view.policy.receive {
                ui.small(t(
                    "Для приёма скопируйте файлы на сервере (до 32, без папок).",
                    "To receive, copy up to 32 files on the server (no folders).",
                ));
            }
            #[cfg(any(windows, target_os = "linux"))]
            if ui.is_enabled()
                && !ui.input(|i| i.focused)
                && (panel.picker.waiting() || panel.streaming.waiting())
            {
                // The system dialog owns focus. No bytes are read by opening it.
                return;
            }
            if !ui.is_enabled() || !ui.input(|i| i.focused) {
                #[cfg(any(windows, target_os = "linux"))]
                if panel.streaming.has_transfer() {
                    return;
                }
                panel.cancel_local();
                return;
            }
            #[cfg(any(windows, target_os = "linux"))]
            if panel.selection.0.is_none()
                && panel.outgoing.is_none()
                && !panel.picker.busy()
                && panel.streaming.show(ui, lang, &view, &mut panel.link)
            {
                return;
            }
            if matches!(view.state, FileState::Idle) && view.policy.send {
                if let Some(file) = &panel.outgoing {
                    ui.label(format!("{} · {} B", file.name, file.bytes.len()));
                    if ui.button(lang.text("Убрать", "Discard")).clicked() {
                        panel.cancel_local();
                        return;
                    }
                    if ui
                        .button(lang.text("Выбрать вложение", "Select attachment"))
                        .clicked()
                    {
                        let file = panel.outgoing.take().unwrap();
                        panel.selection.select(pane, &view, file);
                        panel.revision += 1;
                    }
                    return;
                }
                #[cfg(any(windows, target_os = "linux"))]
                if panel.selection.0.is_none() {
                    let result =
                        ui.push_id((pane, panel.revision), |ui| panel.picker.show(ui, lang));
                    if let Some(file) = result.inner {
                        panel.selection.select(pane, &view, file);
                        panel.revision += 1;
                    }
                    return;
                }
            }
            let id = (pane, panel.revision, std::mem::discriminant(&view.state));
            let mut selected = std::mem::take(&mut panel.selection);
            let decision = ui.push_id(id, |ui| {
                self.rdp_file_controls(ui, lang, pane, &view, &mut selected)
            });
            if let Some(panel) = self.ws.file_panels.get_mut(&pane) {
                panel.selection = selected;
                if let Some(cmd) = decision.inner {
                    let cancel = matches!(cmd.action, FileAction::Cancel);
                    if panel.link.submit(cmd) && cancel {
                        panel.cancel_local();
                    }
                }
            }
        });
    }
}

#[derive(Default)]
struct Destination {
    path: crate::picker::Selection,
    failed: bool,
    focus: bool,
}

impl Panel {
    fn received_ui(&mut self, ui: &mut Ui, lang: Language) -> bool {
        let t = |a, b| lang.text(a, b);
        let Some(dst) = &mut self.destination else {
            if ui.button(t("Сохранить как…", "Save as…")).clicked() {
                self.destination = Some(Destination {
                    focus: true,
                    ..Default::default()
                });
                self.revision += 1;
            } else if ui.button(t("Убрать", "Discard")).clicked() {
                self.link.take();
                self.cancel_local();
            }
            return false;
        };
        ui.vertical(|ui| {
            ui.small(t(
                "Данные с сервера. Выберите новое имя, без перезаписи.",
                "Remote data. Choose a new name. Existing files are kept.",
            ));
            // Never provide a path or extension supplied by the RDP peer to the OS.
            dst.path
                .destination_ui(ui, lang, std::mem::take(&mut dst.focus));
            if dst.failed {
                crate::forms::warning(
                    ui,
                    t(
                        "Не записано. Проверьте путь или выберите другое имя.",
                        "Not saved. Check the path or choose another name.",
                    ),
                );
            }
        });
        let path = dst.path.path().filter(|p| {
            p.to_str().and_then(crate::forms::valid_local).as_deref() == Some(p.as_path())
                && !dst.path.waiting()
        });
        if ui.button(t("Отмена", "Cancel")).clicked() {
            self.destination = None;
            self.revision += 1;
        } else if ui
            .add_enabled(
                path.is_some(),
                eframe::egui::Button::new(t("Сохранить новый файл", "Save new file")),
            )
            .clicked()
            && let Some(path) = path
        {
            if self
                .link
                .export(|bytes| crate::editor::save_new_bounded(&path, bytes, LIMIT).is_ok())
            {
                self.cancel_local();
                return true;
            }
            dst.failed = true;
        }
        false
    }
}

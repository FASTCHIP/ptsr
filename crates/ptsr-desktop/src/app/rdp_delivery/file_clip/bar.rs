use super::*;
use crate::state::RdpOnce;
use ptsr_model::{ProfileMeta, Protocol};

#[derive(Default)]
pub(crate) struct Consent(Option<ProfileMeta>, FilePolicy);

pub(crate) struct Panel {
    link: FilePanel,
    selection: Selection,
    outgoing: Option<MemoryFile>,
    previous: Option<Generation>,
    revision: u64,
    #[cfg(windows)]
    picker: local::Picker,
}

impl From<FilePanel> for Panel {
    fn from(link: FilePanel) -> Self {
        Self {
            link,
            selection: Selection::default(),
            outgoing: None,
            previous: None,
            revision: 0,
            #[cfg(windows)]
            picker: local::Picker::default(),
        }
    }
}

impl Panel {
    pub(crate) fn cancel_local(&mut self) {
        self.outgoing = None;
        self.selection.clear();
        self.previous = None;
        self.revision += 1;
        #[cfg(windows)]
        {
            self.picker = local::Picker::default();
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
        #[cfg(windows)]
        if panel.picker.busy() {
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
        self.ws.file_panels.get_mut(&pane)?.link.take()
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
                if ui.button(lang.text("Убрать", "Discard")).clicked() {
                    panel.link.take();
                }
                return;
            }
            let Some(view) = panel.link.view() else {
                panel.cancel_local();
                ui.label(lang.text("Канал не готов", "Channel not ready"));
                return;
            };
            panel.sync(&view);
            if !ui.is_enabled() || !ui.input(|i| i.focused) {
                panel.cancel_local();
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
                #[cfg(windows)]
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
                    panel.link.submit(cmd);
                }
            }
        });
    }
}

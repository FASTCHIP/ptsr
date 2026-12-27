//! Controls for the live cliprdr channel, separate from sample delivery.
use super::{Language, PaneId, PtsrApp, Ui};
use ptsr_model::rdp::clipboard::files::*;

mod bar;
#[cfg(any(windows, target_os = "linux"))]
mod local;
#[cfg(any(windows, target_os = "linux"))]
mod stream;
pub(crate) use bar::{Consent, Panel};

#[cfg(all(test, windows))]
pub(crate) fn drop_fixture() -> tempfile::TempDir {
    // The test runner's TEMP may use an 8.3 alias or different case. Give
    // positive examples a real local path, without relaxing the drop policy.
    let root = std::env::temp_dir().canonicalize().unwrap();
    let path = root.to_str().unwrap().strip_prefix(r"\\?\").unwrap();
    tempfile::tempdir_in(path).unwrap()
}

/// Before creating a session; start with FilePolicy::default().
pub fn permissions(ui: &mut Ui, lang: Language, policy: &mut FilePolicy) {
    ui.checkbox(
        &mut policy.send,
        lang.text("Разрешить предложение файла", "Allow offering a file"),
    );
    ui.checkbox(
        &mut policy.receive,
        lang.text("Разрешить приём файла", "Allow receiving a file"),
    );
}

/// Retain per pane, not in the host clipboard. A changed channel generation
/// invalidates even a selected but not yet offered item.
#[derive(Default)]
pub struct Selection(Option<(PaneId, Generation, MemoryFile)>);

impl Selection {
    pub fn select(&mut self, pane: PaneId, view: &FileView, file: MemoryFile) -> bool {
        self.clear();
        if !view.policy.send
            || !matches!(view.state, FileState::Idle)
            || !valid(&file.name, file.bytes.len())
        {
            return false;
        }
        self.0 = Some((pane, view.generation.clone(), file));
        true
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }

    fn selected(&mut self, pane: PaneId, view: &FileView) -> Option<&MemoryFile> {
        if !self.0.as_ref().is_some_and(|(id, generation, _)| {
            *id == pane && *generation == view.generation && view.policy.send
        }) {
            self.clear();
        }
        self.0.as_ref().map(|(_, _, file)| file)
    }
}

impl PtsrApp {
    pub fn rdp_file_controls(
        &mut self,
        ui: &mut Ui,
        lang: Language,
        pane: PaneId,
        view: &FileView,
        selection: &mut Selection,
    ) -> Option<FileCommand> {
        if self.delivery_view(pane).is_none() {
            selection.clear();
            return None;
        }
        if !matches!(view.state, FileState::Idle) {
            selection.clear();
        }
        let action = ui.push_id(("cliprdr-file", pane), |ui| {
            let clicked = |ui: &mut Ui, ru, en| ui.button(lang.text(ru, en)).clicked();
            match &view.state {
                FileState::Idle => {
                    let file = selection.selected(pane, view)?;
                    ui.label(format!("{} · {} B", file.name, file.bytes.len()));
                    if clicked(ui, "Предложить один раз", "Offer once") {
                        return Some(FileAction::Offer(selection.0.take()?.2));
                    }
                }
                FileState::Offered => {
                    if clicked(ui, "Запросить имя и размер", "Request name and size")
                    {
                        return Some(FileAction::Inspect);
                    }
                }
                FileState::Confirm { name, size } => {
                    ui.label(format!("{name} · {size} B"));
                    if *size <= LIMIT && clicked(ui, "Принять в память", "Receive in memory")
                    {
                        return Some(FileAction::Accept);
                    }
                }
                FileState::Batch(_) | FileState::Staged { .. } => {}
                FileState::Inspecting | FileState::Receiving | FileState::Sending => {
                    ui.spinner();
                }
                FileState::Complete => {
                    if clicked(ui, "Забрать в память", "Collect in memory") {
                        return Some(FileAction::Collect);
                    }
                }
            }
            if clicked(ui, "Отозвать / отклонить", "Withdraw / decline") {
                selection.clear();
                return Some(FileAction::Cancel);
            }
            None
        });
        Some(FileCommand {
            generation: view.generation.clone(),
            action: action.inner?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_clip_selection_is_explicit_and_scoped() {
        let mut selection = Selection::default();
        let mut view = FileView {
            generation: Generation::default(),
            policy: FilePolicy::default(),
            state: FileState::Idle,
        };
        let item = || MemoryFile {
            name: "data.bin".into(),
            bytes: vec![0, 1],
        };
        assert!(!selection.select(1, &view, item()));
        view.policy.send = true;
        assert!(selection.select(1, &view, item()));
        assert!(selection.selected(2, &view).is_none());
        assert!(selection.select(1, &view, item()));
        view.generation = Generation::default();
        assert!(selection.selected(1, &view).is_none());
    }
}

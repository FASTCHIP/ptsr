//! One UI owner and one SVC owner. Neither endpoint can be cloned or persisted.
use super::*;
use std::sync::Mutex;

#[derive(Default)]
struct Slot {
    stopped: bool,
    view: Option<FileView>,
    decision: Option<FileCommand>,
    accepted: Option<(Generation, String, usize)>,
    collecting: bool,
    collected: Option<MemoryFile>,
}

pub struct FilePanel(Arc<Mutex<Slot>>);
pub struct FileLink(FilePolicy, Arc<Mutex<Slot>>);

pub fn file_pair(policy: FilePolicy) -> Option<(FilePanel, FileLink)> {
    if !policy.enabled() {
        return None;
    }
    let slot = Arc::new(Mutex::new(Slot::default()));
    Some((FilePanel(slot.clone()), FileLink(policy, slot)))
}

fn close(slot: &Mutex<Slot>) {
    if let Ok(mut state) = slot.lock() {
        *state = Slot {
            stopped: true,
            ..Slot::default()
        };
    }
}

impl Drop for FilePanel {
    fn drop(&mut self) {
        close(&self.0);
    }
}

impl Drop for FileLink {
    fn drop(&mut self) {
        close(&self.1);
    }
}

impl FilePanel {
    pub fn view(&self) -> Option<FileView> {
        self.0.lock().ok()?.view.clone()
    }

    pub fn submit(&mut self, cmd: FileCommand) -> bool {
        let Ok(mut s) = self.0.lock() else {
            return false;
        };
        if s.stopped || s.decision.is_some() || s.collected.is_some() {
            return false;
        }
        let Some(view) = s.view.as_ref().filter(|v| v.generation == cmd.generation) else {
            return false;
        };
        match (&cmd.action, &view.state) {
            (FileAction::Accept, FileState::Confirm { name, size })
                if view.policy.receive && valid(name, *size) =>
            {
                s.accepted = Some((cmd.generation.clone(), name.clone(), *size));
            }
            (FileAction::Collect, FileState::Complete)
                if view.policy.receive
                    && s.accepted.as_ref().is_some_and(|a| a.0 == cmd.generation) =>
            {
                s.collecting = true;
            }
            (FileAction::Accept | FileAction::Collect, _) => return false,
            _ => s.accepted = None,
        }
        s.view = None;
        s.decision = Some(cmd);
        true
    }

    pub fn received(&self) -> Option<(String, usize)> {
        let s = self.0.lock().ok()?;
        let file = s.collected.as_ref()?;
        Some((file.name.clone(), file.bytes.len()))
    }

    pub fn take(&mut self) -> Option<MemoryFile> {
        self.0.lock().ok()?.collected.take()
    }
}

impl FileLink {
    pub fn policy(&self) -> FilePolicy {
        if self.1.lock().is_ok_and(|s| !s.stopped) {
            self.0
        } else {
            FilePolicy::default()
        }
    }

    pub fn decision(&mut self, cancel_only: bool) -> Option<FileCommand> {
        let mut s = self.1.lock().ok()?;
        if cancel_only && !matches!(s.decision.as_ref()?.action, FileAction::Cancel) {
            return None;
        }
        s.decision.take()
    }

    pub fn publish(&mut self, view: Option<FileView>, collected: Option<MemoryFile>) {
        if let Ok(mut s) = self.1.lock()
            && !s.stopped
            && s.decision.is_none()
        {
            // Only the first SVC publication after consuming Collect may deliver
            // bytes. A successful take has already rotated the wire generation.
            if std::mem::take(&mut s.collecting) {
                if let Some((_, name, size)) = s.accepted.take() {
                    s.collected = collected.filter(|f| f.name == name && f.bytes.len() == size);
                }
            } else if !view.as_ref().is_some_and(|v| {
                v.policy.receive
                    && matches!(v.state, FileState::Receiving | FileState::Complete)
                    && s.accepted.as_ref().is_some_and(|a| a.0 == v.generation)
            }) {
                s.accepted = None;
            }
            s.view = if s.collected.is_none() { view } else { None };
        }
    }
}

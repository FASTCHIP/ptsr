use super::*;
const MAX_BRANCHES: usize = 32;
const MAX_CACHED: usize = 4096;
const MAX_DEPTH: usize = 12;
fn beneath(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}
impl Sftp {
    pub fn clear_tree(&mut self) {
        self.selection = None;
        self.marked.clear();
        self.anchor = None;
        self.listing = None;
        self.branches.clear();
        self.branch_listings.clear();
        self.branch_pending = None;
    }
    pub fn visible_targets(
        &self,
        paths: &std::collections::BTreeSet<String>,
    ) -> Vec<ptsr_model::RemovalTarget> {
        let mut targets = Vec::new();
        for (dir, entries) in std::iter::once((&self.path, &self.entries)).chain(&self.branches) {
            let generation = if dir == &self.path {
                self.listing
            } else {
                self.branch_listings.get(dir).copied()
            };
            // Never authorize an expanded row using the parent's older request.
            let Some(parent_listing) = generation else {
                continue;
            };
            for entry in entries {
                let full = format!("{}/{}", dir.trim_end_matches('/'), entry.name);
                if paths.contains(&full) {
                    targets.push(ptsr_model::RemovalTarget {
                        parent: dir.clone(),
                        parent_listing,
                        entry: entry.clone(),
                    });
                }
            }
        }
        targets
    }
    pub fn sync_single(&mut self) {
        // Never pick an arbitrary destination or file for an unrelated operation.
        self.selection = None;
        if self.marked.len() == 1
            && let Some(target) = self.visible_targets(&self.marked).pop()
        {
            self.selection = Some(if target.entry.is_dir {
                (self.marked.first().unwrap().clone(), None)
            } else {
                (target.parent, Some(target.entry.name))
            });
        }
    }
    pub fn selection_live(&self, sel: &ptsr_model::RemovalSelection) -> bool {
        if self.listing != Some(sel.listing)
            || self.path != sel.root
            || !self.listing_ready()
            || self.removing.is_some()
            || sel.targets.is_empty()
        {
            return false;
        }
        let paths = sel
            .targets
            .iter()
            .map(|t| format!("{}/{}", t.parent.trim_end_matches('/'), t.entry.name))
            .collect();
        self.visible_targets(&paths) == sel.targets
    }
    pub fn room_for_branch(&self, depth: usize) -> bool {
        self.branches.len() < MAX_BRANCHES && depth < MAX_DEPTH && self.branch_pending.is_none()
    }
    pub fn can_expand(&self, parent: &str, name: &str) -> bool {
        let Some(rel) = parent.strip_prefix(self.path.trim_end_matches('/')) else {
            return false;
        };
        if !self.listing_ready()
            || self.branch_pending.is_some()
            || self.branches.len() >= MAX_BRANCHES
            || rel.split('/').filter(|s| !s.is_empty()).count() >= MAX_DEPTH
            || name.is_empty()
            || matches!(name, "." | "..")
            || name.contains(['/', '\\'])
            || name.chars().any(char::is_control)
        {
            return false;
        }
        let entries = if parent == self.path {
            Some(&self.entries)
        } else {
            self.branches.get(parent)
        };
        entries.is_some_and(|v| v.iter().any(|e| e.is_dir && e.name == name))
    }
    fn await_branch(&mut self, id: u64, path: String) {
        self.branch_pending = Some((id, path, Instant::now() + Duration::from_secs(30)));
        self.message.clear();
    }
    pub(super) fn waiting_branch(&self, id: u64) -> bool {
        self.branch_pending.as_ref().is_some_and(|(r, ..)| *r == id)
    }
    pub(super) fn finish_branch(
        &mut self,
        id: u64,
        path: &str,
        entries: Vec<Entry>,
        lang: Language,
    ) -> bool {
        if !self.waiting_branch(id) {
            return false;
        }
        let (_, requested, _) = self.branch_pending.take().unwrap();
        if path != requested {
            self.message = lang
                .text(
                    "Сервер вернул другой путь. Откройте каталог отдельно.",
                    "The server returned a different path. Open the directory separately.",
                )
                .into();
        } else if entries.len() + self.branches.values().map(Vec::len).sum::<usize>() > MAX_CACHED
            || self
                .branches
                .values()
                .flatten()
                .chain(&entries)
                .map(|e| e.name.len())
                .sum::<usize>()
                > 1024 * 1024
        {
            self.message = lang
                .text(
                    "Папка не помещается в дерево. Откройте её двойным щелчком.",
                    "Folder exceeds tree limits. Double-click to open it separately.",
                )
                .into();
        } else {
            self.branch_listings.insert(requested.clone(), id);
            self.branches.insert(requested, entries);
        }
        true
    }
    pub fn collapse(&mut self, path: &str) {
        self.branches.retain(|p, _| !beneath(p, path));
        self.branch_listings.retain(|p, _| !beneath(p, path));
        if self
            .branch_pending
            .as_ref()
            .is_some_and(|(_, p, _)| beneath(p, path))
        {
            self.branch_pending = None;
        }
        if self
            .selection
            .as_ref()
            .is_some_and(|(p, _)| beneath(p, path))
        {
            self.selection = None;
        }
        self.marked.retain(|p| !beneath(p, path));
        if self.anchor.as_ref().is_some_and(|p| beneath(p, path)) {
            self.anchor = None;
        }
        if !self.marked.is_empty() {
            self.sync_single();
        }
    }
}
impl Workspace {
    pub fn toggle_branch(&mut self, pane: PaneId, parent: String, name: String) {
        let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) else {
            return;
        };
        let path = format!("{}/{name}", parent.trim_end_matches('/'));
        let tree = &mut tab.sftp;
        if tree.branches.contains_key(&path)
            || tree
                .branch_pending
                .as_ref()
                .is_some_and(|(_, p, _)| p == &path)
        {
            tree.collapse(&path);
            return;
        }
        if !tree.can_expand(&parent, &name) {
            return;
        }
        let request = self.id();
        if self.send(Command::ListDir {
            pane,
            request,
            path: path.clone(),
        }) && let Some(t) = self.tab_mut(pane)
        {
            t.sftp.await_branch(request, path);
        }
    }
    /// Reload the listing that showed a deleted entry: the root view when it is
    /// current, otherwise the expanded branch it belonged to. A directory that
    /// is not part of the visible tree is left alone.
    pub fn refresh_dir(&mut self, pane: PaneId, dir: String) {
        let Some(tab) = self.tab_mut(pane).filter(|t| t.connected_ssh()) else {
            return;
        };
        let tree = &mut tab.sftp;
        if !tree.listing_ready() {
            return;
        }
        if dir == tree.path {
            // The mutation already happened. Even a full queue must not leave
            // stale targets actionable; keep the address available for retry.
            tree.edit_address();
            self.list(pane, dir);
            return;
        }
        // A second change can arrive while the first reload is still pending
        // and there is no cached listing yet. Retire that request too.
        if !tree.branches.contains_key(&dir)
            && tree
                .branch_pending
                .as_ref()
                .is_none_or(|(_, p, _)| p != &dir)
        {
            return;
        }
        tree.collapse(&dir);
        if tree.branch_pending.is_some() {
            // A different branch owns the single read slot.
            return;
        }
        let request = self.id();
        if self.send(Command::ListDir {
            pane,
            request,
            path: dir.clone(),
        }) && let Some(t) = self.tab_mut(pane)
        {
            t.sftp.await_branch(request, dir);
        }
    }
}
#[cfg(test)]
mod tests;

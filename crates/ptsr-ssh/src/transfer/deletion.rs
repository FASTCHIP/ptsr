//! Explicit batch removal on the current SFTP channel. The single-row `remove`
//! contract stays non-recursive. This is not an atomic filesystem transaction.
use super::*;
use ptsr_model::{RemovalSelection, RemovalTarget};
use std::collections::{BTreeMap, VecDeque};

#[derive(Debug)]
pub struct RemovalReport {
    /// Number of individual server acknowledgements, including directories.
    pub removed: usize,
    pub planned: usize,
    /// An error or lost acknowledgement is not proof the last entry survived.
    pub stopped_at: Option<String>,
}

struct Listing {
    id: u64,
    path: String,
    rows: BTreeMap<String, Stamp>,
}

#[derive(Clone, Copy)]
struct Stamp {
    mode: Option<u32>,
    size: Option<u64>,
    modified: Option<u32>,
}
impl From<&Entry> for Stamp {
    fn from(entry: &Entry) -> Self {
        Self {
            mode: entry.mode,
            size: entry.size,
            modified: entry.modified,
        }
    }
}

/// Generation and row metadata never cross an SFTP channel boundary.
#[derive(Default)]
pub(super) struct Listings(VecDeque<Listing>);

pub(super) struct Confirmed(BTreeMap<String, Stamp>);

fn child_of(root: &str, path: &str) -> bool {
    path.strip_prefix(root.trim_end_matches('/'))
        .is_some_and(|tail| tail.starts_with('/') && tail.len() > 1)
}

fn validate_directory(dir: &str) -> Result<()> {
    path(dir)?;
    if dir != "/"
        && (!dir.starts_with('/')
            || dir.contains('\\')
            || dir[1..].split('/').any(|p| matches!(p, "" | "." | "..")))
    {
        return Err(Error::InvalidRemotePath);
    }
    Ok(())
}

fn supported(mode: Option<u32>) -> Result<u32> {
    match mode.map(|m| m & 0o170000) {
        Some(k @ (0o040000 | 0o100000 | 0o120000)) => Ok(k),
        _ => Err(Error::EntryChanged),
    }
}

impl Listings {
    fn record(&mut self, id: u64, directory: &Directory) {
        self.0.retain(|d| {
            d.path != directory.path && d.id != id && !child_of(&directory.path, &d.path)
        });
        // Bounded history for the root and expanded branches, including empty ones.
        let count = directory.entries.len();
        while !self.0.is_empty()
            && (self.0.len() >= 64
                || self.0.iter().map(|d| d.rows.len()).sum::<usize>() + count > 24_000)
        {
            self.0.pop_front();
        }
        if count <= 24_000 {
            self.0.push_back(Listing {
                id,
                path: directory.path.clone(),
                rows: directory
                    .entries
                    .iter()
                    .map(|e| (e.name.clone(), Stamp::from(e)))
                    .collect(),
            });
        }
    }
    fn consume(&mut self, selection: &RemovalSelection) -> Result<Confirmed> {
        validate_directory(&selection.root)?;
        let start = self
            .0
            .iter()
            .position(|d| d.path == selection.root && d.id == selection.listing)
            .ok_or(Error::EntryChanged)?;
        if selection.targets.is_empty()
            || selection.targets.len() > TreeLimits::default().max_entries
        {
            return Err(Error::Limit("SFTP deletion selection"));
        }
        let mut roots = BTreeMap::new();
        for RemovalTarget {
            parent,
            parent_listing,
            entry,
        } in &selection.targets
        {
            validate_directory(parent)?;
            if parent != &selection.root && !child_of(&selection.root, parent) {
                return Err(Error::InvalidRemotePath);
            }
            let full = join(parent, &entry.name)?;
            let seen = self
                .0
                .iter()
                .skip(start)
                // The root generation alone cannot distinguish a reloaded branch.
                // Reject the whole request before building any removal plan.
                .find(|d| d.path == *parent && d.id == *parent_listing)
                .and_then(|d| d.rows.get(&entry.name))
                .ok_or(Error::EntryChanged)?;
            if seen.mode != entry.mode
                || seen.size != entry.size
                || (supported(seen.mode)? == 0o040000) != entry.is_dir
                || roots.insert(full, *seen).is_some()
            {
                return Err(Error::EntryChanged);
            }
        }
        // A selected descendant is covered once by the selected ancestor, never by
        // a string prefix such as `docs` in `docs-old`.
        let mut distinct = BTreeMap::new();
        for (name, stamp) in roots {
            if name
                .match_indices('/')
                .any(|(i, _)| distinct.contains_key(&name[..i]))
            {
                continue;
            }
            distinct.insert(name, stamp);
        }
        self.0
            .retain(|d| d.path != selection.root && !child_of(&selection.root, &d.path));
        Ok(Confirmed(distinct))
    }
}

impl TransferSession {
    /// Remember only listings sent to the UI, not internal comparison reads.
    pub async fn read_listing(&mut self, remote: &str, request: u64) -> Result<Directory> {
        let directory = self.read_dir(remote).await?;
        self.listings.record(request, &directory);
        Ok(directory)
    }
    /// Explicit, one-use permission for these rows and the contents of selected
    /// directories. A lost receiver stops the worker before any further mutation.
    pub async fn remove_selection(
        &mut self,
        selection: &RemovalSelection,
    ) -> Result<RemovalReport> {
        let confirmed = self.listings.consume(selection)?;
        self.dispatch(|reply| Job::RemoveSelection(confirmed, reply))
            .await
    }
}

struct Step {
    path: String,
    attrs: Attrs,
    directory: bool,
    had_children: bool,
}

impl Sftp {
    async fn removal_attrs(&self, full: &str, kind: u32) -> Result<Attrs> {
        let (parent, _) = full.rsplit_once('/').ok_or(Error::InvalidRemotePath)?;
        // A link in the path must not silently redirect any operation. Never
        // REALPATH, OPENDIR or descend through a symlink leaf, even when dangling.
        self.exact_remote(if parent.is_empty() { "/" } else { parent }, true)
            .await?;
        if kind == 0o120000 {
            let attrs = control("inspect link", self.raw.lstat(full)).await?.attrs;
            if supported(attrs.permissions)? != kind {
                return Err(Error::EntryChanged);
            }
            Ok(attrs)
        } else {
            self.exact_remote(full, kind == 0o040000).await
        }
    }

    async fn plan_removal(
        &self,
        confirmed: Confirmed,
        reply: &Reply<RemovalReport>,
    ) -> Result<Vec<Step>> {
        let limits = TreeLimits::default();
        let limit = limits.max_entries.min(self.limits.max_entries);
        if confirmed.0.len() > limit {
            return Err(Error::Limit("SFTP deletion entries"));
        }
        let mut pending: Vec<_> = confirmed
            .0
            .into_iter()
            .map(|(name, stamp)| (name, stamp, 0usize))
            .collect();
        let mut steps = Vec::new();
        let gate = TransferGate::default();
        while let Some((full, stamp, depth)) = pending.pop() {
            active(reply)?;
            let kind = supported(stamp.mode)?;
            let attrs = self.removal_attrs(&full, kind).await?;
            if stamp.mode != attrs.permissions
                || stamp.size.is_some_and(|n| Some(n) != attrs.size)
                || stamp.modified.is_some_and(|n| Some(n) != attrs.mtime)
            {
                return Err(Error::EntryChanged);
            }
            let directory = kind == 0o040000;
            let mut had_children = false;
            if directory {
                active(reply)?;
                let handle = control("open removal directory", self.raw.opendir(&full))
                    .await?
                    .handle;
                let listing = self.read_entries(&handle, reply, Some(&gate)).await;
                let entries = combine(listing, self.close(&handle).await)?;
                had_children = !entries.is_empty();
                if (had_children && depth >= limits.max_depth)
                    || steps.len() + pending.len() + entries.len() + 1 > limit
                {
                    return Err(Error::Limit("SFTP deletion depth or entries"));
                }
                for entry in entries {
                    let name = join(&full, &entry.name)?;
                    pending.push((name, Stamp::from(&entry), depth + 1));
                }
            }
            steps.push(Step {
                path: full,
                attrs,
                directory,
                had_children,
            });
        }
        // Parents always precede their children in the plan. Delete in reverse.
        steps.reverse();
        Ok(steps)
    }

    async fn remove_step(&self, step: &Step, reply: &Reply<RemovalReport>) -> Result<()> {
        active(reply)?;
        let mut seen = self
            .removal_attrs(&step.path, supported(step.attrs.permissions)?)
            .await?;
        if step.had_children {
            // Removing our own children can change only these two stamp fields.
            // New children are NEVER chased: RMDIR must refuse the non-empty dir.
            seen.mtime = step.attrs.mtime;
            seen.size = step.attrs.size;
        }
        check_stamp(&seen, &step.attrs).map_err(|_| Error::EntryChanged)?;
        active(reply)?;
        if step.directory {
            control("remove selected directory", self.raw.rmdir(&step.path))
                .await
                .map(drop)
        } else {
            control("remove selected entry", self.raw.remove(&step.path))
                .await
                .map(drop)
        }
    }
    pub(super) async fn remove_confirmed(
        &self,
        confirmed: Confirmed,
        reply: &Reply<RemovalReport>,
    ) -> Result<RemovalReport> {
        let steps = self.plan_removal(confirmed, reply).await?;
        let mut report = RemovalReport {
            removed: 0,
            planned: steps.len(),
            stopped_at: None,
        };
        for step in steps {
            if self.remove_step(&step, reply).await.is_err() {
                report.stopped_at = Some(step.path);
                break;
            }
            report.removed += 1;
        }
        Ok(report)
    }
}

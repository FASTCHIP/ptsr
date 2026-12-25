//! One file, never a path. No serialized consent or reusable session IDs.
use std::sync::Arc;

mod link;
pub use link::{FileLink, FilePanel, file_pair};

pub const LIMIT: usize = 4 * 1024 * 1024;
pub const BLOCK: usize = 64 * 1024;

#[derive(Default, Clone, Copy)]
pub struct FilePolicy {
    pub send: bool,
    pub receive: bool,
}

impl FilePolicy {
    pub fn enabled(self) -> bool {
        self.send || self.receive
    }
}

pub struct MemoryFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

pub fn valid(name: &str, size: usize) -> bool {
    if !(1..=LIMIT).contains(&size)
        || name.is_empty()
        || name.len() > 96
        || name.trim() != name
        || name.starts_with('.')
        || name.ends_with('.')
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || "_-. ".contains(c))
    {
        return false;
    }
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let upper = stem.to_ascii_uppercase();
    !matches!(upper.as_str(), "AUX" | "CON" | "NUL" | "PRN")
        && !["COM", "LPT"].iter().any(|prefix| {
            upper
                .strip_prefix(prefix)
                .is_some_and(|s| s.chars().count() == 1 && s.chars().all(char::is_numeric))
        })
}

#[derive(Default, Clone)]
pub struct Generation(Arc<()>);

impl PartialEq for Generation {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone)]
pub enum FileState {
    Idle,
    Offered,
    Inspecting,
    Confirm { name: String, size: usize },
    Receiving,
    Sending,
    Complete,
}

#[derive(Clone)]
pub struct FileView {
    pub generation: Generation,
    pub policy: FilePolicy,
    pub state: FileState,
}

pub enum FileAction {
    Offer(MemoryFile),
    Inspect,
    Accept,
    Collect,
    Cancel,
}

pub struct FileCommand {
    pub generation: Generation,
    pub action: FileAction,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_clip_only_bounded_plain_names() {
        assert!(valid("Я.bin", LIMIT));
        assert!(!valid("a", LIMIT + 1));
        assert!(!valid("a", 0));
        for name in [
            "", ".", "../a", "a\\b", "C:a", "nul.txt", "LPT1", "a.", "x\0y",
        ] {
            assert!(!valid(name, 1));
        }
    }
}

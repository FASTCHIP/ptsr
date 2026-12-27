//! Pin the inode, not just its name. The first open is metadata-only.
use super::*;
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use std::os::unix::fs::MetadataExt;

pub(super) fn plain(path: &Path) -> bool {
    let Some(s) = path.to_str() else { return false };
    s.starts_with('/')
        && s.len() <= 4096
        && !["/dev/", "/sys/", "/proc/"]
            .iter()
            .any(|prefix| s.starts_with(prefix))
        && s[1..]
            .split('/')
            .all(|c| !matches!(c, "" | "." | "..") && !c.chars().any(char::is_control))
        && path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| valid(s, 1))
}

fn open(path: &Path, mode: OFlags) -> Option<File> {
    let fd = openat2(
        CWD,
        path,
        mode | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
    )
    .ok()?;
    Some(File::from(fd))
}

pub(super) struct Candidate {
    pub(super) path: PathBuf,
    pub(super) size: usize,
    held: File,
    stamp: (u64, u64, i64, i64, i64, i64),
}
fn stamp(f: &File) -> Option<(u64, u64, i64, i64, i64, i64)> {
    let m = f.metadata().ok()?;
    (m.is_file() && m.nlink() == 1 && m.ino() != 0).then_some((
        m.dev(),
        m.ino(),
        m.ctime(),
        m.ctime_nsec(),
        m.mtime(),
        m.mtime_nsec(),
    ))
}
pub(super) fn inspect(path: &Path) -> Option<Candidate> {
    inspect_bound(path, LIMIT)
}
pub(super) fn inspect_bound(path: &Path, bound: usize) -> Option<Candidate> {
    if !plain(path) {
        return None;
    }
    let held = open(path, OFlags::PATH)?;
    let size = usize::try_from(held.metadata().ok()?.len()).ok()?;
    if size > bound || !stream_valid(path.file_name()?.to_str()?, size) {
        return None;
    }
    Some(Candidate {
        path: path.to_owned(),
        size,
        stamp: stamp(&held)?,
        held,
    })
}
impl Candidate {
    fn current(&self, f: &File) -> bool {
        stamp(f) == Some(self.stamp) && f.metadata().is_ok_and(|m| m.len() == self.size as u64)
    }
    pub(super) fn validate_open(&self, f: &File) -> Option<()> {
        (self.current(f) && self.current(&open(&self.path, OFlags::PATH)?)).then_some(())
    }
    pub(super) fn open_stream(&self) -> Option<File> {
        use std::os::fd::AsRawFd;
        self.validate_open(&self.held)?;
        let f = File::open(format!("/proc/self/fd/{}", self.held.as_raw_fd())).ok()?;
        self.validate_open(&f)?;
        Some(f)
    }
    pub(super) fn read(self) -> Option<MemoryFile> {
        if !self.current(&self.held) || !self.current(&open(&self.path, OFlags::PATH)?) {
            return None;
        }
        // Reopen the pinned regular file, never a new path supplied during consent.
        use std::os::fd::AsRawFd;
        let file = File::open(format!("/proc/self/fd/{}", self.held.as_raw_fd())).ok()?;
        if !self.current(&file) {
            return None;
        }
        let mut bytes = Vec::with_capacity(self.size + 1);
        (&file)
            .take(self.size as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() != self.size
            || !self.current(&file)
            || !self.current(&open(&self.path, OFlags::PATH)?)
        {
            return None;
        }
        Some(MemoryFile {
            name: self.path.file_name()?.to_str()?.to_owned(),
            bytes,
        })
    }
}

#[test]
fn file_clip_linux_rechecks_inode_parents_links_and_edits() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("files");
    std::fs::create_dir(&dir).unwrap();
    let p = dir.join("report.txt");
    std::fs::write(&p, b"abc").unwrap();
    assert_eq!(inspect(&p).unwrap().read().unwrap().bytes, b"abc");
    let before = inspect(&p).unwrap();
    std::fs::write(&p, b"changed").unwrap();
    assert!(before.read().is_none());
    let before = inspect(&p).unwrap();
    std::fs::rename(&p, dir.join("old.txt")).unwrap();
    std::fs::write(&p, b"changed").unwrap();
    assert!(before.read().is_none());
    let link = root.path().join("linked");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    assert!(inspect(&link.join("report.txt")).is_none());
    std::fs::hard_link(&p, dir.join("hard.txt")).unwrap();
    assert!(inspect(&p).is_none());
    assert!(inspect(&dir).is_none() && !plain(Path::new("/proc/self/status")));
}

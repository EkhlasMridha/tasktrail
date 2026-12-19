//! TaskTrail's own folder remover (PLAN-32, 32.3.7): used for a deleted card's worktree
//! after it was renamed aside (`<folder>.deleting-<job>`) and for a card's data folder in
//! the project's `.trash`.
//!
//! - **It never follows a link.** Every entry is read with `symlink_metadata`. A symlink,
//!   a junction or any other reparse point (Windows) is removed as a link and never
//!   entered, so the shared `node_modules` store, the primary checkout's `node_modules` and
//!   anything else outside the folder stay as they are.
//! - **Long paths (Windows):** the standard library turns paths over 260 characters into
//!   `\\?\` paths itself for every file call, so deep `node_modules` paths are removed.
//! - **Read-only files:** on Windows the read-only attribute is cleared and the delete is
//!   tried again; on Unix the parent folder gets write permission and it is tried again.
//! - **Antivirus and indexers (Windows):** a sharing violation is retried a few times, and
//!   so is a folder that is "not empty" just after its last file went (Windows deletes
//!   lazily).
//! - **Progress:** the entries are counted first, then files and bytes removed are reported
//!   at most four times a second.
//! - **It refuses obvious mistakes:** it only runs on a path whose name holds `.deleting-`
//!   or that lies under a `.trash` folder.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Where a removal stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Progress {
    /// Entries (files, folders, links) removed so far.
    pub done: u64,
    /// Entries counted before starting.
    pub total: u64,
    /// Bytes of the removed files.
    pub bytes: u64,
}

/// Why a removal stopped: the entry that couldn't go, and the error.
#[derive(Debug)]
pub struct Failed {
    pub path: PathBuf,
    pub error: std::io::Error,
    pub progress: Progress,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "couldn't remove {}: {}", self.path.display(), self.error)
    }
}

impl std::error::Error for Failed {}

/// The suffix a worktree folder gets when it is moved aside for removal.
pub fn deleting_name(folder: &Path, job: &str) -> PathBuf {
    let name = folder.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    folder.with_file_name(format!("{name}.deleting-{job}"))
}

/// Whether the remover may run on `path`: a folder renamed aside for removal, or one under
/// a `.trash` folder. Anything else (a drive root, a repo, a home folder) is refused.
pub fn allowed(path: &Path) -> bool {
    let named = path.file_name().is_some_and(|n| n.to_string_lossy().contains(".deleting-"));
    let in_trash = path.parent().is_some_and(|p| p.ancestors().any(|a| a.file_name().is_some_and(|n| n == ".trash")));
    (named || in_trash) && path.components().count() > 2
}

/// Is this entry a link of any kind: a symlink, a junction, or (Windows) any other reparse
/// point? Those are removed as links and never entered.
fn is_link(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Counts what is under `path` (itself included), without following links: entries and
/// bytes. Listing is much faster than deleting, so the window can show a real bar.
pub fn count(path: &Path) -> (u64, u64) {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return (0, 0) };
    if is_link(&meta) || !meta.is_dir() {
        return (1, meta.len());
    }
    let mut entries = 1;
    let mut bytes = 0;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(list) = std::fs::read_dir(&dir) else { continue };
        for e in list.flatten() {
            let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
            entries += 1;
            if m.is_dir() && !is_link(&m) {
                stack.push(e.path());
            } else {
                bytes += m.len();
            }
        }
    }
    (entries, bytes)
}

/// How many times a passing error (antivirus, indexer, lazy delete) is retried.
const TRIES: u32 = 8;

/// A sharing violation, a lock violation, or (on a folder) "not empty" just after its last
/// entry went: these pass by themselves on Windows.
fn passing(e: &std::io::Error) -> bool {
    if cfg!(windows) {
        // 32 sharing violation, 33 lock violation, 145 directory not empty.
        matches!(e.raw_os_error(), Some(32 | 33 | 145))
    } else {
        false
    }
}

struct Remover<'a> {
    progress: Progress,
    last: Instant,
    report: &'a mut dyn FnMut(Progress),
}

impl Remover<'_> {
    fn tick(&mut self, bytes: u64) {
        self.progress.done += 1;
        self.progress.bytes += bytes;
        if self.last.elapsed() >= Duration::from_millis(250) {
            self.last = Instant::now();
            (self.report)(self.progress);
        }
    }

    fn fail(&self, path: &Path, error: std::io::Error) -> Failed {
        Failed { path: path.to_path_buf(), error, progress: self.progress }
    }

    /// Removes one entry that isn't a folder to enter: a file or a link.
    fn remove_leaf(&mut self, path: &Path, meta: &std::fs::Metadata) -> Result<(), Failed> {
        let dir_link = {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
                meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0
            }
            #[cfg(not(windows))]
            {
                false
            }
        };
        let bytes = if is_link(meta) { 0 } else { meta.len() };
        let mut fixed = false;
        let mut tries = 0;
        loop {
            // A junction or folder symlink (Windows) goes with remove_dir, which removes the
            // link only; everything else with remove_file. Neither follows the link.
            let r = if dir_link { std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path)) } else { std::fs::remove_file(path) };
            match r {
                Ok(()) => break,
                Err(e) if e.kind() == ErrorKind::NotFound => break,
                Err(e) if e.kind() == ErrorKind::PermissionDenied && !fixed => {
                    fixed = true;
                    make_removable(path);
                }
                Err(e) if passing(&e) && tries < TRIES => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(50 << tries.min(4)));
                }
                Err(e) => return Err(self.fail(path, e)),
            }
        }
        self.tick(bytes);
        Ok(())
    }

    fn remove_dir(&mut self, path: &Path) -> Result<(), Failed> {
        let list = match std::fs::read_dir(path) {
            Ok(l) => l,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                make_listable(path);
                std::fs::read_dir(path).map_err(|e| self.fail(path, e))?
            }
            Err(e) => return Err(self.fail(path, e)),
        };
        let entries: Vec<PathBuf> = list.flatten().map(|e| e.path()).collect();
        for child in entries {
            let meta = match std::fs::symlink_metadata(&child) {
                Ok(m) => m,
                // Gone while being walked: fine.
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(self.fail(&child, e)),
            };
            if meta.is_dir() && !is_link(&meta) {
                self.remove_dir(&child)?;
            } else {
                self.remove_leaf(&child, &meta)?;
            }
        }
        let mut fixed = false;
        let mut tries = 0;
        loop {
            match std::fs::remove_dir(path) {
                Ok(()) => break,
                Err(e) if e.kind() == ErrorKind::NotFound => break,
                Err(e) if e.kind() == ErrorKind::PermissionDenied && !fixed => {
                    fixed = true;
                    make_removable(path);
                }
                Err(e) if (passing(&e) || e.kind() == ErrorKind::DirectoryNotEmpty) && tries < TRIES => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(50 << tries.min(4)));
                    // Something appeared meanwhile (an indexer's file): remove it too.
                    if e.kind() == ErrorKind::DirectoryNotEmpty && tries == 2 {
                        return self.remove_dir(path);
                    }
                }
                Err(e) => return Err(self.fail(path, e)),
            }
        }
        self.tick(0);
        Ok(())
    }
}

/// Clears the read-only attribute (Windows), or gives the parent folder write permission
/// (Unix), so the entry can be deleted.
fn make_removable(path: &Path) {
    #[cfg(windows)]
    if let Ok(m) = std::fs::symlink_metadata(path) {
        let mut p = m.permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        let _ = std::fs::set_permissions(path, p);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = path.parent() {
            if let Ok(m) = std::fs::symlink_metadata(parent) {
                let mode = m.permissions().mode();
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(mode | 0o700));
            }
        }
    }
}

/// Gives a folder read and enter permission (Unix) so it can be listed.
fn make_listable(_path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = std::fs::symlink_metadata(_path) {
            let mode = m.permissions().mode();
            let _ = std::fs::set_permissions(_path, std::fs::Permissions::from_mode(mode | 0o700));
        }
    }
}

/// Removes `path` and everything under it, never following a link. `report` gets the
/// progress at most four times a second, and once at the end. A path the remover isn't
/// allowed to touch (see [`allowed`]) is refused; a path that is already gone is done.
pub fn remove(path: &Path, report: &mut dyn FnMut(Progress)) -> Result<Progress, Failed> {
    if !allowed(path) {
        return Err(Failed {
            path: path.to_path_buf(),
            error: std::io::Error::new(ErrorKind::InvalidInput, "the remover only deletes folders renamed for deletion or in TaskTrail's trash"),
            progress: Progress::default(),
        });
    }
    let Ok(meta) = std::fs::symlink_metadata(path) else { return Ok(Progress::default()) };
    let (total, _) = count(path);
    let mut r = Remover { progress: Progress { total, ..Progress::default() }, last: Instant::now(), report };
    (r.report)(r.progress);
    if meta.is_dir() && !is_link(&meta) {
        r.remove_dir(path)?;
    } else {
        r.remove_leaf(path, &meta)?;
    }
    r.progress.done = r.progress.done.max(r.progress.total);
    (r.report)(r.progress);
    Ok(r.progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tt-remove-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(unix)]
    fn link_dir(target: &Path, at: &Path) {
        std::os::unix::fs::symlink(target, at).unwrap();
    }

    #[cfg(windows)]
    fn link_dir(target: &Path, at: &Path) {
        junction::create(target, at).unwrap();
    }

    #[test]
    fn refuses_paths_not_marked_for_deletion() {
        let root = tmp("refuse");
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("a"), "a").unwrap();
        assert!(remove(&repo, &mut |_| {}).is_err());
        assert!(repo.join("a").exists());
        assert!(!allowed(Path::new("/")));
        assert!(!allowed(Path::new("/.trash")));
        assert!(allowed(&root.join(".trash").join("TT-1-job")));
        assert!(allowed(&deleting_name(&repo, "j1")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn never_deletes_through_a_link_and_reports_progress() {
        let root = tmp("links");
        // The canary: a folder outside, like the shared store or the primary checkout.
        let canary = root.join("canary");
        std::fs::create_dir_all(canary.join("pkg")).unwrap();
        std::fs::write(canary.join("pkg/index.js"), "keep me").unwrap();
        let tree = root.join("app.task");
        let nm = tree.join("node_modules");
        std::fs::create_dir_all(nm.join("a/b")).unwrap();
        for i in 0..50 {
            std::fs::write(nm.join(format!("a/b/f{i}.js")), "x".repeat(100)).unwrap();
        }
        link_dir(&canary, &nm.join("linked"));
        link_dir(&canary, &tree.join("deep-link"));
        #[cfg(unix)]
        std::os::unix::fs::symlink(canary.join("pkg/index.js"), nm.join("file-link.js")).unwrap();
        // A hard link: its other name must survive.
        let outside = root.join("store-file.js");
        std::fs::write(&outside, "stored").unwrap();
        std::fs::hard_link(&outside, nm.join("hard.js")).unwrap();

        let aside = deleting_name(&tree, "job1");
        std::fs::rename(&tree, &aside).unwrap();
        let mut reports = Vec::new();
        let p = remove(&aside, &mut |p| reports.push(p)).unwrap();
        assert!(!aside.exists());
        assert_eq!(std::fs::read_to_string(canary.join("pkg/index.js")).unwrap(), "keep me");
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "stored");
        assert_eq!(p.done, p.total);
        assert!(p.total >= 55, "{p:?}");
        assert!(p.bytes >= 5000, "{p:?}");
        assert_eq!(reports.last().unwrap().done, p.total);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn long_paths_and_read_only_entries() {
        let root = tmp("long");
        let tree = root.join(".trash").join("TT-9-job2");
        let mut deep = tree.clone();
        for i in 0..30 {
            deep = deep.join(format!("node_modules_level_{i:02}"));
        }
        std::fs::create_dir_all(&deep).unwrap();
        assert!(deep.as_os_str().len() > 260);
        std::fs::write(deep.join("f.txt"), "f").unwrap();
        let ro = tree.join("ro.txt");
        std::fs::write(&ro, "ro").unwrap();
        let mut perm = std::fs::metadata(&ro).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&ro, perm).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = tree.join("locked");
            std::fs::create_dir_all(&locked).unwrap();
            std::fs::write(locked.join("x"), "x").unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        }
        remove(&tree, &mut |_| {}).unwrap();
        assert!(!tree.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_folder_already_gone_is_done() {
        let root = tmp("gone");
        let p = remove(&root.join(".trash").join("nothing"), &mut |_| {}).unwrap();
        assert_eq!(p, Progress::default());
        let _ = std::fs::remove_dir_all(&root);
    }
}

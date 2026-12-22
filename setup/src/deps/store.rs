//! One project's store of dependency copies (PLAN-31, 31.3.2 layout, 31.3.6, 31.3.7):
//!
//! ```text
//! <store folder>/<repo-id>/
//!   index.json                 every copy: made from which branch, when, size, last used,
//!                              which worktrees use it; the sharing method found
//!   npm10-3f9c1a2b7d04e6f1/
//!     node_modules/            the stored install (never run, never edited)
//!     tasktrail.json           the copy's record and its file table
//!   npm10-3f9c1a2b7d04e6f1.lock   while one install makes it
//!   .incoming/                 copies being made, renamed into place when complete
//!   .trash/                    folders being deleted
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tasktrail_core::share::{self, Method, Mirror};
use tasktrail_core::store::write_atomic;

/// The file in a worktree's `node_modules` that says which copy it came from. Copied per
/// worktree, never stored.
pub const MARKER: &str = ".tasktrail-deps";

/// The package managers' own state files, which they rewrite in place: copied, never shared
/// (31.3.3).
pub const STATE_FILES: [&str; 4] = [".package-lock.json", ".yarn-integrity", ".yarn-state.yml", ".modules.yaml"];

/// Tool caches: skipped, so each worktree starts its own (31.3.3).
pub const CACHES: [&str; 2] = [".cache", ".vite"];

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// One copy in `index.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// `npm 10`, `Yarn classic`.
    pub pm: String,
    /// The branch of the worktree it was made from.
    pub branch: Option<String>,
    pub made_at: u64,
    pub last_used: u64,
    /// Bytes, as stored (shared files count once per copy).
    pub size: u64,
    pub files: u64,
    /// Worktrees whose `node_modules` came from it (paths with `/`).
    pub worktrees: Vec<String>,
    /// A stored file was edited since it was stored: not handed to new worktrees (31.3.6).
    pub changed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Index {
    /// The method found for this store and the worktrees' folder, probed once.
    pub method: Option<Method>,
    pub copies: BTreeMap<String, Entry>,
}

/// `tasktrail.json` in a copy's folder.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub format: u32,
    pub name: String,
    pub pm: String,
    pub branch: Option<String>,
    /// The worktree it was stored from (absolute links into it were rewritten).
    pub made_from: String,
    pub made_at: u64,
    pub method: Option<Method>,
    /// Every `node_modules` folder in the copy, relative to the Node project (`node_modules`,
    /// `packages/ui/node_modules` for workspaces).
    pub folders: Vec<String>,
    /// Every stored file: path (from the copy's folder), size, modified time (ns).
    pub files: Vec<(String, u64, u64)>,
}

/// What the marker in a worktree's `node_modules` says.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Marker {
    /// The copy's name (`npm10-<key>`).
    pub name: String,
    /// The store it came from.
    pub store: String,
    /// The files are shared with that copy (false: an install whose copy existed already).
    pub shared: bool,
}

impl Marker {
    /// The marker of a worktree's `node_modules`. A `node_modules` that is a link to a
    /// stored copy (`<store>/<copy>/node_modules`) has none of its own: the link says it.
    pub fn read(node_modules: &Path) -> Option<Marker> {
        if let Some(m) = Marker::of_link(node_modules) {
            return Some(m);
        }
        serde_json::from_slice(&std::fs::read(node_modules.join(MARKER)).ok()?).ok()
    }

    /// The marker a link to a stored copy stands for: the copy is the folder holding the
    /// target, the store the one above it. None for anything else.
    pub fn of_link(node_modules: &Path) -> Option<Marker> {
        let target = share::link_target(node_modules)?;
        let copy = target.parent()?;
        if !copy.join("tasktrail.json").is_file() {
            return None;
        }
        let name = copy.file_name()?.to_string_lossy().to_string();
        let store = copy.parent()?.display().to_string();
        Some(Marker { name, store, shared: true })
    }

    /// Writes the marker. Never through a link: that would write into the stored copy,
    /// which every linked worktree shares (the link is its marker).
    pub fn write(&self, node_modules: &Path) -> Result<()> {
        if share::is_link(node_modules) {
            return Ok(());
        }
        std::fs::write(node_modules.join(MARKER), serde_json::to_vec_pretty(self)?).with_context(|| format!("writing the marker in {}", node_modules.display()))
    }
}

/// A project's store.
#[derive(Debug, Clone)]
pub struct Store {
    /// `<store folder>/<repo-id>`.
    pub dir: PathBuf,
}

impl Store {
    pub fn new(folder: &Path, repo_id: &str) -> Store {
        Store { dir: folder.join(repo_id) }
    }

    pub fn copy_dir(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn index_path(&self) -> PathBuf {
        self.dir.join("index.json")
    }

    pub fn index(&self) -> Index {
        std::fs::read(self.index_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    /// Changes `index.json` under its lock (other processes, such as a Worktrunk hook's
    /// `tasktrail deps ensure`, write it too).
    pub fn update_index<T>(&self, f: impl FnOnce(&mut Index) -> T) -> Result<T> {
        std::fs::create_dir_all(&self.dir).with_context(|| format!("creating {}", self.dir.display()))?;
        let _lock = FileLock::acquire(&self.dir.join("index.json.lock"), "index", Duration::from_secs(30), &mut |_| {})?;
        let mut idx = self.index();
        let out = f(&mut idx);
        write_atomic(&self.index_path(), &serde_json::to_vec_pretty(&idx)?)?;
        Ok(out)
    }

    pub fn record(&self, name: &str) -> Option<Record> {
        serde_json::from_slice(&std::fs::read(self.copy_dir(name).join("tasktrail.json")).ok()?).ok()
    }

    /// The copy is complete (its folder and record are there), edited or not: what a linked
    /// worktree needs, since every linked worktree sees the same files anyway.
    pub fn complete(&self, name: &str) -> bool {
        self.copy_dir(name).is_dir() && self.record(name).is_some()
    }

    /// Worktrees whose `node_modules` is a link into the copy `name` now.
    pub fn linked_users(&self, name: &str) -> Vec<String> {
        let copy = self.copy_dir(name);
        self.index()
            .copies
            .get(name)
            .map(|e| e.worktrees.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|w| share::link_target(&Path::new(w).join("node_modules")).is_some_and(|t| same_dir(&t, &copy.join("node_modules"))))
            .collect()
    }

    /// The copy is complete and nobody edited a file in it: it may go to new worktrees.
    /// A changed copy is marked in the index.
    pub fn healthy(&self, name: &str) -> bool {
        let Some(record) = self.record(name) else { return false };
        if !self.copy_dir(name).is_dir() || self.index().copies.get(name).is_some_and(|e| e.changed) {
            return false;
        }
        let edited = changed_files(&self.copy_dir(name), &record);
        if !edited.is_empty() {
            let _ = self.update_index(|i| i.copies.entry(name.to_string()).or_default().changed = true);
            return false;
        }
        true
    }

    /// Stores `node_modules` folders of the Node project in `project` (relative paths in
    /// `folders`) as the copy `name`. Built in `.incoming/` by sharing (seconds, no extra
    /// disk) and renamed into place; the worktree's folders stay as they are. Returns false
    /// when a copy of that name appeared meanwhile (the new one is dropped).
    pub fn store(&self, name: &str, project: &Path, folders: &[String], opts: &Mirror, branch: Option<&str>, pm: &str) -> Result<bool> {
        let incoming = self.dir.join(".incoming").join(format!("{name}-{}-{}", std::process::id(), now()));
        let _ = share::remove_tree(&incoming);
        let built = (|| -> Result<Record> {
            for f in folders {
                let src = project.join(f);
                let dst = incoming.join(f);
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut o = opts.clone();
                o.skip.push(MARKER.into());
                share::mirror(&src, &dst, &o)?;
            }
            let files = share::file_table(&incoming)?;
            Ok(Record {
                format: 1,
                name: name.into(),
                pm: pm.into(),
                branch: branch.map(String::from),
                made_from: project.display().to_string().replace('\\', "/"),
                made_at: now(),
                method: Some(opts.method),
                folders: folders.to_vec(),
                files,
            })
        })();
        let record = match built {
            Ok(r) => r,
            Err(e) => {
                let _ = share::remove_tree(&incoming);
                return Err(e);
            }
        };
        let size: u64 = record.files.iter().map(|f| f.1).sum();
        let count = record.files.len() as u64;
        std::fs::write(incoming.join("tasktrail.json"), serde_json::to_vec(&record)?)?;
        let target = self.copy_dir(name);
        if target.exists() {
            self.trash(&incoming);
            return Ok(false);
        }
        if let Err(e) = share::rename_retry(&incoming, &target) {
            self.trash(&incoming);
            if target.exists() {
                return Ok(false);
            }
            return Err(e).with_context(|| format!("moving the new copy into {}", target.display()));
        }
        self.update_index(|i| {
            let e = i.copies.entry(name.to_string()).or_default();
            *e = Entry { pm: pm.into(), branch: branch.map(String::from), made_at: now(), last_used: now(), size, files: count, worktrees: e.worktrees.clone(), changed: false };
        })?;
        Ok(true)
    }

    /// Moves the edited copy `name` aside (`<name>-edited-<time>`), so a fresh install of
    /// the same dependencies can be stored under its name and shared whole again. Its
    /// entry moves with it. The worktrees on it keep their files (their own names) and
    /// their markers are renamed too, so they still say they are on the edited copy, and
    /// their next `ensure` gives them the new one. Cleanup deletes it like any copy.
    /// Returns the new name, None when `name` isn't an edited copy.
    pub fn retire(&self, name: &str) -> Result<Option<String>> {
        if !self.copy_dir(name).is_dir() || !self.index().copies.get(name).is_some_and(|e| e.changed) {
            return Ok(None);
        }
        // Linked worktrees point at the copy's folder: moving it would break them.
        if !self.linked_users(name).is_empty() {
            return Ok(None);
        }
        let new = format!("{name}-edited-{}", now());
        share::rename_retry(&self.copy_dir(name), &self.copy_dir(&new)).with_context(|| format!("moving the edited copy {name} aside"))?;
        let users = self.update_index(|i| {
            let e = i.copies.remove(name)?;
            let users = e.worktrees.clone();
            i.copies.insert(new.clone(), e);
            Some(users)
        })?;
        for w in users.unwrap_or_default() {
            let nm = Path::new(&w).join("node_modules");
            if let Some(mut m) = Marker::read(&nm).filter(|m| m.name == name) {
                m.name = new.clone();
                if let Err(e) = m.write(&nm) {
                    tracing::warn!("{e:#}");
                }
            }
        }
        Ok(Some(new))
    }

    /// Moves a folder into `.trash` and deletes it there. Removing a worktree's
    /// `node_modules` removes only its own names: stored copies keep their files.
    pub fn trash(&self, path: &Path) {
        if !path.exists() && !share::is_link(path) {
            return;
        }
        let bin = self.dir.join(".trash");
        let _ = std::fs::create_dir_all(&bin);
        let to = bin.join(format!("{}-{}-{}", path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), std::process::id(), now_nanos()));
        // Across drives a rename fails: delete in place (still only this folder's names).
        let gone = if share::rename_retry(path, &to).is_ok() { share::remove_tree(&to) } else { share::remove_tree(path) };
        if let Err(e) = gone {
            tracing::warn!("couldn't delete {}: {e:#}", path.display());
        }
    }

    /// Notes that `worktree` uses the copy `name` (and no other copy any more).
    pub fn note_use(&self, name: &str, worktree: &Path) -> Result<()> {
        let w = worktree.display().to_string().replace('\\', "/");
        self.update_index(|i| {
            for (n, e) in i.copies.iter_mut() {
                if n != name {
                    e.worktrees.retain(|x| x != &w);
                }
            }
            let e = i.copies.entry(name.to_string()).or_default();
            if !e.worktrees.contains(&w) {
                e.worktrees.push(w);
            }
            e.last_used = now();
        })
    }

    /// Notes that `worktree` uses no copy any more (it was deleted, PLAN-32 32.3.4), so
    /// `tasktrail deps status` is right at once instead of after the next cleanup.
    pub fn note_unuse(&self, worktree: &Path) -> Result<bool> {
        if !self.index_path().exists() {
            return Ok(false);
        }
        let w = worktree.display().to_string().replace('\\', "/");
        self.update_index(|i| {
            let mut found = false;
            for e in i.copies.values_mut() {
                let before = e.worktrees.len();
                e.worktrees.retain(|x| if cfg!(windows) { !x.eq_ignore_ascii_case(&w) } else { x != &w });
                found |= e.worktrees.len() != before;
            }
            found
        })
    }

    /// How many worktrees use the copy `name`.
    pub fn users(&self, name: &str) -> u32 {
        self.index().copies.get(name).map(|e| e.worktrees.len() as u32).unwrap_or(0)
    }

    /// A fresh folder in `.incoming` (made by the caller).
    pub fn incoming_dir(&self, what: &str) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        self.dir.join(".incoming").join(format!("{what}-{}-{}-{}", std::process::id(), now_nanos(), N.fetch_add(1, Ordering::Relaxed)))
    }

    /// The lock that keeps one change at a time in a worktree's Node project.
    pub fn tree_lock(&self, dir: &Path, holder: &str) -> Result<FileLock> {
        self.tree_lock_wait(dir, holder, Duration::from_secs(3600))
    }

    /// [`Store::tree_lock`], waiting at most `limit` (a delete waits 30 seconds for an
    /// install in the worktree, PLAN-32 32.3.4).
    pub fn tree_lock_wait(&self, dir: &Path, holder: &str, limit: Duration) -> Result<FileLock> {
        use sha2::{Digest, Sha256};
        let norm = dir.display().to_string().replace('\\', "/");
        let norm = if cfg!(windows) { norm.to_lowercase() } else { norm };
        let h: String = Sha256::digest(norm.as_bytes()).iter().take(8).map(|b| format!("{b:02x}")).collect();
        let locks = self.dir.join(".locks");
        std::fs::create_dir_all(&locks).with_context(|| format!("creating {}", locks.display()))?;
        FileLock::acquire(&locks.join(format!("worktree-{h}.lock")), holder, limit, &mut |_| {})
    }

    /// The method saved for this store, else a probe between it and `target` (saved).
    pub fn method(&self, target: &Path) -> Result<Method> {
        if let Some(m) = self.index().method {
            return Ok(m);
        }
        let m = share::probe(&self.dir, target)?;
        self.update_index(|i| i.method = Some(m))?;
        Ok(m)
    }
}

/// Two paths name the same folder (case and separators aside on Windows).
fn same_dir(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| {
        let s = p.display().to_string().replace('\\', "/");
        let s = s.trim_start_matches("//?/").trim_end_matches('/').to_string();
        if cfg!(windows) { s.to_lowercase() } else { s }
    };
    n(a) == n(b)
}

fn now_nanos() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

/// Files of a copy whose size or modified time differ from its record, or that are gone
/// (a hard-linked file shares them with its other names, so an edit anywhere shows).
pub fn changed_files(copy: &Path, record: &Record) -> Vec<String> {
    record
        .files
        .iter()
        .filter(|(p, size, mtime)| match std::fs::symlink_metadata(copy.join(p)) {
            Ok(m) => m.len() != *size || share::modified_ns(&m) != *mtime,
            Err(_) => true,
        })
        .map(|(p, _, _)| p.clone())
        .collect()
}

/// A lock file made with `create_new`, holding the pid, the start time and who holds it;
/// stale once that process is gone. Removed when dropped.
#[derive(Debug)]
pub struct FileLock {
    path: PathBuf,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LockInfo {
    pub pid: u32,
    pub started: u64,
    /// Who holds it, for "waiting for TK-12's install of the same dependencies".
    pub holder: String,
}

impl FileLock {
    /// Takes the lock, waiting at most `limit`. `waiting` is told who holds it (once per
    /// holder).
    pub fn acquire(path: &Path, holder: &str, limit: Duration, waiting: &mut dyn FnMut(&str)) -> Result<FileLock> {
        let start = Instant::now();
        let mut told = String::new();
        loop {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
                Ok(mut f) => {
                    use std::io::Write;
                    let info = LockInfo { pid: std::process::id(), started: now(), holder: holder.into() };
                    let _ = f.write_all(&serde_json::to_vec(&info).unwrap_or_default());
                    return Ok(FileLock { path: path.to_path_buf() });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let info: Option<LockInfo> = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok());
                    match info {
                        Some(i) if !process_alive(i.pid) => {
                            let _ = std::fs::remove_file(path);
                            continue;
                        }
                        // Half-written by a process that died between create and write.
                        None if std::fs::metadata(path).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() > Duration::from_secs(10)) => {
                            let _ = std::fs::remove_file(path);
                            continue;
                        }
                        Some(i) if i.holder != told => {
                            waiting(&i.holder);
                            told = i.holder;
                        }
                        _ => {}
                    }
                    if start.elapsed() > limit {
                        bail!("{} is still locked by {} after {} s", path.display(), told, limit.as_secs());
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                Err(e) => return Err(e).with_context(|| format!("making the lock {}", path.display())),
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Whether a process with this id runs.
pub fn process_alive(pid: u32) -> bool {
    if pid == std::process::id() {
        return true;
    }
    #[cfg(unix)]
    {
        // Signal 0 checks without sending anything.
        std::process::Command::new("kill").args(["-0", &pid.to_string()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
    }
    #[cfg(windows)]
    {
        let out = tasktrail_core::proc::command("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"]).output();
        out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains(&format!("\"{pid}\"")))
    }
    #[cfg(not(any(unix, windows)))]
    {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_waits_and_a_dead_holders_lock_is_taken() {
        let d = std::env::temp_dir().join(format!("tt-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("k.lock");
        let held = FileLock::acquire(&path, "TK-12", Duration::from_secs(1), &mut |_| {}).unwrap();
        let mut seen = vec![];
        let r = FileLock::acquire(&path, "TK-13", Duration::from_millis(500), &mut |h| seen.push(h.to_string()));
        assert!(r.is_err());
        assert_eq!(seen, ["TK-12"]);
        drop(held);
        assert!(!path.exists());
        // A lock whose process is gone is stale.
        std::fs::write(&path, serde_json::to_vec(&LockInfo { pid: 999_999_999, started: 0, holder: "old".into() }).unwrap()).unwrap();
        let _l = FileLock::acquire(&path, "new", Duration::from_secs(2), &mut |_| {}).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_deleted_worktree_is_forgotten_without_touching_copies() {
        let d = std::env::temp_dir().join(format!("tt-unuse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let store = Store::new(&d, "repo");
        assert!(!store.note_unuse(Path::new("/w/a")).unwrap(), "no index yet: nothing to do");
        store.note_use("c1", Path::new("/w/a")).unwrap();
        store.note_use("c1", Path::new("/w/b")).unwrap();
        assert_eq!(store.users("c1"), 2);
        assert!(store.note_unuse(Path::new("/w/a")).unwrap());
        assert_eq!(store.users("c1"), 1);
        assert!(store.index().copies.contains_key("c1"), "the copy itself stays for the existing cleanup");
        assert!(!store.note_unuse(Path::new("/w/a")).unwrap());
        let _ = std::fs::remove_dir_all(&d);
    }
}

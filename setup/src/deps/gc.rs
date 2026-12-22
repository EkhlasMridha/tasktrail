//! Cleanup of unused copies (PLAN-31, 31.3.14), and moving copies to a new store folder
//! (31.3.2). Deleting a copy is always safe for worktrees: each holds its own names for
//! its files.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use tasktrail_core::settings::DepsSettings;
use tasktrail_core::share;

use super::store::{changed_files, now, Entry, Marker, Store};

/// What a cleanup did, or would do with `dry_run`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gc {
    /// Copies deleted (name, why).
    pub deleted: Vec<(String, String)>,
    /// Copies kept (name, why).
    pub kept: Vec<(String, String)>,
    /// Bytes the deleted copies held (as stored).
    pub bytes: u64,
}

impl Gc {
    pub fn lines(&self, dry_run: bool) -> Vec<String> {
        let verb = if dry_run { "would delete" } else { "deleted" };
        let mut out: Vec<String> = self.deleted.iter().map(|(n, why)| format!("{verb} {n} ({why})")).collect();
        out.extend(self.kept.iter().map(|(n, why)| format!("kept {n} ({why})")));
        out
    }
}

fn norm(p: &str) -> String {
    let s = p.replace('\\', "/").trim_end_matches('/').to_string();
    if cfg!(any(windows, target_os = "macos")) { s.to_lowercase() } else { s }
}

/// The worktrees git knows for the repo (`git worktree list`), normalized.
fn git_worktrees(primary: &Path) -> Option<Vec<String>> {
    let out = tasktrail_core::proc::git(primary, &["worktree", "list", "--porcelain"]).ok()?;
    Some(out.lines().filter_map(|l| l.strip_prefix("worktree ")).map(norm).collect())
}

/// Still uses the copy `name`: the folder exists, is inside a worktree git knows, and its
/// `node_modules` says it came from that copy.
fn still_uses(dir: &str, name: &str, trees: Option<&[String]>) -> bool {
    let d = Path::new(dir);
    if !d.join("node_modules").is_dir() || !Marker::read(&d.join("node_modules")).is_some_and(|m| m.name == name) {
        return false;
    }
    match trees {
        Some(trees) => {
            let n = norm(dir);
            trees.iter().any(|t| n == *t || n.starts_with(&format!("{t}/")))
        }
        None => true,
    }
}

/// Cleans one project's store: copies nothing uses are deleted after `keep_days` since
/// they were last used, except the `keep_unused` most recently used; `max_gb` deletes the
/// edited and then the oldest unused first. Edited copies are kept for the days too (their
/// untouched packages are linked into new installs), never as recent ones. Half-made
/// copies, trash and stale locks go too.
pub fn gc(store: &Store, primary: &Path, deps: &DepsSettings, dry_run: bool) -> Result<Gc> {
    let mut report = Gc::default();
    if !store.dir.is_dir() {
        return Ok(report);
    }
    let trees = git_worktrees(primary);
    let now = now();
    // Copies on disk that the index lacks (a crash between the rename and the index).
    let on_disk: Vec<String> = std::fs::read_dir(&store.dir)
        .map(|d| d.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| !n.starts_with('.')).collect())
        .unwrap_or_default();
    let mut index = store.index();
    for name in &on_disk {
        if !index.copies.contains_key(name) {
            match store.record(name) {
                Some(r) => {
                    index.copies.insert(name.clone(), Entry { pm: r.pm, branch: r.branch, made_at: r.made_at, last_used: r.made_at, size: r.files.iter().map(|f| f.1).sum(), files: r.files.len() as u64, worktrees: vec![], changed: false });
                }
                None => {
                    report.deleted.push((name.clone(), "incomplete".into()));
                }
            }
        }
    }
    // Who still uses each copy, and whether its files changed.
    let mut unused: Vec<(String, Entry)> = Vec::new();
    for (name, e) in index.copies.iter_mut() {
        e.worktrees.retain(|w| still_uses(w, name, trees.as_deref()));
        if !e.changed {
            if let Some(r) = store.record(name) {
                if !changed_files(&store.copy_dir(name), &r).is_empty() {
                    e.changed = true;
                }
            }
        }
        if !store.copy_dir(name).is_dir() {
            continue;
        }
        if e.worktrees.is_empty() {
            unused.push((name.clone(), e.clone()));
        } else {
            report.kept.push((name.clone(), format!("used by {} worktree{}", e.worktrees.len(), if e.worktrees.len() == 1 { "" } else { "s" })));
        }
    }
    // Index entries whose folder is gone.
    index.copies.retain(|n, _| store.copy_dir(n).is_dir());
    unused.sort_by(|a, b| b.1.last_used.cmp(&a.1.last_used));
    let mut delete: Vec<(String, String)> = Vec::new();
    let mut kept_unused = 0;
    for (name, e) in &unused {
        let days = now.saturating_sub(e.last_used) / 86_400;
        // An edited copy isn't handed out whole any more, but its untouched packages are
        // still linked into new installs: kept for the days, never as a recent one.
        if e.changed {
            if days >= deps.keep_days as u64 {
                delete.push((name.clone(), format!("a file in it was edited; unused for {days} days")));
            } else {
                report.kept.push((name.clone(), format!("a file in it was edited; its other packages are still used, unused for {days} of {} days", deps.keep_days)));
            }
            continue;
        }
        if kept_unused < deps.keep_unused as usize {
            kept_unused += 1;
            report.kept.push((name.clone(), "one of the most recently used".into()));
        } else if days >= deps.keep_days as u64 {
            delete.push((name.clone(), format!("unused for {days} days")));
        } else {
            report.kept.push((name.clone(), format!("unused for {days} of {} days", deps.keep_days)));
        }
    }
    if let Some(max) = deps.max_gb {
        let limit = max as u64 * 1_073_741_824;
        let mut total: u64 = index.copies.iter().filter(|(n, _)| !delete.iter().any(|(d, _)| d == *n)).map(|(_, e)| e.size).sum();
        // Edited copies first, then the oldest.
        let mut order: Vec<&(String, Entry)> = unused.iter().rev().collect();
        order.sort_by_key(|(_, e)| !e.changed);
        for (name, e) in order {
            if total <= limit {
                break;
            }
            if delete.iter().any(|(d, _)| d == name) {
                continue;
            }
            delete.push((name.clone(), format!("the store is over {max} GB")));
            report.kept.retain(|(k, _)| k != name);
            total = total.saturating_sub(e.size);
        }
    }
    for (name, why) in delete {
        report.bytes += index.copies.get(&name).map(|e| e.size).unwrap_or(0);
        report.deleted.push((name, why));
    }
    if dry_run {
        return Ok(report);
    }
    let gone: BTreeSet<String> = report.deleted.iter().map(|(n, _)| n.clone()).collect();
    store.update_index(|i| {
        for (name, e) in &index.copies {
            if gone.contains(name) {
                i.copies.remove(name);
            } else {
                let entry = i.copies.entry(name.clone()).or_default();
                // Keep uses noted since the index was read.
                let mut w = e.worktrees.clone();
                for x in &entry.worktrees {
                    if !w.contains(x) && still_uses(x, name, trees.as_deref()) {
                        w.push(x.clone());
                    }
                }
                *entry = Entry { worktrees: w, ..e.clone() };
            }
        }
        i.copies.retain(|n, _| store.copy_dir(n).is_dir() && !gone.contains(n));
    })?;
    for name in &gone {
        store.trash(&store.copy_dir(name));
    }
    let gone: Vec<String> = gone.into_iter().collect();
    if let Err(e) = super::packages::forget(store, &gone) {
        tracing::warn!("the package catalogue still lists deleted copies: {e:#}");
    }
    tidy(store);
    Ok(report)
}

/// Leftovers: half-made folders in `.incoming` older than a day, anything in `.trash`,
/// and lock files whose process is gone.
fn tidy(store: &Store) {
    let old = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().unwrap_or_default() > Duration::from_secs(86_400));
    for (dir, all) in [(store.dir.join(".incoming"), false), (store.dir.join(".trash"), true)] {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if all || old(&e.path()) {
                let _ = share::remove_tree(&e.path());
            }
        }
    }
    for dir in [store.dir.clone(), store.dir.join(".locks")] {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "lock") {
                let info: Option<super::store::LockInfo> = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok());
                if info.is_some_and(|i| !super::store::process_alive(i.pid)) {
                    let _ = std::fs::remove_file(&p);
                }
            }
        }
    }
}

/// Whether a store folder holds no copies any more (for draining old folders).
pub fn is_empty(folder: &Path) -> bool {
    std::fs::read_dir(folder)
        .map(|d| {
            d.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).all(|project| {
                std::fs::read_dir(project.path())
                    .map(|p| p.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).all(|c| c.file_name().to_string_lossy().starts_with('.')))
                    .unwrap_or(true)
            })
        })
        .unwrap_or(true)
}

/// "Move existing copies" (31.3.2): renames every copy in `from` into `to` (the same
/// drive: instant, and the files stay shared). A copy whose name `to` has already stays
/// (cleanup drains it). Returns how many moved.
pub fn move_copies(from: &Path, to: &Path) -> Result<usize> {
    let mut moved = 0;
    for project in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))?.flatten() {
        if project.file_type().is_ok_and(|t| t.is_dir()) {
            moved += move_project_copies(from, to, &project.file_name().to_string_lossy())?;
        }
    }
    Ok(moved)
}

/// [`move_copies`] for one project's subfolder.
pub fn move_project_copies(from: &Path, to: &Path, id: &str) -> Result<usize> {
    let mut moved = 0;
    {
        let (old, new) = (Store::new(from, id), Store::new(to, id));
        if !old.dir.is_dir() || tasktrail_core::paths::same_dir(&old.dir, &new.dir) {
            return Ok(0);
        }
        std::fs::create_dir_all(&new.dir).with_context(|| format!("creating {}", new.dir.display()))?;
        let idx = old.index();
        for (name, e) in &idx.copies {
            let (src, dst) = (old.copy_dir(name), new.copy_dir(name));
            if !src.is_dir() || dst.exists() {
                continue;
            }
            // Worktrees linked into the copy follow it (`deps.layout = link`).
            let linked = old.linked_users(name);
            share::rename_retry(&src, &dst).with_context(|| format!("moving {} to {}", src.display(), dst.display()))?;
            for w in linked {
                let nm = Path::new(&w).join("node_modules");
                if let Err(e) = share::remove_link(&nm).and_then(|_| share::link_dir(&dst.join("node_modules"), &nm)) {
                    tracing::warn!("{w}: its node_modules link wasn't moved with {name}: {e:#} (`tasktrail deps ensure` there links it again)");
                }
            }
            new.update_index(|i| {
                i.copies.insert(name.clone(), e.clone());
                if i.method.is_none() {
                    i.method = idx.method;
                }
            })?;
            old.update_index(|i| {
                i.copies.remove(name);
            })?;
            moved += 1;
        }
    }
    Ok(moved)
}

/// Removes an old store folder once it holds no copies (31.3.2).
pub fn remove_if_empty(folder: &Path) -> bool {
    if !folder.is_dir() || !is_empty(folder) {
        return false;
    }
    share::remove_tree(folder).is_ok()
}

/// The old store folders still worth handing out from or draining.
pub fn old_dirs(global: &tasktrail_core::settings::GlobalDeps, data_dir: &Path) -> Vec<PathBuf> {
    global.old_dirs.iter().map(|d| super::folder::expand(d, data_dir)).filter(|d| d.is_dir()).collect()
}

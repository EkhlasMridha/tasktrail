//! The real disk use of a store and its worktrees (PLAN-31, 31.3.14): a file's space is
//! counted once, by its file id, however many names it has. Explorer and `du` on one
//! worktree count every name at full size.

use std::collections::HashSet;
use std::path::Path;

use tasktrail_core::share;

use super::store::Store;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    /// Bytes on disk, each file once.
    pub real: u64,
    /// Bytes as tools count them: every name at full size.
    pub apparent: u64,
    /// What deleting each copy would free now (its files no worktree also names).
    pub copies: Vec<(String, u64)>,
}

fn walk(dir: &Path, seen: &mut HashSet<(u64, u64)>, u: &mut Usage, only_mine: &mut u64) {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_symlink() {
                continue;
            }
            if t.is_dir() {
                stack.push(e.path());
                continue;
            }
            let Ok(m) = e.metadata() else { continue };
            u.apparent += m.len();
            let path = e.path();
            match share::file_id(&path) {
                Some(id) if !seen.insert(id) => {}
                _ => {
                    u.real += m.len();
                    if share::link_count(&path) <= 1 {
                        *only_mine += m.len();
                    }
                }
            }
        }
    }
}

/// The store's copies and the worktrees `index.json` lists as using them.
pub fn usage(store: &Store) -> Usage {
    let mut u = Usage::default();
    let mut seen = HashSet::new();
    let index = store.index();
    for name in index.copies.keys() {
        let mut freed = 0;
        walk(&store.copy_dir(name), &mut seen, &mut u, &mut freed);
        u.copies.push((name.clone(), freed));
    }
    let mut ignore = 0;
    for e in index.copies.values() {
        for w in &e.worktrees {
            walk(&Path::new(w).join("node_modules"), &mut seen, &mut u, &mut ignore);
        }
    }
    u
}

/// `1.2 GB`, `340 MB`.
pub fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1024.0 { format!("{:.1} GB", mb / 1024.0) } else { format!("{mb:.0} MB") }
}

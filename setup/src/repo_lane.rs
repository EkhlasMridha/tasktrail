//! Git's own worktree records, changed one at a time per repo (PLAN-34 34.3.7, pick 8).
//!
//! `git worktree add`, `list`, `remove` and `prune` read and write files under
//! `.git/worktrees/`: a hundred approvals at once made a hundred `worktree add` race, and a
//! `worktree list` read a `locked` file another was writing. These steps take tens of
//! milliseconds; each takes its turn per repo, first come first served. Filling a new
//! worktree with files, the slow part, runs outside the turn, in parallel.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};

#[derive(Default)]
struct Lane {
    next: u64,
    serving: u64,
}

struct Lanes {
    lanes: Mutex<HashMap<PathBuf, Lane>>,
    turn: Condvar,
}

fn lanes() -> &'static Lanes {
    static L: OnceLock<Lanes> = OnceLock::new();
    L.get_or_init(|| Lanes { lanes: Mutex::new(HashMap::new()), turn: Condvar::new() })
}

thread_local! {
    /// Repos whose turn this thread holds: a step inside another takes no second turn.
    static HELD: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

/// This thread's turn at the repo's worktree records, until it is dropped.
pub struct Turn {
    dir: Option<PathBuf>,
}

/// Waits for the repo's turn (first come first served) and holds it.
pub fn turn(dir: &Path) -> Turn {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if HELD.with(|h| h.borrow().contains(&dir)) {
        return Turn { dir: None };
    }
    let l = lanes();
    let mut lanes = l.lanes.lock().unwrap_or_else(|e| e.into_inner());
    let lane = lanes.entry(dir.clone()).or_default();
    let ticket = lane.next;
    lane.next += 1;
    while lanes.get(&dir).is_some_and(|lane| lane.serving != ticket) {
        lanes = l.turn.wait(lanes).unwrap_or_else(|e| e.into_inner());
    }
    drop(lanes);
    HELD.with(|h| h.borrow_mut().push(dir.clone()));
    Turn { dir: Some(dir) }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let Some(dir) = self.dir.take() else { return };
        HELD.with(|h| h.borrow_mut().retain(|d| *d != dir));
        let l = lanes();
        let mut lanes = l.lanes.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(lane) = lanes.get_mut(&dir) {
            lane.serving += 1;
        }
        drop(lanes);
        l.turn.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_at_a_time_per_repo_in_order_and_again_inside() {
        let dir = std::env::temp_dir().join(format!("tt-lane-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let busy = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let most = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (dir, busy, most) = (dir.clone(), busy.clone(), most.clone());
                std::thread::spawn(move || {
                    let _t = turn(&dir);
                    // A step inside the turn takes no second one (no deadlock).
                    let _inner = turn(&dir);
                    let now = busy.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                    most.fetch_max(now, std::sync::atomic::Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    busy.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(most.load(std::sync::atomic::Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

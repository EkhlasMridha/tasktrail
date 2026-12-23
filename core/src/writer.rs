//! Card and board files written behind the daemon's event loop (PLAN-34 34.3.3 item 3,
//! pick 2): one writer thread takes them, merges writes to the same file (the newest
//! wins), and writes each, still to a temporary file and renamed. The loop never waits on
//! the disk for them.
//!
//! A card's delete drops its pending writes and waits for one under way, and nothing is
//! written under a deleted card's folder after, so a deleted card can't come back. A clean
//! stop writes everything out (`flush`); a hard kill can lose the last ~100 ms.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// `boards.json` is written at most this often: a burst of board changes is one write.
/// Cards go at once; writes to one card that queue while the writer is busy merge.
const GATHER: Duration = Duration::from_millis(100);

#[derive(Default)]
struct State {
    /// Path → its newest bytes, and the order paths first came in.
    pending: HashMap<PathBuf, Vec<u8>>,
    order: Vec<PathBuf>,
    /// The file being written now.
    writing: Option<PathBuf>,
    /// Folders of deleted cards: nothing more is written under them.
    dead: HashSet<PathBuf>,
}

pub struct Writer {
    state: Mutex<State>,
    changed: Condvar,
}

impl std::fmt::Debug for Writer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Writer")
    }
}

impl Writer {
    /// A writer and its thread.
    pub fn start() -> Arc<Writer> {
        let w = Arc::new(Writer { state: Mutex::new(State::default()), changed: Condvar::new() });
        let me = w.clone();
        let _ = std::thread::Builder::new().name("store-writer".into()).spawn(move || me.run());
        w
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `bytes` will be written to `path` (replacing any write of it still waiting).
    pub fn put(&self, path: PathBuf, bytes: Vec<u8>) {
        let mut s = self.lock();
        if s.dead.iter().any(|d| path.starts_with(d)) {
            return;
        }
        if s.pending.insert(path.clone(), bytes).is_none() {
            s.order.push(path);
        }
        self.changed.notify_all();
    }

    /// A folder is going away (a deleted card): its waiting writes are dropped, a write
    /// under way finishes first, and nothing is written there after.
    pub fn forget(&self, dir: &Path) {
        let mut s = self.lock();
        s.dead.insert(dir.to_path_buf());
        s.pending.retain(|p, _| !p.starts_with(dir));
        s.order.retain(|p| !p.starts_with(dir));
        while s.writing.as_ref().is_some_and(|p| p.starts_with(dir)) {
            s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// A forgotten folder is in use again (an archived card came back, or its folder
    /// didn't move): writes under it go through.
    pub fn revive(&self, dir: &Path) {
        self.lock().dead.remove(dir);
    }

    /// Writes `path` now if a write of it waits (to read the file back as it will be).
    pub fn write_now(&self, path: &Path) {
        let bytes = {
            let mut s = self.lock();
            while s.writing.as_deref() == Some(path) {
                s = self.changed.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            s.order.retain(|p| p != path);
            s.pending.remove(path)
        };
        if let Some(bytes) = bytes {
            if let Err(e) = crate::store::write_atomic(path, &bytes) {
                tracing::warn!("{} not written: {e:#}", path.display());
            }
        }
    }

    /// Waits until everything given so far is written (a clean stop, a project read again).
    pub fn flush(&self) {
        let mut s = self.lock();
        self.changed.notify_all();
        while !s.pending.is_empty() || s.writing.is_some() {
            let (next, _) = self.changed.wait_timeout(s, Duration::from_millis(20)).unwrap_or_else(|e| e.into_inner());
            s = next;
        }
    }

    /// Writes waiting now.
    pub fn waiting(&self) -> usize {
        self.lock().pending.len()
    }

    fn run(&self) {
        // When each `boards.json` was last written: one goes out at most every 100 ms; a
        // newer one waiting meanwhile replaces it (cards go at once, merged while busy).
        let mut boards_at: HashMap<PathBuf, std::time::Instant> = HashMap::new();
        loop {
            let next = {
                let mut s = self.lock();
                loop {
                    let due = s.order.iter().position(|p| !is_boards(p) || boards_at.get(p).is_none_or(|t| t.elapsed() >= GATHER));
                    if let Some(i) = due {
                        let path = s.order.remove(i);
                        if let Some(bytes) = s.pending.remove(&path) {
                            s.writing = Some(path.clone());
                            break (path, bytes);
                        }
                        continue;
                    }
                    // Nothing due: wait for more, or for the next boards.json to be due.
                    s = if s.order.is_empty() {
                        self.changed.wait(s).unwrap_or_else(|e| e.into_inner())
                    } else {
                        self.changed.wait_timeout(s, Duration::from_millis(10)).unwrap_or_else(|e| e.into_inner()).0
                    };
                }
            };
            let (path, bytes) = next;
            let t = crate::metrics::start();
            if let Err(e) = crate::store::write_atomic(&path, &bytes) {
                tracing::warn!("{} not written: {e:#}", path.display());
            }
            if is_boards(&path) {
                boards_at.insert(path.clone(), std::time::Instant::now());
            }
            if let Some(t) = t {
                let kind = if is_boards(&path) { "boards_write_behind" } else { "card_write_behind" };
                crate::metrics::took(kind, t, format_args!(""));
            }
            self.lock().writing = None;
            self.changed.notify_all();
        }
    }
}

fn is_boards(p: &Path) -> bool {
    p.file_name().is_some_and(|n| n == "boards.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_merge_a_delete_drops_them_and_flush_writes_the_rest() {
        let dir = std::env::temp_dir().join(format!("tt-writer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let w = Writer::start();
        let card = dir.join("cards").join("TT-1");
        for i in 0..50 {
            w.put(card.join("card.json"), format!("{i}").into_bytes());
        }
        w.put(dir.join("boards.json"), b"boards".to_vec());
        w.flush();
        assert_eq!(std::fs::read_to_string(card.join("card.json")).unwrap(), "49");
        assert_eq!(std::fs::read_to_string(dir.join("boards.json")).unwrap(), "boards");
        // Deleted: what waits is dropped, and later writes don't bring it back.
        w.put(card.join("card.json"), b"late".to_vec());
        w.forget(&card);
        std::fs::remove_dir_all(&card).unwrap();
        w.put(card.join("card.json"), b"later".to_vec());
        w.flush();
        assert!(!card.exists());
        // Written now, to read back.
        let other = dir.join("cards").join("TT-2").join("card.json");
        w.put(other.clone(), b"now".to_vec());
        w.write_now(&other);
        assert_eq!(std::fs::read_to_string(&other).unwrap(), "now");
        // A burst of board writes: the first at once, the newest within 100 ms after.
        let boards = dir.join("p").join("boards.json");
        w.put(boards.clone(), b"1".to_vec());
        std::thread::sleep(Duration::from_millis(20));
        w.put(boards.clone(), b"2".to_vec());
        w.put(boards.clone(), b"3".to_vec());
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(std::fs::read_to_string(&boards).unwrap(), "3");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

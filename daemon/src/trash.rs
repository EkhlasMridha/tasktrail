//! A deleted card's data folder (PLAN-32, 32.3.5): moved out of `cards/` at once, so the
//! card can't come back on the next start, and removed off the event loop.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tasktrail_core::store::Store;
use tasktrail_setup::remove_tree;
use tracing::{info, warn};

/// A short id for a delete: no `-` in it (the trash folder is `<card>-<job>`).
pub(crate) fn new_job_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..10].to_string()
}

/// Moves the card's folder to the trash. When that fails (a session file still open on
/// Windows a moment after its program stopped), `card.json` is marked so the loader skips
/// it, and the rename is tried again for up to 30 seconds. Returns where the folder is
/// (or will be) in the trash, or `None` when it is still in `cards/` and marked.
pub(crate) fn move_card_out(store: &Store, project: &str, card: &str, job: &str) -> Option<PathBuf> {
    match store.trash_card(project, card, job) {
        Ok(p) => Some(p),
        Err(e) => {
            warn!(project, card, "card folder not moved to the trash yet: {e:#}");
            if let Err(e) = store.mark_deleting(project, card, job) {
                warn!(project, card, "card not marked as deleted either: {e:#}");
            }
            None
        }
    }
}

/// Tries the rename again with a growing pause (0.25 s doubling to 4 s) for `limit`.
pub(crate) fn retry_move(store: &Store, project: &str, card: &str, job: &str, limit: Duration) -> Option<PathBuf> {
    let start = Instant::now();
    let mut wait = Duration::from_millis(250);
    loop {
        // A new card took the id meanwhile (it was imported again): its folder stays.
        if store.card_dir(project, card).exists() && !store.is_deleting(project, card, job) {
            return Some(store.trashed_card(project, card, job));
        }
        match store.trash_card(project, card, job) {
            Ok(p) => return Some(p),
            Err(e) if start.elapsed() >= limit => {
                warn!(project, card, "card folder still not moved to the trash: {e:#}");
                return None;
            }
            Err(_) => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_secs(4));
            }
        }
    }
}

/// Removes a folder in the trash with TaskTrail's remover, retrying for `limit` while
/// something holds it.
pub(crate) fn remove_trashed(path: &Path, limit: Duration, report: &mut dyn FnMut(remove_tree::Progress)) -> Result<remove_tree::Progress, remove_tree::Failed> {
    let start = Instant::now();
    let mut wait = Duration::from_millis(250);
    loop {
        match remove_tree::remove(path, report) {
            Ok(p) => return Ok(p),
            Err(f) if start.elapsed() >= limit || f.error.kind() == std::io::ErrorKind::InvalidInput => return Err(f),
            Err(_) => {
                std::thread::sleep(wait);
                wait = (wait * 2).min(Duration::from_secs(4));
            }
        }
    }
}

/// At start: every project's trash is emptied, except folders of jobs still to finish
/// (`keep`), and cards still marked as being deleted are moved out and removed.
pub(crate) fn sweep(store: &Store, keep: &[String]) {
    for p in store.projects() {
        for (card, job) in store.deleting_cards(&p.id) {
            if keep.contains(&job) {
                continue;
            }
            if let Some(path) = retry_move(store, &p.id, &card, &job, Duration::ZERO) {
                info!(project = p.id, card, "a card deleted earlier was moved to the trash");
                let _ = remove_tree::remove(&path, &mut |_| {});
            }
        }
        for (path, job) in store.trash_entries(&p.id) {
            if keep.contains(&job) {
                continue;
            }
            match remove_tree::remove(&path, &mut |_| {}) {
                Ok(_) => info!(project = p.id, folder = %path.display(), "trash emptied"),
                Err(f) => warn!(project = p.id, "trash not emptied: {f}"),
            }
        }
    }
}

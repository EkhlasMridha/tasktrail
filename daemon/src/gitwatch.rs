//! Background git updates (PLAN.md, Step 7): the cards' branches are checked again when
//! git's refs change on disk (a commit, a push or a fetch from this machine, debounced),
//! and every project with a window open is fetched every `git.fetch_minutes` (15 by
//! default, 0 = never).

use std::path::Path;
use std::time::{Duration, Instant};

use ::notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tracing::{debug, info, warn};

use crate::state::{Daemon, Event};

/// Refs must be quiet this long before the branches are checked.
const SETTLE: Duration = Duration::from_millis(1500);
/// How often the timer looks for a project that is due.
const TICK: Duration = Duration::from_secs(60);

/// A path that means a ref moved: under `refs/`, `packed-refs`, or `HEAD`; not a lock file.
fn is_ref_change(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name.ends_with(".lock") {
        return false;
    }
    let p = path.to_string_lossy().replace('\\', "/");
    name == "packed-refs" || name == "HEAD" || p.contains("/refs/")
}

impl Daemon {
    /// Watches the project's `.git` refs; each change is told to the daemon.
    pub(crate) fn watch_git(&mut self, project: &str) {
        let Some(p) = self.projects.get(project) else { return };
        let git = Path::new(&p.state.meta.repo_path).join(".git");
        if !git.is_dir() {
            // A linked worktree or a missing repo: nothing to watch here.
            return;
        }
        let mut watchers = Vec::new();
        let targets = [(git.join("refs"), RecursiveMode::Recursive), (git.clone(), RecursiveMode::NonRecursive)];
        for (dir, mode) in targets {
            let events = self.events.clone();
            let id = project.to_string();
            let made = RecommendedWatcher::new(
                move |res: ::notify::Result<::notify::Event>| {
                    let Ok(ev) = res else { return };
                    if matches!(ev.kind, EventKind::Access(_)) || !ev.paths.iter().any(|p| is_ref_change(p)) {
                        return;
                    }
                    let _ = events.blocking_send(Event::GitRefs { project: id.clone() });
                },
                Config::default(),
            );
            match made.and_then(|mut w| w.watch(&dir, mode).map(|()| w)) {
                Ok(w) => watchers.push(w),
                Err(e) => warn!(project, "not watching {}: {e}", dir.display()),
            }
        }
        if !watchers.is_empty() {
            self.git_watchers.insert(project.to_string(), watchers);
        }
    }

    /// Refs changed: wait until they are quiet, then check once.
    pub(crate) fn on_git_refs(&mut self, project: String) {
        if !self.projects.contains_key(&project) || !self.git_pending.insert(project.clone()) {
            return;
        }
        let events = self.events.clone();
        tokio::spawn(async move {
            tokio::time::sleep(SETTLE).await;
            let _ = events.send(Event::GitSettled { project }).await;
        });
    }

    pub(crate) fn on_git_settled(&mut self, project: &str) {
        self.git_pending.remove(project);
        if !self.projects.contains_key(project) {
            return;
        }
        debug!(project, "git refs changed: checking branches");
        if let Err(e) = self.refresh_placements_for(None, project, false, "refs") {
            warn!(project, "branches not checked: {e:#}");
        }
        self.look_at_reviews(project);
        // A worktree whose branch moved gets its dependencies again once the check says
        // which moved (merges.rs, `Refreshed`; PLAN-34 34.3.2 item 7).
    }

    pub(crate) fn start_git_timer(&self) {
        let events = self.events.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(TICK);
            tick.tick().await;
            loop {
                tick.tick().await;
                if events.send(Event::GitTick).await.is_err() {
                    break;
                }
            }
        });
    }

    /// Fetches each project that has a window open and hasn't been fetched for
    /// `git.fetch_minutes`.
    pub(crate) fn on_git_tick(&mut self) {
        // Projects nobody has had open for 10 minutes leave memory (PLAN-34 pick 4).
        self.drop_idle_projects();
        if self.deps_gc_all_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(86_400)) {
            self.deps_gc_all_at = Some(Instant::now());
            self.deps_gc_all();
        }
        let minutes = self.store.global_settings().git.fetch_minutes;
        if minutes == 0 {
            return;
        }
        let every = Duration::from_secs(u64::from(minutes) * 60);
        let now = Instant::now();
        let open: Vec<String> = self.projects.iter().filter(|(_, p)| !p.subscribers.is_empty()).map(|(id, _)| id.clone()).collect();
        self.git_fetched.retain(|id, _| open.contains(id));
        for id in open {
            // The first look starts the clock: opening a project already checks git.
            let due = match self.git_fetched.get(&id) {
                Some(at) => now.duration_since(*at) >= every,
                None => {
                    self.git_fetched.insert(id.clone(), now);
                    false
                }
            };
            if due {
                self.git_fetched.insert(id.clone(), now);
                info!(project = id, "background fetch");
                if let Err(e) = self.refresh_placements(None, &id, true) {
                    warn!(project = id, "background fetch failed: {e:#}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ref_moves_count() {
        assert!(is_ref_change(Path::new("C:/r/.git/refs/heads/feature/x")));
        assert!(is_ref_change(Path::new("C:/r/.git/packed-refs")));
        assert!(is_ref_change(Path::new(r"C:\r\.git\HEAD")));
        assert!(!is_ref_change(Path::new("C:/r/.git/refs/heads/x.lock")));
        assert!(!is_ref_change(Path::new("C:/r/.git/index")));
        assert!(!is_ref_change(Path::new("C:/r/.git/objects/ab/cdef")));
    }
}

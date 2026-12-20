//! Shared dependencies in the flow (PLAN-31, 31.3.4 and 31.3.6): a branch move or a
//! check run notices a changed lockfile and gives the worktree the matching stored copy,
//! or a fresh install. With the worktree's dev server or checks running, nothing changes
//! under them: the card says to restart the dev server, and the next start does it.

use std::path::Path;

use tasktrail_core::model::{CheckState, Workspace};
use tasktrail_core::settings::SetupProvider;
use tasktrail_setup::deps;
use tasktrail_setup::Ctx;
use tracing::warn;

use crate::state::{Daemon, Event};
use crate::work::WorkEvent;

/// The note a card gets when its dependencies changed under a running dev server.
pub const RESTART_NOTE: &str = "dependencies changed: restart the dev server to use them";

/// Brings a worktree's dependencies up to date if its lockfile inputs changed (off the
/// event loop). `running`: its dev server or checks run, so only the note is set.
/// Returns the changed workspace, or None when nothing changed.
pub(crate) fn refresh_one(ctx: &Ctx, ws: &Workspace, running: bool) -> Option<Workspace> {
    if !deps::wanted(ctx, ws) || !deps::inputs_changed(ctx, ws) {
        return None;
    }
    let mut ws = ws.clone();
    if running {
        let mut state = ws.deps.clone().unwrap_or_default();
        if state.note.as_deref() == Some(RESTART_NOTE) {
            return None;
        }
        state.note = Some(RESTART_NOTE.into());
        state.line = RESTART_NOTE.into();
        ws.deps = Some(state);
        return Some(ws);
    }
    let adopt = matches!(ws.provider, SetupProvider::Script | SetupProvider::Worktrunk);
    deps::for_workspace(ctx, &mut ws, adopt, false, &mut |_| {});
    Some(ws)
}

/// A project's store folder is cleaned at most this often after git activity.
const GC_EVERY: std::time::Duration = std::time::Duration::from_secs(600);

/// The store folders every registered project uses with these global settings (and its
/// own settings, or `own` in their place for one project).
fn folders_in_use(store: &tasktrail_core::store::Store, global: &tasktrail_core::settings::GlobalDeps, own: Option<(&str, &tasktrail_core::settings::ProjectSettings)>) -> Vec<std::path::PathBuf> {
    let data = store.data_dir();
    store
        .projects()
        .iter()
        .filter_map(|r| store.load_meta(&r.id).ok())
        .map(|m| {
            let settings = match own {
                Some((id, s)) if id == m.id => s.clone(),
                _ => m.settings.clone(),
            };
            let p = deps::folder::Project::new(&m.name, Path::new(&m.repo_path), &settings);
            deps::folder::choose(&p, global, data, &deps::folder::RealDisks).0
        })
        .collect()
}

/// Adds folders to `old_dirs` (no duplicates).
fn add_old(global: &mut tasktrail_core::settings::GlobalDeps, dirs: Vec<std::path::PathBuf>) {
    for d in dirs {
        let s = d.display().to_string();
        if !global.old_dirs.iter().any(|o| tasktrail_core::paths::same_dir(Path::new(o), &d)) {
            global.old_dirs.push(s);
        }
    }
}

impl Daemon {
    /// Global settings are about to be saved: store folders no project uses any more go
    /// into `old_dirs` (31.3.2, pick 19).
    pub(crate) fn deps_global_change(&self, new: &mut tasktrail_core::settings::GlobalSettings) {
        let old = self.store.global_settings();
        if old.deps.store_dir == new.deps.store_dir && old.deps.drive_dirs == new.deps.drive_dirs {
            return;
        }
        let before = folders_in_use(&self.store, &old.deps, None);
        let after = folders_in_use(&self.store, &new.deps, None);
        add_old(&mut new.deps, deps::left_behind(&before, &after));
    }

    /// A project's settings are about to be saved: a store folder it leaves goes into the
    /// global `old_dirs` when no other project uses it.
    pub(crate) fn deps_project_change(&self, project: &str, old: &tasktrail_core::settings::ProjectSettings, new: &tasktrail_core::settings::ProjectSettings) {
        if old.deps.store == new.deps.store && old.setup.worktree_path == new.setup.worktree_path {
            return;
        }
        let mut global = self.store.global_settings();
        let before = folders_in_use(&self.store, &global.deps, Some((project, old)));
        let after = folders_in_use(&self.store, &global.deps, Some((project, new)));
        let left = deps::left_behind(&before, &after);
        if left.is_empty() {
            return;
        }
        add_old(&mut global.deps, left);
        if let Err(e) = self.store.save_global_settings(&global) {
            warn!(project, "the old shared dependencies folder wasn't noted: {e:#}");
        }
    }

    /// The data folder moves (31.3.2, pick 22): `deps` stays where it is. Projects that use
    /// the default folder and are on another drive than the new data folder keep sharing
    /// from the old one, set as their own folder; for the others the old one drains.
    /// Returns the names of the projects that were given the old folder.
    pub(crate) fn deps_data_move(&mut self, settings: &mut tasktrail_core::settings::GlobalSettings, target: &Path) -> Vec<String> {
        let old_dir = deps::folder::default_dir(self.store.data_dir());
        if settings.deps.own_dir().is_some() || !old_dir.is_dir() {
            return vec![];
        }
        let target_vol = tasktrail_core::volume::of(target).ok();
        let mut pinned = Vec::new();
        let mut drains = false;
        for r in self.store.projects() {
            let Ok(mut meta) = self.store.load_meta(&r.id) else { continue };
            let p = deps::folder::Project::new(&meta.name, Path::new(&meta.repo_path), &meta.settings);
            if deps::folder::choose(&p, &settings.deps, self.store.data_dir(), &deps::folder::RealDisks).1 != deps::folder::Source::Default {
                continue;
            }
            let other_drive = match (tasktrail_core::volume::of(&p.worktrees_dir).ok(), &target_vol) {
                (Some(a), Some(b)) => a.id != b.id,
                _ => false,
            };
            if other_drive && meta.settings.deps.shared {
                meta.settings.deps.store = Some(old_dir.display().to_string());
                if self.store.save_meta(&meta).is_ok() {
                    if let Some(p) = self.projects.get_mut(&meta.id) {
                        p.state.meta.settings.deps.store = meta.settings.deps.store.clone();
                    }
                    pinned.push(meta.name.clone());
                }
            } else {
                drains = true;
            }
        }
        if drains {
            add_old(&mut settings.deps, vec![old_dir]);
        }
        pinned
    }

    /// Cleans a project's stored copies in the background (31.3.14); at most every ten
    /// minutes unless `now`.
    pub(crate) fn deps_gc(&mut self, project: &str, now: bool) {
        let at = std::time::Instant::now();
        if !now && self.deps_gc_at.get(project).is_some_and(|t| at.duration_since(*t) < GC_EVERY) {
            return;
        }
        self.deps_gc_at.insert(project.to_string(), at);
        self.deps_gc_many(vec![project.to_string()]);
    }

    /// Cleans every registered project's copies (when the daemon starts, and daily).
    pub(crate) fn deps_gc_all(&mut self) {
        // Backups of deleted work older than the setting go too (PLAN-32 32.3.3).
        self.sweep_backups();
        let ids: Vec<String> = self.store.projects().into_iter().map(|r| r.id).collect();
        let at = std::time::Instant::now();
        for id in &ids {
            self.deps_gc_at.insert(id.clone(), at);
        }
        self.deps_gc_many(ids);
    }

    fn deps_gc_many(&mut self, ids: Vec<String>) {
        let store = self.store.clone();
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let global = store.global_settings();
            let mut drained = Vec::new();
            for id in ids {
                let Ok(meta) = store.load_meta(&id) else { continue };
                let (done, gone) = deps::gc_project(&meta.name, &meta.id, Path::new(&meta.repo_path), &meta.settings, &global.deps, store.data_dir(), false);
                for (dir, r) in done {
                    for line in r.lines(false).iter().filter(|l| l.starts_with("deleted")) {
                        tracing::info!(project = id, store = %dir.display(), "shared dependencies: {line}");
                    }
                }
                drained.extend(gone);
            }
            drained.sort();
            drained.dedup();
            if !drained.is_empty() {
                let _ = events.blocking_send(Event::Work(WorkEvent::DepsDrained { dirs: drained }));
            }
        });
    }

    /// Old store folders that are empty now leave `old_dirs`.
    pub(crate) fn on_deps_drained(&mut self, dirs: Vec<String>) {
        let mut g = self.store.global_settings();
        let before = g.deps.old_dirs.len();
        g.deps.old_dirs.retain(|d| !dirs.contains(d) || Path::new(d).is_dir() && !deps::gc::is_empty(Path::new(d)));
        if g.deps.old_dirs.len() != before {
            if let Err(e) = self.store.save_global_settings(&g) {
                warn!("old shared dependencies folders not dropped: {e:#}");
            }
        }
    }

    /// "Move existing copies" (31.3.2): every project's copies in old store folders on the
    /// same drive as its folder now are renamed into it.
    pub(crate) fn move_deps_copies(&mut self, client: crate::state::ClientId) {
        let store = self.store.clone();
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let global = store.global_settings();
            let olds = deps::gc::old_dirs(&global.deps, store.data_dir());
            let mut moved = 0;
            let mut errors = Vec::new();
            for r in store.projects() {
                let Ok(meta) = store.load_meta(&r.id) else { continue };
                let p = deps::folder::Project::new(&meta.name, Path::new(&meta.repo_path), &meta.settings);
                let (to, _) = deps::folder::choose(&p, &global.deps, store.data_dir(), &deps::folder::RealDisks);
                let Ok(to_vol) = tasktrail_core::volume::of(&to) else { continue };
                for from in &olds {
                    if tasktrail_core::volume::of(from).is_ok_and(|v| v.id == to_vol.id) {
                        match deps::gc::move_project_copies(from, &to, &meta.id) {
                            Ok(n) => moved += n,
                            Err(e) => errors.push(format!("{e:#}")),
                        }
                    }
                }
            }
            let gone: Vec<String> = global.deps.old_dirs.iter().filter(|d| deps::gc::remove_if_empty(Path::new(d)) || !Path::new(d).exists()).cloned().collect();
            let mut text = format!("Moved {moved} stored cop{} into the new shared dependencies folder", if moved == 1 { "y" } else { "ies" });
            if !errors.is_empty() {
                text = format!("{text}; not moved: {}", errors.join("; "));
            }
            let _ = events.blocking_send(Event::Work(WorkEvent::Notice { client, text }));
            if !gone.is_empty() {
                let _ = events.blocking_send(Event::Work(WorkEvent::DepsDrained { dirs: gone }));
            }
        });
    }

    /// Works out the settings group's view of a project's shared dependencies (off the
    /// event loop: it walks the store for the real disk use).
    pub(crate) fn send_deps_status(&mut self, client: crate::state::ClientId, project: &str) -> anyhow::Result<()> {
        let global = self.store.global_settings();
        let data_dir = self.store.data_dir().to_path_buf();
        let p = self.project_mut(project)?;
        let meta = p.state.meta.clone();
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let v = deps::status_view(&meta.name, &meta.id, Path::new(&meta.repo_path), &meta.settings, &global.deps, &data_dir, true);
            let status = tasktrail_proto::DepsStatusView { lines: v.lines, refused: v.refused, suggestion: v.suggestion, drive: v.drive };
            let _ = events.blocking_send(Event::Work(WorkEvent::DepsStatus { client, project: meta.id, status }));
        });
        Ok(())
    }

    /// After git's refs moved: every card worktree of the project whose lockfile inputs
    /// changed gets its dependencies again (31.3.6).
    ///
    /// `moved`: only the worktrees of these branches, the ones whose tip moved (PLAN-34
    /// 34.3.2 item 7); `None`: every worktree.
    pub(crate) fn deps_after_refs(&mut self, project: &str, moved: Option<&std::collections::HashSet<String>>) {
        let Ok((ctx, _, _)) = self.work_ctx(project) else { return };
        if !ctx.settings.deps.shared {
            return;
        }
        let Some(p) = self.projects.get(project) else { return };
        // Seen worktrees by their folder as compared (case and slashes on Windows): a set,
        // not a search of a list per card.
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut cards: Vec<(String, Workspace, bool)> = Vec::new();
        for c in p.state.cards.values() {
            let Some(ws) = c.workspace.as_ref().filter(|w| moved.is_none_or(|m| m.contains(&w.branch))) else { continue };
            let Some(ws) = Some(ws).filter(|w| !w.missing && !w.in_primary && Path::new(&w.worktree).is_dir()) else { continue };
            // Cards sharing a worktree: once.
            if !seen.insert(path_key(&ws.worktree)) {
                continue;
            }
            let running = self.dev_session(&c.id).is_some() || c.checks.as_ref().is_some_and(|k| k.state == CheckState::Running);
            cards.push((c.id.clone(), ws.clone(), running));
        }
        // Removed worktrees leave copies unused: clean up now and then.
        self.deps_gc(project, false);
        if cards.is_empty() {
            return;
        }
        let events = self.events.clone();
        let project = project.to_string();
        tokio::task::spawn_blocking(move || {
            for (card, ws, running) in cards {
                let mut ctx = ctx.clone();
                ctx.deps.holder = card.clone();
                if let Some(ws) = refresh_one(&ctx, &ws, running) {
                    let _ = events.blocking_send(Event::Work(WorkEvent::Deps { project: project.clone(), card, ws: Box::new(ws) }));
                }
            }
        });
    }

    /// A worktree's dependencies changed off the event loop: saved (the card row and the
    /// timeline follow).
    pub(crate) fn on_deps_done(&mut self, project: &str, card: &str, ws: Workspace) {
        // The card may have moved on meanwhile (another worktree, or none); only the
        // dependency fields change, the rest of the workspace stays as it is now.
        let current = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.workspace.clone());
        let Some(mut cur) = current.filter(|w| w.same_worktree(&ws)) else { return };
        cur.deps = ws.deps;
        cur.installed |= ws.installed;
        if let Err(e) = self.save_workspace(project, card, cur) {
            warn!(project, card, "dependencies not saved on the card: {e:#}");
        }
    }
}

/// A worktree folder as `same_path` compares it (slashes, case), for a set.
fn path_key(p: &str) -> String {
    p.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_core::model::WorkspaceOrigin;

    #[test]
    fn a_running_dev_server_gets_the_note_not_a_new_folder() {
        let root = std::env::temp_dir().join(format!("tt-daemon-deps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let tree = root.join("app.x");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join("package.json"), r#"{"dependencies":{"a":"1"}}"#).unwrap();
        std::fs::write(tree.join("package-lock.json"), "{}").unwrap();
        let mut settings = tasktrail_core::settings::ProjectSettings::default();
        settings.deps.shared = true;
        let ctx = Ctx {
            primary: root.join("app"),
            origin: None,
            settings,
            global: Default::default(),
            groups: Default::default(),
            deps: deps::DepsCtx { repo_id: "p".into(), name: "app".into(), data_dir: root.join("data"), holder: "TK-1".into() },
        };
        let ws = Workspace {
            branch: "x".into(),
            worktree: tree.display().to_string(),
            origin: WorkspaceOrigin::Existing,
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: SetupProvider::Builtin,
            installed: true,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        };
        let noted = refresh_one(&ctx, &ws, true).unwrap();
        assert_eq!(noted.deps.as_ref().and_then(|d| d.note.as_deref()), Some(RESTART_NOTE));
        assert!(!tree.join("node_modules").exists(), "nothing changes under a running dev server");
        assert!(refresh_one(&ctx, &noted, true).is_none(), "the note is set once");
        let _ = std::fs::remove_dir_all(&root);
    }
}

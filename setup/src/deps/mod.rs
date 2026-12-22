//! Shared dependencies (PLAN-31): every worktree keeps a real `node_modules` folder whose
//! files are clones of, or hard links to, one stored copy per set of dependencies.
//!
//! - [`detect`]: the package manager and what sharing does for it (31.3.9).
//! - [`key`]: the dependency fingerprint (31.3.1).
//! - [`folder`]: where the store is, kept on each project's drive (31.3.2).
//! - [`store`]: the copies, their records and locks.
//! - [`ensure()`]: reuse a copy or install and store one (31.3.4, 31.3.5).
//! - [`packages`]: the package catalogue, so an install for a new lockfile installs only
//!   the packages the store hasn't got.

pub mod detect;
pub mod ensure;
pub mod folder;
pub mod gc;
pub mod key;
pub mod packages;
pub mod scan;
pub mod store;
pub mod usage;
pub mod worktrunk;

use std::path::Path;

use anyhow::Result;
use tasktrail_core::model::ProjectMeta;
use tasktrail_core::settings::{GlobalDeps, ProjectSettings};
use tasktrail_core::share;
use tasktrail_core::store::Store as DataStore;

pub use ensure::{ensure, Ctx, Done, Options, Report};

/// Removes the `node_modules` links in a worktree (the merge worktrees' junction to the
/// primary checkout, 31.3.8) before the worktree is removed, and checks they are gone.
/// A real `node_modules` folder is left alone: removing it removes only its own names.
pub fn unlink(worktree: &Path) -> Result<()> {
    share::remove_link(&worktree.join("node_modules"))?;
    // Subfolder projects one level down (`web/node_modules`).
    if let Ok(entries) = std::fs::read_dir(worktree) {
        for e in entries.flatten() {
            if e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name() != "node_modules" && e.file_name() != ".git" {
                share::remove_link(&e.path().join("node_modules"))?;
            }
        }
    }
    Ok(())
}

/// Checks a project's shared-dependency settings before they are saved (31.3.2): only when
/// they, or where its worktrees go, changed, so a drive that changed later never blocks
/// saving other settings. The error says why and what to pick instead.
pub fn check_project_save(meta: &ProjectMeta, new: &ProjectSettings, global: &GlobalDeps, data_dir: &Path) -> Result<(), folder::Refused> {
    let old = &meta.settings;
    if old.deps == new.deps && old.setup.worktree_path == new.setup.worktree_path {
        return Ok(());
    }
    let p = folder::Project::new(&meta.name, Path::new(&meta.repo_path), new);
    folder::check_project_settings(&p, global, data_dir, &folder::RealDisks)
}

/// Checks new global store folders against every project that would use them (picks 18
/// and 21).
pub fn check_global_save(store: &DataStore, new: &GlobalDeps, old: &GlobalDeps) -> Result<(), folder::Refused> {
    if new == old {
        return Ok(());
    }
    let projects: Vec<folder::Project> = store
        .projects()
        .iter()
        .filter_map(|r| store.load_meta(&r.id).ok())
        .map(|m| folder::Project::new(&m.name, Path::new(&m.repo_path), &m.settings))
        .collect();
    folder::check_global_settings(new, old, store.data_dir(), &projects, &folder::RealDisks)
}

/// What the daemon passes with a workspace context so a worktree can get shared
/// dependencies.
#[derive(Debug, Clone, Default)]
pub struct DepsCtx {
    /// The project id; empty: dependencies stay with the install command.
    pub repo_id: String,
    /// The project's shown name.
    pub name: String,
    pub data_dir: std::path::PathBuf,
    /// Who works in the worktree (a card id), for "waiting for TK-12's install".
    pub holder: String,
}

/// Shared dependencies apply to this workspace: on for the project, a project TaskTrail
/// knows, and not the primary checkout (its `node_modules` is yours).
pub fn wanted(ctx: &crate::workspace::Ctx, ws: &tasktrail_core::model::Workspace) -> bool {
    ctx.settings.deps.shared && !ctx.deps.repo_id.is_empty() && !ws.in_primary && Path::new(&ws.worktree).is_dir()
}

/// The `ensure` context for a workspace.
pub fn ensure_ctx(ctx: &crate::workspace::Ctx, ws: &tasktrail_core::model::Workspace) -> Ctx {
    let name = if ctx.deps.name.is_empty() { ctx.primary.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default() } else { ctx.deps.name.clone() };
    Ctx {
        repo_id: ctx.deps.repo_id.clone(),
        name,
        primary: ctx.primary.clone(),
        settings: ctx.settings.clone(),
        global: ctx.global.deps.clone(),
        data_dir: ctx.deps.data_dir.clone(),
        holder: if ctx.deps.holder.is_empty() { ws.branch.clone() } else { ctx.deps.holder.clone() },
        branch: Some(ws.branch.clone()),
    }
}

/// Gives the workspace's worktree its dependencies and records what happened in
/// `ws.deps` (the card row, the timeline). A failure is a note, never an error: the
/// worktree is there either way. Returns notes for the user.
pub fn for_workspace(ctx: &crate::workspace::Ctx, ws: &mut tasktrail_core::model::Workspace, adopt: bool, fresh: bool, progress: &mut dyn FnMut(&str)) -> Vec<String> {
    use tasktrail_core::model::DepsState;
    let dctx = ensure_ctx(ctx, ws);
    let tree = std::path::PathBuf::from(&ws.worktree);
    let inputs = quick_inputs(&tree, &ctx.settings);
    match ensure::ensure(&dctx, &tree, Options { fresh, adopt }, progress) {
        Ok(reports) if reports.is_empty() => {
            ws.deps = None;
            vec![]
        }
        Ok(reports) => {
            let mut notes: Vec<String> = Vec::new();
            let mut state = DepsState { inputs, ..DepsState::default() };
            let lines: Vec<String> = reports.iter().map(|r| r.line()).collect();
            let first = reports.iter().find(|r| matches!(r.done, Done::Shared { .. } | Done::Installed { .. } | Done::Current { .. })).unwrap_or(&reports[0]);
            match &first.done {
                Done::Shared { copy, .. } | Done::Current { copy } | Done::Installed { copy, .. } => {
                    let shared = !matches!(first.done, Done::Installed { stored: false, .. });
                    state.shared = shared;
                    state.copy = Some(copy.clone());
                    state.worktrees = first.users.max(1);
                    state.linked = shared && first.linked;
                    // A link or hard links: an install in place would change the stored copy.
                    state.hard_links = shared && (first.linked || first.method == Some(tasktrail_core::share::Method::Hardlink));
                }
                Done::Own { .. } => {}
            }
            state.label = reports.iter().map(|r| r.label.clone()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(", ");
            for r in &reports {
                if let Some(refused) = &r.refused {
                    state.note = Some(refused.message.clone());
                }
                notes.extend(r.notes.iter().cloned());
                if r.notes.iter().any(|n| n == ensure::EDITED_NOTE) {
                    state.note = Some(ensure::EDITED_NOTE.into());
                }
                if r.adopted && ws.provider == tasktrail_core::settings::SetupProvider::Worktrunk {
                    notes.push("Worktrunk's install hook installed this worktree's node_modules: change its post-start.install command to `tasktrail deps ensure .` so new worktrees reuse stored copies".into());
                }
            }
            // A Current report changes nothing worth a timeline line.
            state.line = if reports.iter().all(|r| matches!(r.done, Done::Current { .. })) { String::new() } else { lines.join("; ") };
            ws.installed = true;
            ws.deps = Some(state);
            notes.splice(0..0, lines.into_iter().filter(|l| !l.contains("are current")));
            notes
        }
        Err(e) => {
            let text = format!("dependencies not set up: {e:#}");
            let mut state = ws.deps.clone().unwrap_or_default();
            state.note = Some(text.clone());
            state.line = text.clone();
            ws.deps = Some(state);
            vec![text]
        }
    }
}

/// A quick fingerprint of the lockfile inputs of every Node project in a worktree (no
/// Node or package manager calls): a change means [`for_workspace`] has work to do.
pub fn quick_inputs(worktree: &Path, settings: &ProjectSettings) -> String {
    let mut parts = Vec::new();
    for rel in scan::node_projects(worktree, &settings.deps) {
        let dir = if rel.is_empty() { worktree.to_path_buf() } else { worktree.join(&rel) };
        let Some(det) = detect::detect(&dir) else { continue };
        let env = key::KeyEnv { os: String::new(), arch: String::new(), node_abi: String::new(), pm_major: det.major.map(|m| m.to_string()).unwrap_or_default() };
        let inputs = key::KeyInputs { root: worktree.to_path_buf(), key_files: settings.deps.key_files.clone(), workspace_dirs: scan::workspace_dirs(&det) };
        if let Ok(k) = key::key(&det, &env, &inputs) {
            parts.push(format!("{rel}={k}"));
        }
    }
    parts.join(",")
}

/// The workspace's lockfile inputs changed since its dependencies were last set (or were
/// never set): checked cheaply on a branch move (31.3.6).
pub fn inputs_changed(ctx: &crate::workspace::Ctx, ws: &tasktrail_core::model::Workspace) -> bool {
    let now = quick_inputs(Path::new(&ws.worktree), &ctx.settings);
    match &ws.deps {
        Some(d) => d.inputs != now,
        None => !now.is_empty(),
    }
}

/// What the settings group and `tasktrail deps status` show for a project (31.3.15).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusView {
    pub lines: Vec<String>,
    /// Why no store folder can be used, when that is so.
    pub refused: Option<String>,
    /// A folder on the right drive, for a one-confirm fix.
    pub suggestion: Option<String>,
    /// That drive, for "the folder for that whole drive".
    pub drive: Option<String>,
}

/// Works out the status of a project's shared dependencies. `primary`: its primary
/// checkout; `disk_use`: also count the real disk use (walks every stored file).
pub fn status_view(name: &str, repo_id: &str, primary: &Path, settings: &ProjectSettings, global: &GlobalDeps, data_dir: &Path, disk_use: bool) -> StatusView {
    let mut v = StatusView::default();
    let p = folder::Project::new(name, primary, settings);
    match tasktrail_core::volume::of(&p.worktrees_dir) {
        Ok(vol) => v.lines.push(format!("Worktrees: {} (on {})", p.worktrees_dir.display(), vol.label())),
        Err(e) => v.lines.push(format!("Worktrees: {} (drive unknown: {e:#})", p.worktrees_dir.display())),
    }
    let (dir, source) = folder::choose(&p, global, data_dir, &folder::RealDisks);
    v.lines.push(format!("Store: {} ({})", dir.display(), source.label()));
    if dir.starts_with(primary) {
        v.lines.push("The store is inside the primary checkout (git ignores it): tools started there that scan its folders, such as Tailwind's content globs or some test runners, could pick up the stored packages".into());
    }
    match folder::check(&p, &dir, &folder::RealDisks) {
        Ok(m) => v.lines.push(format!("Files are shared as {}", m.label())),
        Err(r) => {
            v.refused = Some(r.message.clone());
            v.suggestion = r.suggestion.map(|s| s.display().to_string());
            v.drive = r.drive;
        }
    }
    let found: Vec<String> = scan::node_projects(primary, &settings.deps)
        .iter()
        .map(|rel| {
            let d = if rel.is_empty() { primary.to_path_buf() } else { primary.join(rel) };
            let at = if rel.is_empty() { ".".to_string() } else { rel.clone() };
            match detect::detect(&d) {
                Some(det) if det.shares() => format!("{at} ({})", det.label()),
                Some(det) => format!("{at} ({}: shares through its own store)", det.label()),
                None => format!("{at} (no lockfile)"),
            }
        })
        .collect();
    v.lines.push(if found.is_empty() { "Node projects: none found in the primary checkout".into() } else { format!("Node projects: {}", found.join(", ")) });
    if settings.deps.key_files.is_empty() && detect::package_json(primary).is_some_and(|pkg| ["dependencies", "devDependencies"].iter().any(|f| pkg.get(*f).and_then(|d| d.get("prisma").or_else(|| d.get("@prisma/client"))).is_some())) {
        v.lines.push("Prisma found: add prisma/schema.prisma to the dependency key files".into());
    }
    let store = store::Store::new(&dir, repo_id);
    let index = store.index();
    if !index.copies.is_empty() {
        let users: usize = index.copies.values().map(|e| e.worktrees.len()).sum();
        let mut line = format!("Stored copies: {}, used by {users} worktree(s)", index.copies.len());
        if disk_use {
            let u = usage::usage(&store);
            line = format!("{line}; real disk use {} (tools count {})", usage::size_text(u.real), usage::size_text(u.apparent));
        }
        v.lines.push(line);
    }
    v
}

/// A deleted worktree uses no stored copy any more (PLAN-32 32.3.4): drops it from the
/// index of the project's store folder and of the old store folders. Never touches a copy.
pub fn note_unuse(name: &str, repo_id: &str, primary: &Path, settings: &ProjectSettings, global: &GlobalDeps, data_dir: &Path, worktree: &Path) -> bool {
    let p = folder::Project::new(name, primary, settings);
    let (dir, _) = folder::choose(&p, global, data_dir, &folder::RealDisks);
    let mut folders = vec![dir];
    folders.extend(gc::old_dirs(global, data_dir));
    let mut found = false;
    for f in folders {
        let store = store::Store::new(&f, repo_id);
        match store.note_unuse(worktree) {
            Ok(b) => found |= b,
            Err(e) => tracing::warn!("forgetting {} in {}: {e:#}", worktree.display(), store.dir.display()),
        }
    }
    found
}

/// Waits (at most `limit`) for a dependency install running in a worktree that is about
/// to be deleted, and holds its lock so none starts meanwhile (PLAN-32 32.3.4). `None`
/// when the project doesn't share dependencies, or the wait ran out.
#[allow(clippy::too_many_arguments)]
pub fn hold_for_delete(name: &str, repo_id: &str, primary: &Path, settings: &ProjectSettings, global: &GlobalDeps, data_dir: &Path, worktree: &Path, limit: std::time::Duration) -> Option<store::FileLock> {
    if !settings.deps.shared {
        return None;
    }
    let p = folder::Project::new(name, primary, settings);
    let (dir, _) = folder::choose(&p, global, data_dir, &folder::RealDisks);
    let store = store::Store::new(&dir, repo_id);
    store.tree_lock_wait(worktree, "a delete", limit).map_err(|e| tracing::warn!("an install still runs in {}: {e:#}", worktree.display())).ok()
}

/// Cleans a project's copies in its store folder and in the old store folders (31.3.14).
/// Returns, for each folder that had copies, what happened, and the old folders that are
/// empty now (removed unless `dry_run`; the caller drops them from `old_dirs`).
pub fn gc_project(name: &str, repo_id: &str, primary: &Path, settings: &ProjectSettings, global: &GlobalDeps, data_dir: &Path, dry_run: bool) -> (Vec<(std::path::PathBuf, gc::Gc)>, Vec<String>) {
    let p = folder::Project::new(name, primary, settings);
    let (dir, _) = folder::choose(&p, global, data_dir, &folder::RealDisks);
    let mut out = Vec::new();
    let mut folders = vec![dir];
    folders.extend(gc::old_dirs(global, data_dir));
    for f in folders {
        let store = store::Store::new(&f, repo_id);
        if !store.dir.is_dir() {
            continue;
        }
        match gc::gc(&store, primary, &settings.deps, dry_run) {
            Ok(r) => out.push((store.dir.clone(), r)),
            Err(e) => tracing::warn!("cleaning {}: {e:#}", store.dir.display()),
        }
    }
    let mut drained = Vec::new();
    for raw in &global.old_dirs {
        let d = folder::expand(raw, data_dir);
        if !d.exists() || (!dry_run && gc::remove_if_empty(&d)) || (dry_run && gc::is_empty(&d)) {
            drained.push(raw.clone());
        }
    }
    (out, drained)
}

/// The store folders a settings change leaves behind (31.3.2, pick 19): every folder some
/// project used before the change and none uses after it. They go into `old_dirs`, where
/// their copies are still handed out until the new folder has the same key, and cleanup
/// drains them.
pub fn left_behind(before: &[std::path::PathBuf], after: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    before.iter().filter(|b| b.is_dir() && !after.iter().any(|a| tasktrail_core::paths::same_dir(a, b))).cloned().collect()
}

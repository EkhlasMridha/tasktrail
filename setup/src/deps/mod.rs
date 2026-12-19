//! Shared dependencies (PLAN-31): every worktree keeps a real `node_modules` folder whose
//! files are clones of, or hard links to, one stored copy per set of dependencies.
//!
//! - [`detect`]: the package manager and what sharing does for it (31.3.9).
//! - [`key`]: the dependency fingerprint (31.3.1).
//! - [`folder`]: where the store is, kept on each project's drive (31.3.2).
//! - [`store`]: the copies, their records and locks.
//! - [`ensure()`]: reuse a copy or install and store one (31.3.4, 31.3.5).

pub mod detect;
pub mod ensure;
pub mod folder;
pub mod key;
pub mod scan;
pub mod store;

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

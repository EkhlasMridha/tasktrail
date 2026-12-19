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

impl Daemon {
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
    pub(crate) fn deps_after_refs(&mut self, project: &str) {
        let Ok((ctx, _, _)) = self.work_ctx(project) else { return };
        if !ctx.settings.deps.shared {
            return;
        }
        let Some(p) = self.projects.get(project) else { return };
        let mut seen: Vec<String> = Vec::new();
        let mut cards: Vec<(String, Workspace, bool)> = Vec::new();
        for c in p.state.cards.values() {
            let Some(ws) = c.workspace.as_ref().filter(|w| !w.missing && !w.in_primary && Path::new(&w.worktree).is_dir()) else { continue };
            // Cards sharing a worktree: once.
            if seen.iter().any(|s| tasktrail_core::model::same_path(s, &ws.worktree)) {
                continue;
            }
            seen.push(ws.worktree.clone());
            let running = self.dev_session(&c.id).is_some() || c.checks.as_ref().is_some_and(|k| k.state == CheckState::Running);
            cards.push((c.id.clone(), ws.clone(), running));
        }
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

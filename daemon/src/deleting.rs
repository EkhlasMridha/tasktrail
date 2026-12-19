//! The delete dialog's preview and the kept backups (PLAN-32, 32.3.2 and 32.3.3).

use std::path::PathBuf;

use anyhow::{Context, Result};
use tasktrail_core::jobs::{DeletePreview, PartPreview};
use tasktrail_core::model::now;
use tasktrail_proto::{DaemonMsg, DeletedAction};
use tracing::{info, warn};

use crate::state::{ClientId, Daemon, Event};

impl Daemon {
    /// What deleting the card would do, from the same targets the job uses (32.3.3): sent
    /// once with the checks, then again with the sizes. Off the event loop.
    pub(crate) fn delete_preview(&mut self, client: ClientId, project: &str, card: &str) -> Result<()> {
        let p = self.projects.get(project).with_context(|| format!("project {project} is not open"))?;
        let c = p.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        let repo = PathBuf::from(&p.state.meta.repo_path);
        let targets = self.cleanup_targets(project, card, repo);
        // What runs now and will stop first.
        let mut running: Vec<String> = Vec::new();
        for s in self.sessions.values().filter(|s| s.info.card.as_deref() == Some(card) && s.pty.is_some()) {
            running.push(match s.info.role {
                Some(r) => format!("the {}", r.name()),
                None if s.info.title.starts_with(tasktrail_proto::DEV_TITLE) => "the dev server".into(),
                None => "Commit & log".into(),
            });
        }
        running.sort();
        running.dedup();
        let editor = self.editors.values().find(|e| e.project == project && e.card == card).map(|e| crate::editor::editor_label(&e.editor));
        let merges = c.placements.iter().filter(|pl| pl.state.is_open()).count();
        let sessions_dir = self.store.sessions_dir(project, card);
        let shell = self.store.shell_log(project, card);
        let runs = c.sessions.len();
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        tokio::task::spawn_blocking(move || {
            let (mut worktree, branch, origin_lines) = tasktrail_setup::delete::preview(&targets, true);
            // A branch checked out in its folder needs the folder box (the dialog greys it
            // while the folder is unticked).
            let mut branch = branch;
            branch.needs_folder = targets.iter().any(|(_, t)| t.created && !t.in_primary && t.worktree.as_ref().is_some_and(|w| w.exists()));
            let mut sessions = PartPreview::default();
            if runs > 0 || sessions_dir.exists() || shell.exists() {
                sessions.present = true;
                sessions.can = true;
                sessions.what = match runs {
                    0 => "the card's logs".into(),
                    1 => "1 agent run".into(),
                    n => format!("{n} agent runs"),
                };
            }
            let mut lines = Vec::new();
            if !running.is_empty() {
                let names = match running.len() {
                    1 => running[0].clone(),
                    n => format!("{} and {}", running[..n - 1].join(", "), running[n - 1]),
                };
                let mut first = names.chars();
                let names = first.next().map(|f| f.to_uppercase().collect::<String>() + first.as_str()).unwrap_or_default();
                lines.push(format!("{names} stop first."));
            }
            if merges > 0 {
                lines.push(if merges == 1 { "Its open merge is cancelled first.".into() } else { format!("Its {merges} open merges are cancelled first.") });
            }
            if let Some(e) = editor {
                if worktree.present && worktree.can {
                    lines.push(format!("Open in {e}: close it first, or TaskTrail may not be able to remove the folder."));
                }
            }
            lines.extend(origin_lines);
            let mut preview = DeletePreview { worktree: worktree.clone(), branch, sessions, lines, sized: false };
            let send = |preview: &DeletePreview| {
                let msg = DaemonMsg::DeletePreview { project: project.clone(), card: card.clone(), preview: preview.clone() };
                let _ = events.blocking_send(Event::Send { client, msg: Box::new(msg) });
            };
            send(&preview);
            // The sizes come last.
            let mut size = 0;
            for (_, t) in &targets {
                if let Some(w) = t.worktree.as_ref().filter(|w| w.exists() && t.created && !t.in_primary) {
                    size += tasktrail_setup::remove_tree::count(w).1;
                }
            }
            if preview.worktree.present {
                worktree.size = Some(size);
                preview.worktree = worktree;
            }
            if preview.sessions.present {
                preview.sessions.size = Some(tasktrail_setup::remove_tree::count(&sessions_dir).1 + std::fs::metadata(&shell).map(|m| m.len()).unwrap_or(0));
            }
            preview.sized = true;
            send(&preview);
        });
        Ok(())
    }

    /// `tasktrail deleted list | restore | forget`.
    pub(crate) fn deleted(&mut self, client: ClientId, project: &str, action: DeletedAction, card: Option<&str>, as_name: Option<&str>) -> Result<()> {
        let mut list = self.store.backups(project);
        let mut notes = Vec::new();
        if action != DeletedAction::List {
            let card = card.context("which card's backup?")?;
            let mine: Vec<_> = list.iter().filter(|b| b.card.eq_ignore_ascii_case(card)).cloned().collect();
            if mine.is_empty() {
                anyhow::bail!("no backup kept for {card}");
            }
            for b in &mine {
                match action {
                    DeletedAction::Restore => {
                        let (_, n) = tasktrail_setup::backup::restore(b, as_name)?;
                        notes.extend(n);
                    }
                    DeletedAction::Forget => {
                        tasktrail_setup::backup::forget(b);
                        notes.push(format!("the backup of {} is gone", b.branch));
                    }
                    DeletedAction::List => {}
                }
            }
            let jobs: Vec<String> = mine.iter().map(|b| b.job.clone()).collect();
            list.retain(|b| !b.card.eq_ignore_ascii_case(card));
            self.store.save_backups(project, &list)?;
            for s in self.jobs.list.iter_mut().filter(|s| jobs.contains(&s.job.id)) {
                s.job.restorable = false;
                if action == DeletedAction::Restore {
                    s.job.kept.push("branch restored".into());
                }
            }
            self.broadcast_jobs();
        }
        self.send(client, &DaemonMsg::Backups { project: project.into(), list, notes });
        Ok(())
    }

    /// Backups older than the setting go (at start, then daily).
    pub(crate) fn sweep_backups(&mut self) {
        let days = self.store.global_settings().delete.backup_days as u64;
        let cut = now().saturating_sub(days * 86_400);
        let ids: Vec<String> = self.store.projects().into_iter().map(|p| p.id).collect();
        for id in ids {
            let list = self.store.backups(&id);
            if list.is_empty() {
                continue;
            }
            let (old, keep): (Vec<_>, Vec<_>) = list.into_iter().partition(|b| days == 0 || b.at < cut);
            if old.is_empty() {
                continue;
            }
            for b in &old {
                info!(project = id, card = b.card, branch = b.branch, "backup of a deleted branch removed (older than the setting)");
                tasktrail_setup::backup::forget(b);
            }
            if let Err(e) = self.store.save_backups(&id, &keep) {
                warn!(project = id, "backup list not saved: {e:#}");
            }
            let gone: Vec<String> = old.iter().map(|b| b.job.clone()).collect();
            for s in self.jobs.list.iter_mut().filter(|s| gone.contains(&s.job.id)) {
                s.job.restorable = false;
            }
        }
    }
}

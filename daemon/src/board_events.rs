//! Board events (PLAN.md 26): what TaskTrail does when a card moves from one board to
//! another, set per project: remove the task's worktree, or its branch with the worktree.
//! The daemon runs them itself, off the event loop; they are not git or agent hooks.

use std::path::PathBuf;

use tasktrail_core::model::now;
use tasktrail_core::settings::MoveAction;
use tasktrail_proto::{CardId, DaemonMsg, ProjectId};
use tasktrail_setup::cleanup::{self, Removed, Target};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{Daemon, Event};

/// A board event's git work, done.
pub struct BoardEventDone {
    pub project: ProjectId,
    pub card: CardId,
    /// What the user called it: "Review → Ready to merge: remove the worktree".
    pub what: String,
    /// The card's own repo first, then its linked repos (by name).
    pub results: Vec<(Option<String>, Removed)>,
}

impl Daemon {
    /// A card moved `from` → `to`: runs the project's board events for that move.
    pub(crate) fn on_moved(&mut self, project: &str, card: &str, from: &str, to: &str) {
        let Some(p) = self.projects.get(project) else { return };
        let events: Vec<_> = p.state.meta.settings.move_events.iter().filter(|e| e.fires(from, to)).cloned().collect();
        if events.is_empty() {
            return;
        }
        let name = |id: &str| p.state.board(id).map(|b| b.name.clone()).unwrap_or_else(|| id.to_string());
        let branch = events.iter().any(|e| e.action == MoveAction::RemoveBranch);
        let force = events.iter().any(|e| e.action == MoveAction::RemoveBranch && e.force);
        let action = if branch { MoveAction::RemoveBranch } else { MoveAction::RemoveWorktree };
        let what = format!("{} → {}: {}", name(from), name(to), action.label());
        let Some(c) = p.state.cards.get(card).cloned() else { return };
        let repo = PathBuf::from(&p.state.meta.repo_path);
        let skip = |me: &mut Daemon, why: String| {
            info!(project, card, why, "board event skipped");
            timeline(&me.store, project, card, now(), "board event", &format!("{what}: skipped, {why}"));
            me.notify(project, &[DaemonMsg::Notice { text: format!("{card}: {what} skipped: {why}") }]);
        };
        if p.state.board(to).is_some_and(|b| b.kind.agents_work_in_worktree()) {
            return skip(self, "agents work in the worktree on that board".into());
        }
        if c.workspace.is_none() {
            return;
        }
        if c.placements.iter().any(|pl| pl.state.is_open()) {
            return skip(self, "it has an open merge".into());
        }
        if self.sessions.values().any(|s| s.info.card.as_deref() == Some(card) && s.pty.is_some()) {
            return skip(self, "a session still runs for it (stop it, then move the card again)".into());
        }
        let targets = self.cleanup_targets(project, card, repo);
        // No Worker may start in a worktree that is going.
        self.dequeue(project, card, true);
        info!(project, card, what, "board event");
        self.notify(project, &[DaemonMsg::Notice { text: format!("{card}: {what}…") }]);
        let registry = self.store.global_settings().port_registry_path();
        let events = self.events.clone();
        let shell = self.store.shell_log(project, card);
        let (project, card) = (project.to_string(), card.to_string());
        tokio::task::spawn_blocking(move || {
            let _shell = tasktrail_core::proc::log_to(shell);
            let results = targets.into_iter().map(|(name, t)| (name, cleanup::remove(&t, branch, force, registry.as_deref()))).collect();
            let _ = events.blocking_send(Event::BoardMoved(BoardEventDone { project, card, what, results }));
        });
    }

    /// The card's worktrees to clean up: its own repo first, then its linked repos (by
    /// name). Empty when it has no workspace.
    pub(crate) fn cleanup_targets(&mut self, project: &str, card: &str, repo: PathBuf) -> Vec<(Option<String>, Target)> {
        let destinations = self.destinations(project).unwrap_or_default();
        let Some(c) = self.projects.get(project).and_then(|p| p.state.cards.get(card)) else { return vec![] };
        let Some(ws) = c.workspace.clone() else { return vec![] };
        let helpers: Vec<String> = c.placements.iter().filter_map(|pl| pl.picked.as_ref().map(|k| k.branch.clone())).collect();
        let copies = c.placements.iter().any(|pl| pl.picked.is_some() && pl.state.is_in() && !pl.newer_commits);
        let shared_with: Vec<String> = self.sharers(project, card).iter().map(|s| s.code().to_string()).collect();
        let mut targets = vec![(
            None,
            Target {
                repo,
                branch: ws.branch.clone(),
                worktree: Some(PathBuf::from(&ws.worktree)),
                created: ws.created,
                in_primary: ws.in_primary,
                helpers,
                destinations: destinations.clone(),
                landed_as_copies: copies,
                shared_with,
            },
        )];
        for l in &c.linked {
            targets.push((
                Some(l.project.clone()),
                Target {
                    repo: PathBuf::from(&l.repo),
                    branch: l.workspace.branch.clone(),
                    worktree: Some(PathBuf::from(&l.workspace.worktree)),
                    created: l.workspace.created,
                    in_primary: l.workspace.in_primary,
                    helpers: vec![],
                    destinations: destinations.clone(),
                    landed_as_copies: false,
                    shared_with: vec![],
                },
            ));
        }
        targets
    }

    /// A board event's git work is done: the card learns what is gone, and every window
    /// is told.
    pub(crate) fn on_board_event_done(&mut self, done: BoardEventDone) {
        let BoardEventDone { project, card, what, results } = done;
        let changed = self.change_card_pub(&project, &card, |c| {
            for (repo, r) in &results {
                match repo {
                    None => {
                        if r.branch {
                            c.workspace = None;
                        } else if r.worktree {
                            if let Some(ws) = c.workspace.as_mut() {
                                ws.missing = true;
                            }
                        }
                    }
                    Some(name) => {
                        if r.branch {
                            c.linked.retain(|l| l.project != *name);
                        } else if r.worktree {
                            if let Some(l) = c.linked.iter_mut().find(|l| l.project == *name) {
                                l.workspace.missing = true;
                            }
                        }
                    }
                }
            }
        });
        if let Err(e) = changed {
            warn!(project, card, "board event: {e:#}");
        }
        let notes: Vec<String> = results.iter().flat_map(|(_, r)| r.notes.iter().cloned()).collect();
        let notes = if notes.is_empty() { "nothing to remove".to_string() } else { notes.join("; ") };
        timeline(&self.store, &project, &card, now(), "board event", &format!("{what}: {notes}"));
        self.notify(&project, &[DaemonMsg::Notice { text: format!("{card}: {what}: {notes}") }]);
    }
}

impl Daemon {
    /// A board event's or **`D`**'s job ended (PLAN-32 32.3.11): the card learns what is
    /// gone, read from disk (a folder that isn't there, a branch that isn't there), and its
    /// timeline says what happened.
    pub(crate) fn after_board_job(&mut self, i: usize) {
        let s = self.jobs.list[i].clone();
        let (project, card) = (s.job.project.clone(), s.job.card.clone());
        let mut gone: Vec<(Option<String>, bool, bool)> = Vec::new();
        for (step, w) in s.job.steps.iter().zip(&s.work) {
            if let crate::jobs::Work::Board { target, .. } = w {
                let _ = step;
                let tree_gone = target.worktree.as_ref().is_none_or(|w| !w.exists());
                let branch_gone = !tasktrail_setup::git::exists(&target.repo, &format!("refs/heads/{}", target.branch));
                let linked = self.projects.get(&project).and_then(|p| p.state.cards.get(&card)).and_then(|c| c.linked.iter().find(|l| tasktrail_core::paths::same_dir(std::path::Path::new(&l.repo), &target.repo)).map(|l| l.project.clone()));
                gone.push((linked, tree_gone, branch_gone));
            }
        }
        let changed = self.change_card_pub(&project, &card, |c| {
            for (repo, tree_gone, branch_gone) in &gone {
                match repo {
                    None => {
                        if *branch_gone && *tree_gone {
                            c.workspace = None;
                        } else if *tree_gone {
                            if let Some(ws) = c.workspace.as_mut() {
                                ws.missing = true;
                            }
                        }
                    }
                    Some(name) => {
                        if *branch_gone && *tree_gone {
                            c.linked.retain(|l| l.project != *name);
                        } else if *tree_gone {
                            if let Some(l) = c.linked.iter_mut().find(|l| l.project == *name) {
                                l.workspace.missing = true;
                            }
                        }
                    }
                }
            }
        });
        if let Err(e) = changed {
            warn!(project, card, "board event: {e:#}");
        }
        let notes: Vec<String> = s.job.steps.iter().flat_map(|st| st.notes.iter().cloned()).collect();
        let notes = if notes.is_empty() { "nothing to remove".to_string() } else { notes.join("; ") };
        timeline(&self.store, &project, &card, now(), "board event", &format!("{}: {notes}", s.job.what));
    }
}

/// A board event's or **`D`**'s git work for one repo, as a job step (PLAN-32 32.3.11):
/// the same rules as before (a worktree with changes stays; an unmerged branch only with
/// "even if not merged"), through the job so a slow or failed removal shows in the window.
pub(crate) fn run_board_step(t: &Target, branch: bool, force: bool, registry: Option<&std::path::Path>, _job: &str, _report: &mut dyn FnMut(tasktrail_setup::remove_tree::Progress)) -> tasktrail_setup::delete::Outcome {
    let r = cleanup::remove(t, branch, force, registry);
    let mut out = tasktrail_setup::delete::Outcome::default();
    let kept: Vec<String> = r.notes.iter().filter(|n| n.contains("kept") || n.contains("couldn't")).cloned().collect();
    out.notes = r.notes;
    if !kept.is_empty() {
        out.kept = Some(kept.join("; "));
    }
    out
}

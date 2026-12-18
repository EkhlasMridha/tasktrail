//! The Reviewer (PLAN.md, 23.1): when the Worker says it is done and the checks pass, the
//! Reviewer reviews the card's commits against the plan and the story, runs the tests,
//! writes `review.md`, and approves the card (on to Ready to merge) or sends it back to
//! the Worker with its findings, a few rounds at most.
//!
//! Also here: what TaskTrail tells an agent that is already running or resumed (a resumed
//! CLI takes no first prompt), typed into its session once it is idle.

use std::path::Path;
use std::time::Duration;

use tasktrail_core::model::{now, AgentRole, AgentStatus, CardMeta, CheckState, Workspace};
use tasktrail_proto::SessionId;
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{Daemon, Event};

/// How long a resumed agent gets before TaskTrail types into it, and between tries.
const INPUT_DELAY: Duration = Duration::from_secs(4);
/// The longest the Reviewer waits for Commit & log to commit the Worker's changes; then it
/// starts anyway (a slow pre-commit hook, a run that hangs or waits for an answer).
/// Tests shorten it with `TASKTRAIL_COMMIT_WAIT_SECS`.
pub(crate) fn commit_wait() -> Duration {
    let secs = std::env::var("TASKTRAIL_COMMIT_WAIT_SECS").ok().and_then(|s| s.trim().parse().ok()).unwrap_or(5 * 60);
    Duration::from_secs(secs)
}
/// The card's note while its Reviewer waits for Commit & log.
pub(crate) const WAITS_FOR_COMMIT: &str = "the Reviewer starts once Commit & log has committed the Worker's changes";
/// The same while Commit & log waits for the user.
const COMMIT_NEEDS_YOU: &str = "Commit & log needs you (a question or a permission): the Reviewer starts once it's done";

/// The card's note says its Reviewer waits for Commit & log.
pub(crate) fn waits_for_commit(waits: &str) -> bool {
    waits == WAITS_FOR_COMMIT || waits == COMMIT_NEEDS_YOU
}
/// Tries before a waiting text is dropped (the agent stayed busy).
const INPUT_TRIES: u32 = 30;

fn slashes(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// What the Reviewer is told at the start of its session.
/// `shared`: the other cards on the same branch (PLAN.md, 23.6), whose commits aren't
/// this review's.
pub(crate) fn reviewer_prompt(card: &CardMeta, ws: &Workspace, dir: &Path, base: &str, tracker: &str, shared: &[String], own: Option<&str>) -> String {
    let commits: Vec<String> = card.commits.iter().filter(|c| !c.gone).map(|c| c.hash.chars().take(10).collect()).collect();
    let changes = if shared.is_empty() {
        let own = if commits.is_empty() { String::new() } else { format!(" Its own commits: {}.", commits.join(", ")) };
        format!(" Its changes: `git log --oneline {base}..HEAD` and `git diff {base}...HEAD`.{own}")
    } else if commits.is_empty() {
        format!(" {} share this branch, and this task has no commits of its own yet: say so in your review.", shared.join(", "))
    } else {
        format!(
            " {} share this branch: review only this task's own commits, {} (`git show <hash>` for each), not the rest of the branch.",
            shared.join(", "),
            commits.join(", ")
        )
    };
    let checks = match &card.checks {
        Some(c) if c.state == CheckState::Passed => format!(" TaskTrail's checks passed after the Worker's turn ({} files, +{} −{}).", c.files, c.added, c.removed),
        Some(c) if c.state == CheckState::None => " No check command is set for this project, so nothing has been run yet.".to_string(),
        _ => String::new(),
    };
    if let Some(own) = own {
        return format!(
            "You are the Reviewer for task {id} \"{title}\". The Worker's work is in this worktree (branch {branch}); the plan \
             is in {plan} and the story in {story}.{tracker}{changes}{checks} Write your review as Markdown to {review}, \
             replacing the whole file: first a line `Verdict: approve` or `Verdict: changes needed`, then the rest.\n\n{job}",
            id = card.code(),
            title = card.title.replace('"', "'"),
            branch = ws.branch,
            plan = slashes(&dir.join("plan.md")),
            story = slashes(&dir.join("story.md")),
            review = slashes(&dir.join("review.md")),
            job = crate::agents::job_heading(own),
        );
    }
    format!(
        "You are the Reviewer for task {id} \"{title}\". Review the Worker's work in this worktree (branch {branch}) against \
         the plan in {plan} and the story in {story}.{tracker}{changes}{checks} Run the project's tests and checks, and follow the review steps in your job, \
         if it has any. Don't change code. Write your review as Markdown to {review}, replacing the whole file: first a line \
         `Verdict: approve` or `Verdict: changes needed`, then what you checked, and for changes, each problem with where it \
         is and what to do.",
        id = card.code(),
        title = card.title.replace('"', "'"),
        branch = ws.branch,
        plan = slashes(&dir.join("plan.md")),
        story = slashes(&dir.join("story.md")),
        review = slashes(&dir.join("review.md")),
    )
}

/// What one of the user's own agents is told at the start of its session (PLAN.md, 23.7
/// phase 6): where the work is; its job (from the rules, added after this) says what to do.
#[allow(clippy::too_many_arguments)]
pub(crate) fn custom_prompt(who: &str, board: &str, card: &CardMeta, ws: &Workspace, dir: &Path, base: &str, tracker: &str, shared: &[String]) -> String {
    let commits: Vec<String> = card.commits.iter().filter(|c| !c.gone).map(|c| c.hash.chars().take(10).collect()).collect();
    let changes = if shared.is_empty() {
        format!(" The task's changes: `git log --oneline {base}..HEAD` and `git diff {base}...HEAD`.")
    } else if commits.is_empty() {
        format!(" {} share this branch, and this task has no commits of its own yet.", shared.join(", "))
    } else {
        format!(" {} share this branch: look only at this task's own commits, {} (`git show <hash>` for each).", shared.join(", "), commits.join(", "))
    };
    format!(
        "You are the {who} for task {id} \"{title}\", on the {board} board. The Worker's work is in this worktree (branch \
         {branch}); the plan is in {plan} and the story in {story}.{tracker}{changes} Do your job below on this task.",
        id = card.code(),
        title = card.title.replace('"', "'"),
        branch = ws.branch,
        plan = slashes(&dir.join("plan.md")),
        story = slashes(&dir.join("story.md")),
    )
}

/// One of the user's agents gets the card again after the Worker changed it (one line).
pub(crate) fn again_prompt(round: u32) -> String {
    format!("The Worker has changed the work since your last look (round {round}). Look at its new commits and do your job again.")
}

/// The Reviewer's next round, typed into its session (one line).
pub(crate) fn next_round_prompt(dir: &Path, round: u32) -> String {
    format!(
        "The Worker has worked on your findings (review round {round}). Review its new commits, run the tests again, \
         rewrite {}, then approve the card or send it back.",
        slashes(&dir.join("review.md"))
    )
}

/// The Worker's next prompt when the Reviewer sends the card back (one line).
pub(crate) fn findings_prompt(who: &str, code: &str, dir: &Path, round: u32, max: u32, exe: &str) -> String {
    if who != "Reviewer" {
        return format!(
            "The {who} sent {code} back to you (round {round} of {max}). Its findings are in {}. Fix them in this worktree, \
             commit, and run `{exe} agent done` when you are finished.",
            slashes(&dir.join("findings.md")),
        );
    }
    format!(
        "The Reviewer sent {code} back to you (review round {round} of {max}). Its findings are in {} (the whole review is \
         in {}). Fix them in this worktree, commit, and run `{exe} agent done` when you are finished.",
        slashes(&dir.join("findings.md")),
        slashes(&dir.join("review.md")),
    )
}

impl Daemon {
    /// The Worker's turn ended and the checks passed (and Commit & log, if it ran, is
    /// done): the card's Reviewer reviews it, if the card is still in Review.
    /// The same for one of the user's agents whose board comes before Review: it starts on
    /// the checked work (PLAN.md, 23.7 phase 6).
    pub(crate) fn start_review(&mut self, project: &str, card: &str) {
        let Some(meta) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned() else { return };
        let Some(role) = self.role_of_board(project, &meta.home_board) else { return };
        if !(role == AgentRole::Reviewer || role.is_custom()) {
            return;
        }
        // An agent that ran before on this card gets the next round; a new one, its prompt.
        let followup = (meta.review_rounds > 0 || meta.agent(role).is_some()).then(|| match role {
            AgentRole::Reviewer => next_round_prompt(&self.store.card_dir(project, card), meta.review_rounds + 1),
            _ => again_prompt(meta.review_rounds + 1),
        });
        info!(project, card, round = meta.review_rounds + 1, role = role.name(), "the work is checked: the next agent looks at it");
        self.arrived_with(project, card, &meta.home_board.clone(), followup);
    }

    /// A Commit & log run ended: a Reviewer waiting for it starts.
    pub(crate) fn commit_run_ended(&mut self, session: &SessionId) {
        let Some(key) = self.commit_runs.iter().find(|(_, id)| *id == session).map(|(k, _)| k.clone()) else { return };
        if self.review_after_commit.remove(&key).is_none() {
            return;
        }
        let Some((project, card)) = key.split_once('/') else { return };
        let (project, card) = (project.to_string(), card.to_string());
        self.review_after_wait(&project, &card, None);
    }

    /// A Commit & log run's turn ended: when its worktree has nothing left to commit, the run
    /// is done and its session closes, so the card stops saying it commits. A turn that
    /// ended with changes still there (it asked something) keeps the session for the user.
    pub(crate) fn commit_turn_ended(&mut self, session: &SessionId) {
        let Some(key) = self.commit_runs.iter().find(|(_, id)| *id == session).map(|(k, _)| k.clone()) else { return };
        if !self.sessions.get(session).is_some_and(|s| s.pty.is_some()) {
            return;
        }
        let Some((project, card)) = key.split_once('/') else { return };
        let Some(tree) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.workspace.as_ref()).map(|w| w.worktree.clone()) else {
            return;
        };
        let events = self.events.clone();
        let session = session.clone();
        tokio::task::spawn_blocking(move || {
            let clean = tasktrail_core::proc::git(Path::new(&tree), &["status", "--porcelain"]).is_ok_and(|o| o.trim().is_empty());
            let _ = events.blocking_send(Event::CommitTurnDone { session, clean });
        });
    }

    pub(crate) fn on_commit_turn_done(&mut self, session: &SessionId, clean: bool) {
        if !clean || !self.commit_runs.values().any(|id| id == session) {
            return;
        }
        if let Some(pty) = self.sessions.get_mut(session).and_then(|s| s.pty.as_mut()) {
            info!(session, "commit & log is done: its session closes");
            pty.stop();
            self.stopped_agents.insert(session.clone());
        }
    }

    /// The Reviewer's wait for Commit & log is over: the card's note goes, and the Reviewer
    /// starts if the card is still on its board. `why`: a line for the timeline.
    pub(crate) fn review_after_wait(&mut self, project: &str, card: &str, why: Option<&str>) {
        let waits = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.waits.clone());
        if waits.as_deref().is_some_and(waits_for_commit) {
            self.set_waits(project, card, None);
        }
        // Started by the user meanwhile: nothing more to do.
        if self.agent_session(card, AgentRole::Reviewer).is_some() {
            return;
        }
        if let Some(why) = why {
            timeline(&self.store.clone(), project, card, now(), "agent", why);
        }
        self.start_review(project, card);
    }

    /// Every watchdog tick: a Reviewer waiting for Commit & log isn't left waiting. It
    /// starts when the run is gone (its end was missed) or has taken `commit_wait()`; while
    /// the run waits for the user, the card says so.
    pub(crate) fn check_review_waits(&mut self) {
        let waiting: Vec<(String, std::time::Instant)> = self.review_after_commit.iter().map(|(k, t)| (k.clone(), *t)).collect();
        let limit = commit_wait();
        for (key, since) in waiting {
            let Some((project, card)) = key.split_once('/').map(|(p, c)| (p.to_string(), c.to_string())) else { continue };
            let run = self.commit_runs.get(&key).and_then(|id| self.sessions.get(id)).filter(|s| s.pty.is_some()).map(|s| s.info.status.clone());
            let why = match run {
                None => Some("Commit & log ended: the Reviewer starts".to_string()),
                Some(_) if since.elapsed() >= limit => {
                    let took = if limit.as_secs() >= 60 { format!("{} minutes", limit.as_secs() / 60) } else { format!("{} seconds", limit.as_secs()) };
                    Some(format!("Commit & log is still running after {took}: the Reviewer starts anyway"))
                }
                Some(AgentStatus::WaitingForInput) => {
                    self.set_waits(&project, &card, Some(COMMIT_NEEDS_YOU.into()));
                    None
                }
                Some(_) => {
                    self.set_waits(&project, &card, Some(WAITS_FOR_COMMIT.into()));
                    None
                }
            };
            if let Some(why) = why {
                self.review_after_commit.remove(&key);
                info!(project, card, why, "the Reviewer's wait for Commit & log is over");
                self.review_after_wait(&project, &card, Some(&why));
            }
        }
    }

    /// Tells a running agent something: typed into its session once it is idle.
    pub(crate) fn queue_input(&mut self, session: &SessionId, text: String) {
        self.pending_input.insert(session.clone(), PendingInput { text, tries: 0, keep: false });
        self.schedule_input(session);
    }

    /// As `queue_input`, for the agent's next step (the Reviewer's findings): never
    /// dropped. If the session ends first, the text waits for the agent's next start, which
    /// comes by itself (PLAN-29, 29.9).
    pub(crate) fn queue_followup(&mut self, session: &SessionId, text: String) {
        self.pending_input.insert(session.clone(), PendingInput { text, tries: 0, keep: true });
        self.schedule_input(session);
    }

    fn schedule_input(&self, session: &SessionId) {
        let events = self.events.clone();
        let session = session.clone();
        tokio::spawn(async move {
            tokio::time::sleep(INPUT_DELAY).await;
            let _ = events.send(Event::DeliverInput { session }).await;
        });
    }

    pub(crate) fn deliver_input(&mut self, session: &SessionId) {
        let Some(p) = self.pending_input.get(session).cloned() else { return };
        let Some(s) = self.sessions.get(session).filter(|s| s.pty.is_some()) else {
            self.pending_input.remove(session);
            if p.keep {
                self.followup_after_exit(session, p.text);
            }
            return;
        };
        if !matches!(s.info.status, AgentStatus::Idle | AgentStatus::Done) {
            if give_up(&p) {
                warn!(session, "the agent stayed busy: what TaskTrail had to tell it was dropped");
                self.pending_input.remove(session);
                if let Some(l) = self.agent_links.get(session).cloned() {
                    timeline(&self.store, &l.project, &l.card, now(), "agent", &format!("the {} stayed busy, so TaskTrail couldn't give it its next step", l.role.name()));
                }
                return;
            }
            self.pending_input.insert(session.clone(), PendingInput { tries: p.tries + 1, ..p });
            self.schedule_input(session);
            return;
        }
        self.pending_input.remove(session);
        if let Some(pty) = self.sessions.get(session).and_then(|s| s.pty.as_ref()) {
            let _ = pty.input.send(p.text.into_bytes());
            let _ = pty.input.send(b"\r".to_vec());
            info!(session, "typed the agent's next step into its session");
        }
    }

    /// The agent's session ended before its next step could be typed in: the step waits
    /// for its next start, which comes now while the card is still on its board.
    fn followup_after_exit(&mut self, session: &SessionId, text: String) {
        let Some(l) = self.agent_links.get(session).cloned() else { return };
        self.followups.insert((l.card.clone(), l.role), text);
        let home = self.projects.get(&l.project).and_then(|p| p.state.cards.get(&l.card)).map(|c| c.home_board.clone());
        if home.as_deref() != Some(l.role.board()) || self.agent_session(&l.card, l.role).is_some() {
            return;
        }
        info!(card = l.card, role = l.role.name(), "the session ended before its next step: it starts again with it");
        timeline(&self.store.clone(), &l.project, &l.card, now(), "agent", &format!("the {} stopped before TaskTrail could give it its next step: it starts again with it", l.role.name()));
        let board = l.role.board().to_string();
        self.arrive(&l.project, &l.card, &board, None, true);
    }
}

/// Text waiting to be typed into an agent's session.
#[derive(Debug, Clone)]
pub(crate) struct PendingInput {
    pub(crate) text: String,
    pub(crate) tries: u32,
    /// The agent's next step: never dropped.
    pub(crate) keep: bool,
}

/// A plain text is dropped after `INPUT_TRIES`; the next step is kept.
fn give_up(p: &PendingInput) -> bool {
    !p.keep && p.tries + 1 >= INPUT_TRIES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompts_name_the_files_and_stay_one_line() {
        let dir = Path::new("C:\\data\\cards\\TT-1");
        let w = findings_prompt("Reviewer", "TT-1", dir, 2, 3, "tasktrail");
        assert!(!w.contains('\n') && w.contains("C:/data/cards/TT-1/findings.md") && w.contains("round 2 of 3") && w.contains("tasktrail agent done"), "{w}");
        let r = next_round_prompt(dir, 2);
        assert!(!r.contains('\n') && r.contains("C:/data/cards/TT-1/review.md") && r.contains("round 2"), "{r}");
    }

    #[test]
    fn the_next_step_is_never_dropped() {
        // A busy Worker gets the findings later (S5), a plain text goes after 30 tries.
        let plain = PendingInput { text: "x".into(), tries: INPUT_TRIES - 1, keep: false };
        assert!(give_up(&plain));
        let next = PendingInput { tries: 10_000, keep: true, ..plain };
        assert!(!give_up(&next));
    }
}

//! Checks after the Worker's turn: when the Worker finishes, the project's check command
//! (lint, type check, tests) runs in the task's worktree and the card shows the result
//! with the size of the change. A failure goes back to the Worker as its next prompt, a
//! few times at most, so work reaches Review already checked.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{now, AgentRole, AgentStatus, CheckState, Checks, Workspace, WorkspaceOrigin};
use tasktrail_core::proc;
use tasktrail_proto::{CardId, DaemonMsg, ProjectId};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{ClientId, Daemon, Event};
use crate::watch::Toast;

/// The longest a check command may run.
const CHECK_LIMIT: Duration = Duration::from_secs(15 * 60);
/// Lines of a failure kept on the card.
const SUMMARY_LINES: usize = 6;

/// A finished check run, back on the event loop.
pub struct CheckDone {
    pub client: Option<ClientId>,
    pub project: ProjectId,
    pub card: CardId,
    /// Run because the Worker finished (not by hand): a failure may go back to it.
    pub auto: bool,
    pub command: Option<String>,
    pub log: PathBuf,
    pub checks: Checks,
    /// The worktree has changes not committed yet.
    pub dirty: bool,
}

/// Where the task's change starts: its fork point, else its source branch.
pub(crate) fn base_of(ws: &Workspace) -> String {
    if let Some(f) = &ws.fork_point {
        return f.commit.clone();
    }
    match &ws.origin {
        WorkspaceOrigin::NewFromSource { source } => source.clone(),
        WorkspaceOrigin::Existing => "HEAD".into(),
    }
}

/// `git diff --shortstat`: " 7 files changed, 210 insertions(+), 40 deletions(-)".
pub(crate) fn parse_shortstat(text: &str) -> (u32, u32, u32) {
    let mut out = (0, 0, 0);
    for part in text.split(',') {
        let part = part.trim();
        let n: u32 = part.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(0);
        if part.contains("file") {
            out.0 = n;
        } else if part.contains("insertion") {
            out.1 = n;
        } else if part.contains("deletion") {
            out.2 = n;
        }
    }
    out
}

/// The size of the change in the worktree against `base`, new untracked files included.
fn change_size(worktree: &Path, base: &str) -> (u32, u32, u32) {
    let (mut files, added, removed) = proc::git(worktree, &["diff", "--shortstat", base]).map(|t| parse_shortstat(&t)).unwrap_or_default();
    if let Ok(untracked) = proc::git(worktree, &["ls-files", "--others", "--exclude-standard"]) {
        files += untracked.lines().filter(|l| !l.trim().is_empty()).count() as u32;
    }
    (files, added, removed)
}

/// The last lines worth reading of a failure.
pub(crate) fn summary_of(output: &str) -> String {
    let lines: Vec<&str> = output.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(SUMMARY_LINES)..].join("\n")
}

/// Runs the check command (if any) and measures the change. Blocking.
fn run(worktree: &Path, base: &str, command: Option<&str>, log: &Path) -> Checks {
    let (files, added, removed) = change_size(worktree, base);
    let mut checks = Checks { state: CheckState::None, at: now(), files, added, removed, summary: String::new() };
    let Some(command) = command else { return checks };
    let line = command.replace("{base}", base);
    let mut cmd = proc::shell(&line);
    cmd.current_dir(worktree);
    let (state, output) = match proc::run(cmd, CHECK_LIMIT) {
        Ok(out) => (CheckState::Passed, out),
        Err(e) => (CheckState::Failed, format!("{e:#}")),
    };
    let _ = std::fs::write(log, format!("$ {line}\n\n{output}"));
    checks.state = state;
    checks.at = now();
    if state == CheckState::Failed {
        checks.summary = summary_of(&output);
    }
    checks
}

/// The prompt that sends a failure back to the Worker: one line, so the CLI takes it whole.
pub(crate) fn retry_prompt(command: &str, log: &Path, attempt: u32, max: u32) -> String {
    format!(
        "TaskTrail ran the project's checks after your turn and they failed (`{command}`, attempt {attempt} of {max}). \
         Read the output in {}, fix the problems in this worktree, commit, and stop when you think the checks pass.",
        log.display().to_string().replace('\\', "/")
    )
}

impl Daemon {
    /// Runs the checks for a card in its worktree, off the event loop.
    pub(crate) fn run_checks(&mut self, client: Option<ClientId>, project: &str, card: &str, auto: bool) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let command = p.state.meta.settings.checks.command.clone().filter(|c| !c.trim().is_empty());
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        let ws = c.workspace.clone().with_context(|| format!("{card} has no worktree yet"))?;
        if ws.missing || !Path::new(&ws.worktree).exists() {
            // The card says so at once, not at the folder watcher's next look.
            self.check_worktrees(project);
            bail!("{card}'s worktree folder is gone: w makes it again");
        }
        let previous = c.checks.clone();
        c.checks = Some(Checks {
            state: if command.is_some() { CheckState::Running } else { CheckState::None },
            at: now(),
            ..previous.unwrap_or(Checks { state: CheckState::None, at: 0, files: 0, added: 0, removed: 0, summary: String::new() })
        });
        if command.is_some() {
            c.checks.as_mut().expect("set").summary.clear();
        }
        let meta = c.clone();
        store.save_card(project, &meta)?;
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        let log = store.card_dir(project, card).join("checks.log");
        let base = base_of(&ws);
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        info!(project, card, ?command, auto, "running the checks");
        let shell = store.shell_log(&project, &card);
        tokio::task::spawn_blocking(move || {
            let _shell = tasktrail_core::proc::log_to(shell);
            let checks = run(Path::new(&ws.worktree), &base, command.as_deref(), &log);
            let dirty = proc::git(Path::new(&ws.worktree), &["status", "--porcelain"]).is_ok_and(|s| !s.trim().is_empty());
            let _ = events.blocking_send(Event::Checked(CheckDone { client, project, card, auto, command, log, checks, dirty }));
        });
        Ok(())
    }

    pub(crate) fn on_checked(&mut self, done: CheckDone) {
        let CheckDone { client, project, card, auto, command, log, checks, dirty } = done;
        let store = self.store.clone();
        let max = self.projects.get(&project).map(|p| p.state.meta.settings.checks.retries).unwrap_or(0);
        let commit = self.projects.get(&project).map(|p| p.state.meta.settings.commit.clone()).unwrap_or_default();
        let Ok(p) = self.project_mut(&project) else { return };
        let Some(c) = p.state.cards.get_mut(&card) else { return };
        c.checks = Some(checks.clone());
        let meta = c.clone();
        if let Err(e) = store.save_card(&project, &meta) {
            warn!(card, "checks not saved: {e:#}");
        }
        let size = format!("{} files, +{} −{}", checks.files, checks.added, checks.removed);
        let what = match checks.state {
            CheckState::Passed => format!("checks passed · {size}"),
            CheckState::Failed => format!("checks failed · {size}"),
            _ => size.clone(),
        };
        timeline(&store, &project, &card, checks.at, "checks", &what);
        self.notify(&project, &[DaemonMsg::CardChanged { project: project.clone(), card: meta }]);

        let worker = self.agent_session(&card, AgentRole::Worker);
        let key = format!("{project}/{card}");
        let mut text = match checks.state {
            CheckState::Passed => format!("The Worker finished and the checks passed ({size}): ready for review"),
            CheckState::None => format!("The Worker finished ({size}): ready for review"),
            CheckState::Failed => format!("The checks failed: {}", checks.summary.lines().last().unwrap_or("see checks.log")),
            CheckState::Running => return,
        };
        let mut kind = if checks.state == CheckState::Failed { Toast::Problem } else { Toast::Finished };
        if checks.state != CheckState::Failed {
            self.check_retries.remove(&key);
            // The Worker is done and checked: the card leaves Work in Progress (PLAN.md 27).
            if auto {
                self.worker_moves_on(&project, &card);
            }
            // The Reviewer reviews it next (PLAN.md, 23.1), after Commit & log if that runs.
            let mut review_now = auto;
            // The Worker's turn is done and checked: Commit & log takes its changes.
            if auto && dirty && commit.commits_for_worker() {
                match self.start_commit_log(&project, &card, 120, 30, "after the Worker", crate::tasktime::LogTime::NoTime) {
                    Ok(_) => {
                        let on = if commit.model.trim().is_empty() { String::new() } else { format!(" on {}", commit.model.trim()) };
                        text = format!("{text} · committing with {}{on}", commit.action().unwrap_or_default());
                        // A skill commits in its own Claude session: the Reviewer waits for it.
                        if commit.action().is_some_and(|a| a.starts_with('/')) {
                            self.review_after_commit.insert(key.clone(), std::time::Instant::now());
                            // Shown on the card, and kept there: after a restart the
                            // Reviewer still starts (see `restart.rs`).
                            self.set_waits(&project, &card, Some(crate::review::WAITS_FOR_COMMIT.into()));
                            review_now = false;
                        }
                    }
                    Err(e) => {
                        warn!(card, "commit & log didn't start: {e:#}");
                        text = format!("{text} · Commit & log didn't start: {e:#}");
                        kind = Toast::Problem;
                    }
                }
            }
            if review_now {
                self.start_review(&project, &card);
            }
        } else if auto {
            let tries = self.check_retries.get(&key).copied().unwrap_or(0);
            let idle = worker.as_ref().and_then(|id| self.sessions.get(id)).is_some_and(|s| matches!(s.info.status, AgentStatus::Idle | AgentStatus::Done));
            match (&worker, command.as_deref()) {
                (Some(id), Some(cmd)) if tries < max && idle => {
                    let prompt = retry_prompt(cmd, &log, tries + 1, max);
                    if let Some(pty) = self.sessions.get(id).and_then(|s| s.pty.as_ref()) {
                        let _ = pty.input.send(prompt.into_bytes());
                        let _ = pty.input.send(b"\r".to_vec());
                    }
                    self.check_retries.insert(key, tries + 1);
                    timeline(&store, &project, &card, now(), "checks", &format!("sent back to the Worker ({} of {max})", tries + 1));
                    info!(card, attempt = tries + 1, "checks failed: sent back to the Worker");
                    text = format!("The checks failed: sent back to the Worker ({} of {max})", tries + 1);
                    kind = Toast::Problem;
                }
                _ if max > 0 && tries >= max => {
                    text = format!("The checks still fail after {max} tries: it needs you");
                    self.set_waits(&project, &card, Some(text.clone()));
                }
                // No Worker to send it back to (it exited), or no retries: the user decides.
                _ => self.set_waits(&project, &card, Some("the checks failed: it needs you (V runs them again)".into())),
            }
        }
        match (worker, auto) {
            (Some(id), true) => self.toast(kind, &id, &text),
            _ => {
                if let Some(client) = client {
                    self.send(client, &DaemonMsg::Notice { text: format!("{card}: {text}") });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortstat_reads_files_and_lines() {
        assert_eq!(parse_shortstat(" 7 files changed, 210 insertions(+), 40 deletions(-)\n"), (7, 210, 40));
        assert_eq!(parse_shortstat(" 1 file changed, 1 insertion(+)"), (1, 1, 0));
        assert_eq!(parse_shortstat(" 2 files changed, 3 deletions(-)"), (2, 0, 3));
        assert_eq!(parse_shortstat(""), (0, 0, 0));
    }

    #[test]
    fn a_failure_keeps_its_last_lines() {
        let out = (1..=10).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n\n");
        assert_eq!(summary_of(&out), "line 5\nline 6\nline 7\nline 8\nline 9\nline 10");
    }

    #[test]
    fn the_retry_prompt_is_one_line() {
        let p = retry_prompt("npm run lint", Path::new("C:\\data\\cards\\TT-1\\checks.log"), 1, 2);
        assert!(!p.contains('\n') && p.contains("C:/data/cards/TT-1/checks.log") && p.contains("attempt 1 of 2"), "{p}");
    }

    #[test]
    fn checks_run_in_the_worktree() {
        let dir = std::env::temp_dir().join(format!("tt-checks-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        proc::git(&dir, &["init", "-q"]).unwrap();
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        let log = dir.join("checks.log");
        let ok = run(&dir, "HEAD", Some("exit 0"), &log);
        assert_eq!((ok.state, ok.files), (CheckState::Passed, 1), "a.txt is new and untracked");
        let bad = run(&dir, "HEAD", Some("echo broken here && exit 3"), &log);
        assert_eq!(bad.state, CheckState::Failed);
        assert!(bad.summary.contains("broken here"), "{}", bad.summary);
        assert!(std::fs::read_to_string(&log).unwrap().starts_with("$ echo broken here"));
        let none = run(&dir, "HEAD", None, &log);
        assert_eq!(none.state, CheckState::None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

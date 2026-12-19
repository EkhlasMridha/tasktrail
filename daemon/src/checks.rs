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
    /// The workspace, when its shared dependencies changed before the checks (PLAN-31).
    pub ws: Option<Box<tasktrail_core::model::Workspace>>,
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

/// Runs the check command (if any) and measures the change. Blocking. A failure also
/// gets its short report next to the log (`checks-failure.md`, PLAN-30.md 30.4); a pass,
/// the fingerprint of the code it ran on (30.3).
fn run(worktree: &Path, base: &str, command: Option<&str>, log: &Path) -> Checks {
    let (files, added, removed) = change_size(worktree, base);
    let mut checks = Checks { state: CheckState::None, at: now(), files, added, removed, summary: String::new(), fingerprint: None };
    let Some(command) = command else { return checks };
    let line = command.replace("{base}", base);
    let mut cmd = proc::shell(&line);
    cmd.current_dir(worktree);
    let (state, code, output) = match proc::run_code(cmd, CHECK_LIMIT) {
        Ok((Some(0), out)) => (CheckState::Passed, Some(0), out),
        Ok((code, out)) => (CheckState::Failed, code, out),
        Err(e) => (CheckState::Failed, None, format!("{e:#}")),
    };
    let _ = std::fs::write(log, format!("$ {line}\n\n{output}"));
    let failure = failure_path(log);
    checks.state = state;
    checks.at = now();
    if state == CheckState::Failed {
        checks.summary = summary_of(&output);
        let _ = std::fs::write(&failure, failure_report(&line, code, &output));
    } else {
        let _ = std::fs::remove_file(&failure);
        checks.fingerprint = fingerprint(worktree, base);
    }
    checks
}

/// The short failure report, next to the whole log.
pub(crate) fn failure_path(log: &Path) -> PathBuf {
    log.with_file_name("checks-failure.md")
}

/// Lines kept from a long log's errors, and from its end.
const REPORT_ERRORS: usize = 200;
const REPORT_TAIL: usize = 40;
/// A log this short is copied whole.
const REPORT_SHORT: usize = 200;

/// A line that says something went wrong.
fn is_error_line(l: &str) -> bool {
    let lower = l.to_ascii_lowercase();
    if lower.contains("error") || lower.contains("failed") || l.contains("panicked") || l.contains('✗') || l.contains('✘') {
        return true;
    }
    // TypeScript's `TS2345`, rustc's `E0308`.
    let codes = |prefix: &str, digits: usize| {
        l.match_indices(prefix).any(|(i, _)| {
            let rest = &l[i + prefix.len()..];
            rest.len() >= digits && rest[..digits].bytes().all(|b| b.is_ascii_digit()) && !rest[digits..].starts_with(|c: char| c.is_ascii_digit())
        })
    };
    codes("TS", 4) || codes("E0", 3)
}

/// A line that only says something went right, or is progress.
fn is_pass_line(l: &str) -> bool {
    let t = l.trim_start();
    t.ends_with(" ok") || t.ends_with("... ok") || t.starts_with('✓') || t.starts_with('✔') || t.starts_with("PASS ") || t.starts_with("Compiling ") || t.starts_with("Downloaded ") || t.starts_with("Downloading ") || t.starts_with("Checking ") || t.starts_with("Fresh ")
}

/// A failure's short report (PLAN-30.md 30.4): the command and its exit code, then every
/// line that looks like an error with 3 lines around it (warnings only when there are no
/// errors), at most 200 lines, then the last 40 lines. A short log is copied whole.
pub(crate) fn failure_report(command: &str, code: Option<i32>, output: &str) -> String {
    let exit = match code {
        Some(c) => format!("exit code {c}"),
        None => "no exit code (it didn't run, or ran too long)".to_string(),
    };
    let mut out = format!("# The checks failed\n\nCommand: `{command}` · {exit}\nThe whole output is in checks.log, next to this file.\n\n");
    let lines: Vec<&str> = output.lines().collect();
    if lines.len() < REPORT_SHORT {
        out.push_str("## Output (all of it)\n\n```\n");
        out.push_str(output.trim_end());
        out.push_str("\n```\n");
        return out;
    }
    let mut hits: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| is_error_line(l)).map(|(i, _)| i).collect();
    if hits.is_empty() {
        hits = lines.iter().enumerate().filter(|(_, l)| l.contains("warning:")).map(|(i, _)| i).collect();
    }
    let mut keep = vec![false; lines.len()];
    for i in hits {
        for k in i.saturating_sub(3)..=(i + 3).min(lines.len() - 1) {
            keep[k] = true;
        }
    }
    let tail_from = lines.len().saturating_sub(REPORT_TAIL);
    out.push_str("## Errors, with 3 lines around each\n\n```\n");
    let mut shown = 0;
    let mut last: Option<usize> = None;
    for (i, l) in lines.iter().enumerate() {
        if i >= tail_from || !keep[i] || (is_pass_line(l) && !is_error_line(l)) {
            continue;
        }
        if shown >= REPORT_ERRORS {
            out.push_str("[… more errors in checks.log]\n");
            break;
        }
        if last.is_some_and(|p| p + 1 != i) {
            out.push_str("…\n");
        }
        out.push_str(l);
        out.push('\n');
        shown += 1;
        last = Some(i);
    }
    if shown == 0 {
        out.push_str("(no line looked like an error: see the end below)\n");
    }
    out.push_str("```\n\n## The last 40 lines\n\n```\n");
    for l in &lines[tail_from..] {
        out.push_str(l);
        out.push('\n');
    }
    out.push_str("```\n");
    out
}

/// A fingerprint of the task's code as it stands in the worktree (PLAN-30.md 30.3): every
/// file that differs from `base`, tracked or not, with its contents. Committing that same
/// code leaves it the same. `None` when git can't say.
pub(crate) fn fingerprint(worktree: &Path, base: &str) -> Option<String> {
    let changed = proc::git(worktree, &["diff", "--name-only", "--no-renames", base]).ok()?;
    let untracked = proc::git(worktree, &["ls-files", "--others", "--exclude-standard"]).ok()?;
    let mut paths: Vec<&str> = changed.lines().chain(untracked.lines()).map(str::trim).filter(|l| !l.is_empty()).collect();
    paths.sort_unstable();
    paths.dedup();
    let mut h = Fnv::new();
    h.write(base.as_bytes());
    for p in paths {
        h.write(b"\0");
        h.write(p.as_bytes());
        h.write(b"\0");
        match std::fs::read(worktree.join(p)) {
            Ok(bytes) => h.write(&bytes),
            Err(_) => h.write(b"(gone)"),
        }
    }
    Some(format!("{:016x}", h.0))
}

/// FNV-1a, 64 bits: the same on every build and machine.
struct Fnv(u64);

impl Fnv {
    fn new() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 ^= u64::from(*b);
            self.0 = self.0.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// The prompt that sends a failure back to the Worker: one line, so the CLI takes it whole.
pub(crate) fn retry_prompt(command: &str, log: &Path, attempt: u32, max: u32) -> String {
    format!(
        "TaskTrail ran the project's checks after your turn and they failed (`{command}`, attempt {attempt} of {max}). \
         Read the short report in {} first (the errors and the end of the output); the whole output is in {}. Fix the \
         problems in this worktree, commit, and stop when you think the checks pass.",
        slashes(&failure_path(log)),
        slashes(log),
    )
}

fn slashes(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

impl Daemon {
    /// Runs the checks for a card in its worktree, off the event loop.
    pub(crate) fn run_checks(&mut self, client: Option<ClientId>, project: &str, card: &str, auto: bool) -> Result<()> {
        let store = self.store.clone();
        // Shared dependencies: a lockfile that changed gets its copy first (PLAN-31).
        let deps_ctx = self.work_ctx(project).ok().map(|(mut c, _, _)| {
            c.deps.holder = card.to_string();
            c
        });
        let dev_running = self.dev_session(card).is_some();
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
            fingerprint: None,
            ..previous.unwrap_or(Checks { state: CheckState::None, at: 0, files: 0, added: 0, removed: 0, summary: String::new(), fingerprint: None })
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
            let changed = deps_ctx.as_ref().and_then(|ctx| crate::deps::refresh_one(ctx, &ws, dev_running)).map(Box::new);
            let checks = run(Path::new(&ws.worktree), &base, command.as_deref(), &log);
            let dirty = proc::git(Path::new(&ws.worktree), &["status", "--porcelain"]).is_ok_and(|s| !s.trim().is_empty());
            let _ = events.blocking_send(Event::Checked(CheckDone { client, project, card, auto, command, log, checks, dirty, ws: changed }));
        });
        Ok(())
    }

    pub(crate) fn on_checked(&mut self, done: CheckDone) {
        let CheckDone { client, project, card, auto, command, log, checks, dirty, ws } = done;
        if let Some(ws) = ws {
            self.on_deps_done(&project, &card, *ws);
        }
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
                    self.note_typed(id, &prompt);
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
        let report = p.find("checks-failure.md").expect("names the report");
        assert!(report < p.find("checks.log").unwrap(), "the report comes first: {p}");
    }

    #[test]
    fn a_noisy_log_is_cut_to_its_errors() {
        let mut lines: Vec<String> = Vec::new();
        for i in 0..300 {
            lines.push(format!("   Compiling crate{i} v0.1.0"));
        }
        for i in 0..100 {
            lines.push(format!("test tests::fine_{i} ... ok"));
        }
        lines.push("context a".into());
        lines.push("context b".into());
        lines.push("context c".into());
        lines.push("error[E0308]: mismatched types".into());
        lines.push(" --> src/main.rs:3:5".into());
        lines.push("  |".into());
        lines.push("3 |     x".into());
        lines.push("far away".into());
        for i in 0..100 {
            lines.push(format!("test more::fine_{i} ... ok"));
        }
        for i in 0..50 {
            lines.push(format!("tail {i}"));
        }
        let out = lines.join("\n");
        let r = failure_report("cargo test", Some(101), &out);
        assert!(r.contains("Command: `cargo test` · exit code 101"), "{r}");
        assert!(r.contains("error[E0308]: mismatched types"), "{r}");
        for l in ["context a", "context b", "context c", " --> src/main.rs:3:5", "3 |     x"] {
            assert!(r.contains(l), "3 lines around the error: {l}\n{r}");
        }
        assert!(!r.contains("far away"), "4 lines away is cut: {r}");
        assert!(!r.contains("Compiling crate"), "{r}");
        assert!(!r.contains("fine_1 ... ok"), "{r}");
        assert!(r.contains("tail 10") && r.contains("tail 49") && !r.contains("tail 9\n"), "the last 40 lines: {r}");
        assert!(r.lines().count() < 80, "{}", r.lines().count());
    }

    #[test]
    fn a_short_log_is_copied_whole() {
        let out = "line 1\nwarning: unused\nline 3 ok";
        let r = failure_report("npm test", Some(1), out);
        assert!(r.contains(out), "{r}");
        assert!(r.contains("exit code 1"));
    }

    #[test]
    fn the_fingerprint_follows_the_code_not_the_commits() {
        let dir = std::env::temp_dir().join(format!("tt-fp-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| proc::git(&dir, args).unwrap();
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        let base = git(&["rev-parse", "HEAD"]).trim().to_string();
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        std::fs::write(dir.join("new.txt"), "new\n").unwrap();
        let before = fingerprint(&dir, &base).unwrap();
        // Commit & log commits exactly that code: the same fingerprint.
        git(&["add", "."]);
        git(&["commit", "-qm", "work"]);
        assert_eq!(fingerprint(&dir, &base).unwrap(), before);
        // A changed file, or a new untracked one, changes it.
        std::fs::write(dir.join("a.txt"), "three\n").unwrap();
        let changed = fingerprint(&dir, &base).unwrap();
        assert_ne!(changed, before);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        assert_eq!(fingerprint(&dir, &base).unwrap(), before);
        std::fs::write(dir.join("other.txt"), "x\n").unwrap();
        assert_ne!(fingerprint(&dir, &base).unwrap(), before);
        let _ = std::fs::remove_dir_all(&dir);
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
        assert!(std::fs::read_to_string(dir.join("checks-failure.md")).unwrap().contains("broken here"));
        assert!(bad.fingerprint.is_none(), "a failure has no fingerprint");
        let again = run(&dir, "HEAD", Some("exit 0"), &log);
        assert!(!dir.join("checks-failure.md").exists(), "a pass removes the old report");
        assert_eq!(again.fingerprint, ok.fingerprint);
        let none = run(&dir, "HEAD", None, &log);
        assert_eq!(none.state, CheckState::None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

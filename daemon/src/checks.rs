//! Checks after the Worker's turn: when the Worker finishes, the project's check command
//! (lint, type check, tests) runs in the task's worktree and the card shows the result
//! with the size of the change. A failure goes back to the Worker as its next prompt, a
//! few times at most, so work reaches Review already checked.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{now, AgentRole, AgentStatus, CheckState, Checks, Workspace, WorkspaceOrigin};
use tasktrail_core::proc;
use tasktrail_core::settings::CheckSettings;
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
    /// They passed on exactly this code before, so they didn't run again.
    pub reused: bool,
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
/// the fingerprint of the code it ran on (30.3). `previous`: the last result, which counts
/// again when it is a pass on exactly this (then `true` comes back with it).
fn run(worktree: &Path, base: &str, settings: &CheckSettings, log: &Path, previous: Option<&Checks>) -> (Checks, bool) {
    let (files, added, removed) = change_size(worktree, base);
    let mut checks = Checks { at: now(), files, added, removed, ..Default::default() };
    let Some(line) = command_line(settings, base) else { return (checks, false) };
    let before = fingerprint(worktree, base, &settings.inputs);
    if let Some(p) = previous.filter(|p| settings.reuse && holds(p, &line, before.as_deref())) {
        return (Checks { files, added, removed, auto: false, ..p.clone() }, true);
    }
    checks.command = Some(line.clone());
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
        // Changed while they ran: no one code passed, so nothing is kept of it.
        checks.fingerprint = before.filter(|b| fingerprint(worktree, base, &settings.inputs).as_ref() == Some(b));
    }
    (checks, false)
}

/// The project's check command as it runs, `{base}` filled in; `None` without one.
fn command_line(settings: &CheckSettings, base: &str) -> Option<String> {
    settings.command.as_deref().map(str::trim).filter(|c| !c.is_empty()).map(|c| c.replace("{base}", base))
}

/// The result is a pass of this command on this code.
fn holds(checks: &Checks, line: &str, code: Option<&str>) -> bool {
    checks.state == CheckState::Passed && checks.command.as_deref() == Some(line) && code.is_some() && checks.fingerprint.as_deref() == code
}

/// For the review gate, whatever the reuse setting: whether the project's checks are known
/// to pass on the code in the worktree (true without a command), and the command that did.
pub(crate) fn passed_for_gate(checks: Option<&Checks>, worktree: &Path, base: &str, settings: &CheckSettings) -> (bool, Option<String>) {
    if command_line(settings, base).is_none() {
        return (true, None);
    }
    let line = passed_here(checks, worktree, base, &CheckSettings { reuse: true, ..settings.clone() });
    (line.is_some(), line)
}

/// The check command, when the card's last result is a pass of it on exactly the code in
/// the worktree now.
pub(crate) fn passed_here(checks: Option<&Checks>, worktree: &Path, base: &str, settings: &CheckSettings) -> Option<String> {
    let line = command_line(settings, base).filter(|_| settings.reuse)?;
    // The cheap part first: no git when the result can't count anyway.
    let c = checks.filter(|c| holds(c, &line, c.fingerprint.as_deref()))?;
    (fingerprint(worktree, base, &settings.inputs) == c.fingerprint).then_some(line)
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

/// Paths git lists with `-z`, as they are: without it, it quotes the ones that aren't ASCII.
fn paths(list: &str) -> impl Iterator<Item = &str> {
    list.split('\0').filter(|p| !p.is_empty())
}

/// The files of the worktree that aren't as in its last commit, new ones included.
pub(crate) fn uncommitted(worktree: &Path) -> Option<BTreeSet<String>> {
    let changed = proc::git(worktree, &["diff", "--name-only", "--no-renames", "-z", "HEAD"]).ok()?;
    let new = proc::git(worktree, &["ls-files", "--others", "--exclude-standard", "-z"]).ok()?;
    Some(paths(&changed).chain(paths(&new)).map(str::to_string).collect())
}

/// A fingerprint of the code as it stands in the worktree (PLAN-30.md 30.3): every file
/// with its content, where the task starts (`base`), and the `inputs` git ignores.
/// Committing that same code leaves it the same. `None` when git can't say.
pub(crate) fn fingerprint(worktree: &Path, base: &str, inputs: &[String]) -> Option<String> {
    // The last commit's files, by git's own hash of each, then the ones changed since.
    let tree = proc::git(worktree, &["ls-tree", "-r", "-z", "HEAD"]).ok()?;
    let mut files: BTreeMap<String, String> = paths(&tree)
        .filter_map(|l| {
            let (info, path) = l.split_once('\t')?;
            Some((path.to_string(), info.rsplit(' ').next()?.to_string()))
        })
        .collect();
    let changed = uncommitted(worktree)?;
    let (there, gone): (Vec<&String>, Vec<&String>) = changed.iter().partition(|p| std::fs::symlink_metadata(worktree.join(p)).is_ok());
    for p in gone {
        files.remove(p);
    }
    if !there.is_empty() {
        // One path per line: one that can't be written so isn't known.
        if there.iter().any(|p| p.contains('\n') || p.starts_with('"')) {
            return None;
        }
        let list: String = there.iter().map(|p| format!("{p}\n")).collect();
        let hashes = proc::git_input(worktree, &["hash-object", "--stdin-paths"], &list).ok()?;
        let hashes: Vec<&str> = hashes.lines().collect();
        if hashes.len() != there.len() {
            return None;
        }
        files.extend(there.into_iter().cloned().zip(hashes.into_iter().map(str::to_string)));
    }
    let mut h = Fnv::new();
    // With no known start there is only the name `HEAD`, which every commit moves.
    if base != "HEAD" {
        h.write(proc::git(worktree, &["rev-parse", "--verify", &format!("{base}^{{commit}}")]).ok()?.trim().as_bytes());
    }
    for (path, hash) in &files {
        h.part(path.as_bytes());
        h.part(hash.as_bytes());
    }
    for i in inputs {
        h.part(i.as_bytes());
        match std::fs::read(worktree.join(i.trim())) {
            Ok(bytes) => h.part(&bytes),
            Err(_) => h.write(b"(none)"),
        }
    }
    Some(format!("{:016x}", h.0))
}

/// A short hash of a text, the same on every build and machine.
pub(crate) fn text_hash(text: &str) -> String {
    let mut h = Fnv::new();
    h.write(text.as_bytes());
    format!("{:016x}", h.0)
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
    /// One of several, with its length: two parts never read as another two.
    fn part(&mut self, bytes: &[u8]) {
        self.write(&(bytes.len() as u64).to_le_bytes());
        self.write(bytes);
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
    /// `auto`: the Worker finished, so the card moves on when they pass.
    pub(crate) fn run_checks(&mut self, client: Option<ClientId>, project: &str, card: &str, auto: bool) -> Result<()> {
        let store = self.store.clone();
        // Shared dependencies: a lockfile that changed gets its copy first (PLAN-31).
        let deps_ctx = self.work_ctx(project).ok().map(|(mut c, _, _)| {
            c.deps.holder = card.to_string();
            c
        });
        let dev_running = self.dev_session(card).is_some();
        let p = self.project_mut(project)?;
        let settings = p.state.meta.settings.checks.clone();
        let command = settings.command.clone().filter(|c| !c.trim().is_empty());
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
            command: None,
            auto,
            ..previous.clone().unwrap_or_default()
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
            // By hand (V) they always run.
            let (checks, reused) = run(Path::new(&ws.worktree), &base, &settings, &log, previous.as_ref().filter(|_| auto));
            let dirty = proc::git(Path::new(&ws.worktree), &["status", "--porcelain"]).is_ok_and(|s| !s.trim().is_empty());
            let _ = events.blocking_send(Event::Checked(CheckDone { client, project, card, auto, command, log, checks, reused, dirty, ws: changed }));
        });
        Ok(())
    }

    /// Failed checks sent back to the Worker in a row, on the card.
    pub(crate) fn set_check_tries(&mut self, project: &str, card: &str, tries: u32) {
        self.edit_card(project, card, |c| std::mem::replace(&mut c.check_tries, tries) != tries);
    }

    /// The daemon stopped while the card's checks ran: they run again, or the card says
    /// why not.
    pub(crate) fn rerun_checks(&mut self, project: &str, card: &str) {
        let Some(auto) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.checks.as_ref()).filter(|c| c.state == CheckState::Running).map(|c| c.auto) else { return };
        timeline(&self.store.clone(), project, card, now(), "checks", "TaskTrail stopped while the checks ran: they run again");
        if let Err(e) = self.run_checks(None, project, card, auto) {
            warn!(card, "the checks don't run again: {e:#}");
            self.edit_card(project, card, |c| c.checks.take().is_some());
            self.set_waits(project, card, Some(format!("the checks didn't run again after a restart: {e:#} (V runs them)")));
        }
    }

    pub(crate) fn on_checked(&mut self, done: CheckDone) {
        let CheckDone { client, project, card, auto, command, log, checks, reused, dirty, ws } = done;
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
            CheckState::Passed if reused => format!("the checks passed on exactly this code before: not run again · {size}"),
            CheckState::Passed => format!("checks passed · {size}"),
            CheckState::Failed => format!("checks failed · {size}"),
            _ => size.clone(),
        };
        timeline(&store, &project, &card, if reused { now() } else { checks.at }, "checks", &what);
        self.notify(&project, &[DaemonMsg::CardChanged { project: project.clone(), card: meta }]);

        // They ran for an approved card on its way to Ready to merge.
        if auto && self.approval_checked(&project, &card, &checks) {
            return;
        }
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
            self.set_check_tries(&project, &card, 0);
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
            let tries = self.projects.get(&project).and_then(|p| p.state.cards.get(&card)).map_or(0, |c| c.check_tries);
            let idle = worker.as_ref().and_then(|id| self.sessions.get(id)).is_some_and(|s| matches!(s.info.status, AgentStatus::Idle | AgentStatus::Done));
            match (&worker, command.as_deref()) {
                (Some(id), Some(cmd)) if tries < max && idle => {
                    let prompt = retry_prompt(cmd, &log, tries + 1, max);
                    self.type_in(id, prompt);
                    self.set_check_tries(&project, &card, tries + 1);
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
        let before = fingerprint(&dir, &base, &[]).unwrap();
        // Commit & log commits exactly that code: the same fingerprint.
        git(&["add", "."]);
        git(&["commit", "-qm", "work"]);
        assert_eq!(fingerprint(&dir, &base, &[]).unwrap(), before);
        // A changed file, or a new untracked one, changes it.
        std::fs::write(dir.join("a.txt"), "three\n").unwrap();
        let changed = fingerprint(&dir, &base, &[]).unwrap();
        assert_ne!(changed, before);
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        assert_eq!(fingerprint(&dir, &base, &[]).unwrap(), before);
        std::fs::write(dir.join("other.txt"), "x\n").unwrap();
        assert_ne!(fingerprint(&dir, &base, &[]).unwrap(), before);
        std::fs::remove_file(dir.join("other.txt")).unwrap();
        // A name that isn't ASCII, which git would quote: its content counts.
        std::fs::write(dir.join("নতুন.txt"), "one\n").unwrap();
        let one = fingerprint(&dir, &base, &[]).unwrap();
        std::fs::write(dir.join("নতুন.txt"), "two\n").unwrap();
        assert_ne!(fingerprint(&dir, &base, &[]).unwrap(), one);
        // No known start (an existing branch): two commits still aren't the same code.
        git(&["add", "."]);
        git(&["commit", "-qm", "more"]);
        let first = fingerprint(&dir, "HEAD", &[]).unwrap();
        std::fs::write(dir.join("a.txt"), "four\n").unwrap();
        let dirty = fingerprint(&dir, "HEAD", &[]).unwrap();
        git(&["commit", "-qam", "again"]);
        assert_ne!(first, dirty);
        assert_eq!(fingerprint(&dir, "HEAD", &[]).unwrap(), dirty, "committing it changes nothing");
        // A deleted file, and an ignored one the checks depend on.
        std::fs::remove_file(dir.join("a.txt")).unwrap();
        assert_ne!(fingerprint(&dir, "HEAD", &[]).unwrap(), dirty);
        git(&["checkout", "-q", "a.txt"]);
        std::fs::write(dir.join(".gitignore"), "local.cfg\n").unwrap();
        std::fs::write(dir.join("local.cfg"), "a").unwrap();
        let input = ["local.cfg".to_string()];
        let (without, with) = (fingerprint(&dir, "HEAD", &[]), fingerprint(&dir, "HEAD", &input));
        std::fs::write(dir.join("local.cfg"), "b").unwrap();
        assert_eq!(fingerprint(&dir, "HEAD", &[]), without);
        assert_ne!(fingerprint(&dir, "HEAD", &input), with);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pass_counts_again_only_for_the_same_command_and_code() {
        let dir = std::env::temp_dir().join(format!("tt-reuse-{}", uuid::Uuid::new_v4().simple()));
        let tree = dir.join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        let git = |args: &[&str]| proc::git(&tree, args).unwrap();
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(tree.join("a.txt"), "one\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "base"]);
        let log = dir.join("checks.log");
        let set = |c: &str| CheckSettings { command: Some(c.into()), ..Default::default() };
        let (pass, reused) = run(&tree, "HEAD", &set("exit 0"), &log, None);
        assert!(!reused && pass.fingerprint.is_some());
        assert!(run(&tree, "HEAD", &set("exit 0"), &log, Some(&pass)).1);
        assert_eq!(passed_here(Some(&pass), &tree, "HEAD", &set("exit 0")).as_deref(), Some("exit 0"));
        // Another command, reuse off, an old result with no command, changed code: it runs.
        assert_eq!(run(&tree, "HEAD", &set("exit 1"), &log, Some(&pass)).0.state, CheckState::Failed);
        assert_eq!(passed_here(Some(&pass), &tree, "HEAD", &set("exit 1")), None);
        assert!(!run(&tree, "HEAD", &CheckSettings { reuse: false, ..set("exit 0") }, &log, Some(&pass)).1);
        assert!(!run(&tree, "HEAD", &set("exit 0"), &log, Some(&Checks { command: None, ..pass.clone() })).1);
        std::fs::write(tree.join("a.txt"), "two\n").unwrap();
        assert!(!run(&tree, "HEAD", &set("exit 0"), &log, Some(&pass)).1);
        // Checks that change the code themselves: a pass, but of no one code.
        let (touched, _) = run(&tree, "HEAD", &set("echo x>made.txt"), &log, None);
        assert_eq!((touched.state, touched.fingerprint), (CheckState::Passed, None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn checks_run_in_the_worktree() {
        let dir = std::env::temp_dir().join(format!("tt-checks-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        proc::git(&dir, &["init", "-q"]).unwrap();
        std::fs::write(dir.join("a.txt"), "x\n").unwrap();
        let log = dir.join("checks.log");
        let run = |command: Option<&str>| super::run(&dir, "HEAD", &CheckSettings { command: command.map(str::to_string), ..Default::default() }, &log, None).0;
        let ok = run(Some("exit 0"));
        assert_eq!((ok.state, ok.files), (CheckState::Passed, 1), "a.txt is new and untracked");
        let bad = run(Some("echo broken here && exit 3"));
        assert_eq!(bad.state, CheckState::Failed);
        assert!(bad.summary.contains("broken here"), "{}", bad.summary);
        assert!(std::fs::read_to_string(&log).unwrap().starts_with("$ echo broken here"));
        assert!(std::fs::read_to_string(dir.join("checks-failure.md")).unwrap().contains("broken here"));
        assert!(bad.fingerprint.is_none(), "a failure has no fingerprint");
        let again = run(Some("exit 0"));
        assert!(!dir.join("checks-failure.md").exists(), "a pass removes the old report");
        assert_eq!(again.fingerprint, ok.fingerprint);
        let none = run(None);
        assert_eq!(none.state, CheckState::None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

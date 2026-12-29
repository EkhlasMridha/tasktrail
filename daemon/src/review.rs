//! The Reviewer (PLAN.md, 23.1): when the Worker says it is done and the checks pass, the
//! Reviewer reviews the card's commits against the plan and the story, runs the tests,
//! sends its review to the card's channel, and approves the card (on to Ready to merge) or sends it back to
//! the Worker with its findings, a few rounds at most.
//!
//! Also here: what TaskTrail tells an agent that is already running, typed into its session
//! once it is idle. (A resumed one gets it as its prompt, see `start_agent`.)

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use tasktrail_core::findings::{self, FindingState, Ledger};
use tasktrail_core::model::{now, AgentRole, AgentStatus, CardMeta, CheckState, Workspace, WorkspaceOrigin};
use tasktrail_core::settings::CheckSettings;
use tasktrail_proto::SessionId;
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{Daemon, Event};

/// How long an agent gets before TaskTrail types into it, and between tries.
const INPUT_DELAY: Duration = Duration::from_secs(4);
/// Enter comes this long after the text: right behind it, a CLI takes both as one paste and
/// the text stays in its input box.
const ENTER_DELAY: Duration = Duration::from_millis(800);
/// How long the CLI gets to show that it took the text, before Enter is pressed again.
const ENTER_CHECK: Duration = Duration::from_secs(4);
/// Enter is pressed at most this often for one text.
const ENTER_PRESSES: u32 = 4;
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

pub(crate) fn slashes(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

/// Lock files that are left out of the diffs the agents are given (PLAN-30.md, 30.5).
pub(crate) const LOCK_FILES: [&str; 11] = [
    "Cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
    "poetry.lock",
    "uv.lock",
    "Gemfile.lock",
    "composer.lock",
    "go.sum",
    "Pipfile.lock",
];

/// What TaskTrail already knows about the work when an agent looks at it (PLAN-30.md,
/// 30.3 and 30.5), worked out when its prompt is made.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ReviewFacts {
    /// The check command that passed on exactly this code, when it did.
    pub(crate) checked: Option<String>,
    /// Lock files the task's change touched (paths as git gives them).
    pub(crate) locks: Vec<String>,
    /// The head the Reviewer last sent back: its next round looks at the commits after it.
    pub(crate) since: Option<String>,
    /// Files with changes that aren't committed, which no `..HEAD` diff shows.
    pub(crate) uncommitted: Vec<String>,
    /// The files the change touches: all of them, or the ones since `since`.
    pub(crate) names: Vec<String>,
    /// The last reviewed commit isn't in the branch any more (a rebase): the whole change
    /// is reviewed again, from this commit.
    pub(crate) whole_from: Option<String>,
    /// The Reviewer's open findings, by id.
    pub(crate) open: Vec<String>,
    /// Others (the user's agents) found something that is open.
    pub(crate) others: bool,
    /// Findings the user takes as they are.
    pub(crate) accepted: Vec<String>,
    /// Test results that still hold, with their round; and the ones to test again.
    pub(crate) carried: Vec<(String, u32)>,
    pub(crate) retest: Vec<String>,
}

/// The test results of earlier rounds that hold for the code in the worktree: none of
/// the files they name changed since the commit they were tested on.
pub(crate) fn carried(tree: &Path, ledger: &Ledger, uncommitted: &[String]) -> Vec<(String, u32)> {
    let mut since: HashMap<&str, Option<Vec<String>>> = HashMap::new();
    let mut out = Vec::new();
    for p in ledger.may_carry() {
        let Some(head) = p.head.as_deref() else { continue };
        let changed = since.entry(head).or_insert_with(|| {
            // Rebased away: what changed since isn't known.
            in_history(tree, head).then(|| changed_files(tree, &format!("{head}..HEAD"))).flatten().map(|mut c| {
                c.extend(uncommitted.iter().cloned());
                c
            })
        });
        let Some(changed) = changed else { continue };
        // A file that isn't there was named wrongly, or is gone: nothing is known of it.
        let there = p.criterion.files.iter().all(|f| tree.join(f.trim()).exists());
        if changed.is_empty() || (there && findings::untouched(&p.criterion.files, changed)) {
            out.push((p.criterion.text.clone(), p.round));
        }
    }
    out
}

fn in_history(tree: &Path, commit: &str) -> bool {
    tasktrail_core::proc::git(tree, &["merge-base", "--is-ancestor", commit, "HEAD"]).is_ok()
}

/// Both names of a renamed file. `None`: git can't say.
fn changed_files(tree: &Path, range: &str) -> Option<Vec<String>> {
    let out = tasktrail_core::proc::git(tree, &["diff", "--name-only", "--no-renames", "-z", range]).ok()?;
    Some(out.split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect())
}

/// Where a rebased task's own commits start now: the fork point it was made at may be
/// far behind, and then others' commits would count as its change.
fn rebased_base(ws: &Workspace, base: &str) -> String {
    let tree = Path::new(&ws.worktree);
    let branch = match (&ws.fork_point, &ws.origin) {
        (Some(f), _) => f.branch.clone(),
        (None, WorkspaceOrigin::NewFromSource { source }) => source.clone(),
        _ => return base.to_string(),
    };
    let git = |args: &[&str]| tasktrail_core::proc::git(tree, args).ok().map(|o| o.trim().to_string());
    let nearest = [branch.clone(), format!("{branch}@{{upstream}}")]
        .iter()
        .filter_map(|b| git(&["merge-base", b, "HEAD"]))
        .filter_map(|c| Some((git(&["rev-list", "--count", &format!("{c}..HEAD")])?.parse::<u32>().ok()?, c)))
        .filter(|(n, _)| *n > 0)
        .min();
    nearest.map_or(base.to_string(), |(_, c)| c)
}

/// Names of uncommitted files an agent is given; the rest are counted.
const UNCOMMITTED_SHOWN: usize = 10;
/// The same for the files of the change.
const NAMES_SHOWN: usize = 40;

/// `a, b and 3 more`.
fn some_names(list: &[String], most: usize) -> String {
    let more = list.len().saturating_sub(most);
    let names = list.iter().take(most).cloned().collect::<Vec<_>>().join(", ");
    if more > 0 { format!("{names} and {more} more") } else { names }
}

pub(crate) fn names(list: &[String]) -> String {
    some_names(list, UNCOMMITTED_SHOWN)
}

/// What a review says on its `Verdict:` line, in lower case.
fn verdict_of(review: &str) -> Option<String> {
    let plain = |l: &str| l.trim().trim_matches(|c: char| "#*_>-` ".contains(c)).to_lowercase();
    review.lines().map(plain).find_map(|l| l.strip_prefix("verdict").and_then(|r| r.trim_start_matches(['*', '_', ' ']).strip_prefix(':').map(|v| v.trim_matches(|c: char| "*_`. ".contains(c)).to_string())))
}

/// Why this review can't approve the card, in words for the Reviewer; `None` when it
/// can. `written`: when it was sent; `since`: when the card came to Review.
pub(crate) fn approve_problem(review: Option<&str>, written: Option<u64>, since: Option<u64>) -> Option<String> {
    let Some(text) = review.filter(|t| !t.trim().is_empty()) else {
        return Some("There is no review yet: give it with the approval, `tasktrail agent approve --review -`.".into());
    };
    if let (Some(written), Some(since)) = (written, since) {
        if written < since {
            return Some("Your last review is from an earlier round: the card came back to Review after it. Review the work as it is now, and give the new review with `tasktrail agent approve --review -`.".into());
        }
    }
    match verdict_of(text) {
        Some(v) if v == "approve" || v == "approved" => None,
        Some(v) => Some(format!(
            "Your review says `Verdict: {v}`, not `Verdict: approve`. If the work is right, give the corrected review with `tasktrail agent approve --review -`; if it \
             needs changes, run `tasktrail agent send-back --to wip`, which sends this review back."
        )),
        None => Some("Your review has no verdict: start it with a line `Verdict: approve`, and give it again with `tasktrail agent approve --review -`.".into()),
    }
}

impl ReviewFacts {
    /// Works the facts out from the worktree (a few quick git calls).
    /// `dir`: the card's folder, for what earlier rounds found (a later round needs it).
    pub(crate) fn of(card: &CardMeta, ws: &Workspace, base: &str, checks: Option<&CheckSettings>, dir: Option<&Path>) -> ReviewFacts {
        let tree = Path::new(&ws.worktree);
        let checked = checks.and_then(|s| crate::checks::passed_here(card.checks.as_ref(), tree, base, s));
        let uncommitted: Vec<String> = crate::checks::uncommitted(tree).unwrap_or_default().into_iter().collect();
        let changed = |range: String| -> Vec<String> {
            let out = tasktrail_core::proc::git(tree, &["diff", "--name-only", "-z", &range]).unwrap_or_default();
            out.split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect()
        };
        let since = card.reviewed_head.clone().filter(|h| in_history(tree, h));
        let whole_from = (since.is_none() && card.reviewed_head.is_some()).then(|| rebased_base(ws, base));
        let all = changed(format!("{}...HEAD", whole_from.as_deref().unwrap_or(base)));
        let names = since.as_ref().map(|h| changed(format!("{h}..HEAD"))).filter(|n| !n.is_empty()).unwrap_or_else(|| all.clone());
        let mut out = ReviewFacts { checked, locks: lock_files(&all.join("\n")), since, uncommitted, names, whole_from, ..Default::default() };
        if let Some(ledger) = dir.and_then(|d| Ledger::read(d, card.review_rounds > 0).ok()) {
            out.open = ledger.for_reviewer().map(|t| t.finding.id.clone()).collect();
            out.others = ledger.open().any(|t| t.by != findings::REVIEWER);
            let accepted = ledger.findings.iter().filter(|t| t.state == FindingState::Accepted && t.by == findings::REVIEWER);
            out.accepted = accepted.map(|t| format!("{} ({})", t.finding.id, findings::short(&t.finding.problem))).collect();
            out.carried = carried(tree, &ledger, &out.uncommitted);
            out.retest = ledger.criteria.iter().map(|p| p.criterion.text.clone()).filter(|t| !out.carried.iter().any(|(c, _)| c == t)).collect();
        }
        out
    }

    /// The diff command for the task's change, lock files left out.
    pub(crate) fn diff(&self, range: &str) -> String {
        if self.locks.is_empty() {
            return format!("git diff {range}");
        }
        let skip: Vec<String> = self.locks.iter().map(|l| format!("':(exclude){l}'")).collect();
        format!("git diff {range} -- . {}", skip.join(" "))
    }

    /// The line that says which lock files were left out, and how to see them.
    pub(crate) fn locks_line(&self, range: &str) -> String {
        if self.locks.is_empty() {
            return String::new();
        }
        format!(" Lock files changed too ({0}): `git diff {range} -- {0}` shows them.", self.locks.join(" "))
    }

    /// The line that says what the diffs above leave out because it isn't committed.
    fn uncommitted_line(&self) -> String {
        if self.uncommitted.is_empty() {
            return String::new();
        }
        format!(
            " {} file(s) have changes that aren't committed, so no diff up to HEAD shows them: {}. They are part of the work: `git diff HEAD` \
             shows them, and `git status --short` lists the new files, to be read whole.",
            self.uncommitted.len(),
            names(&self.uncommitted)
        )
    }

    /// What there is to test, by name only: the diff comes after testing.
    fn names_line(&self) -> String {
        let mut out = String::new();
        if !self.names.is_empty() {
            out.push_str(&format!(" It changes {} file(s): {}.", self.names.len(), some_names(&self.names, NAMES_SHOWN)));
        }
        if !self.uncommitted.is_empty() {
            out.push_str(&format!(" {} file(s) have changes that aren't committed; they are part of the work: {}.", self.uncommitted.len(), names(&self.uncommitted)));
        }
        out
    }

    /// Why this round has the whole change again.
    fn whole_line(&self) -> &'static str {
        if self.whole_from.is_some() { " The branch was rebased since your last review, so this round covers the whole change." } else { "" }
    }

    /// What earlier rounds leave to test, and what they don't.
    fn earlier_line(&self) -> String {
        let quoted = |t: &str| format!("\"{}\"", t.split_whitespace().collect::<Vec<_>>().join(" "));
        let mut out = String::new();
        if !self.carried.is_empty() {
            let list: Vec<String> = self.carried.iter().map(|(t, n)| format!("{} (round {n})", quoted(t))).collect();
            out.push_str(&format!(" These results still hold, as none of their files changed; TaskTrail keeps them, so don't test or list them again: {}.", list.join(", ")));
        }
        if !self.retest.is_empty() {
            let list: Vec<String> = self.retest.iter().map(|t| quoted(t)).collect();
            out.push_str(&format!(" Test these again, and list each in your review with the same text: {}.", list.join(", ")));
        }
        if !self.accepted.is_empty() {
            out.push_str(&format!(" The user accepts these as they are, so leave them out: {}.", self.accepted.join(", ")));
        }
        out
    }

    /// What the agent is told about the checks that already ran on this code.
    fn checked_line(&self) -> Option<String> {
        self.checked.as_ref().map(|cmd| {
            format!(" TaskTrail ran `{cmd}` on exactly this code and it passed (output in checks.log). Don't run that command again; run other tests if your review needs them.")
        })
    }
}

/// The lock files among `git diff --name-only`'s paths.
pub(crate) fn lock_files(names: &str) -> Vec<String> {
    names
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| LOCK_FILES.contains(&l.rsplit('/').next().unwrap_or(l)))
        .map(str::to_string)
        .collect()
}

/// The task's changes as commands to read them.
/// `shared`: the other cards on the same branch (PLAN.md, 23.6), whose commits aren't
/// this review's.
fn task_changes(card: &CardMeta, base: &str, shared: &[String], facts: &ReviewFacts) -> String {
    let commits: Vec<String> = card.commits.iter().filter(|c| !c.gone).map(|c| c.hash.chars().take(10).collect()).collect();
    let range = format!("{base}...HEAD");
    let changes = if shared.is_empty() {
        let own = if commits.is_empty() { String::new() } else { format!(" Its own commits: {}.", commits.join(", ")) };
        format!(" Its changes: `git log --oneline {base}..HEAD` and `{}`.{own}{}", facts.diff(&range), facts.locks_line(&range))
    } else if commits.is_empty() {
        format!(" {} share this branch, and this task has no commits of its own yet: say so in your review.", shared.join(", "))
    } else {
        format!(
            " {} share this branch: review only this task's own commits, {} (`git show <hash>` for each), not the rest of the branch.",
            shared.join(", "),
            commits.join(", ")
        )
    };
    format!("{changes}{}", facts.uncommitted_line())
}

/// What the Reviewer is told when its testing passed: the code to read, and the form of
/// its review.
pub(crate) fn code_review_text(card: &CardMeta, base: &str, shared: &[String], facts: &ReviewFacts, open: &[String], exe: &str) -> String {
    let new = match &facts.since {
        Some(_) => new_commits(facts),
        None => String::new(),
    };
    let base = facts.whole_from.as_deref().unwrap_or(base);
    let new = format!("{}{new}", facts.whole_line());
    let warn = if facts.uncommitted.is_empty() { "" } else { " The card can't be approved while they aren't committed." };
    format!(
        "Recorded: testing passed on this code. Now review the code.{new}{}{warn}\n\nThen write your review: first a line `Verdict: approve` or \
         `Verdict: changes needed`, then what you checked, and at its end this block, filled in:\n\n{}\n\nGive it as the input of `{exe} agent approve --review -`, or \
         `{exe} agent send-back --to wip --findings -`, and end your turn. If the code changes before that, test it again first.",
        if facts.since.is_none() { task_changes(card, base, shared, facts) } else { String::new() },
        tasktrail_core::review::form(open)
    )
}

/// The two steps of a review, and how the first one ends.
fn steps(exe: &str) -> String {
    format!(
        "Work in this order:\n1. Test the work: try each thing the story asks for. TaskTrail holds `git diff` and `git show` back until this is done. Then run \
         `{exe} agent tested --result passed`, `--result failed`, or `--result blocked --why \"<what stops you>\"`.\n\
         2. Review the code, only when testing passed: TaskTrail's answer gives you the diff and the form of your review."
    )
}

/// What the Reviewer is told at the start of its session: what to test. The diff comes
/// with the answer to `tested`. `shared`: the other cards on the same branch.
pub(crate) fn reviewer_prompt(card: &CardMeta, ws: &Workspace, tracker: &str, shared: &[String], own: bool, facts: &ReviewFacts) -> String {
    let exe = slashes(&tasktrail_core::paths::sibling_exe("tasktrail"));
    let steps = steps(&exe);
    let changes = if shared.is_empty() { facts.names_line() } else { format!(" {} share this branch: review only this task's own work.", shared.join(", ")) };
    let mut checks = match &card.checks {
        Some(c) if c.state == CheckState::Passed && facts.checked.is_some() => format!(" TaskTrail's checks passed after the Worker's turn ({} files, +{} −{}).", c.files, c.added, c.removed),
        Some(c) if c.state == CheckState::Passed => " TaskTrail's checks passed earlier, but that result isn't known to hold for the code as it is now.".to_string(),
        Some(c) if c.state == CheckState::None => " No check command is set for this project, so nothing has been run yet.".to_string(),
        _ => String::new(),
    };
    let checked = facts.checked_line();
    if let Some(line) = &checked {
        checks.push_str(line);
    }
    if own {
        return format!(
            "{this}\n\nThis is task {id} \"{title}\". On TaskTrail's board you are this card's Reviewer. The Worker's work is in \
             this worktree (branch {branch}); what it was asked is in the brief above.{tracker}{changes}{checks}\n\n{steps}\n\nYour \
             review is Markdown and goes to the card's channel with your verdict, not to a file: first a line `Verdict: approve` or `Verdict: changes \
             needed`, then the rest.",
            this = crate::agents::THIS_TASK,
            id = card.code(),
            title = card.title.replace('"', "'"),
            branch = ws.branch,
        );
    }
    format!(
        "You are the Reviewer for task {id} \"{title}\". Review the Worker's work in this worktree (branch {branch}) against \
         the brief above.{tracker}{changes}{checks} {run}\n\n{steps}\n\nYour review is Markdown and goes to the card's channel with your verdict, not to a file: first a line \
         `Verdict: approve` or `Verdict: changes needed`, then what you checked, and for changes, each problem with where it \
         is and what to do.",
        id = card.code(),
        title = card.title.replace('"', "'"),
        branch = ws.branch,
        run = if checked.is_some() {
            "Follow the review steps in your job, if it has any. "
        } else {
            "Run the project's tests and checks, and follow the review steps in your job, if it has any. "
        },
    )
}

/// What one of the user's own agents is told at the start of its session (PLAN.md, 23.7
/// phase 6): where the work is; its job (from the rules, added after this) says what to do.
#[allow(clippy::too_many_arguments)]
pub(crate) fn custom_prompt(who: &str, board: &str, card: &CardMeta, ws: &Workspace, base: &str, tracker: &str, shared: &[String], facts: &ReviewFacts, own: bool) -> String {
    let commits: Vec<String> = card.commits.iter().filter(|c| !c.gone).map(|c| c.hash.chars().take(10).collect()).collect();
    let range = format!("{base}...HEAD");
    let changes = if shared.is_empty() {
        format!(" The task's changes: `git log --oneline {base}..HEAD` and `{}`.{}", facts.diff(&range), facts.locks_line(&range))
    } else if commits.is_empty() {
        format!(" {} share this branch, and this task has no commits of its own yet.", shared.join(", "))
    } else {
        format!(" {} share this branch: look only at this task's own commits, {} (`git show <hash>` for each).", shared.join(", "), commits.join(", "))
    };
    let changes = format!("{changes}{}", facts.uncommitted_line());
    if own {
        return format!(
            "{this}\n\nThis is task {id} \"{title}\". On TaskTrail's board you are this card's {who}, on the {board} board. The \
             Worker's work is in this worktree (branch {branch}); what it was asked is in the brief above.{tracker}{changes}",
            this = crate::agents::THIS_TASK,
            id = card.code(),
            title = card.title.replace('"', "'"),
            branch = ws.branch,
        );
    }
    format!(
        "You are the {who} for task {id} \"{title}\", on the {board} board. The Worker's work is in this worktree (branch \
         {branch}); what it was asked is in the brief above.{tracker}{changes} Do your job below on this task.",
        id = card.code(),
        title = card.title.replace('"', "'"),
        branch = ws.branch,
    )
}

/// "Its new commits: `git log --oneline <head>..HEAD` and `git diff <head>..HEAD`.",
/// when the head the agent last looked at is known.
fn new_commits(facts: &ReviewFacts) -> String {
    let commits = match &facts.since {
        Some(h) => {
            let head: String = h.chars().take(12).collect();
            let range = format!("{head}..HEAD");
            format!(" Its new commits: `git log --oneline {range}` and `{}`.{}", facts.diff(&range), facts.locks_line(&range))
        }
        None => String::new(),
    };
    format!("{commits}{}", facts.uncommitted_line())
}

/// One of the user's agents gets the card again after the Worker changed it (one line).
pub(crate) fn again_prompt(round: u32, facts: &ReviewFacts) -> String {
    if let Some(from) = &facts.whole_from {
        let range = format!("{from}...HEAD");
        return format!(
            "The Worker has changed the work since your last look (round {round}) and the branch was rebased, so look at the whole change: `{}`.{}{} Do your job again.",
            facts.diff(&range),
            facts.locks_line(&range),
            facts.uncommitted_line()
        );
    }
    format!("The Worker has changed the work since your last look (round {round}).{} Look at its new commits and do your job again.", new_commits(facts))
}

/// The Reviewer's next round, typed into its session (one line).
pub(crate) fn next_round_prompt(round: u32, facts: &ReviewFacts) -> String {
    let (tests, checked) = match facts.checked_line() {
        Some(line) => (String::new(), line),
        None => (" run the tests again,".to_string(), String::new()),
    };
    let exe = slashes(&tasktrail_core::paths::sibling_exe("tasktrail"));
    let list = tasktrail_core::channel::show(&exe, "findings");
    let start = match (facts.open.is_empty(), facts.others) {
        (false, _) => format!("The Worker has worked on your findings (review round {round}; open: {}; `{list}` shows them).", facts.open.join(", ")),
        (true, true) => format!("The Worker has worked on what others found (review round {round}; `{list}` shows it)."),
        (true, false) => format!("The work has changed since your last review (review round {round})."),
    };
    let first = if facts.open.is_empty() { "what the changes touch" } else { "the open findings and what the changes touch" };
    format!(
        "{start}{}{}{checked}{} First test {first},{tests} and record it with `{exe} agent tested --result passed` (or failed, or blocked --why \"<why>\"): when it passed, TaskTrail's answer \
         gives you the new commits to review. Then give your new review with your verdict.",
        facts.whole_line(),
        facts.names_line(),
        facts.earlier_line(),
    )
}

/// The Worker's next prompt when the Reviewer sends the card back (one line).
pub(crate) fn findings_prompt(who: &str, code: &str, round: u32, max: u32, exe: &str) -> String {
    let round_name = if who == "Reviewer" { "review round" } else { "round" };
    format!(
        "The {who} sent {code} back to you ({round_name} {round} of {max}). Run `{}` to read the open findings. Fix them in this worktree, \
         commit, and run `{exe} agent done` when you are finished.",
        tasktrail_core::channel::show(exe, "findings"),
    )
}

/// What an agent is told when the work comes back to it.
fn round_prompt(meta: &CardMeta, role: AgentRole, facts: &ReviewFacts) -> String {
    match role {
        AgentRole::Reviewer => next_round_prompt(meta.review_rounds + 1, facts),
        _ => again_prompt(meta.review_rounds + 1, facts),
    }
}

impl Daemon {
    /// The Worker's turn ended and the checks passed (and Commit & log, if it ran, is
    /// done): the card's Reviewer reviews it, if the card is still in Review.
    /// The same for one of the user's agents whose board comes before Review: it starts on
    /// the checked work (PLAN.md, 23.7 phase 6).
    pub(crate) fn start_review(&mut self, project: &str, card: &str) {
        let _timed = tasktrail_core::metrics::timer("start_review");
        let Some(meta) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned() else { return };
        let Some(role) = self.role_of_board(project, &meta.home_board) else { return };
        let job = self.job_of(project, card, role);
        if !(job == AgentRole::Reviewer || job.is_custom()) {
            return;
        }
        // An agent that ran before on this card gets the next round; a new one, its prompt.
        // The next round's facts come from git: read on the git lane, not on the event loop
        // (PLAN-34 34.3.3 item 2); the agent starts when they are back.
        let again = meta.review_rounds > 0 || meta.agent(role).is_some();
        match meta.workspace.clone().filter(|_| again) {
            Some(ws) => {
                let checks = self.projects.get(project).map(|p| p.state.meta.settings.checks.clone());
                let events = self.events.clone();
                let dir = self.store.card_dir(project, card);
                let (project, card) = (project.to_string(), card.to_string());
                self.git_lane.run(move || {
                    let facts = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ReviewFacts::of(&meta, &ws, &crate::checks::base_of(&ws), checks.as_ref(), Some(&dir)))).unwrap_or_default();
                    let _ = events.blocking_send(Event::ReviewFacts { project, card, facts: Box::new(facts) });
                });
            }
            None => {
                let followup = again.then(|| round_prompt(&meta, job, &ReviewFacts::default()));
                info!(project, card, round = meta.review_rounds + 1, role = role.name(), "the work is checked: the next agent looks at it");
                self.arrived_with(project, card, &meta.home_board.clone(), followup);
            }
        }
    }

    /// The next round's facts were read: the next agent looks at the work, if the card is
    /// still where it was checked.
    pub(crate) fn on_review_facts(&mut self, project: &str, card: &str, facts: ReviewFacts) {
        let Some(meta) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned() else { return };
        let Some(role) = self.role_of_board(project, &meta.home_board) else { return };
        let job = self.job_of(project, card, role);
        if !(job == AgentRole::Reviewer || job.is_custom()) {
            return;
        }
        let followup = Some(round_prompt(&meta, job, &facts));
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
            let clean = tasktrail_core::leftovers::uncommitted_work(Path::new(&tree)).is_ok_and(|files| files.is_empty());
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
        if self.agent_session(card, self.agent_for(project, AgentRole::Reviewer)).is_some() {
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
        if !takes_input(&s.info.status, s.info.last_event.as_deref()) {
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
        // A Reviewer whose next step is testing again takes its turn in the browser.
        if p.keep && !self.browser_turn(session) {
            self.schedule_input(session);
            return;
        }
        self.pending_input.remove(session);
        self.type_in(session, p.text);
        info!(session, "typed the agent's next step into its session");
        if let (Some(l), true) = (self.agent_links.get(session).cloned(), p.keep) {
            self.step_given(&l.project, &l.card, l.role);
        }
    }

    /// Types a message into an agent's session, after the note that its instructions
    /// changed, when it hasn't had that yet.
    pub(crate) fn type_in(&mut self, session: &SessionId, text: String) {
        let text = match self.new_instructions.remove(session) {
            Some(new) => {
                if let Some(l) = self.agent_links.get(session).cloned() {
                    self.edit_card(&l.project, &l.card, |c| c.session_mut(l.run).map(|r| r.instructions = Some(new.key)).is_some());
                }
                format!("{} {text}", new.note)
            }
            None => text,
        };
        self.note_typed(session, &text);
        if let Some(pty) = self.sessions.get(session).and_then(|s| s.pty.as_ref()) {
            let _ = pty.input.send(text.into_bytes());
            self.enter_in(session, ENTER_DELAY, Instant::now(), 0);
        }
    }

    fn enter_in(&self, session: &SessionId, wait: Duration, typed: Instant, presses: u32) {
        let events = self.events.clone();
        let session = session.clone();
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let _ = events.send(Event::PressEnter { session, typed, presses }).await;
        });
    }

    /// Presses Enter after a typed text, and again while the agent shows no sign that it
    /// took it (its hooks report a prompt it got).
    pub(crate) fn press_enter(&mut self, session: &SessionId, typed: Instant, presses: u32) {
        let Some(s) = self.sessions.get(session) else { return };
        let Some(pty) = s.pty.as_ref() else { return };
        // Any hook since then: it took the text, or asks something Enter would answer.
        if presses > 0 && s.last_sign > typed {
            return;
        }
        if presses >= ENTER_PRESSES {
            warn!(session, "the agent didn't take what TaskTrail typed into it");
            if let Some(l) = self.agent_links.get(session).cloned() {
                let who = l.role.name();
                timeline(&self.store, &l.project, &l.card, now(), "agent", &format!("the {who} hasn't taken what TaskTrail typed into its session: open it and press Enter"));
                self.toast(crate::watch::Toast::NeedsYou, session, &format!("The {who} hasn't taken its next step: open it and press Enter"));
            }
            return;
        }
        let _ = pty.input.send(b"\r".to_vec());
        self.enter_in(session, ENTER_CHECK, typed, presses + 1);
    }

    /// Keeps what an agent has yet to be told, on the card too: a restart doesn't lose it.
    pub(crate) fn keep_step(&mut self, project: &str, card: &str, role: AgentRole, text: &str) {
        self.edit_card(project, card, |c| c.next_steps.insert(role, text.to_string()).as_deref() != Some(text));
    }

    /// The agent was told its next step.
    pub(crate) fn step_given(&mut self, project: &str, card: &str, role: AgentRole) {
        self.edit_card(project, card, |c| c.next_steps.remove(&role).is_some());
    }

    /// What the agent is told at its start: kept in memory, else on the card (from before
    /// a restart).
    pub(crate) fn take_followup(&mut self, project: &str, card: &str, role: AgentRole) -> Option<String> {
        self.followups.remove(&(card.to_string(), role)).or_else(|| self.projects.get(project)?.state.cards.get(card)?.next_steps.get(&role).cloned())
    }

    /// The agent's session ended before its next step could be typed in: the step waits
    /// for its next start, which comes now while the card is still on its board.
    fn followup_after_exit(&mut self, session: &SessionId, text: String) {
        let Some(l) = self.agent_links.get(session).cloned() else { return };
        self.keep_step(&l.project, &l.card, l.role, &text);
        self.followups.insert((l.card.clone(), l.role), text);
        let home = self.projects.get(&l.project).and_then(|p| p.state.cards.get(&l.card)).filter(|c| c.works_here(l.role)).map(|c| c.home_board.clone());
        let Some(board) = home else { return };
        if self.agent_session(&l.card, l.role).is_some() {
            return;
        }
        info!(card = l.card, role = l.role.name(), "the session ended before its next step: it starts again with it");
        timeline(&self.store.clone(), &l.project, &l.card, now(), "agent", &format!("the {} stopped before TaskTrail could give it its next step: it starts again with it", l.role.name()));
        self.arrive(&l.project, &l.card, &board, None, true);
    }
}

/// Instructions that changed since a resumed conversation began, until it is told.
#[derive(Debug, Clone)]
pub(crate) struct NewInstructions {
    /// One line naming the file they are in.
    pub(crate) note: String,
    /// Their hash, for the run's record once they were given.
    pub(crate) key: String,
}

/// Text waiting to be typed into an agent's session.
#[derive(Debug, Clone)]
pub(crate) struct PendingInput {
    pub(crate) text: String,
    pub(crate) tries: u32,
    /// The agent's next step: never dropped.
    pub(crate) keep: bool,
}

/// The agent is between turns, so a text typed in now starts its next one. Claude Code says
/// it is "waiting for your input" when it was idle for a minute: that is no question.
fn takes_input(status: &AgentStatus, last_event: Option<&str>) -> bool {
    match status {
        AgentStatus::Idle | AgentStatus::Done => true,
        AgentStatus::WaitingForInput => last_event.is_some_and(|e| e.contains("is waiting for your input")),
        _ => false,
    }
}

/// A plain text is dropped after `INPUT_TRIES`; the next step is kept.
fn give_up(p: &PendingInput) -> bool {
    !p.keep && p.tries + 1 >= INPUT_TRIES
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_agent_idle_for_a_minute_still_takes_its_next_step() {
        assert!(takes_input(&AgentStatus::Idle, None) && takes_input(&AgentStatus::Done, None));
        assert!(takes_input(&AgentStatus::WaitingForInput, Some("Claude is waiting for your input")));
        assert!(!takes_input(&AgentStatus::WaitingForInput, Some("Claude needs your permission to use Bash")), "a question isn't answered for the user");
        assert!(!takes_input(&AgentStatus::WaitingForInput, None) && !takes_input(&AgentStatus::Working, None));
    }

    #[test]
    fn the_prompts_name_the_channel_and_stay_one_line() {
        let w = findings_prompt("Reviewer", "TT-1", 2, 3, "tasktrail");
        assert!(!w.contains('\n') && w.contains("`tasktrail channel --only findings`") && w.contains("round 2 of 3") && w.contains("tasktrail agent done"), "{w}");
        let r = next_round_prompt(2, &ReviewFacts::default());
        assert!(!r.contains('\n') && r.contains("give your new review") && r.contains("round 2"), "{r}");
        assert!(r.contains("run the tests again"), "{r}");
    }

    #[test]
    fn only_this_rounds_approving_review_approves() {
        let why = |text: Option<&str>, written, since| approve_problem(text, written, since);
        for ok in ["Verdict: approve\n\nfine", "# Review\n\n**Verdict:** Approve.", "**Verdict: approved**", "## verdict : approve"] {
            assert_eq!(why(Some(ok), Some(20), Some(10)), None, "{ok}");
        }
        assert!(why(None, None, None).unwrap().contains("no review yet"));
        assert!(why(Some(" \n"), Some(20), Some(10)).unwrap().contains("no review yet"));
        assert!(why(Some("Looks fine."), Some(20), Some(10)).unwrap().contains("has no verdict"));
        assert!(why(Some("Verdict: changes needed\n- approve later"), Some(20), Some(10)).unwrap().contains("Verdict: changes needed"));
        assert!(why(Some("Verdict: approve once fixed"), Some(20), Some(10)).is_some(), "not a plain approval");
        // Written before the card came back to Review; the same second counts as now.
        assert!(why(Some("Verdict: approve"), Some(9), Some(10)).unwrap().contains("earlier round"));
        assert_eq!(why(Some("Verdict: approve"), Some(10), Some(10)), None);
        assert_eq!(why(Some("Verdict: approve"), Some(9), None), None, "a card from before the time was kept");
    }

    #[test]
    fn uncommitted_work_is_named() {
        let long: Vec<String> = (0..50).map(|i| format!("n{i}")).collect();
        assert!(ReviewFacts { names: long, ..Default::default() }.names_line().contains("n39 and 10 more"));
        let facts = ReviewFacts { uncommitted: (0..12).map(|i| format!("f{i}.rs")).collect(), since: Some("abc".into()), ..Default::default() };
        let line = next_round_prompt(2, &facts);
        assert!(line.contains("12 file(s)") && line.contains("f9.rs and 2 more") && !line.contains("f10.rs") && !line.contains('\n'), "{line}");
        assert_eq!(ReviewFacts::default().uncommitted_line(), "");
    }

    #[test]
    fn lock_files_stay_out_of_the_diffs() {
        let names = "src/main.rs\nCargo.lock\nweb/package-lock.json\nlocks/Cargo.lock.md\n";
        let locks = lock_files(names);
        assert_eq!(locks, vec!["Cargo.lock".to_string(), "web/package-lock.json".to_string()]);
        let facts = ReviewFacts { locks, ..Default::default() };
        assert_eq!(facts.diff("main...HEAD"), "git diff main...HEAD -- . ':(exclude)Cargo.lock' ':(exclude)web/package-lock.json'");
        assert!(facts.locks_line("main...HEAD").contains("Lock files changed too (Cargo.lock web/package-lock.json): `git diff main...HEAD -- Cargo.lock web/package-lock.json`"));
        // No lock file: the diff is as it was.
        let none = ReviewFacts::default();
        assert_eq!(none.diff("main...HEAD"), "git diff main...HEAD");
        assert_eq!(none.locks_line("main...HEAD"), "");
        assert!(lock_files("src/a.rs\n").is_empty());
    }

    #[test]
    fn a_second_round_gets_the_range_and_the_checks_that_ran() {
        let facts = ReviewFacts { since: Some("0123456789abcdef".into()), checked: Some("cargo test".into()), ..Default::default() };
        let r = next_round_prompt(2, &facts);
        assert!(r.contains("agent tested --result passed") && !r.contains("git diff"), "the diff comes after testing: {r}");
        let code = code_review_text(&CardMeta::default(), "main", &[], &facts, &[], "tasktrail");
        assert!(code.contains("Its new commits: `git log --oneline 0123456789ab..HEAD` and `git diff 0123456789ab..HEAD`."), "{code}");
        assert!(code.contains("```tasktrail-review") && !code.contains("main...HEAD"), "{code}");
        let first = code_review_text(&CardMeta::default(), "main", &[], &ReviewFacts::default(), &[], "tasktrail");
        assert!(first.contains("`git diff main...HEAD`"), "{first}");
        assert!(r.contains("TaskTrail ran `cargo test` on exactly this code and it passed"), "{r}");
        assert!(!r.contains("run the tests again"), "{r}");
        assert!(!r.contains('\n'));
        let a = again_prompt(3, &facts);
        assert!(a.contains("0123456789ab..HEAD") && !a.contains('\n'), "{a}");
        assert_eq!(again_prompt(3, &ReviewFacts::default()), "The Worker has changed the work since your last look (round 3). Look at its new commits and do your job again.");
    }

    #[test]
    fn a_later_round_keeps_what_no_change_touched_and_a_rebase_starts_over() {
        let dir = std::env::temp_dir().join(format!("tt-later-{}", uuid::Uuid::new_v4().simple()));
        let (tree, card_dir) = (dir.join("tree"), dir.join("card"));
        std::fs::create_dir_all(tree.join("src")).unwrap();
        std::fs::create_dir_all(&card_dir).unwrap();
        let git = |args: &[&str]| tasktrail_core::proc::git(&tree, args).unwrap().trim().to_string();
        let commit = |file: &str, text: &str| {
            std::fs::write(tree.join(file), text).unwrap();
            git(&["add", "."]);
            git(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "-m", file]);
            git(&["rev-parse", "HEAD"])
        };
        git(&["init", "-q", "-b", "main"]);
        let fork = commit("README.md", "app");
        git(&["checkout", "-q", "-b", "task"]);
        commit("src/a.ts", "1");
        let reviewed = commit("src/b.ts", "1");
        let block = r#"{"criteria":[{"text":"A","result":"passed","files":["src/a.ts"]},{"text":"B","result":"passed","files":["src/b.ts"]},{"text":"Gone","result":"passed","files":["src/c.ts"]},{"text":"Unknown","result":"passed"}],
            "findings":[{"severity":"blocking","problem":"x"}]}"#;
        let mut l = Ledger::default();
        l.apply(&serde_json::from_str(block).unwrap(), 1, Some(&reviewed));
        l.write(&card_dir).unwrap();
        let ws = Workspace {
            worktree: tree.display().to_string(),
            branch: "task".into(),
            origin: WorkspaceOrigin::NewFromSource { source: "main".into() },
            fork_point: Some(tasktrail_core::model::ForkPoint { branch: "main".into(), commit: fork.clone() }),
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: tasktrail_core::settings::SetupProvider::Builtin,
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        };
        let card = CardMeta { reviewed_head: Some(reviewed.clone()), review_rounds: 1, ..Default::default() };
        let facts = || ReviewFacts::of(&card, &ws, &fork, None, Some(&card_dir));
        assert_eq!(facts().carried.len(), 4, "nothing changed: everything holds");

        commit("src/b.ts", "2");
        let f = facts();
        assert_eq!((f.carried.clone(), f.whole_from.clone(), f.names.clone()), (vec![("A".to_string(), 1)], None, vec!["src/b.ts".to_string()]));
        let text = next_round_prompt(2, &f);
        assert!(text.contains("open: F1;") && text.contains("don't test or list them again: \"A\" (round 1)") && text.contains("same text: \"B\", \"Gone\", \"Unknown\"") && !text.contains('\n'), "{text}");
        std::fs::write(tree.join("src/a.ts"), "not committed").unwrap();
        assert!(facts().carried.is_empty(), "an uncommitted change counts");
        git(&["checkout", "-q", "src/a.ts"]);

        // Rebased onto a newer main: nothing is kept, and the whole change is only the
        // task's own, not what main got meanwhile.
        git(&["checkout", "-q", "main"]);
        let main = commit("other.txt", "theirs");
        git(&["checkout", "-q", "task"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "rebase", "-q", "main"]);
        let f = facts();
        assert_eq!((f.carried.len(), f.since.clone(), f.whole_from.clone()), (0, None, Some(main.clone())));
        assert_eq!(f.names, ["src/a.ts", "src/b.ts"]);
        assert!(next_round_prompt(2, &f).contains("The branch was rebased"));
        let code = code_review_text(&card, &fork, &[], &f, &f.open, "tasktrail");
        assert!(code.contains(&format!("`git diff {main}...HEAD`")) && code.contains("rebased") && code.contains("\"id\": \"F1\""), "{code}");
        let own = again_prompt(2, &f);
        assert!(own.contains(&format!("{main}...HEAD")) && !own.contains('\n'), "{own}");
        let _ = std::fs::remove_dir_all(&dir);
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

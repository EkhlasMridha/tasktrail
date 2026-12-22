//! The review gate: the Reviewer tests first (`tasktrail agent tested`), then reads the
//! code, and its approval counts only for the code it tested. The conditions are checked
//! when it asks and again when the card moves. Git is read on the git lane, never on the
//! event loop.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use tasktrail_core::findings::{self, Ledger, CHECKS, REVIEWER};
use tasktrail_core::model::{now, AgentAction, AgentRole, CardMeta, CheckState, Checks, Provider, Verdict, Workspace, READY, REVIEW, WIP};
use tasktrail_core::review::{self, Criterion, Phase, Record, ReviewState, TestResult};
use tasktrail_core::settings::{CheckSettings, ReviewGate};
use tasktrail_proto::SessionId;
use tracing::{info, warn};

use crate::agents::AgentLink;
use crate::projects::timeline;
use crate::review::ReviewFacts;
use crate::state::{ClientId, Daemon, Event};

/// The longest an approved card waits for git before it waits for the user instead.
const GIT_LIMIT: Duration = Duration::from_secs(60);
/// Approvals in a row that can't be carried out and go back to the Reviewer by themselves.
const AGAIN: u32 = 2;

/// What git says about the worktree when the gate is asked.
#[derive(Debug, Clone, Default)]
pub(crate) struct GateFacts {
    /// The code, by its content. `None`: git couldn't say.
    pub(crate) code: Option<String>,
    pub(crate) head: Option<String>,
    /// Not committed; empty in a worktree other work shares, where it may not be this card's.
    pub(crate) uncommitted: Vec<String>,
    /// The project's checks passed on this code, or it has none.
    pub(crate) checks: bool,
    /// The check command, when it did.
    pub(crate) command: Option<String>,
    /// The branch it is on, when that isn't the task's; empty: none.
    pub(crate) off_branch: Option<String>,
    /// No other work changes this worktree.
    pub(crate) own: bool,
    /// Nothing at all is uncommitted, wherever the worktree is.
    pub(crate) clean: bool,
    /// Test results from earlier rounds that hold for this code.
    pub(crate) carried: Vec<String>,
    /// What the Reviewer is given to read, when testing passed.
    pub(crate) review: Option<ReviewFacts>,
}

impl GateFacts {
    fn read(card: &CardMeta, ws: &Workspace, settings: &CheckSettings, own: bool, why: &GateFor, dir: &Path) -> GateFacts {
        let tree = Path::new(&ws.worktree);
        let base = crate::checks::base_of(ws);
        let head = tasktrail_core::proc::git(tree, &["rev-parse", "HEAD"]).ok().map(|h| h.trim().to_string());
        // A worktree whose files can't all be hashed (a changed submodule) goes by its commit.
        let code = crate::checks::fingerprint(tree, "HEAD", &[]).or_else(|| head.as_ref().map(|h| format!("commit {h}")));
        let changes = crate::checks::uncommitted(tree);
        let clean = changes.as_ref().is_some_and(|c| c.is_empty());
        let uncommitted: Vec<String> = changes.unwrap_or_default().into_iter().collect();
        let carried = match why {
            GateFor::Look => Vec::new(),
            _ => crate::review::carried(tree, &Ledger::read(dir, card.review_rounds > 0).unwrap_or_default(), &uncommitted).into_iter().map(|(text, _)| text).collect(),
        };
        let uncommitted = if own { uncommitted } else { Vec::new() };
        let (checks, command) = crate::checks::passed_for_gate(card.checks.as_ref(), tree, &base, settings);
        let off_branch = crate::after_turn::branch_of(tree).filter(|b| *b != ws.branch);
        let passed = matches!(why, GateFor::Ask { action: AgentAction::Tested { result: TestResult::Passed, .. }, .. });
        let review = passed.then(|| ReviewFacts::of(card, ws, &base, Some(settings), Some(dir)));
        GateFacts { code, head, uncommitted, checks, command, clean, carried, review, own, off_branch }
    }
}

/// What the gate was read for.
#[derive(Debug, Clone)]
pub(crate) enum GateFor {
    /// The Reviewer's `tested` or `approve`, to be answered.
    Ask { client: ClientId, session: SessionId, action: AgentAction, stamp: Option<u64> },
    /// An agent's turn ended and its card is to move on.
    Move(Instant),
    /// Whether an approved card's code is still what was reviewed.
    Look,
}

/// A card on its way past the gate, while git is read (or the checks run).
#[derive(Debug, Clone)]
pub(crate) struct Passing {
    link: AgentLink,
    since: Instant,
    /// The checks just ran for it.
    checked: bool,
}

/// What an approval misses beside the review file itself, one line each.
pub(crate) fn missing(state: Option<&ReviewState>, facts: &GateFacts, review: &str, ledger: &Ledger) -> Vec<String> {
    let mut out = Vec::new();
    let phase = state.map_or(Phase::Testing, |s| s.phase);
    match phase {
        Phase::CodeReview | Phase::Approved => match (&facts.code, state.and_then(|s| s.code.as_ref())) {
            (None, _) => out.push("git can't read this worktree, so TaskTrail doesn't know which code you tested".into()),
            (Some(now), Some(tested)) if now == tested => {}
            _ => out.push("the code changed after you tested it: test what changed, then run `tasktrail agent tested --result passed` again".into()),
        },
        _ => out.push("testing isn't recorded for this round: test the work, then run `tasktrail agent tested --result passed`".into()),
    }
    if !facts.uncommitted.is_empty() {
        out.push(format!(
            "{} file(s) aren't committed ({}): if your tests made them, remove them; if they are the Worker's, send the card back so that they are committed",
            facts.uncommitted.len(),
            crate::review::names(&facts.uncommitted)
        ));
    }
    if let Some(on) = &facts.off_branch {
        let on = if on.is_empty() { "no branch".to_string() } else { format!("the branch {on}") };
        out.push(format!("the worktree is on {on}, not on the task's: send the card back, or tell the user"));
    }
    let began = state.and_then(|s| s.began.as_ref());
    if facts.own && facts.code.is_some() && began.is_some_and(|b| Some(b) != facts.code.as_ref()) {
        out.push("the code isn't what it was when your turn began, and the Reviewer doesn't change code: undo it if you or your tests changed it, else send the card back or tell the user".into());
    }
    out.extend(review::block_problems(review, ledger, &facts.carried));
    out
}

impl Daemon {
    /// The card's own gate, else the project's.
    pub(crate) fn gate_enforced(&self, project: &str, card: &str) -> bool {
        let project_gate = self.projects.get(project).map(|p| p.state.meta.settings.review_gate).unwrap_or_default();
        self.gate_card(project, card).map_or(project_gate, |c| review::gate_of(c, project_gate)) == ReviewGate::Enforce
    }

    /// The user chose the card's gate (`None`: the project's again). It counts at once, for
    /// a Reviewer that runs too.
    pub(crate) fn set_card_gate(&mut self, project: &str, card: &str, gate: Option<ReviewGate>) -> Result<()> {
        let default = self.project_mut(project)?.state.meta.settings.review_gate;
        if self.gate_card(project, card).is_none() {
            bail!("no card {card}");
        }
        let changed = self.edit_card(project, card, |c| {
            let changed = std::mem::replace(&mut c.review_gate, gate) != gate;
            if changed {
                c.updated_at = now();
            }
            changed
        });
        if changed.is_some() {
            timeline(&self.store.clone(), project, card, now(), "review gate", &review::gate_label(gate, default));
            self.sync_testing_rule(project, card);
        }
        Ok(())
    }

    fn gate_card(&self, project: &str, card: &str) -> Option<&CardMeta> {
        self.projects.get(project).and_then(|p| p.state.cards.get(card))
    }

    /// Reads the worktree on the git lane; `Event::Gate` brings it back. False when the
    /// card has no worktree to read.
    fn read_gate(&self, project: &str, card: &str, why: GateFor) -> bool {
        let Some(meta) = self.gate_card(project, card).cloned() else { return false };
        let Some(ws) = meta.workspace.clone().filter(|w| Path::new(&w.worktree).exists()) else { return false };
        let settings = self.projects.get(project).map(|p| p.state.meta.settings.checks.clone()).unwrap_or_default();
        let own = !ws.in_primary && self.sharers(project, card).is_empty();
        let dir = self.store.card_dir(project, card);
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        self.git_lane.run(move || {
            let facts = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| GateFacts::read(&meta, &ws, &settings, own, &why, &dir))).unwrap_or_default();
            let _ = events.blocking_send(Event::Gate { project, card, why, facts: Some(Box::new(facts)) });
        });
        true
    }

    /// An agent's request that needs the worktree read first (the Reviewer's `tested
    /// --result passed` and `approve`): true when it is, and is answered after.
    pub(crate) fn ask_gate(&self, client: ClientId, session: &SessionId, action: &AgentAction, stamp: Option<u64>) -> bool {
        if !matches!(action, AgentAction::Approve | AgentAction::Tested { result: TestResult::Passed | TestResult::Failed, .. }) {
            return false;
        }
        let Some(link) = self.agent_links.get(session).filter(|l| l.role == AgentRole::Reviewer) else { return false };
        self.read_gate(&link.project, &link.card, GateFor::Ask { client, session: session.clone(), action: action.clone(), stamp })
    }

    pub(crate) fn on_gate(&mut self, project: &str, card: &str, why: GateFor, facts: Option<GateFacts>) {
        match why {
            GateFor::Ask { client, session, action, stamp } => self.answer_agent(client, &session, action, stamp, facts.as_ref()),
            GateFor::Move(since) => self.on_gate_move(project, card, since, facts),
            GateFor::Look => {
                let Some(facts) = facts else { return };
                self.edit_card(project, card, |c| match c.review.as_mut() {
                    Some(r) if r.phase == Phase::Approved && facts.code.is_some() => {
                        let changed = r.code != facts.code;
                        std::mem::replace(&mut r.changed, changed) != changed
                    }
                    _ => false,
                });
            }
        }
    }

    /// An approved card past Review: is its code still what was reviewed? Asked when its
    /// commits change, when it moves and when the project's refs change.
    pub(crate) fn look_at_review(&self, project: &str, card: &str) {
        let Some(c) = self.gate_card(project, card) else { return };
        let approved = c.review.as_ref().is_some_and(|r| r.phase == Phase::Approved);
        if approved && c.home_board != REVIEW && c.home_board != WIP && c.stage != tasktrail_core::model::CardStage::Merged {
            self.read_gate(project, card, GateFor::Look);
        }
    }

    /// The same for every card that is ready to merge.
    pub(crate) fn look_at_reviews(&self, project: &str) {
        let ready: Vec<String> = self.projects.get(project).map(|p| p.state.cards.values().filter(|c| c.home_board == READY).map(|c| c.id.clone()).collect()).unwrap_or_default();
        for card in ready {
            self.look_at_review(project, &card);
        }
    }

    fn set_review(&mut self, project: &str, card: &str, f: impl FnOnce(&mut ReviewState)) {
        self.edit_card(project, card, |c| {
            let mut r = c.review.clone().unwrap_or_default();
            f(&mut r);
            let changed = c.review.as_ref() != Some(&r);
            c.review = Some(r);
            changed
        });
        self.sync_testing_rule(project, card);
        self.refresh_browser();
    }

    /// The Reviewer's guard holds the diff back until testing is done.
    pub(crate) fn holds_diff(&self, project: &str, card: &str, provider: Provider) -> bool {
        // opencode gets its rules at its start, and they can't be lifted while it runs.
        provider != Provider::Opencode
            && self.gate_enforced(project, card)
            && !self.gate_card(project, card).and_then(|c| c.review.as_ref()).is_some_and(|r| matches!(r.phase, Phase::CodeReview | Phase::Approved))
    }

    /// The running Reviewer's guard follows where the review stands.
    pub(crate) fn sync_testing_rule(&self, project: &str, card: &str) {
        let Some(id) = self.agent_session(card, AgentRole::Reviewer) else { return };
        let provider = self.sessions.get(&id).and_then(|s| s.info.provider).unwrap_or_default();
        let holds = self.holds_diff(project, card, provider);
        self.edit_guard(&id, |g| {
            g.set_testing(holds);
        });
    }

    /// `tasktrail agent tested`: how testing went, and what comes next.
    pub(crate) fn accept_tested(&mut self, session: &SessionId, link: &AgentLink, meta: &CardMeta, result: TestResult, why: &str, facts: Option<&GateFacts>) -> Result<String> {
        let store = self.store.clone();
        let dir = store.card_dir(&link.project, &link.card);
        let path = crate::review::slashes(&dir.join("review.md"));
        let exe = tasktrail_core::paths::sibling_exe("tasktrail").display().to_string().replace('\\', "/");
        let open: Vec<String> = self.ledger(&link.project, &link.card).for_reviewer().map(|t| t.finding.id.clone()).collect();
        // The commit it tested, for results that later rounds may keep.
        let head = facts.filter(|f| f.clean).and_then(|f| f.head.clone());
        let carried = facts.map(|f| f.carried.clone()).unwrap_or_default();
        let note = |text: &str| timeline(&store, &link.project, &link.card, now(), "agent", text);
        match result {
            TestResult::Passed => {
                let Some(facts) = facts.filter(|f| f.code.is_some()) else {
                    bail!("Not recorded: git can't read this worktree, so TaskTrail doesn't know which code you tested. Look at `git status`, then run it again.");
                };
                self.set_review(&link.project, &link.card, |r| {
                    let (again, began, touched) = (r.again, r.began.take(), r.touched);
                    *r = ReviewState { phase: Phase::CodeReview, code: facts.code.clone(), tested_at: Some(now()), again, head, carried, began, touched, ..Default::default() };
                });
                note("the Reviewer tested it: passed; it reads the code next");
                if self.tested_elsewhere(session, link) {
                    note("it tested in the browser while something TaskTrail didn't start for this task answered at the app's address: check that it was this task's code");
                }
                let shared: Vec<String> = self.sharers(&link.project, &link.card).iter().map(|s| s.code().to_string()).collect();
                let base = meta.workspace.as_ref().map(crate::checks::base_of).unwrap_or_else(|| "HEAD".into());
                Ok(crate::review::code_review_text(meta, &base, &shared, &facts.review.clone().unwrap_or_default(), &open, &path, &exe))
            }
            TestResult::Failed => {
                self.set_review(&link.project, &link.card, |r| {
                    r.phase = Phase::Failed;
                    r.code = None;
                    r.head = head;
                    r.carried = carried;
                });
                note("the Reviewer tested it: failed; the code isn't read this round");
                Ok(format!(
                    "Recorded. Don't review the code this round. Write {path}, replacing the whole file: a first line `Verdict: changes needed`, what failed and \
                     how to see it, and at its end this block, filled in:\n\n{}\n\nThen run `{exe} agent send-back --to wip --findings {path}` and end your turn.",
                    review::form(&open)
                ))
            }
            TestResult::Blocked => {
                let why = why.trim();
                if why.is_empty() {
                    bail!("Say what keeps you from testing: `tasktrail agent tested --result blocked --why \"…\"`.");
                }
                self.set_review(&link.project, &link.card, |r| {
                    r.phase = Phase::Blocked;
                    r.code = None;
                    r.blocker = Some(why.to_string());
                });
                note(&format!("the Reviewer can't test it: {why}"));
                self.set_waits(&link.project, &link.card, Some(format!("the Reviewer can't test it: {why}")));
                self.set_pending(session, Some(AgentAction::Stay { reason: why.to_string() }));
                Ok("Recorded: the card stays in Review and waits for the user. End your turn now and tell them what you need.".into())
            }
        }
    }

    /// It used the browser, and the app's address isn't served by TaskTrail's dev server.
    fn tested_elsewhere(&mut self, session: &SessionId, link: &AgentLink) -> bool {
        let browser = self.auto_notes.get(session).is_some_and(|n| n.used().iter().any(|t| tasktrail_core::browser::is_browser_tool(t)));
        browser && self.task_urls(&link.project, &link.card).is_ok_and(|u| u.foreign)
    }

    /// The Reviewer asks to approve. `Err`: what is missing. `Ok`: whether the checks run
    /// once more before the card moves.
    pub(crate) fn accept_approval(&mut self, link: &AgentLink, facts: Option<&GateFacts>) -> Result<bool> {
        let none = GateFacts::default();
        let facts = facts.unwrap_or(&none);
        let gate = match self.approval(link, facts) {
            Ok(gate) => gate,
            Err(basic) => bail!(basic),
        };
        if gate.is_empty() {
            return Ok(!facts.checks);
        }
        if !self.gate_enforced(&link.project, &link.card) {
            return Ok(false);
        }
        self.test_again(&link.project, &link.card, facts);
        let commit = self.commit_runs.get(&format!("{}/{}", link.project, link.card)).and_then(|id| self.sessions.get(id)).is_some_and(|s| s.pty.is_some());
        let commit = if commit && !facts.uncommitted.is_empty() { "\nCommit & log is committing the Worker's changes right now: wait for it (`git status`), then run approve again." } else { "" };
        let open: Vec<String> = self.ledger(&link.project, &link.card).for_reviewer().map(|t| t.finding.id.clone()).collect();
        let form = if gate.iter().any(|g| g.contains(review::FENCE) || g.contains("\"earlier\"")) { format!("\n\nThe block:\n\n{}", review::form(&open)) } else { String::new() };
        bail!("Not approved yet:\n- {}{commit}\nPut that right, then run `tasktrail agent approve` again, or send the card back.{form}", gate.join("\n- "));
    }

    /// `Err`: the review file isn't an approval of this round. `Ok`: what the gate misses.
    fn approval(&self, link: &AgentLink, facts: &GateFacts) -> std::result::Result<Vec<String>, String> {
        let file = self.store.card_dir(&link.project, &link.card).join("review.md");
        let text = std::fs::read_to_string(&file).ok();
        let written = std::fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs());
        let card = self.gate_card(&link.project, &link.card);
        if let Some(why) = crate::review::approve_problem(text.as_deref(), written, card.and_then(|c| c.review_since), &crate::review::slashes(&file)) {
            return Err(why);
        }
        Ok(missing(card.and_then(|c| c.review.as_ref()), facts, &text.unwrap_or_default(), &self.ledger(&link.project, &link.card)))
    }

    /// The code isn't the tested one any more: the round is back at testing.
    fn test_again(&mut self, project: &str, card: &str, facts: &GateFacts) {
        let stale = self.gate_card(project, card).and_then(|c| c.review.as_ref()).is_some_and(|r| r.phase == Phase::CodeReview && r.code != facts.code);
        if stale {
            self.set_review(project, card, |r| {
                r.phase = Phase::Testing;
                r.code = None;
            });
        }
    }

    /// The agent's turn ended and its card is to move on past Review: the code is compared
    /// once more first. Its request stays on the card meanwhile, for a restart.
    pub(crate) fn pass_gate(&mut self, link: &AgentLink, checked: bool) {
        let request = if link.role == AgentRole::Reviewer { AgentAction::Approve } else { AgentAction::Done };
        let verdict = Some(Verdict { role: link.role, request, replan: false });
        self.edit_card(&link.project, &link.card, |c| std::mem::replace(&mut c.verdict, verdict.clone()) != verdict);
        let since = Instant::now();
        self.passing.insert((link.project.clone(), link.card.clone()), Passing { link: link.clone(), since, checked });
        if !self.read_gate(&link.project, &link.card, GateFor::Move(since)) {
            self.on_gate_move(&link.project, &link.card, since, None);
            return;
        }
        // Git that never answers doesn't hold the card without a word.
        let events = self.events.clone();
        let (project, card) = (link.project.clone(), link.card.clone());
        tokio::spawn(async move {
            tokio::time::sleep(GIT_LIMIT).await;
            let _ = events.send(Event::Gate { project, card, why: GateFor::Move(since), facts: None }).await;
        });
    }

    fn on_gate_move(&mut self, project: &str, card: &str, since: Instant, facts: Option<GateFacts>) {
        let key = (project.to_string(), card.to_string());
        if !self.passing.get(&key).is_some_and(|p| p.since == since) {
            return;
        }
        let Some(Passing { link, checked, .. }) = self.passing.remove(&key) else { return };
        // The user moved the card or answered the agent meanwhile: that stands.
        let still = self.gate_card(project, card).is_some_and(|c| c.home_board == link.role.board() && c.verdict.as_ref().is_some_and(|v| v.role == link.role));
        if !still {
            return;
        }
        let Some(facts) = facts else {
            self.drop_verdict(project, card);
            self.set_waits(project, card, Some("git didn't say which code is in the worktree, so the card didn't move on: m moves it".into()));
            return;
        };
        if link.role != AgentRole::Reviewer {
            self.pass_after_review(&link, &facts);
            return;
        }
        let gate = match self.approval(&link, &facts) {
            Ok(gate) => gate,
            Err(basic) => vec![basic],
        };
        let enforced = self.gate_enforced(project, card);
        if !gate.is_empty() && enforced {
            self.approval_missed(&link, &facts, &gate.join("; "));
            return;
        }
        if !facts.checks && !checked && enforced {
            timeline(&self.store.clone(), project, card, now(), "checks", "the checks aren't known to pass on the approved code: they run before it moves on");
            if let Err(e) = self.run_checks(None, project, card, true) {
                self.drop_verdict(project, card);
                self.set_waits(project, card, Some(format!("the Reviewer approved it, but the checks didn't run: {e:#}")));
            }
            return;
        }
        let mut warnings = gate;
        if !facts.checks && !checked {
            warnings.push("the checks aren't known to pass on this code".into());
        }
        if !warnings.is_empty() {
            timeline(&self.store.clone(), project, card, now(), "agent", &format!("approved with the review gate on warn, although {}", warnings.join("; ")));
        }
        self.approve_now(&link, &facts, warnings);
    }

    /// Everything holds: the approval is kept with its code, and the card moves on.
    fn approve_now(&mut self, link: &AgentLink, facts: &GateFacts, warnings: Vec<String>) {
        let text = self.review_text(link);
        self.keep_review(link, "approve", &text, Some(facts), warnings);
        self.set_approved(&link.project, &link.card, facts);
        if !self.move_on(link) {
            self.drop_verdict(&link.project, &link.card);
        }
    }

    pub(crate) fn set_approved(&mut self, project: &str, card: &str, facts: &GateFacts) {
        self.set_review(project, card, |r| {
            r.phase = Phase::Approved;
            r.code = facts.code.clone();
            r.again = 0;
            r.changed = false;
        });
    }

    fn drop_verdict(&mut self, project: &str, card: &str) {
        self.edit_card(project, card, |c| c.verdict.take().is_some());
    }

    /// The approval doesn't hold when the card is to move (the code changed since): the
    /// Reviewer is told, twice at most; then the card waits for the user.
    fn approval_missed(&mut self, link: &AgentLink, facts: &GateFacts, why: &str) {
        let (project, card) = (link.project.as_str(), link.card.as_str());
        self.drop_verdict(project, card);
        self.test_again(project, card, facts);
        let mut again = 0;
        self.set_review_again(project, card, &mut again);
        info!(project, card, again, why, "an approval doesn't hold at the move");
        timeline(&self.store.clone(), project, card, now(), "agent", &format!("approved, but the card didn't move on: {why}"));
        if again > AGAIN {
            self.set_waits(project, card, Some(format!("approved, but {why}")));
            if let Some(id) = self.agent_session_of(link) {
                self.toast(crate::watch::Toast::NeedsYou, &id, "The Reviewer's approval doesn't hold: it needs you");
            }
            return;
        }
        let text = format!("TaskTrail didn't move the card on after your approval: {}. Put that right, then approve the card again or send it back.", why.replace('\n', " "));
        self.arrive(project, card, REVIEW, Some(text), true);
    }

    fn set_review_again(&mut self, project: &str, card: &str, again: &mut u32) {
        self.set_review(project, card, |r| {
            r.again += 1;
            *again = r.again;
        });
    }

    /// One of the user's agents after Review is done: the code must still be the approved
    /// one, else the Reviewer looks at it again (a round, so it can't go on for ever).
    fn pass_after_review(&mut self, link: &AgentLink, facts: &GateFacts) {
        let (project, card) = (link.project.clone(), link.card.clone());
        let holds = self.gate_card(&project, &card).and_then(|c| c.review.as_ref()).is_some_and(|r| r.phase == Phase::Approved && r.code.is_some() && r.code == facts.code);
        if holds || !self.gate_enforced(&project, &card) {
            if !holds {
                timeline(&self.store.clone(), &project, &card, now(), "agent", "the code isn't the reviewed one; the review gate is on warn, so it moves on");
            }
            if !self.move_on(link) {
                self.drop_verdict(&project, &card);
            }
            return;
        }
        let setting = self.projects.get(&project).map_or(3, |p| p.state.meta.settings.review_rounds);
        let full = self.gate_card(&project, &card).is_none_or(|c| c.review_rounds >= crate::sendback::round_cap(setting, c));
        if full {
            self.drop_verdict(&project, &card);
            self.set_waits(&project, &card, Some("its code isn't the reviewed one, and its review rounds are used up: it needs you".into()));
            return;
        }
        timeline(&self.store.clone(), &project, &card, now(), "agent", &format!("the {} is done, but the code isn't the reviewed one: back to Review", link.role.name()));
        self.edit_card(&project, &card, |c| {
            c.review_rounds += 1;
            true
        });
        if let Err(e) = self.move_card(&project, &card, REVIEW, None) {
            self.drop_verdict(&project, &card);
            self.set_waits(&project, &card, Some(format!("it needs another review, but couldn't move there: {e:#}")));
            return;
        }
        self.note_run_move(link, REVIEW);
        self.sync_testing_rule(&project, &card);
        let ran = self.gate_card(&project, &card).is_some_and(|c| c.agent(AgentRole::Reviewer).is_some());
        let text = "The code changed after you approved it. Test it again, record that with `tasktrail agent tested`, review what changed, rewrite your review, then approve the card or send it back.";
        self.arrive(&project, &card, REVIEW, ran.then(|| text.to_string()), true);
    }

    /// The checks ran for an approved card: it moves on, or goes back to the Worker with
    /// what failed. False when they ran for something else.
    pub(crate) fn approval_checked(&mut self, project: &str, card: &str, checks: &Checks) -> bool {
        let Some(c) = self.gate_card(project, card) else { return false };
        if c.home_board != REVIEW || !c.verdict.as_ref().is_some_and(|v| v.request == AgentAction::Approve) {
            return false;
        }
        let run = c.sessions.iter().rev().find(|s| s.role == AgentRole::Reviewer).map_or(0, |s| s.n);
        let (rounds, setting) = (c.review_rounds, self.projects.get(project).map_or(3, |p| p.state.meta.settings.review_rounds));
        let max = crate::sendback::round_cap(setting, c);
        let link = AgentLink { project: project.into(), card: card.into(), role: AgentRole::Reviewer, run, pending: None, replan: false };
        if checks.state != CheckState::Failed {
            self.pass_gate(&link, true);
            return true;
        }
        self.drop_verdict(project, card);
        if rounds >= max {
            self.brake(None, project, card, rounds, "the Reviewer approved it, but the checks fail on that code");
            return true;
        }
        // What it found out holds, whatever the checks say.
        let text = self.review_text(&link);
        self.keep_review(&link, "approve", &text, None, vec!["the project's checks failed on this code, so it went back to the Worker".into()]);
        let log = crate::review::slashes(&self.store.card_dir(project, card).join("checks.log"));
        self.send_back(&link, WIP, Some(format!("- The project's checks fail on the reviewed code. The whole output is in {log}; its end:\n\n```\n{}\n```\n", checks.summary.trim())), CHECKS);
        true
    }

    fn review_text(&self, link: &AgentLink) -> String {
        std::fs::read_to_string(self.store.card_dir(&link.project, &link.card).join("review.md")).unwrap_or_default()
    }

    /// Keeps a round as `reviews/<n>.json` in the card's folder. A review without a block
    /// that reads is kept as one finding, so its form never holds a send-back up. What it
    /// found and showed goes into the card's ledger, which gives new findings their ids.
    pub(crate) fn keep_review(&mut self, link: &AgentLink, verdict: &str, text: &str, facts: Option<&GateFacts>, warnings: Vec<String>) {
        let Some(c) = self.gate_card(&link.project, &link.card) else { return };
        let state = c.review.clone().unwrap_or_default();
        let round = c.review_rounds + 1;
        let dir = self.store.card_dir(&link.project, &link.card);
        let seen = self.agent_session_of(link).and_then(|id| self.auto_notes.get(&id)).map(|n| n.used()).unwrap_or_default();
        let mut ledger = self.ledger(&link.project, &link.card);
        // A card comes to Review only once the checks passed.
        ledger.close(CHECKS, round);
        let (mut criteria, mut earlier) = (Vec::new(), Vec::new());
        match review::parse(text) {
            Ok(Some(mut b)) => {
                for c in &mut b.criteria {
                    c.source = Some(review::source_of(&c.command, facts.and_then(|f| f.command.as_deref()), &seen));
                }
                // Results from earlier rounds that still hold, unless it has new ones.
                let kept: Vec<Criterion> = facts
                    .map_or(&state.carried, |f| &f.carried)
                    .iter()
                    .filter(|t| !b.criteria.iter().any(|c| findings::same_text(&c.text, t)))
                    .filter_map(|t| ledger.proof(t))
                    .map(|p| Criterion { source: p.source, carried_from: Some(p.round), ..p.criterion.clone() })
                    .collect();
                ledger.apply(&b, round, state.head.as_deref());
                if verdict != "approve" {
                    ledger.leave_open(&b, text, round);
                }
                (criteria, earlier) = (b.criteria, b.earlier);
                criteria.extend(kept);
            }
            _ if text.trim().is_empty() || verdict == "approve" => {}
            _ => ledger.add_text(REVIEWER, text, round),
        }
        let findings = ledger.for_reviewer().map(|t| t.finding.clone()).collect();
        self.save_ledger(&link.project, &link.card, &ledger);
        let record = Record {
            round,
            at: now(),
            verdict: verdict.into(),
            testing: state.phase,
            tested_at: state.tested_at,
            code: facts.and_then(|f| f.code.clone()).or(state.code),
            head: facts.and_then(|f| f.head.clone()),
            criteria,
            earlier,
            findings,
            warnings,
        };
        let folder = dir.join("reviews");
        let saved = std::fs::create_dir_all(&folder).map_err(anyhow::Error::from).and_then(|()| {
            let n = (1..).find(|n| !folder.join(format!("{n}.json")).exists()).unwrap_or(1);
            tasktrail_core::store::write_atomic(&folder.join(format!("{n}.json")), &serde_json::to_vec_pretty(&record)?)
        });
        if let Err(e) = saved {
            warn!(card = link.card, "the review wasn't kept: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "Verdict: approve\n\n```tasktrail-review\n{\"criteria\":[{\"text\":\"A\",\"result\":\"passed\"}],\"verdict\":\"approve\"}\n```\n";

    #[test]
    fn only_the_tested_code_with_nothing_open_is_approved() {
        let facts = GateFacts { code: Some("a".into()), checks: true, ..Default::default() };
        let state = |phase| ReviewState { phase, code: Some("a".into()), ..Default::default() };
        let why = |s: Option<&ReviewState>, f: &GateFacts, r: &str| missing(s, f, r, &Ledger::default()).join("\n");
        assert_eq!(why(Some(&state(Phase::CodeReview)), &facts, GOOD), "");
        for s in [None, Some(&state(Phase::Testing)), Some(&state(Phase::Failed)), Some(&state(Phase::Blocked))] {
            assert!(why(s, &facts, GOOD).contains("testing isn't recorded"), "{s:?}");
        }
        let other = GateFacts { code: Some("b".into()), ..facts.clone() };
        assert!(why(Some(&state(Phase::CodeReview)), &other, GOOD).contains("changed after you tested"));
        let off = GateFacts { off_branch: Some("main".into()), ..facts.clone() };
        assert!(why(Some(&state(Phase::CodeReview)), &off, GOOD).contains("on the branch main"));
        let turn = |own| why(Some(&ReviewState { began: Some("z".into()), ..state(Phase::CodeReview) }), &GateFacts { own, ..facts.clone() }, GOOD);
        assert!(turn(true).contains("when your turn began") && turn(false).is_empty(), "a shared worktree changes for others");
        let unknown = GateFacts { code: None, ..facts.clone() };
        assert!(why(Some(&state(Phase::CodeReview)), &unknown, GOOD).contains("git can't read"));
        let dirty = GateFacts { uncommitted: vec!["a.txt".into()], ..facts.clone() };
        assert!(why(Some(&state(Phase::CodeReview)), &dirty, GOOD).contains("1 file(s) aren't committed (a.txt)"));
        assert!(why(Some(&state(Phase::CodeReview)), &facts, "Verdict: approve").contains("no ```tasktrail-review```"));
    }
}

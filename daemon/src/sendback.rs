//! The Reviewer's send-back, without the user (PLAN-29, 29.9): a send-back starts the
//! Worker with the findings, which always reach it; three brakes stop a loop (the round
//! cap, the same findings twice, a Worker turn that changed nothing), and at a stop `c`
//! on the Worker starts one more round by hand.

use std::path::Path;

use anyhow::{bail, Context, Result};
use tasktrail_core::findings::{self, Ledger, CHECKS, REVIEWER};
use tasktrail_core::model::{now, AgentRole, CardMeta, REVIEW};
use tasktrail_core::proc::git;
use tasktrail_core::rules::{Arrival, Moves};
use tasktrail_proto::SessionId;
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::Daemon;

/// The most rounds this card may have: the setting, plus the ones allowed by hand.
pub(crate) fn round_cap(setting: u32, card: &CardMeta) -> u32 {
    setting + card.extra_rounds
}

/// A send-back starts the board's agent unless the user's moves say "wait".
pub(crate) fn starts_on_send_back(moves: &Moves) -> bool {
    moves.on_send_back == Arrival::Start
}

/// The Worker's turn after a send-back changed nothing: the same HEAD, and nothing
/// uncommitted. Unknown (no git answer) is not "nothing".
pub(crate) fn nothing_changed(head_at_send_back: &str, now: Option<(&str, bool)>) -> bool {
    now.is_some_and(|(head, clean)| clean && head == head_at_send_back)
}

/// The worktree's HEAD, and whether it has no uncommitted changes.
pub(crate) fn worktree_state(dir: &Path) -> Option<(String, bool)> {
    let head = git(dir, &["rev-parse", "HEAD"]).ok()?.trim().to_string();
    let status = git(dir, &["status", "--porcelain"]).ok()?;
    Some((head, status.trim().is_empty()))
}

/// One line on why the card went back, for the timeline: the findings' first line that
/// says something (not the verdict or a heading), at most 80 characters.
pub(crate) fn why_line(findings: &str) -> String {
    let line = findings
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.trim_start_matches(['-', '*', ' ']).trim())
        .find(|l| !l.is_empty() && !l.to_lowercase().starts_with("verdict"))
        .unwrap_or("");
    let mut out: String = line.chars().take(80).collect();
    if line.chars().count() > 80 {
        out.push('…');
    }
    out
}

/// Why the card went back, for the timeline: the first thing `by` found that is open.
pub(crate) fn why_sent(ledger: &Ledger, by: &str) -> String {
    let mut open: Vec<_> = ledger.open().filter(|t| t.by == by).collect();
    open.sort_by_key(|t| !t.finding.blocking());
    let Some(first) = open.first() else { return String::new() };
    let why = why_line(&first.finding.problem);
    let more = if open.len() > 1 { format!(" (+{} more)", open.len() - 1) } else { String::new() };
    if first.text { format!("{why}{more}") } else { format!("{}: {why}{more}", first.finding.id) }
}

impl Daemon {
    /// The card's findings so far. A file that doesn't read is put aside, never written over.
    pub(crate) fn ledger(&self, project: &str, card: &str) -> Ledger {
        let dir = self.store.card_dir(project, card);
        let sent_back = self.projects.get(project).and_then(|p| p.state.cards.get(card)).is_some_and(|c| c.review_rounds > 0);
        Ledger::read(&dir, sent_back).unwrap_or_else(|e| {
            warn!(card, "the findings start again: {e:#}");
            let _ = std::fs::rename(dir.join(findings::FILE), dir.join("findings.unread.json"));
            Ledger::default()
        })
    }

    /// Keeps the ledger and `findings.md`; the card shows what is open.
    pub(crate) fn save_ledger(&mut self, project: &str, card: &str, ledger: &Ledger) {
        let code = self.projects.get(project).and_then(|p| p.state.cards.get(card)).map_or(card.to_string(), |c| c.code().to_string());
        if let Err(e) = ledger.write(&self.store.card_dir(project, card), &code) {
            warn!(card, "findings not saved: {e:#}");
        }
        let open = ledger.open_ids();
        self.edit_card(project, card, |c| std::mem::replace(&mut c.open_findings, open.clone()) != open);
    }

    /// Changes the ledger, if there is anything to change.
    pub(crate) fn edit_ledger(&mut self, project: &str, card: &str, f: impl FnOnce(&mut Ledger)) {
        let was = self.ledger(project, card);
        let mut ledger = was.clone();
        f(&mut ledger);
        if ledger != was {
            self.save_ledger(project, card, &ledger);
        }
    }

    /// The user takes a finding as it is: it is in nobody's way any more. A card that
    /// stopped in Review because of its findings goes on with its Reviewer.
    pub(crate) fn accept_finding(&mut self, project: &str, card: &str, id: &str) -> Result<()> {
        let meta = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned().with_context(|| format!("no card {card}"))?;
        let mut ledger = self.ledger(project, card);
        if !ledger.accept(id) {
            let open = ledger.open_ids();
            let open = if open.is_empty() { "none is open".to_string() } else { format!("open: {}", open.join(", ")) };
            bail!("{} has no open finding {id} ({open})", meta.code());
        }
        let id = id.trim().to_uppercase();
        let problem = ledger.get(&id).map(|t| findings::short(&t.finding.problem)).unwrap_or_default();
        self.save_ledger(project, card, &ledger);
        timeline(&self.store.clone(), project, card, now(), "agent", &format!("you accepted {id} as it is: {problem}"));
        if meta.brake && meta.home_board == REVIEW && !ledger.for_reviewer().any(|t| t.finding.blocking()) {
            self.edit_card(project, card, |c| std::mem::take(&mut c.brake));
            self.set_waits(project, card, None);
            let text = format!(
                "The user accepts {id} as it is, so nothing blocking is open any more. Finish this round: a criterion that fails only because of {id} is not applicable, \
                 with that as its evidence. Record your testing with `tasktrail agent tested`, rewrite your review, then approve the card, or send it back if you find something new."
            );
            self.arrive(project, card, REVIEW, Some(text), true);
        }
        Ok(())
    }

    /// Keeps what an agent found: the Reviewer's block by its ids, all else as text.
    pub(crate) fn take_findings(&mut self, link: &crate::agents::AgentLink, by: &str, text: &str) {
        if by == REVIEWER {
            self.keep_review(link, "changes", text, None, Vec::new());
            return;
        }
        let round = self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card)).map_or(1, |c| c.review_rounds + 1);
        self.edit_ledger(&link.project, &link.card, |l| l.add_text(by, text, round));
    }

    /// At Ready to merge: what the checks and the user's agents found is dealt with.
    pub(crate) fn close_others(&mut self, project: &str, card: &str) {
        self.edit_ledger(project, card, |l| {
            let by: Vec<String> = l.open().filter(|t| t.by != REVIEWER).map(|t| t.by.clone()).collect();
            by.iter().for_each(|by| l.close(by, 0));
        });
    }

    /// Stops at a brake: the card stays where it is, waits for the user with `why`, and
    /// `c` on the Worker starts one more round. The timeline says which round.
    pub(crate) fn brake(&mut self, session: Option<&SessionId>, project: &str, card: &str, round: u32, why: &str) {
        let store = self.store.clone();
        if let Some(id) = session {
            let mut toast = why.to_string();
            toast[..1].make_ascii_uppercase();
            self.toast(crate::watch::Toast::NeedsYou, id, &toast);
        }
        timeline(&store, project, card, now(), "agent", &format!("stopped after review round {round}: {why}"));
        self.edit_card(project, card, |c| !std::mem::replace(&mut c.brake, true));
        self.set_waits(project, card, Some(why.to_string()));
        info!(project, card, round, why, "a send-back brake stopped the rounds");
    }

    /// The user started the Worker (`c`) on a card stopped at a brake: one more round is
    /// allowed; a card still in Review goes back with its findings as a new round.
    pub(crate) fn one_more_round(&mut self, project: &str, card: &str, role: AgentRole) {
        if role != AgentRole::Worker {
            return;
        }
        let Some(meta) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned() else { return };
        if !meta.brake {
            return;
        }
        let setting = self.projects.get(project).map(|p| p.state.meta.settings.review_rounds).unwrap_or(3);
        let in_wip = meta.home_board == tasktrail_core::model::WIP;
        let head = meta.workspace.as_ref().and_then(|w| worktree_state(Path::new(&w.worktree))).map(|(h, _)| h);
        let mut round = meta.review_rounds;
        self.edit_card(project, card, |c| {
            c.brake = false;
            c.extra_rounds += 1;
            if !in_wip {
                c.review_rounds += 1;
                c.sent_back_head = head.clone();
                c.reviewed_head = head.clone();
            }
            round = c.review_rounds;
            true
        });
        self.set_waits(project, card, None);
        let max = setting + meta.extra_rounds + 1;
        if !in_wip {
            self.edit_ledger(project, card, |l| [REVIEWER, CHECKS].iter().for_each(|by| l.sent(by)));
            let dir = self.store.card_dir(project, card);
            let exe = tasktrail_core::paths::sibling_exe("tasktrail").display().to_string().replace('\\', "/");
            let text = crate::review::findings_prompt("Reviewer", meta.code(), &dir, round, max, &exe);
            self.keep_step(project, card, AgentRole::Worker, &text);
            self.followups.insert((card.to_string(), AgentRole::Worker), text);
        }
        timeline(&self.store.clone(), project, card, now(), "agent", &format!("you started one more round (round {round} of {max})"));
    }

    /// Rounds start again: at Ready to merge, when the story is edited, at a re-plan.
    pub(crate) fn reset_rounds(&mut self, project: &str, card: &str) {
        self.edit_card(project, card, |c| {
            let changed = c.review_rounds != 0 || c.extra_rounds != 0 || c.brake || c.sent_back_head.is_some() || c.reviewed_head.is_some();
            c.review_rounds = 0;
            c.extra_rounds = 0;
            c.brake = false;
            c.sent_back_head = None;
            c.reviewed_head = None;
            changed
        });
        self.edit_ledger(project, card, Ledger::new_rounds);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cap_counts_the_rounds_allowed_by_hand() {
        let mut c = CardMeta::default();
        assert_eq!(round_cap(3, &c), 3);
        c.extra_rounds = 1;
        assert_eq!(round_cap(3, &c), 4);
    }

    #[test]
    fn a_send_back_starts_the_worker_unless_it_says_wait() {
        // `on_arrival = "wait"` doesn't hold back a send-back (S1).
        let mut m = Moves::default_for(AgentRole::Worker);
        m.on_arrival = Arrival::Wait;
        assert!(starts_on_send_back(&m));
        m.on_send_back = Arrival::Wait;
        assert!(!starts_on_send_back(&m));
        // An old rules file without the key reads as "start".
        let old = tasktrail_core::rules::parse("[worker.moves]\nnext = true\non_arrival = \"wait\"\n").unwrap();
        assert!(starts_on_send_back(&old.worker.moves(AgentRole::Worker)));
        let own = tasktrail_core::rules::parse("[worker.moves]\nnext = true\non_send_back = \"wait\"\n").unwrap();
        assert!(!starts_on_send_back(&own.worker.moves(AgentRole::Worker)));
    }

    #[test]
    fn nothing_changed_needs_the_same_head_and_a_clean_tree() {
        assert!(nothing_changed("abc", Some(("abc", true))));
        assert!(!nothing_changed("abc", Some(("abc", false))), "uncommitted work is a change");
        assert!(!nothing_changed("abc", Some(("def", true))), "a new commit");
        assert!(!nothing_changed("abc", None), "unknown isn't nothing");
    }

    #[test]
    fn the_worktree_state_reads_git() {
        let dir = std::env::temp_dir().join(format!("tt-sendback-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let run = |args: &[&str]| git(&dir, args).unwrap();
        run(&["init", "-q"]);
        run(&["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-q", "--allow-empty", "-m", "one"]);
        let (head, clean) = worktree_state(&dir).unwrap();
        assert!(clean && head.len() == 40);
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let (again, clean) = worktree_state(&dir).unwrap();
        assert!(!clean && again == head);
        assert!(!nothing_changed(&head, Some((&again, clean))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_timeline_names_a_finding_by_its_id() {
        let mut l = Ledger::default();
        l.add_text("Docs", "- No docs", 1);
        assert_eq!((why_sent(&l, "Docs").as_str(), why_sent(&l, REVIEWER).as_str()), ("No docs", ""));
        let b = serde_json::from_str(r#"{"findings":[{"severity":"minor","problem":"a name"},{"severity":"blocking","problem":"It crashes"}]}"#).unwrap();
        l.apply(&b, 1, None);
        assert_eq!(why_sent(&l, REVIEWER), "F3: It crashes (+1 more)");
    }

    #[test]
    fn the_why_line_skips_the_verdict() {
        assert_eq!(why_line("Verdict: changes needed\n\n## Problems\n- The export test fails on empty orders\n"), "The export test fails on empty orders");
        assert_eq!(why_line("Verdict: changes needed\n- The export test fails"), "The export test fails");
        assert_eq!(why_line(&"x".repeat(100)).chars().count(), 81);
    }
}

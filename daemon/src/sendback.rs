//! The Reviewer's send-back, without the user (PLAN-29, 29.9): a send-back starts the
//! Worker with the findings, which always reach it; three brakes stop a loop (the round
//! cap, the same findings twice, a Worker turn that changed nothing), and at a stop `c`
//! on the Worker starts one more round by hand.

use std::path::Path;

use tasktrail_core::model::{now, AgentRole, CardMeta};
use tasktrail_core::proc::git;
use tasktrail_core::rules::{Arrival, Moves};
use tasktrail_proto::SessionId;
use tracing::info;

use crate::projects::timeline;
use crate::state::Daemon;

/// Findings compared after trimming spaces and case: the same problems, said again.
pub(crate) fn same_findings(a: &str, b: &str) -> bool {
    let norm = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let (a, b) = (norm(a), norm(b));
    !a.is_empty() && a == b
}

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

impl Daemon {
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
            let dir = self.store.card_dir(project, card);
            let exe = tasktrail_core::paths::sibling_exe("tasktrail").display().to_string().replace('\\', "/");
            self.followups.insert((card.to_string(), AgentRole::Worker), crate::review::findings_prompt("Reviewer", meta.code(), &dir, round, max, &exe));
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_findings_ignore_spaces_and_case() {
        assert!(same_findings("Verdict: changes needed\n- Fix  the TEST\n", "verdict: changes needed - fix the test"));
        assert!(!same_findings("- fix the test", "- fix the other test"));
        assert!(!same_findings("  ", ""), "nothing said is not the same problems");
    }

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
    fn the_why_line_skips_the_verdict() {
        assert_eq!(why_line("Verdict: changes needed\n\n## Problems\n- The export test fails on empty orders\n"), "The export test fails on empty orders");
        assert_eq!(why_line("Verdict: changes needed\n- The export test fails"), "The export test fails");
        assert_eq!(why_line(&"x".repeat(100)).chars().count(), 81);
    }
}

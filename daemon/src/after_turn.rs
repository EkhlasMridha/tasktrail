//! What an agent's turn left behind that its rules don't allow. The rules look at each
//! command; a script can still do more, so git is read when a turn begins and when it
//! ends: the branch the worktree is on, the task's branch on the remote, branches nobody
//! has checked out and, for the Reviewer, the code. What changed goes on the timeline;
//! the review gate (gate.rs) holds an approval back for the branch and the code.

use std::collections::BTreeMap;
use std::path::Path;

use tasktrail_core::model::{now, AgentRole, REVIEW};
use tasktrail_core::proc::git;
use tasktrail_proto::SessionId;

use crate::projects::timeline;
use crate::state::{Daemon, Event};

/// What git says at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Seen {
    /// The branch the worktree is on; empty: none.
    branch: String,
    /// The task's branch as the remotes have it.
    remote: String,
    /// The branches no worktree has checked out.
    loose: BTreeMap<String, String>,
    /// The code, for a Reviewer in a worktree of its own.
    code: Option<String>,
}

/// A turn being compared: how it began and how it ended, as git answers.
#[derive(Debug, Default)]
pub(crate) struct Turn {
    began: Option<Seen>,
    ended: Option<Seen>,
}

/// The branch a worktree is on; empty: none (a commit, or a rebase that isn't done).
pub(crate) fn branch_of(tree: &Path) -> Option<String> {
    git(tree, &["branch", "--show-current"]).ok().map(|b| b.trim().to_string())
}

impl Seen {
    fn read(tree: &Path, task: &str, code: bool) -> Option<Seen> {
        let branch = branch_of(tree)?;
        let used = git(tree, &["worktree", "list", "--porcelain"]).ok()?;
        let used: Vec<&str> = used.lines().filter_map(|l| l.strip_prefix("branch refs/heads/")).map(str::trim).collect();
        let refs = git(tree, &["for-each-ref", "--format=%(objectname) %(refname)", "refs/heads", "refs/remotes"]).ok()?;
        let (mut loose, mut remote) = (BTreeMap::new(), String::new());
        for (at, name) in refs.lines().filter_map(|l| l.trim().split_once(' ')) {
            if let Some(b) = name.strip_prefix("refs/heads/") {
                if !used.contains(&b) {
                    loose.insert(b.to_string(), at.to_string());
                }
            } else if name.strip_prefix("refs/remotes/").and_then(|n| n.split_once('/')).is_some_and(|(_, b)| b == task) {
                remote.push_str(at);
            }
        }
        let code = code.then(|| crate::checks::fingerprint(tree, "HEAD", &[])).flatten();
        Some(Seen { branch, remote, loose, code })
    }
}

/// What changed in a turn that shouldn't have, for the timeline. `others`: branches that
/// TaskTrail moves for other work.
fn changes(began: &Seen, ended: &Seen, task: &str, others: &[String]) -> Vec<String> {
    let mut out = vec![];
    if ended.branch != began.branch && ended.branch != task {
        let on = if ended.branch.is_empty() { "no branch".to_string() } else { format!("the branch {}", ended.branch) };
        out.push(format!("the worktree is on {on} now, not on {task}"));
    }
    if ended.remote != began.remote {
        out.push(format!("{task} changed on the remote: if you didn't push it, look at what did"));
    }
    let moved: Vec<&str> = began
        .loose
        .keys()
        .chain(ended.loose.keys().filter(|b| !began.loose.contains_key(*b)))
        .filter(|b| began.loose.get(*b) != ended.loose.get(*b) && *b != task && !others.contains(b))
        .map(String::as_str)
        .collect();
    if !moved.is_empty() {
        let more = if moved.len() > 5 { format!(" and {} more", moved.len() - 5) } else { String::new() };
        out.push(format!("branches that no worktree has checked out were made, moved or deleted: {}{more}", moved[..moved.len().min(5)].join(", ")));
    }
    if began.code.is_some() && ended.code.is_some() && began.code != ended.code {
        out.push("the code changed, and the Reviewer doesn't change code".into());
    }
    out
}

impl Daemon {
    pub(crate) fn turn_began(&mut self, session: &SessionId) {
        let n = self.turn_numbers.entry(session.clone()).or_default();
        *n += 1;
        let n = *n;
        self.look_at_turn(session, n, false);
    }

    pub(crate) fn turn_ended(&mut self, session: &SessionId) {
        if let Some(n) = self.turn_numbers.get(session).copied() {
            self.look_at_turn(session, n, true);
        }
    }

    pub(crate) fn turns_gone(&mut self, session: &SessionId) {
        self.turn_numbers.remove(session);
        self.turns.retain(|(s, _), _| s != session);
    }

    fn look_at_turn(&self, session: &SessionId, turn: u64, ended: bool) {
        let Some(link) = self.agent_links.get(session) else { return };
        let Some(ws) = self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card)).and_then(|c| c.workspace.clone()) else { return };
        let code = self.job_in(link) == AgentRole::Reviewer && !ws.in_primary && self.sharers(&link.project, &link.card).is_empty();
        let (events, session) = (self.events.clone(), session.clone());
        self.git_lane.run(move || {
            if let Some(seen) = Seen::read(Path::new(&ws.worktree), &ws.branch, code) {
                let _ = events.blocking_send(Event::TurnSeen { session, turn, ended, seen: Box::new(seen) });
            }
        });
    }

    pub(crate) fn on_turn_seen(&mut self, session: &SessionId, turn: u64, ended: bool, seen: Seen) {
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        if !ended {
            self.review_turn(session, &seen, false);
        }
        let key = (session.clone(), turn);
        let both = self.turns.entry(key.clone()).or_default();
        if ended { both.ended = Some(seen) } else { both.began = Some(seen) }
        let (Some(began), Some(end)) = (both.began.clone(), both.ended.clone()) else { return };
        self.turns.remove(&key);
        self.review_turn(session, &end, true);
        let Some(p) = self.projects.get(&link.project) else { return };
        let Some(task) = p.state.cards.get(&link.card).and_then(|c| c.workspace.as_ref()).map(|w| w.branch.clone()) else { return };
        let others: Vec<String> = p.state.cards.values().flat_map(|c| c.placements.iter().map(|p| p.branch.clone()).chain(c.workspace.iter().map(|w| w.branch.clone()))).collect();
        let found = changes(&began, &end, &task, &others);
        if !found.is_empty() {
            timeline(&self.store, &link.project, &link.card, now(), "rule", &format!("during the {}'s turn: {}", link.role.name(), found.join("; ")));
        }
    }

    /// The code a Reviewer's turn began with, on the card. What it changed itself stays
    /// counted until it is undone or the card gets a new round; a change between turns is
    /// the user's.
    fn review_turn(&mut self, session: &SessionId, seen: &Seen, ended: bool) {
        let Some(link) = self.agent_links.get(session).filter(|l| self.job_in(l) == AgentRole::Reviewer).cloned() else { return };
        let Some(code) = seen.code.clone() else { return };
        self.edit_card(&link.project, &link.card, |c| {
            let Some(r) = c.review.as_mut().filter(|_| c.home_board == REVIEW) else { return false };
            let was = (r.began.clone(), r.touched);
            if ended {
                r.touched = r.began.as_ref().is_some_and(|b| *b != code);
            } else if !r.touched {
                r.began = Some(code);
            }
            was != (r.began.clone(), r.touched)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_turn_changed_is_said() {
        let began = Seen { branch: "t".into(), remote: "1".into(), loose: [("main".to_string(), "a".to_string()), ("old".into(), "b".into())].into(), code: Some("x".into()) };
        let say = |end: Seen| changes(&began, &end, "t", &["old".into()]).join("; ");
        assert_eq!(say(began.clone()), "");
        assert!(say(Seen { branch: "main".into(), ..began.clone() }).contains("on the branch main now, not on t"));
        assert!(say(Seen { branch: String::new(), ..began.clone() }).contains("no branch"));
        assert!(say(Seen { remote: "2".into(), ..began.clone() }).contains("changed on the remote"));
        let moved = say(Seen { loose: [("main".to_string(), "c".to_string()), ("new".into(), "d".into())].into(), ..began.clone() });
        assert!(moved.ends_with("deleted: main, new"), "another card's branch isn't named: {moved}");
        assert!(say(Seen { code: Some("y".into()), ..began.clone() }).contains("doesn't change code"));
        assert_eq!(say(Seen { code: None, ..began.clone() }), "", "git couldn't say");
    }
}

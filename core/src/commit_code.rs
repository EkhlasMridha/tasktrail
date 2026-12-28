//! The code a card commits with, and whose a commit is (PLAN.md, 49). A part of a tracker
//! task has no task of its own there: it commits, comments and logs on its parent's. Parts
//! on one branch then share a tag, and who was committing at the time tells them apart.

use crate::model::{CardId, CardMeta};

/// The card whose tracker task `card`'s work goes to: itself, else the nearest card above
/// it that has one. `None`: no card does.
pub fn tracked<'a>(card: &'a CardMeta, get: impl Fn(&str) -> Option<&'a CardMeta>) -> Option<&'a CardMeta> {
    let mut seen: Vec<&str> = Vec::new();
    let mut at = card;
    while at.tracker.is_none() {
        // Links can't go round, but a file edited by hand may.
        if seen.contains(&at.id.as_str()) {
            return None;
        }
        seen.push(&at.id);
        at = get(at.parent.as_deref()?)?;
    }
    Some(at)
}

/// The code to tag `card`'s new commits with, and to log its work on.
pub fn commit_code<'a>(card: &'a CardMeta, get: impl Fn(&str) -> Option<&'a CardMeta>) -> &'a str {
    tracked(card, get).unwrap_or(card).code()
}

/// A time in which a card's agents or its Commit & log could commit.
#[derive(Debug, Clone)]
struct Run {
    card: CardId,
    commit_log: bool,
    from: u64,
    to: Option<u64>,
}

/// A code several cards commit with.
#[derive(Debug, Clone)]
struct Group {
    code: String,
    runs: Vec<Run>,
    /// A commit made in nobody's run is this card's: it is the task itself, or the only
    /// one of the group on its branch.
    rest: bool,
}

impl Group {
    /// The card that made a commit at `at`. Commit & log goes before an agent, whose
    /// session may stay open while another card commits; then the latest start.
    fn maker(&self, at: u64) -> Option<&str> {
        self.runs.iter().filter(|r| r.from <= at && r.to.is_none_or(|to| at <= to)).max_by_key(|r| (r.commit_log, r.from)).map(|r| r.card.as_str())
    }
}

#[derive(Debug, Clone)]
struct Owner {
    card: CardId,
    tags: Vec<String>,
    group: Option<Group>,
}

/// Tells which commits on a branch are a card's own (or several cards').
#[derive(Debug, Clone, Default)]
pub struct Owners(Vec<Owner>);

impl Owners {
    /// Commits tagged with one of `tags`.
    pub fn tags(tags: &[&str]) -> Self {
        Owners(vec![Owner { card: String::new(), tags: tags.iter().map(|t| t.to_string()).collect(), group: None }])
    }

    /// The card's own, by its tags and, for a card in a group, by who was committing.
    pub fn of<'a>(card: &'a CardMeta, cards: impl Iterator<Item = &'a CardMeta> + Clone) -> Self {
        let get = |id: &str| cards.clone().find(|c| c.id == id);
        let group = tracked(card, get).and_then(|top| {
            let ws = card.workspace.as_ref()?;
            let same: Vec<&CardMeta> = cards
                .clone()
                .filter(|c| c.workspace.as_ref().is_some_and(|w| w.branch == ws.branch))
                .filter(|c| tracked(c, get).is_some_and(|t| t.id == top.id))
                .collect();
            let alone = same.iter().all(|c| c.id == card.id);
            let runs = same.iter().flat_map(|c| {
                let logs = c.commit_log.iter().map(|r| (true, r.started_at, r.ended_at));
                let agents = c.sessions.iter().map(|s| (false, s.started_at, s.ended_at));
                logs.chain(agents).map(|(commit_log, from, to)| Run { card: c.id.clone(), commit_log, from, to })
            });
            Some(Group { code: top.code().to_string(), runs: runs.collect(), rest: top.id == card.id || (alone && ws.fork_point.is_some()) })
        });
        Owners(vec![Owner { card: card.id.clone(), tags: card.tags(), group }])
    }

    /// Takes in the commits of other cards too.
    pub fn and(&mut self, other: Owners) {
        self.0.extend(other.0);
    }

    /// Whether a commit made at `at` (its author's time: an amend or a rebase keeps it) is
    /// theirs.
    pub fn own(&self, subject: &str, at: u64) -> bool {
        let upper = subject.to_uppercase();
        let tagged = |t: &str| upper.starts_with(&format!("#{}:", t.to_uppercase()));
        self.0.iter().any(|o| match &o.group {
            Some(g) if tagged(&g.code) => g.maker(at).map_or(g.rest, |c| c == o.card),
            _ => o.tags.iter().any(|t| tagged(t)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentRole, CommitRun, ForkPoint, Tracker, Workspace, WorkspaceOrigin};
    use crate::settings::SetupProvider;

    fn card(id: &str, parent: Option<&str>) -> CardMeta {
        CardMeta { id: id.into(), parent: parent.map(Into::into), ..Default::default() }
    }

    fn task(id: &str, parent: Option<&str>) -> CardMeta {
        let tracker: Tracker = serde_json::from_value(serde_json::json!({"adapter": "vivaos", "code": id, "project": "Financfy", "kind": "task", "fetched_at": 0})).unwrap();
        CardMeta { tracker: Some(tracker), ..card(id, parent) }
    }

    /// The card on a branch, with its Commit & log runs.
    fn on(c: CardMeta, branch: &str, runs: &[(u64, u64)]) -> CardMeta {
        let run = |(from, to): &(u64, u64)| CommitRun { model: String::new(), started_at: *from, ended_at: Some(*to), transcript: None, round: None, usage: None, stats: None };
        CardMeta {
            workspace: Some(Workspace {
                branch: branch.into(),
                worktree: "/w".into(),
                origin: WorkspaceOrigin::Existing,
                fork_point: Some(ForkPoint { branch: "main".into(), commit: "abc".into() }),
                env: None,
                port: None,
                domain: None,
                host: None,
                host_unlisted: false,
                provider: SetupProvider::Builtin,
                installed: false,
                in_primary: false,
                created: false,
                missing: false,
                deps: None,
            }),
            commit_log: runs.iter().map(run).collect(),
            ..c
        }
    }

    #[test]
    fn a_part_commits_with_the_nearest_tracker_task_above_it() {
        let cards = [
            task("TK-0104", None),
            card("TT-1", Some("TK-0104")),
            card("TT-2", Some("TT-1")),
            task("BG-7", Some("TK-0104")),
            card("TT-9", None),
            card("TT-5", Some("TT-6")),
            card("TT-6", Some("TT-5")),
        ];
        let get = |x: &str| cards.iter().find(|c| c.id == x);
        let code = |id: &str| commit_code(get(id).unwrap(), get);
        assert_eq!([code("TT-1"), code("TT-2")], ["TK-0104"; 2]);
        assert_eq!(code("BG-7"), "BG-7", "its own task goes first");
        assert_eq!([code("TT-9"), code("TT-5")], ["TT-9", "TT-5"], "no tracker task above it");
    }

    #[test]
    fn parts_on_one_branch_keep_their_own_commits() {
        let mut cards = vec![task("TK-0104", None), on(card("TT-1", Some("TK-0104")), "f/x", &[(10, 20)]), on(card("TT-2", Some("TK-0104")), "f/x", &[(30, 40)])];
        let own = |cards: &[CardMeta], id: &str, subject: &str, at: u64| Owners::of(cards.iter().find(|c| c.id == id).unwrap(), cards.iter()).own(subject, at);
        assert!(own(&cards, "TT-1", "#TK-0104: feat: a", 15) && !own(&cards, "TT-2", "#TK-0104: feat: a", 15));
        assert!(own(&cards, "TT-2", "#tk-0104: feat: b", 35) && !own(&cards, "TT-1", "#TK-0104: feat: b", 35));
        assert!(own(&cards, "TT-1", "#TT-1: older", 99), "its own id still counts");
        assert!(!own(&cards, "TT-1", "#TK-0104: by hand", 25) && !own(&cards, "TT-1", "#ST-9: other", 15));

        // An open agent session doesn't take what another card's Commit & log made.
        let session = serde_json::json!({"n": 1, "role": AgentRole::Reviewer, "session_id": "", "started_at": 12});
        cards[1].sessions = vec![serde_json::from_value(session).unwrap()];
        assert!(own(&cards, "TT-2", "#TK-0104: feat: b", 35) && own(&cards, "TT-1", "#TK-0104: fix", 25));
        cards[1].sessions.clear();

        // The task itself, on the same branch, has what no part made.
        cards[0] = on(cards[0].clone(), "f/x", &[]);
        assert!(own(&cards, "TK-0104", "#TK-0104: by hand", 25) && !own(&cards, "TK-0104", "#TK-0104: feat: a", 15));
        // Alone on its branch, all commits with the task's code are the part's.
        cards[2] = on(cards[2].clone(), "f/y", &[]);
        assert!(own(&cards, "TT-2", "#TK-0104: by hand", 25));

        let mut both = Owners::tags(&["TT-7"]);
        both.and(Owners::of(&cards[1], cards.iter()));
        assert!(both.own("#TT-7: x", 0) && both.own("#TK-0104: feat: a", 15) && !both.own("x", 15));
    }
}

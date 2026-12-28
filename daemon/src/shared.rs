//! Shared worktrees (PLAN.md, 23.6; PLAN-36): several cards work in one folder.
//!
//! Cards work in one folder when one shares another card's worktree (and branch), or when
//! they work in the main checkout. By default only one agent works there at a time, across
//! all boards; the project setting `worktree_agents` lets more (or all) run together. One
//! that has to wait joins the same queue as the Worker limit, in the same order; the next
//! starts when there is room (an agent there done, or closed after a minute idle) and, when
//! they run one by one in a shared worktree, after another card's agent, there are no
//! uncommitted changes.
//!
//! The cards of a group (one parent) in one worktree go further, while they run one by one:
//! their Planners take turns too, and each agent goes on in the conversation it had on the
//! group's card before (PLAN.md, 51).

use std::path::Path;

use tasktrail_core::model::{AgentRole, AgentStatus, CardMeta, CardStage, Provider, SessionRecord};

use crate::state::Daemon;

/// Every wait this module puts on a card ends with this, so it can take it off again.
pub(crate) const MARK: &str = "(shared worktree)";

/// Whether a card's wait text is one this module set.
pub(crate) fn is_worktree_wait(text: &str) -> bool {
    text.ends_with(MARK)
}

/// The other cards using `card`'s worktree that aren't done yet (not merged).
pub(crate) fn sharers_of(cards: &[&CardMeta], card: &CardMeta) -> Vec<CardMeta> {
    let Some(ws) = card.workspace.as_ref().filter(|w| !w.missing && !w.in_primary) else { return Vec::new() };
    cards
        .iter()
        .filter(|c| c.id != card.id && c.stage != CardStage::Merged)
        .filter(|c| c.workspace.as_ref().is_some_and(|w| !w.missing && w.same_worktree(ws)))
        .map(|c| (*c).clone())
        .collect()
}

/// The other cards whose agents work in `card`'s folder, not done yet (PLAN-36): the cards
/// sharing its worktree, or, for a card in the main checkout, the other cards working
/// there (whatever branch each was on). Only these take turns; [`sharers_of`] (one branch)
/// is what merges, cleanup and prompts go by.
pub(crate) fn mates_of(cards: &[&CardMeta], card: &CardMeta) -> Vec<CardMeta> {
    let Some(ws) = card.workspace.as_ref().filter(|w| !w.missing) else { return Vec::new() };
    if !ws.in_primary {
        return sharers_of(cards, card);
    }
    cards
        .iter()
        .filter(|c| c.id != card.id && c.stage != CardStage::Merged)
        .filter(|c| c.workspace.as_ref().is_some_and(|w| !w.missing && w.in_primary && w.same_worktree(ws)))
        .map(|c| (*c).clone())
        .collect()
}

/// The other cards of `card`'s group in its worktree: the same parent, folder and branch.
/// Merged ones count: their agents' conversations are still there.
pub(crate) fn group_of(cards: &[&CardMeta], card: &CardMeta) -> Vec<CardMeta> {
    let (Some(parent), Some(ws)) = (card.parent.as_ref(), card.workspace.as_ref().filter(|w| !w.missing)) else { return Vec::new() };
    cards
        .iter()
        .filter(|c| c.id != card.id && c.parent.as_ref() == Some(parent))
        .filter(|c| c.workspace.as_ref().is_some_and(|w| !w.missing && w.branch == ws.branch && w.same_worktree(ws)))
        .map(|c| (*c).clone())
        .collect()
}

/// The conversations `role` had on the group's cards with this CLI and model, latest first,
/// each with its card's code. The Planner's only while no other agent went on in it.
pub(crate) fn conversations_of<'a>(group: &'a [CardMeta], role: AgentRole, provider: Provider, model: &str) -> Vec<(&'a str, &'a SessionRecord)> {
    let others = |id: &str| role == AgentRole::Planner && group.iter().flat_map(|c| &c.sessions).any(|s| s.session_id == id && s.role != role);
    let mut found: Vec<(&str, &SessionRecord)> = group
        .iter()
        .flat_map(|c| c.sessions.iter().map(move |s| (c.code(), s)))
        .filter(|(_, s)| s.role == role && s.provider == provider && s.model == model && s.guest.is_none() && !s.session_id.is_empty())
        .filter(|(_, s)| !others(&s.session_id))
        .collect();
    found.sort_by_key(|(_, s)| std::cmp::Reverse(s.started_at));
    found
}

/// Whether two agents keep each other waiting in one folder: Planners only read there, so
/// they wait for each other alone.
pub(crate) fn take_turns(a: AgentRole, b: AgentRole) -> bool {
    a.works_in_tree() == b.works_in_tree()
}

/// Which of the agents working in a folder keeps a new one out, when `limit` may work there
/// at once: none while there is room; else one that may be closed for it (`closable`)
/// first, so the queue can make room.
pub(crate) fn pick_block(busy: Vec<Block>, limit: usize, closable: impl Fn(&Block) -> bool) -> Option<Block> {
    if busy.len() < limit {
        return None;
    }
    let at = busy.iter().position(closable).unwrap_or(0);
    busy.into_iter().nth(at)
}

/// The key of a worktree in [`Daemon::worktree_last`].
fn worktree_key(project: &str, worktree: &str) -> String {
    format!("{project}/{}", worktree.replace('\\', "/").trim_end_matches('/').to_lowercase())
}

/// The work in the worktree that isn't committed (new files count, tools' caches don't).
pub(crate) fn uncommitted(worktree: &str) -> Vec<String> {
    let dir = Path::new(worktree);
    if !dir.exists() {
        return vec![];
    }
    tasktrail_core::leftovers::uncommitted_work(dir).unwrap_or_default()
}

/// The files in a few words: the first one's name, and how many more.
fn some_files(files: &[String]) -> String {
    let name = |path: &String| path.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_string();
    match files {
        [] => String::new(),
        [one] => format!(": {}", name(one)),
        [first, more @ ..] => format!(": {} and {} more", name(first), more.len()),
    }
}

/// Of the cards sharing a worktree, the one whose agent (Worker or Reviewer) started there
/// last. One still waiting in the queue hasn't started.
pub(crate) fn last_agent_card(cards: &[CardMeta]) -> Option<&str> {
    cards
        .iter()
        .flat_map(|c| c.agents.iter().filter(|a| a.role.works_in_tree() && !c.only_reads(a.role) && a.status != AgentStatus::Queued).map(move |a| (a.started_at, c.id.as_str())))
        .max_by_key(|(at, _)| *at)
        .map(|(_, id)| id)
}

/// What keeps an agent of `card` from starting in its shared worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Block {
    /// Another card's agent (or its Commit & log) works there now.
    Busy { card: String, code: String, role: &'static str, session: Option<String> },
    /// Another card's agent left uncommitted changes.
    Dirty { code: String, files: Vec<String> },
    /// Another card waits for the worktree, ahead in the queue: it goes first.
    Ahead { code: String },
}

impl Block {
    pub(crate) fn text(&self) -> String {
        match self {
            Block::Busy { code, role, .. } => format!("waits for {code}'s {role} {MARK}"),
            Block::Dirty { code, files } => format!("waits on {code}'s uncommitted changes{} {MARK}", some_files(files)),
            Block::Ahead { code } => format!("waits for {code}, ahead in the queue {MARK}"),
        }
    }
}

/// How a turn in line starts a worktree wait.
const IN_LINE: &str = " in line for its worktree · ";

/// A worktree wait with its turn in line in front (`None`: no turn shown), replacing an
/// earlier one.
pub(crate) fn with_turn(text: &str, turn: Option<usize>) -> String {
    let rest = text.split_once(IN_LINE).map_or(text, |(_, rest)| rest);
    match turn {
        Some(n) => format!("{}{IN_LINE}{rest}", tasktrail_core::model::ordinal(n as u32)),
        None => rest.to_string(),
    }
}

impl Daemon {
    /// The project's cards that share `card`'s worktree, not done yet.
    pub(crate) fn sharers(&self, project: &str, card: &str) -> Vec<CardMeta> {
        let Some(p) = self.projects.get(project) else { return Vec::new() };
        let Some(me) = p.state.cards.get(card) else { return Vec::new() };
        let all: Vec<&CardMeta> = p.state.cards.values().collect();
        sharers_of(&all, me)
    }

    /// The project's cards whose agents work in `card`'s folder (PLAN-36), not done yet.
    pub(crate) fn mates(&self, project: &str, card: &str) -> Vec<CardMeta> {
        let Some(p) = self.projects.get(project) else { return Vec::new() };
        let Some(me) = p.state.cards.get(card) else { return Vec::new() };
        let all: Vec<&CardMeta> = p.state.cards.values().collect();
        mates_of(&all, me)
    }

    /// The cards of `card`'s group that share its agents' conversations: none when the
    /// project lets several work in one folder at once.
    pub(crate) fn group(&self, project: &str, card: &str) -> Vec<CardMeta> {
        let Some(p) = self.projects.get(project).filter(|_| self.worktree_limit(project) == Some(1)) else { return Vec::new() };
        let Some(me) = p.state.cards.get(card) else { return Vec::new() };
        let all: Vec<&CardMeta> = p.state.cards.values().collect();
        group_of(&all, me)
    }

    /// The cards an agent of `card` takes turns with in its folder: a Planner with those of
    /// its group, any other agent with every card working there.
    pub(crate) fn turn_mates(&self, project: &str, card: &str, role: AgentRole) -> Vec<CardMeta> {
        if role.works_in_tree() {
            self.mates(project, card)
        } else {
            self.group(project, card)
        }
    }

    /// How many agents may work in one folder at once in `project`; `None`: no limit.
    pub(crate) fn worktree_limit(&self, project: &str) -> Option<usize> {
        self.projects.get(project).map_or(Some(1), |p| p.state.meta.settings.worktree_limit())
    }

    /// Why `card`'s `role` can't start in its worktree now, if it can't.
    pub(crate) fn worktree_block(&self, project: &str, card: &str, role: AgentRole) -> Option<Block> {
        let limit = self.worktree_limit(project)?;
        let works = role.works_in_tree();
        let mates = self.turn_mates(project, card, role);
        let me = self.projects.get(project)?.state.cards.get(card)?;
        if mates.is_empty() || me.guest_here().is_some_and(|g| g.reads_only) {
            return None;
        }
        // Every agent of another card working there now: running, being prepared (its
        // start reads git first and holds its place meanwhile), or its Commit & log.
        let mut busy = Vec::new();
        for other in &mates {
            for role in other.agent_roles().into_iter().filter(|r| take_turns(*r, role) && !other.only_reads(*r)) {
                if let Some(id) = self.agent_session(&other.id, role).filter(|id| !self.stopped_agents.contains(id)) {
                    busy.push(Block::Busy { card: other.id.clone(), code: other.code().to_string(), role: role.name(), session: Some(id) });
                }
            }
            for (_, _, role) in self.preparing.keys().filter(|(p, c, r)| p == project && *c == other.id && take_turns(*r, role) && !other.only_reads(*r)) {
                busy.push(Block::Busy { card: other.id.clone(), code: other.code().to_string(), role: role.name(), session: None });
            }
            let key = format!("{project}/{}", other.id);
            if works && self.commit_runs.get(&key).and_then(|c| self.sessions.get(c)).is_some_and(|s| s.pty.is_some()) {
                busy.push(Block::Busy { card: other.id.clone(), code: other.code().to_string(), role: "Commit & log", session: None });
            }
        }
        if let Some(block) = pick_block(busy, limit, |b| self.idle_holder(b).is_some()) {
            return Some(block);
        }
        // The hand-over: one by one, the next starts on a clean worktree.
        let (last, files) = self.left_in_tree(project, card, role)?;
        if last == card {
            return None;
        }
        let code = mates.iter().find(|c| c.id == last).map(|c| c.code().to_string()).unwrap_or(last);
        Some(Block::Dirty { code, files })
    }

    /// The uncommitted changes in `card`'s worktree, and the card whose agent left them.
    /// `None`: it is clean, or `role` doesn't take over there one by one (a Planner changes
    /// nothing in it; in the main checkout your own edits live too).
    fn left_in_tree(&self, project: &str, card: &str, role: AgentRole) -> Option<(String, Vec<String>)> {
        let limit = self.worktree_limit(project)?;
        let works = role.works_in_tree();
        let me = self.projects.get(project)?.state.cards.get(card)?.clone();
        let ws = me.workspace.as_ref()?;
        if limit != 1 || ws.in_primary || !works {
            return None;
        }
        let worktree = ws.worktree.clone();
        let mut all = self.turn_mates(project, card, role);
        all.push(me);
        let last = match self.worktree_last.get(&worktree_key(project, &worktree)) {
            Some(last) if all.iter().any(|c| &c.id == last) => last.clone(),
            _ => last_agent_card(&all)?.to_string(),
        };
        let files = uncommitted(&worktree);
        (!files.is_empty()).then_some((last, files))
    }

    /// `card`'s own unfinished work is in the worktree: the cards ahead of it can't start
    /// until it is committed, so it doesn't line up behind them.
    pub(crate) fn has_work_there(&self, project: &str, card: &str, role: AgentRole) -> bool {
        self.left_in_tree(project, card, role).is_some_and(|(last, _)| last == card)
    }

    /// A card working in the same folder already waits in the queue: a new agent of
    /// `card` lines up behind it (first come, first served). Not when they all run at once,
    /// nor when its own work is what the other one waits on.
    pub(crate) fn sharer_waiting(&self, project: &str, card: &str, role: AgentRole) -> Option<Block> {
        self.worktree_limit(project)?;
        let mates = self.turn_mates(project, card, role);
        let w = self.queue.iter().find(|w| w.project == project && take_turns(w.role, role) && mates.iter().any(|s| s.id == w.card))?;
        let code = mates.iter().find(|s| s.id == w.card).map(|s| s.code().to_string())?;
        (!self.has_work_there(project, card, role)).then_some(Block::Ahead { code })
    }

    /// The card's turn among the cards waiting to work in its folder, from 1 (PLAN-36):
    /// they start in this order, as the queue lets them.
    pub(crate) fn worktree_turn(&self, project: &str, card: &str) -> Option<usize> {
        // One that isn't in the queue yet: as an agent that works there.
        let role = self.queue.iter().find(|w| w.project == project && w.card == card).map_or(AgentRole::Worker, |w| w.role);
        let mates = self.turn_mates(project, card, role);
        if mates.is_empty() {
            return None;
        }
        let mut seen: Vec<&str> = Vec::new();
        for w in self.queue_order().into_iter().map(|i| &self.queue[i]) {
            if w.project == project && take_turns(w.role, role) && (w.card == card || mates.iter().any(|m| m.id == w.card)) && !seen.contains(&w.card.as_str()) {
                seen.push(&w.card);
            }
        }
        seen.iter().position(|c| *c == card).map(|i| i + 1)
    }

    /// The wait a card shows while its folder is taken: its turn there, then why.
    pub(crate) fn worktree_wait(&self, project: &str, card: &str, block: &Block) -> String {
        with_turn(&block.text(), self.worktree_turn(project, card))
    }

    /// Every waiting card's turn shown again, after the queue changed.
    pub(crate) fn refresh_worktree_turns(&mut self) {
        let waiting: Vec<(String, String)> = self.queue.iter().map(|w| (w.project.clone(), w.card.clone())).collect();
        for (project, card) in waiting {
            let Some(waits) = self.projects.get(&project).and_then(|p| p.state.cards.get(&card)).and_then(|c| c.waits.clone()) else { continue };
            if !is_worktree_wait(&waits) {
                continue;
            }
            let text = with_turn(&waits, self.worktree_turn(&project, &card));
            if text != waits {
                self.set_waits(&project, &card, Some(text));
            }
        }
    }

    /// The session holding a shared worktree, if it may be closed to make room: idle past
    /// the grace time and nobody looking at it.
    pub(crate) fn idle_holder(&self, block: &Block) -> Option<String> {
        let Block::Busy { session: Some(id), .. } = block else { return None };
        let s = self.sessions.get(id).filter(|s| s.pty.is_some() && s.info.status == AgentStatus::Idle)?;
        if self.is_watched(id) || s.last_sign.elapsed() < crate::queue::IDLE_GRACE {
            return None;
        }
        Some(id.clone())
    }

    /// Takes this module's wait off the card (its agent started, or it left the queue).
    /// Notes that an agent of `card` starts in its worktree now, if it shares it.
    pub(crate) fn note_worktree_start(&mut self, project: &str, card: &str) {
        if self.sharers(project, card).is_empty() {
            return;
        }
        let Some(ws) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.workspace.as_ref()) else { return };
        let key = worktree_key(project, &ws.worktree);
        self.worktree_last.insert(key, card.to_string());
    }

    pub(crate) fn clear_worktree_wait(&mut self, project: &str, card: &str) {
        let waits = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.waits.clone());
        if waits.as_deref().is_some_and(|w| is_worktree_wait(w) || crate::browser::is_browser_wait(w)) {
            self.set_waits(project, card, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_core::model::{AgentRecord, AgentRole, Workspace, WorkspaceOrigin};
    use tasktrail_core::settings::SetupProvider;

    fn card(id: &str, tree: Option<&str>, stage: CardStage) -> CardMeta {
        let mut c: CardMeta = serde_json::from_value(serde_json::json!({
            "id": id, "title": "t", "stage": "work_in_progress", "home_board": "wip", "created_at": 0, "updated_at": 0
        }))
        .unwrap();
        c.stage = stage;
        c.workspace = tree.map(|t| Workspace {
            branch: "feature/x".into(),
            worktree: t.into(),
            origin: WorkspaceOrigin::Existing,
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: SetupProvider::Builtin,
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        });
        c
    }

    #[test]
    fn a_group_on_one_worktree_shares_its_agents_conversations() {
        let part = |id: &str, parent: Option<&str>, tree: &str, sessions: serde_json::Value| {
            let mut c = card(id, Some(tree), CardStage::WorkInProgress);
            c.parent = parent.map(String::from);
            c.sessions = serde_json::from_value(sessions).unwrap();
            c
        };
        let run = |role: &str, model: &str, id: &str, at: u64| serde_json::json!({"n": at, "role": role, "model": model, "session_id": id, "started_at": at});
        let a = part("TT-A", Some("TK-1"), "D:/x", serde_json::json!([run("planner", "opus", "pa", 1), run("worker", "opus", "pa", 2), run("reviewer", "opus", "ra", 3)]));
        let b = part("TT-B", Some("TK-1"), "d:\\X", serde_json::json!([run("planner", "opus", "pb", 4), run("worker", "opus", "wb", 6), run("worker", "haiku", "wh", 7)]));
        let me = part("TT-C", Some("TK-1"), "D:/x", serde_json::json!([]));
        let strangers = [part("TT-D", Some("TK-2"), "D:/x", serde_json::json!([])), part("TT-E", Some("TK-1"), "D:/y", serde_json::json!([])), part("TT-F", None, "D:/x", serde_json::json!([]))];
        let mut all = vec![&a, &b, &me];
        all.extend(&strangers);
        let group = group_of(&all, &me);
        assert_eq!(group.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["TT-A", "TT-B"]);
        assert!(group_of(&all, &strangers[2]).is_empty(), "no parent: only the folder is shared");
        let of = |role, model| conversations_of(&group, role, Provider::Claude, model).into_iter().map(|(c, s)| (c, s.session_id.as_str())).collect::<Vec<_>>();
        assert_eq!(of(AgentRole::Worker, "opus"), [("TT-B", "wb"), ("TT-A", "pa")], "the latest first");
        assert_eq!(of(AgentRole::Worker, "haiku"), [("TT-B", "wh")]);
        assert_eq!(of(AgentRole::Reviewer, "opus"), [("TT-A", "ra")]);
        assert_eq!(of(AgentRole::Planner, "opus"), [("TT-B", "pb")], "TT-A's Worker went on in its Planner's");
        assert!(take_turns(AgentRole::Worker, AgentRole::Reviewer) && !take_turns(AgentRole::Planner, AgentRole::Worker));
    }

    #[test]
    fn finds_the_cards_sharing_a_worktree() {
        let a = card("TT-A", Some("D:\\code\\app.x"), CardStage::WorkInProgress);
        let b = card("TT-B", Some("d:/code/app.x/"), CardStage::WorkInProgress);
        let done = card("TT-C", Some("D:\\code\\app.x"), CardStage::Merged);
        let other = card("TT-D", Some("D:\\code\\app.y"), CardStage::WorkInProgress);
        let none = card("TT-E", None, CardStage::Planning);
        let all = [&a, &b, &done, &other, &none];
        let ids = |v: Vec<CardMeta>| v.into_iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(sharers_of(&all, &a)), ["TT-B"], "merged cards are done with it");
        assert!(sharers_of(&all, &other).is_empty());
        assert!(sharers_of(&all, &none).is_empty());
    }

    #[test]
    fn the_last_agent_is_the_latest_started() {
        let rec = |role, at| AgentRecord { role, provider: Default::default(), model: String::new(), session_id: String::new(), status: AgentStatus::Done, started_at: at };
        let mut a = card("TT-A", Some("x"), CardStage::WorkInProgress);
        let mut b = card("TT-B", Some("x"), CardStage::WorkInProgress);
        a.agents = vec![rec(AgentRole::Worker, 10), rec(AgentRole::Planner, 99)];
        b.agents = vec![rec(AgentRole::Reviewer, 20)];
        assert_eq!(last_agent_card(&[a.clone(), b.clone()]), Some("TT-B"), "the Planner doesn't work in the worktree");
        b.agents = vec![AgentRecord { status: AgentStatus::Queued, ..rec(AgentRole::Reviewer, 30) }];
        assert_eq!(last_agent_card(&[a, b]), Some("TT-A"), "a queued agent hasn't started");
        assert_eq!(Block::Dirty { code: "TT-A".into(), files: vec!["src/a.ts".into(), "b.ts".into()] }.text(), "waits on TT-A's uncommitted changes: a.ts and 1 more (shared worktree)");
        assert!(is_worktree_wait(&Block::Busy { card: "c".into(), code: "TT-A".into(), role: "Worker", session: None }.text()));
    }

    #[test]
    fn cards_in_the_main_checkout_take_turns_too() {
        let main = |id: &str| {
            let mut c = card(id, Some("D:\\code\\app"), CardStage::WorkInProgress);
            c.workspace.as_mut().unwrap().in_primary = true;
            c
        };
        let a = main("TT-A");
        let b = main("TT-B");
        let tree = card("TT-C", Some("D:\\code\\app.x"), CardStage::WorkInProgress);
        let tree_mate = card("TT-D", Some("D:\\code\\app.x"), CardStage::WorkInProgress);
        let all = [&a, &b, &tree, &tree_mate];
        let ids = |v: Vec<CardMeta>| v.into_iter().map(|c| c.id).collect::<Vec<_>>();
        assert_eq!(ids(mates_of(&all, &a)), ["TT-B"], "both work in the main checkout");
        assert!(sharers_of(&all, &a).is_empty(), "but they don't share a branch to merge together");
        assert_eq!(ids(mates_of(&all, &tree)), ["TT-D"], "a shared worktree's mates are its sharers");
    }

    #[test]
    fn a_block_comes_only_when_the_folder_is_full() {
        let busy = |code: &str| Block::Busy { card: code.into(), code: code.into(), role: "Worker", session: None };
        assert_eq!(pick_block(vec![], 1, |_| false), None);
        assert_eq!(pick_block(vec![busy("TT-A")], 1, |_| false), Some(busy("TT-A")), "one by one");
        assert_eq!(pick_block(vec![busy("TT-A")], 2, |_| false), None, "two at once: room for one more");
        let both = vec![busy("TT-A"), busy("TT-B")];
        assert_eq!(pick_block(both.clone(), 2, |_| false), Some(busy("TT-A")));
        assert_eq!(pick_block(both, 2, |b| matches!(b, Block::Busy { code, .. } if code == "TT-B")), Some(busy("TT-B")), "an idle one is named first, so it can be closed");
    }

    #[test]
    fn a_wait_shows_its_turn_in_line() {
        let wait = Block::Busy { card: "c".into(), code: "TT-1".into(), role: "Worker", session: None }.text();
        let first = with_turn(&wait, Some(2));
        assert_eq!(first, "2nd in line for its worktree · waits for TT-1's Worker (shared worktree)");
        assert!(is_worktree_wait(&first));
        assert_eq!(with_turn(&first, Some(1)), "1st in line for its worktree · waits for TT-1's Worker (shared worktree)", "a new turn replaces the old");
        assert_eq!(with_turn(&first, None), wait);
    }
}

//! A project's boards and cards in memory, and the changes the user can make to them.
//!
//! Pure data operations: no files, no git. The daemon applies them, saves what changed
//! (`store`) and tells the front ends. Git side effects of moves (worktrees, merges) come in
//! later build steps.

use std::collections::HashMap;

use anyhow::{bail, Context, Result};

use crate::model::*;

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectState {
    pub meta: ProjectMeta,
    pub boards: Vec<Board>,
    pub cards: HashMap<CardId, CardMeta>,
}

/// Longest card title kept; the story holds the details.
pub const MAX_TITLE: usize = 200;

/// Longest project name kept.
pub const MAX_NAME: usize = 80;

/// Longest regular column name kept.
pub const MAX_COLUMN_NAME: usize = 40;

impl ProjectState {
    /// A new project with the Planning, Work in Progress and Review boards (`tasktrail init`).
    pub fn new(meta: ProjectMeta) -> Self {
        let boards = vec![
            Board { id: PLANNING.into(), name: "Planning".into(), kind: BoardKind::Planning, card_ids: vec![], minimized: false },
            Board {
                id: WIP.into(),
                name: "Work in Progress".into(),
                kind: BoardKind::WorkInProgress,
                card_ids: vec![],
                minimized: false,
            },
            Board { id: REVIEW.into(), name: "Review".into(), kind: BoardKind::Review, card_ids: vec![], minimized: false },
            Board { id: READY.into(), name: "Ready to merge".into(), kind: BoardKind::ReadyToMerge, card_ids: vec![], minimized: false },
        ];
        ProjectState { meta, boards, cards: HashMap::new() }
    }

    pub fn board(&self, id: &str) -> Option<&Board> {
        self.boards.iter().find(|b| b.id == id)
    }

    fn board_index(&self, id: &str) -> Result<usize> {
        self.boards.iter().position(|b| b.id == id).with_context(|| format!("no board {id}"))
    }

    fn card_mut(&mut self, id: &str) -> Result<&mut CardMeta> {
        self.cards.get_mut(id).with_context(|| format!("no card {id}"))
    }

    /// Adds a local task at the bottom of Planning.
    pub fn create_card(&mut self, title: &str, at: u64) -> Result<CardMeta> {
        let mut id = new_task_id();
        while self.cards.contains_key(&id) {
            id = new_task_id();
        }
        self.create_card_with_id(&id, title, at, None)
    }

    /// A card with a given id: an `NV-` id from vivasync, or a tracker card's code.
    pub fn create_card_with_id(&mut self, id: &str, title: &str, at: u64, tracker: Option<crate::model::Tracker>) -> Result<CardMeta> {
        let title = clean_title(title)?;
        let id = id.trim().to_uppercase();
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            anyhow::bail!("\"{id}\" can't be a card id");
        }
        if self.cards.contains_key(&id) || self.cards.values().any(|c| c.tags().contains(&id)) {
            anyhow::bail!("{id} is already on the board");
        }
        let card = CardMeta {
            id: id.clone(),
            title,
            stage: CardStage::Planning,
            home_board: PLANNING.into(),
            created_at: at,
            updated_at: at,
            aliases: vec![],
            workspace: None,
            agents: Vec::new(),
            models: Default::default(),
            providers: Default::default(),
            placements: Vec::new(),
            tracker,
            linked: Vec::new(),
            instruction: None,
            template: None,
            prompt_ready: false,
            checks: None,
            worked_secs: 0,
            logged_secs: 0,
            priority: Default::default(),
            sessions: Vec::new(),
            commits: Vec::new(),
            waits: None,
            review_rounds: 0,
            cloned_from: None,
        };
        let i = self.board_index(PLANNING)?;
        self.boards[i].card_ids.push(id.clone());
        self.cards.insert(id, card.clone());
        Ok(card)
    }

    /// A clone of a card on Planning: the same task, to be done again on another source
    /// branch. It takes the original's title, prompt, models, providers and priority; its
    /// own branch, agents, sessions, commits and tracker link start empty (one tracker
    /// task stays on one card). The story and plan files are the caller's to copy.
    pub fn clone_card(&mut self, from: &str, at: u64) -> Result<CardMeta> {
        let original = self.cards.get(from).with_context(|| format!("no card {from}"))?.clone();
        let mut card = self.create_card(&original.title, at)?;
        card.cloned_from = Some(original.id.clone());
        card.instruction = original.instruction.clone();
        card.template = original.template.clone();
        card.prompt_ready = original.prompt_ready;
        card.models = original.models.clone();
        card.providers = original.providers.clone();
        card.priority = original.priority;
        self.cards.insert(card.id.clone(), card.clone());
        // Right below the original when it is on Planning, so the two are seen together.
        if let Some(i) = self.boards.iter().position(|b| b.id == PLANNING) {
            let ids = &mut self.boards[i].card_ids;
            if let Some(at) = ids.iter().position(|c| *c == original.id) {
                ids.retain(|c| *c != card.id);
                ids.insert(at + 1, card.id.clone());
            }
        }
        Ok(card)
    }

    pub fn rename_card(&mut self, id: &str, title: &str, at: u64) -> Result<CardMeta> {
        let title = clean_title(title)?;
        let card = self.card_mut(id)?;
        card.title = title;
        card.updated_at = at;
        Ok(card.clone())
    }

    /// Gives a card its workspace. Returns the card.
    pub fn set_workspace(&mut self, id: &str, workspace: Option<Workspace>, at: u64) -> Result<CardMeta> {
        let card = self.card_mut(id)?;
        card.workspace = workspace;
        card.updated_at = at;
        Ok(card.clone())
    }

    /// The card that works in a worktree, by folder.
    pub fn card_in_worktree(&self, worktree: &str) -> Option<&CardMeta> {
        let want = norm(worktree);
        self.cards.values().find(|c| c.workspace.as_ref().is_some_and(|w| norm(&w.worktree) == want))
    }

    /// Marks a card changed (its story was edited).
    pub fn touch_card(&mut self, id: &str, at: u64) -> Result<CardMeta> {
        let card = self.card_mut(id)?;
        card.updated_at = at;
        Ok(card.clone())
    }

    /// Moves a card to a board, at `index` (or the bottom). Cards can move from any board
    /// to any board (PLAN.md, Step 9). Returns the card and the board it came from.
    pub fn move_card(&mut self, id: &str, to: &str, index: Option<usize>, at: u64) -> Result<(CardMeta, BoardId)> {
        let to_i = self.board_index(to)?;
        let card = self.cards.get(id).with_context(|| format!("no card {id}"))?;
        let from = card.home_board.clone();
        // A card that went to Work in Progress has its branch: it doesn't go back to
        // planning, it goes to Review (PLAN.md, section 21).
        if self.boards[to_i].kind == BoardKind::Planning && from != to && card.workspace.is_some() {
            bail!("{id} has been in Work in Progress (it has its branch): it can't go back to Planning; move it to Review instead");
        }
        for b in &mut self.boards {
            b.card_ids.retain(|c| c != id);
        }
        let list = &mut self.boards[to_i].card_ids;
        let index = index.unwrap_or(list.len()).min(list.len());
        list.insert(index, id.to_string());
        let stage = CardStage::of(&self.boards[to_i].kind);
        let card = self.card_mut(id)?;
        if card.home_board != to {
            card.waits = None;
        }
        card.home_board = to.to_string();
        if let Some(stage) = stage {
            card.stage = stage;
        }
        card.updated_at = at;
        Ok((card.clone(), from))
    }

    /// Replaces the project's settings, if they are usable.
    pub fn set_settings(&mut self, settings: crate::settings::ProjectSettings) -> Result<()> {
        let problems = settings.problems();
        if !problems.is_empty() {
            bail!("{}", problems.join("; "));
        }
        self.meta.settings = settings;
        Ok(())
    }

    /// Takes a profile's settings and adds the destination boards it names that are
    /// missing. Boards already there, and their cards, are kept.
    pub fn apply_profile(&mut self, profile: &crate::profiles::Profile) -> Result<Vec<BoardId>> {
        // The board events stay: they name this project's boards (PLAN.md 26).
        let mut settings = profile.settings.clone();
        settings.move_events = self.meta.settings.move_events.clone();
        self.set_settings(settings)?;
        self.meta.profile = Some(profile.name.clone());
        let mut added = Vec::new();
        for d in &profile.destinations {
            if self.board(&Board::destination_id(&d.branch)).is_none() {
                added.push(self.add_destination(&d.branch, d.stage)?);
            }
        }
        Ok(added)
    }

    /// Renames the project. Only the shown name changes: the id (and so the data folder)
    /// stays, since it comes from the repo's `origin`.
    pub fn rename(&mut self, name: &str) -> Result<()> {
        let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ");
        if name.is_empty() {
            bail!("a project needs a name");
        }
        self.meta.name = name.chars().take(MAX_NAME).collect();
        Ok(())
    }

    pub fn delete_card(&mut self, id: &str) -> Result<CardMeta> {
        let card = self.cards.remove(id).with_context(|| format!("no card {id}"))?;
        for b in &mut self.boards {
            b.card_ids.retain(|c| c != id);
        }
        Ok(card)
    }

    /// Adds a destination branch board, kept in stage order after Work in Progress.
    pub fn add_destination(&mut self, branch: &str, stage: Stage) -> Result<BoardId> {
        let branch = branch.trim();
        if branch.is_empty() || branch.contains(char::is_whitespace) {
            bail!("'{branch}' is not a branch name");
        }
        let id = Board::destination_id(branch);
        if self.board(&id).is_some() {
            bail!("there is already a board for {branch}");
        }
        self.boards.push(Board {
            id: id.clone(),
            name: branch.to_string(),
            kind: BoardKind::Destination { branch: branch.to_string(), stage },
            card_ids: vec![],
            minimized: false,
        });
        self.sort_boards();
        Ok(id)
    }

    /// Adds a regular column the user named, after Work in Progress and the regular
    /// columns already there, before the destination boards.
    pub fn add_regular(&mut self, name: &str) -> Result<BoardId> {
        let name = name.trim();
        if name.is_empty() {
            bail!("a column needs a name");
        }
        if name.chars().count() > MAX_COLUMN_NAME {
            bail!("a column name is at most {MAX_COLUMN_NAME} characters");
        }
        if self.boards.iter().any(|b| b.name.eq_ignore_ascii_case(name)) {
            bail!("there is already a column called {name}");
        }
        let id = Board::regular_id(name);
        if id == "col:" || self.board(&id).is_some() {
            bail!("pick another name: '{name}' clashes with a column there is");
        }
        self.boards.push(Board { id: id.clone(), name: name.to_string(), kind: BoardKind::Regular, card_ids: vec![], minimized: false });
        self.sort_boards();
        Ok(id)
    }

    /// Shows a board as a thin strip, or full width again.
    pub fn set_minimized(&mut self, id: &str, minimized: bool) -> Result<()> {
        let i = self.board_index(id)?;
        self.boards[i].minimized = minimized;
        Ok(())
    }

    /// Removes a destination board or a regular column. Refused while cards live on it.
    pub fn remove_board(&mut self, id: &str) -> Result<Board> {
        let i = self.board_index(id)?;
        if !matches!(self.boards[i].kind, BoardKind::Destination { .. } | BoardKind::Regular) {
            if matches!(self.boards[i].kind, BoardKind::Agent { .. }) {
                bail!("{} belongs to an agent: remove the agent in Settings → Agent rules", self.boards[i].name);
            }
            bail!("Planning, Work in Progress, Review and Ready to merge can't be removed (z minimizes a column)");
        }
        if !self.boards[i].card_ids.is_empty() {
            bail!("{} still has {} card(s); move them first", self.boards[i].name, self.boards[i].card_ids.len());
        }
        Ok(self.boards.remove(i))
    }

    /// Planning, Work in Progress, Review, Ready to merge, regular columns, then destination boards by stage
    /// (PLAN.md, Step 9). Boards of the same kind and stage keep the order they were added in.
    fn sort_boards(&mut self) {
        self.boards.sort_by_key(|b| match &b.kind {
            BoardKind::Planning => 0,
            BoardKind::WorkInProgress => 1,
            BoardKind::Agent { after, .. } if after == WIP => 2,
            BoardKind::Review => 3,
            BoardKind::Agent { .. } => 4,
            BoardKind::ReadyToMerge => 5,
            BoardKind::Regular => 6,
            BoardKind::Destination { stage, .. } => match stage {
                Stage::Dev => 7,
                Stage::Staging => 8,
                Stage::Production => 9,
                Stage::Other => 10,
            },
        });
    }

    /// Makes the agent boards match the user's agents (PLAN.md, 23.7 phase 6): each agent
    /// `(name, column, after)` gets its board, in the order given; a board whose agent is
    /// gone becomes a regular column, cards and all. Returns whether anything changed.
    pub fn sync_agent_boards(&mut self, agents: &[(String, String, String)]) -> bool {
        let before = self.boards.clone();
        let wanted: Vec<BoardId> = agents.iter().map(|(name, ..)| Board::agent_id(name)).collect();
        for b in &mut self.boards {
            if matches!(b.kind, BoardKind::Agent { .. }) && !wanted.contains(&b.id) {
                b.kind = BoardKind::Regular;
            }
        }
        for (name, column, after) in agents {
            let id = Board::agent_id(name);
            let after = if after == WIP { WIP } else { REVIEW };
            let kind = BoardKind::Agent { role: name.clone(), after: after.to_string() };
            let column = if column.trim().is_empty() { name.trim() } else { column.trim() };
            // A regular column with the agent's column name is taken over, cards and all
            // (PLAN.md 25): its id becomes the agent's.
            let taken = (!self.boards.iter().any(|b| b.id == id))
                .then(|| self.boards.iter().position(|b| b.kind == BoardKind::Regular && b.name.trim().eq_ignore_ascii_case(column)))
                .flatten();
            if let Some(at) = taken {
                self.boards[at].id = id.clone();
            }
            match self.boards.iter_mut().find(|b| b.id == id) {
                Some(b) => {
                    b.kind = kind;
                    b.name = column.to_string();
                }
                None => self.boards.push(Board { id, name: column.to_string(), kind, card_ids: vec![], minimized: false }),
            }
        }
        // In the order the agents are given, within each place.
        let order = |b: &Board| wanted.iter().position(|w| *w == b.id).unwrap_or(usize::MAX);
        self.boards.sort_by_key(|b| if matches!(b.kind, BoardKind::Agent { .. }) { order(b) } else { 0 });
        self.sort_boards();
        let changed = self.boards != before;
        if changed {
            let homes: Vec<(BoardId, Vec<CardId>, Option<CardStage>)> =
                self.boards.iter().map(|b| (b.id.clone(), b.card_ids.clone(), CardStage::of(&b.kind))).collect();
            for (id, cards, stage) in homes {
                for c in cards {
                    if let Some(c) = self.cards.get_mut(&c) {
                        c.home_board = id.clone();
                        if let Some(stage) = stage {
                            c.stage = stage;
                        }
                    }
                }
            }
        }
        changed
    }

    /// The boards a card goes through with its agents, in order: Planning, Work in
    /// Progress, the agent boards after it, Review, the agent boards after it, Ready to merge.
    pub fn flow(&self) -> Vec<BoardId> {
        let agents = |after_wip: bool| -> Vec<BoardId> {
            self.boards
                .iter()
                .filter(|b| matches!(&b.kind, BoardKind::Agent { after, .. } if (after == WIP) == after_wip))
                .map(|b| b.id.clone())
                .collect()
        };
        let mut out: Vec<BoardId> = vec![PLANNING.into(), WIP.into()];
        out.extend(agents(true));
        out.push(REVIEW.into());
        out.extend(agents(false));
        out.push(READY.into());
        out
    }

    /// Where a card goes on from `board` when its agent is done.
    pub fn next_in_flow(&self, board: &str) -> Option<BoardId> {
        let flow = self.flow();
        let at = flow.iter().position(|b| b == board)?;
        flow.get(at + 1).cloned()
    }

    /// Makes boards and cards agree after loading from disk: every card on exactly one
    /// board (its home), no ids without a card.
    pub fn reconcile(&mut self) {
        // Projects made before the Review board: a regular column the user called Review
        // becomes it, cards and all (their home is set from the board below).
        if self.board(REVIEW).is_none() {
            if let Some(b) = self.boards.iter_mut().find(|b| b.kind == BoardKind::Regular && b.name.trim().eq_ignore_ascii_case("review")) {
                b.id = REVIEW.into();
                b.name = "Review".into();
                b.kind = BoardKind::Review;
            }
        }
        // Projects made before the Ready to merge board get it after Review (PLAN.md, 23.7);
        // a column the user made for it already becomes it.
        if self.board(READY).is_none() {
            let named = |n: &str| ["ready to merge", "ready to deploy", "ready"].contains(&n.trim().to_lowercase().as_str());
            if let Some(b) = self.boards.iter_mut().find(|b| b.kind == BoardKind::Regular && named(&b.name)) {
                b.id = READY.into();
                b.name = "Ready to merge".into();
                b.kind = BoardKind::ReadyToMerge;
            }
        }
        // Projects made before the Ready to merge board get it after Review (PLAN.md, 23.7).
        if [PLANNING, WIP, REVIEW, READY].iter().any(|id| self.board(id).is_none()) {
            let fresh = ProjectState::new(self.meta.clone());
            for b in fresh.boards {
                if self.board(&b.id).is_none() {
                    self.boards.push(b);
                }
            }
        }
        self.sort_boards();
        let mut seen = std::collections::HashSet::new();
        for b in &mut self.boards {
            b.card_ids.retain(|id| self.cards.contains_key(id) && seen.insert(id.clone()));
        }
        let mut lost: Vec<&CardMeta> = self.cards.values().filter(|c| !seen.contains(&c.id)).collect();
        lost.sort_by_key(|c| c.created_at);
        let lost: Vec<(CardId, BoardId)> = lost.iter().map(|c| (c.id.clone(), c.home_board.clone())).collect();
        for (id, home) in lost {
            let i = self.boards.iter().position(|b| b.id == home).unwrap_or(0);
            self.boards[i].card_ids.push(id);
        }
        for b in &self.boards {
            let stage = CardStage::of(&b.kind);
            for id in &b.card_ids {
                if let Some(c) = self.cards.get_mut(id) {
                    c.home_board = b.id.clone();
                    if let Some(stage) = stage {
                        c.stage = stage;
                    }
                }
            }
        }
    }
}

fn norm(p: &str) -> String {
    p.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

fn clean_title(title: &str) -> Result<String> {
    let title: String = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        bail!("a task needs a title");
    }
    Ok(title.chars().take(MAX_TITLE).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> ProjectState {
        ProjectState::new(ProjectMeta {
            id: "p".into(),
            name: "p".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            profile: None,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None,
        })
    }

    #[test]
    fn cards_move_anywhere_and_keep_order() {
        let mut p = project();
        let a = p.create_card("  first   task ", 1).unwrap();
        assert_eq!(a.title, "first task");
        let b = p.create_card("second", 2).unwrap();
        p.add_destination("financfy-dev", Stage::Dev).unwrap();

        let (moved, from) = p.move_card(&b.id, WIP, None, 3).unwrap();
        assert_eq!(from, PLANNING);
        assert_eq!(moved.stage, CardStage::WorkInProgress);
        p.move_card(&a.id, WIP, Some(0), 4).unwrap();
        assert_eq!(p.board(WIP).unwrap().card_ids, vec![a.id.clone(), b.id.clone()]);

        let (m, _) = p.move_card(&a.id, "dest:financfy-dev", None, 5).unwrap();
        assert_eq!(m.stage, CardStage::Merged);
        // Back to Planning: allowed while the card has no branch yet.
        let (m, _) = p.move_card(&a.id, PLANNING, None, 6).unwrap();
        assert_eq!(m.stage, CardStage::Planning);
        assert!(p.create_card("   ", 7).is_err());
    }

    #[test]
    fn a_clone_takes_the_prompt_but_not_the_work() {
        let mut p = project();
        let a = p.create_card("Invoice export", 1).unwrap();
        let b = p.create_card("other", 1).unwrap();
        let o = p.card_mut(&a.id).unwrap();
        o.instruction = Some("Keep the API.".into());
        o.template = Some("Story plan".into());
        o.prompt_ready = true;
        o.models.insert(crate::model::AgentRole::Worker, "opus".into());
        o.review_rounds = 2;
        o.tracker = Some(crate::model::Tracker { adapter: "vivaos".into(), code: "ST-1".into(), project: "p".into(), kind: Default::default() });
        let c = p.clone_card(&a.id, 5).unwrap();
        assert_ne!(c.id, a.id);
        assert_eq!((c.title.as_str(), c.cloned_from.as_deref(), c.stage), ("Invoice export", Some(a.id.as_str()), crate::model::CardStage::Planning));
        assert_eq!((c.instruction.as_deref(), c.template.as_deref(), c.prompt_ready), (Some("Keep the API."), Some("Story plan"), true));
        assert_eq!(c.models.get(&crate::model::AgentRole::Worker).map(String::as_str), Some("opus"));
        assert!(c.tracker.is_none() && c.workspace.is_none() && c.agents.is_empty() && c.review_rounds == 0);
        assert_eq!(p.cards[&c.id], c);
        assert_eq!(p.boards[0].card_ids, vec![a.id.clone(), c.id.clone(), b.id], "right below the original");
        assert!(p.clone_card("TT-NONE", 6).is_err());
    }

    #[test]
    fn a_card_with_its_branch_never_goes_back_to_planning() {
        let mut p = project();
        let c = p.create_card("task", 1).unwrap();
        p.move_card(&c.id, WIP, None, 2).unwrap();
        p.card_mut(&c.id).unwrap().workspace = Some(Workspace {
            branch: "feature/task".into(),
            worktree: "/w".into(),
            origin: WorkspaceOrigin::NewFromSource { source: "main".into() },
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
        });
        let e = p.move_card(&c.id, PLANNING, None, 3).unwrap_err();
        assert!(e.to_string().contains("Review"), "{e}");
        assert_eq!(p.cards[&c.id].home_board, WIP, "nothing moved");
        // Review and back are fine.
        p.move_card(&c.id, REVIEW, None, 4).unwrap();
        p.move_card(&c.id, WIP, None, 5).unwrap();
    }

    #[test]
    fn destination_boards_follow_stage_order() {
        let mut p = project();
        p.add_destination("production", Stage::Production).unwrap();
        p.add_destination("financfy", Stage::Staging).unwrap();
        p.add_destination("financfy-dev", Stage::Dev).unwrap();
        let names: Vec<&str> = p.boards.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["Planning", "Work in Progress", "Review", "Ready to merge", "financfy-dev", "financfy", "production"]);
        assert!(p.add_destination("financfy", Stage::Staging).is_err());
        assert!(p.remove_board(PLANNING).is_err());
        let c = p.create_card("x", 1).unwrap();
        p.move_card(&c.id, "dest:financfy", None, 2).unwrap();
        assert!(p.remove_board("dest:financfy").is_err());
        p.delete_card(&c.id).unwrap();
        p.remove_board("dest:financfy").unwrap();
    }

    #[test]
    fn regular_columns_sit_after_wip_and_keep_the_card_stage() {
        let mut p = project();
        p.add_destination("develop", Stage::Dev).unwrap();
        let review = p.add_regular("  Code review ").unwrap();
        assert_eq!(review, "col:code-review");
        p.add_regular("QA").unwrap();
        let names: Vec<&str> = p.boards.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["Planning", "Work in Progress", "Review", "Ready to merge", "Code review", "QA", "develop"]);
        assert!(p.add_regular("code REVIEW").is_err(), "names are unique, any case");
        assert!(p.add_regular("planning").is_err());
        assert!(p.add_regular("  ").is_err() && p.add_regular("!!").is_err());

        let c = p.create_card("x", 1).unwrap();
        p.move_card(&c.id, WIP, None, 2).unwrap();
        let (m, _) = p.move_card(&c.id, &review, None, 3).unwrap();
        assert_eq!((m.stage, m.home_board.as_str()), (CardStage::WorkInProgress, "col:code-review"));
        p.reconcile();
        assert_eq!(p.cards[&c.id].stage, CardStage::WorkInProgress, "reloading keeps it");
        assert!(p.remove_board(&review).is_err(), "a card lives there");
        p.move_card(&c.id, PLANNING, None, 4).unwrap();
        p.remove_board(&review).unwrap();
    }

    #[test]
    fn stage_is_guessed_from_the_branch_name() {
        assert_eq!(Stage::guess("financfy-dev"), Stage::Dev);
        assert_eq!(Stage::guess("develop"), Stage::Dev);
        assert_eq!(Stage::guess("release/2.1"), Stage::Staging);
        assert_eq!(Stage::guess("UAT"), Stage::Staging);
        assert_eq!(Stage::guess("main"), Stage::Production);
        assert_eq!(Stage::guess("financfy"), Stage::Other);
    }

    #[test]
    fn profiles_set_settings_and_add_boards() {
        let mut p = project();
        p.add_destination("financfy", Stage::Staging).unwrap();
        let profile = crate::profiles::find(std::path::Path::new("no-such-dir"), "financfy").unwrap();
        let added = p.apply_profile(&profile).unwrap();
        assert_eq!(added, ["dest:financfy-dev", "dest:production", "dest:enterprise"]);
        assert_eq!(p.meta.profile.as_deref(), Some("financfy"));
        assert_eq!(p.meta.settings.install.as_deref(), Some("yarn install"));
        let mut bad = p.meta.settings.clone();
        bad.commit.tag = "no id".into();
        assert!(p.set_settings(bad).is_err());
    }

    #[test]
    fn rename_keeps_the_id() {
        let mut p = project();
        p.rename("  Billing   app ").unwrap();
        assert_eq!((p.meta.id.as_str(), p.meta.name.as_str()), ("p", "Billing app"));
        assert!(p.rename(" ").is_err());
    }

    #[test]
    fn review_sits_after_wip_and_keeps_the_work_stage() {
        let mut p = project();
        assert!(p.remove_board(REVIEW).is_err());
        assert!(p.add_regular("review").is_err(), "the name is taken");
        let c = p.create_card("x", 1).unwrap();
        p.move_card(&c.id, WIP, None, 2).unwrap();
        let (m, from) = p.move_card(&c.id, REVIEW, None, 3).unwrap();
        assert_eq!((from.as_str(), m.stage, m.home_board.as_str()), (WIP, CardStage::WorkInProgress, REVIEW));
    }

    #[test]
    fn older_projects_get_review_or_keep_their_own() {
        // No Review board: one is added.
        let mut p = project();
        p.boards.retain(|b| b.id != REVIEW);
        p.reconcile();
        let names: Vec<&str> = p.boards.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["Planning", "Work in Progress", "Review", "Ready to merge"]);

        // A regular column called review becomes it, with its cards.
        let mut p = project();
        p.boards.retain(|b| b.id != REVIEW);
        let col = p.add_regular("review").unwrap();
        let c = p.create_card("x", 1).unwrap();
        p.move_card(&c.id, &col, None, 2).unwrap();
        p.reconcile();
        assert_eq!(p.boards.len(), 4);
        assert_eq!(p.board(REVIEW).unwrap().card_ids, vec![c.id.clone()]);
        assert_eq!(p.cards[&c.id].home_board, REVIEW);
    }

    #[test]
    fn older_projects_get_ready_to_merge_after_review() {
        let mut p = project();
        p.boards.retain(|b| b.id != READY);
        p.add_destination("main", Stage::Production).unwrap();
        p.reconcile();
        let names: Vec<&str> = p.boards.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["Planning", "Work in Progress", "Review", "Ready to merge", "main"]);
        assert!(p.remove_board(READY).is_err());

        // A column the user made for it becomes it, with its cards.
        let mut p = project();
        p.boards.retain(|b| b.id != READY);
        let col = p.add_regular("Ready to deploy").unwrap();
        let c = p.create_card("x", 1).unwrap();
        p.move_card(&c.id, WIP, None, 2).unwrap();
        p.move_card(&c.id, &col, None, 3).unwrap();
        p.reconcile();
        assert_eq!(p.board(READY).unwrap().card_ids, vec![c.id.clone()]);
        assert_eq!((p.cards[&c.id].home_board.as_str(), p.boards.len()), (READY, 4));
        let (m, _) = p.move_card(&c.id, READY, None, 4).unwrap();
        assert_eq!(m.stage, CardStage::WorkInProgress);
    }

    #[test]
    fn reconcile_repairs_boards() {
        let mut p = project();
        let a = p.create_card("a", 1).unwrap();
        let b = p.create_card("b", 2).unwrap();
        p.boards[0].card_ids = vec!["TT-GHOST".into(), a.id.clone(), a.id.clone()];
        p.reconcile();
        assert_eq!(p.board(PLANNING).unwrap().card_ids, vec![a.id, b.id]);
    }

    #[test]
    fn agent_boards_follow_the_users_agents() {
        let mut p = project();
        let agents = vec![("Security".to_string(), "Security check".to_string(), "review".to_string()), ("Docs".to_string(), String::new(), "wip".to_string())];
        assert!(p.sync_agent_boards(&agents));
        assert!(!p.sync_agent_boards(&agents), "nothing changes the second time");
        let ids: Vec<&str> = p.boards.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["planning", "wip", "agent:docs", "review", "agent:security", "ready"]);
        assert_eq!(p.board("agent:security").unwrap().name, "Security check");
        assert_eq!(p.flow(), ["planning", "wip", "agent:docs", "review", "agent:security", "ready"]);
        assert_eq!(p.next_in_flow(WIP).as_deref(), Some("agent:docs"));
        assert_eq!(p.next_in_flow("agent:security").as_deref(), Some(READY));
        assert_eq!(p.next_in_flow(READY), None);
        // A card on an agent board keeps working there.
        let c = p.create_card("t", 1).unwrap();
        p.move_card(&c.id, "agent:security", None, 2).unwrap();
        assert_eq!(p.cards[&c.id].stage, CardStage::WorkInProgress);
        // The agent goes: its board stays as a regular column, with its cards.
        assert!(p.sync_agent_boards(&agents[1..]));
        assert_eq!(p.board("agent:security").unwrap().kind, BoardKind::Regular);
        assert_eq!(p.board("agent:security").unwrap().card_ids, vec![c.id.clone()]);
        assert_eq!(p.flow(), ["planning", "wip", "agent:docs", "review", "ready"]);
        assert!(p.remove_board("agent:docs").unwrap_err().to_string().contains("belongs to an agent"));
    }

    #[test]
    fn an_agent_takes_over_a_column_with_its_name() {
        let mut p = project();
        let qa = p.add_regular("QA").unwrap();
        let c = p.create_card("t", 1).unwrap();
        p.move_card(&c.id, WIP, None, 2).unwrap();
        p.move_card(&c.id, &qa, None, 3).unwrap();
        assert!(p.sync_agent_boards(&[("Tester".to_string(), "qa".to_string(), "wip".to_string())]));
        let b = p.board("agent:tester").unwrap();
        assert_eq!((b.name.as_str(), b.card_ids.clone()), ("qa", vec![c.id.clone()]));
        assert!(p.board(&qa).is_none(), "the column became the agent's");
        assert_eq!(p.cards[&c.id].home_board, "agent:tester");
        assert_eq!(p.flow(), ["planning", "wip", "agent:tester", "review", "ready"]);
    }
}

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
    /// The highest task number given so far (`TT-12`): kept across deletions, so a number
    /// is never used for two tasks (commits are tagged with it).
    pub last_task: u32,
}

/// Longest card title kept; the story holds the details.
pub const MAX_TITLE: usize = 200;

/// Longest project name kept.
pub const MAX_NAME: usize = 80;

/// Longest regular column name kept.
pub const MAX_COLUMN_NAME: usize = 40;

impl ProjectState {
    /// A new project with the To do, Planning, Work in Progress, Review and Ready to merge
    /// boards (`tasktrail init`).
    pub fn new(meta: ProjectMeta) -> Self {
        let boards = vec![
            Board { id: TODO.into(), name: "To do".into(), kind: BoardKind::Todo, card_ids: vec![], minimized: false, setup: Default::default() },
            Board { id: PLANNING.into(), name: "Planning".into(), kind: BoardKind::Planning, card_ids: vec![], minimized: false, setup: Default::default() },
            Board {
                id: WIP.into(),
                name: "Work in Progress".into(),
                kind: BoardKind::WorkInProgress,
                card_ids: vec![],
                minimized: false,
                setup: Default::default(),
            },
            Board { id: REVIEW.into(), name: "Review".into(), kind: BoardKind::Review, card_ids: vec![], minimized: false, setup: Default::default() },
            Board { id: READY.into(), name: "Ready to merge".into(), kind: BoardKind::ReadyToMerge, card_ids: vec![], minimized: false, setup: Default::default() },
        ];
        ProjectState { meta, boards, cards: HashMap::new(), last_task: 0 }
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

    /// Adds a local task at the top of To do, numbered after the last one: `TT-1`,
    /// `TT-2`, … Short enough to say aloud and to find in a commit log.
    pub fn create_card(&mut self, title: &str, at: u64) -> Result<CardMeta> {
        // One pass over the cards for the numbers in use (PLAN-34 34.3.4 item 4), not one
        // per number tried.
        let seen = self.cards.values().flat_map(|c| std::iter::once(&c.id).chain(&c.aliases)).filter_map(|id| task_number(id)).max().unwrap_or(0);
        let mut n = self.last_task.max(seen) + 1;
        let in_use: std::collections::HashSet<String> = self.cards.values().flat_map(|c| c.tags()).collect();
        while self.cards.contains_key(&format!("TT-{n}")) || in_use.contains(&format!("TT-{n}")) {
            n += 1;
        }
        let card = self.create_card_with_id(&format!("TT-{n}"), title, at, None)?;
        self.last_task = n;
        Ok(card)
    }

    /// A local task with the number the user typed (PLAN-29, 29.3b): `45` is `TT-45`, and
    /// a `TT-<n>` raises the count, so `TT-<n>` is never given out twice.
    pub fn create_card_typed(&mut self, typed: &str, title: &str, at: u64) -> Result<CardMeta> {
        let id = typed_task_id(typed).map_err(anyhow::Error::msg)?.context("no task number")?;
        let card = self.create_card_with_id(&id, title, at, None)?;
        if let Some(n) = task_number(&card.id) {
            self.last_task = self.last_task.max(n);
        }
        Ok(card)
    }

    /// A tracker item as a card: refused when it is on the board already (the same item,
    /// by its tracker id, else its code in the same project). Its id is its code, unless a
    /// card has that already (the same code in another tracker project): then the code
    /// with `-2`, `-3`, …, so every card's id is its own. The code it shows, names its
    /// branch and tags commits with stays the tracker's.
    pub fn import_card(&mut self, title: &str, at: u64, tracker: crate::model::Tracker) -> Result<CardMeta> {
        self.import_card_beside(title, at, tracker, &Default::default())
    }

    /// As [`ProjectState::import_card`], keeping clear of `reserved` ids too (the archived
    /// cards', PLAN-39).
    pub fn import_card_beside(&mut self, title: &str, at: u64, tracker: crate::model::Tracker, reserved: &std::collections::HashSet<CardId>) -> Result<CardMeta> {
        if let Some(c) = self.cards.values().find(|c| c.is_tracker_item(&tracker.code, &tracker.project, tracker.id.as_deref())) {
            anyhow::bail!("{} ({}) is already on the board as {} ({})", tracker.code, tracker.project, c.id, c.title);
        }
        let code = tracker.code.trim().to_uppercase();
        let taken = |s: &Self, id: &str| reserved.contains(id) || s.cards.contains_key(id) || s.cards.values().any(|c| c.id == id || c.aliases.iter().any(|a| a == id));
        let mut id = code.clone();
        let mut n = 2;
        while taken(self, &id) {
            id = format!("{code}-{n}");
            n += 1;
        }
        self.create_card_with_id(&id, title, at, Some(tracker))
    }

    /// A card with a given id: an `NV-` id from vivasync, or a tracker card's code.
    pub fn create_card_with_id(&mut self, id: &str, title: &str, at: u64, tracker: Option<crate::model::Tracker>) -> Result<CardMeta> {
        let title = clean_title(title)?;
        let id = id.trim().to_uppercase();
        if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            anyhow::bail!("\"{id}\" can't be a card id");
        }
        // A tracker card's code may repeat (another project's): only ids are unique.
        let clash = if tracker.is_some() {
            self.cards.contains_key(&id) || self.cards.values().any(|c| c.id == id || c.aliases.contains(&id))
        } else {
            self.cards.contains_key(&id) || self.cards.values().any(|c| c.tags().contains(&id))
        };
        if clash {
            anyhow::bail!("{id} is already on the board");
        }
        // To do, or Planning in a project that has no To do column.
        let first = if self.board(TODO).is_some() { TODO } else { PLANNING };
        let i = self.board_index(first)?;
        let card = CardMeta {
            id: id.clone(),
            title,
            stage: CardStage::Planning,
            home_board: first.into(),
            created_at: at,
            updated_at: at,
            aliases: vec![],
            workspace: None,
            agents: Vec::new(),
            models: Default::default(),
            efforts: Default::default(),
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
            guest: None,
            changes: 0,
            parent: None,
            parts: Vec::new(),
            needs: Vec::new(),
            review_rounds: 0,
            cloned_from: None,
            has_story: false,
            target: None,
            ..Default::default()
        };
        // The newest card comes first in its column.
        self.boards[i].card_ids.insert(0, id.clone());
        self.cards.insert(id, card.clone());
        Ok(card)
    }

    /// A clone of a card on `board`: the same task, to be done again on another source
    /// branch. It takes the original's title, prompt, models, efforts, providers and priority; its
    /// own branch, agents, sessions, commits and tracker link start empty (one tracker
    /// task stays on one card). The story and plan files are the caller's to copy.
    pub fn clone_card(&mut self, from: &str, board: &str, at: u64) -> Result<CardMeta> {
        let original = self.cards.get(from).with_context(|| format!("no card {from}"))?.clone();
        let to = self.board_index(board)?;
        if matches!(self.boards[to].kind, BoardKind::Destination { .. }) {
            bail!("{} is a branch column: a clone isn't merged yet", self.boards[to].name);
        }
        let stage = self.stage_of(board).unwrap_or(CardStage::Planning);
        let mut card = self.create_card(&original.title, at)?;
        card.cloned_from = Some(original.id.clone());
        card.instruction = original.instruction.clone();
        card.template = original.template.clone();
        card.prompt_ready = original.prompt_ready;
        card.models = original.models.clone();
        card.providers = original.providers.clone();
        card.efforts = original.efforts.clone();
        card.priority = original.priority;
        card.review_gate = original.review_gate;
        self.cards.insert(card.id.clone(), card.clone());
        // Right below the original when that is there, so the two are seen together; else
        // at the top, as the newest.
        for b in &mut self.boards {
            b.card_ids.retain(|c| *c != card.id);
        }
        let ids = &mut self.boards[to].card_ids;
        let at = ids.iter().position(|c| *c == original.id).map_or(0, |at| at + 1);
        ids.insert(at, card.id.clone());
        let mut moved = card.clone();
        moved.home_board = board.into();
        moved.stage = stage;
        moved.board_agent = self.standing_in(board);
        self.cards.insert(moved.id.clone(), moved.clone());
        let card = moved;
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

    /// The cards an id names (29.3a): any of a card's tags, case ignored; a bare number
    /// (`3`) is `TT-3`. Sorted by id, so the order is the same each time.
    pub fn find_tasks(&self, asked: &str) -> Vec<&CardMeta> {
        let asked = asked.trim();
        if asked.is_empty() {
            return Vec::new();
        }
        let want = if asked.chars().all(|c| c.is_ascii_digit()) { format!("TT-{}", asked.trim_start_matches('0')) } else { asked.to_string() };
        let mut out: Vec<&CardMeta> = self.cards.values().filter(|c| c.tags().iter().any(|t| t.eq_ignore_ascii_case(&want))).collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// The name of the board a card shows on.
    pub fn board_name(&self, card: &CardMeta) -> String {
        self.board(&card.home_board).map(|b| b.name.clone()).unwrap_or_else(|| card.home_board.clone())
    }

    /// Records whether the card's story file has text.
    pub fn set_has_story(&mut self, id: &str, has: bool) -> Result<CardMeta> {
        let card = self.card_mut(id)?;
        card.has_story = has;
        Ok(card.clone())
    }

    /// Sets (or clears) the branch the task is heading to; it must be a destination branch.
    pub fn set_target(&mut self, id: &str, target: Option<&str>) -> Result<CardMeta> {
        let target = target.map(str::trim).filter(|t| !t.is_empty());
        if let Some(t) = target {
            if !self.boards.iter().any(|b| matches!(&b.kind, BoardKind::Destination { branch, .. } if branch == t)) {
                bail!("{t} isn't a branch column on this board: b adds one");
            }
        }
        let card = self.card_mut(id)?;
        card.target = target.map(str::to_string);
        Ok(card.clone())
    }

    /// Marks a card changed (its story was edited).
    pub fn touch_card(&mut self, id: &str, at: u64) -> Result<CardMeta> {
        let card = self.card_mut(id)?;
        card.updated_at = at;
        Ok(card.clone())
    }

    /// Moves a card to a board, at `index`, or else at the top: the card that came last is
    /// first in its column (a card already on the board keeps its place). Cards can move
    /// from any board to any board (PLAN.md, Step 9). Returns the card and the board it came from.
    pub fn move_card(&mut self, id: &str, to: &str, index: Option<usize>, at: u64) -> Result<(CardMeta, BoardId)> {
        let to_i = self.board_index(to)?;
        let card = self.cards.get(id).with_context(|| format!("no card {id}"))?;
        let from = card.home_board.clone();
        // By default a card with its branch doesn't go back to planning (PLAN.md,
        // section 21): the board's Return setting.
        if let Some(why) = self.boards[to_i].return_refusal(card) {
            bail!("{why}");
        }
        let stays = self.boards[to_i].card_ids.iter().position(|c| c == id);
        for b in &mut self.boards {
            b.card_ids.retain(|c| c != id);
        }
        let list = &mut self.boards[to_i].card_ids;
        let index = index.or(stays).unwrap_or(0).min(list.len());
        list.insert(index, id.to_string());
        let stage = self.stage_of(to);
        let agent = self.standing_in(to);
        let card = self.card_mut(id)?;
        card.board_agent = agent;
        if card.home_board != to {
            if !card.left_boards.contains(&from) {
                card.left_boards.push(from.clone());
            }
            card.waits = None;
            card.guest = None;
            // A request from its old board isn't for this one.
            card.verdict = None;
            if to == REVIEW {
                card.review_since = Some(at);
                card.review = Some(Default::default());
            }
            if to == READY {
                card.next_steps.clear();
            }
        }
        card.home_board = to.to_string();
        if let Some(stage) = stage {
            card.stage = stage;
        }
        card.updated_at = at;
        Ok((card.clone(), from))
    }

    /// The column where `role` would work on this card: the one it is on when that is
    /// this agent's, else the first that is.
    pub fn board_of(&self, role: AgentRole, card: &CardMeta) -> Option<BoardId> {
        let mine = |b: &&Board| b.agent() == Some(role);
        self.board(&card.home_board).filter(mine).or_else(|| self.board(role.board()).filter(mine)).or_else(|| self.boards.iter().find(mine)).map(|b| b.id.clone())
    }

    /// Who does a job: the agent on the column that has it.
    pub fn agent_for(&self, job: AgentRole) -> AgentRole {
        self.boards.iter().find(|b| b.job() == Some(job)).and_then(|b| b.agent()).unwrap_or(job)
    }

    /// `board_agent` of a card on this column.
    fn standing_in(&self, id: &str) -> Option<AgentRole> {
        self.board(id).filter(|b| b.setup.agent.is_some()).and_then(|b| b.agent())
    }

    /// The stage a card on this board is at; `None`: it keeps the stage it had. A board
    /// that requires a branch is in progress, one before the first such board is planning.
    pub fn stage_of(&self, id: &str) -> Option<CardStage> {
        let at = self.boards.iter().position(|b| b.id == id)?;
        let board = &self.boards[at];
        if matches!(board.kind, BoardKind::Destination { .. }) {
            return Some(CardStage::Merged);
        }
        if board.branch_need() == BranchNeed::Required {
            return Some(CardStage::WorkInProgress);
        }
        let after_work = self.boards[..at].iter().any(|b| !matches!(b.kind, BoardKind::Destination { .. }) && b.branch_need() == BranchNeed::Required);
        (!after_work).then_some(CardStage::Planning)
    }

    /// Changes a board's settings (PLAN-47). Boards that require a branch come after those
    /// that make it or don't need it.
    pub fn set_board_setup(&mut self, id: &str, setup: BoardSetup) -> Result<()> {
        let i = self.board_index(id)?;
        if let Some(need) = setup.branch {
            if let Some(why) = self.boards[i].branch_problem(need) {
                bail!("{why}");
            }
        }
        if setup.agent.is_some() && !self.boards[i].takes_agent() {
            bail!("{}'s agent can't be changed here: Planning, Work in Progress and Review can have another", self.boards[i].name);
        }
        if let Some(rules) = setup.rules.as_deref() {
            if matches!(self.boards[i].kind, BoardKind::Destination { .. }) {
                bail!("{} is a branch column: no agent works there", self.boards[i].name);
            }
            if let Some(why) = crate::board_rules::problem(rules) {
                bail!("{why}");
            }
        }
        let before = std::mem::replace(&mut self.boards[i].setup, setup);
        let general: Vec<&Board> = self.boards.iter().filter(|b| !matches!(b.kind, BoardKind::Destination { .. })).collect();
        let first_required = general.iter().position(|b| b.branch_need() == BranchNeed::Required);
        let last_made = general.iter().rposition(|b| b.branch_need() == BranchNeed::MadeHere);
        if let (Some(required), Some(made)) = (first_required, last_made) {
            if made > required {
                let why = format!("{} requires a branch, so it can't come before {}, which makes it", general[required].name, general[made].name);
                self.boards[i].setup = before;
                bail!("{why}");
            }
        }
        // Cards already there take the stage and agent the board now stands for.
        for b in 0..self.boards.len() {
            let (bid, ids) = (self.boards[b].id.clone(), self.boards[b].card_ids.clone());
            let (stage, agent) = (self.stage_of(&bid), self.standing_in(&bid));
            for c in ids {
                if let Some(c) = self.cards.get_mut(&c) {
                    c.stage = stage.unwrap_or(c.stage);
                    c.board_agent = agent;
                }
            }
        }
        Ok(())
    }

    /// Renames a board. Its id stays, so cards and commands are unaffected. An agent's
    /// column is named in the agent's rules, a branch column after its branch.
    pub fn rename_board(&mut self, id: &str, name: &str) -> Result<()> {
        let i = self.board_index(id)?;
        let name = name.trim();
        match self.boards[i].kind {
            BoardKind::Agent { .. } => bail!("{} belongs to an agent: rename its column in Agent rules", self.boards[i].name),
            BoardKind::Destination { .. } => bail!("{} is named after its branch", self.boards[i].name),
            _ => {}
        }
        if name.is_empty() {
            bail!("a column needs a name");
        }
        if name.chars().count() > MAX_COLUMN_NAME {
            bail!("a column name is at most {MAX_COLUMN_NAME} characters");
        }
        if self.boards.iter().enumerate().any(|(j, b)| j != i && b.name.eq_ignore_ascii_case(name)) {
            bail!("there is already a column called {name}");
        }
        self.boards[i].name = name.to_string();
        Ok(())
    }

    /// Replaces the project's settings, if they are usable.
    pub fn set_settings(&mut self, mut settings: crate::settings::ProjectSettings) -> Result<()> {
        settings.tidy();
        let problems = settings.problems();
        if !problems.is_empty() {
            bail!("{}", problems.join("; "));
        }
        self.meta.settings = settings;
        Ok(())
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

    /// Takes an archived card off the boards (PLAN-39). Its task numbers count as given,
    /// so they are never given again while the card isn't loaded.
    pub fn retire_card(&mut self, id: &str) -> Result<CardMeta> {
        let card = self.delete_card(id)?;
        let highest = std::iter::once(&card.id).chain(&card.aliases).filter_map(|id| task_number(id)).max();
        self.last_task = self.last_task.max(highest.unwrap_or(0));
        Ok(card)
    }

    /// Puts an unarchived card back at the top of its column; when that column is gone, on
    /// a branch column it was merged into, else any branch column, else Ready to merge.
    pub fn restore_card(&mut self, mut card: CardMeta) -> Result<CardMeta> {
        if self.cards.contains_key(&card.id) {
            bail!("{} is on the board already", card.id);
        }
        let home = self
            .board(&card.home_board)
            .map(|b| b.id.clone())
            .or_else(|| card.placements.iter().map(|p| Board::destination_id(&p.branch)).find(|id| self.board(id).is_some()))
            .or_else(|| self.boards.iter().find(|b| matches!(b.kind, BoardKind::Destination { .. })).map(|b| b.id.clone()))
            .unwrap_or_else(|| READY.into());
        let i = self.board_index(&home)?;
        card.home_board = home;
        card.archived_at = None;
        self.boards[i].card_ids.insert(0, card.id.clone());
        self.cards.insert(card.id.clone(), card.clone());
        Ok(card)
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
            setup: Default::default(),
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
        self.boards.push(Board { id: id.clone(), name: name.to_string(), kind: BoardKind::Regular, card_ids: vec![], minimized: false, setup: Default::default() });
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
                bail!("{} belongs to an agent: remove the agent first", self.boards[i].name);
            }
            bail!("To do, Planning, Work in Progress, Review and Ready to merge can't be removed (z minimizes a column)");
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
            BoardKind::Todo => 0,
            BoardKind::Planning => 1,
            BoardKind::WorkInProgress => 2,
            BoardKind::Agent { after, .. } if after == WIP => 3,
            BoardKind::Review => 4,
            BoardKind::Agent { .. } => 5,
            BoardKind::ReadyToMerge => 6,
            BoardKind::Regular => 7,
            BoardKind::Destination { stage, .. } => match stage {
                Stage::Dev => 8,
                Stage::Staging => 9,
                Stage::Production => 10,
                Stage::Other => 11,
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
                None => self.boards.push(Board { id, name: column.to_string(), kind, card_ids: vec![], minimized: false, setup: Default::default() }),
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
        if [TODO, PLANNING, WIP, REVIEW, READY].iter().any(|id| self.board(id).is_none()) {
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
        let stages: Vec<(Option<CardStage>, Option<AgentRole>)> = self.boards.iter().map(|b| (self.stage_of(&b.id), self.standing_in(&b.id))).collect();
        for (b, (stage, agent)) in self.boards.iter().zip(stages) {
            for id in &b.card_ids {
                if let Some(c) = self.cards.get_mut(id) {
                    c.board_agent = agent;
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
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        })
    }

    #[test]
    fn each_tracker_card_has_an_id_of_its_own() {
        use crate::model::Tracker;
        let mut p = project();
        let t = |project: &str, id: Option<&str>| Tracker { adapter: "vivaos".into(), code: "ST-0050".into(), project: project.into(), kind: Default::default(), id: id.map(str::to_string), fetched_at: None };
        let a = p.import_card("Stock", 0, t("Financfy", Some("11"))).unwrap();
        // The same code in another project: another card, with an id of its own.
        let b = p.import_card("Stock export", 0, t("Garments", Some("22"))).unwrap();
        assert_eq!((a.id.as_str(), b.id.as_str()), ("ST-0050", "ST-0050-2"));
        assert_eq!((a.code(), b.code()), ("ST-0050", "ST-0050"), "the code shown, on branches and commits, stays VivaOS's");
        // The same card again: refused, by its VivaOS id, else its code in its project.
        assert!(p.import_card("again", 0, t("Financfy", Some("11"))).unwrap_err().to_string().contains("already on the board as ST-0050"));
        assert!(p.import_card("again", 0, t("garments", None)).unwrap_err().to_string().contains("as ST-0050-2"));
        // The VivaOS id decides over the project's name (a project renamed in VivaOS).
        assert!(p.cards["ST-0050"].is_tracker_item("ST-0050", "Financfy Renamed", Some("11")));
        assert!(!p.cards["ST-0050"].is_tracker_item("ST-0050", "Financfy", Some("22")));
        // A local task's number is never a tracker card's: TT ids stay their own.
        let local = p.create_card("Local", 0).unwrap();
        assert!(local.id.starts_with("TT-") && local.tracker.is_none());
    }

    #[test]
    fn cards_move_anywhere_and_keep_order() {
        let mut p = project();
        let a = p.create_card("  first   task ", 1).unwrap();
        assert_eq!(a.title, "first task");
        let b = p.create_card("second", 2).unwrap();
        p.add_destination("financfy-dev", Stage::Dev).unwrap();

        let (moved, from) = p.move_card(&b.id, WIP, None, 3).unwrap();
        assert_eq!(from, TODO, "new tasks come in on To do");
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
        o.tracker = Some(crate::model::Tracker { adapter: "vivaos".into(), code: "ST-1".into(), project: "p".into(), kind: Default::default(), id: None, fetched_at: None });
        let c = p.clone_card(&a.id, PLANNING, 5).unwrap();
        assert_ne!(c.id, a.id);
        assert_eq!((c.title.as_str(), c.cloned_from.as_deref(), c.stage), ("Invoice export", Some(a.id.as_str()), crate::model::CardStage::Planning));
        assert_eq!((c.instruction.as_deref(), c.template.as_deref(), c.prompt_ready), (Some("Keep the API."), Some("Story plan"), true));
        assert_eq!(c.models.get(&crate::model::AgentRole::Worker).map(String::as_str), Some("opus"));
        assert!(c.tracker.is_none() && c.workspace.is_none() && c.agents.is_empty() && c.review_rounds == 0);
        assert_eq!(p.cards[&c.id], c);
        // The original is on To do: the clone is planned already, so it goes on Planning.
        assert_eq!((p.cards[&c.id].home_board.as_str(), p.board(TODO).unwrap().card_ids.clone()), (PLANNING, vec![b.id.clone(), a.id.clone()]), "newest first");
        assert_eq!(p.board(PLANNING).unwrap().card_ids, vec![c.id.clone()]);
        // Cloning a card that is on Planning puts the clone right below it.
        p.move_card(&a.id, PLANNING, Some(0), 6).unwrap();
        p.move_card(&b.id, PLANNING, None, 6).unwrap();
        let d = p.clone_card(&a.id, PLANNING, 7).unwrap();
        assert_eq!(p.board(PLANNING).unwrap().card_ids, vec![b.id, a.id.clone(), d.id, c.id.clone()], "right below the original");
        assert!(p.clone_card("TT-NONE", PLANNING, 6).is_err());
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
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        });
        let e = p.move_card(&c.id, PLANNING, None, 3).unwrap_err();
        assert!(e.to_string().contains("Review"), "{e}");
        assert_eq!(p.cards[&c.id].home_board, WIP, "nothing moved");
        // Review and back are fine.
        p.move_card(&c.id, REVIEW, None, 4).unwrap();
        p.move_card(&c.id, WIP, None, 5).unwrap();
    }

    fn workspace() -> Workspace {
        Workspace {
            branch: "feature/task".into(),
            worktree: "/w".into(),
            origin: WorkspaceOrigin::Existing,
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        }
    }

    #[test]
    fn the_return_setting_decides_what_comes_back() {
        let mut p = project();
        let c = p.create_card("t", 1).unwrap();
        p.move_card(&c.id, WIP, None, 2).unwrap();
        p.card_mut(&c.id).unwrap().workspace = Some(workspace());
        assert!(p.move_card(&c.id, PLANNING, None, 3).is_err(), "as it starts");
        let set = |returns| BoardSetup { returns: Some(returns), ..Default::default() };
        p.set_board_setup(PLANNING, set(ReturnRule::Always)).unwrap();
        let (m, _) = p.move_card(&c.id, PLANNING, None, 4).unwrap();
        assert_eq!(m.stage, CardStage::Planning, "planned again, keeping its branch");
        p.set_board_setup(WIP, set(ReturnRule::NeverOnceLeft)).unwrap();
        let e = p.move_card(&c.id, WIP, None, 5).unwrap_err();
        assert!(e.to_string().contains("Return setting"), "{e}");
        // A card that never left it is free to be reordered there.
        let d = p.create_card("d", 6).unwrap();
        p.move_card(&d.id, WIP, None, 7).unwrap();
        p.move_card(&d.id, WIP, Some(0), 8).unwrap();
    }

    #[test]
    fn making_the_branch_moves_from_board_to_board() {
        let mut p = project();
        let set = |branch| BoardSetup { branch: Some(branch), ..Default::default() };
        p.set_board_setup(TODO, set(BranchNeed::MadeHere)).unwrap();
        p.set_board_setup(PLANNING, set(BranchNeed::NotNeeded)).unwrap();
        assert_eq!(p.board(TODO).unwrap().branch_need(), BranchNeed::MadeHere);
        assert!(p.set_board_setup(TODO, set(BranchNeed::Required)).is_ok(), "nothing before it makes one");
        p.set_board_setup(TODO, BoardSetup::default()).unwrap();
        p.set_board_setup(PLANNING, BoardSetup::default()).unwrap();
        assert!(p.set_board_setup(TODO, set(BranchNeed::Required)).unwrap_err().to_string().contains("can't come before"));
        assert!(p.set_board_setup(WIP, set(BranchNeed::NotNeeded)).is_err(), "the Worker works in a worktree");
        assert!(p.set_board_setup(PLANNING, set(BranchNeed::Required)).is_err());
        assert_eq!(p.stage_of(READY), Some(CardStage::WorkInProgress));
        assert_eq!(p.stage_of(PLANNING), Some(CardStage::Planning));
    }

    #[test]
    fn any_general_board_takes_a_new_name() {
        let mut p = project();
        p.rename_board(PLANNING, " Design ").unwrap();
        assert_eq!(p.board(PLANNING).unwrap().name, "Design");
        assert!(p.rename_board(WIP, "design").is_err() && p.rename_board(WIP, " ").is_err());
        p.add_destination("main", Stage::Production).unwrap();
        assert!(p.rename_board("dest:main", "x").is_err());
        let json = serde_json::to_string(&p.boards).unwrap();
        assert!(!json.contains("setup"), "a board nobody set up is written as before");
    }

    #[test]
    fn destination_boards_follow_stage_order() {
        let mut p = project();
        p.add_destination("production", Stage::Production).unwrap();
        p.add_destination("financfy", Stage::Staging).unwrap();
        p.add_destination("financfy-dev", Stage::Dev).unwrap();
        let names: Vec<&str> = p.boards.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["To do", "Planning", "Work in Progress", "Review", "Ready to merge", "financfy-dev", "financfy", "production"]);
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
        assert_eq!(names, ["To do", "Planning", "Work in Progress", "Review", "Ready to merge", "Code review", "QA", "develop"]);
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
    fn settings_with_a_bad_commit_tag_are_refused() {
        let mut p = project();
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
        assert_eq!(names, ["To do", "Planning", "Work in Progress", "Review", "Ready to merge"]);

        // A regular column called review becomes it, with its cards.
        let mut p = project();
        p.boards.retain(|b| b.id != REVIEW);
        let col = p.add_regular("review").unwrap();
        let c = p.create_card("x", 1).unwrap();
        p.move_card(&c.id, &col, None, 2).unwrap();
        p.reconcile();
        assert_eq!(p.boards.len(), 5);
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
        assert_eq!(names, ["To do", "Planning", "Work in Progress", "Review", "Ready to merge", "main"]);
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
        assert_eq!((p.cards[&c.id].home_board.as_str(), p.boards.len()), (READY, 5));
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
        assert_eq!(p.board(TODO).unwrap().card_ids, vec![a.id, b.id]);
    }

    #[test]
    fn agent_boards_follow_the_users_agents() {
        let mut p = project();
        let agents = vec![("Security".to_string(), "Security check".to_string(), "review".to_string()), ("Docs".to_string(), String::new(), "wip".to_string())];
        assert!(p.sync_agent_boards(&agents));
        assert!(!p.sync_agent_boards(&agents), "nothing changes the second time");
        let ids: Vec<&str> = p.boards.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["todo", "planning", "wip", "agent:docs", "review", "agent:security", "ready"]);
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

    #[test]
    fn new_tasks_come_in_on_to_do_and_are_planned_from_there() {
        let mut p = project();
        assert_eq!(p.boards[0].id, TODO);
        let a = p.create_card("a", 1).unwrap();
        assert_eq!((a.home_board.as_str(), a.stage), (TODO, CardStage::Planning));
        // To do has no agent; moving to Planning (where the Planner works) is free.
        assert_eq!(crate::model::AgentRole::of_kind(&BoardKind::Todo), None);
        let (m, from) = p.move_card(&a.id, PLANNING, None, 2).unwrap();
        assert_eq!((from.as_str(), m.stage), (TODO, CardStage::Planning));
        p.move_card(&a.id, TODO, None, 3).unwrap();
        // Once it has its branch, it can't go back to To do either.
        let c = p.card_mut(&a.id).unwrap();
        c.workspace = Some(Workspace {
            branch: "feature/a".into(),
            worktree: "/w".into(),
            origin: WorkspaceOrigin::Existing,
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        });
        p.move_card(&a.id, WIP, None, 4).unwrap();
        let e = p.move_card(&a.id, TODO, None, 5).unwrap_err();
        assert!(e.to_string().contains("To do"), "{e}");
        assert!(p.remove_board(TODO).is_err());
    }

    #[test]
    fn older_projects_get_a_to_do_column_in_front() {
        let mut p = project();
        let a = p.create_card("a", 1).unwrap();
        p.move_card(&a.id, PLANNING, None, 2).unwrap();
        p.boards.retain(|b| b.id != TODO);
        p.reconcile();
        let ids: Vec<&str> = p.boards.iter().map(|b| b.id.as_str()).collect();
        assert_eq!(ids, ["todo", "planning", "wip", "review", "ready"]);
        assert_eq!(p.cards[&a.id].home_board, PLANNING, "their tasks stay where they were");
        assert!(p.board(TODO).unwrap().card_ids.is_empty());
    }

    #[test]
    fn a_typed_task_number_is_checked_and_counted() {
        let mut p = project();
        let a = p.create_card_typed("bug-12", "a", 1).unwrap();
        assert_eq!(a.id, "BUG-12");
        let b = p.create_card_typed(" 45 ", "b", 2).unwrap();
        assert_eq!(b.id, "TT-45", "a bare number is a TT- number");
        assert_eq!(p.create_card("c", 3).unwrap().id, "TT-46", "TT-45 raised the count");
        assert!(p.create_card_typed("Bug-12", "d", 4).unwrap_err().to_string().contains("already on the board"));
        assert!(p.create_card_typed("BUG 12", "d", 4).is_err());
        p.delete_card("TT-46").unwrap();
        assert_eq!(p.create_card_typed("TT-3", "e", 5).unwrap().id, "TT-3");
        assert_eq!(p.last_task, 46, "a lower typed number keeps the count");
        assert_eq!(p.create_card("f", 6).unwrap().id, "TT-47");
    }

    #[test]
    fn find_tasks_matches_any_tag_and_bare_numbers() {
        let mut p = project();
        p.create_card("a", 1).unwrap();
        p.create_card("b", 2).unwrap();
        p.create_card_typed("tk-0084", "c", 3).unwrap();
        p.cards.get_mut("TT-2").unwrap().aliases.push("OLD-9".into());
        assert_eq!(p.find_tasks("3").len(), 0);
        assert_eq!(p.find_tasks("2")[0].id, "TT-2", "a bare number is TT-n");
        assert_eq!(p.find_tasks("tt-1")[0].id, "TT-1", "case is ignored");
        assert_eq!(p.find_tasks("old-9")[0].id, "TT-2", "an alias is a tag");
        assert_eq!(p.find_tasks(" TK-0084 ")[0].id, "TK-0084");
        assert!(p.find_tasks("").is_empty());
        let c = p.find_tasks("TT-1")[0].clone();
        assert_eq!(p.board_name(&c), p.board(&c.home_board).unwrap().name);
    }

    #[test]
    fn typed_task_numbers_read_as_the_plan_says() {
        assert_eq!(typed_task_id(""), Ok(None));
        assert_eq!(typed_task_id("45"), Ok(Some("TT-45".into())));
        assert_eq!(typed_task_id("tk-0123"), Ok(Some("TK-0123".into())));
        assert!(typed_task_id("0").is_err());
        assert!(typed_task_id("123456").is_err());
        assert!(typed_task_id("a_b").is_err());
        assert!(typed_task_id("-12").is_err());
    }

    #[test]
    fn task_numbers_count_up_and_are_never_reused() {
        let mut p = project();
        let a = p.create_card("a", 1).unwrap();
        let b = p.create_card("b", 2).unwrap();
        assert_eq!((a.id.as_str(), b.id.as_str()), ("TT-1", "TT-2"));
        p.delete_card(&b.id).unwrap();
        let c = p.create_card("c", 3).unwrap();
        assert_eq!(c.id, "TT-3", "a deleted number isn't given out again: its commits are tagged with it");
    }

    #[test]
    fn a_task_heads_only_to_a_branch_column() {
        let mut p = project();
        let a = p.create_card("a", 1).unwrap();
        assert!(p.set_target(&a.id, Some("develop")).is_err(), "no such column yet");
        p.add_destination("develop", Stage::Dev).unwrap();
        assert_eq!(p.set_target(&a.id, Some(" develop ")).unwrap().target.as_deref(), Some("develop"));
        assert_eq!(p.set_target(&a.id, Some("")).unwrap().target, None, "empty clears it");
        assert!(p.set_has_story(&a.id, true).unwrap().has_story);
    }
}

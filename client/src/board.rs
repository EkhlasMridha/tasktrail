//! A front end's copy of the open project, kept up to date from daemon messages, and the
//! view model the board screen draws.

use std::collections::{BTreeSet, HashMap, HashSet};

use tasktrail_proto::{Board, BoardKind, CardId, CardMeta, ProjectMeta, ProjectView};

#[derive(Debug, Clone)]
pub struct ProjectModel {
    pub meta: ProjectMeta,
    pub boards: Vec<Board>,
    pub cards: HashMap<CardId, CardMeta>,
    /// Each card's lower-cased title and tags, made once when the card comes, so typing a
    /// filter checks prepared text instead of lower-casing every card per letter (PLAN-34
    /// 34.3.1 step 6). Kept by [`ProjectModel::put_card`] and [`ProjectModel::remove_card`].
    search: HashMap<CardId, String>,
    /// The cards in each worktree folder ([`CardMeta::shared_worktree_key`]), kept the same way.
    folders: HashMap<String, BTreeSet<CardId>>,
}

/// Two or more cards that work in one worktree.
#[derive(Debug, Clone, Copy)]
pub struct SharedGroup<'a> {
    pub key: &'a str,
    /// `07` of `WT-07`.
    pub number: u32,
    pub cards: &'a BTreeSet<CardId>,
}

impl SharedGroup<'_> {
    pub fn label(&self) -> String {
        format!("WT-{:02}", self.number)
    }

    /// A glyph for each digit of the label, so groups differ without colour too.
    pub fn pattern(&self) -> String {
        const GLYPHS: [char; 10] = [':', '+', '=', '~', '*', '#', '^', '/', '%', '|'];
        format!("{:02}", self.number).bytes().map(|d| GLYPHS[usize::from(d - b'0')]).collect()
    }
}

/// What a column is: it decides what moving a card there does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    /// Where tasks come in, before they are planned.
    Todo,
    Planning,
    WorkInProgress,
    /// The Worker finished; the Reviewer (or the user) reviews the work.
    Review,
    /// The Reviewer approved it; it waits for the user to merge it.
    ReadyToMerge,
    /// One of the user's own agents works on it (PLAN.md, 23.7 phase 6).
    Agent,
    /// Named by the user; only holds cards.
    Regular,
    /// A branch cards merge into.
    Destination,
}

/// One column of the board screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub board_id: String,
    pub name: String,
    pub kind: ColumnKind,
    /// "dev", "staging", ... for destination boards.
    pub stage: Option<&'static str>,
    pub cards: Vec<CardRow>,
    /// Cards on the board before filtering.
    pub total: usize,
    /// Drawn as a thin strip; its cards can't be selected until it opens again.
    pub minimized: bool,
    /// Cards on their way to this column (VivaOS cards being loaded): drawn as tiles
    /// after the cards, not selectable.
    pub pending: Vec<PendingTile>,
    /// A warning for the column title: too many plans wait on Planning.
    pub warn: Option<String>,
}

/// A card still loading, shown as a tile until it arrives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingTile {
    /// The VivaOS code being imported, or the `request` id of a new task.
    pub code: String,
    pub title: String,
    pub kind: PendingKind,
}

/// Why a tile waits (PLAN-29, 29.5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PendingKind {
    /// A VivaOS card being read (`i`).
    #[default]
    Import,
    /// A new task (`n`) waiting on vivasync's work log for its id.
    New,
}

impl PendingTile {
    pub fn import(code: impl Into<String>, title: impl Into<String>) -> Self {
        PendingTile { code: code.into(), title: title.into(), kind: PendingKind::Import }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardRow {
    pub id: CardId,
    /// What to show: the tracker's code, else the id.
    pub code: String,
    pub title: String,
    /// The task has a workspace, on this port.
    pub workspace: bool,
    pub port: Option<u32>,
    /// Its dev server runs (filled in by the app, which knows the sessions).
    pub running: bool,
    /// The card's agent to show: live if one runs, else the last one saved.
    pub agent: Option<(tasktrail_proto::AgentRole, tasktrail_proto::AgentStatus)>,
    /// The CLI of that agent (PLAN.md, section 19).
    pub provider: Option<tasktrail_proto::Provider>,
    /// One of its agents runs now: the tile offers to stop it (filled in by the app).
    pub live: bool,
    /// On a destination board: the card's placement in that branch.
    pub placement: Option<tasktrail_proto::Placement>,
    /// The card lives on another board and is only placed here.
    pub placed_only: bool,
    /// The task's branch, once it has a workspace.
    pub branch: Option<String>,
    /// The branch it was made from (or, for an existing branch, its fork point's).
    pub source: Option<String>,
    /// It is a tracker issue (not a task).
    pub issue: bool,
    /// It is a clone of this card (its code): the same task on another branch.
    pub clone_of: Option<String>,
    /// Its tracker project (VivaOS's `Financfy`), shown as `P: Financfy` on a line of its
    /// own on every tile, so a mixed batch can be told apart (PLAN-29 29.2, PLAN-38).
    pub tracker_project: Option<String>,
    /// The card has a saved prompt (instruction or template).
    pub prompt: bool,
    /// Its prompt is ready: saved with a template, and the card has a story (PLAN.md,
    /// section 20).
    pub ready: bool,
    /// The card has no story: the Planner works from its title alone.
    pub no_story: bool,
    /// The branch it is heading to (`develop`): `→ develop` on the tile.
    pub target: Option<String>,
    /// Something the front end is doing for this card right now ("starting the Planner").
    pub busy: Option<String>,
    /// What its live agent did last ("Edit src/main.rs").
    pub activity: Option<String>,
    /// The last checks in its worktree, with the size of the change.
    pub checks: Option<tasktrail_proto::Checks>,
    /// Its worktree folder is gone.
    pub missing: bool,
    /// Which of its Workers start first when they wait for a slot (PLAN.md, section 22).
    pub priority: tasktrail_proto::Priority,
    /// Its agent waits for a free slot, at this place in the queue (filled in by the app).
    pub queued: Option<u32>,
    pub queued_role: Option<tasktrail_proto::AgentRole>,
    /// Why it waits for the user where it is (an agent asked, or may not move it on).
    pub waits: Option<String>,
    /// The agent it was given is done and left a report.
    pub report: bool,
    /// Changes to cards its agent proposes, for the user to look at.
    pub changes: u32,
    /// Its parts and what it needs first: "2/5 parts done · needs TT-3".
    pub links: Option<String>,
    /// The card it is a part of: its code and title. Not the cards that share its worktree.
    pub part_of: Option<(String, String)>,
    /// It has parts of its own.
    pub has_parts: bool,
    /// Its Commit & log run, while it runs: what it is doing (filled in by the app).
    pub committing: Option<tasktrail_proto::AgentStatus>,
    /// Sent back by the Reviewer: this round, of at most that many (PLAN-29, 29.9).
    pub round: Option<(u32, u32)>,
    /// Ready to merge, but not reviewed, or changed since.
    pub unreviewed: Option<&'static str>,
    /// Its worktree is open in this editor now ("VS Code", PLAN-29, 29.7 C).
    pub editor: Option<String>,
}

impl ColumnKind {
    /// Work in Progress, Review or Ready to merge: its cards work in their worktrees.
    pub fn is_work(self) -> bool {
        matches!(self, ColumnKind::WorkInProgress | ColumnKind::Review | ColumnKind::ReadyToMerge | ColumnKind::Agent)
    }
}

impl ProjectModel {
    pub fn new(view: ProjectView) -> Self {
        let cards: HashMap<CardId, CardMeta> = view.cards.into_iter().map(|c| (c.id.clone(), c)).collect();
        let search = cards.values().map(|c| (c.id.clone(), search_text(c))).collect();
        let mut folders: HashMap<String, BTreeSet<CardId>> = HashMap::new();
        for c in cards.values() {
            if let Some(key) = c.shared_worktree_key() {
                folders.entry(key).or_default().insert(c.id.clone());
            }
        }
        ProjectModel { meta: view.meta, boards: view.boards, cards, search, folders }
    }

    /// The group of a folder, while two or more cards are in it and it has its number.
    pub fn group(&self, key: &str) -> Option<SharedGroup<'_>> {
        let (key, cards) = self.folders.get_key_value(key).filter(|(_, c)| c.len() > 1)?;
        Some(SharedGroup { key, number: *self.meta.worktree_tags.by_path.get(key)?, cards })
    }

    pub fn group_of(&self, card: &str) -> Option<SharedGroup<'_>> {
        self.group(&self.cards.get(card)?.shared_worktree_key()?)
    }

    /// A group's cards as the board orders them: by column, then by place in it.
    pub fn group_members(&self, key: &str) -> Vec<&CardMeta> {
        let Some(group) = self.group(key) else { return Vec::new() };
        let mut out: Vec<&CardMeta> = group.cards.iter().filter_map(|id| self.cards.get(id)).collect();
        out.sort_by_cached_key(|c| {
            let column = self.boards.iter().position(|b| b.id == c.home_board);
            let row = column.and_then(|i| self.boards[i].card_ids.iter().position(|id| *id == c.id));
            (column, row, c.id.clone())
        });
        out
    }

    fn leave_folder(&mut self, card: &CardMeta) {
        let Some(key) = card.shared_worktree_key() else { return };
        if let Some(set) = self.folders.get_mut(&key) {
            set.remove(&card.id);
            if set.is_empty() {
                self.folders.remove(&key);
            }
        }
    }

    /// A card came or changed; the card it replaced, if any.
    pub fn put_card(&mut self, card: CardMeta) -> Option<CardMeta> {
        self.search.insert(card.id.clone(), search_text(&card));
        let (id, key) = (card.id.clone(), card.shared_worktree_key());
        let old = self.cards.insert(id.clone(), card);
        if old.as_ref().and_then(|o| o.shared_worktree_key()) != key {
            if let Some(o) = &old {
                self.leave_folder(o);
            }
            if let Some(key) = key {
                self.folders.entry(key).or_default().insert(id);
            }
        }
        old
    }

    pub fn remove_card(&mut self, id: &str) -> Option<CardMeta> {
        self.search.remove(id);
        let old = self.cards.remove(id);
        if let Some(o) = &old {
            self.leave_folder(o);
        }
        old
    }

    /// Whether the filter keeps the card, from its prepared text.
    pub fn keeps(&self, filter: &Filter, c: &CardMeta) -> bool {
        match self.search.get(&c.id) {
            Some(text) => filter.keeps_text(c, text),
            None => filter.keeps(c),
        }
    }

    /// The rows of one card as the columns show it, by column index: the card's own board,
    /// and the destination boards it is placed in. For updating a built view in place
    /// (PLAN-34 34.3.1 step 5).
    pub fn row_of(&self, card: &CardMeta, board: &Board) -> CardRow {
        let branch = match &board.kind {
            BoardKind::Destination { branch, .. } => Some(branch.as_str()),
            _ => None,
        };
        let placed_only = branch.is_some() && !board.card_ids.iter().any(|id| *id == card.id);
        self.make_row(card, branch, placed_only)
    }

    /// Planning's warning when more plans wait for approval than the project's limit.
    pub fn too_many_plans(&self, board: &tasktrail_proto::Board) -> Option<String> {
        let limit = self.meta.settings.planning_limit as usize;
        if limit == 0 || board.kind != BoardKind::Planning {
            return None;
        }
        let waiting = board
            .card_ids
            .iter()
            .filter_map(|id| self.cards.get(id))
            .filter(|c| c.waits.as_deref().is_some_and(|w| w.starts_with(tasktrail_core::model::PLAN_READY)))
            .count();
        (waiting > limit).then(|| format!("{waiting} plans wait for you"))
    }

    /// Whether a linked card is done: on a branch column, or archived.
    pub fn is_done(&self, id: &str) -> bool {
        let Some(c) = self.cards.get(id) else { return true };
        self.boards.iter().any(|b| b.id == c.home_board && matches!(b.kind, BoardKind::Destination { .. }))
    }

    fn make_row(&self, c: &CardMeta, branch: Option<&str>, placed_only: bool) -> CardRow {
        CardRow {
            id: c.id.clone(),
            code: c.code().to_string(),
            title: c.title.clone(),
            workspace: c.workspace.is_some(),
            port: c.workspace.as_ref().and_then(|w| w.port),
            running: false,
            agent: c.agents.last().map(|a| (a.role, a.status.clone())),
            provider: c.agents.last().map(|a| a.provider),
            live: false,
            placement: branch.and_then(|br| c.placement(br).cloned()),
            placed_only,
            branch: c.workspace.as_ref().map(|w| w.branch.clone()),
            // A source the same as the branch says nothing: the tile shows B: only.
            source: c.workspace.as_ref().and_then(|w| match &w.origin {
                tasktrail_proto::WorkspaceOrigin::NewFromSource { source } => Some(source.clone()),
                tasktrail_proto::WorkspaceOrigin::Existing => w.fork_point.as_ref().map(|f| f.branch.clone()),
            }.filter(|s| *s != w.branch)),
            issue: c.tracker.as_ref().is_some_and(|t| t.kind == tasktrail_proto::TaskKind::Issue),
            clone_of: c.cloned_from.as_ref().map(|f| self.cards.get(f).map(|o| o.code().to_string()).unwrap_or_else(|| f.clone())),
            tracker_project: c.tracker.as_ref().map(|t| t.project.trim().to_string()).filter(|p| !p.is_empty()),
            prompt: c.template.is_some() || c.instruction.as_deref().is_some_and(|b| !b.trim().is_empty()),
            ready: c.prompt_ready,
            no_story: !c.has_story,
            target: c.target.clone(),
            busy: None,
            activity: None,
            checks: c.checks.clone(),
            missing: c.workspace.as_ref().is_some_and(|w| w.missing),
            priority: c.priority,
            queued: None,
            queued_role: None,
            waits: c.waits.clone(),
            report: c.guest_here().is_some_and(|g| g.done && g.report),
            changes: c.changes,
            links: tasktrail_core::cardwork::links_line(c, |id| self.is_done(id)),
            part_of: c.parent.as_ref().map(|p| self.cards.get(p).map_or_else(|| (p.clone(), String::new()), |o| (o.code().to_string(), o.title.clone()))),
            has_parts: !c.parts.is_empty(),
            committing: None,
            round: (c.review_rounds > 0).then(|| (c.review_rounds, self.meta.settings.review_rounds + c.extra_rounds)),
            unreviewed: tasktrail_core::review::warning(c),
            editor: c.editor.as_ref().map(|e| e.editor.clone()),
        }
    }

    /// The columns to draw, with `filter` applied (see [`Filter`]).
    pub fn columns(&self, filter: &str) -> Vec<Column> {
        let filter = Filter::parse(filter);
        self.boards
            .iter()
            .map(|b| {
                let branch = match &b.kind {
                    BoardKind::Destination { branch, .. } => Some(branch.as_str()),
                    _ => None,
                };
                // A destination board lists the cards living there, then the cards placed
                // in its branch that live elsewhere (PLAN.md, 6.1 #4).
                let mut ids: Vec<&CardId> = b.card_ids.iter().collect();
                // The board's own cards as a set, built once: asking the list per card made
                // a build quadratic (PLAN-34 34.3.1 step 1). Only destination boards ask.
                let own: HashSet<&str> = if branch.is_some() { b.card_ids.iter().map(String::as_str).collect() } else { HashSet::new() };
                if let Some(branch) = branch {
                    let mut placed: Vec<&CardMeta> = self
                        .cards
                        .values()
                        .filter(|c| c.placement(branch).is_some() && !own.contains(c.id.as_str()))
                        .collect();
                    // Newest placement first, as on every column.
                    placed.sort_by_key(|c| std::cmp::Reverse((c.placement(branch).map(|p| p.at), c.id.clone())));
                    ids.extend(placed.into_iter().map(|c| &c.id));
                }
                let total = ids.len();
                let cards = ids
                    .into_iter()
                    .filter_map(|id| self.cards.get(id))
                    .filter(|c| self.keeps(&filter, c))
                    .map(|c| self.make_row(c, branch, branch.is_some() && !own.contains(c.id.as_str())))
                    .collect();
                Column {
                    board_id: b.id.clone(),
                    name: b.name.clone(),
                    kind: match &b.kind {
                        BoardKind::Todo => ColumnKind::Todo,
                        BoardKind::Planning => ColumnKind::Planning,
                        BoardKind::WorkInProgress => ColumnKind::WorkInProgress,
                        BoardKind::Review => ColumnKind::Review,
                        BoardKind::ReadyToMerge => ColumnKind::ReadyToMerge,
                        BoardKind::Regular => ColumnKind::Regular,
                        BoardKind::Agent { .. } => ColumnKind::Agent,
                        BoardKind::Destination { .. } => ColumnKind::Destination,
                    },
                    stage: match &b.kind {
                        BoardKind::Destination { stage, .. } => Some(stage.label()),
                        _ => None,
                    },
                    cards,
                    total,
                    minimized: b.minimized,
                    pending: Vec::new(),
                    warn: self.too_many_plans(b),
                }
            })
            .collect()
    }
}

/// A card's title, then each of its tags, lower-cased, one per line: what a filter's words
/// are looked for in.
fn search_text(c: &CardMeta) -> String {
    let mut parts = vec![c.title.to_lowercase()];
    parts.extend(c.tags().iter().map(|t| t.to_lowercase()));
    parts.join("\n")
}

/// The board filter: words match a card's id or title (any case); `in:<branch>` keeps
/// cards whose work is in that branch, `-in:<branch>` (or `!in:`) cards whose work isn't
/// yet (PLAN.md, Step 7: "in dev but not yet in main").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub text: String,
    pub inside: Vec<String>,
    pub outside: Vec<String>,
}

impl Filter {
    pub fn parse(s: &str) -> Filter {
        let mut f = Filter::default();
        let mut words = Vec::new();
        for token in s.split_whitespace() {
            if let Some(b) = token.strip_prefix("in:").filter(|b| !b.is_empty()) {
                f.inside.push(b.to_string());
            } else if let Some(b) = token.strip_prefix("-in:").or_else(|| token.strip_prefix("!in:")).filter(|b| !b.is_empty()) {
                f.outside.push(b.to_string());
            } else {
                words.push(token.to_lowercase());
            }
        }
        f.text = words.join(" ");
        f
    }

    /// As [`Filter::keeps`], with the card's lower-cased title and tags already made
    /// (`search_text`).
    pub fn keeps_text(&self, c: &CardMeta, text: &str) -> bool {
        let is_in = |b: &String| c.placement(b).is_some_and(|p| p.state.is_in());
        (self.text.is_empty() || text.split('\n').any(|part| part.contains(&self.text))) && self.inside.iter().all(is_in) && !self.outside.iter().any(is_in)
    }

    pub fn keeps(&self, c: &CardMeta) -> bool {
        let is_in = |b: &String| c.placement(b).is_some_and(|p| p.state.is_in());
        (self.text.is_empty() || c.title.to_lowercase().contains(&self.text) || c.tags().iter().any(|t| t.to_lowercase().contains(&self.text)))
            && self.inside.iter().all(is_in)
            && !self.outside.iter().any(is_in)
    }
}

/// A board of `cards` cards for tests and the board view's bench (PLAN-34 34.5): a third
/// on Work in Progress, the rest on To do, and a `financfy-dev` destination.
#[doc(hidden)]
pub mod fixtures {
    use super::*;
    use tasktrail_core::project::ProjectState;

    pub fn sample(cards: usize) -> ProjectModel {
        let mut p = ProjectState::new(ProjectMeta {
            id: "p".into(),
            name: "p".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        p.add_destination("financfy-dev", tasktrail_proto::Stage::Dev).unwrap();
        for i in 0..cards {
            let c = p.create_card_with_id(&format!("TT-{}", i + 1), &format!("Task number {i}"), i as u64, None).unwrap();
            if i % 3 == 1 {
                p.move_card(&c.id, "wip", None, 0).unwrap();
            }
        }
        ProjectModel::new(ProjectView {
            meta: p.meta.clone(),
            boards: p.boards.clone(),
            cards: p.cards.values().cloned().collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn sample(cards: usize) -> ProjectModel {
        super::fixtures::sample(cards)
    }

    #[test]
    fn columns_and_filter() {
        let m = sample(6);
        let cols = m.columns("");
        assert_eq!(cols.len(), 6);
        // New tasks come in on To do; Planning is empty until one is planned.
        assert_eq!((cols[0].kind, cols[1].kind), (ColumnKind::Todo, ColumnKind::Planning));
        assert_eq!(cols[0].cards.len() + cols[2].cards.len(), 6);
        assert!(cols[1].cards.is_empty());
        assert_eq!((cols[3].kind, cols[4].kind, cols[5].stage), (ColumnKind::Review, ColumnKind::ReadyToMerge, Some("dev")));
        let cols = m.columns("NUMBER 4");
        assert_eq!(cols.iter().map(|c| c.cards.len()).sum::<usize>(), 1);
        assert_eq!(cols[0].total, 4);
    }

    #[test]
    fn filters_by_branch() {
        use tasktrail_proto::{Placement, PlacementState};
        let mut m = sample(3);
        let mut ids: Vec<CardId> = m.cards.keys().cloned().collect();
        ids.sort();
        let place = |c: &mut CardMeta, branch: &str, state| {
            c.placements.push(Placement { branch: branch.into(), state, at: 1, merge_worktree: None, base: None, newer_commits: false, picked: None })
        };
        place(m.cards.get_mut(&ids[0]).unwrap(), "dev", PlacementState::Merged { commit: "a".into() });
        place(m.cards.get_mut(&ids[1]).unwrap(), "dev", PlacementState::Pushed { commit: "b".into() });
        place(m.cards.get_mut(&ids[1]).unwrap(), "main", PlacementState::Found);
        place(m.cards.get_mut(&ids[2]).unwrap(), "dev", PlacementState::Conflicts { count: 1 });
        let kept = |f: &str| {
            let mut v: Vec<CardId> = m.cards.values().filter(|c| Filter::parse(f).keeps(c)).map(|c| c.id.clone()).collect();
            v.sort();
            v
        };
        assert_eq!(kept("in:dev"), ids[..2]);
        assert_eq!(kept("in:dev -in:main"), ids[..1], "waiting for main");
        assert_eq!(kept("!in:dev"), ids[2..], "an open merge isn't in yet");
        let word = m.cards[&ids[1]].title.to_lowercase();
        assert_eq!(kept(&format!("in:dev {word}")), [ids[1].clone()], "words and branches together");
        assert_eq!(Filter::parse("Task in:dev").text, "task");
    }

    /// PLAN.md, section 2: a project with 1,000 cards is no slower to use than one with 10.
    #[test]
    fn a_thousand_cards_build_quickly() {
        let m = sample(1000);
        let t = std::time::Instant::now();
        for _ in 0..10 {
            std::hint::black_box(m.columns(""));
        }
        let per_frame = t.elapsed() / 10;
        // Debug build; release is several times faster. A frame is 16 ms.
        assert!(per_frame.as_millis() < 16, "board view for 1,000 cards took {per_frame:?}");
    }
}

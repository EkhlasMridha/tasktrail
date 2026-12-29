//! Projects, boards and cards (PLAN.md, data model). Plain data, shared by the daemon and
//! the front ends through `proto`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub type ProjectId = String;
pub type BoardId = String;
pub type CardId = String;

pub const TODO: &str = "todo";
/// What a Planning card waits with once its plan is written, until the user approves it.
pub const PLAN_READY: &str = "plan ready";
pub const PLANNING: &str = "planning";
pub const WIP: &str = "wip";
pub const REVIEW: &str = "review";
pub const READY: &str = "ready";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMeta {
    pub id: ProjectId,
    pub name: String,
    /// The primary checkout.
    pub repo_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub created_at: u64,
    #[serde(default)]
    pub settings: crate::settings::ProjectSettings,
    /// The branch prefix picked last, offered first next time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prefix: Option<String>,
    /// The source branch picked last for a new branch, offered first (and used by quick start).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_source: Option<String>,
    /// The environment picked last for a new branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_env: Option<String>,
    /// The numbers of the shared worktrees (`WT-07`).
    #[serde(default, skip_serializing_if = "WorktreeTags::is_empty")]
    pub worktree_tags: WorktreeTags,
}

/// A number for each worktree folder cards have shared. Kept when the group goes, so a
/// folder never changes its number and a number is never given twice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorktreeTags {
    /// The last number given.
    pub last: u32,
    /// By [`path_key`] of the folder.
    pub by_path: std::collections::BTreeMap<String, u32>,
}

impl WorktreeTags {
    pub fn is_empty(&self) -> bool {
        self.last == 0
    }

    /// Gives the folder the next number, unless it has one; whether it did.
    pub fn assign(&mut self, key: &str) -> bool {
        if self.by_path.contains_key(key) {
            return false;
        }
        self.last += 1;
        self.by_path.insert(key.to_string(), self.last);
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BoardKind {
    /// Where tasks come in, made by hand or imported, before anyone plans them. No agent
    /// works here; a task still counts as being at the planning stage.
    Todo,
    Planning,
    WorkInProgress,
    /// After Work in Progress: the Worker finished and the work waits for the user to look
    /// at it. The card keeps its worktree, port and Worker; it is still being worked on, so
    /// its stage stays Work in Progress.
    Review,
    /// After Review: the Reviewer approved the work, and it waits for the user to merge it
    /// (dropped on a destination branch column). The card keeps its worktree.
    ReadyToMerge,
    /// A column the user named, for their own workflow (Review, QA, ...). Moving a card
    /// here does nothing else: the card keeps its stage, worktree and agents.
    Regular,
    /// A board the user added for an agent of their own (PLAN.md, 23.7 phase 6), named in
    /// the rules (`[[agent]]`). It sits after Work in Progress or after Review (`after`),
    /// and the card keeps its worktree there, as on Review.
    Agent { role: String, after: String },
    Destination { branch: String, stage: Stage },
}

/// What a destination branch is, for the progress line on cards (PLAN.md, Step 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Dev,
    Staging,
    Production,
    Other,
}

impl Stage {
    pub fn parse(s: &str) -> Option<Stage> {
        match s.to_ascii_lowercase().as_str() {
            "dev" | "development" => Some(Stage::Dev),
            "staging" | "stage" => Some(Stage::Staging),
            "production" | "prod" => Some(Stage::Production),
            "other" => Some(Stage::Other),
            _ => None,
        }
    }

    /// The stage a branch most likely is, from the words in its name: `financfy-dev` is
    /// dev, `uat` staging, `main` production; anything else is other.
    pub fn guess(branch: &str) -> Stage {
        let lower = branch.to_lowercase();
        let words: Vec<&str> = lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
        let has = |names: &[&str]| words.iter().any(|w| names.contains(w));
        if has(&["dev", "develop", "development"]) {
            Stage::Dev
        } else if has(&["staging", "stage", "uat", "qa", "test", "preprod", "release"]) {
            Stage::Staging
        } else if has(&["main", "master", "prod", "production", "live"]) {
            Stage::Production
        } else {
            Stage::Other
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Stage::Dev => "dev",
            Stage::Staging => "staging",
            Stage::Production => "production",
            Stage::Other => "other",
        }
    }
}

/// One board is one column on screen (PLAN.md, Step 9), in this order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    pub id: BoardId,
    pub name: String,
    #[serde(flatten)]
    pub kind: BoardKind,
    /// Cards whose home is this board, top to bottom.
    pub card_ids: Vec<CardId>,
    /// Shown as a thin strip with its name written down it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub minimized: bool,
    /// What the user set on this board instead of what its kind starts with (PLAN-47).
    #[serde(default, skip_serializing_if = "BoardSetup::is_unset")]
    pub setup: BoardSetup,
}

/// A board's own settings (PLAN-47). `None`: as a board of its kind starts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardSetup {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<BranchNeed>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub returns: Option<ReturnRule>,
    /// The column's own restrictions, beside its agent's rules. `None`: what it starts
    /// with (`board_rules::starting`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rules: Option<Box<crate::rules::RoleRules>>,
    /// Who does this column's job, instead of the agent of its kind: the same job, with
    /// that agent's model, rules and conversation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl BoardSetup {
    pub fn is_unset(&self) -> bool {
        *self == BoardSetup::default()
    }
}

/// What a board does about a card's branch and worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchNeed {
    NotNeeded,
    /// A card without one gets it here: before the board's agent starts, or on arrival.
    MadeHere,
    /// A card moves in only once it has one.
    Required,
}

impl BranchNeed {
    pub const ALL: [BranchNeed; 3] = [BranchNeed::NotNeeded, BranchNeed::MadeHere, BranchNeed::Required];

    pub fn label(self) -> &'static str {
        match self {
            BranchNeed::NotNeeded => "not needed",
            BranchNeed::MadeHere => "made here",
            BranchNeed::Required => "required",
        }
    }
}

/// Whether a card that left a board can come back to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReturnRule {
    Always,
    NotOnceBranched,
    NeverOnceLeft,
}

impl ReturnRule {
    pub const ALL: [ReturnRule; 3] = [ReturnRule::Always, ReturnRule::NotOnceBranched, ReturnRule::NeverOnceLeft];

    pub fn label(self) -> &'static str {
        match self {
            ReturnRule::Always => "always",
            ReturnRule::NotOnceBranched => "not once it has a branch",
            ReturnRule::NeverOnceLeft => "never once it has left",
        }
    }
}

impl BoardKind {
    /// Agents work in the task's worktree on this board (Work in Progress, Review, the
    /// user's agent boards): a board event may not take the worktree away there (PLAN.md 26).
    pub fn agents_work_in_worktree(&self) -> bool {
        matches!(self, BoardKind::WorkInProgress | BoardKind::Review | BoardKind::Agent { .. })
    }

    /// Work in Progress, Review, an agent board or Ready to merge: the task works in its
    /// worktree there.
    pub fn is_work(&self) -> bool {
        matches!(self, BoardKind::WorkInProgress | BoardKind::Review | BoardKind::ReadyToMerge | BoardKind::Agent { .. })
    }

    /// No agent works here by itself, so the user can give its cards one of theirs
    /// (PLAN.md, 45).
    pub fn takes_guests(&self) -> bool {
        matches!(self, BoardKind::Todo | BoardKind::ReadyToMerge | BoardKind::Regular | BoardKind::Destination { .. })
    }
}

/// One of the user's agents, given to a card on a board that has no agent of its own
/// (PLAN.md, 45): it works on the card there, and the card stays.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Guest {
    pub role: AgentRole,
    /// The board it was given the card on: elsewhere it doesn't work.
    pub board: BoardId,
    /// What the user wrote for this run.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// It is the board's agent and started as the card arrived.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub arrived: bool,
    /// It said it is done.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub done: bool,
    /// It sent a report.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub report: bool,
    /// It only reads the code there, so it takes no turn in a shared worktree.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reads_only: bool,
}

impl Board {
    pub fn destination_id(branch: &str) -> BoardId {
        format!("dest:{branch}")
    }

    /// The agent that works here.
    pub fn agent(&self) -> Option<AgentRole> {
        let job = self.job()?;
        Some(self.setup.agent.as_deref().map_or(job, AgentRole::custom))
    }

    /// What is done here: the Planner's, the Worker's or the Reviewer's job, or an agent
    /// column's own. It goes with the column, whoever does it.
    pub fn job(&self) -> Option<AgentRole> {
        AgentRole::of_kind(&self.kind)
    }

    /// Whether another agent can be given this column's job.
    pub fn takes_agent(&self) -> bool {
        matches!(self.kind, BoardKind::Planning | BoardKind::WorkInProgress | BoardKind::Review)
    }

    pub fn branch_need(&self) -> BranchNeed {
        self.setup.branch.unwrap_or(match self.kind {
            BoardKind::Planning => BranchNeed::MadeHere,
            _ if self.kind.is_work() => BranchNeed::Required,
            _ => BranchNeed::NotNeeded,
        })
    }

    pub fn returns(&self) -> ReturnRule {
        self.setup.returns.unwrap_or(match self.kind {
            BoardKind::Todo | BoardKind::Planning => ReturnRule::NotOnceBranched,
            _ => ReturnRule::Always,
        })
    }

    /// Why this card can't be moved onto the board, by its Return setting.
    pub fn return_refusal(&self, card: &CardMeta) -> Option<String> {
        if card.home_board == self.id {
            return None;
        }
        let code = card.code();
        match self.returns() {
            ReturnRule::NotOnceBranched if card.workspace.is_some() => {
                Some(format!("{code} has its branch: it can't go back to {}; move it to Review instead", self.name))
            }
            ReturnRule::NeverOnceLeft if card.left_boards.contains(&self.id) => {
                Some(format!("{code} has left {name}: it can't come back ({name}'s Return setting)", name = self.name))
            }
            _ => None,
        }
    }

    /// Why this board can't have that Branch setting.
    pub fn branch_problem(&self, need: BranchNeed) -> Option<String> {
        let name = &self.name;
        match (&self.kind, need) {
            (BoardKind::Destination { .. }, _) => Some(format!("{name} is a branch column: cards are merged into it")),
            (BoardKind::Planning, BranchNeed::Required) => Some(format!("{name}'s Planner works on cards that aren't in progress yet: its branch is made here or not needed")),
            (BoardKind::WorkInProgress | BoardKind::Review | BoardKind::Agent { .. }, BranchNeed::NotNeeded | BranchNeed::MadeHere) => {
                Some(format!("{name}'s agent works in the card's worktree: it needs the branch first"))
            }
            _ => None,
        }
    }

    /// `col:<name in lowercase, dashes for spaces>`.
    pub fn regular_id(name: &str) -> BoardId {
        let slug: String = name
            .trim()
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect();
        format!("col:{}", slug.trim_matches('-'))
    }

    /// `agent:<the agent's name in lowercase, dashes for spaces>`.
    pub fn agent_id(name: &str) -> BoardId {
        let slug: String = name
            .trim()
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '-' })
            .collect();
        format!("agent:{}", slug.trim_matches('-'))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardStage {
    #[default]
    Planning,
    WorkInProgress,
    Merged,
}

impl CardStage {
    /// The stage a card on this board is at; `None` for a regular column, where a card
    /// keeps the stage it had.
    pub fn of(kind: &BoardKind) -> Option<CardStage> {
        match kind {
            BoardKind::Todo | BoardKind::Planning => Some(CardStage::Planning),
            BoardKind::WorkInProgress | BoardKind::Review | BoardKind::ReadyToMerge | BoardKind::Agent { .. } => Some(CardStage::WorkInProgress),
            BoardKind::Regular => None,
            BoardKind::Destination { .. } => Some(CardStage::Merged),
        }
    }
}

/// What every board view needs about a card. The story, plan and timeline are read only
/// when the card is opened (PLAN.md, section 2: load lazily).
/// A card's effort for one of its agents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardEffort {
    /// The CLI it was chosen for: each has its own levels, so it counts only there.
    pub provider: Provider,
    pub level: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardMeta {
    /// Always the local id: `TT-XXXXXX` (or `NV-XXXXXX` with the VivaOS adapter).
    pub id: CardId,
    pub title: String,
    pub stage: CardStage,
    pub home_board: BoardId,
    pub created_at: u64,
    pub updated_at: u64,
    /// Older ids that still count as this card's (PLAN.md, Step 8).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<CardId>,
    /// Where the task works, once it went to Work in Progress (PLAN.md, Step 2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Workspace>,
    /// The card's agents, latest per role (PLAN.md, Steps 3 and 5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<AgentRecord>,
    /// Models this card uses instead of the role defaults (PLAN.md, Step 9).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<AgentRole, String>,
    /// Providers this card uses instead of the default one (PLAN.md, section 19). A
    /// model in `models` belongs to the role's provider here.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub providers: BTreeMap<AgentRole, Provider>,
    /// How hard this card's agents think, instead of what the settings say.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub efforts: BTreeMap<AgentRole, CardEffort>,
    /// The destination branches the task is in, or being merged into (PLAN.md, Step 7).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placements: Vec<Placement>,
    /// The task in a tracker, when the project has an adapter (PLAN.md, Step 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracker: Option<Tracker>,
    /// The same task in other projects of the repo's linked group ("also open in",
    /// PLAN.md 6.1 #3): same branch, same port block, merged along with this repo.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked: Vec<Linked>,
    /// The prompt's first part: the user's own instruction (optional), before the
    /// template and the story (PLAN.md, section 20). Was the card's "brief".
    #[serde(default, alias = "brief", skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    /// The prompt's template, by name (global settings); `None`: the default one for the
    /// card's kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// The user saved the prompt with a template, and the card has a story: it shows as
    /// ready on Planning.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompt_ready: bool,
    /// The last checks run in the worktree when the Worker finished (or by hand).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<Checks>,
    /// Seconds the card's agents spent working (from their hooks), all roles together.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub worked_secs: u64,
    /// Of those, the seconds already logged in the tracker.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub logged_secs: u64,
    /// The VivaOS worklog entry TaskTrail wrote for the task (PLAN.md, 42).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worklog: Option<WorklogEntry>,
    /// The task ended and VivaOS doesn't have its time yet: it is tried until it does.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worklog_due: bool,
    /// How soon its Worker gets a free slot when the "agents at once" limit is reached:
    /// higher first, then first come, first served (PLAN.md, section 22).
    #[serde(default, skip_serializing_if = "Priority::is_normal")]
    pub priority: Priority,
    /// Every run of an agent on the card, oldest first (PLAN.md, 23.5): `agents` keeps
    /// only the latest per role, for its status.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<SessionRecord>,
    /// The card's own commits, oldest first, whichever branch it works on (PLAN.md, 23.5).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<CommitRecord>,
    /// Why the card waits for the user where it is: an agent asked for them, or wasn't
    /// allowed to move it on (PLAN.md, 23.4). Cleared when the card moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waits: Option<String>,
    /// How many times the Reviewer sent the card back to the Worker since it was last
    /// approved (PLAN.md, 23.1: the rounds are capped).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub review_rounds: u32,
    /// The card this one is a clone of: the same task, done again on another source
    /// branch (another client's version of the project). Its agents get the original's
    /// work as context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloned_from: Option<CardId>,
    /// The card has a story written (its story file isn't empty). The tile says "no story"
    /// otherwise: the Planner then works from the title alone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_story: bool,
    /// The branch the task is heading to (`develop`, `staging`…), set while triaging on To
    /// do. It shows as `→ develop` on the tile and is where `m` starts when the task is
    /// ready to merge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// More review rounds the user allowed by hand, at a stop (PLAN-29, 29.9): the cap is
    /// the setting plus these. Cleared with `review_rounds`.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub extra_rounds: u32,
    /// The card waits at one of the send-back brakes (the round cap, the same findings
    /// twice, nothing changed): `c` on the Worker starts one more round.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub brake: bool,
    /// The task branch's HEAD when the card was last sent back to the Worker: a "done"
    /// with the same HEAD and a clean worktree changed nothing (PLAN-29, 29.9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_back_head: Option<String>,
    /// The same HEAD, kept after the Worker's "done": the Reviewer's next round is told
    /// to look at the commits after it (PLAN-30.md, 30.5). Cleared with the rounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_head: Option<String>,
    /// The user's agent working on the card where it is now, or that did last there
    /// (PLAN.md, 45). Gone when the card moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest: Option<Guest>,
    /// Changes to cards its agents propose and the user hasn't looked at (PLAN.md, 45.6).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub changes: u32,
    /// The card this one is a part of, and the ones that are parts of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<CardId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<CardId>,
    /// Cards to be done before this one. Shown; they hold no agent back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<CardId>,
    /// The last switch of each agent to another CLI (PLAN-30.md, 30.17a): where it came
    /// from, so switching back resumes that conversation, and whether its next start still
    /// gets the hand-over.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub switches: BTreeMap<AgentRole, CliSwitch>,
    /// When the task started: the Planner's first run, else its first agent's (PLAN-29,
    /// 29.8), else its arrival at Work in Progress. Set once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    /// When it reached Ready to merge; cleared when it goes back to be worked on or reviewed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    /// The times it waited on the user or the Worker queue: taken out of its span.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits_log: Vec<crate::tasktime::Wait>,
    /// Its size, from the Planner (or the Worker, the Reviewer, the user).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<crate::tasktime::SizeSet>,
    /// The buffer in minutes, typed by the user: wins over the size's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_override: Option<u32>,
    /// A VS Code window has the card's worktree open (PLAN-29, 29.7 C), from the
    /// TaskTrail extension. Gone when the last such window closes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<EditorOpen>,
    /// Seconds a VS Code window on the card's worktree had the focus. Shown in the time
    /// panel; not added to the worklog (the task's span covers it).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub editor_secs: u64,
    /// What an agent asked for with `tasktrail agent …` and is done when its turn ends:
    /// kept here so a restart in between doesn't lose it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    /// What TaskTrail has yet to tell each agent (the Reviewer's findings, a new review
    /// round), until it is given.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub next_steps: BTreeMap<AgentRole, String>,
    /// Failed checks sent back to the Worker in a row.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub check_tries: u32,
    /// A hash of the plan as the Planner last left it: another one was changed by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_seen: Option<String>,
    /// When it last came to Review: a review written before that is of an earlier round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_since: Option<u64>,
    /// Where its review stands, since it last came to Review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<crate::review::ReviewState>,
    /// The ids of its open findings (`findings.rs`), for the card view.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_findings: Vec<String>,
    /// Its own review gate; `None`: the project's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_gate: Option<crate::settings::ReviewGate>,
    /// Its Commit & log runs by Claude's skill.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commit_log: Vec<CommitRun>,
    /// When it was archived (PLAN-39): set only while its folder is in `archive/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<u64>,
    /// The boards it was moved off, for a board's "never once it has left".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_boards: Vec<BoardId>,
    /// Who works on the column it is on, when that isn't the agent the column's kind has
    /// (kept in step with the boards by `ProjectState`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board_agent: Option<AgentRole>,
    /// The job each agent last did here, where it wasn't its own: one given another column's
    /// job is told its new instructions when it goes on.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub jobs: BTreeMap<AgentRole, AgentRole>,
}

/// An editor window on a card's worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorOpen {
    /// "VS Code", "Cursor", …
    pub editor: String,
    /// When the first window opened.
    pub since: u64,
    /// When a window took the focus, while one has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused_since: Option<u64>,
    /// How many windows have it open.
    pub windows: u32,
}

impl EditorOpen {
    /// The focused seconds up to `now`, counted ones and the running one.
    pub fn focused_secs(&self, counted: u64, now: u64) -> u64 {
        counted + self.focused_since.map(|f| now.saturating_sub(f)).unwrap_or(0)
    }
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// Why an agent moved to another CLI (PLAN-30.md, 30.17a).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SwitchReason {
    /// The user switched it.
    #[default]
    User,
    /// Its CLI hit a usage limit (30.17b).
    UsageLimit,
    /// Back to its CLI after that CLI's usage limit reset (30.17b).
    LimitReset,
}

impl SwitchReason {
    /// "you", "Claude's usage limit".
    pub fn text(self, from: Provider) -> String {
        match self {
            SwitchReason::User => "you".to_string(),
            SwitchReason::UsageLimit => format!("{}'s usage limit", from.name()),
            SwitchReason::LimitReset => "the usage limit reset".to_string(),
        }
    }
}

/// One agent's switch to another CLI (PLAN-30.md, 30.17a).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CliSwitch {
    pub from: Provider,
    #[serde(default)]
    pub from_model: String,
    /// The conversation it had on `from`: switching back resumes it while its CLI still
    /// has it.
    #[serde(default)]
    pub from_session: String,
    pub to: Provider,
    #[serde(default)]
    pub reason: SwitchReason,
    pub at: u64,
    /// The agent's last session before the switch: its context goes into the hand-over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_session: Option<u32>,
    /// The switch cut a turn off in the middle.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cut_off: bool,
    /// The agent's next start still gets the hand-over (or, switching back, the catch-up).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pending: bool,
}

/// One run of an agent CLI on a card: started (or resumed) until its process ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    /// 1, 2, 3… on the card; its output is in `sessions/<n>.log` in the card's folder.
    pub n: u32,
    pub role: AgentRole,
    #[serde(default)]
    pub provider: Provider,
    #[serde(default)]
    pub model: String,
    /// The CLI's own session id (empty until Codex tells it).
    #[serde(default)]
    pub session_id: String,
    pub started_at: u64,
    /// `None` while it runs (or until a restart finds it gone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    /// How it ended: done, failed or interrupted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<AgentStatus>,
    /// The last thing it said or did, when it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<String>,
    /// It went on with an earlier session of the same CLI.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resumed: bool,
    /// Steps the user's rules stopped.
    #[serde(default, skip_serializing_if = "is_zero32")]
    pub blocked: u32,
    /// Boards it moved the card to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub moves: Vec<String>,
    /// The CLI's own transcript file, when its hooks tell it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    /// The tokens it spent, read from its transcript when it ended (PLAN-30.md, 30.10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<crate::transcript::TokenUsage>,
    /// Its calls and context size, read with `usage`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<crate::transcript::RunStats>,
    /// How it started (not kept for older runs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<RunStart>,
    /// Why its first start carried on another conversation (the Planner's, or another
    /// card's of the group), or didn't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_reason: Option<String>,
    /// What it started with, when that was chosen (`None`: as the CLI is set up).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<crate::capabilities::Capabilities>,
    /// The review round it started in: 1 until the work is first sent back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u32>,
    /// A hash of the instructions its conversation has: when they change, a resumed
    /// conversation is told.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// The board it was given the card on, when that wasn't its own (PLAN.md, 45): such a
    /// run isn't the task's time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guest: Option<BoardId>,
}

/// How an agent's run started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStart {
    /// A new conversation.
    Fresh,
    /// Its own earlier conversation, resumed.
    Resumed,
    /// A Worker's first start, on the Planner's conversation.
    ContinuedPlanner,
    /// Its first start, on the conversation the same agent had on another card of the group
    /// (one parent, one worktree).
    Shared,
    /// One a newer TaskTrail wrote.
    #[serde(other)]
    Other,
}

impl RunStart {
    pub fn label(self) -> &'static str {
        match self {
            RunStart::Fresh => "fresh",
            RunStart::Resumed => "resumed",
            RunStart::ContinuedPlanner => "continued planner",
            RunStart::Shared => "shared in the group",
            RunStart::Other => "other",
        }
    }
}

/// What an agent asks TaskTrail to do with its card (`tasktrail agent …`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum AgentAction {
    /// Its work is finished: the card moves on to the next board when its turn ends.
    Done,
    /// The Reviewer tested the work, before it reads the code. `why`: what blocks it.
    Tested { result: crate::review::TestResult, why: String },
    /// The Reviewer approves the work: the card moves on to Ready to merge.
    Approve,
    /// It needs the user: the card stays and waits, with the reason.
    Stay { reason: String },
    /// The card goes back to an earlier board, with what to fix there.
    SendBack { to: String, findings: Option<String> },
    /// The task's size, for the buffer of its logged time (PLAN-29, 29.8).
    Size { size: String, why: String },
    /// Where the agent is in its work, in its own words: kept on the card, and given back
    /// to it if TaskTrail has to start it again.
    State { text: String },
    /// What it hands to the card's other agents (the plan, the review), for the card's
    /// channel. `add`: the next part of what it sent last, for a long text.
    Send { text: String, add: bool },
    /// A question to another of the card's agents (`to`: its key), where the settings allow it.
    Ask { to: String, question: String },
}

/// An agent's request that waits for its turn to end.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Verdict {
    pub role: AgentRole,
    pub request: AgentAction,
    /// From a Planner that planned again after the work began.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replan: bool,
}

/// One Commit & log run by Claude's skill, for its tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRun {
    #[serde(default)]
    pub model: String,
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<crate::transcript::TokenUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stats: Option<crate::transcript::RunStats>,
}

impl SessionRecord {
    pub fn running(&self) -> bool {
        self.ended_at.is_none()
    }

    /// The file of its output, in the card's `sessions` folder.
    pub fn log_name(&self) -> String {
        format!("{}.log", self.n)
    }

    /// The raw terminal output it is read from.
    pub fn raw_name(&self) -> String {
        format!("{}.raw", self.n)
    }

    /// "Done", "Failed", "running".
    pub fn outcome_text(&self) -> &'static str {
        match (&self.outcome, self.running()) {
            (_, true) => "running",
            (Some(AgentStatus::Done), _) => "done",
            (Some(AgentStatus::Failed), _) => "failed",
            (Some(AgentStatus::Interrupted), _) => "interrupted",
            _ => "ended",
        }
    }
}

/// A commit of the card's, as TaskTrail last saw it on the card's branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitRecord {
    pub hash: String,
    pub subject: String,
    /// Its commit time.
    #[serde(default)]
    pub at: u64,
    /// No longer on the branch (amended, rebased away or reset): kept for the record.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
}

impl CardMeta {
    /// The number the next session gets.
    pub fn next_session(&self) -> u32 {
        self.sessions.iter().map(|s| s.n).max().unwrap_or(0) + 1
    }

    pub fn session(&self, n: u32) -> Option<&SessionRecord> {
        self.sessions.iter().find(|s| s.n == n)
    }

    pub fn session_mut(&mut self, n: u32) -> Option<&mut SessionRecord> {
        self.sessions.iter_mut().find(|s| s.n == n)
    }

    /// The commits still on its branch.
    pub fn live_commits(&self) -> impl Iterator<Item = &CommitRecord> {
        self.commits.iter().filter(|c| !c.gone)
    }

    /// Takes in the commits found on the branch now (oldest first): new ones are added,
    /// ones no longer found are marked gone, never dropped. True when anything changed.
    pub fn take_commits(&mut self, found: &[CommitRecord]) -> bool {
        let mut changed = false;
        for c in &mut self.commits {
            let gone = !found.iter().any(|f| f.hash == c.hash);
            if c.gone != gone {
                c.gone = gone;
                changed = true;
            }
        }
        for f in found {
            if !self.commits.iter().any(|c| c.hash == f.hash) {
                self.commits.push(CommitRecord { gone: false, ..f.clone() });
                changed = true;
            }
        }
        changed
    }
}

/// `YYYY-MM-DD HH:MM` (UTC) from Unix seconds.
pub fn utc_time(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let (h, m) = ((secs % 86_400) / 3600, (secs % 3600) / 60);
    // Civil date from days since 1970 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(mo <= 2);
    format!("{y:04}-{mo:02}-{d:02} {h:02}:{m:02}")
}

fn is_zero32(n: &u32) -> bool {
    *n == 0
}

/// A card's priority in the Worker queue (PLAN.md, section 22). Cards start at Normal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    Low,
    #[default]
    Normal,
    High,
}

impl Priority {
    pub fn is_normal(&self) -> bool {
        *self == Priority::Normal
    }

    pub fn label(self) -> &'static str {
        match self {
            Priority::Low => "low",
            Priority::Normal => "normal",
            Priority::High => "high",
        }
    }

    /// `!` on a card: normal → high → low → normal.
    pub fn next(self) -> Priority {
        match self {
            Priority::Normal => Priority::High,
            Priority::High => Priority::Low,
            Priority::Low => Priority::Normal,
        }
    }

    pub fn parse(s: &str) -> Option<Priority> {
        match s.trim().to_ascii_lowercase().as_str() {
            "low" => Some(Priority::Low),
            "normal" | "" => Some(Priority::Normal),
            "high" => Some(Priority::High),
            _ => None,
        }
    }
}

/// A place in a queue: "1st", "2nd", "3rd", "4th", "11th", "21st".
pub fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// What the checks found, and how big the change is.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checks {
    pub state: CheckState,
    pub at: u64,
    /// The size of the task's change against where it started.
    #[serde(default)]
    pub files: u32,
    #[serde(default)]
    pub added: u32,
    #[serde(default)]
    pub removed: u32,
    /// The failure's last lines (the whole output is in the card's `checks.log`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
    /// When they passed: a fingerprint of the code they ran on, so the Reviewer isn't
    /// told to run them again on the same code (PLAN-30.md, 30.3).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    /// The command that gave this result, as it ran: another command's result isn't this one's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// They run because the Worker finished: the card moves on when they pass.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Running,
    Passed,
    Failed,
    /// No check command: only the size of the change.
    #[default]
    None,
}

/// Seconds as "1h 25m", rounded up to whole minutes.
pub fn duration_text(secs: u64) -> String {
    let m = secs.div_ceil(60);
    match (m / 60, m % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

/// A worklog entry in the tracker, and the minutes TaskTrail gave it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorklogEntry {
    pub entry: String,
    pub minutes: u32,
}

impl CardMeta {
    /// Agent time not logged yet.
    pub fn unlogged_secs(&self) -> u64 {
        self.worked_secs.saturating_sub(self.logged_secs)
    }
}

/// The task's branch in another repo of the linked group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Linked {
    /// The group's name for that project (e.g. `inventory`).
    pub project: String,
    /// Its primary checkout.
    pub repo: String,
    pub workspace: Workspace,
    /// Where the work is in that repo's destination branches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub placements: Vec<Placement>,
}

/// Where a card lives in a tracker. The core knows no tracker: this is only a reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tracker {
    /// The adapter, e.g. `vivaos`.
    pub adapter: String,
    /// The tracker's code, e.g. `ST-0050`.
    pub code: String,
    /// The tracker's project.
    pub project: String,
    #[serde(default)]
    pub kind: TaskKind,
    /// The tracker's own id for the item (VivaOS's numeric id): unique across its
    /// projects, where the code is not (two projects can both have an ST-0050).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// When its description and comments were read into the story (the import), so a
    /// later agent knows how old they are (PLAN-30.md, 30.6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<u64>,
}

impl Tracker {
    /// The same tracker item: by the tracker's id when both have one, else by the code in
    /// the same project (a project left out matches any).
    pub fn is_item(&self, code: &str, project: &str, id: Option<&str>) -> bool {
        if let (Some(mine), Some(theirs)) = (self.id.as_deref().filter(|s| !s.is_empty()), id.filter(|s| !s.trim().is_empty())) {
            return mine == theirs.trim();
        }
        let same_project = self.project.trim().is_empty() || project.trim().is_empty() || self.project.trim().eq_ignore_ascii_case(project.trim());
        self.code.eq_ignore_ascii_case(code.trim()) && same_project
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Task,
    Issue,
}

impl TaskKind {
    pub fn label(self) -> &'static str {
        match self {
            TaskKind::Task => "task",
            TaskKind::Issue => "issue",
        }
    }
}

impl CardMeta {
    /// The card is this tracker item (see `Tracker::is_item`).
    pub fn is_tracker_item(&self, code: &str, project: &str, id: Option<&str>) -> bool {
        self.tracker.as_ref().is_some_and(|t| t.is_item(code, project, id))
    }

    /// The code to show and to tag new commits with: the tracker's, else the local id.
    pub fn code(&self) -> &str {
        self.tracker.as_ref().map(|t| t.code.as_str()).unwrap_or(&self.id)
    }

    /// Every id the task's commits may be tagged with: its code, its id, older ids.
    pub fn tags(&self) -> Vec<String> {
        let mut out = vec![self.code().to_string()];
        for t in std::iter::once(&self.id).chain(&self.aliases) {
            if !out.contains(t) {
                out.push(t.clone());
            }
        }
        out
    }
}

/// The task in one destination branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub branch: String,
    pub state: PlacementState,
    pub at: u64,
    /// The temporary worktree of a merge that is still open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_worktree: Option<String>,
    /// The destination's commit when the merge started; the branch only moves if it is
    /// still there (6.1 #1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The task branch has commits this branch doesn't have yet.
    #[serde(default)]
    pub newer_commits: bool,
    /// Only the task's own commits were merged, cherry-picked onto a helper branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picked: Option<Picked>,
}

/// The task's own commits, cherry-picked onto `branch` (from the destination) and merged
/// from there (PLAN.md, Step 7), instead of the whole task branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picked {
    pub branch: String,
    /// The task branch's tip when it was picked: newer commits since show as "+".
    pub task_tip: String,
    /// While a pick waits on its conflicts (23.6): the commits still to pick after the
    /// one in conflict, oldest first. `None` once picked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picking: Option<Vec<String>>,
    /// Cards sharing the branch whose commits were picked with these (23.6): they moved
    /// with the card.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub with: Vec<String>,
}

/// What a merge into a destination brings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMode {
    /// The whole task branch, with any other work it holds.
    Whole,
    /// Only the task's own commits, cherry-picked.
    OwnCommits,
}

/// One commit, for showing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitLine {
    pub hash: String,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "s", rename_all = "snake_case")]
pub enum PlacementState {
    Merging,
    /// Waiting for the user to resolve them.
    Conflicts { count: u32 },
    /// A git hook stopped the merge commit; the merge stays open.
    HookFailed { output: String },
    /// Merged, but the destination is checked out with uncommitted changes there.
    Blocked { reason: String },
    /// The merge commit is local, not on origin yet.
    Merged { commit: String },
    Pushed { commit: String },
    /// The task's commits reached the branch some other way.
    Found,
}

impl PlacementState {
    /// The merge is still open (it has a temporary worktree).
    pub fn is_open(&self) -> bool {
        matches!(self, PlacementState::Merging | PlacementState::Conflicts { .. } | PlacementState::HookFailed { .. } | PlacementState::Blocked { .. })
    }

    /// The task's work is in the branch.
    pub fn is_in(&self) -> bool {
        matches!(self, PlacementState::Merged { .. } | PlacementState::Pushed { .. } | PlacementState::Found)
    }

    pub fn label(&self) -> String {
        match self {
            PlacementState::Merging => "merging".into(),
            PlacementState::Conflicts { count } => format!("conflicts ({count})"),
            PlacementState::HookFailed { .. } => "hook failed".into(),
            PlacementState::Blocked { .. } => "waiting for the checkout".into(),
            PlacementState::Merged { .. } => "merged (local)".into(),
            PlacementState::Pushed { .. } => "pushed".into(),
            PlacementState::Found => "found in branch".into(),
        }
    }
}

impl CardMeta {
    pub fn placement(&self, branch: &str) -> Option<&Placement> {
        self.placements.iter().find(|p| p.branch == branch)
    }
}

impl CardMeta {
    /// A tracker issue, else a story (local cards are stories).
    pub fn kind(&self) -> TaskKind {
        self.tracker.as_ref().map(|t| t.kind).unwrap_or_default()
    }

    pub fn agent(&self, role: AgentRole) -> Option<&AgentRecord> {
        self.agents.iter().find(|a| a.role == role)
    }

    /// The user's agent given to the card on the board it is on now.
    pub fn guest_here(&self) -> Option<&Guest> {
        self.guest.as_ref().filter(|g| g.board == self.home_board)
    }

    /// Whether the card is where this agent works on it: its own board, or the one it was
    /// given the card on.
    pub fn works_here(&self, role: AgentRole) -> bool {
        let own = match self.board_agent {
            Some(agent) => agent == role,
            None => self.home_board == role.board(),
        };
        own || self.guest_here().is_some_and(|g| g.role == role)
    }

    /// Done (PLAN-30.md, decision 14): on Ready to merge or a destination branch's column, or
    /// merged into any branch (a column you named counts only then).
    pub fn is_finished(&self, boards: &[Board]) -> bool {
        self.stage == CardStage::Merged
            || self.placements.iter().any(|p| matches!(p.state, PlacementState::Merged { .. } | PlacementState::Pushed { .. } | PlacementState::Found))
            || boards.iter().any(|b| b.id == self.home_board && matches!(b.kind, BoardKind::ReadyToMerge | BoardKind::Destination { .. }))
    }

    /// An agent given the card that only reads its code.
    pub fn only_reads(&self, role: AgentRole) -> bool {
        self.guest_here().is_some_and(|g| g.role == role && g.reads_only)
    }

    /// The card's own effort for an agent on this CLI; `None`: as the settings say.
    pub fn effort(&self, role: AgentRole, provider: Provider) -> Option<&str> {
        self.efforts.get(&role).filter(|e| e.provider == provider && !e.level.is_empty()).map(|e| e.level.as_str())
    }

    /// The built-in roles, then the user's agents this card has had (PLAN.md 23.7, item 6).
    pub fn agent_roles(&self) -> Vec<AgentRole> {
        let mut out = AgentRole::BUILT_IN.to_vec();
        for a in &self.agents {
            if !out.contains(&a.role) {
                out.push(a.role);
            }
        }
        out
    }
}

/// An agent's job on a card (PLAN.md, Step 3). The Planner, Worker and Reviewer are
/// TaskTrail's own; `Custom` is an agent the user added in the rules, with a board of its
/// own (PLAN.md, 23.7 phase 6), by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum AgentRole {
    /// Rewrites the story into a plan; changes no code.
    #[default]
    Planner,
    /// Does the work in the task's worktree.
    Worker,
    /// Reviews the Worker's commits against the plan and the story, runs the tests, and
    /// approves the card or sends it back (PLAN.md, 23.1).
    Reviewer,
    /// An agent of the user's, on its own board; the name as written in the rules.
    Custom(&'static str),
}

/// Names are kept for the life of the program, so a role stays a plain `Copy` value. There
/// are only as many as the user's agents.
fn intern(text: &str) -> &'static str {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static NAMES: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut names = NAMES.get_or_init(|| Mutex::new(HashSet::new())).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = names.get(text) {
        return n;
    }
    let n: &'static str = Box::leak(text.to_string().into_boxed_str());
    names.insert(n);
    n
}

impl AgentRole {
    /// TaskTrail's own agents.
    pub const BUILT_IN: [AgentRole; 3] = [AgentRole::Planner, AgentRole::Worker, AgentRole::Reviewer];

    /// An agent of the user's, by its name (a built-in name gives the built-in agent).
    pub fn custom(name: &str) -> AgentRole {
        let name = name.trim();
        AgentRole::from_key(name).unwrap_or_else(|| AgentRole::Custom(intern(name)))
    }

    /// A built-in agent by its key (`planner`, `worker`, `reviewer`), any case.
    pub fn from_key(key: &str) -> Option<AgentRole> {
        AgentRole::BUILT_IN.into_iter().find(|r| r.key().eq_ignore_ascii_case(key.trim()))
    }

    pub fn name(self) -> &'static str {
        match self {
            AgentRole::Planner => "Planner",
            AgentRole::Worker => "Worker",
            AgentRole::Reviewer => "Reviewer",
            AgentRole::Custom(name) => name,
        }
    }

    /// As the rules and files spell it: `planner`, `worker`, `reviewer`, or the name.
    pub fn key(self) -> &'static str {
        match self {
            AgentRole::Planner => "planner",
            AgentRole::Worker => "worker",
            AgentRole::Reviewer => "reviewer",
            AgentRole::Custom(name) => name,
        }
    }

    pub fn is_custom(self) -> bool {
        matches!(self, AgentRole::Custom(_))
    }

    /// One letter for a tile.
    pub fn letter(self) -> String {
        self.name().chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_else(|| "?".into())
    }

    /// Works in the task's worktree (PLAN.md, 23.1). The Planner only reads there.
    pub fn works_in_tree(self) -> bool {
        !matches!(self, AgentRole::Planner)
    }

    /// The board the agent works on.
    pub fn board(self) -> &'static str {
        match self {
            AgentRole::Planner => PLANNING,
            AgentRole::Worker => WIP,
            AgentRole::Reviewer => REVIEW,
            AgentRole::Custom(name) => intern(&Board::agent_id(name)),
        }
    }

    /// The agent that works on a board of this kind.
    pub fn of_kind(kind: &BoardKind) -> Option<AgentRole> {
        match kind {
            BoardKind::Planning => Some(AgentRole::Planner),
            BoardKind::WorkInProgress => Some(AgentRole::Worker),
            BoardKind::Review => Some(AgentRole::Reviewer),
            BoardKind::Agent { role, .. } => Some(AgentRole::custom(role)),
            _ => None,
        }
    }
}

impl Serialize for AgentRole {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.key())
    }
}

impl<'de> Deserialize<'de> for AgentRole {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<AgentRole, D::Error> {
        let text = String::deserialize(d)?;
        if text.trim().is_empty() {
            return Err(serde::de::Error::custom("an agent needs a name"));
        }
        Ok(AgentRole::custom(&text))
    }
}

/// The AI CLI that runs a card's agent (PLAN.md, section 19).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// Claude Code (`claude`).
    #[default]
    Claude,
    /// opencode (`opencode`).
    Opencode,
    /// OpenAI Codex CLI (`codex`).
    Codex,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::Claude, Provider::Opencode, Provider::Codex];
    /// The settings' spelling, for choice fields.
    pub const KEYS: [&'static str; 3] = ["claude", "opencode", "codex"];

    /// As the user sees it.
    pub fn name(self) -> &'static str {
        match self {
            Provider::Claude => "Claude",
            Provider::Opencode => "opencode",
            Provider::Codex => "Codex",
        }
    }

    /// The settings' spelling and the default command.
    pub fn key(self) -> &'static str {
        Provider::KEYS[self as usize]
    }

    /// The next one, for ← →.
    pub fn cycle(self, back: bool) -> Provider {
        let n = Provider::ALL.len();
        let i = self as usize;
        Provider::ALL[if back { (i + n - 1) % n } else { (i + 1) % n }]
    }
}

/// A card's agent, kept so it can be shown and resumed after the daemon restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRecord {
    pub role: AgentRole,
    /// Records from before providers were Claude's.
    #[serde(default)]
    pub provider: Provider,
    /// The model asked for; empty: the provider's own default.
    pub model: String,
    /// The CLI's session id, to resume it. Chosen by TaskTrail for Claude and opencode;
    /// Codex picks its own, learnt from its `SessionStart` hook (empty until then).
    #[serde(alias = "claude_session_id")]
    pub session_id: String,
    pub status: AgentStatus,
    pub started_at: u64,
}

/// PLAN.md data model: `AgentStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "s", rename_all = "snake_case")]
pub enum AgentStatus {
    Queued,
    /// The CLI runs but hasn't shown a sign of work yet (no hook event).
    Starting,
    /// Running, but no sign of work for a long while: it may be stuck.
    Stalled,
    Idle,
    Working,
    WaitingForInput,
    Done,
    Failed,
    Interrupted,
    Exited { code: u32 },
    /// Its CLI hit a usage limit (PLAN-30.md, 30.17b): it waits for the reset, or a switch.
    /// `resets_at` when the reset time is known; `resets` as the CLI said it ("3pm").
    Limited {
        provider: Provider,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resets_at: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resets: Option<String>,
    },
}

impl AgentStatus {
    pub fn label(&self) -> String {
        match self {
            AgentStatus::Queued => "queued".into(),
            AgentStatus::Starting => "starting".into(),
            AgentStatus::Stalled => "no activity".into(),
            AgentStatus::Idle => "idle".into(),
            AgentStatus::Working => "working".into(),
            AgentStatus::WaitingForInput => "waiting for you".into(),
            AgentStatus::Done => "done".into(),
            AgentStatus::Failed => "failed".into(),
            AgentStatus::Interrupted => "interrupted".into(),
            AgentStatus::Exited { code } => format!("exited ({code})"),
            AgentStatus::Limited { provider, resets_at, resets } => limit_text(*provider, *resets_at, resets.as_deref(), now()),
        }
    }

    pub fn is_running(&self) -> bool {
        !matches!(self, AgentStatus::Exited { .. } | AgentStatus::Interrupted)
    }
}


/// A CLI at its usage limit, as the daemon knows it (PLAN-30.md, 30.17b): for the board's
/// banner, and for offering another CLI before an agent starts on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageLimit {
    pub provider: Provider,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets: Option<String>,
    /// The agents waiting on it now: (card, role).
    #[serde(default)]
    pub agents: Vec<(CardId, AgentRole)>,
}

impl UsageLimit {
    pub fn text(&self, now: u64) -> String {
        limit_text(self.provider, self.resets_at, self.resets.as_deref(), now)
    }
}

/// "Claude limit · resets in 2h 10m", "Claude limit · resets 3pm", "Claude limit".
pub fn limit_text(provider: Provider, resets_at: Option<u64>, resets: Option<&str>, now: u64) -> String {
    match (resets_at, resets) {
        (Some(at), _) if at > now => format!("{} limit · resets in {}", provider.name(), duration_text(at - now)),
        (Some(_), _) => format!("{} limit · resetting now", provider.name()),
        (None, Some(r)) => format!("{} limit · resets {r}", provider.name()),
        (None, None) => format!("{} limit", provider.name()),
    }
}

/// A task's branch and worktree, with its environment and port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Workspace {
    pub branch: String,
    /// The worktree folder.
    pub worktree: String,
    pub origin: WorkspaceOrigin,
    /// Where the task's work starts, to tell it from the rest (PLAN.md, Step 7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_point: Option<ForkPoint>,
    /// From the branch name; picks the env file and domain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    /// The dev server's host: the project's subdomain on the environment's domain
    /// (`invoice.finstylentdev.com`); the domain alone without a subdomain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// The hosts file lacks the host (checked at setup): the browser gets localhost.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub host_unlisted: bool,
    pub provider: crate::settings::SetupProvider,
    /// The install command has run (or the setup provider does it).
    #[serde(default)]
    pub installed: bool,
    /// The task works in the user's own primary checkout.
    #[serde(default)]
    pub in_primary: bool,
    /// TaskTrail made the worktree, so it may remove it after the first merge (6.1 #2).
    #[serde(default)]
    pub created: bool,
    /// The worktree folder is gone (found by the daemon; `w` makes it again).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
    /// Where its `node_modules` came from, with shared dependencies on (PLAN-31).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deps: Option<DepsState>,
}

/// A worktree's dependencies (PLAN-31, 31.3.15): the card row and the timeline show it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DepsState {
    /// The files are shared with a stored copy.
    pub shared: bool,
    /// The stored copy (`yarn1-3f9c1a2b7d04e6f1`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy: Option<String>,
    /// The package manager (`npm`, `Yarn classic`, `Yarn PnP`).
    pub label: String,
    /// Worktrees on the same copy, when it was last set.
    pub worktrees: u32,
    /// What happened last, for the timeline.
    pub line: String,
    /// Something to act on: dependencies changed under a running dev server, a refused
    /// store folder, an edited shared file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// A quick fingerprint of the lockfile inputs, to notice a change cheaply.
    pub inputs: String,
    /// The files are hard links (not clones), or `node_modules` is a link to the stored
    /// copy: an install in place would change the copy, so agents change dependencies
    /// through `tasktrail deps run` (31.3.6).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hard_links: bool,
    /// The worktree's `node_modules` is a link to the stored copy: it has no dependency
    /// files of its own.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub linked: bool,
}

impl DepsState {
    /// The card row: "shared, yarn1-3f9c…, 3 worktrees" or "own install (Yarn PnP)".
    pub fn summary(&self) -> String {
        match (&self.copy, self.shared) {
            (Some(c), true) => {
                let short = match c.split_once('-') {
                    Some((pm, key)) if key.len() > 4 => format!("{pm}-{}…", &key[..4]),
                    _ => c.clone(),
                };
                let how = if self.linked { "linked" } else { "shared" };
                format!("{how}, {short}, {} worktree{}", self.worktrees, if self.worktrees == 1 { "" } else { "s" })
            }
            _ => format!("own install ({})", self.label),
        }
    }
}

impl CardMeta {
    /// The folder this card counts in as a member of a shared worktree: a worktree of its
    /// own that is there (not the main checkout), while the card isn't merged.
    pub fn shared_worktree_key(&self) -> Option<String> {
        let w = self.workspace.as_ref().filter(|w| !w.missing && !w.in_primary)?;
        (self.stage != CardStage::Merged).then(|| path_key(&w.worktree))
    }
}

impl Workspace {
    /// Whether two workspaces are the same worktree folder (cards sharing it, 23.6).
    pub fn same_worktree(&self, other: &Workspace) -> bool {
        same_path(&self.worktree, &other.worktree)
    }

    /// The dev server's address.
    pub fn url(&self) -> Option<String> {
        let port = self.port?;
        let host = self.host.as_deref().or(self.domain.as_deref()).filter(|_| !self.host_unlisted);
        Some(format!("http://{}:{port}", host.unwrap_or("localhost")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkspaceOrigin {
    /// An existing branch was picked (option A).
    Existing,
    /// A new branch made from a source branch (option B).
    NewFromSource { source: String },
}

/// Branches to choose from when a task goes to Work in Progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BranchList {
    /// Every local branch, then remote-only ones.
    pub branches: Vec<BranchEntry>,
    /// From the env files in the primary checkout.
    pub environments: Vec<String>,
    /// Source branches to offer: destination branches first, then the rest.
    pub sources: Vec<String>,
    /// What the primary checkout has checked out.
    pub primary_branch: Option<String>,
    /// The project's destination branches (its branch columns), to tag them as sources.
    #[serde(default)]
    pub destinations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchEntry {
    pub name: String,
    /// Only on `origin`; picking it makes a local branch tracking it.
    pub remote_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    pub in_primary: bool,
    /// Another card already works on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<CardId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkPoint {
    pub branch: String,
    pub commit: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineEvent {
    pub at: u64,
    pub kind: String,
    pub detail: String,
}

/// Two folder paths name the same folder (slashes, case and a trailing slash aside).
pub fn same_path(a: &str, b: &str) -> bool {
    path_key(a) == path_key(b)
}

/// A folder's path as [`same_path`] compares it.
pub fn path_key(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// A process's start on this machine, in nanoseconds (PLAN-34 34.3.5): `tasktrail hook`
/// and `tasktrail agent` send it, so an agent's messages can be put back in the order the
/// agent ran them. Every process on the machine reads the same clock.
pub fn stamp() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A random local task id, `TT-` and six hex digits. New tasks get `TT-<number>` instead
/// (`ProjectState::create_card`); this is the fallback and what older projects have.
pub fn new_task_id() -> CardId {
    let hex = uuid::Uuid::new_v4().simple().to_string();
    format!("TT-{}", hex[..6].to_ascii_uppercase())
}

/// A task number typed for a new task (PLAN-29, 29.3b): uppercased, letters, digits and
/// `-` only, and a bare number `45` becomes `TT-45`. `None` for an empty one (the id is made
/// as usual).
pub fn typed_task_id(input: &str) -> Result<Option<CardId>, String> {
    let t = input.trim().to_uppercase();
    if t.is_empty() {
        return Ok(None);
    }
    if t.chars().all(|c| c.is_ascii_digit()) {
        let n: u32 = t.parse().map_err(|_| format!("{t} is too big for a task number"))?;
        if n == 0 || t.len() > 5 {
            return Err(format!("{t} can't be a task number: use 1 to 99999, or a name like BUG-12"));
        }
        return Ok(Some(format!("TT-{n}")));
    }
    if !t.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') || t.starts_with('-') || t.ends_with('-') {
        return Err(format!("\"{t}\" can't be a task number: letters, digits and - only, like BUG-12"));
    }
    if !t.chars().any(|c| c.is_ascii_alphabetic()) {
        return Err(format!("\"{t}\" can't be a task number: give it a name, like BUG-12"));
    }
    Ok(Some(t))
}

/// The number in a short task id (`TT-12` → 12). Older random ids (`TT-0DE1F5`) have none.
pub fn task_number(id: &str) -> Option<u32> {
    let n = id.strip_prefix("TT-")?;
    (n.len() <= 5 && n.chars().all(|c| c.is_ascii_digit())).then(|| n.parse().ok()).flatten()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_cards_commits_are_kept_and_gone_ones_marked() {
        let c = |h: &str| CommitRecord { hash: h.into(), subject: format!("#TT-1: {h}"), at: 1, gone: false };
        let mut card: CardMeta = serde_json::from_str(r#"{"id":"TT-1","title":"t","stage":"planning","home_board":"planning","created_at":0,"updated_at":0}"#).unwrap();
        assert!(card.take_commits(&[c("a"), c("b")]));
        assert!(!card.take_commits(&[c("a"), c("b")]), "nothing new");
        // "b" was amended into "b2": the old hash stays, marked gone.
        assert!(card.take_commits(&[c("a"), c("b2")]));
        let kept: Vec<(&str, bool)> = card.commits.iter().map(|x| (x.hash.as_str(), x.gone)).collect();
        assert_eq!(kept, [("a", false), ("b", true), ("b2", false)]);
        assert_eq!(card.live_commits().count(), 2);
        let json = serde_json::to_string(&card).unwrap();
        assert!(!json.contains("sessions"), "an empty history isn't written: {json}");
    }

    use super::*;

    #[test]
    fn ids_look_right() {
        let id = new_task_id();
        assert_eq!(id.len(), 9);
        assert!(id.starts_with("TT-"));
        assert!(id[3..].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
    }

    #[test]
    fn priority_is_left_out_when_normal() {
        let card: CardMeta = serde_json::from_str(r#"{"id":"TT-1","title":"x","stage":"planning","home_board":"planning","created_at":1,"updated_at":1}"#).unwrap();
        assert_eq!(card.priority, Priority::Normal, "older cards have none");
        assert!(!serde_json::to_string(&card).unwrap().contains("priority"));
        let high = CardMeta { priority: Priority::High, ..card };
        let json = serde_json::to_string(&high).unwrap();
        assert!(json.contains(r#""priority":"high""#), "{json}");
        assert_eq!(serde_json::from_str::<CardMeta>(&json).unwrap().priority, Priority::High);
        assert!(Priority::High > Priority::Normal && Priority::Normal > Priority::Low);
        assert_eq!([Priority::Normal.next(), Priority::High.next(), Priority::Low.next()], [Priority::High, Priority::Low, Priority::Normal]);
    }

    #[test]
    fn places_read_as_ordinals() {
        let got: Vec<String> = [1, 2, 3, 4, 11, 12, 13, 21, 22, 101].into_iter().map(ordinal).collect();
        assert_eq!(got, ["1st", "2nd", "3rd", "4th", "11th", "12th", "13th", "21st", "22nd", "101st"]);
    }

    #[test]
    fn boards_serialize_flat() {
        let b = Board {
            id: "dest:financfy-dev".into(),
            name: "financfy-dev".into(),
            kind: BoardKind::Destination { branch: "financfy-dev".into(), stage: Stage::Dev },
            card_ids: vec![],
            minimized: false,
            setup: Default::default(),
        };
        let json = serde_json::to_string(&b).unwrap();
        assert!(json.contains(r#""kind":"destination""#) && json.contains(r#""stage":"dev""#));
        assert_eq!(serde_json::from_str::<Board>(&json).unwrap(), b);
    }
}

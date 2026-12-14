//! Projects, boards and cards (PLAN.md, data model). Plain data, shared by the daemon and
//! the front ends through `proto`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub type ProjectId = String;
pub type BoardId = String;
pub type CardId = String;

pub const PLANNING: &str = "planning";
pub const WIP: &str = "wip";
pub const REVIEW: &str = "review";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMeta {
    pub id: ProjectId,
    pub name: String,
    /// The primary checkout.
    pub repo_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub created_at: u64,
    /// The profile the settings came from, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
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
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BoardKind {
    Planning,
    WorkInProgress,
    /// After Work in Progress: the Worker finished and the work waits for the user to look
    /// at it. The card keeps its worktree, port and Worker; it is still being worked on, so
    /// its stage stays Work in Progress.
    Review,
    /// A column the user named, for their own workflow (Review, QA, ...). Moving a card
    /// here does nothing else: the card keeps its stage, worktree and agents.
    Regular,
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
}

impl BoardKind {
    /// Work in Progress or Review: the task works in its worktree there.
    pub fn is_work(&self) -> bool {
        matches!(self, BoardKind::WorkInProgress | BoardKind::Review)
    }
}

impl Board {
    pub fn destination_id(branch: &str) -> BoardId {
        format!("dest:{branch}")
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardStage {
    Planning,
    WorkInProgress,
    Merged,
}

impl CardStage {
    /// The stage a card on this board is at; `None` for a regular column, where a card
    /// keeps the stage it had.
    pub fn of(kind: &BoardKind) -> Option<CardStage> {
        match kind {
            BoardKind::Planning => Some(CardStage::Planning),
            BoardKind::WorkInProgress | BoardKind::Review => Some(CardStage::WorkInProgress),
            BoardKind::Regular => None,
            BoardKind::Destination { .. } => Some(CardStage::Merged),
        }
    }
}

/// What every board view needs about a card. The story, plan and timeline are read only
/// when the card is opened (PLAN.md, section 2: load lazily).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// How soon its Worker gets a free slot when the "agents at once" limit is reached:
    /// higher first, then first come, first served (PLAN.md, section 22).
    #[serde(default, skip_serializing_if = "Priority::is_normal")]
    pub priority: Priority,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckState {
    Running,
    Passed,
    Failed,
    /// No check command: only the size of the change.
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
}

/// An agent's job on a card (PLAN.md, Step 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    /// Rewrites the story into a plan; changes no code.
    Planner,
    /// Does the work in the task's worktree.
    Worker,
}

impl AgentRole {
    pub fn name(self) -> &'static str {
        match self {
            AgentRole::Planner => "Planner",
            AgentRole::Worker => "Worker",
        }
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
        }
    }

    pub fn is_running(&self) -> bool {
        !matches!(self, AgentStatus::Exited { .. } | AgentStatus::Interrupted)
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
}

impl Workspace {
    /// The dev server's address.
    pub fn url(&self) -> Option<String> {
        let port = self.port?;
        Some(format!("http://{}:{port}", self.domain.as_deref().unwrap_or("localhost")))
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

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A new local task id, `TT-` and six hex digits.
pub fn new_task_id() -> CardId {
    let hex = uuid::Uuid::new_v4().simple().to_string();
    format!("TT-{}", hex[..6].to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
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
        };
        let json = serde_json::to_string(&b).unwrap();
        assert!(json.contains(r#""kind":"destination""#) && json.contains(r#""stage":"dev""#));
        assert_eq!(serde_json::from_str::<Board>(&json).unwrap(), b);
    }
}

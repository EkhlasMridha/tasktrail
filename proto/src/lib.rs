//! Messages between front ends, hook processes and the daemon (PLAN.md, section 7).
//!
//! JSON lines over a local socket (a named pipe on Windows). No UI types here, so a
//! Ratatui and a later GPUI front end speak the same protocol.

use serde::{Deserialize, Serialize};

pub use tasktrail_core::archive::ArchivedCard;
pub use tasktrail_core::groups::{Group, GroupRepo, Groups};
pub use tasktrail_core::model::{
    AgentAction, AgentRecord, AgentRole, AgentStatus, CheckState, CliSwitch, SwitchReason, UsageLimit, Checks, duration_text, Provider, CommitLine, Linked, MergeMode, Picked, Priority, Placement, TaskKind, Tracker, PlacementState, Board, BoardId, BoardKind, BranchEntry, BranchList, CardId, CardMeta, CardStage, ForkPoint, ProjectId,
    ProjectMeta, Stage, TimelineEvent, Workspace, WorkspaceOrigin,
};
pub use tasktrail_core::tasktime::{self, SizeSet, TaskSize, TaskTime};
pub use tasktrail_core::jobs::{Backup, DeleteParts, DeletePreview, Job, JobAction, JobId, JobKind, JobState, PartPreview, Step as JobStep, StepState};
pub use tasktrail_core::rules::{Rule, RuleKind, RulesFile, RulesRole};
pub use tasktrail_core::settings::{Adapter, AgentLimits, GlobalSettings, ProjectSettings, PromptTemplate, ProviderModels, TemplateKind, model_problem};
pub use tasktrail_resolver::claude::FixOutcome;
pub use tasktrail_resolver::{MergeProgress, Session as ConflictSession};
pub use tasktrail_vivaos::{Hit as CardHit, ItemRef as TrackerRef, Rules as StatusRules, StatusRule, Workflow};
/// A VivaOS code's shape, and a typed list of them, for the front ends (PLAN-29, 29.2, 29.3b).
pub use tasktrail_vivaos::{is_code as is_tracker_code, tracker::code_list as tracker_codes};

/// Bumped when a message changes incompatibly.
pub const PROTOCOL_VERSION: u32 = 26;

/// A card's dev server session is titled this, then the card id.
pub const DEV_TITLE: &str = "dev · ";

/// A card's Commit & log session is titled its code, then this.
pub const COMMIT_TITLE: &str = " Commit & log";

/// The session is a card's Commit & log run (not an agent, not a dev server).
pub fn is_commit_session(s: &SessionInfo) -> bool {
    s.role.is_none() && s.card.is_some() && s.title.contains(COMMIT_TITLE)
}

/// The session is a card's dev server (not an agent, not Commit & log). Its window only
/// shows the output.
pub fn is_dev_session(s: &SessionInfo) -> bool {
    s.role.is_none() && s.title.starts_with(DEV_TITLE)
}

/// Longest line accepted from the other side, so a broken peer can't make us
/// buffer without limit.
pub const MAX_LINE: usize = 8 * 1024 * 1024;

pub type SessionId = String;

/// What kind of program is on the other end of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    /// An interactive front end (TUI or GUI). Counts for the daemon's lifetime.
    Ui,
    /// A short-lived helper: hooks, `daemon status`, benchmarks.
    Tool,
}

/// Client (front end, hook, tool) → daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello {
        kind: ClientKind,
        name: String,
        version: u32,
        /// The TaskTrail session it runs in: an agent's own commands do what its rules let it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<SessionId>,
        /// The session is an agent's: said here too, for one that is over.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        agent: bool,
    },
    ListSessions,
    StartSession {
        /// Program and arguments. `None` runs `claude` with TaskTrail's hooks.
        cmd: Option<Vec<String>>,
        cwd: Option<String>,
        title: String,
        cols: u16,
        rows: u16,
        /// The project open in the asking window: the session is listed with it.
        #[serde(default)]
        project: Option<ProjectId>,
    },
    /// Start receiving a session's screen: a full grid first, then changed rows.
    Attach { session: SessionId },
    Detach { session: SessionId },
    TermInput { session: SessionId, data: String },
    TermResize { session: SessionId, cols: u16, rows: u16 },
    /// The session's kept output, scrolled off and on screen (answered with TermHistory).
    GetTermHistory { session: SessionId },
    KillSession { session: SessionId },
    /// Which session this front end is showing right now (skips notifications for it).
    Focus { session: Option<SessionId> },
    /// From `tasktrail hook`: a Claude Code hook fired in one of our sessions.
    HookEvent { session: SessionId, event: String, payload: serde_json::Value },
    /// From `tasktrail agent …` in an agent's session: it is done, needs the user, or sends
    /// its card back (PLAN.md, 23.4). Answered with AgentAnswer.
    AgentEvent {
        session: SessionId,
        action: AgentAction,
        /// When the `tasktrail agent` process started (PLAN-34 34.3.5): the agent ran it in
        /// this order, whatever order its messages arrive in. `None` from an older CLI.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stamp: Option<u64>,
    },
    Ping { id: u64 },
    Status,
    Shutdown,

    // --- projects, boards, cards (build step 2) ---
    /// Open the project of the repo `path` is in; the client then gets its changes.
    OpenProject { path: String },
    /// As `OpenProject`, for a command that doesn't print the board (PLAN-34 34.3.4): the
    /// answer is the project's info and boards only (`ProjectFound`), not every card.
    FindProject { path: String },
    /// `tasktrail init`: register the repo `path` is in as a project.
    InitProject { path: String },
    CloseProject { project: ProjectId },
    /// Every registered project, to switch to another (answered with Projects).
    ListProjects,
    /// `request`: a client-made id, echoed back in `CardCreated`, so the window can match
    /// its "creating the task…" tile to the card (PLAN-29, 29.5). `id`: the task number the
    /// user typed (`BUG-12`, or `45` for `TT-45`); with one, vivasync's work log isn't asked
    /// (PLAN-29, 29.3b).
    CreateCard {
        project: ProjectId,
        title: String,
        story: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
    },
    UpdateCard { project: ProjectId, card: CardId, title: Option<String>, story: Option<String> },
    /// Plan again after the work has started: the Planner runs read-only in the card's
    /// worktree, the card stays where it is, and the Worker is told the plan changed.
    Replan { project: ProjectId, card: CardId, cols: u16, rows: u16 },
    /// The branch the task is heading to (`None` clears it): a destination branch column.
    SetCardTarget { project: ProjectId, card: CardId, target: Option<String> },
    /// Move to `board` at `index` (None: the top, or its place if it is there already).
    MoveCard { project: ProjectId, card: CardId, board: BoardId, index: Option<u32> },
    /// Move several cards of one column to `board` (PLAN-37 37.2), in this order: they
    /// land at its top in that order (to a destination column each is merged, one after
    /// another). One `Notice` says how many moved and why any didn't.
    MoveCards { project: ProjectId, cards: Vec<CardId>, board: BoardId },
    /// `parts`: what goes with it (PLAN-32 32.3.1): its worktree folder, its branch, its
    /// session history. The card leaves the board at once; the rest is a background job.
    DeleteCard {
        project: ProjectId,
        card: CardId,
        #[serde(default)]
        parts: DeleteParts,
    },
    /// Archive cards of the branch columns (PLAN-39), in this order. Those that can't be
    /// stay; one `Notice` says how many went and why any didn't.
    ArchiveCards { project: ProjectId, cards: Vec<CardId> },
    /// Bring archived cards back onto the board.
    UnarchiveCards { project: ProjectId, cards: Vec<CardId> },
    /// One page of the archive: `branch`'s cards (`None`: all), matching `query` (a card
    /// number or part of a title). Answered with ArchivePage.
    ListArchive { project: ProjectId, branch: Option<String>, query: String, page: u32, per_page: u32 },
    /// What deleting the card would do (PLAN-32 32.3.3): answered with DeletePreview, then
    /// again with the sizes.
    DeletePreview { project: ProjectId, card: CardId },
    /// The background jobs (answered with Jobs; windows also get them on connect).
    GetJobs,
    /// Retry, skip, dismiss or restore a background job.
    JobAction { job: JobId, action: JobAction },
    /// The kept backups of deleted branches (`tasktrail deleted`): `list`, `restore`
    /// (`as_name`: another branch name) or `forget`. Answered with Backups.
    Deleted {
        project: ProjectId,
        action: DeletedAction,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<CardId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        as_name: Option<String>,
    },
    /// Story, plan and timeline, read when a card is opened.
    GetCard { project: ProjectId, card: CardId },
    AddBoard { project: ProjectId, branch: String, stage: Stage },
    /// A regular column, named by the user, after Work in Progress.
    AddColumn { project: ProjectId, name: String },
    /// The repo's branches, to pick one for a new branch column (answered with RepoBranches).
    ListBranches { project: ProjectId },
    RemoveBoard { project: ProjectId, board: BoardId },
    /// Show a column as a thin strip (or full width again); kept with the boards.
    MinimizeBoard { project: ProjectId, board: BoardId, minimized: bool },
    /// Change the project's shown name (its id stays).
    RenameProject { project: ProjectId, name: String },

    // --- settings, groups (build step 3) ---
    SetProjectSettings { project: ProjectId, settings: Box<ProjectSettings> },
    /// Global settings and linked groups.
    GetConfig,
    SetGlobalSettings { settings: Box<GlobalSettings> },
    /// One setting, of `project` or else of all projects: `path` (a JSON pointer) becomes
    /// `value` if it still is `was`, what the user saw. Everything else stays as it is now.
    /// Answered with `SettingSaved`.
    ChangeSetting { project: Option<ProjectId>, path: String, was: serde_json::Value, value: serde_json::Value, request: u64 },
    /// Replace the linked groups (checked before saving).
    SetGroups { groups: Groups },
    /// The agents' rules: all projects', and this project's (PLAN.md, section 23).
    GetRules { project: Option<ProjectId> },
    /// Replace a rules file: this project's, or all projects' when `project` is `None`.
    SetRules { project: Option<ProjectId>, rules: Box<RulesFile> },
    /// The project's shared dependencies: its drive, store folder, check and disk use
    /// (PLAN-31, for the settings group).
    GetDepsStatus { project: ProjectId },
    /// "Move existing copies": copies in old store folders on the same drive go into the
    /// folders in use now (PLAN-31, 31.3.2).
    MoveDepsCopies,

    // --- workspaces and dev servers (build step 4) ---
    /// Branches to choose from for a card's workspace.
    GetBranches { project: ProjectId, card: CardId },
    /// Make the card's workspace; a card in Planning then moves to Work in Progress.
    StartWork { project: ProjectId, card: CardId, choice: WorkChoice },
    /// Clone the card onto Planning, to do the same task again on another branch (another
    /// client's version of the project): the clone's worktree is made now, from `choice`,
    /// and it stays on Planning. Its agents get the original's work as context.
    CloneCard { project: ProjectId, card: CardId, choice: WorkChoice },
    /// Make the worktree of a card on Planning from `choice`: it stays on Planning, and its
    /// Planner starts there (the Planner plans from the code as it is).
    PrepareWork { project: ProjectId, card: CardId, choice: WorkChoice, cols: u16, rows: u16 },
    /// Start the card's dev server (or open it if its port already answers).
    RunDev { project: ProjectId, card: CardId },
    StopDev { project: ProjectId, card: CardId },
    /// Where the card's app runs, checked now (`tasktrail dev url`; answered with DevUrl).
    GetDevUrl { project: ProjectId, card: CardId },
    OpenWorkspace { project: ProjectId, card: CardId, target: OpenTarget },
    /// Make the card's worktree again from its branch, when its folder is gone.
    RecreateWorktree { project: ProjectId, card: CardId },
    /// Run the project's checks in the card's worktree now (as when the Worker finishes).
    RunChecks { project: ProjectId, card: CardId },

    // --- card agents (build step 5) ---
    /// Start the card's agent for the role, resume it, or return the running one
    /// (answered with SessionStarted; it works in the background, no window opens it). A Worker over the "agents at once"
    /// limit waits in the queue instead (answered with AgentQueued; PLAN.md, section 22).
    StartAgent { project: ProjectId, card: CardId, role: AgentRole, cols: u16, rows: u16 },
    /// Give the card to one of the user's agents, on a board with no agent of its own
    /// (PLAN.md, 45): it starts there (answered as StartAgent), and the card stays. `agent`:
    /// its name, or a ready-made one's, which is added to the rules. `note`: for this run.
    GiveAgent {
        project: ProjectId,
        card: CardId,
        agent: String,
        #[serde(default)]
        note: String,
        cols: u16,
        rows: u16,
    },
    /// Makes a card a part of `parent` (`""`: of none), and says which cards it needs done
    /// first. One left out stays as it is.
    LinkCard {
        project: ProjectId,
        card: CardId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<CardId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        needs: Option<Vec<CardId>>,
    },
    /// What the card's agents propose (PLAN.md, 45.6): answered with `Changes`, as the three
    /// after it are.
    GetChanges { project: ProjectId, card: CardId },
    /// Applies these, in this order. What doesn't fit any more stays, and says why.
    ApplyChanges { project: ProjectId, card: CardId, ids: Vec<u32> },
    /// The user's own words for a proposed card or story.
    EditChange { project: ProjectId, card: CardId, id: u32, title: Option<String>, story: Option<String> },
    /// Empty `ids`: all of them.
    DropChanges { project: ProjectId, card: CardId, ids: Vec<u32> },
    /// The list goes back to its agent, which starts again with the comment.
    SendBackChanges { project: ProjectId, card: CardId, comment: String, cols: u16, rows: u16 },
    /// The agent of a board that has none of its own; `None` takes it away. `on_arrival`: it
    /// starts when a card arrives there.
    SetBoardAgent { project: ProjectId, board: BoardId, agent: Option<String>, on_arrival: bool },
    /// Go back to one of the card's earlier agent sessions (`n`, PLAN.md 23.5): the card
    /// takes that session's CLI and model for its role, then it starts as StartAgent does.
    ResumeSession { project: ProjectId, card: CardId, n: u32, cols: u16, rows: u16 },
    /// The text of an agent session's output (answered with SessionLog).
    GetSessionLog { project: ProjectId, card: CardId, n: u32 },
    /// The card's prompt (PLAN.md, section 58): the text with its `{{card.…}}`, and the
    /// template `{{card.template}}` stands for (`None`: the default for the card's kind),
    /// used from its agent's next start. Saving it on a card with a story makes it ready.
    SetCardPrompt { project: ProjectId, card: CardId, prompt: String, template: Option<String> },
    /// What `role` would be given for this prompt, before it is saved (PromptPreview).
    PreviewPrompt { project: ProjectId, card: CardId, role: AgentRole, prompt: String, template: Option<String> },
    /// The card's model for a role (`None`: the default); it also becomes the default.
    SetCardModel { project: ProjectId, card: CardId, role: AgentRole, model: Option<String> },
    /// How hard the card's agent thinks on a CLI (`None`: as the settings say), from its next
    /// start. Only this card's: the settings stay as they are.
    SetCardEffort { project: ProjectId, card: CardId, role: AgentRole, provider: Provider, effort: Option<String> },
    /// The card's provider for a role (`None`: the default one). A change clears the card's
    /// model for the role; send SetCardModel after it.
    SetCardProvider { project: ProjectId, card: CardId, role: AgentRole, provider: Option<Provider> },
    /// Switch a card's agent to another CLI and model, and carry its work over (PLAN-30.md,
    /// 30.17a): `role` (`None`: the running one, else the card's next one), or every agent
    /// of the card with `all`. A running agent switches between turns, or at its turn's end;
    /// `now` cuts the turn off. Answered with Switched.
    SwitchAgent { project: ProjectId, card: CardId, role: Option<AgentRole>, all: bool, provider: Provider, model: Option<String>, now: bool },
    /// Which agent CLIs are installed, and their models (answered with Providers; checked
    /// once, then cached; `refresh` checks again).
    ListProviders { refresh: bool },
    /// Open an agent's own instructions file (`agents\<agent>.md` in the data folder) in
    /// the editor, made empty first when it isn't there.
    OpenAgentFile { role: AgentRole },
    /// Open a rules file (`rules.toml`) in the editor: a project's own, else the one for all
    /// projects; made first when it isn't there.
    OpenRulesFile { project: Option<ProjectId> },
    /// The card's priority in the Worker queue (PLAN.md, section 22).
    SetCardPriority { project: ProjectId, card: CardId, priority: Priority },
    /// The user takes an open finding (`F3`) as it is.
    AcceptFinding { project: ProjectId, card: CardId, id: String },
    /// The card's own review gate; `None`: the project's.
    SetCardGate { project: ProjectId, card: CardId, gate: Option<tasktrail_core::settings::ReviewGate> },
    /// Take the card's waiting Worker out of the queue.
    LeaveQueue { project: ProjectId, card: CardId },

    // --- merges and placements (build step 6) ---
    /// Commit an open merge whose conflicts are resolved (or whose hook passes now).
    FinishMerge { project: ProjectId, card: CardId, branch: String },
    /// Abort an open merge and remove its worktree.
    CancelMerge { project: ProjectId, card: CardId, branch: String },
    /// Open an open merge's worktree in the editor, to resolve its conflicts.
    OpenMerge { project: ProjectId, card: CardId, branch: String },
    /// Fetch, then check which branches every card is in.
    Refresh { project: ProjectId },
    /// Build step 10: open the card's branch in these other projects of the linked group.
    OpenAlso { project: ProjectId, card: CardId, repos: Vec<String> },
    /// Clean up a finished card: without `confirm` the daemon answers with a CleanupPlan.
    CleanUpCard { project: ProjectId, card: CardId, confirm: bool },
    /// Search VivaOS by code or title: headers only (answered with SearchResults). In
    /// `tracker_project` (a VivaOS project's name), else every project.
    SearchCards {
        project: ProjectId,
        query: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tracker_project: Option<String>,
    },
    /// VivaOS adapter (build step 9): a card from VivaOS onto To do: the one `item` names
    /// (by its VivaOS id when known: a code can repeat across VivaOS projects).
    FetchCard { project: ProjectId, item: TrackerRef },
    /// The headers of several VivaOS codes in one run (answered with LookupResults;
    /// PLAN-29, 29.2), in `tracker_project`, else every project.
    LookupCards {
        project: ProjectId,
        codes: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tracker_project: Option<String>,
    },
    /// Several VivaOS cards onto To do at once: each lands (CardChanged) or fails
    /// (FetchFailed) by itself (PLAN-29, 29.2).
    FetchCards { project: ProjectId, items: Vec<TrackerRef> },
    /// Where tasks are, across projects (`tasktrail -f`; PLAN-29, 29.3a). `projects` are
    /// project ids to search; empty: every project the daemon knows. Answered with Found.
    FindCards { ids: Vec<String>, projects: Vec<ProjectId> },
    /// `tasktrail editor attach` (PLAN-29, 29.7 C): an editor window opened this folder.
    /// Answered with EditorCard; while the connection stays, the window stays open.
    EditorOpened { path: String, editor: String },
    /// The attached window took or lost the focus.
    EditorFocus { focused: bool },
    /// Make a local task a VivaOS story in that project, at that status.
    MakeTrackerTask { project: ProjectId, card: CardId, tracker_project: String, status: String },
    /// "Commit & log": the project's log action, in the card's Worker or a short session.
    CommitAndLog { project: ProjectId, card: CardId, cols: u16, rows: u16 },
    /// Log time on the card's VivaOS task (suggested from its agents' working time).
    LogWork { project: ProjectId, card: CardId, minutes: u32, note: String },
    /// The task's time (PLAN-29, 29.8): the size the user picked (`z`; `None` clears it).
    SetCardSize { project: ProjectId, card: CardId, size: Option<TaskSize> },
    /// The buffer typed by hand in minutes (`b`; `None`: the size's buffer again).
    SetCardBuffer { project: ProjectId, card: CardId, minutes: Option<u32> },
    /// Time the tracker took, from outside (`tasktrail task logged`, run by the Commit &
    /// log skill): it counts as logged on the card.
    AddLogged { project: ProjectId, card: CardId, minutes: u32 },
    /// The VivaOS status rules of the project's destination branches.
    GetStatusRules { project: ProjectId },
    /// Set (or with `None` remove) one destination branch's status rule.
    SaveStatusRule { project: ProjectId, branch: String, rule: Option<StatusRule> },
    /// Merge the card into a destination board's branch, the way the user chose after a
    /// MergeChoice (build step 8).
    MergeCard {
        project: ProjectId,
        card: CardId,
        board: BoardId,
        mode: MergeMode,
        /// With `OwnCommits`: other cards sharing the branch whose commits are picked too.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        with: Vec<CardId>,
    },

    // --- the built-in resolver (build step 7) ---
    /// Load an open merge's conflicts (answered with ResolverOpened).
    OpenResolver { project: ProjectId, card: CardId, branch: String },
    /// Keep the resolver's choices to continue later (`None` forgets them).
    SaveResolver { project: ProjectId, card: CardId, branch: String, progress: Option<MergeProgress> },
    /// Write the files with these choices, stage them and commit the merge.
    ResolveCommit { project: ProjectId, card: CardId, branch: String, progress: MergeProgress },
    /// Ask Claude to resolve the conflicts (answered with ResolverFixes).
    ResolveWithClaude {
        project: ProjectId,
        card: CardId,
        branch: String,
        /// The conflicts with their current choices (`ConflictSession::describe`).
        conflicts: String,
        instruction: Option<String>,
        /// Claude's session to continue.
        session: Option<String>,
        model: Option<String>,
    },
    StopResolveClaude { project: ProjectId, card: CardId, branch: String },
}

/// What `tasktrail deleted` does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeletedAction {
    List,
    Restore,
    Forget,
}

/// Daemon → client.
/// A change to cards that an agent proposes (PLAN.md, 45.6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub id: u32,
    /// The agent's name.
    pub from: String,
    /// `new-1`: the card it makes, until it is made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What it does, in a few words.
    pub text: String,
    /// What is done when it is applied.
    pub msg: ClientMsg,
    /// The story (or the board) as it was when it was proposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Why it couldn't be applied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum DaemonMsg {
    Welcome { pid: u32, version: u32 },
    Sessions { list: Vec<SessionInfo> },
    SessionChanged { info: SessionInfo },
    SessionStarted { info: SessionInfo },
    SessionGone { session: SessionId },
    TermGrid { session: SessionId, cols: u16, rows: u16, lines: Vec<Line>, cursor: Cursor },
    TermRows { session: SessionId, rows: Vec<RowUpdate>, cursor: Cursor },
    /// Every row the session keeps, oldest first, the screen's last. `soft`: the rows that go
    /// on from the one above (the terminal wrapped a long line).
    TermHistory { session: SessionId, lines: Vec<Line>, soft: Vec<u32> },
    /// A notification for this session was clicked: show it.
    OpenSession { session: SessionId },
    Pong { id: u64 },
    Status(DaemonStatus),
    Error { message: String },
    /// The answer to `ChangeSetting`; `error`: why nothing was saved.
    SettingSaved { request: u64, error: Option<String> },
    /// Sent after `Config`: the data folder TaskTrail moves to at its next start, if it
    /// isn't the one in use.
    RestartPending { data_folder: Option<String> },

    // --- projects, boards, cards (build step 2) ---
    /// The whole project, once, when it is opened. Changes follow as the messages below.
    ProjectOpened { project: ProjectView },
    /// The answer to `FindProject`: the project's info and boards, with no cards.
    ProjectFound { project: ProjectMeta, boards: Vec<Board> },
    /// The registered projects, with their agents running now.
    Projects { list: Vec<ProjectEntry> },
    /// The path is not in a git repo, or the repo is not a TaskTrail project yet.
    NoProject { path: String, repo_root: Option<String>, reason: String },
    ProjectInitialized { project: ProjectMeta, created: bool },
    BoardsChanged { project: ProjectId, boards: Vec<Board> },
    /// The project's info changed (it was renamed).
    ProjectChanged { project: ProjectMeta },
    /// Branches for the workspace dialog.
    Branches { project: ProjectId, card: CardId, list: BranchList },
    /// The repo's branches, for the "add a column" dialog.
    RepoBranches { project: ProjectId, list: BranchList },
    /// A step of making a workspace, to show while it runs.
    WorkProgress { project: ProjectId, card: CardId, text: String },
    /// The daemon is making the card's worktree, and how far it is; `None`: it is done, or
    /// failed. To every window on the project, and to one that opens it meanwhile.
    Making { project: ProjectId, card: CardId, text: Option<String> },
    /// A workspace is ready (the card itself comes as CardChanged); notes to show.
    WorkDone { project: ProjectId, card: CardId, notes: Vec<String> },
    /// A merge ran to its end (merged, conflicts or failed): its progress text goes.
    MergeDone { project: ProjectId, card: CardId },
    /// Something worth a line in the status bar.
    Notice { text: String },
    /// Every background job (PLAN-32 32.3.8): on connect, on GetJobs, and to every window
    /// when a job starts, changes state or ends.
    Jobs { jobs: Vec<Job> },
    /// A folder removal's progress (at most four times a second).
    JobProgress { job: JobId, step: u32, done: u64, total: u64, bytes: u64 },
    /// What deleting a card would do; `sized` once the sizes are in.
    DeletePreview { project: ProjectId, card: CardId, preview: DeletePreview },
    /// The kept backups of deleted branches, and what an action did.
    Backups { project: ProjectId, list: Vec<Backup>, #[serde(default)] notes: Vec<String> },
    /// A failed job's notification was clicked: show the Background jobs screen.
    OpenJobs,
    /// The agent CLIs, on ListProviders.
    Providers { list: Vec<ProviderInfo> },
    /// The CLIs at their usage limit now (PLAN-30.md, 30.17b), sent to every window when it
    /// changes and when one connects: the board's banner.
    Limits { list: Vec<UsageLimit> },
    /// What a SwitchAgent did, one line per agent switched (PLAN-30.md, 30.17a).
    Switched { project: ProjectId, card: CardId, text: String },
    /// StartAgent couldn't start the Worker now: every slot is taken by a Worker that
    /// isn't idle, so it waits in the queue at `position` (1: next). `waits`: it waits for
    /// its shared worktree instead (PLAN.md, 23.6), and why.
    AgentQueued {
        project: ProjectId,
        card: CardId,
        role: AgentRole,
        position: u32,
        limit: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        waits: Option<String>,
    },
    /// The Worker queue, in the order the Workers will start (sent when a project opens
    /// and whenever it changes). Cards in it show as queued, with their place.
    Queue { list: Vec<QueuedAgent> },
    /// The Planner wrote a new plan for the card.
    PlanChanged { project: ProjectId, card: CardId, plan: String },
    /// The agents' rules (answer to GetRules, and to every window after a change).
    Rules(Box<RulesView>),
    /// Answer to GetDepsStatus.
    DepsStatus { project: ProjectId, status: DepsStatusView },
    /// Sent on GetConfig, and to every window when global settings or groups change.
    Config { settings: GlobalSettings, groups: Groups },
    CardChanged { project: ProjectId, card: CardMeta },
    /// The card a `CreateCard` with this `request` made (sent after its CardChanged, to the
    /// window that asked).
    CardCreated { project: ProjectId, request: String, card: CardId },
    CardRemoved { project: ProjectId, card: CardId },
    /// What an agent asked for waits on `card`'s list for the user. `name`: its new card.
    Proposed { card: CardId, name: Option<String>, text: String },
    /// The card's list of proposed changes.
    Changes { project: ProjectId, card: CardId, list: Vec<Change> },
    /// The answer to ListArchive. `page` (from 0) is within `pages`; `total`: the matches.
    ArchivePage { project: ProjectId, branch: Option<String>, query: String, page: u32, pages: u32, total: u32, cards: Vec<ArchivedCard> },
    /// Cards went into the archive or came back: a window showing it asks again.
    ArchiveChanged { project: ProjectId },
    /// The card's addresses (`GetDevUrl`); `why` it has none (PLAN-29, 29.10).
    DevUrl { project: ProjectId, card: CardId, urls: Option<tasktrail_core::urls::TaskUrls>, why: Option<String> },
    /// The answer to PreviewPrompt: the prompt up to TaskTrail's own part.
    PromptPreview { card: CardId, text: String },
    CardDetail {
        project: ProjectId,
        card: CardMeta,
        story: String,
        plan: Option<String>,
        timeline: Vec<TimelineEvent>,
        /// The last report of each of the user's agents.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reports: Vec<tasktrail_core::channel::Message>,
    },
    /// What TaskTrail did with an agent's event, as the agent is told it.
    AgentAnswer { ok: bool, text: String },
    /// `tasktrail agent`'s message was read: TaskTrail has it, and answers once the event
    /// loop has handled it (PLAN-34 34.3.5 item 5).
    Received,
    /// One agent session's output as text, or why it can't be read.
    SessionLog { project: ProjectId, card: CardId, n: u32, text: Result<String, String> },
    /// What cleaning up the card would do, and what stops it.
    CleanupPlan { project: ProjectId, card: CardId, steps: Vec<String>, blocked: Vec<String> },
    /// A VivaOS card could not be loaded: its tile goes from the board.
    FetchFailed { project: ProjectId, code: String, message: String },
    /// VivaOS cards matching a search (headers only), or why the search failed.
    SearchResults { project: ProjectId, query: String, result: Result<Vec<CardHit>, String> },
    /// One header per code of a LookupCards, in its order (`missing`: VivaOS doesn't know
    /// it), or why the lookup failed.
    LookupResults { project: ProjectId, codes: Vec<String>, result: Result<Vec<CardHit>, String> },
    /// The answer to FindCards: a row per card found, in the order of the ids asked, and a
    /// row with no card for an id found nowhere. `searched`: how many projects were read.
    Found { hits: Vec<FoundCard>, searched: u32 },
    /// The answer to EditorOpened, and again when that card changes: the card whose
    /// worktree the window has, or None when the folder isn't a TaskTrail worktree.
    EditorCard { card: Option<EditorCardInfo> },
    /// The VivaOS status rules (answer to GetStatusRules, and after a save).
    StatusRules { project: ProjectId, rules: StatusRules },
    /// A move to a destination would bring other tasks' commits too: choose the whole
    /// branch or only the task's own commits (answered with MergeCard).
    MergeChoice {
        project: ProjectId,
        card: CardId,
        board: BoardId,
        branch: String,
        own: Vec<CommitLine>,
        other: Vec<CommitLine>,
        /// Other cards working on the same branch (PLAN.md, 23.6): the whole branch moves
        /// them along.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        sharing: Vec<SharingCard>,
        /// Sharing cards whose unmerged commits this card's own commits build on.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        needs: Vec<CardId>,
    },
    /// An open merge's conflicts, with the choices saved earlier.
    ResolverOpened { project: ProjectId, card: CardId, branch: String, session: ConflictSession, saved: Option<MergeProgress> },
    /// Claude's resolutions, or why there are none.
    ResolverFixes { project: ProjectId, card: CardId, branch: String, result: Result<FixOutcome, String> },
}

/// Another card on the same branch and worktree, as a merge choice names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharingCard {
    pub id: CardId,
    pub code: String,
    pub title: String,
    /// Its own commits the destination doesn't have yet.
    pub commits: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkChoice {
    /// Option B: a new branch from a source branch; `prefix` is remembered for next time.
    New { source: String, branch: String, prefix: String },
    /// Option A: an existing branch; `use_primary` accepts the user's own checkout.
    Existing { branch: String, use_primary: bool },
    /// Work in another card's worktree and branch, shared with it (PLAN.md, 23.6).
    Share { card: CardId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenTarget {
    Browser,
    Editor,
}

/// A registered project, as the project switcher lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectEntry {
    pub id: ProjectId,
    pub name: String,
    pub repo_path: String,
    /// Its repo folder is there.
    pub exists: bool,
    /// Its sessions running now, and how many of them wait for the user.
    pub running: u32,
    pub waiting: u32,
}

/// One row of `tasktrail -f`: the id asked and the card it named, if any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundCard {
    pub asked: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<FoundIn>,
}

/// What an editor's status bar shows about its card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorCardInfo {
    pub project: ProjectId,
    pub repo_path: String,
    pub id: CardId,
    pub code: String,
    pub title: String,
    pub board: String,
}

/// Where a found card is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundIn {
    pub project: ProjectId,
    pub project_name: String,
    pub repo_path: String,
    pub id: CardId,
    /// What the board shows: the tracker's code, else the id.
    pub code: String,
    pub title: String,
    pub board: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Destination branches the work is in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merged: Vec<String>,
    /// Its worktree is open in this editor now (PLAN-29, 29.7 C).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectView {
    pub meta: ProjectMeta,
    pub boards: Vec<Board>,
    pub cards: Vec<CardMeta>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub title: String,
    pub status: AgentStatus,
    /// Latest thing the agent did ("Edit src/main.rs"), from hooks.
    pub last_event: Option<String>,
    /// The agent CLI's own session id, when known.
    #[serde(alias = "claude_session_id")]
    pub agent_session_id: Option<String>,
    /// The CLI running it, for agent sessions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Provider>,
    /// The card whose dev server or agent this is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<CardId>,
    /// The card's agent role; `None` for a dev server or a plain session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<AgentRole>,
    /// The project it belongs to; the session list shows only the open project's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectId>,
}

/// A Worker waiting for a free slot (PLAN.md, section 22).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedAgent {
    pub project: ProjectId,
    pub card: CardId,
    pub role: AgentRole,
    /// 1: it starts next.
    pub position: u32,
}

/// An agent CLI as found on this machine (PLAN.md, section 19).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub provider: Provider,
    /// Its `--version`, when it runs.
    pub version: Option<String>,
    /// Why it can't be used ("not installed: ..."); `None` when it runs.
    pub problem: Option<String>,
    /// Models to offer, as the provider itself lists them (Claude Code's model picker,
    /// `opencode models`, Codex's `model/list`); empty: type one.
    pub models: Vec<String>,
    /// How the provider describes a model ("Opus 5.5 · claude-opus-5-5 · ..."), by name.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub labels: std::collections::BTreeMap<String, String>,
    /// The efforts a model takes, as the provider lists them, by the model's name.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub efforts: std::collections::BTreeMap<String, Vec<String>>,
}

impl ProviderInfo {
    pub fn installed(&self) -> bool {
        self.problem.is_none()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub pid: u32,
    pub uptime_secs: u64,
    pub ui_clients: usize,
    pub sessions: usize,
    /// Working set of the daemon process, in bytes (0 when unknown).
    pub memory_bytes: u64,
    /// What the daemon is doing now, across every project; finished work is left out.
    #[serde(default)]
    pub running: Vec<RunningOp>,
}

/// One thing the daemon is doing now: an open session, a queued Worker, a check run, a
/// workspace being made, a merge, a wait (`tasktrail daemon status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningOp {
    /// The project's name (its id when it isn't loaded); `None`: not tied to a project.
    pub project: Option<String>,
    pub card: Option<CardId>,
    /// What it is: "Worker", "Commit & log", "checks", "dev server", ...
    pub what: String,
    /// Its state: "working", "waiting for you", "queued (2nd)", "running", ...
    pub state: String,
    /// How long it has been in this state or running, in seconds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secs: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cursor {
    pub row: u16,
    pub col: u16,
    pub visible: bool,
    /// The input modes the program set; they travel with the cursor, which every
    /// screen update carries.
    #[serde(default)]
    pub modes: TermModes,
}

/// How a session's program wants mouse input (set with `CSI ? 1000 h` and friends).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseMode {
    /// No mouse reports: the wheel scrolls in the alternate screen only, as arrow keys.
    #[default]
    Off,
    /// Button presses.
    Press,
    /// Presses and releases.
    PressRelease,
    /// Presses, releases and moves while a button is down.
    Drag,
    /// Every move, too.
    Motion,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TermModes {
    pub mouse: MouseMode,
    /// Reports in the SGR encoding (`CSI < b ; x ; y M`), else the old byte one.
    pub sgr_mouse: bool,
    /// Full-screen programs (an editor, `less`) use the alternate screen.
    pub alt_screen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowUpdate {
    pub row: u16,
    pub line: Line,
}

/// One screen row as runs of text with the same style. Trailing blanks are dropped.
pub type Line = Vec<Span>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub text: String,
    #[serde(default, skip_serializing_if = "is_default")]
    pub style: CellStyle,
    /// The cells the span takes in the agent's terminal, when that isn't what its text
    /// measures: one letter that the terminal put in more than one cell (Bangla `কি`, a
    /// consonant and its vowel sign, one cell each). 0: as wide as its text. Front ends
    /// draw the next span after this many cells, so the window lines up with the agent's.
    #[serde(default, skip_serializing_if = "is_default")]
    pub cells: u16,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CellStyle {
    #[serde(default, skip_serializing_if = "is_default")]
    pub fg: Color,
    #[serde(default, skip_serializing_if = "is_default")]
    pub bg: Color,
    /// Bit flags: see the `BOLD` ... `INVERSE` constants.
    #[serde(default, skip_serializing_if = "is_default")]
    pub flags: u8,
}

impl CellStyle {
    pub const BOLD: u8 = 1;
    pub const ITALIC: u8 = 2;
    pub const UNDERLINE: u8 = 4;
    pub const INVERSE: u8 = 8;

    pub fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Color {
    #[default]
    Default,
    /// 256-color palette index.
    Idx(u8),
    Rgb(u8, u8, u8),
}

fn is_default<T: Default + PartialEq>(v: &T) -> bool {
    *v == T::default()
}

/// One message as a JSON line.
pub fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
    let mut out = serde_json::to_vec(msg).expect("protocol messages always serialize");
    out.push(b'\n');
    out
}

pub fn decode<'a, T: Deserialize<'a>>(line: &'a str) -> serde_json::Result<T> {
    serde_json::from_str(line.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let msg = ClientMsg::TermInput { session: "s1".into(), data: "\u{1b}[A".into() };
        let line = encode(&msg);
        assert_eq!(*line.last().unwrap(), b'\n');
        let back: ClientMsg = decode(std::str::from_utf8(&line).unwrap()).unwrap();
        assert!(matches!(back, ClientMsg::TermInput { data, .. } if data == "\u{1b}[A"));
    }

    #[test]
    fn default_styles_are_left_out() {
        let span = Span { text: "hi".into(), ..Span::default() };
        assert_eq!(serde_json::to_string(&span).unwrap(), r#"{"text":"hi"}"#);
        let red = Span {
            text: "x".into(),
            style: CellStyle { fg: Color::Idx(1), bg: Color::Rgb(1, 2, 3), flags: CellStyle::BOLD },
            cells: 2,
        };
        let json = serde_json::to_string(&red).unwrap();
        assert_eq!(serde_json::from_str::<Span>(&json).unwrap(), red);
    }
}

/// A project's shared dependencies, as the settings group shows them (PLAN-31, 31.3.15).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepsStatusView {
    pub lines: Vec<String>,
    /// Why no store folder can be used, when that is so.
    pub refused: Option<String>,
    /// A folder on the right drive, for a one-confirm fix.
    pub suggestion: Option<String>,
    /// That drive (`D:`), for "the folder for that whole drive".
    pub drive: Option<String>,
}

/// The agents' rules files, as the Rules tab edits them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RulesView {
    pub global: RulesFile,
    pub global_path: String,
    /// The project these are for, with its own rules (none yet: empty).
    pub project: Option<ProjectId>,
    pub project_rules: RulesFile,
    pub project_path: Option<String>,
    /// A file that doesn't read: nothing is edited until it is fixed by hand.
    pub error: Option<String>,
    /// What is wrong with the rules; agents don't start until it is fixed.
    pub problems: Vec<String>,
}

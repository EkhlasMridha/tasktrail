//! Front-end state and behavior: the board, a card's details, dialogs, and the agent
//! sessions with their live window.
//!
//! The front end feeds in daemon messages, keys and its window size, draws what is here,
//! and sends the returned messages. All decisions live here, so a GPUI app behaves the same
//! (PLAN.md, section 3).

use tasktrail_proto::{
    BoardId, CardId, ClientMsg, DaemonMsg, SessionId, SessionInfo, TimelineEvent,
};

pub mod settings_edit;
mod settings_screen;
pub mod rules_screen;
pub mod links_screen;
pub mod agents;
pub mod board_events;
pub mod card_agents;
pub mod busy;
mod merges;
mod filters;
pub mod linked;
mod resolver;
pub mod tracker;
pub use merges::StageStep;
pub use resolver::{gutter_w, is_current, layout, pending_text, Area, ResLayout, ResPopup, ResolverView};
mod work_dialog;
mod move_many;
pub mod archive;
pub mod delete_dialog;
pub mod jobs_screen;
mod history;
mod projects;
mod mouse;
mod text_select;
pub mod log_view;
pub mod model_pick;
pub mod switch;
pub mod changes;
pub mod give;
mod parts;
pub mod worktree;

use crate::board::{Column, ColumnKind, ProjectModel};
use crate::columns::{ColumnChoice, ColumnResult};
use crate::settings::{ConfigView, Tab};
use crate::keys::{terminal_bytes, Key, KeyCode};
use crate::term::TermView;
use crate::text::{TextArea, TextInput};

/// What the front end should do after an input.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Send(ClientMsg),
    Quit,
    /// Put this text on the clipboard (29.4): the front end writes OSC 52 and the
    /// system clipboard.
    Copy(String),
    /// Open a folder in Explorer, Finder or the file manager (PLAN-32 32.3.9).
    OpenFolder(String),
    /// Run `tasktrail <args>` in a new terminal window (`w` on the Background jobs screen).
    NewWindow(Vec<String>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Screen {
    #[default]
    Board,
    /// The selected card's details.
    Card,
    /// Agent sessions (build step 1); they move onto cards in step 5.
    Sessions,
    /// Project and global settings, linked groups.
    Settings,
    /// The built-in conflict resolver for a card's open merge.
    Resolver,
    /// Background jobs (PLAN-32 32.3.9): `t`, or `tasktrail jobs` on its own.
    Jobs,
    /// A branch column's archived cards (PLAN-39): `Ctrl+O`.
    Archive,
}

#[derive(Debug, Clone, Default)]
pub enum ProjectStatus {
    #[default]
    Loading,
    Open(Box<ProjectModel>),
    /// Not in a git repo, or the repo is not a project yet.
    Missing { reason: String, repo_root: Option<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Title,
    /// The optional task number, only for a new task (PLAN-29, 29.3b).
    Number,
    Story,
}

#[derive(Debug, Clone)]
pub struct TaskForm {
    /// The card being edited; `None` for a new task.
    pub editing: Option<CardId>,
    pub title: TextInput,
    pub story: TextArea,
    pub focus: Field,
    /// Waiting for the card's story before it can be edited.
    pub loading: bool,
    /// A new task's number (empty: made as usual, `TT-<n>` or the work log's `NV-` id).
    pub number: TextInput,
    /// The typed number looks like a VivaOS code: asking whether to make it local anyway.
    pub asking_code: bool,
}

impl TaskForm {
    pub fn new_task() -> TaskForm {
        TaskForm {
            editing: None,
            title: TextInput::default(),
            story: TextArea::default(),
            focus: Field::Title,
            loading: false,
            number: TextInput::default(),
            asking_code: false,
        }
    }

    /// Tab's order: Title, Task number (new tasks only), Story.
    fn next_field(&self, back: bool) -> Field {
        let order: &[Field] = if self.editing.is_none() { &[Field::Title, Field::Number, Field::Story] } else { &[Field::Title, Field::Story] };
        let i = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let n = order.len();
        order[if back { (i + n - 1) % n } else { (i + 1) % n }]
    }
}

/// The hint under a new task's number field.
pub const TASK_NUMBER_HINT: &str = "for a task that isn't in VivaOS, e.g. BUG-12; leave empty for TT-<n>";
/// Asked when a typed number looks like a VivaOS code.
pub const TASK_CODE_QUESTION: &str =
    "This looks like a VivaOS code. If it is in VivaOS, import it with i so its story and status come along. Make it a local task anyway? y/n";

#[derive(Debug, Clone)]
pub enum Dialog {
    /// `Ctrl+A` on a branch column (PLAN-39): by a number, or by picking.
    ArchiveMenu { plan: Box<archive::ArchivePlan>, index: usize },
    /// How many cards to archive from the bottom of the column.
    ArchiveCount { plan: Box<archive::ArchivePlan>, number: String },
    ArchiveConfirm { name: String, cards: Vec<CardId> },
    Task(TaskForm),
    /// `d`: delete a card, with checkboxes for what goes with it (PLAN-32 32.3.2).
    Delete(Box<delete_dialog::DeleteDialog>),
    /// Adding a column (`b`): a branch, or a regular one.
    AddColumn(Box<crate::columns::AddColumnForm>),
    /// `Y`: which column the clone of `card` goes to (name of each: `boards`).
    CloneTo { card: CardId, boards: Vec<(BoardId, String)>, index: usize },
    /// A column's name and settings (`,`).
    BoardSettings(Box<crate::columns::BoardForm>),
    ConfirmRemoveBoard {
        board: BoardId,
        name: String,
        /// One of the user's agents works there: the agent goes too.
        agent: bool,
    },
    RenameProject { name: TextInput },
    /// `/` on the settings screen: find a setting from any tab.
    SettingsSearch { input: TextInput, index: usize },
    /// Enter on a setting: its editor.
    SettingEdit(Box<settings_edit::SettingEdit>),
    /// Typing a value on the settings screen.
    Input { purpose: InputPurpose, title: String, input: TextInput },
    /// Removing a linked group, or one project from it.
    ConfirmGroupRemove { group: String, project: Option<String> },
    /// Removing an agent rule (the shown rule's place in its list).
    ConfirmRuleRemove { index: usize, name: String },
    /// Remove one of the user's agents (its board becomes a regular column).
    ConfirmAgentRemove { name: String },
    /// Which type the new agent is: 0 a column agent, 1 a card agent.
    NewAgentType { index: usize },
    /// The cards of one shared worktree (`key`: its folder); `card` is the chosen one.
    Worktree { key: String, card: CardId, index: usize },
    /// The parts of a card, below the card it is a part of itself.
    Parts { card: CardId, index: usize },
    /// Choosing a card's branch and worktree.
    Work(Box<crate::work::WorkForm>),
    /// Open the card's branch in other projects of the linked group (`A`).
    AlsoOpen { card: CardId, group: String, options: Vec<linked::AlsoOption>, index: usize },
    /// What cleaning up a card does (`D`); `blocked` stops it.
    Cleanup { card: CardId, steps: Vec<String>, blocked: Vec<String> },
    /// Searching VivaOS for a card to fetch (`i`).
    Fetch(Box<tracker::FetchForm>),
    /// A destination branch's VivaOS status rule (`v`).
    StatusRule(Box<tracker::RuleForm>),
    /// Making a local task a VivaOS story (`T`).
    MakeTask(Box<tracker::MakeTaskForm>),
    /// Running a card's agent: role, provider, model and the prompt (`c`, `p`).
    Agent(Box<agents::AgentForm>),
    /// A merge would bring other tasks' commits, or other cards share the branch: the
    /// whole branch (0), only the task's own (1), or its own and those of the sharing
    /// cards it builds on (2, only with `needs`).
    MergeChoice {
        card: CardId,
        board: BoardId,
        branch: String,
        own: Vec<tasktrail_proto::CommitLine>,
        other: Vec<tasktrail_proto::CommitLine>,
        sharing: Vec<tasktrail_proto::SharingCard>,
        needs: Vec<CardId>,
        index: usize,
    },
    /// Logging time on the card's tracker task (`U`).
    LogWork(Box<crate::worklog::LogForm>),
    /// Switching to another project (`P`); `None` until the daemon sends the list.
    Projects { list: Option<Vec<tasktrail_proto::ProjectEntry>>, index: usize },
    /// Picking a model setting from the models its provider lists.
    ModelPick(model_pick::ModelPick),
    /// The keys, grouped; `scroll` is the first line shown.
    Help { scroll: u16 },
    /// `c` on a card whose Worker waits for a slot: take it out of the queue?
    LeaveQueue { card: CardId, position: u32 },
    /// Switching one of the card's agents to another CLI (`O`, PLAN-30.md 30.17a).
    Switch(Box<switch::SwitchForm>),
    /// Giving a card, or a board's cards, to one of the user's agents (`@`, PLAN.md 45).
    Give(Box<give::GiveForm>),
    /// The changes an agent proposes for cards.
    Changes(Box<changes::ChangesForm>),
    /// The card's agents (`c`): the running ones first; empty says none ran yet.
    CardAgents { card: CardId, index: usize },
    /// Stop the card's running agent (`Q`, ■ on its tile, `x` in its agents)?
    StopAgent { card: CardId, role: tasktrail_proto::AgentRole, session: SessionId },
    /// Going back to a session of a finished card: the card moves to `to` for it.
    ConfirmResume { card: CardId, n: u32, role: tasktrail_proto::AgentRole, to: String },
    /// Moving a card stops the agent of the board it leaves (PLAN.md 27): asked first while
    /// that agent is working.
    ConfirmMove { card: CardId, board: BoardId, index: Option<u32>, role: tasktrail_proto::AgentRole, to: String },
    /// Moving a To do card onto Planning starts the Planner: asked first (y plans it now,
    /// m only moves it).
    ConfirmPlan { card: CardId, board: BoardId, index: Option<u32> },
    /// Moving several cards together (PLAN-37 37.2) asks once, when agents stop, cards are
    /// merged or To do cards could start their Planners (`planners`: y starts them, m only
    /// moves). `text` says what happens; `note` names the cards that stay.
    ConfirmBatch { cards: Vec<CardId>, board: BoardId, planners: Vec<CardId>, text: String, note: Option<String> },
    /// A board event, new or changed (Settings → Board events, PLAN.md 26).
    MoveEvent(Box<board_events::MoveEventForm>),
    /// Removing a board event: asks first.
    ConfirmMoveEventRemove { index: usize, line: String },
    /// The card's agent sessions, newest first (`H` in the card view).
    Sessions { card: CardId, index: usize },
    /// One session's output; `None` until it arrives.
    SessionLog { card: CardId, n: u32, title: String, text: Option<Result<String, String>>, scroll: u16 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputPurpose {
    NewGroup,
    /// Add this repo to the group, under the typed name.
    JoinGroup(String),
    /// The shown agent's job.
    RuleJob,
    /// An agent rule as one line: a new one (`None`), or the one at this place.
    RuleEdit(Option<usize>),
    /// A call to check against the shown agent's rules.
    RuleTest,
    /// The name of a new agent with a board of its own.
    NewAgent { column: bool },
    /// A row of the shown agent's access list: a new one (`None`), or the one at this place.
    Access(rules_screen::ListKind, Option<usize>),
    /// The branch a task is heading to; empty clears it.
    Target(CardId),
    /// How many tasks from the top of To do to plan at once (Ctrl+P).
    PlanNext,
    /// The name of the shown agent's own column.
    AgentBoard,
    /// A task's buffer in minutes; empty goes back to the size's table (29.8).
    Buffer(CardId),
}

/// Where the settings screen is.
#[derive(Debug, Clone, Default)]
pub struct SettingsView {
    pub tab: Tab,
    pub row: usize,
    /// The Rules tab shows this project's rules file (else all projects').
    pub rules_here: bool,
    /// The Rules tab shows the single settings under "Work on cards".
    pub cards_open: bool,
    /// The agent the Rules tab shows.
    pub rules_role: tasktrail_proto::RulesRole,
    /// The project and global tabs also list the rarely used settings (`a`).
    pub advanced: bool,
    /// The settings changed from this window, and what became of each.
    pub saves: Vec<settings_edit::Save>,
    /// Numbers the changes, so an answer finds its own.
    pub requests: u64,
    /// The data folder TaskTrail moves to at its next start.
    pub restart_pending: Option<String>,
    /// The field last selected on each settings list, to come back to.
    pub selected: Vec<(Tab, &'static str)>,
}

/// Picking a board for the selected card (`m`), and on the board the cards that go with
/// it (PLAN-37 37.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moving {
    /// The card `m` started on.
    pub card: CardId,
    pub target: usize,
    /// The cards that move: `card`, then those picked with Space or `a`.
    pub picked: Vec<CardId>,
    /// The column the picks come from, when `m` was pressed on the board; `None` for the
    /// card view's `m` and a drag, which move one card.
    pub from: Option<BoardId>,
}

impl Moving {
    /// One card, with no picking.
    pub fn one(card: CardId, target: usize) -> Self {
        Moving { picked: vec![card.clone()], card, target, from: None }
    }

    /// The card is one of those that move.
    pub fn has(&self, card: &str) -> bool {
        self.picked.iter().any(|c| c == card)
    }
}

#[derive(Debug, Clone, Default)]
pub struct CardView {
    pub id: CardId,
    pub story: Option<String>,
    pub plan: Option<String>,
    /// The last report of each of the user's agents.
    pub reports: Vec<tasktrail_core::channel::Message>,
    pub timeline: Vec<TimelineEvent>,
    pub scroll: u16,
}

#[derive(Debug, Default)]
pub struct App {
    // --- project and board ---
    /// The folder TaskTrail was started in.
    pub path: Option<String>,
    pub project: ProjectStatus,
    pub screen: Screen,
    pub dialog: Option<Dialog>,
    /// Selected column, and the selected row in each column.
    pub col: usize,
    rows: Vec<usize>,
    /// The card the selection follows when the board changes.
    focus: Option<CardId>,
    pub filter: TextInput,
    pub filtering: bool,
    pub moving: Option<Moving>,
    /// Cards being picked to archive.
    pub archiving: Option<archive::Archiving>,
    /// The archive screen.
    pub archive: archive::ArchiveView,
    /// A card held down with the mouse; dropping it on a column moves it there.
    drag: Option<mouse::Drag>,
    pub card: Option<CardView>,
    /// Global settings and groups, once asked for.
    pub config: Option<ConfigView>,
    /// The agent CLIs installed here, once asked for (PLAN.md, section 19).
    pub providers: Option<Vec<tasktrail_proto::ProviderInfo>>,
    /// The CLIs at their usage limit now (PLAN-30.md, 30.17b).
    pub limits: Vec<tasktrail_proto::UsageLimit>,
    /// Every background job, as the daemon lists them (PLAN-32 32.3.8).
    pub jobs: Vec<tasktrail_proto::Job>,
    /// The Background jobs screen's state.
    pub jobs_screen: jobs_screen::JobsScreen,
    /// The card whose workspace is being made.
    pub setting_up: Option<CardId>,
    /// Quick start (`W`) waiting for the branches, with no dialog shown.
    pub quick_form: Option<Box<crate::work::WorkForm>>,
    /// Work in flight per card, shown on its tile.
    pub busy: std::collections::HashMap<CardId, busy::Busy>,
    /// VivaOS cards being loaded onto To do.
    pub fetching: Vec<crate::board::PendingTile>,
    /// Counts `CreateCard` requests, for their `request` ids.
    requests: u64,
    pub settings: SettingsView,
    /// The built-in conflict resolver, while it is open.
    pub resolver: Option<Box<ResolverView>>,
    /// The agents' rules files, once asked for.
    pub rules: Option<tasktrail_proto::RulesView>,
    /// This project's shared dependencies, for the settings group (PLAN-31).
    pub deps_status: Option<tasktrail_proto::DepsStatusView>,
    /// The VivaOS status rules, once asked for.
    pub status_rules: Option<tasktrail_proto::StatusRules>,
    /// The VivaOS project the import dialog searched in last (`None`: every project).
    pub fetch_project: Option<String>,
    /// Workers waiting for a free slot, in every project, in the order they start.
    pub queue: Vec<tasktrail_proto::QueuedAgent>,

    // --- agent sessions ---
    pub sessions: Vec<SessionInfo>,
    pub selected: usize,
    /// The session whose live window is open, if any.
    pub attached: Option<SessionId>,
    /// The dev server's output held still, while the user scrolls or selects in it.
    pub log_view: Option<log_view::LogView>,
    /// How far the help can scroll, as the last drawing found (it wraps to the width).
    pub help_max: std::cell::Cell<u16>,
    /// The task view's rows as the last drawing wrapped them, and the text area's height,
    /// so a selection copies what was drawn (29.4).
    pub text_rows: std::cell::RefCell<Vec<crate::select::TextRow>>,
    pub text_height: std::cell::Cell<u16>,
    /// The task view's selection, or its cursor after `s`.
    pub select: Option<crate::select::TextSelect>,
    /// A drag that started in the task view's text is going on.
    pub text_drag: bool,
    /// The line each help section starts on, as the last drawing found (Tab jumps).
    pub help_groups: std::cell::RefCell<Vec<u16>>,
    /// The screen the live window was opened from: leaving it (Ctrl+]) goes back there.
    return_to: Option<Screen>,
    /// Cards whose agent was started in a batch: its session opens in the background,
    /// and the board stays in front.
    stay_on_board: std::collections::HashSet<CardId>,
    pub term: TermView,
    /// Size the front end can give the live window: (cols, rows).
    term_area: (u16, u16),
    /// Session to open as soon as the session list arrives (`tasktrail open <link>`).
    pending_open: Option<SessionId>,
    /// Card to open once its project is open (`tasktrail://card/...`, `tasktrail -f`).
    pending_card: Option<CardId>,

    /// One line of feedback for the status bar.
    pub message: Option<String>,
    pub daemon_pid: Option<u32>,

    // --- the board view, built once per change (PLAN-34 34.3.1) ---
    /// The last board view built, and what it was built from.
    view: std::cell::RefCell<Option<ViewCache>>,
    /// Bumped whenever something the board view is built from may have changed.
    view_gen: std::cell::Cell<u64>,
    /// Cards that changed in place since the view was built: only their rows are made again.
    view_patch: std::cell::RefCell<Vec<CardId>>,
    /// While the TUI takes a batch of daemon messages, the selection is fixed once after
    /// it, not after each one: each fix builds the board view (PLAN-34 34.3.1 step 2).
    batching: bool,
    fix_pending: bool,
    /// Each column's first tile shown, by board id: moved only when the selection leaves
    /// what is shown (PLAN-34 34.3.1 step 4).
    pub tile_scroll: std::cell::RefCell<std::collections::HashMap<String, usize>>,
    /// Tiles built and shown in the frame being drawn (the frame log's `tiles` line).
    pub tiles_built: std::cell::Cell<usize>,
    pub tiles_shown: std::cell::Cell<usize>,
}

/// A card's running sessions, for its row: its live agent (the last one listed), its first
/// Commit & log run, and whether its dev server runs.
#[derive(Default)]
struct CardSessions<'a> {
    agent: Option<&'a SessionInfo>,
    commit: Option<&'a SessionInfo>,
    dev: bool,
}

/// A board view and what it was built from: a newer generation, another filter or other
/// tiles on their way mean it is built again.
#[derive(Debug)]
struct ViewCache {
    gen: u64,
    filter: String,
    fetching: Vec<crate::board::PendingTile>,
    cols: std::sync::Arc<Vec<Column>>,
    /// Where each card's rows are: (column, row).
    index: std::collections::HashMap<CardId, Vec<(usize, usize)>>,
}

impl App {
    pub fn new(path: Option<String>, open: Option<SessionId>) -> Self {
        App { path, pending_open: open, ..App::default() }
    }

    /// Opens the board on a card of the project at `path` (PLAN-29, 29.3a).
    pub fn on_card(path: String, card: CardId) -> Self {
        App { path: Some(path), pending_card: Some(card), ..App::default() }
    }

    /// Messages to send right after connecting.
    pub fn on_connect(&self) -> Vec<Effect> {
        let mut out = vec![Effect::Send(ClientMsg::ListSessions)];
        if let Some(path) = &self.path {
            out.push(Effect::Send(ClientMsg::OpenProject { path: path.clone() }));
        }
        out
    }

    /// The open project uses the VivaOS adapter.
    pub fn uses_vivaos(&self) -> bool {
        self.model().is_some_and(|m| m.meta.settings.adapter == tasktrail_proto::Adapter::Vivaos)
    }

    pub fn model(&self) -> Option<&ProjectModel> {
        match &self.project {
            ProjectStatus::Open(m) => Some(m),
            _ => None,
        }
    }

    fn project_id(&self) -> Option<String> {
        self.model().map(|m| m.meta.id.clone())
    }

    /// The board columns as they are drawn (filter applied).
    ///
    /// Built once per change, not once per look (PLAN-34 34.3.1 step 2): the view is kept
    /// with what it was built from, and built again only when one of them moved.
    pub fn columns(&self) -> std::sync::Arc<Vec<Column>> {
        let filter = self.filter.text();
        let gen = self.view_gen.get();
        {
            let mut view = self.view.borrow_mut();
            if let Some(v) = view.as_mut().filter(|v| v.gen == gen && v.filter == filter && v.fetching == self.fetching) {
                let patch = std::mem::take(&mut *self.view_patch.borrow_mut());
                if patch.is_empty() || self.patch_view(v, &patch) {
                    // Debug builds compare the kept view with a fresh one now and then, so a
                    // change that misses the counters shows in the tests (34.4, risk 1).
                    if cfg!(debug_assertions) {
                        thread_local!(static LOOKS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) });
                        let n = LOOKS.with(|l| {
                            l.set(l.get() + 1);
                            l.get()
                        });
                        if n % 100 == 0 {
                            debug_assert_eq!(*v.cols, self.columns_untimed(), "the kept board view is stale");
                        }
                    }
                    return v.cols.clone();
                }
            }
        }
        if let Some(cols) = self.narrow_view(&filter, gen) {
            return cols;
        }
        self.view_patch.borrow_mut().clear();
        let timed = tasktrail_core::metrics::start();
        let cols = std::sync::Arc::new(self.columns_untimed());
        if let Some(t) = timed {
            let rows: usize = cols.iter().map(|c| c.cards.len()).sum();
            tasktrail_core::metrics::took("columns", t, format_args!("rows={rows}"));
        }
        let mut index: std::collections::HashMap<CardId, Vec<(usize, usize)>> = std::collections::HashMap::new();
        for (ci, col) in cols.iter().enumerate() {
            for (ri, row) in col.cards.iter().enumerate() {
                index.entry(row.id.clone()).or_default().push((ci, ri));
            }
        }
        *self.view.borrow_mut() = Some(ViewCache { gen, filter: filter.to_string(), fetching: self.fetching.clone(), cols: cols.clone(), index });
        cols
    }

    /// A filter typed further narrows the kept view instead of building it (PLAN-34 34.3.1
    /// step 6): with the same `in:` parts and text that only grew, every card the new
    /// filter keeps was kept before, so dropping rows gives what a build would.
    fn narrow_view(&self, filter: &str, gen: u64) -> Option<std::sync::Arc<Vec<Column>>> {
        if !self.view_patch.borrow().is_empty() {
            return None;
        }
        let model = self.model()?;
        let mut view = self.view.borrow_mut();
        let v = view.as_mut().filter(|v| v.gen == gen && v.fetching == self.fetching && v.filter != filter)?;
        let (old, new) = (crate::board::Filter::parse(&v.filter), crate::board::Filter::parse(filter));
        if old.inside != new.inside || old.outside != new.outside || !new.text.starts_with(&old.text) {
            return None;
        }
        let timed = tasktrail_core::metrics::start();
        let kept = std::mem::replace(&mut v.cols, std::sync::Arc::new(Vec::new()));
        let mut cols: Vec<Column> = std::sync::Arc::try_unwrap(kept).unwrap_or_else(|a| (*a).clone());
        for col in cols.iter_mut() {
            col.cards.retain(|row| model.cards.get(&row.id).is_some_and(|c| model.keeps(&new, c)));
        }
        if let Some(t) = timed {
            let rows: usize = cols.iter().map(|c| c.cards.len()).sum();
            tasktrail_core::metrics::took("columns", t, format_args!("rows={rows} narrowed=1"));
        }
        let mut index: std::collections::HashMap<CardId, Vec<(usize, usize)>> = std::collections::HashMap::new();
        for (ci, col) in cols.iter().enumerate() {
            for (ri, row) in col.cards.iter().enumerate() {
                index.entry(row.id.clone()).or_default().push((ci, ri));
            }
        }
        let cols = std::sync::Arc::new(cols);
        *v = ViewCache { gen, filter: filter.to_string(), fetching: self.fetching.clone(), cols: cols.clone(), index };
        if cfg!(debug_assertions) {
            debug_assert_eq!(*cols, self.columns_untimed(), "the narrowed board view differs from a fresh one");
        }
        Some(cols)
    }

    /// Makes the rows of cards that changed in place again in a built view; false when one
    /// of them can't be (it isn't in the view but is on a board now): the view is built.
    fn patch_view(&self, v: &mut ViewCache, cards: &[CardId]) -> bool {
        let Some(model) = self.model() else { return false };
        let timed = tasktrail_core::metrics::start();
        let cols = std::sync::Arc::make_mut(&mut v.cols);
        // A tile says whether its parts, and what it needs, are done: those go along.
        let mut all = cards.to_vec();
        for id in cards {
            all.extend(model.cards.get(id).and_then(|c| c.parent.clone()));
            // The parts show their card's title.
            all.extend(model.cards.get(id).map(|c| c.parts.clone()).unwrap_or_default().into_iter().filter(|p| model.cards.contains_key(p)));
            all.extend(model.cards.values().filter(|c| c.needs.contains(id)).map(|c| c.id.clone()));
        }
        for id in &all {
            let Some(card) = model.cards.get(id) else { return false };
            let Some(at) = v.index.get(id) else {
                // Not shown: fine while no board lists it (it may be on its way).
                if model.boards.iter().any(|b| b.card_ids.iter().any(|c| c == id)) {
                    return false;
                }
                continue;
            };
            for &(ci, ri) in at {
                let Some(board) = model.boards.iter().find(|b| b.id == cols[ci].board_id) else { return false };
                let mut row = model.row_of(card, board);
                self.decorate_one(&mut row);
                cols[ci].cards[ri] = row;
            }
        }
        if let Some(t) = timed {
            tasktrail_core::metrics::took("columns_patch", t, format_args!("cards={}", cards.len()));
        }
        true
    }

    /// One row's live parts, as [`App::columns_untimed`] adds them to every row.
    fn decorate_one(&self, row: &mut crate::board::CardRow) {
        let Some(model) = self.model() else { return };
        if row.ready {
            row.ready = model.cards.get(&row.id).is_some_and(|c| self.prompt_ready(c));
        }
        let mine = || self.sessions.iter().filter(|s| s.status.is_running() && s.card.as_deref() == Some(row.id.as_str()));
        row.running = mine().any(|s| s.role.is_none() && !tasktrail_proto::is_commit_session(s) && s.title.starts_with(tasktrail_proto::DEV_TITLE));
        if let Some(s) = mine().filter(|s| s.role.is_some()).last() {
            row.live = true;
            row.agent = Some((s.role.expect("agent"), s.status.clone()));
            row.activity = s.last_event.clone();
            row.provider = s.provider.or(row.provider);
        }
        row.committing = mine().find(|s| s.role.is_none() && tasktrail_proto::is_commit_session(s)).map(|s| s.status.clone());
        if !self.busy.is_empty() || self.setting_up.is_some() {
            row.busy = self.busy_text(&row.id);
        }
        let project = model.meta.id.as_str();
        let queued = self.queue.iter().find(|q| q.project == project && q.card == row.id);
        row.queued = queued.map(|q| q.position);
        row.queued_role = queued.map(|q| q.role);
    }

    /// Something the board view is built from may have changed: the next look builds it.
    pub fn view_changed(&self) {
        self.view_gen.set(self.view_gen.get() + 1);
    }

    fn columns_untimed(&self) -> Vec<Column> {
        let Some(model) = self.model() else { return Vec::new() };
        let mut cols = model.columns(&self.filter.text());
        // One pass over the sessions and the queue, then one lookup per row (PLAN-34
        // 34.3.1 step 3), instead of four scans of the session list per row.
        let mut by_card: std::collections::HashMap<&str, CardSessions> = std::collections::HashMap::new();
        for s in self.sessions.iter().filter(|s| s.status.is_running()) {
            let Some(card) = s.card.as_deref() else { continue };
            let e = by_card.entry(card).or_default();
            if s.role.is_some() {
                e.agent = Some(s);
            } else if tasktrail_proto::is_commit_session(s) {
                e.commit.get_or_insert(s);
            } else if s.title.starts_with(tasktrail_proto::DEV_TITLE) {
                e.dev = true;
            }
        }
        let project = model.meta.id.as_str();
        let mut queued: std::collections::HashMap<&str, (u32, tasktrail_proto::AgentRole)> = std::collections::HashMap::new();
        for q in self.queue.iter().filter(|q| q.project == project) {
            queued.entry(q.card.as_str()).or_insert((q.position, q.role));
        }
        for row in cols.iter_mut().flat_map(|c| c.cards.iter_mut()) {
            // Ready only while its template still exists.
            if row.ready {
                row.ready = model.cards.get(&row.id).is_some_and(|c| self.prompt_ready(c));
            }
            if let Some(cs) = by_card.get(row.id.as_str()) {
                row.running = cs.dev;
                if let Some(s) = cs.agent {
                    row.live = true;
                    row.agent = Some((s.role.expect("agent"), s.status.clone()));
                    row.activity = s.last_event.clone();
                    row.provider = s.provider.or(row.provider);
                }
                row.committing = cs.commit.map(|s| s.status.clone());
            }
            if !self.busy.is_empty() || self.setting_up.is_some() {
                row.busy = self.busy_text(&row.id);
            }
            row.queued = queued.get(row.id.as_str()).map(|q| q.0);
            row.queued_role = queued.get(row.id.as_str()).map(|q| q.1);
        }
        // Imported cards load onto To do (Planning, in a project made before it).
        let entry = cols.iter().position(|c| c.kind == ColumnKind::Todo).or_else(|| cols.iter().position(|c| c.kind == ColumnKind::Planning));
        if let Some(todo) = entry.map(|i| &mut cols[i]) {
            todo.pending = self.fetching.clone();
        }
        cols
    }

    /// The card has no worktree yet.
    pub fn has_no_worktree(&self, card: &str) -> bool {
        self.model().and_then(|m| m.cards.get(card)).is_some_and(|c| c.workspace.is_none())
    }

    /// The card's running Commit & log session.
    pub fn commit_session(&self, card: &str) -> Option<&SessionInfo> {
        self.sessions.iter().find(|s| s.card.as_deref() == Some(card) && s.status.is_running() && tasktrail_proto::is_commit_session(s))
    }

    /// The card's running dev server session.
    pub fn dev_session(&self, card: &str) -> Option<&SessionInfo> {
        self.sessions.iter().find(|s| s.card.as_deref() == Some(card) && s.status.is_running() && s.title.starts_with(tasktrail_proto::DEV_TITLE))
    }

    /// Selected row in column `col`.
    pub fn row(&self, col: usize) -> usize {
        self.rows.get(col).copied().unwrap_or(0)
    }

    pub fn selected_card(&self) -> Option<CardId> {
        let cols = self.columns();
        let col = cols.get(self.col).filter(|c| !c.minimized)?;
        col.cards.get(self.row(self.col)).map(|c| c.id.clone())
    }

    pub fn selected_session(&self) -> Option<&SessionInfo> {
        self.project_sessions().get(self.selected).copied()
    }

    pub fn attached_info(&self) -> Option<&SessionInfo> {
        let id = self.attached.as_ref()?;
        self.sessions.iter().find(|s| &s.id == id)
    }

    // --- daemon messages -----------------------------------------------------------

    /// Applies a daemon message. Returns what to send in reply and whether the screen
    /// changed (the front end redraws only then).
    pub fn on_daemon(&mut self, msg: DaemonMsg) -> (Vec<Effect>, bool) {
        let out = self.on_daemon_batched(msg);
        self.settle();
        out
    }

    /// As [`App::on_daemon`], but the selection is fixed later, by [`App::settle`]: the TUI
    /// takes all waiting messages this way and settles once before it draws.
    pub fn on_daemon_batched(&mut self, msg: DaemonMsg) -> (Vec<Effect>, bool) {
        self.batching = true;
        let out = self.on_daemon_now(msg);
        self.batching = false;
        out
    }

    /// Fixes the selection if messages taken in a batch moved the board.
    pub fn settle(&mut self) {
        if std::mem::take(&mut self.fix_pending) {
            self.fix_selection();
        }
    }

    fn on_daemon_now(&mut self, msg: DaemonMsg) -> (Vec<Effect>, bool) {
        // A live window's screen, a log page or a reply changes nothing the board shows;
        // everything else may (PLAN-34 34.3.1 step 2).
        if !matches!(
            msg,
            DaemonMsg::TermGrid { .. } | DaemonMsg::TermRows { .. } | DaemonMsg::Pong { .. } | DaemonMsg::Status(_) | DaemonMsg::AgentAnswer { .. } | DaemonMsg::Received | DaemonMsg::JobProgress { .. } | DaemonMsg::SessionLog { .. } | DaemonMsg::ProjectFound { .. } | DaemonMsg::CardChanged { .. }
        ) {
            self.view_changed();
        }
        let mut effects = Vec::new();
        self.settle_busy(&msg);
        match msg {
            DaemonMsg::Welcome { pid, .. } => self.daemon_pid = Some(pid),

            DaemonMsg::Projects { list } => self.on_projects(list),
            DaemonMsg::ProjectOpened { project } => {
                self.archiving = None;
                if self.screen == Screen::Archive {
                    self.screen = Screen::Board;
                }
                self.project = ProjectStatus::Open(Box::new(ProjectModel::new(project)));
                if let Some(card) = self.pending_card.take() {
                    effects.extend(self.open_pending_card(card));
                }
                self.fix_selection();
                self.settle_worktree_list();
                // The board and card view show prompt templates: the settings come now.
                if self.config.is_none() {
                    effects.push(Effect::Send(ClientMsg::GetConfig));
                }
            }
            DaemonMsg::NoProject { reason, repo_root, .. } => {
                self.project = ProjectStatus::Missing { reason, repo_root };
            }
            DaemonMsg::ProjectInitialized { project, created } => {
                self.message = Some(if created {
                    format!("{} is now a TaskTrail project.", project.name)
                } else {
                    format!("{} was already a TaskTrail project.", project.name)
                });
                if let Some(path) = &self.path {
                    effects.push(Effect::Send(ClientMsg::OpenProject { path: path.clone() }));
                }
            }
            DaemonMsg::BoardsChanged { project, boards } => {
                let Some(m) = self.model_mut(&project) else { return (effects, false) };
                m.boards = boards;
                self.fix_selection();
            }
            DaemonMsg::ProjectChanged { project } => {
                let id = project.id.clone();
                let Some(m) = self.model_mut(&id) else { return (effects, false) };
                m.meta = project;
                self.settle_worktree_list();
                if self.screen == Screen::Settings {
                    effects.push(Effect::Send(ClientMsg::GetDepsStatus { project: id }));
                }
            }
            DaemonMsg::CardChanged { project, card } => {
                let filter = crate::board::Filter::parse(&self.filter.text());
                let Some(m) = self.model_mut(&project) else { return (effects, false) };
                let id = card.id.clone();
                let new_keeps = m.keeps(&filter, &card);
                let old = m.put_card(card);
                // One card changed where it already was: its rows are made again in the
                // built view, not the whole board (PLAN-34 34.3.1 step 5). A change to where
                // it shows (its placements, whether the filter keeps it, a clone's code)
                // builds the view again.
                let in_place = old.as_ref().is_some_and(|o| {
                    let new = &m.cards[&id];
                    o.placements == new.placements && m.keeps(&filter, o) == new_keeps && o.code() == new.code() && o.waits == new.waits
                });
                if in_place {
                    self.view_patch.borrow_mut().push(id.clone());
                } else {
                    self.view_changed();
                }
                effects.extend(self.refresh_changes(&id));
                self.settle_worktree_list();
            }
            // Its tile went in settle_busy; the card itself comes as CardChanged.
            DaemonMsg::Changes { card, list, .. } => self.on_changes(card, list),
            DaemonMsg::CardCreated { .. } | DaemonMsg::Proposed { .. } | DaemonMsg::DevUrl { .. } | DaemonMsg::Found { .. } | DaemonMsg::EditorCard { .. } => {}
            DaemonMsg::CardRemoved { project, card } => {
                let Some(m) = self.model_mut(&project) else { return (effects, false) };
                m.remove_card(&card);
                if self.card.as_ref().map(|c| &c.id) == Some(&card) {
                    self.card = None;
                    self.screen = Screen::Board;
                }
                if self.focus.as_ref() == Some(&card) {
                    self.focus = None;
                }
                self.fix_selection();
                self.settle_worktree_list();
            }
            DaemonMsg::ArchivePage { project, branch, query, page, pages, total, cards } => self.on_archive_page(&project, branch, query, page, pages, total, cards),
            DaemonMsg::ArchiveChanged { project } => {
                if self.screen == Screen::Archive && self.project_id() == Some(project) {
                    effects.extend(self.list_archive());
                }
            }
            DaemonMsg::SessionLog { card, n, text, .. } => self.on_session_log(card, n, text),
            DaemonMsg::CardDetail { card, story, plan, timeline, reports, .. } => {
                if let Some(view) = self.card.as_mut().filter(|v| v.id == card.id) {
                    view.story = Some(story.clone());
                    view.plan = plan;
                    view.reports = reports;
                    view.timeline = timeline;
                }
                if let Some(Dialog::Task(form)) = &mut self.dialog {
                    if form.loading && form.editing.as_ref() == Some(&card.id) {
                        form.loading = false;
                        form.title = TextInput::new(&card.title);
                        form.story = TextArea::new(&story);
                    }
                }
            }

            DaemonMsg::Sessions { list } => {
                self.sessions = list;
                self.clamp_session();
                if let Some(id) = self.pending_open.take() {
                    effects.extend(self.open_session(id));
                }
            }
            DaemonMsg::SessionStarted { info } => {
                let id = info.id.clone();
                let card = info.card.clone();
                let info_role = info.role;
                self.upsert(info);
                // A session this front end just asked for: open it, unless it came from a batch,
                // or it is an agent and agents stay on the board (`agents.open_on_start` off).
                let batch = card.as_ref().is_some_and(|c| self.stay_on_board.remove(c));
                let agent_stays = info_role.is_some() && !self.config.as_ref().is_some_and(|c| c.settings.agents.open_on_start);
                if !batch && !agent_stays {
                    effects.extend(self.open_session(id));
                }
            }
            // A dev server `r` started here stays in the background (PLAN-37 37.3).
            DaemonMsg::SessionChanged { info } => self.upsert(info),
            DaemonMsg::SessionGone { session } => {
                self.sessions.retain(|s| s.id != session);
                self.clamp_session();
                if self.attached.as_ref() == Some(&session) {
                    self.attached = None;
                    self.log_view = None;
                }
            }
            DaemonMsg::TermGrid { session, cols, rows, lines, cursor } => {
                if self.attached.as_ref() != Some(&session) {
                    return (effects, false);
                }
                self.term.set_full(cols, rows, lines, cursor);
            }
            DaemonMsg::TermRows { session, rows, cursor } => {
                if self.attached.as_ref() != Some(&session) {
                    return (effects, false);
                }
                self.term.apply_rows(rows, cursor);
                // Held still: only the note that there is more changes, once.
                if let Some(v) = &mut self.log_view {
                    let first = !std::mem::replace(&mut v.newer, true);
                    return (effects, first);
                }
            }
            DaemonMsg::TermHistory { session, lines, soft } => {
                let changed = self.on_term_history(&session, lines, &soft);
                return (effects, changed);
            }
            DaemonMsg::OpenSession { session } => effects.extend(self.open_session(session)),
            DaemonMsg::Error { message } => {
                self.message = Some(message);
                self.setting_up = None;
                self.quick_form = None;
                self.stay_on_board.clear();
                if let Some(Dialog::Task(form)) = &mut self.dialog {
                    form.loading = false;
                }
            }
            DaemonMsg::RepoBranches { project, list } => {
                let open = self.project_id();
                if let Some(Dialog::AddColumn(form)) = &mut self.dialog {
                    if open.as_deref() == Some(project.as_str()) {
                        form.branches = Some(list.branches);
                    }
                }
            }
            DaemonMsg::Branches { card, list, .. } => effects.extend(self.on_branches(card, list)),
            // Shown on the card's tile.
            DaemonMsg::WorkProgress { .. } | DaemonMsg::MergeDone { .. } => {}
            DaemonMsg::WorkDone { card, notes, .. } => {
                self.setting_up = None;
                let ws = self.model().and_then(|m| m.cards.get(&card)).and_then(|c| c.workspace.clone());
                // Work in Progress may have started its Worker by itself (PLAN.md, 23.1).
                let worker = self.model().and_then(|m| m.cards.get(&card)).and_then(|c| c.agent(self.agent_doing(tasktrail_proto::AgentRole::Worker))).map(|a| a.status.clone());
                let next = match worker {
                    Some(tasktrail_proto::AgentStatus::Queued) => "its Worker waits for a slot",
                    Some(tasktrail_proto::AgentStatus::Starting | tasktrail_proto::AgentStatus::Working | tasktrail_proto::AgentStatus::Idle) => "its Worker started",
                    _ => "c starts its Worker",
                };
                let meta = self.model().and_then(|m| m.cards.get(&card));
                let clone_of = meta.filter(|c| c.stage == tasktrail_proto::CardStage::Planning).and_then(|c| c.cloned_from.clone());
                let mut text = match (ws, clone_of) {
                    // A clone stays on Planning with its worktree ready.
                    (Some(w), Some(from)) => format!(
                        "{card}, the clone of {from}, works on {}{} · on Planning: c runs its Planner, or move it to Work in Progress (its worktree is made)",
                        w.branch,
                        w.port.map(|p| format!(" · port {p}")).unwrap_or_default()
                    ),
                    (Some(w), None) => format!("{card} works on {}{} · {next}", w.branch, w.port.map(|p| format!(" · port {p}")).unwrap_or_default()),
                    (None, _) => format!("{card}'s workspace is ready"),
                };
                if !notes.is_empty() {
                    text = format!("{text} · {}", notes.join(" · "));
                }
                self.message = Some(text);
                self.focus = Some(card);
                self.fix_selection();
            }
            DaemonMsg::Notice { text } => self.message = Some(text),
            DaemonMsg::AgentQueued { card, role, waits: Some(why), .. } => {
                // PLAN.md, 23.6: another card's agent works in the shared worktree.
                self.message = Some(format!("{card}'s {} {why}: it starts when the worktree is free · ! changes its priority", role.name()));
            }
            DaemonMsg::AgentQueued { card, role, position, limit, .. } => {
                let max = if limit == 1 { "1 runs".to_string() } else { format!("{limit} run") };
                self.message = Some(format!(
                    "{card}'s {} waits for a free slot ({} in the queue; {max} at once): it starts when an agent closes · ! changes its priority",
                    role.name(),
                    tasktrail_core::model::ordinal(position)
                ));
            }
            DaemonMsg::Queue { list } => self.queue = list,
            DaemonMsg::Providers { list } => {
                self.providers = Some(list);
                self.refresh_effort_edit();
            }
            msg @ DaemonMsg::Switched { .. } => self.on_switched(&msg),
            DaemonMsg::Jobs { jobs } => self.jobs = jobs,
            DaemonMsg::JobProgress { job, step, done, total, bytes } => {
                if let Some(s) = self.jobs.iter_mut().find(|j| j.id == job).and_then(|j| j.steps.get_mut(step as usize)) {
                    s.done = done;
                    s.total = total;
                    s.bytes = bytes;
                }
            }
            DaemonMsg::DeletePreview { card, preview, .. } => {
                if let Some(Dialog::Delete(d)) = &mut self.dialog {
                    if d.card == card {
                        d.on_preview(preview);
                    }
                }
            }
            DaemonMsg::Backups { .. } => {}
            DaemonMsg::OpenJobs => effects.extend(self.open_jobs()),
            DaemonMsg::Limits { list } => {
                // A limit that is over: going back is offered on the same key (decision 19).
                let over: Vec<tasktrail_proto::Provider> = self.limits.iter().map(|l| l.provider).filter(|p| !list.iter().any(|l| l.provider == *p)).collect();
                if let Some(p) = over.first() {
                    self.message = Some(format!("{} is available again: O on a card switched away goes back to it", p.name()));
                }
                self.limits = list;
            }
            msg @ (DaemonMsg::ResolverOpened { .. } | DaemonMsg::ResolverFixes { .. }) => effects.extend(self.on_resolver_daemon(msg)),
            msg @ (DaemonMsg::StatusRules { .. } | DaemonMsg::SearchResults { .. } | DaemonMsg::LookupResults { .. }) => self.on_tracker_daemon(msg),
            DaemonMsg::FetchFailed { .. } => {}
            msg @ DaemonMsg::CleanupPlan { .. } => self.on_linked_daemon(msg),
            DaemonMsg::MergeChoice { project, card, board, branch, own, other, sharing, needs } => {
                if self.project_id().as_deref() == Some(project.as_str()) {
                    // A shared branch merges whole by default (PLAN.md, 23.6).
                    let index = if own.is_empty() || !sharing.is_empty() { 0 } else { 1 };
                    self.message = None;
                    self.dialog = Some(Dialog::MergeChoice { card, board, branch, own, other, sharing, needs, index });
                }
            }
            DaemonMsg::PlanChanged { card, plan, .. } => {
                if let Some(view) = self.card.as_mut().filter(|v| v.id == card) {
                    view.plan = Some(plan);
                }
                self.message = Some(format!("{card}: the Planner updated the plan"));
            }
            DaemonMsg::Rules(view) => self.on_rules(*view),
            DaemonMsg::DepsStatus { project, status } => {
                if self.model().is_some_and(|m| m.meta.id == project) {
                    self.deps_status = Some(status);
                }
            }
            DaemonMsg::SettingSaved { request, error } => effects.extend(self.on_setting_saved(request, error)),
            DaemonMsg::RestartPending { data_folder } => self.settings.restart_pending = data_folder,
            DaemonMsg::Config { settings, groups } => {
                let first = self.config.is_none();
                self.config = Some(ConfigView { settings, groups });
                self.clamp_settings_row();
                if first {
                    self.settings_came();
                }
            }
            DaemonMsg::Pong { .. } | DaemonMsg::Status(_) | DaemonMsg::AgentAnswer { .. } | DaemonMsg::Received | DaemonMsg::ProjectFound { .. } => return (effects, false),
        }
        (effects, true)
    }

    fn model_mut(&mut self, project: &str) -> Option<&mut ProjectModel> {
        match &mut self.project {
            ProjectStatus::Open(m) if m.meta.id == project => Some(m),
            _ => None,
        }
    }

    /// Keeps the selection on the same card after the board changed, else in range.
    fn fix_selection(&mut self) {
        if self.batching {
            self.fix_pending = true;
            return;
        }
        self.fix_pending = false;
        let cols = self.columns();
        self.rows.resize(cols.len(), 0);
        if let Some(focus) = &self.focus {
            for (c, col) in cols.iter().enumerate() {
                if let Some(r) = col.cards.iter().position(|card| &card.id == focus) {
                    self.col = c;
                    self.rows[c] = r;
                    return;
                }
            }
        }
        self.col = self.col.min(cols.len().saturating_sub(1));
        for (c, col) in cols.iter().enumerate() {
            self.rows[c] = self.rows[c].min(col.cards.len().saturating_sub(1));
        }
    }

    fn set_row(&mut self, col: usize, row: usize) {
        if self.rows.len() <= col {
            self.rows.resize(col + 1, 0);
        }
        self.rows[col] = row;
        self.focus = self.selected_card();
    }

    // --- keys ----------------------------------------------------------------------

    pub fn on_key(&mut self, key: Key) -> Vec<Effect> {
        self.settle();
        // Moving the selection builds nothing; a filter letter rebuilds through the filter
        // text it changes. Any other key may change what a tile says (a busy text), so the
        // next frame builds the view again, once (PLAN-34 34.3.1 step 2).
        let keeps_view = self.is_cursor_key(&key) || (self.filtering && self.attached.is_none() && self.dialog.is_none() && self.quick_form.is_none());
        let out = self.on_key_untracked(key);
        if !keeps_view {
            self.view_changed();
        }
        out
    }

    /// A key that only moves the board's selection.
    fn is_cursor_key(&self, key: &Key) -> bool {
        if self.screen != Screen::Board || self.attached.is_some() || self.dialog.is_some() || self.quick_form.is_some() || self.filtering || self.moving.is_some() {
            return false;
        }
        if key.mods.ctrl || key.mods.alt {
            return false;
        }
        // Shift with an arrow moves the card; a capital letter comes with Shift.
        match key.code {
            KeyCode::Left | KeyCode::Right | KeyCode::Up | KeyCode::Down | KeyCode::Home | KeyCode::End => !key.mods.shift,
            KeyCode::Char('h' | 'j' | 'k' | 'l' | 'g' | 'G') => true,
            _ => false,
        }
    }

    fn on_key_untracked(&mut self, key: Key) -> Vec<Effect> {
        if self.attached.is_some() {
            return self.on_key_attached(key);
        }
        if self.dialog.is_some() {
            return self.on_key_dialog(key);
        }
        // W is reading the branches: its dialog may open any moment, so a key typed now
        // must not move the board under it. Esc gives up.
        if let Some(form) = &self.quick_form {
            if key.code == KeyCode::Esc {
                let card = form.card.clone();
                self.quick_form = None;
                self.busy.remove(&card);
                self.message = Some("Cancelled".into());
            }
            return vec![];
        }
        if self.filtering {
            return self.on_key_filter(key);
        }
        if self.moving.is_some() {
            return self.on_key_moving(key);
        }
        self.message = None;
        if self.screen == Screen::Board && self.archiving.is_some() {
            return self.on_key_archiving(key);
        }
        if key.code == KeyCode::Char('P') && !key.mods.ctrl && !key.mods.alt && matches!(self.screen, Screen::Board | Screen::Sessions) {
            return self.open_projects();
        }
        match self.screen {
            Screen::Sessions => self.on_key_sessions(key),
            Screen::Settings => self.on_key_settings(key),
            Screen::Card => self.on_key_card(key),
            Screen::Resolver => self.on_key_resolver(key),
            Screen::Jobs => self.on_key_jobs(key),
            Screen::Archive => self.on_key_archive(key),
            Screen::Board => match &self.project {
                ProjectStatus::Open(_) => self.on_key_board(key),
                _ => self.on_key_no_project(key),
            },
        }
    }

    fn on_key_no_project(&mut self, key: Key) -> Vec<Effect> {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => vec![Effect::Quit],
            KeyCode::Char('a') => {
                self.screen = Screen::Sessions;
                vec![]
            }
            KeyCode::Char('s') => self.open_settings(),
            KeyCode::Char('y') => self.open_jobs(),
            KeyCode::Char('i') => match (&self.project, &self.path) {
                (ProjectStatus::Missing { repo_root: Some(_), .. }, Some(_)) => {
                    vec![Effect::Send(ClientMsg::InitProject { path: self.path.clone().unwrap_or_default() })]
                }
                _ => vec![],
            },
            _ => vec![],
        }
    }

    fn on_key_board(&mut self, key: Key) -> Vec<Effect> {
        let cols = self.columns();
        if cols.is_empty() {
            return vec![];
        }
        let shift = key.mods.shift;
        let row = self.row(self.col);
        let len = cols[self.col].cards.len();
        // A destination column's own key, then the card keys (the same as in the card view).
        if key.code == KeyCode::Char('S') && cols[self.col].kind == ColumnKind::Destination {
            return self.open_status_rule();
        }
        if key.mods.ctrl && key.code == KeyCode::Char('p') {
            return self.open_plan_next();
        }
        // Before the plain keys: `a` and `o` don't look at Ctrl.
        if key.mods.ctrl && key.code == KeyCode::Char('a') {
            return self.open_archive_menu();
        }
        if key.mods.ctrl && key.code == KeyCode::Char('o') {
            return self.open_archive();
        }
        if let Some(out) = self.on_key_card_action(key) {
            return out;
        }
        match key.code {
            KeyCode::Char('q') => return vec![Effect::Quit],
            KeyCode::Char('?') => self.dialog = Some(Dialog::Help { scroll: 0 }),
            KeyCode::Char('a') => self.screen = Screen::Sessions,
            // Background jobs (PLAN-32 32.3.9): `t` was already the card's target.
            KeyCode::Char('y') => return self.open_jobs(),
            KeyCode::Char('s') => return self.open_settings(),

            // Move the card with Shift+arrows (or H J K L).
            KeyCode::Left if shift => return self.shift_card(-1),
            KeyCode::Right if shift => return self.shift_card(1),
            KeyCode::Up if shift => return self.reorder_card(-1),
            KeyCode::Down if shift => return self.reorder_card(1),
            KeyCode::Char('H') => return self.shift_card(-1),
            KeyCode::Char('L') => return self.shift_card(1),
            KeyCode::Char('K') => return self.reorder_card(-1),
            KeyCode::Char('J') => return self.reorder_card(1),

            KeyCode::Left | KeyCode::Char('h') => {
                self.col = self.col.saturating_sub(1);
                self.focus = self.selected_card();
            }
            KeyCode::Right | KeyCode::Char('l') => {
                self.col = (self.col + 1).min(cols.len() - 1);
                self.focus = self.selected_card();
            }
            KeyCode::Up | KeyCode::Char('k') => self.set_row(self.col, row.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.set_row(self.col, (row + 1).min(len.saturating_sub(1))),
            KeyCode::Home | KeyCode::Char('g') => self.set_row(self.col, 0),
            KeyCode::End | KeyCode::Char('G') => self.set_row(self.col, len.saturating_sub(1)),

            KeyCode::Char('n') => {
                self.dialog = Some(Dialog::Task(TaskForm::new_task()))
            }
            KeyCode::Enter | KeyCode::Char('z') if cols[self.col].minimized => return self.toggle_minimized(),
            KeyCode::Char('z') => return self.toggle_minimized(),
            KeyCode::Enter => return self.open_card(),
            KeyCode::Char('e') => return self.edit_card(),
            KeyCode::Char('d') | KeyCode::Delete => return self.ask_delete(),
            KeyCode::Char('m') => {
                if let Some(card) = self.selected_card() {
                    let target = self.move_start(&card);
                    let from = Some(cols[self.col].board_id.clone());
                    self.moving = Some(Moving { from, ..Moving::one(card, target) });
                }
            }
            KeyCode::Char('/') => self.filtering = true,
            KeyCode::Char('f') => self.waiting_filter(),
            KeyCode::Char('i') => return self.open_fetch(),
            KeyCode::Char('F') => return self.refresh(),
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter = TextInput::default();
                self.fix_selection();
            }
            KeyCode::Char('b' | '+') => return self.open_add_column(),
            // On a column with no card selected: its own agent.
            KeyCode::Char('@') => return self.open_give(None, self.col),
            KeyCode::Char('B') => {
                let col = &cols[self.col];
                if matches!(col.kind, ColumnKind::Destination | ColumnKind::Regular | ColumnKind::Agent) {
                    let agent = col.kind == ColumnKind::Agent;
                    self.dialog = Some(Dialog::ConfirmRemoveBoard { board: col.board_id.clone(), name: col.name.clone(), agent });
                } else {
                    self.message = Some("To do, Planning, Work in Progress, Review and Ready to merge always stay (z minimizes one): only columns you added can be removed.".into());
                }
            }
            KeyCode::Char(',') if cols[self.col].kind != ColumnKind::Destination => {
                let id = cols[self.col].board_id.clone();
                let board = self.model().and_then(|m| m.boards.iter().find(|b| b.id == id));
                if let Some(board) = board.cloned() {
                    let here = self.project_id();
                    let agents = self.rules.as_ref().map_or_else(Vec::new, |view| {
                        let own = here.as_ref().filter(|p| view.project.as_ref() == Some(*p)).map(|_| &view.project_rules);
                        tasktrail_core::rules::agents(&view.global, own).iter().map(|a| a.name.trim().to_string()).collect()
                    });
                    self.dialog = Some(Dialog::BoardSettings(Box::new(crate::columns::BoardForm::new(&board, agents))));
                    if !self.rules.as_ref().is_some_and(|v| v.project == here) {
                        return vec![Effect::Send(ClientMsg::GetRules { project: here })];
                    }
                }
            }
            KeyCode::Char('N') => {
                let name = self.model().map(|m| m.meta.name.clone()).unwrap_or_default();
                self.dialog = Some(Dialog::RenameProject { name: TextInput::new(&name) });
            }
            KeyCode::F(5) => {
                if let Some(path) = &self.path {
                    return vec![Effect::Send(ClientMsg::OpenProject { path: path.clone() })];
                }
            }
            _ => {}
        }
        vec![]
    }

    /// Minimizes the selected column to a thin strip, or opens it again.
    fn toggle_minimized(&mut self) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        let Some(col) = self.columns().get(self.col).cloned() else { return vec![] };
        vec![Effect::Send(ClientMsg::MinimizeBoard { project, board: col.board_id, minimized: !col.minimized })]
    }

    /// Opens the "add a column" dialog and asks for the repo's branches.
    fn open_add_column(&mut self) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        self.dialog = Some(Dialog::AddColumn(Box::default()));
        vec![Effect::Send(ClientMsg::ListBranches { project })]
    }

    /// Moves the selected card to the board `delta` columns away, keeping it selected.
    fn shift_card(&mut self, delta: isize) -> Vec<Effect> {
        let cols = self.columns();
        let Some(card) = self.selected_card() else { return vec![] };
        let target = self.col as isize + delta;
        if target < 0 || target as usize >= cols.len() {
            return vec![];
        }
        self.focus = Some(card.clone());
        self.move_to(card, cols[target as usize].board_id.clone(), None)
    }

    /// Moves the selected card up or down within its board.
    fn reorder_card(&mut self, delta: isize) -> Vec<Effect> {
        let Some(card) = self.selected_card() else { return vec![] };
        let Some(m) = self.model() else { return vec![] };
        let cols = self.columns();
        let board_id = cols[self.col].board_id.clone();
        let Some(board) = m.boards.iter().find(|b| b.id == board_id) else { return vec![] };
        let Some(pos) = board.card_ids.iter().position(|c| *c == card) else { return vec![] };
        let new = pos as isize + delta;
        if new < 0 || new as usize >= board.card_ids.len() {
            return vec![];
        }
        self.focus = Some(card.clone());
        self.move_to(card, board_id, Some(new as u32))
    }

    fn move_to(&mut self, card: CardId, board: BoardId, index: Option<u32>) -> Vec<Effect> {
        // Off Planning with a worktree of its own it hasn't used yet: keep it, or join
        // another card's worktree and take turns there (PLAN-36).
        if let Some(effects) = self.offer_join(&card, &board, index) {
            return effects;
        }
        self.move_card_to(card, board, index)
    }

    pub(super) fn move_card_to(&mut self, card: CardId, board: BoardId, index: Option<u32>) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        // A card with its branch doesn't go back to Planning (PLAN.md, section 21); the
        // daemon refuses it too, this just says so at once.
        let refused = self.model().and_then(|m| m.boards.iter().find(|b| b.id == board)?.return_refusal(m.cards.get(&card)?));
        if let Some(why) = refused {
            self.message = Some(why);
            return vec![];
        }
        // To Work in Progress (or Review) without a workspace: choose the branch and
        // environment first (PLAN.md, Step 2); the card then starts in Work in Progress.
        let needs_workspace = self.model().is_some_and(|m| {
            m.boards.iter().any(|b| b.id == board && b.branch_need() == tasktrail_proto::BranchNeed::Required)
                // A card with parts is worked on in their branches: it only moves.
                && m.cards.get(&card).is_some_and(|c| c.workspace.is_none() && c.parts.is_empty())
        });
        if needs_workspace {
            return self.open_work(card);
        }
        if let Some(effects) = self.ask_group_move(&card, &board) {
            return effects;
        }
        // To do → Planning: the Planner is what Planning is for, so ask whether to start it.
        if self.is_todo_to_planning(&card, &board) {
            self.dialog = Some(Dialog::ConfirmPlan { card, board, index });
            return vec![];
        }
        // The agent of the board it leaves stops (PLAN.md 27): asked first while it works.
        if let Some(role) = self.working_agent_leaving(&card, &board) {
            let to = self.model().and_then(|m| m.boards.iter().find(|b| b.id == board)).map(|b| b.name.clone()).unwrap_or_else(|| board.clone());
            self.dialog = Some(Dialog::ConfirmMove { card, board, index, role, to });
            return vec![];
        }
        vec![Effect::Send(ClientMsg::MoveCard { project, card, board, index })]
    }

    /// The agent of the card's board, when it is working right now and the card would leave
    /// that board for `board`.
    fn working_agent_leaving(&self, card: &str, board: &str) -> Option<tasktrail_proto::AgentRole> {
        let m = self.model()?;
        let c = m.cards.get(card)?;
        if c.home_board == board {
            return None;
        }
        let role = m.boards.iter().find(|b| b.id == c.home_board).and_then(|b| b.agent()).or_else(|| c.guest_here().map(|g| g.role))?;
        self.agent_sessions(card).iter().any(|s| s.role == Some(role) && s.status == tasktrail_proto::AgentStatus::Working).then_some(role)
    }

    /// Where the board picker (`m`) starts: the card's own column, except that a task that
    /// is ready to merge starts on the branch it is heading to.
    fn move_start(&self, card: &str) -> usize {
        let Some(m) = self.model() else { return self.col };
        let Some(c) = m.cards.get(card) else { return self.col };
        if c.home_board != tasktrail_core::model::READY {
            return self.col;
        }
        let Some(target) = c.target.as_deref() else { return self.col };
        m.columns("").iter().position(|col| matches!(m.boards.iter().find(|b| b.id == col.board_id).map(|b| &b.kind), Some(tasktrail_proto::BoardKind::Destination { branch, .. }) if branch == target)).unwrap_or(self.col)
    }

    fn is_todo_to_planning(&self, card: &str, board: &str) -> bool {
        use tasktrail_proto::BoardKind;
        let Some(m) = self.model() else { return false };
        let kind = |id: &str| m.boards.iter().find(|b| b.id == id).map(|b| b.kind.clone());
        m.cards.get(card).is_some_and(|c| c.home_board != board && kind(&c.home_board) == Some(BoardKind::Todo)) && kind(board) == Some(BoardKind::Planning)
    }

    /// `y` moves the card onto Planning and starts its Planner; `m` only moves it.
    fn on_key_confirm_plan(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::ConfirmPlan { card, board, index }) = self.dialog.take() else { return vec![] };
        let Some(project) = self.project_id() else { return vec![] };
        let move_only = vec![Effect::Send(ClientMsg::MoveCard { project: project.clone(), card: card.clone(), board, index })];
        match key.code {
            KeyCode::Char('m') => move_only,
            KeyCode::Char('y') | KeyCode::Enter => {
                if let Some(why) = self.provider_problem(self.default_provider()) {
                    self.message = Some(format!("The Planner can't start: {} is {why}. {card} was moved only.", self.default_provider().name()));
                    return move_only;
                }
                // No worktree and no default source: the card goes onto Planning, and the
                // branch dialog makes its worktree; the Planner starts there.
                if self.planner_needs_branch(&card) {
                    let mut out = move_only;
                    out.extend(self.open_plan_work(card));
                    return out;
                }
                // The daemon brings the card onto the Planner's board, then starts it.
                let (cols, rows) = self.term_area;
                let what = if self.has_no_worktree(&card) { "making the worktree, then the Planner…" } else { "starting the Planner…" };
                self.set_busy(&card, what, busy::Until::Session);
                vec![Effect::Send(ClientMsg::StartAgent { project, card, role: tasktrail_proto::AgentRole::Planner, cols, rows })]
            }
            _ => vec![],
        }
    }

    fn on_key_confirm_move(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::ConfirmMove { card, board, index, role, .. }) = self.dialog.take() else { return vec![] };
        let Some(project) = self.project_id() else { return vec![] };
        if !matches!(key.code, KeyCode::Char('y') | KeyCode::Enter) {
            return vec![];
        }
        self.message = Some(format!("The {} on {card} stops with the move (c resumes it once the card is back).", role.name()));
        vec![Effect::Send(ClientMsg::MoveCard { project, card, board, index })]
    }

    fn open_card(&mut self) -> Vec<Effect> {
        let Some(card) = self.selected_card() else { return vec![] };
        self.open_card_view(card)
    }

    /// The card's view, by its id: it may be one the board filter hides.
    fn open_card_view(&mut self, card: CardId) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        self.card = Some(CardView { id: card.clone(), ..CardView::default() });
        self.select = None;
        self.screen = Screen::Card;
        let mut out = vec![Effect::Send(ClientMsg::GetCard { project, card: card.clone() })];
        // What waits for the user comes first; Esc leaves it for later.
        if self.changes_on(&card) > 0 {
            out.extend(self.open_changes(card));
        }
        out
    }

    /// The card the board was opened on: selected, and its card view open.
    fn open_pending_card(&mut self, card: CardId) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        if !self.model().is_some_and(|m| m.cards.contains_key(&card)) {
            self.message = Some(format!("{card} is not on this board any more."));
            return vec![];
        }
        self.focus = Some(card.clone());
        self.fix_selection();
        self.card = Some(CardView { id: card.clone(), ..CardView::default() });
        self.select = None;
        self.screen = Screen::Card;
        vec![Effect::Send(ClientMsg::GetCard { project, card })]
    }

    fn edit_card(&mut self) -> Vec<Effect> {
        let card = match (&self.screen, &self.card) {
            (Screen::Card, Some(view)) => view.id.clone(),
            _ => match self.selected_card() {
                Some(c) => c,
                None => return vec![],
            },
        };
        let Some(project) = self.project_id() else { return vec![] };
        let title = self.model().and_then(|m| m.cards.get(&card)).map(|c| c.title.clone()).unwrap_or_default();
        // The story is read from the daemon first, unless the card is already open.
        let story = self.card.as_ref().filter(|v| v.id == card).and_then(|v| v.story.clone());
        let loading = story.is_none();
        self.dialog = Some(Dialog::Task(TaskForm {
            editing: Some(card.clone()),
            title: TextInput::new(&title),
            story: TextArea::new(story.as_deref().unwrap_or("")),
            focus: Field::Title,
            loading,
            number: TextInput::default(),
            asking_code: false,
        }));
        if loading {
            vec![Effect::Send(ClientMsg::GetCard { project, card })]
        } else {
            vec![]
        }
    }

    /// `d`: the delete dialog opens at once from what the board knows, and asks the
    /// daemon for its checks (PLAN-32 32.3.2).
    fn ask_delete(&mut self) -> Vec<Effect> {
        let card = match (&self.screen, &self.card) {
            (Screen::Card, Some(view)) => Some(view.id.clone()),
            _ => self.selected_card(),
        };
        let Some(card) = card else { return vec![] };
        let Some(m) = self.model() else { return vec![] };
        let Some(meta) = m.cards.get(&card) else { return vec![] };
        let defaults = m.meta.settings.delete;
        let project = m.meta.id.clone();
        self.dialog = Some(Dialog::Delete(Box::new(delete_dialog::DeleteDialog::new(meta, defaults))));
        vec![Effect::Send(ClientMsg::DeletePreview { project, card })]
    }

    /// The keys that act on a card: the same on the board (the selected card) and in the
    /// card view, so a key always means one thing. `None`: not a card key, or no card.
    fn on_key_card_action(&mut self, key: Key) -> Option<Vec<Effect>> {
        if key.mods.ctrl || key.mods.alt {
            return None;
        }
        let KeyCode::Char(c) = key.code else { return None };
        if !"cpMwWrxovVREXCADTU!QYtO@=^".contains(c) {
            return None;
        }
        let card = self.current_card()?;
        Some(match c {
            'c' => self.open_card_agents(card),
            'O' => self.open_switch(card),
            '@' if self.changes_on(&card) > 0 => self.open_changes(card),
            '@' => self.open_give(Some(card), self.col),
            'Q' => self.stop_key(card),
            'Y' => self.ask_clone_board(card),
            't' => self.open_target(card),
            'p' => self.open_agent_panel(card, agents::PANEL_INSTRUCTION),
            'M' => self.open_agent_panel(card, agents::PANEL_MODEL),
            'w' | 'W' | 'r' | 'x' | 'o' | 'v' | 'V' => self.on_key_workspace(key),
            'U' => self.open_log_work(card),
            'R' => self.open_resolver(card),
            'E' | 'C' | 'X' => self.on_key_merge(key),
            'A' => self.open_also(card),
            'D' => self.ask_clean_up(card),
            '!' => self.cycle_priority(card),
            '=' => self.open_worktree(card),
            '^' => self.open_parts(card),
            _ => self.open_make_task(card),
        })
    }

    fn on_key_card(&mut self, key: Key) -> Vec<Effect> {
        if let Some(out) = self.on_key_select(key) {
            return out;
        }
        if let Some(out) = self.on_key_card_action(key) {
            return out;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace => {
                self.screen = Screen::Board;
                self.card = None;
            }
            KeyCode::Char('e') => return self.edit_card(),
            KeyCode::Char('d') | KeyCode::Delete => return self.ask_delete(),
            KeyCode::Char('m') => {
                if let Some(view) = self.card.take() {
                    self.screen = Screen::Board;
                    let target = self.move_start(&view.id);
                    self.moving = Some(Moving::one(view.id, target));
                }
            }
            // The task's size and buffer (29.8): `z` and `b` mean other things on the board.
            KeyCode::Char('z') if !key.mods.ctrl && !key.mods.alt => {
                if let Some(view) = &self.card {
                    let id = view.id.clone();
                    return self.cycle_size(id);
                }
            }
            KeyCode::Char('g') if !key.mods.ctrl && !key.mods.alt => {
                if let Some(view) = &self.card {
                    let id = view.id.clone();
                    return self.cycle_gate(id);
                }
            }
            KeyCode::Char('b') if !key.mods.ctrl && !key.mods.alt => {
                if let Some(view) = &self.card {
                    let id = view.id.clone();
                    return self.open_buffer(id);
                }
            }
            // The dev server's output: `l` is "next column" on the board, so only here.
            KeyCode::Char('l') => return self.on_key_workspace(key),
            KeyCode::Char('F') => return self.refresh(),
            KeyCode::Char('$') => {
                if let Some(view) = &self.card {
                    let id = view.id.clone();
                    return self.open_shell_log(id);
                }
            }
            KeyCode::Char('L') => {
                if let Some(view) = &self.card {
                    let id = view.id.clone();
                    return self.commit_and_log(id);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(v) = &mut self.card {
                    v.scroll = v.scroll.saturating_sub(1);
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(v) = &mut self.card {
                    v.scroll = v.scroll.saturating_add(1);
                }
            }
            KeyCode::PageUp => {
                if let Some(v) = &mut self.card {
                    v.scroll = v.scroll.saturating_sub(10);
                }
            }
            KeyCode::PageDown => {
                if let Some(v) = &mut self.card {
                    v.scroll = v.scroll.saturating_add(10);
                }
            }
            KeyCode::Char('?') => self.dialog = Some(Dialog::Help { scroll: 0 }),
            _ => {}
        }
        vec![]
    }

    fn on_key_filter(&mut self, key: Key) -> Vec<Effect> {
        match key.code {
            KeyCode::Enter => self.filtering = false,
            KeyCode::Esc => {
                self.filtering = false;
                self.filter = TextInput::default();
            }
            _ => {
                self.filter.on_key(&key);
            }
        }
        self.fix_selection();
        vec![]
    }

    fn on_key_dialog(&mut self, key: Key) -> Vec<Effect> {
        let project = self.project_id();
        if matches!(
            self.dialog,
            Some(Dialog::Input { .. } | Dialog::SettingsSearch { .. } | Dialog::SettingEdit(_) | Dialog::ConfirmGroupRemove { .. } | Dialog::ConfirmRuleRemove { .. } | Dialog::ConfirmAgentRemove { .. } | Dialog::NewAgentType { .. })
        ) {
            return self.on_key_settings_dialog(key);
        }
        if matches!(self.dialog, Some(Dialog::ModelPick(_))) {
            return self.on_key_model_pick(key);
        }
        if matches!(self.dialog, Some(Dialog::ArchiveMenu { .. } | Dialog::ArchiveCount { .. } | Dialog::ArchiveConfirm { .. })) {
            self.message = None;
            return self.on_key_archive_dialog(key);
        }
        if matches!(self.dialog, Some(Dialog::Work(_))) {
            return self.on_key_work_dialog(key);
        }
        if matches!(self.dialog, Some(Dialog::LogWork(_))) {
            return self.on_key_log_work(key);
        }
        if matches!(self.dialog, Some(Dialog::Projects { .. })) {
            return self.on_key_projects(key);
        }
        if matches!(self.dialog, Some(Dialog::Agent(_))) {
            return self.on_key_agent_panel(key);
        }
        if matches!(self.dialog, Some(Dialog::MergeChoice { .. })) {
            return self.on_key_merge_choice(key);
        }
        if matches!(self.dialog, Some(Dialog::Sessions { .. } | Dialog::SessionLog { .. })) {
            return self.on_key_card_history(key);
        }
        if matches!(self.dialog, Some(Dialog::CardAgents { .. })) {
            return self.on_key_card_agents(key);
        }
        if matches!(self.dialog, Some(Dialog::Switch(_))) {
            return self.on_key_switch(key);
        }
        if matches!(self.dialog, Some(Dialog::Give(_))) {
            return self.on_key_give(key);
        }
        if matches!(self.dialog, Some(Dialog::Worktree { .. })) {
            return self.on_key_worktree(key);
        }
        if matches!(self.dialog, Some(Dialog::Parts { .. })) {
            return self.on_key_parts(key);
        }
        if matches!(self.dialog, Some(Dialog::Changes(_))) {
            return self.on_key_changes(key);
        }
        if matches!(self.dialog, Some(Dialog::StopAgent { .. })) {
            return self.on_key_stop_agent(key);
        }
        if matches!(self.dialog, Some(Dialog::ConfirmResume { .. })) {
            return self.on_key_confirm_resume(key);
        }
        if matches!(self.dialog, Some(Dialog::ConfirmMove { .. })) {
            return self.on_key_confirm_move(key);
        }
        if matches!(self.dialog, Some(Dialog::ConfirmPlan { .. })) {
            return self.on_key_confirm_plan(key);
        }
        if matches!(self.dialog, Some(Dialog::ConfirmBatch { .. })) {
            return self.on_key_confirm_batch(key);
        }
        if matches!(self.dialog, Some(Dialog::MoveEvent(_))) {
            return self.on_key_move_event(key);
        }
        if matches!(self.dialog, Some(Dialog::ConfirmMoveEventRemove { .. })) {
            return self.on_key_move_event_remove(key);
        }
        if matches!(self.dialog, Some(Dialog::AlsoOpen { .. } | Dialog::Cleanup { .. })) {
            return self.on_key_linked_dialog(key);
        }
        if matches!(self.dialog, Some(Dialog::Fetch(_) | Dialog::StatusRule(_) | Dialog::MakeTask(_))) {
            return self.on_key_tracker_dialog(key);
        }
        let Some(dialog) = self.dialog.as_mut() else { return vec![] };
        match dialog {
            Dialog::ConfirmResume { .. } | Dialog::Input { .. } | Dialog::SettingsSearch { .. } | Dialog::SettingEdit(_) | Dialog::ConfirmGroupRemove { .. } | Dialog::ConfirmRuleRemove { .. } | Dialog::ConfirmAgentRemove { .. } | Dialog::NewAgentType { .. } | Dialog::Worktree { .. } | Dialog::Parts { .. } | Dialog::Work(_) | Dialog::MergeChoice { .. } | Dialog::Fetch(_) | Dialog::StatusRule(_) | Dialog::MakeTask(_) | Dialog::Agent(_) | Dialog::AlsoOpen { .. } | Dialog::Cleanup { .. } | Dialog::LogWork(_) | Dialog::Projects { .. } | Dialog::Sessions { .. } | Dialog::SessionLog { .. } | Dialog::CardAgents { .. } | Dialog::Switch(_) | Dialog::Give(_) | Dialog::Changes(_) | Dialog::StopAgent { .. } | Dialog::ConfirmMove { .. } | Dialog::ConfirmPlan { .. } | Dialog::ConfirmBatch { .. } | Dialog::MoveEvent(_) | Dialog::ConfirmMoveEventRemove { .. } | Dialog::ModelPick(_) | Dialog::ArchiveMenu { .. } | Dialog::ArchiveCount { .. } | Dialog::ArchiveConfirm { .. } => {}
            // A long list: a stray key doesn't close it, only Esc, ? or q do. The room the
            // last drawing had says how far it scrolls.
            Dialog::Help { scroll } => {
                let max = match self.help_max.get() {
                    0 => help_lines(),
                    m => m,
                };
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => *scroll = scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => *scroll = (*scroll + 1).min(max),
                    KeyCode::PageUp => *scroll = scroll.saturating_sub(10),
                    KeyCode::PageDown | KeyCode::Char(' ') => *scroll = (*scroll + 10).min(max),
                    KeyCode::Home | KeyCode::Char('g') => *scroll = 0,
                    KeyCode::End | KeyCode::Char('G') => *scroll = max,
                    KeyCode::Tab => *scroll = self.help_groups.borrow().iter().copied().find(|g| *g > *scroll).unwrap_or(*scroll).min(max),
                    KeyCode::BackTab => *scroll = self.help_groups.borrow().iter().copied().rev().find(|g| *g < *scroll).unwrap_or(0),
                    KeyCode::Esc | KeyCode::Char('?') | KeyCode::Char('q') => self.dialog = None,
                    _ => {}
                }
            }
            Dialog::Delete(d) => {
                let rows = d.rows().len();
                match key.code {
                    KeyCode::Down | KeyCode::Tab | KeyCode::Char('j') if rows > 0 => {
                        d.selected = (d.selected + 1) % rows;
                        d.expanded = false;
                    }
                    KeyCode::Up | KeyCode::BackTab | KeyCode::Char('k') if rows > 0 => {
                        d.selected = (d.selected + rows - 1) % rows;
                        d.expanded = false;
                    }
                    KeyCode::Char(' ') => d.toggle(d.selected),
                    KeyCode::Char(c @ '1'..='3') => d.toggle(c as usize - '1' as usize),
                    KeyCode::Right => d.expanded = true,
                    KeyCode::Left => d.expanded = false,
                    KeyCode::Char('y') | KeyCode::Enter => {
                        let (card, parts) = (d.card.clone(), d.parts());
                        self.dialog = None;
                        if let Some(project) = project {
                            return vec![Effect::Send(ClientMsg::DeleteCard { project, card, parts })];
                        }
                    }
                    KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('q') => self.dialog = None,
                    // The plain yes/no (nothing but the card): any other key cancels.
                    _ if d.only_the_card() => self.dialog = None,
                    _ => {}
                }
            }
            Dialog::LeaveQueue { card, .. } => match key.code {
                KeyCode::Char('y') | KeyCode::Enter => {
                    let card = card.clone();
                    self.dialog = None;
                    if let Some(project) = project {
                        return vec![Effect::Send(ClientMsg::LeaveQueue { project, card })];
                    }
                }
                _ => self.dialog = None,
            },
            Dialog::ConfirmRemoveBoard { board, .. } => match key.code {
                KeyCode::Char('y') | KeyCode::Enter => {
                    let board = board.clone();
                    self.dialog = None;
                    if let Some(project) = project {
                        return vec![Effect::Send(ClientMsg::RemoveBoard { project, board })];
                    }
                }
                _ => self.dialog = None,
            },
            Dialog::RenameProject { name } => match key.code {
                KeyCode::Esc => self.dialog = None,
                KeyCode::Enter => {
                    let name = name.text().trim().to_string();
                    if name.is_empty() {
                        self.message = Some("A project needs a name.".into());
                        return vec![];
                    }
                    self.dialog = None;
                    if let Some(project) = project {
                        return vec![Effect::Send(ClientMsg::RenameProject { project, name })];
                    }
                }
                _ => {
                    name.on_key(&key);
                }
            },
            Dialog::CloneTo { card, boards, index } => match key.code {
                KeyCode::Up | KeyCode::Char('k') => *index = index.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => *index = (*index + 1).min(boards.len().saturating_sub(1)),
                KeyCode::Enter => {
                    let (card, board) = (card.clone(), boards.get(*index).map(|b| b.0.clone()));
                    self.dialog = None;
                    if let Some(board) = board {
                        return self.clone_to(card, board);
                    }
                }
                _ => self.dialog = None,
            },
            Dialog::BoardSettings(form) => match form.on_key(&key) {
                crate::columns::BoardResult::Stay => {}
                crate::columns::BoardResult::Cancel => self.dialog = None,
                crate::columns::BoardResult::Submit { name, setup } => {
                    let board = form.board.clone();
                    self.dialog = None;
                    let Some(project) = project else { return vec![] };
                    return vec![Effect::Send(ClientMsg::SetBoard { project, board, name, setup })];
                }
            },
            Dialog::AddColumn(form) => match form.on_key(&key) {
                ColumnResult::Stay => {}
                ColumnResult::Cancel => self.dialog = None,
                ColumnResult::Submit(choice) => {
                    self.dialog = None;
                    let Some(project) = project else { return vec![] };
                    let msg = match choice {
                        // The stage only orders the columns and the progress line: guessed from the name.
                        ColumnChoice::Branch(branch) => {
                            ClientMsg::AddBoard { project, stage: tasktrail_proto::Stage::guess(&branch), branch }
                        }
                        ColumnChoice::Regular(name) => ClientMsg::AddColumn { project, name },
                    };
                    return vec![Effect::Send(msg)];
                }
            },
            Dialog::Task(form) => {
                if form.loading {
                    if key.code == KeyCode::Esc {
                        self.dialog = None;
                    }
                    return vec![];
                }
                // The y/n question about a VivaOS-shaped number.
                let mut confirmed = false;
                if form.asking_code {
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') => confirmed = true,
                        KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                            form.asking_code = false;
                            form.focus = Field::Number;
                            return vec![];
                        }
                        _ => return vec![],
                    }
                }
                let save = confirmed
                    || (key.mods.ctrl && key.code == KeyCode::Char('s'))
                    || (matches!(form.focus, Field::Title | Field::Number) && key.code == KeyCode::Enter);
                if save {
                    let title = form.title.text();
                    if title.trim().is_empty() {
                        form.asking_code = false;
                        self.message = Some("A task needs a title.".into());
                        return vec![];
                    }
                    // The typed task number, checked before the dialog closes (PLAN-29, 29.3b).
                    let id = if form.editing.is_none() {
                        match tasktrail_core::model::typed_task_id(&form.number.text()) {
                            Err(e) => {
                                form.focus = Field::Number;
                                self.message = Some(e);
                                return vec![];
                            }
                            Ok(id) => id,
                        }
                    } else {
                        None
                    };
                    if let Some(id) = &id {
                        let taken = self.model().and_then(|m| m.cards.values().find(|c| c.tags().contains(id)).map(|c| c.title.clone()));
                        if let Some(other) = taken {
                            let Some(Dialog::Task(form)) = &mut self.dialog else { return vec![] };
                            form.focus = Field::Number;
                            form.asking_code = false;
                            self.message = Some(format!("{id} is already on the board ({other})."));
                            return vec![];
                        }
                        if !confirmed && self.uses_vivaos() && tasktrail_proto::is_tracker_code(id) {
                            let Some(Dialog::Task(form)) = &mut self.dialog else { return vec![] };
                            form.asking_code = true;
                            return vec![];
                        }
                    }
                    let Some(Dialog::Task(form)) = &mut self.dialog else { return vec![] };
                    let story = form.story.text();
                    let editing = form.editing.clone();
                    self.dialog = None;
                    let Some(project) = project else { return vec![] };
                    let msg = match editing {
                        None => {
                            // With VivaOS the id comes from vivasync's work log, which takes
                            // a moment: a tile shows the task is on its way (PLAN-29, 29.5).
                            // A typed number is made at once.
                            let request = (self.uses_vivaos() && id.is_none()).then(|| {
                                self.requests += 1;
                                let r = format!("new-{}-{}", std::process::id(), self.requests);
                                self.add_creating(r.clone(), title.trim().to_string());
                                r
                            });
                            ClientMsg::CreateCard { project, title, story, request, id }
                        }
                        Some(card) => {
                            if let Some(v) = self.card.as_mut().filter(|v| v.id == card) {
                                v.story = Some(story.clone());
                            }
                            ClientMsg::UpdateCard { project, card, title: Some(title), story: Some(story) }
                        }
                    };
                    return vec![Effect::Send(msg)];
                }
                match key.code {
                    KeyCode::Esc => self.dialog = None,
                    KeyCode::Tab => form.focus = form.next_field(false),
                    KeyCode::BackTab => form.focus = form.next_field(true),
                    _ => {
                        match form.focus {
                            Field::Title => form.title.on_key(&key),
                            Field::Number => form.number.on_key(&key),
                            Field::Story => form.story.on_key(&key),
                        };
                    }
                }
            }
        }
        vec![]
    }

    /// Pasted text goes to the open text field, or to the attached session.
    pub fn on_paste(&mut self, text: String) -> Vec<Effect> {
        self.settle();
        let out = self.on_paste_untracked(text);
        self.view_changed();
        out
    }

    fn on_paste_untracked(&mut self, text: String) -> Vec<Effect> {
        if self.read_only() {
            return self.say_read_only();
        }
        if let Some(id) = &self.attached {
            return vec![Effect::Send(ClientMsg::TermInput { session: id.clone(), data: text })];
        }
        if self.screen == Screen::Resolver && self.paste_resolver(&text) {
            return vec![];
        }
        match &mut self.dialog {
            Some(Dialog::Task(form)) if !form.loading => match form.focus {
                Field::Title => form.title.insert_str(&text.replace(['\r', '\n'], " ")),
                Field::Number => form.number.insert_str(text.trim()),
                Field::Story => form.story.insert_str(&text),
            },
            Some(Dialog::AddColumn(form)) => {
                form.input_mut().insert_str(&text.replace(['\r', '\n'], " "));
            }
            Some(Dialog::BoardSettings(form)) if form.field == crate::columns::BoardField::Name => {
                form.name.insert_str(&text.replace(['\r', '\n'], " "));
            }
            Some(Dialog::Fetch(f)) => {
                f.query.insert_str(text.trim());
                f.in_list = false;
            }
            Some(Dialog::Agent(f)) => match &mut f.editor {
                Some(e) if e.field == agents::EDIT_NAME => e.name.insert_str(&text.replace(['\r', '\n'], " ")),
                Some(e) => {
                    e.field = agents::EDIT_TEXT;
                    e.text.insert_str(&text);
                }
                None => {
                    f.field = agents::PANEL_INSTRUCTION;
                    f.instruction.insert_str(&text);
                }
            },
            Some(Dialog::RenameProject { name }) => name.insert_str(&text.replace(['\r', '\n'], " ")),
            Some(Dialog::Changes(_)) => self.paste_changes(&text),
            Some(Dialog::SettingEdit(edit)) => {
                if let settings_edit::Editor::Text(input) = &mut edit.editor {
                    input.insert_str(&text.replace(['\r', '\n'], " "));
                    (edit.error, edit.confirm) = (None, false);
                }
            }
            Some(Dialog::SettingsSearch { input, index }) => {
                input.insert_str(text.trim());
                *index = 0;
            }
            Some(Dialog::Give(f)) if f.what == give::GiveFor::Card => {
                f.field = give::GiveField::Note;
                f.note.insert_str(&text.replace(['\r', '\n'], " "));
            }
            _ if self.filtering => {
                self.filter.insert_str(&text);
                self.fix_selection();
            }
            _ => {}
        }
        vec![]
    }

    // --- agent sessions (build step 1) ---------------------------------------------

    fn on_key_sessions(&mut self, key: Key) -> Vec<Effect> {
        match key.code {
            KeyCode::Char('q') => vec![Effect::Quit],
            KeyCode::Esc | KeyCode::Char('a') => {
                self.screen = Screen::Board;
                vec![]
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                vec![]
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected + 1 < self.project_sessions().len() {
                    self.selected += 1;
                }
                vec![]
            }
            KeyCode::Enter => match self.selected_session() {
                Some(s) => {
                    let id = s.id.clone();
                    self.open_session(id)
                }
                None => vec![],
            },
            // Agents run on cards, under their rules (PLAN.md 27): only a shell starts here.
            KeyCode::Char('t') => self.start_shell(),
            KeyCode::Char('x') => match self.selected_session() {
                Some(s) => vec![Effect::Send(ClientMsg::KillSession { session: s.id.clone() })],
                None => vec![],
            },
            _ => vec![],
        }
    }

    fn on_key_attached(&mut self, key: Key) -> Vec<Effect> {
        let id = self.attached.clone().expect("checked by caller");
        if key.is_leave_terminal() {
            return self.close_session();
        }
        if self.read_only() {
            return self.on_key_log(key);
        }
        match terminal_bytes(&key, false) {
            Some(data) => vec![Effect::Send(ClientMsg::TermInput { session: id, data })],
            None => vec![],
        }
    }

    /// The front end tells how much room the live window has. Sends a resize when it
    /// changed and a session is open.
    pub fn set_term_area(&mut self, cols: u16, rows: u16) -> Vec<Effect> {
        if self.term_area == (cols, rows) {
            return vec![];
        }
        self.term_area = (cols, rows);
        self.fit_resolver();
        self.fit_log();
        match &self.attached {
            Some(id) => vec![Effect::Send(ClientMsg::TermResize { session: id.clone(), cols, rows })],
            None => vec![],
        }
    }

    pub fn open_session(&mut self, id: SessionId) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.attached.as_ref() == Some(&id) {
            return effects;
        }
        if let Some(old) = self.attached.take() {
            effects.push(Effect::Send(ClientMsg::Detach { session: old }));
        } else {
            // From the board or a card: Ctrl+] comes back there, not to the session list.
            self.return_to = Some(self.screen).filter(|s| matches!(s, Screen::Board | Screen::Card) && matches!(self.project, ProjectStatus::Open(_)));
        }
        if let Some(i) = self.sessions.iter().position(|s| s.id == id) {
            self.selected = i;
        }
        self.screen = Screen::Sessions;
        self.dialog = None;
        self.term = TermView::default();
        self.log_view = None;
        self.attached = Some(id.clone());
        let (cols, rows) = self.term_area;
        if cols > 0 && rows > 0 {
            effects.push(Effect::Send(ClientMsg::TermResize { session: id.clone(), cols, rows }));
        }
        effects.push(Effect::Send(ClientMsg::Attach { session: id.clone() }));
        effects.push(Effect::Send(ClientMsg::Focus { session: Some(id) }));
        effects
    }

    fn close_session(&mut self) -> Vec<Effect> {
        let Some(id) = self.attached.take() else { return vec![] };
        self.term = TermView::default();
        self.log_view = None;
        if let Some(back) = self.return_to.take() {
            self.screen = back;
        }
        vec![
            Effect::Send(ClientMsg::Detach { session: id }),
            Effect::Send(ClientMsg::Focus { session: None }),
        ]
    }

    /// The user's shell in the project's folder.
    fn start_shell(&mut self) -> Vec<Effect> {
        let (cols, rows) = self.term_area;
        let n = self.project_sessions().len() + 1;
        vec![Effect::Send(ClientMsg::StartSession {
            cmd: Some(vec![default_shell()]),
            cwd: self.path.clone(),
            title: format!("Shell {n}"),
            cols: cols.max(20),
            rows: rows.max(5),
            project: self.project_id(),
        })]
    }

    fn upsert(&mut self, info: SessionInfo) {
        match self.sessions.iter_mut().find(|s| s.id == info.id) {
            Some(s) => *s = info,
            None => self.sessions.push(info),
        }
    }

    fn clamp_session(&mut self) {
        let len = self.project_sessions().len();
        if self.selected >= len {
            self.selected = len.saturating_sub(1);
        }
    }

    // --- text for the front end ----------------------------------------------------

    /// The key hints for the status bar.
    pub fn hints(&self) -> &'static str {
        if let Some(s) = self.attached_info() {
            if tasktrail_proto::is_dev_session(s) {
                return match &self.log_view {
                    Some(v) if v.select.is_some() => "y copy · Esc clear the selection · ↑↓ scroll · End newest output",
                    Some(_) => "End newest output · ↑↓ PgUp PgDn Home scroll · drag to select · Ctrl+A select all · Esc newest output",
                    None => "Esc back · ↑↓ PgUp PgDn Home scroll · drag to select · Ctrl+A select all",
                };
            }
            return "Ctrl+] back · every other key goes to the agent";
        }
        match &self.dialog {
            Some(Dialog::ArchiveMenu { .. }) => return "↑↓ choose · Enter or 1-2 go on · Esc cancel",
            Some(Dialog::ArchiveCount { .. }) => return "type a number · Enter go on · Esc cancel",
            Some(Dialog::ArchiveConfirm { .. }) => return "y archive them · n cancel",
            None if self.screen == Screen::Board && self.archiving.is_some() => return "↑↓ move · Enter pick · * all · a archive the picked · Esc cancel",
            None if self.screen == Screen::Archive && self.archive.searching => return "type a number or title · Enter done · Esc clear",
            None if self.screen == Screen::Archive => return "↑↓ move · Enter select · u unarchive · Esc back · ←→ page · / search · Tab all branches · * page",
            Some(Dialog::Task(f)) if f.asking_code => return "y make it a local task · n change the number",
            Some(Dialog::Task(f)) if f.editing.is_none() => return "Tab title/number/story · Enter (in title or number) or Ctrl+S save · Esc cancel",
            Some(Dialog::Task(_)) => return "Tab title/story · Enter (in title) or Ctrl+S save · Esc cancel",
            Some(Dialog::AddColumn(f)) => {
                return match f.kind {
                    crate::columns::ColumnType::Branch => "Tab regular column · type to filter · ↑↓ pick the branch · Enter add · Esc cancel",
                    crate::columns::ColumnType::Regular => "Tab branch column · type the name · Enter add · Esc cancel",
                }
            }
            Some(Dialog::RenameProject { .. }) => return "type the new name · Enter save · Esc cancel",
            Some(Dialog::CloneTo { .. }) => return "↑↓ choose the column · Enter clone there · Esc cancel",
            Some(Dialog::BoardSettings(_)) => return "↑↓ field · ←→ choose · Enter save · Esc cancel",
            Some(Dialog::Delete(d)) if d.only_the_card() => return "y or Enter delete · any other key cancels",
            Some(Dialog::Delete(d)) if d.rows().len() == 1 => return "Space or 1 tick · Enter delete · Esc cancel",
            Some(Dialog::Delete(d)) if d.rows().len() == 2 => return "Space or 1-2 tick · Enter delete · Esc cancel",
            Some(Dialog::Delete(_)) => return "Space or 1-3 tick · Enter delete · Esc cancel",
            Some(Dialog::ConfirmRemoveBoard { .. }) | Some(Dialog::LeaveQueue { .. }) => {
                return "y yes · any other key no"
            }
            Some(Dialog::Help { .. }) => return "↑↓ PgUp PgDn scroll · Tab next section · Esc close",
            Some(Dialog::Sessions { .. }) => return "↑↓ choose · Enter show its output · c go back to it · Esc close",
            Some(Dialog::Changes(f)) => return App::changes_hint(f),
            Some(Dialog::Give(f)) if f.field == give::GiveField::Note => return "type a note · Enter start · Tab next field · Esc cancel",
            Some(Dialog::Give(f)) if f.field == give::GiveField::For => return "←→ change · Enter save · Tab next field · Esc cancel",
            Some(Dialog::Give(_)) => return "↑↓ choose · Enter start · Tab next field · e its rules · Esc cancel",
            Some(Dialog::Switch(_)) => return "↑↓ choose · Enter switch · any other key cancels",
            Some(Dialog::CardAgents { card, .. }) if self.takes_back(card, self.agent_role(card)).is_some() => return "↑↓ choose · Enter show its session · n run an agent · H every session · Esc close",
            Some(Dialog::CardAgents { .. }) => return "↑↓ choose · Enter open it (a stopped one resumes) · n run an agent · p plan again · x stop it · H every session · Esc close",
            Some(Dialog::StopAgent { .. } | Dialog::ConfirmMove { .. } | Dialog::ConfirmResume { .. }) => return "y yes · any other key no",
            Some(Dialog::ConfirmMoveEventRemove { .. }) => return "y remove · any other key keeps it",
            Some(Dialog::ConfirmPlan { .. }) => return "y plan it now · m only move it · any other key cancels",
            Some(Dialog::ConfirmBatch { planners, .. }) if !planners.is_empty() => return "y move them and start the Planners · m only move them · any other key cancels",
            Some(Dialog::ConfirmBatch { .. }) => return "y move them · any other key cancels",
            Some(Dialog::MoveEvent(_)) => return "↑↓ field · ←→ choose (Space too) · Enter save · Esc cancel",
            Some(Dialog::SessionLog { n: 0, .. }) => return "↑↓ PgUp PgDn Home End scroll · r reload · Esc close",
            Some(Dialog::SessionLog { .. }) => return "↑↓ PgUp PgDn Home End scroll · r reload · Esc back to the sessions",
            Some(Dialog::Input { purpose: InputPurpose::PlanNext, .. }) => return "type a number · Enter start the Planners · Esc cancel",
            Some(Dialog::Input { purpose: InputPurpose::Target(_), .. }) => return "type a branch (empty clears) · Enter set it · Esc cancel",
            Some(Dialog::Input { purpose: InputPurpose::Buffer(_), .. }) => return "type minutes (empty uses the size's table) · Enter set it · Esc cancel",
            Some(Dialog::Input { .. }) => return "type · Ctrl+U clear · Enter save · Esc cancel",
            Some(Dialog::SettingsSearch { .. }) => return "type · ↑↓ select · Enter show it · Esc back",
            Some(Dialog::SettingEdit(e)) if matches!(e.editor, settings_edit::Editor::Choice { .. }) => return "↑↓ choose · Enter save · Esc cancel",
            Some(Dialog::SettingEdit(e)) if e.confirm => return "Enter save · Esc cancel",
            Some(Dialog::SettingEdit(_)) => return "type · Ctrl+U clear · Enter save · Esc cancel",
            Some(Dialog::NewAgentType { .. }) => return "↑↓ choose · Enter or 1-2 go on · Esc cancel",
            Some(Dialog::Worktree { .. } | Dialog::Parts { .. }) => return "↑↓ select · Enter open the task · Esc back",
            Some(Dialog::ModelPick(p)) if p.effort.is_some() => return "↑↓ choose · type to search · ←→ effort · Enter save both · Ctrl+R ask the provider again · Esc cancel",
            Some(Dialog::ModelPick(_)) => return "↑↓ choose · type to search · Enter use it · Ctrl+R ask the provider again · Esc cancel",
            Some(Dialog::ConfirmGroupRemove { .. } | Dialog::ConfirmRuleRemove { .. } | Dialog::ConfirmAgentRemove { .. }) => return "y yes · any other key no",
            Some(Dialog::MergeChoice { needs, .. }) if !needs.is_empty() => return "↑↓ or 1/2/3 choose · Enter merge · Esc cancel",
            Some(Dialog::MergeChoice { .. }) => return "↑↓ or 1/2 choose · Enter merge · Esc cancel",
            Some(Dialog::AlsoOpen { .. }) => return "↑↓ choose · Space tick · Enter open the branch there too · Esc cancel",
            Some(Dialog::Cleanup { blocked, .. }) if blocked.is_empty() => return "y clean up · any other key cancels",
            Some(Dialog::Cleanup { .. }) => return "fix what stops it first · any key closes",
            Some(Dialog::Fetch(f)) if f.on_project => return "←→ the VivaOS project to search in (a code can be in more than one) · ↓ the search · Esc cancel",
            Some(Dialog::Fetch(f)) if f.in_list => return "↑↓ choose · Space tick · a tick all · Enter import the ticked (or the chosen) card · Esc cancel",
            Some(Dialog::Fetch(_)) => return "type codes (TK-0084, ST-0050) or title words · Enter search · ↑ project · ↓ the results · Esc cancel",
            Some(Dialog::StatusRule(_)) => return "↑↓ field · ←→ change · Space toggle · Enter save · d remove the rule · Esc cancel",
            Some(Dialog::MakeTask(_)) => return "↑↓ field · ←→ change · Enter create it in VivaOS · Esc cancel",
            Some(Dialog::LogWork(_)) => return "Tab time · note · Enter log it in VivaOS · Esc cancel",
            Some(Dialog::Projects { .. }) => return "↑↓ choose · Enter or 1-9 open it here · Esc cancel",
            Some(Dialog::Agent(f)) if f.editor.as_ref().is_some_and(|e| e.field == agents::EDIT_KIND) => return "←→ stories · issues · both · Tab next · Ctrl+S save the template · Esc back",
            Some(Dialog::Agent(f)) if f.editor.is_some() => return "Tab name · for · text · Ctrl+S save the template · Esc back",
            Some(Dialog::Agent(f)) if f.field == agents::PANEL_INSTRUCTION => return "your own words, first in the prompt (optional) · Tab template · Ctrl+S save prompt · Ctrl+R run · Esc cancel",
            Some(Dialog::Agent(f)) if f.field == agents::PANEL_TEMPLATE => return "←→ choose · Ctrl+E edit · Ctrl+T new · Ctrl+D default · Del remove · Ctrl+S save prompt · Enter run",
            Some(Dialog::Agent(f)) if f.field == agents::PANEL_PROVIDER => return "←→ Claude · opencode · Codex · ↑↓ field · Enter run · Ctrl+S save · Esc cancel",
            Some(Dialog::Agent(f)) if f.field == agents::PANEL_EFFORT => return "←→ how hard the model thinks, for this card · default: as the settings say · ↑↓ field · Enter run · Ctrl+S save · Esc cancel",
            Some(Dialog::Agent(_)) => return "type to search · ←→ choose the model · empty: the default · Enter run · Ctrl+S save · Esc cancel",
            Some(Dialog::Work(f)) => {
                use crate::work::{NewField, WorkTab};
                return match f.tab {
                    _ if f.on_tabs => "←→ choose · Tab next section · Enter go in · Esc cancel",
                    WorkTab::New => match f.field {
                        NewField::Source if f.clone => "Tab next section · ↑↓ pick the start · type to filter · Enter clone with this branch · Esc cancel",
                        NewField::Source if f.plan => "Tab next section · ↑↓ pick the start · type to filter · Enter create the worktree, then the Planner · Esc cancel",
                        NewField::Source => "Tab next section · ↑↓ pick the start · type to filter · Enter create the branch · Esc cancel",
                        NewField::Env => "Tab next section · ←→ choose the environment · Enter create · Esc cancel",
                        NewField::Prefix => "Tab next section · type the prefix · Enter create · Esc cancel",
                        NewField::Feature => "Tab next section · type the clone's feature · Enter create · Esc cancel",
                    },
                    WorkTab::Existing if f.clone => "↑↓ select · type to filter · Enter clone on it · Tab the tabs above · Esc cancel",
                    WorkTab::Existing => "↑↓ select · type to filter · Enter use it · Tab the tabs above · Esc cancel",
                    WorkTab::Share if f.keep.is_some() => "↑↓ select · Enter choose (one agent works there at a time) · Esc cancel",
                    WorkTab::Share => "↑↓ select · Enter share its worktree (one agent works there at a time) · Tab the tabs above · Esc cancel",
                }
            }
            None => {}
        }
        if self.filtering {
            return "type to filter · Enter keep · Esc clear";
        }
        if let Some(m) = &self.moving {
            if m.from.is_some() {
                return "↑↓ cursor · Space pick · a all · ←→ pick a board (or 1-9) · Enter move · Esc cancel";
            }
            return "←→ pick a board (or 1-9) · Enter move · Esc cancel";
        }
        match self.screen {
            // Its own hints are given above, with the dialogs'.
            Screen::Archive => "Esc back",
            Screen::Resolver => self.resolver_hints(),
            Screen::Sessions => "↑↓ select · Enter open · t shell · x stop · P projects · Esc board · q quit",
            Screen::Jobs if self.jobs_screen.filtering => "type to filter · Enter keep it · Esc clear",
            Screen::Jobs => "↑↓ move · Enter steps · / filter · Esc back",
            Screen::Card if self.select.is_some_and(|s| s.keys) => "arrows move · Shift+arrows or v select · w b words · 0 $ line · y copy · Y Markdown · Ctrl+A story · Esc stop",
            Screen::Card if self.select.is_some() => "y Enter or right-click copy · Shift+arrows grow · Esc clear",
            Screen::Card => "c agent · p prompt · e edit · m move · s select · z size · b buffer · v editor · ? all keys · Esc back",
            Screen::Settings => match self.settings.tab {
                Tab::Project | Tab::Global if self.settings.advanced => "/ search · ←→ tab · ↑↓ field · Enter change · Space on/off · a show fewer settings · Esc back",
                Tab::Project | Tab::Global => "/ search · ←→ tab · ↑↓ field · Enter change · Space on/off · a show all settings · Esc back",
                Tab::Groups => "←→ tab · ↑↓ select · n new group · + add this repo · m make mother · d remove · Esc back",
                Tab::Links => self.links_hints(),
                Tab::Rules => self.rules_hints(),
                Tab::Events => "↑↓ select · n new event · Enter change · Space on/off · d remove · ←→ tab · Esc back",
            },
            Screen::Board => match self.project {
                ProjectStatus::Open(_) if self.selected_card().is_some_and(|c| self.model().is_some_and(|m| m.group_of(&c).is_some())) => {
                    "= shared worktree · Enter open · c agent · m move · / filter · ? all keys · q quit"
                }
                ProjectStatus::Open(_) if self.columns().get(self.col).is_some_and(|c| c.kind == ColumnKind::Destination) => {
                    "Ctrl+A archive · Ctrl+O archived · Enter open · m move · / filter · ? all keys · q quit"
                }
                ProjectStatus::Open(_) if self.model().is_some_and(|m| m.meta.settings.adapter == tasktrail_proto::Adapter::Vivaos) => {
                    "n new task · Enter open · c agent · m move · i import · / filter · s settings · ? all keys · q quit"
                }
                ProjectStatus::Open(_) => {
                    "n new task · Enter open · c agent · m move · / filter · s settings · ? all keys · q quit"
                }
                ProjectStatus::Missing { repo_root: Some(_), .. } => {
                    "i set up this repo · P open a project · s settings · a agent sessions · q quit"
                }
                _ => "P open a project · s settings · a agent sessions · q quit",
            },
        }
    }
}

/// Every key, for the help screen (PLAN.md, section 7), grouped as the help shows it.
pub const HELP: &[(&str, &[(&str, &str)])] = &[
    ("Start here  (everything below is optional)", &[
        ("The usual order", "n new task → c plan it → W approve the plan and start the work → the agents work and review → m move it to a branch column to merge it"),
        ("n", "new task: a title is enough, the story is optional"),
        ("c", "run an agent on the task. On a new task it starts the Planner, which reads your code and writes a plan"),
        ("W", "approve the plan: makes the task's branch and worktree, and the Worker starts coding"),
        ("m", "move the task to another column (or drag it with the mouse); a branch column merges it there"),
        (",", "the column's settings: its name, whether it needs or makes a task's branch, and whether tasks can come back to it (not for branch columns)"),
        ("Enter", "open the task to see its plan, changes and status"),
        ("s", "settings: this project, all projects, linked groups, agent rules, board events. / searches them all by name, everyday words or CLI key; Enter opens a setting, Space flips an on/off one. Rarely used settings stay hidden until you press a"),
        ("?  /  q", "this help  /  quit (agents keep running)"),
    ]),
    ("Getting around", &[
        ("← → / h l", "previous / next column"),
        ("↑ ↓ / k j", "previous / next card (g / G: first / last)"),
        ("/", "filter cards by title or id, in:<branch> / -in:<branch> by branch; Esc clears"),
        ("a", "every running agent in this project"),
        ("y", "background jobs: deletes and cleanups, their progress and failures (tasktrail jobs opens them in a window of their own)"),
        ("P", "switch to another project (agents keep running)"),
        ("Esc", "close a dialog, or go back one screen"),
    ]),
    ("Tasks  (the selected card, on the board or in its view)", &[
        ("e", "edit the card's title and story"),
        ("m, then ← → and Enter", "pick the column to move the card to (or m then 1-9)"),
        ("m, then ↑ ↓ and Space", "on the board: pick more cards of the same column to move with it (a picks all, Esc cancels)"),
        ("Shift+← → / H L", "move the card to the previous / next column"),
        ("Shift+↑ ↓ / K J", "move the card up / down in its column"),
        ("t", "the branch the task is heading to (shown as → branch; m starts there once it is ready to merge)"),
        ("Ctrl+P", "plan the next few tasks from To do at once (it asks how many; each gets its own Planner)"),
        ("d", "delete the card, with its folder, branch and session history"),
        ("D", "clean up a finished task: worktrees, local branches, port block"),
        ("=", "on a task with a WT strip: list every task that shares its worktree, also ones in other columns or hidden by the filter (a click on the strip too)"),
        ("^", "on a part (↳ TK-104 on its tile): open the task it belongs to; on a task with parts: list them, wherever they are (a click on those lines too). Moving a task moves its parts with it, and it follows by itself once all its parts are in one column"),
        ("Y", "clone the task into a column you choose, to do it again on another branch; its agents can read how the first one was done"),
    ]),
    ("How the agents work", &[
        ("One column each", "the Planner works on Planning, the Worker on Work in Progress, the Reviewer on Review; moving a task away stops that agent (c resumes it)"),
        ("Workers at once", "only 3 run together by default (Settings → All projects); the rest wait in a queue and start when there is room"),
        ("Review", "when the Worker says it is done, the checks run; if they pass, the task moves to Review"),
        ("◌ / ⚠ on a task", "◌ starting up · ⚠ nothing happening, press c to look"),
    ]),
    ("Agents", &[
        ("$", "everything TaskTrail ran for the task (git commands and their output), for when something goes wrong"),
        ("p", "write what the agent is told: your own words, a template and the story. Ctrl+S saves it (the task shows ● ready); Ctrl+T / Ctrl+E write templates"),
        ("M", "the model and the effort (how hard it thinks) of the task's agent: Ctrl+S saves them, Enter also runs it. The effort is this task's only; a picked model also becomes the default"),
        ("c  (again)", "once a task has had an agent, c lists them: Enter opens one (a stopped one carries on), n opens the run panel to change provider or model, p plans again once the work has started (stop the Worker first), x stops one, H lists earlier runs"),
        ("@", "give the task to one of your own agents, for a job of its own (To do, Ready to merge, your columns and branch columns): it reads the code, does its job and leaves a report; the task stays. It can also take every card that comes to the column. Where an agent proposes changes to cards (new parts, stories, priorities), the same key lists them for you to apply"),
        ("O", "switch the card's agent to another CLI (Claude, opencode, Codex) and carry its work over: between turns at once, else when the turn ends (O again: now); the first choice goes back to the CLI it came from"),
        ("Q", "stop the card's running agent (asks first; c resumes it later); with the mouse: ■ next to the agent on the tile"),
        ("!", "the task's priority: normal → high (▲) → low (▼); a high one is first in the queue"),
        ("V", "run the project's checks now (they also run when the Worker is done)"),
        ("s  (task view)", "select text with the keys: arrows move, Shift+arrows or v select, w/b words, 0/$ line start and end; y, Enter or Ctrl+C copies, Y copies the story's or plan's Markdown, Ctrl+A selects the story (or the plan), Esc stops"),
        ("drag  (task view)", "select text with the mouse (double-click a word, triple-click a line; past the edge it scrolls); right-click, y, Enter or Ctrl+C copies. Settings: Copy on select copies when you let go"),
        ("z  (task view)", "the task's size: S → M → L → XL; yours, so agents leave it alone"),
        ("g  (task view)", "the task's review gate: the project's → enforce (approved only when everything is tested and in order) → warn (it moves on, and the timeline says what was missing)"),
        ("b  (task view)", "the task's buffer in minutes (empty: from the size's table in Settings, worklog.buffer)"),
        ("U", "log time on the VivaOS task: the agents' unlogged working time is suggested"),
        ("L  (task view)", "save the Worker's changes as a commit (also done by itself when the Worker is done)"),
        ("tasktrail team", "the command agents use to see who else worked on their task"),
        ("Ctrl+]", "leave an agent's terminal and go back to where you were (inside it, every other key goes to the agent)"),
    ]),
    ("Branch & dev server", &[
        ("w", "the task's branch and workspace folder (made when it moves to Work in Progress; made again if the folder is gone)"),
        ("W", "approve the plan and start the work: makes the branch (from the default source branch when there is one) and the Worker starts by itself"),
        ("v", "open the card's worktree in the editor (or click ⎇ on its tile)"),
        ("r / x", "run / stop the task's dev server"),
        ("dev server output", "read-only: wheel, ↑↓, PgUp, PgDn, Home and End scroll; drag selects (double-click a word, triple-click a line), y, Ctrl+C or right-click copies; Esc goes back"),
        ("o", "open the task's dev server in the browser"),
        ("r  (running)", "show the dev server's terminal (starting it leaves the board in front)"),
        ("l  (card view)", "show the dev server's output"),
        ("A", "also open the branch in the other linked projects"),
    ]),
    ("Archive  (branch columns)", &[
        ("Ctrl+A", "archive finished cards: a number of them from the bottom of the column, or cards you pick (Enter picks, * all, a archives, Esc cancels). Archived cards aren't loaded when TaskTrail opens"),
        ("Ctrl+O", "show the archive of the column's branch: ←→ pages, / searches by number or title, Tab all branches, Enter selects, u unarchives, Esc back"),
    ]),
    ("Merging", &[
        ("move to a branch column", "merges the task there (on your computer only, never pushed)"),
        ("move a merged task back to Work in Progress", "reopens it"),
        ("R", "fix a merge's conflicts (1-4 keep a side, v lines, e edit, c ask Claude, s commit)"),
        ("E / C / X", "a merge in progress: open in editor / finish it / cancel it"),
        ("F", "fetch, then check which branches each task has reached"),
        ("f  (branch column)", "what this branch has that the next one doesn't (again: clear)"),
    ]),
    ("Columns & project", &[
        ("b / +", "add a column: a branch (moving a task there merges it) or a plain one"),
        ("B", "remove the selected column (only ones you added, and only when empty)"),
        ("z", "minimize the selected column to a thin strip, or open it again (Enter opens it too)"),
        ("N", "rename the project"),
        ("F5", "reload the project"),
    ]),
    ("VivaOS", &[
        ("i", "import: search VivaOS by code or title, then load the card you pick onto To do"),
        ("T", "make the local task a VivaOS story"),
        ("S  (branch column)", "the VivaOS status tasks get when they land on this branch"),
    ]),
    ("Mouse", &[
        ("click", "select a card, column, row, tab or field; key chips in the bars act as their key"),
        ("double-click", "open the card or the row (in lists, the same as Enter)"),
        ("drag a card", "onto another column to move it there, onto a card of its column to reorder"),
        ("wheel", "move the selection, or scroll the card, the help and the resolver's panels"),
        ("− on a column", "minimize it; click the thin strip to open it again"),
        ("agent on a tile", "click it for the card's agents (c); ■ beside it stops the running agent (Q)"),
        ("◆ TaskTrail / waiting", "back to the board / the agent sessions"),
        ("Shift+drag", "select text to copy (the terminal's own selection)"),
    ]),
];

/// Lines the help has: a heading and a blank line per group, plus its keys.
pub fn help_lines() -> u16 {
    HELP.iter().map(|(_, keys)| keys.len() as u16 + 2).sum()
}

fn default_shell() -> String {
    if cfg!(windows) {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
    } else {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())
    }
}

/// `tasktrail://session/<id>` → the session id.
pub fn parse_link(link: &str) -> Option<SessionId> {
    let rest = link.strip_prefix("tasktrail://")?;
    let id = rest.strip_prefix("session/")?.trim_end_matches('/');
    (!id.is_empty()).then(|| id.to_string())
}

/// `tasktrail://card/<project>/<id>` → the project id and the card id (PLAN-29, 29.3a).
pub fn parse_card_link(link: &str) -> Option<(String, CardId)> {
    let rest = link.strip_prefix("tasktrail://")?.strip_prefix("card/")?.trim_end_matches('/');
    let (project, card) = rest.split_once('/')?;
    (!project.is_empty() && !card.is_empty() && !card.contains('/')).then(|| (project.to_string(), card.to_string()))
}

/// The link that opens the board on a card.
pub fn card_link(project: &str, card: &str) -> String {
    format!("tasktrail://card/{project}/{card}")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tasktrail_core::project::ProjectState;
    use tasktrail_proto::{AgentStatus, ProjectMeta, ProjectView};

    fn info(id: &str) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            title: id.into(),
            status: AgentStatus::Working,
            last_event: None,
            agent_session_id: None,
            provider: None,
            card: None,
            role: None,
            project: Some("p".into()),
        }
    }

    pub(crate) fn open_app(cards: &[&str]) -> (App, ProjectState) {
        let mut p = ProjectState::new(ProjectMeta {
            id: "p".into(),
            name: "repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            // The Planner's worktree is made by itself from here (else the dialog asks).
            settings: tasktrail_core::settings::ProjectSettings { default_source: Some("main".into()), ..Default::default() },
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        // Most tests are about what comes after To do: their project has no To do column
        // (as one made before it was added), so their cards start on Planning.
        p.boards.retain(|b| b.id != tasktrail_core::model::TODO);
        for c in cards {
            p.create_card(c, 0).unwrap();
        }
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        (app, p)
    }

    fn key(c: char) -> Key {
        Key::plain(KeyCode::Char(c))
    }

    pub(crate) fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    #[test]
    fn new_task_dialog_creates_a_card() {
        let (mut app, _) = open_app(&[]);
        app.on_key(key('n'));
        for c in "Fix login".chars() {
            app.on_key(key(c));
        }
        // Title, then the task number, then the story.
        app.on_key(Key::plain(KeyCode::Tab));
        app.on_key(Key::plain(KeyCode::Tab));
        app.on_paste("line one\nline two".into());
        let effects = app.on_key(Key::ctrl('s'));
        match sent(&effects)[..] {
            [ClientMsg::CreateCard { title, story, id, .. }] => {
                assert_eq!(title, "Fix login");
                assert_eq!(story, "line one\nline two");
                assert_eq!(*id, None, "no number typed: made as usual");
            }
            ref other => panic!("{other:?}"),
        }
        assert!(app.dialog.is_none());
    }

    fn type_in(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_key(key(c));
        }
    }

    #[test]
    fn a_new_task_can_have_its_own_number() {
        // PLAN-29, 29.3b.
        let (mut app, mut p) = open_app_with_todo(&["Old"]);
        app.on_key(key('n'));
        type_in(&mut app, "Crash on save");
        app.on_key(Key::plain(KeyCode::Tab));
        assert!(matches!(&app.dialog, Some(Dialog::Task(f)) if f.focus == Field::Number));
        type_in(&mut app, "bug-12");
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let [ClientMsg::CreateCard { id: Some(id), request: None, .. }] = &sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(id, "BUG-12", "uppercased");

        // A bare number is a TT- number; a taken one is refused in the dialog.
        app.on_key(key('n'));
        type_in(&mut app, "Again");
        app.on_key(Key::plain(KeyCode::Tab));
        type_in(&mut app, "1");
        assert!(sent(&app.on_key(Key::plain(KeyCode::Enter))).is_empty());
        assert!(app.message.as_deref().is_some_and(|m| m.contains("TT-1 is already on the board (Old)")), "{:?}", app.message);
        assert!(matches!(&app.dialog, Some(Dialog::Task(f)) if f.focus == Field::Number), "the dialog stays open on the number");
        app.on_key(Key::plain(KeyCode::Backspace));
        type_in(&mut app, "bad id");
        assert!(sent(&app.on_key(Key::plain(KeyCode::Enter))).is_empty());
        assert!(app.message.as_deref().is_some_and(|m| m.contains("letters, digits and -")), "{:?}", app.message);
        app.dialog = None;

        // With VivaOS, a VivaOS-shaped number asks first; n goes back, y makes it local.
        p.meta.settings.adapter = tasktrail_proto::Adapter::Vivaos;
        app.on_daemon(DaemonMsg::ProjectChanged { project: p.meta.clone() });
        app.on_key(key('n'));
        type_in(&mut app, "Looks like VivaOS");
        app.on_key(Key::plain(KeyCode::Tab));
        type_in(&mut app, "TK-0123");
        assert!(sent(&app.on_key(Key::plain(KeyCode::Enter))).is_empty());
        assert!(matches!(&app.dialog, Some(Dialog::Task(f)) if f.asking_code));
        app.on_key(key('n'));
        assert!(matches!(&app.dialog, Some(Dialog::Task(f)) if !f.asking_code && f.focus == Field::Number));
        app.on_key(Key::plain(KeyCode::Enter));
        let effects = app.on_key(key('y'));
        let [ClientMsg::CreateCard { id: Some(id), request: None, .. }] = &sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(id, "TK-0123");
        assert!(app.fetching.is_empty(), "a typed number needs no tile: the daemon makes it at once");

        // Editing a task has no number field.
        app.on_key(key('e'));
        if let Some(Dialog::Task(f)) = &app.dialog {
            assert!(f.editing.is_some());
            app.on_key(Key::plain(KeyCode::Tab));
        }
        assert!(!matches!(&app.dialog, Some(Dialog::Task(f)) if f.focus == Field::Number));
    }

    /// Gives a card a workspace, so moving it to Work in Progress doesn't ask for one.
    pub(crate) fn with_workspace(app: &mut App, p: &mut ProjectState, card: &str) {
        let ws = tasktrail_proto::Workspace {
            branch: "feature/dev@x".into(),
            worktree: "D:/x".into(),
            origin: tasktrail_proto::WorkspaceOrigin::Existing,
            fork_point: None,
            env: Some("dev".into()),
            port: Some(20010),
            domain: None,
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: false,
            missing: false,
            deps: None,
        };
        let meta = p.set_workspace(card, Some(ws), 0).unwrap();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: meta });
    }

    /// A project with its To do column, as a new one has: the tasks start there.
    pub(crate) fn open_app_with_todo(cards: &[&str]) -> (App, ProjectState) {
        let mut p = ProjectState::new(ProjectMeta {
            id: "p".into(),
            name: "repo".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            // The Planner's worktree is made by itself from here (else the dialog asks).
            settings: tasktrail_core::settings::ProjectSettings { default_source: Some("main".into()), ..Default::default() },
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        for c in cards {
            p.create_card(c, 0).unwrap();
        }
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() },
        });
        (app, p)
    }

    /// PLAN-34 34.5: after random daemon messages, keys and filter edits, the cached board
    /// view is always the one a fresh build makes.
    #[test]
    fn the_cached_board_is_always_the_fresh_one() {
        let titles: Vec<String> = (0..40).map(|i| format!("Task {i} {}", ["auth", "invoice", "grn"][i % 3])).collect();
        let refs: Vec<&str> = titles.iter().map(String::as_str).collect();
        let (mut app, mut p) = open_app_with_todo(&refs);
        p.add_destination("dev", tasktrail_proto::Stage::Dev).unwrap();
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as usize
        };
        for step in 0..600 {
            let ids: Vec<String> = p.cards.keys().cloned().collect();
            let card = ids[next(ids.len())].clone();
            match next(12) {
                0 => {
                    let boards: Vec<String> = p.boards.iter().filter(|b| !matches!(b.kind, tasktrail_proto::BoardKind::Destination { .. })).map(|b| b.id.clone()).collect();
                    let to = boards[next(boards.len())].clone();
                    if p.move_card(&card, &to, None, step as u64).is_ok() {
                        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
                        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
                    }
                }
                1 => {
                    let c = p.cards.get_mut(&card).unwrap();
                    c.title = format!("{} {}", c.title, ["auth", "x", "invoice"][step as usize % 3]);
                    c.priority = c.priority.next();
                    app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: c.clone() });
                }
                2 => {
                    let c = p.cards.get_mut(&card).unwrap();
                    if c.placements.is_empty() {
                        c.placements.push(tasktrail_core::model::Placement {
                            branch: "dev".into(),
                            state: tasktrail_proto::PlacementState::Found,
                            at: step as u64,
                            merge_worktree: None,
                            base: None,
                            newer_commits: false,
                            picked: None,
                        });
                    } else {
                        c.placements.clear();
                    }
                    app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: c.clone() });
                }
                3 => {
                    let mut list = Vec::new();
                    let picked: Vec<(usize, &String)> = ids.iter().enumerate().filter(|_| next(4) == 0).collect();
                    for (i, id) in picked {
                        let mut s = planner_info(&format!("s{step}-{i}"), id);
                        match next(3) {
                            0 => {}
                            1 => {
                                s.role = None;
                                s.title = format!("{}{id}", tasktrail_proto::DEV_TITLE);
                            }
                            _ => s.status = tasktrail_proto::AgentStatus::Exited { code: 0 },
                        }
                        list.push(s);
                    }
                    app.on_daemon(DaemonMsg::Sessions { list });
                }
                4 => {
                    let list = ids.iter().filter(|_| next(5) == 0).enumerate().map(|(i, id)| tasktrail_proto::QueuedAgent { project: "p".into(), card: id.clone(), role: tasktrail_proto::AgentRole::Worker, position: i as u32 + 1 }).collect();
                    app.on_daemon(DaemonMsg::Queue { list });
                }
                5 if p.cards.len() > 5 => {
                    p.delete_card(&card).ok();
                    app.on_daemon(DaemonMsg::CardRemoved { project: "p".into(), card: card.clone() });
                    app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
                }
                6 => {
                    // Typing a filter letter by letter (each letter narrows the kept view),
                    // now and then taking one back.
                    app.on_key(key('/'));
                    for _ in 0..=next(3) {
                        if next(4) == 0 {
                            app.on_key(Key::plain(KeyCode::Backspace));
                        } else {
                            app.on_key(key(['a', 'u', 'i', 'n', 's', ' '][next(6)]));
                        }
                        assert_eq!(*app.columns(), app.columns_untimed(), "step {step}, typing");
                    }
                    app.on_key(Key::plain(KeyCode::Enter));
                }
                7 => {
                    app.on_key(Key::plain(KeyCode::Esc));
                }
                8 => {
                    // A key that puts a busy text on the selected tile.
                    app.on_key(key('c'));
                    app.dialog = None;
                }
                _ => {
                    app.on_key(key(['j', 'k', 'h', 'l', 'g', 'G'][next(6)]));
                }
            }
            assert_eq!(*app.columns(), app.columns_untimed(), "step {step}");
        }
    }

    #[test]
    fn an_empty_to_do_shows_the_task_on_its_way() {
        // PLAN-29, 29.5: with VivaOS, a new task waits on vivasync for its id.
        let (mut app, mut p) = open_app_with_todo(&[]);
        p.meta.settings.adapter = tasktrail_proto::Adapter::Vivaos;
        app.on_daemon(DaemonMsg::ProjectChanged { project: p.meta.clone() });
        app.on_key(key('n'));
        for c in "Fix login".chars() {
            app.on_key(key(c));
        }
        let effects = app.on_key(Key::ctrl('s'));
        let [ClientMsg::CreateCard { request: Some(request), .. }] = &sent(&effects)[..] else { panic!("{effects:?}") };
        let request = request.clone();
        let todo = app.columns().iter().find(|c| c.kind == crate::board::ColumnKind::Todo).cloned().unwrap();
        assert!(todo.cards.is_empty());
        assert_eq!(todo.pending.len(), 1, "the empty To do has the tile");
        assert_eq!((todo.pending[0].kind, todo.pending[0].title.as_str()), (crate::board::PendingKind::New, "Fix login"));
        assert!(app.animating());
        // Another window's answer doesn't take it; this one's does.
        app.on_daemon(DaemonMsg::CardCreated { project: "p".into(), request: "other".into(), card: "TT-9".into() });
        assert_eq!(app.fetching.len(), 1);
        app.on_daemon(DaemonMsg::CardCreated { project: "p".into(), request, card: "TT-1".into() });
        assert!(app.fetching.is_empty());

        // An error ends a New tile; an import keeps waiting for its FetchFailed.
        app.on_key(key('n'));
        app.on_key(key('x'));
        app.on_key(Key::ctrl('s'));
        app.fetching.push(crate::board::PendingTile::import("ST-0050", "GRN filter"));
        app.on_daemon(DaemonMsg::Error { message: "vivasync failed".into() });
        assert_eq!(app.fetching.iter().map(|t| t.code.as_str()).collect::<Vec<_>>(), ["ST-0050"]);

        // Without the adapter the card is made at once: no tile, no request.
        let (mut app, _) = open_app_with_todo(&[]);
        app.on_key(key('n'));
        app.on_key(key('y'));
        let effects = app.on_key(Key::ctrl('s'));
        assert!(matches!(&sent(&effects)[..], [ClientMsg::CreateCard { request: None, .. }]));
        assert!(app.fetching.is_empty());
    }

    #[test]
    fn moving_a_to_do_card_to_planning_asks_before_starting_the_planner() {
        let shift_right = Key { code: KeyCode::Right, mods: crate::keys::Mods { shift: true, ..Default::default() } };
        // y: the Planner starts (the daemon brings the card onto Planning first).
        let (mut app, _) = open_app_with_todo(&["a"]);
        let card = app.selected_card().unwrap();
        assert!(app.on_key(shift_right).is_empty());
        assert!(matches!(&app.dialog, Some(Dialog::ConfirmPlan { board, .. }) if board == "planning"), "{:?}", app.dialog);
        assert!(app.hints().contains("y plan it now"));
        let effects = app.on_key(key('y'));
        assert!(matches!(sent(&effects)[..], [ClientMsg::StartAgent { role: tasktrail_proto::AgentRole::Planner, card: c, .. }] if *c == card), "{effects:?}");

        // m: only moves it.
        let (mut app, _) = open_app_with_todo(&["a"]);
        app.on_key(shift_right);
        let effects = app.on_key(key('m'));
        assert!(matches!(sent(&effects)[..], [ClientMsg::MoveCard { board, .. }] if board == "planning"), "{effects:?}");

        // Anything else cancels: nothing is sent, nothing moves.
        let (mut app, _) = open_app_with_todo(&["a"]);
        app.on_key(shift_right);
        assert!(app.on_key(Key::plain(KeyCode::Esc)).is_empty() && app.dialog.is_none());

        // Moving on from Planning, or between other columns, doesn't ask.
        let (mut app, _) = open_app_with_todo(&["a"]);
        let effects = app.on_key(key('m'));
        assert!(effects.is_empty());
        assert!(app.dialog.is_none());
    }

    #[test]
    fn ctrl_p_plans_the_top_tasks_of_to_do() {
        let ctrl_p = Key { code: KeyCode::Char('p'), mods: crate::keys::Mods { ctrl: true, ..Default::default() } };
        let (mut app, _) = open_app_with_todo(&["a", "b", "c", "d"]);
        assert!(app.on_key(ctrl_p).is_empty());
        assert!(matches!(&app.dialog, Some(Dialog::Input { purpose: InputPurpose::PlanNext, .. })), "{:?}", app.dialog);
        // Not a number, or too many: it says so and sends nothing.
        for text in ["x", "0", "11"] {
            let Some(Dialog::Input { input, .. }) = &mut app.dialog else { panic!("{text}: {:?}", app.dialog) };
            *input = crate::text::TextInput::new(text);
            assert!(app.on_key(Key::plain(KeyCode::Enter)).is_empty(), "{text}");
            assert!(app.message.as_deref().is_some_and(|m| m.starts_with("Not saved")), "{text}: {:?}", app.message);
            app.on_key(ctrl_p);
        }
        let Some(Dialog::Input { input, .. }) = &mut app.dialog else { panic!() };
        *input = crate::text::TextInput::new("2");
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let planners = sent(&effects).iter().filter(|m| matches!(m, ClientMsg::StartAgent { role: tasktrail_proto::AgentRole::Planner, .. })).count();
        assert_eq!(planners, 2, "{effects:?}");
        // With nothing on To do it only says so.
        let (mut app, _) = open_app(&["a"]);
        assert!(app.on_key(ctrl_p).is_empty() && app.dialog.is_none());
    }

    fn planner_info(id: &str, card: &str) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            title: card.into(),
            status: tasktrail_proto::AgentStatus::Starting,
            last_event: None,
            agent_session_id: None,
            provider: None,
            card: Some(card.into()),
            role: Some(tasktrail_proto::AgentRole::Planner),
            project: Some("p".into()),
        }
    }

    fn open_agents_on_start(app: &mut App) {
        let mut cfg = app.config.clone().unwrap_or_default();
        cfg.settings.agents.open_on_start = true;
        app.config = Some(cfg);
    }

    #[test]
    fn a_started_agent_leaves_the_board_in_front_by_default() {
        let (mut app, _) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        app.on_daemon(DaemonMsg::SessionStarted { info: planner_info("s1", &card) });
        assert!(app.attached.is_none() && app.screen == Screen::Board, "the agent's terminal didn't open");
        assert!(app.sessions.iter().any(|s| s.id == "s1"), "but its session is known, for Enter or a");
        open_agents_on_start(&mut app);
        app.on_daemon(DaemonMsg::SessionStarted { info: planner_info("s2", &card) });
        assert!(app.attached.is_some(), "with open_on_start on it opens");
    }

    #[test]
    fn leaving_an_agents_window_goes_back_to_the_board() {
        let ctrl_close = Key { code: KeyCode::Char(']'), mods: crate::keys::Mods { ctrl: true, ..Default::default() } };
        let (mut app, _) = open_app(&["a"]);
        open_agents_on_start(&mut app);
        let card = app.selected_card().unwrap();
        app.on_daemon(DaemonMsg::SessionStarted { info: planner_info("s1", &card) });
        assert!(app.attached.is_some() && app.screen == Screen::Sessions);
        app.on_key(ctrl_close);
        assert!(app.attached.is_none());
        assert_eq!(app.screen, Screen::Board, "back where it was opened from, not the session list");

        // Opened from the session list: it stays there.
        app.on_key(key('a'));
        assert_eq!(app.screen, Screen::Sessions);
        app.on_key(Key::plain(KeyCode::Enter));
        assert!(app.attached.is_some());
        app.on_key(ctrl_close);
        assert_eq!(app.screen, Screen::Sessions);
    }

    #[test]
    fn a_batch_of_planners_leaves_the_board_in_front() {
        let ctrl_p = Key { code: KeyCode::Char('p'), mods: crate::keys::Mods { ctrl: true, ..Default::default() } };
        let (mut app, _) = open_app_with_todo(&["a", "b"]);
        open_agents_on_start(&mut app);
        app.on_key(ctrl_p);
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let cards: Vec<String> = sent(&effects).iter().filter_map(|m| if let ClientMsg::StartAgent { card, .. } = m { Some(card.clone()) } else { None }).collect();
        assert_eq!(cards.len(), 2, "{effects:?}");
        for (i, c) in cards.iter().enumerate() {
            app.on_daemon(DaemonMsg::SessionStarted { info: planner_info(&format!("s{i}"), c) });
        }
        assert!(app.attached.is_none() && app.screen == Screen::Board, "neither window opened");
        // A single `c` afterwards still opens its agent.
        app.on_daemon(DaemonMsg::SessionStarted { info: planner_info("s9", &cards[0]) });
        assert!(app.attached.is_some());
    }

    #[test]
    fn a_finished_merge_clears_its_progress_text() {
        let (mut app, _) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        app.on_daemon(DaemonMsg::WorkProgress { project: "p".into(), card: card.clone(), text: "Merging feature/a…".into() });
        assert_eq!(app.busy_text(&card).as_deref(), Some("Merging feature/a…"));
        app.on_daemon(DaemonMsg::MergeDone { project: "p".into(), card: card.clone() });
        assert_eq!(app.busy_text(&card), None);
    }

    #[test]
    fn keys_wait_while_w_reads_the_branches() {
        let (mut app, _) = open_app(&["a", "b"]);
        let first = app.selected_card().unwrap();
        app.quick_start(first.clone());
        assert!(app.busy_text(&first).is_some());
        // The board does not move under the dialog that is about to open.
        assert!(app.on_key(key('j')).is_empty());
        assert_eq!(app.selected_card().as_deref(), Some(first.as_str()));
        // Esc gives up.
        app.on_key(Key::plain(KeyCode::Esc));
        assert!(app.busy_text(&first).is_none());
        app.on_key(key('j'));
        assert_ne!(app.selected_card().as_deref(), Some(first.as_str()));
    }

    #[test]
    fn the_help_closes_only_on_esc_and_stops_scrolling_at_its_end() {
        let (mut app, _) = open_app(&["a"]);
        app.on_key(key('?'));
        app.help_max.set(30);
        *app.help_groups.borrow_mut() = vec![0, 10, 25];
        for k in ['x', 'z', 'n', 'c'] {
            app.on_key(key(k));
            assert!(matches!(app.dialog, Some(Dialog::Help { .. })), "{k} must not close it");
        }
        for _ in 0..50 {
            app.on_key(Key::plain(KeyCode::Down));
        }
        assert!(matches!(app.dialog, Some(Dialog::Help { scroll: 30 })), "{:?}", app.dialog);
        app.on_key(Key::plain(KeyCode::Up));
        assert!(matches!(app.dialog, Some(Dialog::Help { scroll: 29 })), "no dead presses past the end: {:?}", app.dialog);
        app.on_key(Key::plain(KeyCode::Home));
        app.on_key(Key::plain(KeyCode::Tab));
        app.on_key(Key::plain(KeyCode::Tab));
        assert!(matches!(app.dialog, Some(Dialog::Help { scroll: 25 })), "{:?}", app.dialog);
        app.on_key(Key::plain(KeyCode::BackTab));
        assert!(matches!(app.dialog, Some(Dialog::Help { scroll: 10 })), "{:?}", app.dialog);
        app.on_key(Key::plain(KeyCode::Esc));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn t_sets_the_branch_a_task_is_heading_to() {
        let (mut app, mut p) = open_app_with_todo(&["a"]);
        let card = app.selected_card().unwrap();
        // No branch column yet: it says what to do first.
        app.on_key(key('t'));
        assert!(app.dialog.is_none() && app.message.as_deref().is_some_and(|m| m.contains("branch column")), "{:?}", app.message);
        p.add_destination("develop", tasktrail_core::model::Stage::Dev).unwrap();
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        app.on_key(key('t'));
        assert!(matches!(&app.dialog, Some(Dialog::Input { purpose: InputPurpose::Target(c), .. }) if *c == card), "{:?}", app.dialog);
    }

    #[test]
    fn z_and_b_in_the_task_view_set_its_size_and_buffer() {
        // PLAN-29, 29.8.
        let (mut app, _p) = open_app_with_todo(&["a"]);
        let card = app.selected_card().unwrap();
        // On the board, z still folds the column.
        let fx = app.on_key(key('z'));
        assert!(!sent(&fx).iter().any(|m| matches!(m, ClientMsg::SetCardSize { .. })), "{fx:?}");
        app.on_key(key('z'));
        app.on_key(Key::plain(KeyCode::Enter));
        assert_eq!(app.screen, Screen::Card);
        let fx = app.on_key(key('z'));
        assert!(
            sent(&fx).iter().any(|m| matches!(m, ClientMsg::SetCardSize { card: c, size: Some(tasktrail_proto::TaskSize::L), .. } if *c == card)),
            "M is the default, so z goes to L: {fx:?}"
        );
        app.on_key(key('b'));
        assert!(matches!(&app.dialog, Some(Dialog::Input { purpose: InputPurpose::Buffer(c), .. }) if *c == card), "{:?}", app.dialog);
        app.on_key(key('4'));
        app.on_key(key('5'));
        let fx = app.on_key(Key::plain(KeyCode::Enter));
        assert!(sent(&fx).iter().any(|m| matches!(m, ClientMsg::SetCardBuffer { minutes: Some(45), .. })), "{fx:?}");
        app.on_key(key('b'));
        app.on_key(key('x'));
        let fx = app.on_key(Key::plain(KeyCode::Enter));
        assert!(fx.iter().all(|e| !matches!(e, Effect::Send(ClientMsg::SetCardBuffer { .. }))), "not a number: {fx:?}");
    }

    #[test]
    fn approving_a_plan_starts_the_worker_of_a_card_that_has_its_worktree() {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        with_workspace(&mut app, &mut p, &card);
        // Without a plan waiting, W only says what to do.
        assert!(app.on_key(Key::plain(KeyCode::Char('W'))).is_empty());
        assert!(app.message.as_deref().is_some_and(|m| m.contains("c starts its Worker")));
        // The Planner is done: the card waits as "plan ready", and W approves it.
        p.cards.get_mut(&card).unwrap().waits = Some(format!("{}: W approves it", tasktrail_core::model::PLAN_READY));
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        assert!(app.plan_ready(&card));
        let effects = app.on_key(Key::plain(KeyCode::Char('W')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::StartAgent { role: tasktrail_proto::AgentRole::Worker, .. }]), "{effects:?}");
    }

    #[test]
    fn approving_makes_the_branch_from_the_default_source() {
        let (mut app, _) = open_app(&["a"]);
        if let Some(m) = app.model_mut("p") {
            m.meta.last_prefix = Some("feature".into());
            m.meta.last_source = Some("main".into());
            m.meta.last_env = Some("dev".into());
            m.meta.settings.default_source = Some("develop".into());
        }
        app.on_key(Key::plain(KeyCode::Char('W')));
        let Some(form) = app.quick_form.as_ref() else { panic!("quick start is waiting for the branches") };
        assert_eq!(form.last_source.as_deref(), Some("develop"), "the default source comes before last time's");
    }

    #[test]
    fn selection_follows_a_moved_card() {
        let (mut app, mut p) = open_app(&["a", "b"]);
        app.on_key(Key::plain(KeyCode::Down));
        let b = app.selected_card().unwrap();
        with_workspace(&mut app, &mut p, &b);
        let effects = app.on_key(Key { code: KeyCode::Right, mods: crate::keys::Mods { shift: true, ..Default::default() } });
        let [ClientMsg::MoveCard { card, board, .. }] = sent(&effects)[..] else { panic!() };
        assert_eq!((card, board.as_str()), (&b, "wip"));
        // The daemon confirms; the selection is now on the card in Work in Progress.
        let (meta, _) = p.move_card(&b, "wip", None, 1).unwrap();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: meta });
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        assert_eq!(app.col, 1);
        assert_eq!(app.selected_card(), Some(b));
    }

    #[test]
    fn a_card_with_its_branch_goes_to_review_not_planning() {
        let (mut app, mut p) = open_app(&["a"]);
        let a = app.selected_card().unwrap();
        with_workspace(&mut app, &mut p, &a);
        let (meta, _) = p.move_card(&a, "wip", None, 1).unwrap();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: meta });
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        app.on_key(Key::plain(KeyCode::Right));
        assert_eq!(app.selected_card(), Some(a));
        // Shift+← to Planning: refused, with the reason.
        let left = Key { code: KeyCode::Left, mods: crate::keys::Mods { shift: true, ..Default::default() } };
        assert!(app.on_key(left).is_empty());
        assert!(app.message.as_deref().is_some_and(|m| m.contains("Review")), "{:?}", app.message);
        // Shift+→ to Review: a move.
        let right = Key { code: KeyCode::Right, mods: crate::keys::Mods { shift: true, ..Default::default() } };
        assert!(matches!(sent(&app.on_key(right))[..], [ClientMsg::MoveCard { board, .. }] if board == "review"));
    }

    #[test]
    fn work_tiles_show_the_source_branch() {
        let (mut app, mut p) = open_app(&["a"]);
        let a = app.selected_card().unwrap();
        let ws = tasktrail_proto::Workspace {
            branch: "feature/login".into(),
            worktree: "D:/x".into(),
            origin: tasktrail_proto::WorkspaceOrigin::NewFromSource { source: "financfy-dev".into() },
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
        };
        p.set_workspace(&a, Some(ws), 0).unwrap();
        let (meta, _) = p.move_card(&a, "wip", None, 1).unwrap();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: meta });
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        let row = &app.columns()[1].cards[0];
        assert_eq!((row.branch.as_deref(), row.source.as_deref()), (Some("feature/login"), Some("financfy-dev")));
    }

    #[test]
    fn card_keys_work_on_the_board_as_in_the_card_view() {
        let (mut app, mut p) = open_app(&["a"]);
        let a = app.selected_card().unwrap();
        // No workspace yet: the dev server keys say why, on the board as in the card view.
        assert!(app.on_key(key('r')).is_empty());
        assert!(app.message.as_deref().is_some_and(|m| m.contains("no workspace yet")), "{:?}", app.message);
        with_workspace(&mut app, &mut p, &a);
        assert!(matches!(sent(&app.on_key(key('r')))[..], [ClientMsg::RunDev { card, .. }] if *card == a));
        assert!(matches!(sent(&app.on_key(key('x')))[..], [ClientMsg::StopDev { .. }]));
        // C: an open merge, which it has none of.
        assert!(app.on_key(key('C')).is_empty());
        assert!(app.message.as_deref().is_some_and(|m| m.contains("no open merge")), "{:?}", app.message);
        // Ctrl+R is not r.
        let ctrl_r = Key { code: KeyCode::Char('r'), mods: crate::keys::Mods { ctrl: true, ..Default::default() } };
        assert!(app.on_key(ctrl_r).is_empty());
    }

    #[test]
    fn move_mode_picks_a_board() {
        let (mut app, mut p) = open_app(&["a"]);
        let a = app.selected_card().unwrap();
        with_workspace(&mut app, &mut p, &a);
        app.on_key(key('m'));
        app.on_key(Key::plain(KeyCode::Right));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::MoveCard { board, .. }] if board == "wip"));
        assert!(app.moving.is_none());
    }

    #[test]
    fn review_cards_open_in_the_editor() {
        let (mut app, mut p) = open_app(&["a", "b"]);
        let a = app.selected_card().unwrap();
        // Planning → Review without a workspace asks for the branch first.
        app.on_key(key('m'));
        app.on_key(Key::plain(KeyCode::Right));
        app.on_key(Key::plain(KeyCode::Right));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetBranches { .. }]), "{effects:?}");
        app.dialog = None;

        with_workspace(&mut app, &mut p, &a);
        let (meta, _) = p.move_card(&a, tasktrail_core::model::REVIEW, None, 1).unwrap();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: meta });
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        assert_eq!(app.columns()[2].kind, ColumnKind::Review);
        let opens = |effects: &[Effect]| {
            matches!(sent(effects)[..], [ClientMsg::OpenWorkspace { card, target: tasktrail_proto::OpenTarget::Editor, .. }] if *card == a)
        };
        assert_eq!(app.col, 2, "the selection follows the card");
        assert!(opens(&app.on_key(key('v'))));
        // Clicking the ⎇ line of its tile does the same, from another column.
        app.col = 0;
        let click = crate::mouse::Target::CardKey { col: 2, row: 0, key: key('v') };
        assert!(opens(&app.on_mouse(crate::mouse::Mouse::click(click))));
        assert_eq!(app.col, 2);
    }

    #[test]
    fn editing_waits_for_the_story() {
        let (mut app, p) = open_app(&["a"]);
        let effects = app.on_key(key('e'));
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetCard { .. }]));
        let card = p.cards.values().next().unwrap().clone();
        app.on_daemon(DaemonMsg::CardDetail { project: "p".into(), card, story: "old".into(), plan: None, timeline: vec![], reports: vec![] });
        let Some(Dialog::Task(form)) = &app.dialog else { panic!() };
        assert!(!form.loading);
        assert_eq!(form.story.text(), "old");
    }

    #[test]
    fn adding_a_branch_or_a_regular_column() {
        let (mut app, _) = open_app(&[]);
        let effects = app.on_key(key('b'));
        assert!(matches!(sent(&effects)[..], [ClientMsg::ListBranches { .. }]));
        let entry = |name: &str| tasktrail_proto::BranchEntry { name: name.into(), remote_only: false, worktree: None, in_primary: false, card: None };
        let list = tasktrail_proto::BranchList {
            branches: vec![entry("main"), entry("financfy-dev")],
            environments: vec![],
            sources: vec![],
            primary_branch: None,
            destinations: vec![],
        };
        app.on_daemon(DaemonMsg::RepoBranches { project: "p".into(), list });
        app.on_key(Key::plain(KeyCode::Down));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(
            matches!(sent(&effects)[..], [ClientMsg::AddBoard { branch, stage, .. }] if branch == "financfy-dev" && *stage == tasktrail_proto::Stage::Dev),
            "{effects:?}"
        );

        app.on_key(key('+'));
        app.on_key(Key::plain(KeyCode::Tab));
        app.on_paste("Code review".into());
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::AddColumn { name, .. }] if name == "Code review"), "{effects:?}");
        assert!(app.dialog.is_none());
    }

    #[test]
    fn minimizing_a_column() {
        let (mut app, mut p) = open_app(&["a"]);
        let effects = app.on_key(key('z'));
        assert!(matches!(sent(&effects)[..], [ClientMsg::MinimizeBoard { board, minimized: true, .. }] if board == "planning"), "{effects:?}");
        p.set_minimized("planning", true).unwrap();
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        assert!(app.columns()[0].minimized);
        assert_eq!(app.selected_card(), None, "a minimized column's cards are hidden");
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::MinimizeBoard { minimized: false, .. }]), "Enter opens it again: {effects:?}");
    }

    #[test]
    fn renaming_the_project() {
        let (mut app, p) = open_app(&[]);
        app.on_key(Key::plain(KeyCode::Char('N')));
        for _ in 0.."repo".len() {
            app.on_key(Key::plain(KeyCode::Backspace));
        }
        for c in "Billing".chars() {
            app.on_key(key(c));
        }
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::RenameProject { name, .. }] if name == "Billing"));
        let mut meta = p.meta.clone();
        meta.name = "Billing".into();
        app.on_daemon(DaemonMsg::ProjectChanged { project: meta });
        assert_eq!(app.model().unwrap().meta.name, "Billing");
    }

    #[test]
    fn filter_and_missing_project() {
        let (mut app, _) = open_app(&["Login page", "Report export"]);
        app.on_key(key('/'));
        for c in "report".chars() {
            app.on_key(key(c));
        }
        app.on_key(Key::plain(KeyCode::Enter));
        assert_eq!(app.columns()[0].cards.len(), 1);

        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::NoProject { path: "/r".into(), repo_root: Some("/r".into()), reason: "x".into() });
        let effects = app.on_key(key('i'));
        assert!(matches!(sent(&effects)[..], [ClientMsg::InitProject { .. }]));
    }

    #[test]
    fn sessions_keys_go_to_the_agent_until_ctrl_bracket() {
        let mut app = App::new(None, None);
        app.on_daemon(DaemonMsg::Sessions { list: vec![info("s1")] });
        app.open_session("s1".into());
        let e = app.on_key(key('q'));
        assert_eq!(e, vec![Effect::Send(ClientMsg::TermInput { session: "s1".into(), data: "q".into() })]);
        app.on_key(Key::ctrl(']'));
        assert!(app.attached.is_none());
        assert_eq!(app.screen, Screen::Sessions);
    }

    #[test]
    fn link_opens_after_the_list_arrives() {
        let mut app = App::new(None, parse_link("tasktrail://session/s2"));
        let (effects, _) = app.on_daemon(DaemonMsg::Sessions { list: vec![info("s1"), info("s2")] });
        assert!(effects.contains(&Effect::Send(ClientMsg::Attach { session: "s2".into() })));
        assert_eq!(parse_link("https://x"), None);
    }

    #[test]
    fn a_card_link_opens_the_board_on_that_card() {
        let mut p = ProjectState::new(ProjectMeta { id: "p".into(), name: "repo".into(), repo_path: "/r".into(), origin: None, created_at: 0, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() });
        for c in ["a", "b", "c"] {
            p.create_card(c, 0).unwrap();
        }
        let view = ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: p.cards.values().cloned().collect() };
        let mut app = App::on_card("/r".into(), "TT-2".into());
        assert!(matches!(sent(&app.on_connect())[..], [ClientMsg::ListSessions, ClientMsg::OpenProject { path }] if path == "/r"));
        let (effects, _) = app.on_daemon(DaemonMsg::ProjectOpened { project: view.clone() });
        assert_eq!(app.screen, Screen::Card);
        assert_eq!(app.card.as_ref().map(|c| c.id.as_str()), Some("TT-2"));
        assert_eq!(app.selected_card().as_deref(), Some("TT-2"));
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetCard { card, .. }, ..] if card == "TT-2"));
        let mut gone = App::on_card("/r".into(), "TT-9".into());
        gone.on_daemon(DaemonMsg::ProjectOpened { project: view });
        assert_eq!(gone.screen, Screen::Board);
        assert!(gone.message.as_deref().unwrap_or("").contains("TT-9"));
    }

    #[test]
    fn card_links_read_back() {
        assert_eq!(parse_card_link(&card_link("p1", "TK-0084")), Some(("p1".into(), "TK-0084".into())));
        assert_eq!(parse_card_link("tasktrail://card/p1/TT-3/"), Some(("p1".into(), "TT-3".into())));
        assert_eq!(parse_card_link("tasktrail://card/p1"), None);
        assert_eq!(parse_card_link("tasktrail://card//TT-3"), None);
        assert_eq!(parse_card_link("tasktrail://session/s1"), None);
        assert_eq!(parse_link("tasktrail://card/p1/TT-3"), None);
    }
}

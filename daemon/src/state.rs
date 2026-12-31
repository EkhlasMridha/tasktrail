//! The daemon's event loop. One task owns all state (sessions, clients), so there are no
//! locks: connections, pty threads, timers and notification clicks all send `Event`s here.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use portable_pty::{CommandBuilder, PtySize};
use tasktrail_proto::{
    self as proto, AgentStatus, ClientKind, ClientMsg, Cursor, DaemonMsg, DaemonStatus, Line,
    RowUpdate, SessionId, SessionInfo,
};
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::{grid, hooks, mem, notify, pty, replies};

pub type ClientId = u64;
pub type Outbox = mpsc::Sender<Arc<[u8]>>;

/// Output bursts are merged: at most one screen update per session every few ms. The
/// first output after a quiet moment (a keypress echo) goes out at once.
const FLUSH_DELAY: Duration = Duration::from_millis(8);

pub enum Event {
    Connected { client: ClientId, outbox: Outbox },
    Message { client: ClientId, msg: ClientMsg },
    Disconnected { client: ClientId },
    PtyOutput { session: SessionId, bytes: Vec<u8> },
    PtyExited { session: SessionId, code: u32 },
    /// `turn`: the session's `flush_turn` when it was asked for; an older one is void.
    Flush { session: SessionId, turn: u64 },
    NotificationClicked { session: SessionId },
    IdleCheck { generation: u64 },
    /// The watchdog's tick: stalled agents, missing worktrees.
    Watchdog,
    /// Time to type a waiting text into an agent's session (`pending_input`).
    DeliverInput { session: SessionId },
    /// Time to press Enter after a text typed into an agent's session, or to look whether
    /// it took the text. `typed`: when it was typed.
    PressEnter { session: SessionId, typed: Instant, presses: u32 },
    /// One agent's question to another was answered, or not.
    Answered(Box<crate::ask::Answered>),
    /// The checks after a Worker's turn finished (or ones run by hand).
    Checked(crate::checks::CheckDone),
    /// A project was found (and read from disk) off the event loop.
    ProjectFound { client: ClientId, path: String, found: crate::projects::Found, light: bool },
    /// 2 s after a tool ran before its rule check came: still no check, the agent stops.
    GuardRecheck { session: SessionId },
    /// A worktree was read for the review gate; no facts: git took too long.
    Gate { project: String, card: String, why: crate::gate::GateFor, facts: Option<Box<crate::gate::GateFacts>> },
    /// A Reviewer's next round's facts were read on the git lane.
    ReviewFacts { project: String, card: String, facts: Box<crate::review::ReviewFacts> },
    /// An agent's git facts were read on the git lane: it starts now.
    Prepared { project: String, card: String, role: tasktrail_core::model::AgentRole, prepared: Box<crate::agents::Prepared> },
    /// Workspace and dev server work finished (or moved on) off the event loop.
    Work(crate::work::WorkEvent),
    /// Merge and placement work finished (or moved on) off the event loop.
    Merge(crate::merges::MergeEvent),
    /// VivaOS adapter work finished off the event loop.
    Tracker(crate::tracker::TrackerEvent),
    /// Linked repos and cleanup work finished off the event loop.
    Linked(crate::linked::LinkedEvent),
    /// The agent CLIs were checked (PLAN.md, section 19).
    Providers(Vec<tasktrail_proto::ProviderInfo>),
    /// A card's commits, read off the event loop (PLAN.md, 23.5).
    CardCommits { project: tasktrail_proto::ProjectId, card: tasktrail_proto::CardId, found: Result<Vec<tasktrail_core::model::CommitRecord>, String> },
    /// The tokens a session spent, read from its transcript after it ended (PLAN-30.md, 30.10).
    SessionUsage { project: tasktrail_proto::ProjectId, card: tasktrail_proto::CardId, run: crate::history::RunRef, usage: tasktrail_core::transcript::RunUsage, ended: bool },
    /// A Commit & log run finished its turn: whether its worktree has nothing left to commit.
    CommitTurnDone { session: SessionId, clean: bool },
    /// A project's git refs changed on disk (not yet settled).
    GitRefs { project: tasktrail_proto::ProjectId },
    /// The rest of a batch of cards moved together (PLAN-37 37.2), a slice per event.
    MoveMore(Box<crate::projects::MoveBatch>),
    /// A usage limit's reset time came (PLAN-30.md, 30.17b).
    LimitReset { provider: tasktrail_core::model::Provider, at: u64 },
    /// Some time after a reset: an agent that waited, if it hasn't carried on by itself.
    LimitNudge { session: SessionId },
    /// The refs have been quiet for a moment: check the cards' branches.
    GitSettled { project: tasktrail_proto::ProjectId },
    /// Once a minute: is a project due for its background fetch?
    GitTick,
    /// An answer made off the event loop, for one window.
    Send { client: ClientId, msg: Box<DaemonMsg> },
    /// What git says as an agent's turn begins or ends (after_turn.rs).
    TurnSeen { session: SessionId, turn: u64, ended: bool, seen: Box<crate::after_turn::Seen> },
    /// A background job's step moved on (PLAN-32 32.3.8).
    Job(crate::jobs::JobEvent),
    /// The rest of a long archive request (PLAN-39).
    ArchiveMore(Box<crate::archive::ArchiveBatch>),
    /// A failed job's notification was clicked: show the Background jobs screen.
    OpenJobs,
    /// Once a second while the load test's timing lines are on (PLAN-33, 33.3.3).
    MetricsTick,
}

impl Event {
    /// Its name, for the load test's timing lines.
    fn kind(&self) -> &'static str {
        match self {
            Event::Connected { .. } => "Connected",
            Event::Message { .. } => "Message",
            Event::Disconnected { .. } => "Disconnected",
            Event::PtyOutput { .. } => "PtyOutput",
            Event::PtyExited { .. } => "PtyExited",
            Event::Flush { .. } => "Flush",
            Event::NotificationClicked { .. } => "NotificationClicked",
            Event::IdleCheck { .. } => "IdleCheck",
            Event::Watchdog => "Watchdog",
            Event::DeliverInput { .. } => "DeliverInput",
            Event::PressEnter { .. } => "PressEnter",
            Event::Answered(_) => "Answered",
            Event::Checked(_) => "Checked",
            Event::ProjectFound { .. } => "ProjectFound",
            Event::Prepared { .. } => "Prepared",
            Event::ReviewFacts { .. } => "ReviewFacts",
            Event::Gate { .. } => "Gate",
            Event::TurnSeen { .. } => "TurnSeen",
            Event::GuardRecheck { .. } => "GuardRecheck",
            Event::Work(_) => "Work",
            Event::Merge(_) => "Merge",
            Event::Tracker(_) => "Tracker",
            Event::Linked(_) => "Linked",
            Event::Providers(_) => "Providers",
            Event::CardCommits { .. } => "CardCommits",
            Event::SessionUsage { .. } => "SessionUsage",
            Event::CommitTurnDone { .. } => "CommitTurnDone",
            Event::GitRefs { .. } => "GitRefs",
            Event::MoveMore(_) => "MoveMore",
            Event::ArchiveMore(_) => "ArchiveMore",
            Event::LimitReset { .. } => "LimitReset",
            Event::LimitNudge { .. } => "LimitNudge",
            Event::GitSettled { .. } => "GitSettled",
            Event::GitTick => "GitTick",
            Event::Send { .. } => "Send",
            Event::Job(_) => "Job",
            Event::OpenJobs => "OpenJobs",
            Event::MetricsTick => "MetricsTick",
        }
    }
}

/// A client message's name (`OpenProject`), for the timing lines.
fn msg_kind(msg: &ClientMsg) -> String {
    let d = format!("{msg:?}");
    d.split(|c: char| !c.is_alphanumeric()).next().unwrap_or_default().to_string()
}

pub struct Config {
    /// Seconds to wait with nothing running before exiting (PLAN.md, Step 5).
    pub idle_exit: Duration,
    /// Screen rows kept in memory per session, beyond the visible screen.
    pub scrollback: usize,
}

pub(crate) struct Client {
    outbox: Outbox,
    kind: ClientKind,
    name: String,
    /// The session its program runs in.
    session: Option<SessionId>,
    /// That session is an agent's, as the program says.
    agent: bool,
    focus: Option<SessionId>,
    attached: HashSet<SessionId>,
    last_active: Instant,
}

/// What a card's dev server or agent session adds to a plain one.
#[derive(Default)]
pub(crate) struct SessionExtra {
    pub env: Vec<(String, String)>,
    /// The project it belongs to.
    pub project: Option<tasktrail_proto::ProjectId>,
    /// The card whose dev server or agent it is.
    pub card: Option<tasktrail_proto::CardId>,
    pub role: Option<tasktrail_proto::AgentRole>,
    /// How to start the agent CLI, for an agent session.
    pub agent: Option<crate::providers::AgentLaunch>,
}

pub(crate) struct Session {
    pub(crate) info: SessionInfo,
    pub(crate) pty: Option<pty::Pty>,
    parser: vt100::Parser,
    /// What subscribers have been sent, to send only changed rows next time.
    sent: Vec<Line>,
    sent_cursor: Cursor,
    /// The last hook event (or the start): how long an agent has shown no sign of work.
    pub(crate) last_sign: Instant,
    /// Since when it works, to add the time to its card.
    pub(crate) working_since: Option<Instant>,
    /// When the update on its way goes out, and which one it is: an earlier one voids it.
    flush_at: Option<Instant>,
    flush_turn: u64,
    /// That update already waited for the rest of a half-painted frame.
    frame_waited: bool,
    last_flush: Instant,
    subscribers: HashSet<ClientId>,
    /// For an agent under the user's rules: whether the rule check is running.
    pub(crate) guard: crate::guard::GuardWatch,
    /// For a card agent: its output, kept on the card (PLAN.md, 23.5).
    pub(crate) raw: Option<crate::history::RawLog>,
    /// An ended dev server's output (`grid::history`), kept when its terminal went: why it
    /// stopped is read there.
    log: Option<(Vec<Line>, Vec<u32>)>,
}

impl Session {
    /// The terminal's width.
    pub(crate) fn cols(&self) -> u16 {
        self.parser.screen().size().1
    }

    /// What the terminal shows now, as text.
    pub(crate) fn screen_text(&self) -> String {
        self.parser.screen().contents()
    }

    /// The terminal's height.
    pub(crate) fn rows(&self) -> u16 {
        self.parser.screen().size().0
    }

    /// An ended session nobody watches lets go of its terminal (PLAN-34 34.3.8, pick 3):
    /// its 500 rows of scrollback and the copy of what was sent go, and its last screen is
    /// kept, drawn again in a terminal with no scrollback, for anyone who opens it later.
    /// An agent's full output is in the card's session log already; a dev server has none, so
    /// its rows are kept as text, which is far smaller than the terminal's cells.
    pub(crate) fn let_go(&mut self) {
        if self.pty.is_some() || !self.subscribers.is_empty() {
            return;
        }
        if self.log.is_none() && proto::is_dev_session(&self.info) {
            self.log = Some(grid::history(&mut self.parser));
        }
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let last = screen.contents_formatted();
        let mut small = vt100::Parser::new(rows, cols, 0);
        small.process(&last);
        self.parser = small;
        self.sent = Vec::new();
    }
}

/// Ended sessions per project in the list sent to windows.
const ENDED_SESSIONS_LISTED: usize = 20;

pub struct Daemon {
    config: Config,
    pub(crate) events: mpsc::Sender<Event>,
    pub(crate) clients: HashMap<ClientId, Client>,
    pub(crate) projects: HashMap<tasktrail_proto::ProjectId, crate::projects::Loaded>,
    pub(crate) store: tasktrail_core::store::Store,
    /// Cards whose workspace is being made (`project/card`).
    pub(crate) busy: HashSet<String>,
    /// Of those, the worktrees being made, and how far each is (`DaemonMsg::Making`).
    pub(crate) making: HashMap<String, String>,
    /// Sessions that are card agents.
    pub(crate) agent_links: HashMap<SessionId, crate::agents::AgentLink>,
    /// Cards on their way past the review gate (`project`, `card`).
    pub(crate) passing: HashMap<(String, String), crate::gate::Passing>,
    /// The Reviewers whose turn in the browser it is, those whose guard says it isn't, and
    /// those that wanted it meanwhile, with whether they were told since (browser.rs).
    pub(crate) browser: Vec<SessionId>,
    pub(crate) browser_busy: HashSet<SessionId>,
    pub(crate) browser_asked: HashMap<SessionId, bool>,
    /// The rules files as the windows were last shown them, by path.
    pub(crate) rules_shown: HashMap<std::path::PathBuf, String>,
    /// Each agent's turns, and the ones git is being read for (after_turn.rs).
    pub(crate) turn_numbers: HashMap<SessionId, u64>,
    pub(crate) turns: HashMap<(SessionId, u64), crate::after_turn::Turn>,
    /// The daemon's own progress note per agent session (PLAN-30, 30.2).
    pub(crate) auto_notes: HashMap<SessionId, crate::restart::AutoNote>,
    /// Cards whose Planner is about to start as a re-plan (`project`, `card`): it may run
    /// past Planning, once.
    pub(crate) replans: HashSet<(String, String)>,
    /// Resumed agents whose instructions changed, until TaskTrail's next message to them.
    pub(crate) new_instructions: HashMap<SessionId, crate::review::NewInstructions>,
    /// Agent sessions TaskTrail stopped itself (their exit is not a failure).
    pub(crate) stopped_agents: HashSet<SessionId>,
    /// The card whose agent started last in each shared worktree (`project/worktree`),
    /// exact where the agents' start times (whole seconds) can tie.
    pub(crate) worktree_last: HashMap<String, String>,
    /// Watchers on each loaded project's `.git` refs (dropped with the project).
    pub(crate) git_watchers: HashMap<String, Vec<::notify::RecommendedWatcher>>,
    /// Projects whose refs changed and wait for things to settle.
    pub(crate) git_pending: HashSet<String>,
    /// When each project was last fetched in the background.
    pub(crate) git_fetched: HashMap<String, std::time::Instant>,
    /// Each project's branch check while it runs, and the one asked for meanwhile: one runs
    /// and one waits per project, whatever the number of triggers (PLAN-34 34.3.2 item 4).
    pub(crate) branch_checks: HashMap<String, crate::merges::CheckFlight>,
    /// Background git work runs here, on a few threads (PLAN-34 34.3.2 item 6).
    pub(crate) git_lane: crate::lane::GitLane,
    /// Each repo's last branch snapshot, and answers that never change (34.3.2).
    pub(crate) git_facts: crate::merges::GitFacts,
    /// Agents whose prompt's git facts are being read, their slots held (PLAN-34 34.3.3).
    pub(crate) preparing: HashMap<(String, String, tasktrail_core::model::AgentRole), crate::agents::Preparing>,
    /// Each agent's last `Stop` hook stamp, and its turns that ended with no verdict
    /// (PLAN-34 34.3.5).
    pub(crate) stop_stamps: HashMap<SessionId, u64>,
    pub(crate) no_verdict: HashMap<SessionId, crate::agents::NoVerdict>,
    /// Facts read for an agent, taken by its start.
    pub(crate) prepared: HashMap<(String, String, tasktrail_core::model::AgentRole), crate::agents::Prepared>,
    /// When each project's shared dependencies were last cleaned (PLAN-31).
    pub(crate) deps_gc_at: HashMap<String, std::time::Instant>,
    /// When every project's were (daily).
    pub(crate) deps_gc_all_at: Option<std::time::Instant>,
    /// Editor windows on a card's worktree, by their `editor attach` connection (29.7 C).
    pub(crate) editors: HashMap<ClientId, crate::editor::EditorLink>,
    /// When `v` opened a card in the editor (`project/card`), so the window's own entry
    /// isn't written twice.
    pub(crate) editor_launched: HashMap<String, u64>,
    /// "Resolve with Claude" runs, by project/card/branch.
    pub(crate) resolve_runs: HashMap<String, std::sync::Arc<tasktrail_resolver::claude::Control>>,
    /// The agent CLIs found, once checked.
    pub(crate) providers: Option<Vec<tasktrail_proto::ProviderInfo>>,
    /// Windows waiting for the check in progress (`Some` while it runs).
    pub(crate) providers_waiting: Option<Vec<ClientId>>,
    pub(crate) sessions: HashMap<SessionId, Session>,
    /// Session ids in start order, for stable lists.
    order: Vec<SessionId>,
    next_session: u64,
    idle_generation: u64,
    fine_timer: tasktrail_core::timer::FineTimer,
    started: Instant,
    pub(crate) watch_ticks: u64,
    /// The Commit & log session per `project/card`, so one runs at a time.
    pub(crate) commit_runs: HashMap<String, SessionId>,
    /// What to tell an agent when it next starts: the Reviewer's findings for the Worker,
    /// a new round for the Reviewer (PLAN.md, 23.1). Per card and role.
    pub(crate) followups: HashMap<(tasktrail_proto::CardId, tasktrail_core::model::AgentRole), String>,
    /// Each running agent's context file, as it is read on (PLAN-30.md, 30.15a).
    pub(crate) contexts: HashMap<SessionId, std::sync::Arc<std::sync::Mutex<crate::context::RunContext>>>,
    /// Agents the user starts on a finished card, until they start (PLAN-30.md, 30.15b).
    pub(crate) finished_starts: HashSet<(tasktrail_proto::ProjectId, tasktrail_proto::CardId, tasktrail_core::model::AgentRole)>,
    /// What happens now is an agent's doing: no board's agent starts from it (PLAN.md, 45).
    pub(crate) agent_acts: bool,
    /// Why the change being applied didn't go through.
    pub(crate) apply_problem: Option<String>,
    /// One is being applied right now.
    pub(crate) applying: bool,
    /// Switches that wait for the agent's turn to end (PLAN-30.md, 30.17a).
    pub(crate) pending_switches: HashMap<SessionId, crate::switch::PendingSwitch>,
    /// Agents stopped for a switch: they start again on the new CLI once they have ended.
    pub(crate) switch_restarts: HashMap<SessionId, (u16, u16)>,
    /// The CLIs at their usage limit (PLAN-30.md, 30.17b).
    pub(crate) limits: HashMap<tasktrail_core::model::Provider, crate::limit::Limit>,
    /// Commit & log runs waiting for Claude's limit to reset (decision 21).
    pub(crate) waiting_commits: Vec<crate::limit::WaitingCommit>,
    /// Worklogs on their way to VivaOS, or to be tried again, by `project/card`.
    pub(crate) worklog_tries: HashMap<String, crate::worklog::Try>,
    /// The limit message on each agent's screen when the limit was over, so it isn't taken
    /// for a new one.
    pub(crate) limit_screens: HashMap<SessionId, u64>,
    /// Text to type into a session once it is idle (a resumed agent takes no prompt).
    pub(crate) pending_input: HashMap<SessionId, crate::review::PendingInput>,
    /// Cards (`project/card`) whose Reviewer starts when their Commit & log run ends, with
    /// when it began waiting: it never waits longer than `review::commit_wait()`.
    pub(crate) review_after_commit: HashMap<String, std::time::Instant>,
    /// Agents (per `project/card`) that start once the card's missing worktree folder is
    /// made again from its branch.
    pub(crate) after_remake: HashMap<String, crate::agents::AfterRemake>,
    /// Workers waiting for a free slot (PLAN.md, section 22), and the last join number.
    pub(crate) queue: Vec<crate::queue::Waiting>,
    pub(crate) queue_seq: u64,
    /// Background jobs (PLAN-32 32.3.8).
    pub(crate) jobs: crate::jobs::Jobs,
}

impl Daemon {
    pub fn new(config: Config, events: mpsc::Sender<Event>) -> Self {
        Daemon {
            config,
            events,
            clients: HashMap::new(),
            projects: HashMap::new(),
            store: {
                // Cards and boards are written behind the loop (PLAN-34 34.3.3 item 3, pick 2).
                let mut store = tasktrail_core::store::Store::open_default();
                store.write_behind();
                store
            },
            busy: HashSet::new(),
            making: HashMap::new(),
            agent_links: HashMap::new(),
            passing: HashMap::new(),
            browser: Vec::new(),
            browser_busy: HashSet::new(),
            browser_asked: HashMap::new(),
            rules_shown: HashMap::new(),
            turn_numbers: HashMap::new(),
            turns: HashMap::new(),
            auto_notes: HashMap::new(),
            replans: HashSet::new(),
            new_instructions: HashMap::new(),
            stopped_agents: HashSet::new(),
            worktree_last: HashMap::new(),
            git_watchers: HashMap::new(),
            git_pending: HashSet::new(),
            git_fetched: HashMap::new(),
            branch_checks: HashMap::new(),
            git_lane: crate::lane::GitLane::new(),
            git_facts: Default::default(),
            preparing: HashMap::new(),
            stop_stamps: HashMap::new(),
            no_verdict: HashMap::new(),
            prepared: HashMap::new(),
            deps_gc_at: HashMap::new(),
            deps_gc_all_at: None,
            editors: HashMap::new(),
            editor_launched: HashMap::new(),
            resolve_runs: HashMap::new(),
            providers: None,
            providers_waiting: None,
            sessions: HashMap::new(),
            order: Vec::new(),
            next_session: 1,
            idle_generation: 0,
            fine_timer: Default::default(),
            started: Instant::now(),
            watch_ticks: 0,
            commit_runs: HashMap::new(),
            followups: HashMap::new(),
            contexts: HashMap::new(),
            finished_starts: Default::default(),
            agent_acts: false,
            apply_problem: None,
            applying: false,
            pending_switches: HashMap::new(),
            switch_restarts: HashMap::new(),
            limits: HashMap::new(),
            waiting_commits: Vec::new(),
            worklog_tries: HashMap::new(),
            limit_screens: HashMap::new(),
            pending_input: HashMap::new(),
            review_after_commit: HashMap::new(),
            after_remake: HashMap::new(),
            queue: Vec::new(),
            queue_seq: 0,
            jobs: Default::default(),
        }
    }

    /// Runs until the daemon should exit.
    pub async fn run(mut self, mut rx: mpsc::Receiver<Event>, mut control: mpsc::Receiver<Event>) {
        self.schedule_idle_check();
        // The switch for the user's own agents from before links (PLAN.md, 41.1).
        if self.store.global_settings().ask.own_agents {
            self.settle_links();
        }
        // VivaOS calls go to the vivaos bridge directly when they can (PLAN-30.md, 30.1b).
        tasktrail_vivaos::mcp::set_finder(crate::slim::vivaos_entry);
        tasktrail_vivaos::mcp::set_enabled(self.store.global_settings().integrations.vivaos_bridge);
        self.start_watchdog();
        self.start_git_timer();
        // Unused shared dependency copies go when the daemon starts, then daily (PLAN-31).
        self.deps_gc_all_at = Some(std::time::Instant::now());
        self.deps_gc_all();
        // Background jobs carry on where they were (PLAN-32 32.3.8); deleted cards' folders
        // the last run left in the trash go, except those of jobs still to finish (32.3.5).
        let open = self.load_jobs();
        let store = self.store.clone();
        crate::capabilities::sweep();
        tokio::task::spawn_blocking(move || crate::trash::sweep(&store, &open));
        // The agents' instruction files have their folder (and its README).
        if let Err(e) = tasktrail_core::agent_files::ensure(self.store.data_dir()) {
            warn!("the agents folder wasn't made: {e:#}");
        }
        // The agents that were running when it last stopped carry on.
        self.resume_after_restart();
        if tasktrail_core::metrics::on() {
            let events = self.events.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(1));
                loop {
                    tick.tick().await;
                    if events.send(Event::MetricsTick).await.is_err() {
                        break;
                    }
                }
            });
        }
        loop {
            // The control lane first: hooks and agents' commands never wait behind output.
            let event = tokio::select! {
                biased;
                Some(e) = control.recv() => e,
                e = rx.recv() => match e {
                    Some(e) => e,
                    None => break,
                },
            };
            // The load test's timing lines (PLAN-33): how long each event held the loop,
            // and how many waited behind it.
            let timed = tasktrail_core::metrics::start().map(|t| {
                let what = match &event {
                    Event::Message { msg, .. } => msg_kind(msg),
                    e => e.kind().to_string(),
                };
                (t, what)
            });
            // Git started while the loop handles an event holds every window, agent and hook:
            // debug builds say where (PLAN-34 34.3.3 item 5).
            tasktrail_core::metrics::mark_loop(true);
            let flow = self.handle(event);
            tasktrail_core::metrics::mark_loop(false);
            if let Some((t, what)) = timed {
                tasktrail_core::metrics::took("event", t, format_args!("kind={what} waiting={} control={}", rx.len(), control.len()));
            }
            if flow.is_break() {
                break;
            }
        }
        tasktrail_core::metrics::flush();
        self.kill_all();
        // A clean stop leaves every card and board on disk.
        self.store.flush();
    }

    fn handle(&mut self, event: Event) -> std::ops::ControlFlow<()> {
        use std::ops::ControlFlow::*;
        match event {
            Event::Connected { client, outbox } => {
                self.clients.insert(
                    client,
                    Client {
                        outbox,
                        kind: ClientKind::Tool,
                        name: String::new(),
                        session: None,
                        agent: false,
                        focus: None,
                        attached: HashSet::new(),
                        last_active: Instant::now(),
                    },
                );
            }
            Event::Message { client, msg } => {
                if let Some(c) = self.clients.get_mut(&client) {
                    c.last_active = Instant::now();
                }
                return self.on_message(client, msg);
            }
            Event::Disconnected { client } => self.drop_client(client),
            Event::PtyOutput { session, bytes } => {
                if let Some(s) = self.sessions.get_mut(&session) {
                    if let Some(raw) = &mut s.raw {
                        raw.write(&bytes);
                    }
                    process_output(s, &bytes);
                    // With nobody watching there is nothing to send: attaching sends it all.
                    if !s.subscribers.is_empty() {
                        // Quiet before: right after the output already queued, with no
                        // timer. A burst: merged into one update a little later.
                        let wait = FLUSH_DELAY.saturating_sub(s.last_flush.elapsed());
                        self.flush_in(&session, wait);
                    }
                }
            }
            Event::Flush { session, turn } => self.flush_due(&session, turn),
            Event::PtyExited { session, code } => {
                self.flush(&session);
                if let Some(s) = self.sessions.get_mut(&session) {
                    info!(session, code, "session exited");
                    // Dropping the pty closes ConPTY, which ends the reader thread.
                    s.pty = None;
                    let old = std::mem::replace(&mut s.info.status, AgentStatus::Exited { code });
                    let info = s.info.clone();
                    self.agent_time(&session, &old);
                    self.broadcast_ui(&DaemonMsg::SessionChanged { info });
                    self.on_agent_status(&session);
                    self.end_run(&session);
                    crate::capabilities::session_ended(&session);
                    self.browser_ended(&session);
                    self.end_commit_run(&session);
                    self.refresh_commits_of(&session);
                    self.commit_run_ended(&session);
                    // Stopped for a switch: it starts again on its new CLI (PLAN-30.md, 30.17a).
                    self.after_switch_exit(&session);
                    if code != 0 && self.agent_links.contains_key(&session) && !self.stopped_agents.contains(&session) {
                        self.toast(crate::watch::Toast::Problem, &session, &format!("The agent stopped with an error (exit code {code})"));
                    }
                    if code == 0 && !self.stopped_agents.contains(&session) {
                        self.on_worker_turn(&session, crate::agents::Turn::Finished);
                    }
                }
                // Ended with nobody watching: its terminal goes (34.3.8).
                if let Some(s) = self.sessions.get_mut(&session) {
                    s.let_go();
                }
                // A Worker slot may have come free.
                self.pump_queue();
                self.schedule_idle_check();
            }
            Event::NotificationClicked { session } => self.open_session_somewhere(session),
            Event::ProjectFound { client, path, found, light } => self.on_project_found(client, path, found, light),
            Event::Prepared { project, card, role, prepared } => self.on_prepared(project, card, role, *prepared),
            Event::Gate { project, card, why, facts } => self.on_gate(&project, &card, why, facts.map(|f| *f)),
            Event::ReviewFacts { project, card, facts } => self.on_review_facts(&project, &card, *facts),
            Event::TurnSeen { session, turn, ended, seen } => self.on_turn_seen(&session, turn, ended, *seen),
            Event::GuardRecheck { session } => {
                let unchecked = self.sessions.get(&session).is_some_and(|s| s.pty.is_some() && s.guard.on && !s.guard.checked && s.guard.unchecked_since.is_some());
                if unchecked {
                    self.stop_unchecked(&session, crate::guard::UNCHECKED);
                }
            }
            Event::Work(event) => {
                self.on_work_event(event);
                self.schedule_idle_check();
            }
            Event::Merge(event) => {
                self.on_merge_event(event);
                self.schedule_idle_check();
            }
            Event::Tracker(event) => self.on_tracker_event(event),
            Event::Linked(event) => self.on_linked_event(event),
            Event::Providers(list) => self.on_providers(list),
            Event::CardCommits { project, card, found } => self.on_card_commits(project, card, found),
            Event::SessionUsage { project, card, run, usage, ended } => self.on_session_usage(&project, &card, run, usage, ended),
            Event::CommitTurnDone { session, clean } => self.on_commit_turn_done(&session, clean),
            Event::Send { client, msg } => self.send(client, &msg),
            Event::Job(event) => self.on_job_event(event),
            Event::OpenJobs => self.open_jobs_somewhere(),
            Event::MetricsTick => self.metrics_tick(),
            Event::Watchdog => self.on_watchdog(),
            Event::GitRefs { project } => self.on_git_refs(project),
            Event::MoveMore(batch) => self.move_batch(*batch),
            Event::ArchiveMore(batch) => self.archive_batch(*batch),
            Event::GitSettled { project } => self.on_git_settled(&project),
            Event::GitTick => self.on_git_tick(),
            Event::Checked(done) => self.on_checked(done),
            Event::Answered(done) => self.on_answered(*done),
            Event::DeliverInput { session } => self.deliver_input(&session),
            Event::PressEnter { session, typed, presses } => self.press_enter(&session, typed, presses),
            Event::LimitReset { provider, at } => self.on_limit_timer(provider, at),
            Event::LimitNudge { session } => self.on_limit_nudge(&session),
            Event::IdleCheck { generation } => {
                if generation == self.idle_generation && self.is_idle() {
                    info!("nothing running, exiting");
                    return Break(());
                }
            }
        }
        Continue(())
    }

    pub(crate) fn client_is_agent(&self, client: ClientId) -> bool {
        self.clients.get(&client).is_some_and(|c| c.agent)
    }

    pub(crate) fn client_session(&self, client: ClientId) -> Option<SessionId> {
        self.clients.get(&client)?.session.clone()
    }

    pub(crate) fn on_message(&mut self, client: ClientId, msg: ClientMsg) -> std::ops::ControlFlow<()> {
        // An agent's own commands do what its rules let it (PLAN.md, 45.5).
        let Some(msg) = self.agent_may(client, msg) else { return std::ops::ControlFlow::Continue(()) };
        let flow = self.dispatch(client, msg);
        if client != crate::changes::APPLYING {
            self.agent_acts = false;
        }
        flow
    }

    fn dispatch(&mut self, client: ClientId, msg: ClientMsg) -> std::ops::ControlFlow<()> {
        use std::ops::ControlFlow::*;
        match msg {
            ClientMsg::Hello { kind, name, version, session, agent } => {
                if let Some(c) = self.clients.get_mut(&client) {
                    c.kind = kind;
                    c.name = name;
                    c.session = session;
                    c.agent = agent;
                }
                if version != proto::PROTOCOL_VERSION {
                    self.send(client, &DaemonMsg::Error {
                        message: format!(
                            "protocol {version} not supported (daemon speaks {}); restart the daemon",
                            proto::PROTOCOL_VERSION
                        ),
                    });
                }
                self.send(client, &DaemonMsg::Welcome {
                    pid: std::process::id(),
                    version: proto::PROTOCOL_VERSION,
                });
                if kind == ClientKind::Ui {
                    // A front end is open: cancel a pending idle exit.
                    self.idle_generation += 1;
                    // Its Background jobs screen and status bar (PLAN-32 32.3.9).
                    let jobs = self.job_views();
                    self.send(client, &DaemonMsg::Jobs { jobs });
                    // The CLIs at their usage limit, for its banner (PLAN-30.md, 30.17b).
                    if !self.limits.is_empty() {
                        let list = self.limits_list();
                        self.send(client, &DaemonMsg::Limits { list });
                    }
                }
            }
            ClientMsg::ListSessions => {
                let list = self.session_list();
                self.send(client, &DaemonMsg::Sessions { list });
            }
            ClientMsg::StartSession { cmd, cwd, title, cols, rows, project } => {
                match self.start_session(cmd, cwd, title, cols, rows, SessionExtra { project, ..Default::default() }) {
                    Ok(id) => {
                        // The asking front end opens it; the others just list it.
                        let info = self.sessions[&id].info.clone();
                        self.send(client, &DaemonMsg::SessionStarted { info: info.clone() });
                        let others: Vec<ClientId> = self
                            .clients
                            .iter()
                            .filter(|(id, c)| **id != client && c.kind == ClientKind::Ui)
                            .map(|(id, _)| *id)
                            .collect();
                        self.send_to(&others, &DaemonMsg::SessionChanged { info });
                    }
                    Err(e) => self.send(client, &DaemonMsg::Error { message: format!("{e:#}") }),
                }
            }
            ClientMsg::Attach { session } => self.attach(client, &session),
            ClientMsg::Detach { session } => {
                if let Some(s) = self.sessions.get_mut(&session) {
                    s.subscribers.remove(&client);
                    s.let_go();
                }
                if let Some(c) = self.clients.get_mut(&client) {
                    c.attached.remove(&session);
                }
                self.fit_timer();
            }
            ClientMsg::GetTermHistory { session } => {
                // The screen it is matched with first, so both are of the same moment.
                self.flush(&session);
                if let Some(s) = self.sessions.get_mut(&session) {
                    let (lines, soft) = s.log.clone().unwrap_or_else(|| grid::history(&mut s.parser));
                    self.send(client, &DaemonMsg::TermHistory { session, lines, soft });
                }
            }
            ClientMsg::TermInput { session, data } => {
                if let Some(pty) = self.sessions.get(&session).and_then(|s| s.pty.as_ref()) {
                    let _ = pty.input.send(data.into_bytes());
                }
            }
            ClientMsg::TermResize { session, cols, rows } => self.resize(&session, cols, rows),
            ClientMsg::KillSession { session } => {
                if let Some(pty) = self.sessions.get_mut(&session).and_then(|s| s.pty.as_mut()) {
                    pty.stop();
                }
            }
            ClientMsg::Focus { session } => {
                if let Some(c) = self.clients.get_mut(&client) {
                    c.focus = session;
                }
                // An idle Worker nobody looks at any more may make room for a waiting one.
                self.pump_queue();
            }
            ClientMsg::HookEvent { session, event, payload } => {
                self.on_hook(&session, &event, &payload)
            }
            ClientMsg::AgentEvent { session, action, stamp } => self.on_agent_event(client, &session, action, stamp),
            ClientMsg::Ping { id } => self.send(client, &DaemonMsg::Pong { id }),
            ClientMsg::Status => {
                let status = self.status();
                self.send(client, &DaemonMsg::Status(status));
            }
            ClientMsg::Shutdown => {
                info!("shutdown requested");
                return Break(());
            }
            msg => self.on_project_message(client, msg),
        }
        Continue(())
    }

    // --- sessions -------------------------------------------------------------------

    pub(crate) fn start_session(
        &mut self,
        cmd: Option<Vec<String>>,
        cwd: Option<String>,
        title: String,
        cols: u16,
        rows: u16,
        extra: SessionExtra,
    ) -> Result<SessionId> {
        let SessionExtra { env, project, card, role, agent } = extra;
        let id = format!("s{}", self.next_session);
        self.next_session += 1;
        let (rows, cols) = (rows.max(2), cols.max(10));

        let mut agent_session_id = None;
        let mut provider = None;
        let guarded = agent.as_ref().is_some_and(|a| a.guard.is_some());
        // A card agent given a prompt is "starting" until its first hook event; resumed
        // without one, it waits for the user. Plain sessions show as working.
        let status = match &agent {
            Some(launch) if launch.prompt.is_some() && (!launch.resume || launch.prompt_on_resume) => AgentStatus::Starting,
            Some(_) => AgentStatus::Idle,
            None => AgentStatus::Working,
        };
        let mut builder = match (cmd, agent) {
            (_, Some(launch)) => {
                let b = crate::providers::command(&launch, &id)?;
                agent_session_id = Some(launch.session_id.clone()).filter(|s| !s.is_empty());
                provider = Some(launch.provider);
                b
            }
            (Some(argv), None) if !argv.is_empty() => {
                let mut b = CommandBuilder::new(&argv[0]);
                b.args(&argv[1..]);
                b
            }
            _ => {
                // Claude with TaskTrail's hooks, and a session id we choose so the
                // session can always be resumed (PLAN.md, 6.1 #6).
                let launch = crate::providers::AgentLaunch {
                    provider: tasktrail_proto::Provider::Claude,
                    session_id: crate::providers::new_session_id(tasktrail_proto::Provider::Claude),
                    resume: false,
                    model: None,
                    add_dir: None,
                    prompt: None,
                    prompt_on_resume: false,
                    capabilities: Default::default(),
                    sandbox: false,
                    guard: None,
                    workdir: None,
                };
                let b = crate::providers::command(&launch, &id)?;
                agent_session_id = Some(launch.session_id);
                provider = Some(launch.provider);
                b
            }
        };
        if let Some(dir) = cwd {
            builder.cwd(dir);
        }
        builder.env("TASKTRAIL_SESSION", &id);
        builder.env("TASKTRAIL_PIPE", tasktrail_core::paths::pipe_name());
        builder.env("TERM", "xterm-256color");
        builder.env("COLORTERM", "truecolor");
        for (k, v) in &env {
            builder.env(k, v);
        }

        let pty = pty::spawn(builder, rows, cols, id.clone(), self.events.clone())
            .with_context(|| format!("starting session {id}"))?;
        info!(session = id, pid = ?pty.pid, "session started");

        let parser = vt100::Parser::new(rows, cols, self.config.scrollback);
        self.sessions.insert(
            id.clone(),
            Session {
                info: SessionInfo {
                    id: id.clone(),
                    title,
                    status,
                    last_event: None,
                    agent_session_id,
                    provider,
                    card,
                    role,
                    project,
                },
                pty: Some(pty),
                parser,
                sent: Vec::new(),
                sent_cursor: Cursor::default(),
                last_sign: Instant::now(),
                working_since: None,
                flush_at: None,
                flush_turn: 0,
                frame_waited: false,
                last_flush: Instant::now() - FLUSH_DELAY,
                subscribers: HashSet::new(),
                guard: crate::guard::GuardWatch::new(guarded),
                raw: None,
                log: None,
            },
        );
        self.order.push(id.clone());
        self.idle_generation += 1;
        Ok(id)
    }

    fn attach(&mut self, client: ClientId, session: &SessionId) {
        // Bring the others up to date first: the full screen below resets what
        // "already sent" means.
        self.flush(session);
        let Some(s) = self.sessions.get_mut(session) else {
            self.send(client, &DaemonMsg::Error { message: format!("no session {session}") });
            return;
        };
        s.subscribers.insert(client);
        let msg = full_grid(s);
        if let Some(c) = self.clients.get_mut(&client) {
            c.attached.insert(session.clone());
        }
        self.fit_timer();
        self.send(client, &msg);
    }

    fn resize(&mut self, session: &SessionId, cols: u16, rows: u16) {
        let Some(s) = self.sessions.get_mut(session) else { return };
        let (rows, cols) = (rows.max(2), cols.max(10));
        if s.parser.screen().size() == (rows, cols) {
            return;
        }
        if let Some(pty) = &s.pty {
            let _ = pty.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
        }
        s.parser.set_size(rows, cols);
        let msg = full_grid(s);
        let subscribers: Vec<ClientId> = s.subscribers.iter().copied().collect();
        self.send_to(&subscribers, &msg);
    }

    /// Sends an update after `wait`, unless one is on its way that goes out no later.
    fn flush_in(&mut self, session: &SessionId, wait: Duration) {
        let Some(s) = self.sessions.get_mut(session) else { return };
        let at = Instant::now() + wait;
        if s.flush_at.is_some_and(|t| t <= at) {
            return;
        }
        s.flush_at = Some(at);
        s.flush_turn += 1;
        let event = Event::Flush { session: session.clone(), turn: s.flush_turn };
        let events = self.events.clone();
        if wait.is_zero() {
            // No task when the queue has room: the usual case, a key's echo.
            if let Err(mpsc::error::TrySendError::Full(event)) = events.try_send(event) {
                tokio::spawn(async move {
                    let _ = events.send(event).await;
                });
            }
            return;
        }
        tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            let _ = events.send(event).await;
        });
    }

    /// An update's time has come. ConPTY and most programs hide the cursor while they paint
    /// a frame: when that is where the output stopped, the rest is waited for once, so a big
    /// frame that came in pieces isn't shown half painted.
    fn flush_due(&mut self, session: &SessionId, turn: u64) {
        let Some(s) = self.sessions.get_mut(session) else { return };
        if s.flush_at.is_none() || s.flush_turn != turn {
            return;
        }
        // A cursor hidden in the last update too is hidden for good, not for a frame.
        if s.parser.screen().hide_cursor() && s.sent_cursor.visible && !s.frame_waited {
            s.frame_waited = true;
            s.flush_at = None;
            return self.flush_in(session, FLUSH_DELAY);
        }
        self.flush(session);
    }

    /// Short waits are exact only while a live window is open.
    fn fit_timer(&mut self) {
        self.fine_timer.set(self.clients.values().any(|c| !c.attached.is_empty()));
    }

    /// Sends the rows that changed since the last update to everyone watching.
    fn flush(&mut self, session: &SessionId) {
        let Some(s) = self.sessions.get_mut(session) else { return };
        s.flush_at = None;
        s.frame_waited = false;
        s.last_flush = Instant::now();
        if s.subscribers.is_empty() {
            // Nobody watching: the next attach sends a full screen anyway.
            s.sent.clear();
            return;
        }
        let screen = s.parser.screen();
        let lines = grid::lines(screen);
        let cursor = grid::cursor(screen);
        let msg = if lines.len() != s.sent.len() {
            let (rows, cols) = screen.size();
            DaemonMsg::TermGrid {
                session: session.clone(),
                cols,
                rows,
                lines: lines.clone(),
                cursor,
            }
        } else {
            let rows: Vec<RowUpdate> = lines
                .iter()
                .zip(&s.sent)
                .enumerate()
                .filter(|(_, (new, old))| new != old)
                .map(|(i, (new, _))| RowUpdate { row: i as u16, line: new.clone() })
                .collect();
            if rows.is_empty() && cursor == s.sent_cursor {
                return;
            }
            DaemonMsg::TermRows { session: session.clone(), rows, cursor }
        };
        s.sent = lines;
        s.sent_cursor = cursor;
        let subscribers: Vec<ClientId> = s.subscribers.iter().copied().collect();
        self.send_to(&subscribers, &msg);
    }

    /// Running sessions and the 20 most recent ended ones per project (PLAN-34 34.3.8
    /// item 1); older ended ones stay in each card's session history.
    fn session_list(&self) -> Vec<SessionInfo> {
        let all: Vec<&SessionInfo> = self.order.iter().filter_map(|id| self.sessions.get(id)).map(|s| &s.info).collect();
        let mut ended: HashMap<Option<&tasktrail_proto::ProjectId>, usize> = HashMap::new();
        let mut keep = vec![false; all.len()];
        for (i, info) in all.iter().enumerate().rev() {
            if info.status.is_running() {
                keep[i] = true;
            } else {
                let n = ended.entry(info.project.as_ref()).or_default();
                if *n < ENDED_SESSIONS_LISTED {
                    *n += 1;
                    keep[i] = true;
                }
            }
        }
        all.into_iter().zip(keep).filter(|(_, k)| *k).map(|(info, _)| info.clone()).collect()
    }

    fn kill_all(&mut self) {
        self.flush_raw_logs();
        for s in self.sessions.values_mut() {
            if let Some(pty) = s.pty.as_mut() {
                let _ = pty.killer.kill();
            }
        }
    }

    // --- hooks and notifications -----------------------------------------------------

    fn on_hook(&mut self, session: &SessionId, event: &str, payload: &serde_json::Value) {
        let Some(s) = self.sessions.get_mut(session) else {
            warn!(session, event, "hook for an unknown session");
            return;
        };
        // Its last hooks can come after it ended. They would show it as running for good: the
        // card then can't be archived, and its worktree seems in use.
        if s.pty.is_none() {
            info!(session, event, "hook of an ended session: left out");
            return;
        }
        let mut notify_text = None;
        let old = s.info.status.clone();
        s.last_sign = Instant::now();
        let blocked = payload["tasktrail_blocked"].as_str().map(str::to_string);
        let waited = s.guard.unchecked_since.is_some();
        if let Err(why) = s.guard.on_hook(event, blocked.is_some()) {
            self.stop_unchecked(session, &why);
            return;
        }
        // A tool ran before its check came: look again in 2 s (PLAN-34 34.3.5 item 3).
        if !waited && s.guard.unchecked_since.is_some() {
            let events = self.events.clone();
            let id = session.clone();
            tokio::spawn(async move {
                tokio::time::sleep(crate::guard::LATE_CHECK).await;
                let _ = events.send(Event::GuardRecheck { session: id }).await;
            });
        }
        match event {
            "Notification" => {
                s.info.status = AgentStatus::WaitingForInput;
                let message = payload["message"].as_str().unwrap_or("needs your input").to_string();
                s.info.last_event = Some(message.clone());
                notify_text = Some(message);
            }
            "PreToolUse" => {
                s.info.status = AgentStatus::Working;
                let what = match &blocked {
                    Some(what) => format!("Stopped: {what}"),
                    None => hooks::describe_tool(payload),
                };
                // A switch waits for this turn's end: the card keeps saying so.
                s.info.last_event = Some(match self.pending_switches.get(session) {
                    Some(p) => format!("{what} · switches to {} after this turn", p.provider.name()),
                    None => what,
                });
            }
            // `tasktrail hook` answered it: nobody waits.
            "PermissionRequest" if payload["tasktrail_answered"] == true => {
                s.info.status = AgentStatus::Working;
                if let Some(what) = &blocked {
                    s.info.last_event = Some(format!("Stopped: {what}"));
                }
            }
            // Codex asks before a tool runs (it has no Notification event).
            "PermissionRequest" => {
                s.info.status = AgentStatus::WaitingForInput;
                let tool = payload["tool_name"].as_str().unwrap_or("a tool");
                let message = format!("wants to use {tool}: allow it?");
                s.info.last_event = Some(message.clone());
                notify_text = Some(message);
            }
            "PostToolUse" | "UserPromptSubmit" => s.info.status = AgentStatus::Working,
            // A Stop after the usage limit isn't the end of the work (PLAN-30.md, 30.17b).
            "Stop" if matches!(old, AgentStatus::Limited { .. }) => {}
            "Stop" => s.info.status = AgentStatus::Idle,
            // Codex picks its own session id: keep it to resume the session later.
            "SessionStart" => {
                if let Some(id) = payload["session_id"].as_str().filter(|i| !i.is_empty()) {
                    s.info.agent_session_id = Some(id.to_string());
                }
            }
            _ => {}
        }
        // Any other sign of life ends "starting" and "no activity" (Codex's SessionStart
        // comes before it reads the prompt, so it doesn't count).
        if matches!(s.info.status, AgentStatus::Starting | AgentStatus::Stalled) && event != "SessionStart" {
            s.info.status = AgentStatus::Working;
        }
        if old == AgentStatus::Stalled && s.info.status != AgentStatus::Stalled && !matches!(event, "Notification" | "PreToolUse" | "PermissionRequest") {
            s.info.last_event = None;
        }
        if event == "SessionStart" {
            self.learn_agent_session_id(session);
            if let Some(id) = payload["session_id"].as_str().filter(|i| !i.is_empty()) {
                self.note_run_session_id(session, id);
            }
        }
        if event == "PreToolUse" && blocked.is_none() {
            self.note_step(session, payload);
        }
        // Working again after the usage limit: the limit is over (PLAN-30.md, 30.17b).
        let was_limited = matches!(old, AgentStatus::Limited { .. });
        if was_limited && matches!(event, "PreToolUse" | "UserPromptSubmit" | "PostToolUse") {
            self.limit_lifted_for(session);
        }
        if let Some(path) = payload["transcript_path"].as_str().filter(|p| !p.is_empty()) {
            self.note_transcript(session, path);
        }
        self.agent_time(session, &old);
        let Some(s) = self.sessions.get(session) else { return };
        let info = s.info.clone();
        self.broadcast_ui(&DaemonMsg::SessionChanged { info: info.clone() });
        self.on_agent_status(session);
        match event {
            "Stop" => {
                if let Some(stamp) = payload["tasktrail_stamp"].as_u64() {
                    self.stop_stamps.insert(session.clone(), stamp);
                }
                self.write_context(session);
                self.read_turn_usage(session);
                // At the usage limit, the turn isn't finished: no checks, no Commit & log.
                if !was_limited {
                    self.on_worker_turn(session, crate::agents::Turn::Finished);
                    self.switch_at_turn_end(session);
                }
                self.refresh_commits_of(session);
            }
            "StopFailure" => {
                self.write_context(session);
                self.on_stop_failure(session, payload);
            }
            "UserPromptSubmit" => self.on_worker_turn(session, crate::agents::Turn::Started),
            _ => {}
        }

        if let Some(text) = notify_text {
            self.toast(crate::watch::Toast::NeedsYou, session, &text);
        }
        if let Some(what) = blocked {
            self.on_blocked(session, &what);
        }
    }

    /// A window shows this session: no need for a notification about it.
    pub(crate) fn is_watched(&self, session: &SessionId) -> bool {
        self.clients.values().any(|c| c.focus.as_deref() == Some(session.as_str()))
    }

    /// A notification was clicked: show the session in the most recently used front end,
    /// or open a new terminal with `tasktrail open` on it.
    fn open_session_somewhere(&mut self, session: SessionId) {
        let target = self
            .clients
            .iter()
            .filter(|(_, c)| c.kind == ClientKind::Ui)
            .max_by_key(|(_, c)| c.last_active)
            .map(|(id, _)| *id);
        match target {
            Some(client) => self.send(client, &DaemonMsg::OpenSession { session }),
            None => notify::open_terminal_on(&format!("tasktrail://session/{session}")),
        }
    }

    /// A failed job's notification was clicked: the most recently used front end shows the
    /// Background jobs screen, or a new terminal opens `tasktrail jobs`.
    fn open_jobs_somewhere(&mut self) {
        let target = self
            .clients
            .iter()
            .filter(|(_, c)| c.kind == ClientKind::Ui)
            .max_by_key(|(_, c)| c.last_active)
            .map(|(id, _)| *id);
        match target {
            Some(client) => self.send(client, &DaemonMsg::OpenJobs),
            None => notify::open_terminal_on("tasktrail://jobs"),
        }
    }

    // --- clients ---------------------------------------------------------------------

    pub(crate) fn send(&mut self, client: ClientId, msg: &DaemonMsg) {
        if client == crate::changes::APPLYING {
            return self.note_apply(msg);
        }
        let bytes: Arc<[u8]> = proto::encode(msg).into();
        if tasktrail_core::metrics::on() {
            if let DaemonMsg::ProjectOpened { project } = msg {
                tasktrail_core::metrics::line("project_opened", 0, format_args!("bytes={} cards={}", bytes.len(), project.cards.len()));
            }
        }
        self.deliver(client, bytes);
    }

    /// The load test's line once a second (PLAN-33, 33.3.3): the queue, the agents, what
    /// went to the windows.
    fn metrics_tick(&mut self) {
        let (bytes, msgs) = tasktrail_core::metrics::take_sent();
        let live = self.sessions.values().filter(|s| s.pty.is_some()).count();
        tasktrail_core::metrics::line(
            "tick",
            0,
            format_args!("queued={} slots_used={} sessions={live} clients={} bytes_out={bytes} msgs_out={msgs} git_total={}", self.queue.len(), self.workers_running(), self.clients.len(), tasktrail_core::metrics::git_total()),
        );
    }

    pub(crate) fn send_to(&mut self, clients: &[ClientId], msg: &DaemonMsg) {
        if clients.is_empty() {
            return;
        }
        let bytes: Arc<[u8]> = proto::encode(msg).into();
        for &c in clients {
            self.deliver(c, bytes.clone());
        }
    }

    pub(crate) fn ui_clients(&self) -> Vec<ClientId> {
        self.clients.iter().filter(|(_, c)| c.kind == ClientKind::Ui).map(|(id, _)| *id).collect()
    }

    pub(crate) fn broadcast_ui(&mut self, msg: &DaemonMsg) {
        let ui: Vec<ClientId> =
            self.clients.iter().filter(|(_, c)| c.kind == ClientKind::Ui).map(|(id, _)| *id).collect();
        self.send_to(&ui, msg);
    }

    fn deliver(&mut self, client: ClientId, bytes: Arc<[u8]>) {
        let Some(c) = self.clients.get(&client) else { return };
        tasktrail_core::metrics::sent(bytes.len());
        if c.outbox.try_send(bytes).is_err() {
            // Too slow or gone: drop it rather than buffer without limit. It reconnects
            // and gets a full screen again.
            warn!(client, name = c.name, "client not keeping up, disconnecting");
            self.drop_client(client);
        }
    }

    fn drop_client(&mut self, client: ClientId) {
        // An editor window's connection: the window closed.
        self.editor_closed(client);
        self.leave_projects(client);
        if let Some(c) = self.clients.remove(&client) {
            for session in c.attached {
                if let Some(s) = self.sessions.get_mut(&session) {
                    s.subscribers.remove(&client);
                    s.let_go();
                }
            }
        }
        self.fit_timer();
        self.schedule_idle_check();
    }

    // --- lifetime --------------------------------------------------------------------

    fn is_idle(&self) -> bool {
        let ui = self.clients.values().any(|c| c.kind == ClientKind::Ui);
        let running = self.sessions.values().any(|s| s.pty.is_some());
        // A worktree being made, or a merge, is finished first, with no window too.
        !ui && !running && self.queue.is_empty() && self.busy.is_empty()
    }

    fn schedule_idle_check(&mut self) {
        if !self.is_idle() {
            return;
        }
        self.idle_generation += 1;
        let generation = self.idle_generation;
        let delay = self.config.idle_exit;
        let events = self.events.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = events.send(Event::IdleCheck { generation }).await;
        });
    }

    fn status(&self) -> DaemonStatus {
        DaemonStatus {
            pid: std::process::id(),
            uptime_secs: self.started.elapsed().as_secs(),
            ui_clients: self.clients.values().filter(|c| c.kind == ClientKind::Ui).count(),
            sessions: self.sessions.values().filter(|s| s.pty.is_some()).count(),
            memory_bytes: mem::working_set(),
            running: self.running_ops(),
        }
    }
}

/// Feeds program output to the screen copy, answering terminal queries on the way, each
/// with the screen state at the point the query was made.
fn process_output(s: &mut Session, bytes: &[u8]) {
    let mut start = 0;
    for (end, query) in replies::find(bytes) {
        s.parser.process(&bytes[start..end]);
        start = end;
        if let Some(pty) = &s.pty {
            let _ = pty.input.send(replies::reply(query, s.parser.screen()).into_bytes());
        }
    }
    s.parser.process(&bytes[start..]);
}

fn full_grid(s: &mut Session) -> DaemonMsg {
    let screen = s.parser.screen();
    let (rows, cols) = screen.size();
    let lines = grid::lines(screen);
    let cursor = grid::cursor(screen);
    // Keep `sent` in step so the next flush only sends what changed after this.
    s.sent = lines.clone();
    s.sent_cursor = cursor;
    DaemonMsg::TermGrid { session: s.info.id.clone(), cols, rows, lines, cursor }
}

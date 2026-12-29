//! `tasktrail`: the Ratatui front end and the small commands around it (PLAN.md, Step 9).

mod backend;
mod bench;
mod clipboard;
mod config;
mod deleted;
mod deps;
mod editor;
mod find;
mod changes;
mod give;
mod hits;
mod input;
mod markdown;
mod project;
mod tasks;
mod textview;
mod resolve_ui;
mod tools;
mod agent_panel;
mod tiles;
mod tui;
mod ui;
mod uninstall;

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "tasktrail",
    args_conflicts_with_subcommands = true,
    about = "Kanban task tracker for git repos, with live AI agents",
    after_help = "Run with no command to open the board.\n\n\
For scripts and AI agents (no window needed; add --json for machine-readable output):\n  \
tasktrail task list                       every task, board by board\n  \
tasktrail task add \"Fix login\" --story \"...\" --plan\n  \
tasktrail task move TT-3 review           move a task to another board\n  \
tasktrail task approve TT-3 --from develop   approve the plan: branch + Worker\n  \
tasktrail task wait TT-3 --until plan-ready\n  \
tasktrail task --help                     all task commands\n\n\
Where are tasks? Across every project:\n  \
tasktrail -f TK-0084,TT-3                 board, branch and merges of each\n  \
tasktrail -f 3 -p financfy                only in that project"
)]
struct Cli {
    /// Find tasks across every project: where each is (its project, board, branch and the
    /// branches it was merged into). Comma separated: -f TK-0084,TT-3.
    #[arg(short = 'f', long = "find", value_name = "TASKS", value_delimiter = ',')]
    find: Option<Vec<String>>,
    /// With -f: only these projects (by name or folder name; comma separated or repeated).
    #[arg(short = 'p', long = "project", value_name = "PROJECT", value_delimiter = ',', requires = "find")]
    project: Vec<String>,
    /// With -f: print JSON instead of drawing the table.
    #[arg(long, requires = "find")]
    json: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum EditorCmd {
    /// Install the extension (built next to the binaries) with the editor command from
    /// Settings → Editor: VS Code, Cursor or VSCodium.
    Install {
        /// Another .vsix file.
        #[arg(long)]
        vsix: Option<String>,
    },
    /// Run by the extension for each folder a window opens: tells TaskTrail the window has
    /// it, reads `focus` / `blur` lines, and prints the card as JSON lines (internal).
    #[command(hide = true)]
    Attach {
        #[arg(long)]
        path: String,
        /// The editor's name (VS Code's `vscode.env.appName`).
        #[arg(long, default_value = "VS Code")]
        editor: String,
        /// Fail when the daemon isn't running, don't start it (the extension's retries).
        #[arg(long)]
        no_start: bool,
    },
}

#[derive(Subcommand)]
enum Command {
    /// Make the git repo of the current folder a TaskTrail project.
    Init,
    /// Settings and linked groups.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Rename the current folder's project (only its shown name; the id stays).
    Rename {
        #[arg(required = true, num_args = 1..)]
        name: Vec<String>,
    },
    /// Work with tasks from the command line: list, add, move, plan, approve, run agents.
    ///
    /// The same things the board does, without opening it, so scripts and AI agents can
    /// drive TaskTrail. Run it in the project's folder (or give --project). A task is named
    /// by its id (TT-3) or number (3); a board by its name or id (review, wip, develop).
    /// Nothing is asked: steps that need a decision say what to add and stop. Errors go to
    /// stderr with exit code 1; `wait` exits 2 on a timeout. With --json, output is JSON.
    #[command(visible_aliases = ["tasks", "card"], after_help = "Examples:\n  \
tasktrail task list --board wip\n  \
tasktrail task add \"Export orders to CSV\" --story-file story.md --plan\n  \
tasktrail task wait 4 --until plan-ready --timeout 900\n  \
tasktrail task show 4 --json\n  \
tasktrail task approve 4 --from develop\n  \
tasktrail task move 4 review\n  \
tasktrail task move 4 develop --merge own\n  \
tasktrail task checks 4\n\n\
A normal run: add (or add --plan) → wait --until plan-ready → show (read the plan) →\n\
approve → wait --until review (or idle) → checks → move to the branch.")]
    Task(tasks::TaskArgs),
    /// The project's destination branch boards.
    Board {
        #[command(subcommand)]
        action: BoardAction,
    },
    /// The agents' rules: their jobs and what they may do
    Rules {
        #[command(subcommand)]
        action: RulesAction,
    },
    /// Open Codex once with TaskTrail's hooks, to trust them with /hooks.
    CodexHooks,
    /// The agent directory for a card: each agent's board, job and rules, and what it
    /// did on the card (sessions, plan, commits). Agents run it when they need it.
    Team {
        /// The card (default: the agent's own card, from TASKTRAIL_CARD).
        card: Option<String>,
        /// The project id (default: the agent's, else the current folder's).
        #[arg(long)]
        project: Option<String>,
    },
    /// What the card's agents handed to each other: the plan, the review and the open
    /// findings, as they are now. Agents run it to see one of them again.
    Channel {
        /// The card (default: the agent's own card, from TASKTRAIL_CARD).
        card: Option<String>,
        /// Only this one.
        #[arg(long, value_parser = ["plan", "review", "report", "findings", "questions"])]
        only: Option<String>,
        /// Every plan and review that was sent, oldest first.
        #[arg(long)]
        all: bool,
        /// The project id (default: the agent's, else the current folder's).
        #[arg(long)]
        project: Option<String>,
    },
    /// The card's session context files, in order: what each agent session was asked,
    /// said and changed, without its tool calls. Agents run it to read earlier sessions.
    Context {
        /// The card (default: the agent's own card, from TASKTRAIL_CARD).
        card: Option<String>,
        /// Only this agent's sessions: planner, worker, reviewer or one of yours.
        #[arg(long)]
        role: Option<String>,
        /// Only this session (its number on the card).
        #[arg(long)]
        session: Option<u32>,
        /// The project id (default: the agent's, else the current folder's).
        #[arg(long)]
        project: Option<String>,
        /// A deleted card's session history that was kept (PLAN-32).
        #[arg(long)]
        kept: bool,
    },
    /// The tokens agents spent: new input, cache writes, cache reads and output, their model
    /// calls and context size. For one task, or all of the project's.
    #[command(after_help = "Examples:\n  \
tasktrail usage                            the project, by agent\n  \
tasktrail usage 4 --by strategy            one task, by how its sessions started\n  \
tasktrail usage --json                     every run")]
    Usage {
        /// The card, by its id or number (default: every card of the project).
        card: Option<String>,
        /// Add up by: role, model, round (of review) or strategy (how the session started).
        #[arg(long, default_value = "role", value_parser = tasktrail_core::usage::By::KEYS)]
        by: String,
        /// Compare finished tasks by how their Worker first started: on the Planner's
        /// conversation or in one of its own.
        #[arg(long, conflicts_with = "card")]
        compare: bool,
        /// The project id (default: the agent's, else the current folder's).
        #[arg(long)]
        project: Option<String>,
        /// Print every run as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Backups of work a delete removed (PLAN-32): a branch with commits only here, and
    /// uncommitted changes, kept 30 days in hidden refs. `u` in the Background jobs window
    /// restores one too.
    Deleted {
        #[command(subcommand)]
        action: DeletedCmd,
        /// The project id (default: the current folder's).
        #[arg(long, global = true)]
        project: Option<String>,
        /// Output as JSON.
        #[arg(long, global = true)]
        json: bool,
    },
    /// Background jobs (PLAN-32): deletes and cleanups the daemon runs, their progress and
    /// failures. Alone it opens the Background jobs screen, for a window of its own.
    Jobs {
        #[command(subcommand)]
        action: Option<JobsCmd>,
        /// Print the list once, as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Where your agents' instruction files are (planner.md, worker.md, ...) and which
    /// ones are in use. Settings → Agent rules → i opens one in your editor.
    Agents,
    /// Shared dependencies: one stored copy of each set of dependencies, shared by the
    /// worktrees (PLAN-31). Turn it on with `tasktrail config set deps.shared true`.
    Deps {
        #[command(subcommand)]
        action: DepsCmd,
    },
    /// The task's dev server: where its app runs, and starting it. Agents run these.
    Dev {
        #[command(subcommand)]
        action: DevCmd,
    },
    /// For agents TaskTrail started: say the card's work is done, that it needs the user,
    /// or send the card back. The user's rules decide what moves.
    Agent {
        #[command(subcommand)]
        action: AgentCmd,
    },
    /// The TaskTrail extension for VS Code: install it (PLAN-29, 29.7 C).
    Editor {
        #[command(subcommand)]
        action: EditorCmd,
    },
    /// Show the version and build (the same as --version).
    Version,
    /// Remove TaskTrail from this computer. It lists what it found, then asks whether to
    /// remove all TaskTrail data too, and what to do with the task worktrees and branches
    /// it made in your repos. Nothing changes before the last answer.
    #[command(after_help = "Examples:\n  \
tasktrail uninstall                        asks about the data\n  \
tasktrail uninstall --dry-run              only lists what it would remove\n  \
tasktrail uninstall --yes                  no questions: the programs go, the data stays\n  \
tasktrail uninstall --yes --delete-data --worktrees safe")]
    Uninstall {
        /// Ask nothing: the data is kept unless --delete-data is given.
        #[arg(short = 'y', long)]
        yes: bool,
        /// Remove all TaskTrail data without asking.
        #[arg(long, conflicts_with = "keep_data")]
        delete_data: bool,
        /// Keep the data without asking.
        #[arg(long)]
        keep_data: bool,
        /// With the data: the task worktrees and branches TaskTrail made. safe: those that
        /// lose nothing (no uncommitted changes, work merged or pushed); all: every one, with
        /// its work, and the backups of deleted work; keep: none. Asked when not given
        /// (with --yes: keep).
        #[arg(long, value_enum)]
        worktrees: Option<uninstall::Trees>,
        /// Only list what would be removed.
        #[arg(long)]
        dry_run: bool,
    },
    /// Open TaskTrail on a link (what notification clicks run).
    Open { link: String },
    /// The background daemon.
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// Called by the agents' hooks in TaskTrail's sessions, and as git's
    /// `prepare-commit-msg` hook (internal).
    #[command(hide = true)]
    Hook {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Measure the daemon's speed (for developers)
    #[command(hide = true)]
    Bench {
        /// Lines printed to fill the session's scrollback.
        #[arg(long, default_value_t = 3000)]
        lines: u32,
    },
}

#[derive(Subcommand)]
enum JobsCmd {
    /// Run a failed job's failed step again, and the rest.
    Retry { id: String },
    /// Take a finished or failed job off the list.
    Dismiss { id: String },
}

#[derive(Subcommand)]
enum DeletedCmd {
    /// Card, branch, date, commits, changes kept.
    List,
    /// Makes the branch again (as `<branch>-restored` if the name is taken); kept changes
    /// become a stash entry to apply in a worktree of it.
    Restore {
        card: String,
        /// Another name for the branch.
        #[arg(long = "as")]
        as_name: Option<String>,
    },
    /// Removes the backup now.
    Forget { card: String },
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Print this project's settings and the global ones.
    Show,
    /// Change a setting, for example `dev.command "yarn dev -p {port}"`.
    Set {
        /// Dotted name, as `config show` prints it.
        key: String,
        /// Text, or JSON (`true`, `["a","b"]`, `null` to clear).
        value: String,
        /// A global setting instead of this project's.
        #[arg(long)]
        global: bool,
    },
    /// Linked groups: apps that call each other in local dev.
    Group {
        #[command(subcommand)]
        action: GroupAction,
    },
}

#[derive(Subcommand)]
enum AgentCmd {
    /// Your work on the card is finished: it moves on to the next board when your turn ends.
    Done,
    /// The Reviewer tested the work, before it reads the code. TaskTrail answers with what
    /// comes next: the diff to read when it passed.
    Tested {
        /// passed, failed or blocked.
        #[arg(long, value_parser = ["passed", "failed", "blocked"])]
        result: String,
        /// What keeps you from testing, when it is blocked.
        #[arg(long, default_value = "")]
        why: String,
    },
    /// Hand your plan (the Planner) or review (the Reviewer) to the card's other agents,
    /// read from standard input. It replaces the one you sent before.
    Send {
        /// The next part of what you sent last, for a long text.
        #[arg(long)]
        add: bool,
    },
    /// Ask another of the card's agents about its work, where the user's settings allow it.
    /// Waits for the answer and prints it.
    Ask {
        /// planner, worker, reviewer, or the name of an agent the user added.
        to: String,
        /// The question; `-` reads it from standard input.
        #[arg(required = true)]
        question: Vec<String>,
    },
    /// The Reviewer approves the work: the card moves on to Ready to merge when your turn ends.
    Approve {
        /// The review: `-` reads it from standard input (else a file). Left out: the one
        /// sent before in this round.
        #[arg(long)]
        review: Option<std::path::PathBuf>,
    },
    /// You need the user: the card stays where it is and waits for them.
    Stay {
        /// Why: the question, or what blocks you.
        #[arg(long)]
        reason: String,
    },
    /// Rate the task's size (s, m, l, xl), for the buffer of its logged time: the
    /// Planner when the plan is written, the Worker when nobody did, the Reviewer one step up.
    Size {
        /// s, m, l or xl.
        size: String,
        /// Why, in a few words.
        #[arg(default_value = "")]
        why: String,
    },
    /// Record where you are in your work: what is done, what you are doing, what comes
    /// next. TaskTrail keeps it on the card and gives it back to you if it has to start
    /// you again (after a crash or a restart).
    State {
        /// In a few sentences.
        text: Vec<String>,
    },
    /// Send the card back to an earlier board (only where the user's rules allow it).
    SendBack {
        /// The board, by name or id (e.g. "Work in Progress" or wip).
        #[arg(long)]
        to: String,
        /// What needs doing there: `-` reads it from standard input (else a file).
        #[arg(long)]
        findings: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
enum DevCmd {
    /// Where the task's app runs now, and whether its dev server is running.
    Url {
        /// The card (default: the agent's own card, from TASKTRAIL_CARD).
        card: Option<String>,
        /// The project id (default: the agent's, else the current folder's).
        #[arg(long)]
        project: Option<String>,
        /// JSON, as the card's dev.json has it.
        #[arg(long)]
        json: bool,
    },
    /// Start the task's dev server, as r does on the board. Not for the Planner.
    Start {
        card: Option<String>,
        #[arg(long)]
        project: Option<String>,
    },
}

#[derive(Subcommand)]
enum GroupAction {
    List,
    Add { group: String },
    Remove { group: String },
    /// Make a project the group's mother (it points at every other project's port).
    Mother { group: String, project: String },
    AddProject {
        group: String,
        project: String,
        /// The primary checkout (default: the repo this runs in).
        #[arg(long)]
        path: Option<String>,
        /// The origin repo name (default: read from the checkout).
        #[arg(long)]
        remote: Option<String>,
        /// Env keys that hold this project's own URL.
        #[arg(long, value_name = "KEY,KEY", default_value = "")]
        self_keys: String,
        /// Dev command; the port is appended.
        #[arg(long)]
        dev: Option<String>,
        #[arg(long)]
        slot: Option<u32>,
    },
    RemoveProject { group: String, project: String },
    /// Env keys in <from> that hold <to>'s URL.
    Link { group: String, from: String, to: String, keys: String },
    Unlink { group: String, from: String, to: String },
    /// Set the group's port layout.
    Ports {
        group: String,
        #[arg(long)]
        base: Option<u32>,
        #[arg(long)]
        blocks: Option<u32>,
        #[arg(long)]
        size: Option<u32>,
    },
}

#[derive(Subcommand)]
enum BoardAction {
    /// List the boards.
    List,
    /// Add a board for a destination branch (one cards get merged into).
    Add {
        branch: String,
        /// dev, staging, production or other: orders the boards and drives progress.
        /// Guessed from the branch name when left out.
        #[arg(long)]
        stage: Option<String>,
    },
    /// The agent that takes the cards of a board with none of its own: To do, Ready to
    /// merge, your columns and branch columns.
    Agent {
        /// The board's name.
        board: String,
        /// One of your agents (or Researcher, Helper), or `none`.
        agent: String,
        /// `arrival`: it starts when a card comes there; `hand`: only when you give it one.
        #[arg(long, default_value = "arrival", value_parser = ["arrival", "hand"])]
        start: String,
    },
    /// Change a column's settings. What you leave out stays as it is.
    Set {
        /// The column's name.
        board: String,
        /// Its new name (To do, Planning, Work in Progress, Review, Ready to merge and your columns).
        #[arg(long)]
        name: Option<String>,
        /// Planning, Work in Progress and Review: the agent that does the column's job, or
        /// `default` for its own.
        #[arg(long)]
        agent: Option<String>,
        /// Whether work on a task here needs a branch of its own.
        #[arg(long, value_parser = ["not-needed", "made-here", "required"])]
        branch: Option<String>,
        /// Whether a task that is elsewhere can be moved back here.
        #[arg(long = "return", value_parser = ["always", "until-branched", "never"])]
        returns: Option<String>,
        /// Restrictions for any agent here, from a TOML file with `[permissions]`,
        /// `[cards]` and `[[rules]]` as in rules.toml.
        #[arg(long, value_name = "FILE", conflicts_with = "default_rules")]
        rules: Option<std::path::PathBuf>,
        /// Back to the restrictions the column starts with.
        #[arg(long)]
        default_rules: bool,
    },
    /// Remove a destination branch's board (it must be empty).
    Remove { branch: String },
}

#[derive(Subcommand)]
enum RulesAction {
    /// Where the rules files are (all projects, and this folder's project).
    Path,
    /// Check the rules files and show each agent's rules.
    Show,
    /// Whether an agent may make a call: `write src/a.rs`, `read .env`, `tool WebFetch`,
    /// or a shell command such as `git push origin main`.
    Test {
        /// planner, worker, reviewer, or the name of an agent the user added.
        #[arg(long, default_value = "worker")]
        role: String,
        #[arg(required = true, num_args = 1.., allow_hyphen_values = true, trailing_var_arg = true)]
        call: Vec<String>,
    },
}

#[derive(Subcommand)]
enum DepsCmd {
    /// Where the store is, whether it passes the drive check, and the stored copies.
    Status {
        /// A folder in the project (default: the current one).
        path: Option<std::path::PathBuf>,
    },
    /// Give a worktree its node_modules: from a stored copy, or a fresh install that is
    /// then stored. A Worktrunk install hook can run `tasktrail deps ensure .`.
    Ensure {
        /// The worktree (default: the current folder).
        path: Option<std::path::PathBuf>,
        /// Reinstall even if node_modules is current.
        #[arg(long)]
        fresh: bool,
    },
    /// Install a worktree's dependencies, taking every package the store already has:
    /// a stored copy for the same lockfile is shared whole; otherwise the packages listed
    /// in the store's packages.json are linked in and only the missing ones are installed.
    Install {
        /// The worktree (default: the current folder).
        path: Option<std::path::PathBuf>,
        /// Only say what would be linked and what installed.
        #[arg(long)]
        dry_run: bool,
    },
    /// The store's package catalogue (packages.json): the packages stored copies hold.
    Packages {
        /// A folder in the project (default: the current one).
        path: Option<std::path::PathBuf>,
        /// List every package.
        #[arg(long)]
        list: bool,
    },
    /// Change dependencies in a shared worktree: `tasktrail deps run -- yarn add zod`. Its
    /// node_modules is moved aside (the stored copy stays as it is), the command runs, and
    /// the result is stored for other worktrees.
    Run {
        #[arg(required = true, num_args = 1.., allow_hyphen_values = true, trailing_var_arg = true)]
        command: Vec<String>,
    },
    /// Delete stored copies nothing uses: after deps.keep_days, keeping the
    /// deps.keep_unused most recently used (edited copies never count as recent).
    Gc {
        /// A folder in the project (default: the current one).
        path: Option<std::path::PathBuf>,
        /// Only say what would go.
        #[arg(long)]
        dry_run: bool,
    },
    /// Move the copies of old store folders (after the folder setting changed) into the
    /// folders in use now, when they are on the same drive.
    Move,
    /// Remove a worktree's node_modules links (to a stored copy, or a merge worktree's to a
    /// checkout), never what they point at. Run it before anything else deletes the
    /// worktree, e.g. as a Worktrunk pre-remove hook: `tasktrail deps unlink .`.
    Unlink {
        /// The worktree (default: the current folder).
        path: Option<std::path::PathBuf>,
    },
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Show whether the daemon runs, its sessions and memory.
    Status,
    /// Stop the daemon and every session it runs.
    Stop,
}

fn main() {
    // Windows gives the main thread 1 MB, which the commands' futures (they hold whole
    // cards) can outgrow: they run on a thread with more.
    let worker = std::thread::Builder::new().name("main".into()).stack_size(8 * 1024 * 1024).spawn(run).expect("starting a thread");
    if let Err(panic) = worker.join() {
        std::panic::resume_unwind(panic);
    }
}

fn run() {
    // The version names the build the installer stamped (tasktrail_core::version).
    let version: &'static str = Box::leak(tasktrail_core::version().into_boxed_str());
    // `-v` as well as clap's `-V` / `--version`.
    let command = Cli::command().version(version).disable_version_flag(true).arg(
        clap::Arg::new("version").short('V').visible_short_alias('v').long("version").action(clap::ArgAction::Version).help("Print the version"),
    );
    let cli = Cli::from_arg_matches(&command.get_matches()).unwrap_or_else(|e| e.exit());
    let result = match cli.command {
        None if cli.find.is_some() => find::run(cli.find.unwrap_or_default(), cli.project, cli.json),
        None => tui::run(None),
        Some(Command::Init) => project::init(),
        Some(Command::Task(args)) => tasks::run(args),
        Some(Command::Config { action }) => run_config(action),
        Some(Command::Rename { name }) => project::rename(name),
        Some(Command::Board { action: BoardAction::List }) => project::board_list(),
        Some(Command::Board { action: BoardAction::Add { branch, stage } }) => project::board_add(branch, stage.as_deref()),
        Some(Command::Board { action: BoardAction::Agent { board, agent, start } }) => project::board_agent(&board, &agent, start == "arrival"),
        Some(Command::Board { action: BoardAction::Remove { branch } }) => project::board_remove(branch),
        Some(Command::Board { action: BoardAction::Set { board, name, agent, branch, returns, rules, default_rules } }) => {
            project::board_set(&board, project::BoardChange { name, agent, branch, returns, rules, default_rules })
        }
        Some(Command::Version) => {
            println!("tasktrail {}", tasktrail_core::version());
            Ok(())
        }
        Some(Command::Open { link }) => match (tasktrail_client::app::parse_link(&link), tasktrail_client::app::parse_card_link(&link)) {
            (Some(session), _) => tui::run(Some(session)),
            (None, Some((project, card))) => find::open_card_link(project, card),
            (None, None) if link.trim_end_matches('/') == "tasktrail://jobs" => tui::run_jobs(),
            (None, None) => Err(anyhow::anyhow!("not a TaskTrail link: {link}")),
        },
        Some(Command::Rules { action: RulesAction::Path }) => tools::rules_path(),
        Some(Command::Rules { action: RulesAction::Show }) => tools::rules_show(),
        Some(Command::Rules { action: RulesAction::Test { role, call } }) => tools::rules_test(&role, &call.join(" ")),
        Some(Command::CodexHooks) => tools::codex_hooks(),
        Some(Command::Team { card, project }) => tools::team(card, project),
        Some(Command::Channel { card, only, all, project }) => tools::channel(card, only.as_deref(), all, project),
        Some(Command::Context { card, role, session, project, kept: false }) => tools::context(card, role, session, project),
        Some(Command::Context { card, role, session, project, kept: true }) => tools::context_kept(card, role, session, project),
        Some(Command::Usage { card, by, compare, project, json }) => tools::usage(card, &by, compare, project, json),
        Some(Command::Jobs { action: None, json: false }) => tui::run_jobs(),
        Some(Command::Jobs { action: None, json: true }) => tools::jobs_json(),
        Some(Command::Jobs { action: Some(JobsCmd::Retry { id }), .. }) => tools::job_action(&id, tasktrail_proto::JobAction::Retry),
        Some(Command::Jobs { action: Some(JobsCmd::Dismiss { id }), .. }) => tools::job_action(&id, tasktrail_proto::JobAction::Dismiss),
        Some(Command::Deleted { action, project, json }) => match action {
            DeletedCmd::List => deleted::run(tasktrail_proto::DeletedAction::List, None, None, project, json),
            DeletedCmd::Restore { card, as_name } => deleted::run(tasktrail_proto::DeletedAction::Restore, Some(card), as_name, project, json),
            DeletedCmd::Forget { card } => deleted::run(tasktrail_proto::DeletedAction::Forget, Some(card), None, project, json),
        },
        Some(Command::Agents) => tools::agents(),
        Some(Command::Editor { action: EditorCmd::Attach { path, editor, no_start } }) => editor::attach(path, editor, !no_start),
        Some(Command::Editor { action: EditorCmd::Install { vsix } }) => editor::install(vsix),
        Some(Command::Deps { action: DepsCmd::Status { path } }) => deps::status(path),
        Some(Command::Deps { action: DepsCmd::Ensure { path, fresh } }) => deps::ensure(path, fresh),
        Some(Command::Deps { action: DepsCmd::Install { path, dry_run } }) => deps::install(path, dry_run),
        Some(Command::Deps { action: DepsCmd::Packages { path, list } }) => deps::packages(path, list),
        Some(Command::Deps { action: DepsCmd::Run { command } }) => deps::run(command),
        Some(Command::Deps { action: DepsCmd::Gc { path, dry_run } }) => deps::gc(path, dry_run),
        Some(Command::Deps { action: DepsCmd::Move }) => deps::move_copies(),
        Some(Command::Deps { action: DepsCmd::Unlink { path } }) => deps::unlink(path),
        Some(Command::Dev { action: DevCmd::Url { card, project, json } }) => tools::dev_url(card, project, json),
        Some(Command::Dev { action: DevCmd::Start { card, project } }) => tools::dev_start(card, project),
        Some(Command::Agent { action }) => (|| {
            let action = match action {
                AgentCmd::Done => tasktrail_proto::AgentAction::Done,
                AgentCmd::Tested { result, why } => {
                    use tasktrail_core::review::TestResult;
                    let result = match result.as_str() {
                        "passed" => TestResult::Passed,
                        "failed" => TestResult::Failed,
                        _ => TestResult::Blocked,
                    };
                    tasktrail_proto::AgentAction::Tested { result, why }
                }
                AgentCmd::Send { add } => tasktrail_proto::AgentAction::Send { text: tools::text_from("-".as_ref())?, add },
                AgentCmd::Ask { to, question } => {
                    let question = question.join(" ");
                    let question = if question == "-" { tools::text_from("-".as_ref())? } else { question };
                    tasktrail_proto::AgentAction::Ask { to, question }
                }
                AgentCmd::Approve { review } => {
                    if let Some(from) = review {
                        tools::agent_first(tasktrail_proto::AgentAction::Send { text: tools::text_from(&from)?, add: false })?;
                    }
                    tasktrail_proto::AgentAction::Approve
                }
                AgentCmd::Stay { reason } => tasktrail_proto::AgentAction::Stay { reason },
                AgentCmd::Size { size, why } => tasktrail_proto::AgentAction::Size { size, why },
                AgentCmd::State { text } => tasktrail_proto::AgentAction::State { text: text.join(" ") },
                AgentCmd::SendBack { to, findings } => {
                    let findings = findings.map(|from| tools::text_from(&from)).transpose()?;
                    tasktrail_proto::AgentAction::SendBack { to, findings }
                }
            };
            tools::agent(action)
        })(),
        Some(Command::Daemon { action: DaemonAction::Status }) => tools::daemon_status(),
        Some(Command::Daemon { action: DaemonAction::Stop }) => tools::daemon_stop(),
        Some(Command::Hook { args }) => match args.split_first() {
            Some((mode, rest)) if mode == "prepare-commit-msg" => tools::prepare_commit_msg(rest),
            _ => tools::hook(),
        },
        Some(Command::Bench { lines }) => bench::run(lines),
        Some(Command::Uninstall { yes, delete_data, keep_data, worktrees, dry_run }) => {
            uninstall::run(uninstall::Options { yes, delete_data, keep_data, worktrees, dry_run })
        }
    };
    if let Err(e) = result {
        eprintln!("tasktrail: {e:#}");
        std::process::exit(1);
    }
}

fn run_config(action: ConfigAction) -> Result<()> {
    use config::group_change as change;
    // Agents work under these settings.
    if !matches!(action, ConfigAction::Show) && std::env::var_os("TASKTRAIL_GUARD").is_some() {
        anyhow::bail!("only the user changes TaskTrail's settings");
    }
    match action {
        ConfigAction::Show => config::show(),
        ConfigAction::Set { key, value, global } => config::set(&key, &value, global),
        ConfigAction::Group { action } => match action {
            GroupAction::List => config::group_list(),
            GroupAction::Add { group } => {
                change(|g, _| g.add_group(&group).map(|()| vec![]), &format!("Group {group} added."))
            }
            GroupAction::Remove { group } => {
                change(|g, _| g.remove_group(&group).map(|_| vec![]), &format!("Group {group} removed."))
            }
            GroupAction::Mother { group, project } => change(
                |g, _| g.set_mother(&group, &project).map(|()| vec![]),
                &format!("{project} is now {group}'s mother project."),
            ),
            GroupAction::AddProject { group, project, path, remote, self_keys, dev, slot } => {
                config::group_add_project(config::AddProject {
                    group,
                    project,
                    path,
                    remote,
                    self_keys: config::keys(&self_keys),
                    dev,
                    slot,
                })
            }
            GroupAction::RemoveProject { group, project } => change(
                |g, _| g.remove_project(&group, &project).map(|()| vec![]),
                &format!("{project} taken out of {group}."),
            ),
            GroupAction::Link { group, from, to, keys } => change(
                |g, _| g.link(&group, &from, &to, config::keys(&keys)).map(|()| vec![]),
                &format!("{from} now points at {to}."),
            ),
            GroupAction::Unlink { group, from, to } => change(
                |g, _| g.unlink(&group, &from, &to).map(|()| vec![]),
                &format!("{from} no longer points at {to}."),
            ),
            GroupAction::Ports { group, base, blocks, size } => change(
                |g, _| g.set_ports(&group, base, blocks, size).map(|()| vec![]),
                &format!("{group}'s ports changed."),
            ),
        },
    }
}

/// A single-thread runtime: the front end does little work itself (PLAN.md, section 2).
pub fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread().enable_all().build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_reads_its_arguments() {
        // PLAN-29, 29.3a: -f beside no command; -p only with -f.
        let cli = Cli::try_parse_from(["tasktrail", "-f", "TK-0084, TT-3", "-f", "ST-0050", "-p", "financfy,shop", "--json"]).unwrap();
        assert_eq!(cli.find.unwrap(), ["TK-0084", " TT-3", "ST-0050"]);
        assert_eq!(cli.project, ["financfy", "shop"]);
        assert!(cli.json && cli.command.is_none());
        let cli = Cli::try_parse_from(["tasktrail", "--find", "3"]).unwrap();
        assert_eq!(cli.find.unwrap(), ["3"]);
        assert!(Cli::try_parse_from(["tasktrail", "-p", "financfy"]).is_err(), "-p needs -f");
        assert!(Cli::try_parse_from(["tasktrail", "-f", "3", "task", "list"]).is_err());
        let cli = Cli::try_parse_from(["tasktrail"]).unwrap();
        assert!(cli.find.is_none() && cli.command.is_none(), "no arguments still opens the board");
        assert!(Cli::try_parse_from(["tasktrail", "task", "list", "--project", "x"]).is_ok());
        let cli = Cli::try_parse_from(["tasktrail", "agent", "size", "m", "two files, one new message"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Agent { action: AgentCmd::Size { size, why } }) if size == "m" && why == "two files, one new message"));
    }
}

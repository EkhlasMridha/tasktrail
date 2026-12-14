//! `tasktrail`: the Ratatui front end and the small commands around it (PLAN.md, Step 9).

mod bench;
mod config;
mod hits;
mod input;
mod markdown;
mod project;
mod resolve_ui;
mod tools;
mod agent_panel;
mod tiles;
mod tui;
mod ui;

use anyhow::Result;
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

#[derive(Parser)]
#[command(name = "tasktrail", about = "Kanban task tracker for git repos, with live Claude agents")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Make the git repo of the current folder a TaskTrail project.
    Init {
        /// Start from a profile's settings and destination boards (`config profile list`).
        #[arg(long)]
        profile: Option<String>,
    },
    /// Settings, profiles and linked groups.
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Rename the current folder's project (only its shown name; the id stays).
    Rename {
        #[arg(required = true, num_args = 1..)]
        name: Vec<String>,
    },
    /// The project's destination branch boards.
    Board {
        #[command(subcommand)]
        action: BoardAction,
    },
    /// The agents' rules: their jobs and what they may do (PLAN.md, section 23).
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
    /// For agents TaskTrail started: say the card's work is done, that it needs the user,
    /// or send the card back (PLAN.md, 23.4). The user's rules decide what moves.
    Agent {
        #[command(subcommand)]
        action: AgentCmd,
    },
    /// Show the version and build (the same as --version).
    Version,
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
    /// Measure the step 1 performance targets against a running or new daemon.
    Bench {
        /// Lines printed to fill the session's scrollback.
        #[arg(long, default_value_t = 3000)]
        lines: u32,
    },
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
    /// Profiles: starting points for a project's settings.
    Profile {
        #[command(subcommand)]
        action: ProfileAction,
    },
    /// Linked groups: apps that call each other in local dev.
    Group {
        #[command(subcommand)]
        action: GroupAction,
    },
}

#[derive(Subcommand)]
enum ProfileAction {
    List,
    /// Take a profile's settings for this project and add its destination boards.
    Apply { name: String },
}

#[derive(Subcommand)]
enum AgentCmd {
    /// Your work on the card is finished: it moves on to the next board when your turn ends.
    Done,
    /// The Reviewer approves the work: the card moves on to Ready to merge when your turn ends.
    Approve,
    /// You need the user: the card stays where it is and waits for them.
    Stay {
        /// Why: the question, or what blocks you.
        #[arg(long)]
        reason: String,
    },
    /// Send the card back to an earlier board (only where the user's rules allow it).
    SendBack {
        /// The board, by name or id (e.g. "Work in Progress" or wip).
        #[arg(long)]
        to: String,
        /// A file with what needs doing there.
        #[arg(long)]
        findings: Option<std::path::PathBuf>,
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
    /// Copy the groups from vivasync's config.
    Import {
        #[arg(long)]
        force: bool,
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
        /// planner, worker or reviewer.
        #[arg(long, default_value = "worker")]
        role: String,
        #[arg(required = true, num_args = 1.., allow_hyphen_values = true, trailing_var_arg = true)]
        call: Vec<String>,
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
    // The version names the build the installer stamped (tasktrail_core::version).
    let version: &'static str = Box::leak(tasktrail_core::version().into_boxed_str());
    // `-v` as well as clap's `-V` / `--version`.
    let command = Cli::command().version(version).disable_version_flag(true).arg(
        clap::Arg::new("version").short('V').visible_short_alias('v').long("version").action(clap::ArgAction::Version).help("Print the version"),
    );
    let cli = Cli::from_arg_matches(&command.get_matches()).unwrap_or_else(|e| e.exit());
    let result = match cli.command {
        None => tui::run(None),
        Some(Command::Init { profile }) => project::init(profile),
        Some(Command::Config { action }) => run_config(action),
        Some(Command::Rename { name }) => project::rename(name),
        Some(Command::Board { action: BoardAction::List }) => project::board_list(),
        Some(Command::Board { action: BoardAction::Add { branch, stage } }) => project::board_add(branch, stage.as_deref()),
        Some(Command::Board { action: BoardAction::Remove { branch } }) => project::board_remove(branch),
        Some(Command::Version) => {
            println!("tasktrail {}", tasktrail_core::version());
            Ok(())
        }
        Some(Command::Open { link }) => match tasktrail_client::app::parse_link(&link) {
            Some(session) => tui::run(Some(session)),
            None => Err(anyhow::anyhow!("not a TaskTrail link: {link}")),
        },
        Some(Command::Rules { action: RulesAction::Path }) => tools::rules_path(),
        Some(Command::Rules { action: RulesAction::Show }) => tools::rules_show(),
        Some(Command::Rules { action: RulesAction::Test { role, call } }) => tools::rules_test(&role, &call.join(" ")),
        Some(Command::CodexHooks) => tools::codex_hooks(),
        Some(Command::Team { card, project }) => tools::team(card, project),
        Some(Command::Agent { action }) => (|| {
            let action = match action {
                AgentCmd::Done => tasktrail_proto::AgentAction::Done,
                AgentCmd::Approve => tasktrail_proto::AgentAction::Approve,
                AgentCmd::Stay { reason } => tasktrail_proto::AgentAction::Stay { reason },
                AgentCmd::SendBack { to, findings } => {
                    let findings = match findings {
                        Some(path) => Some(std::fs::read_to_string(&path).map_err(|e| anyhow::anyhow!("reading {}: {e}", path.display()))?),
                        None => None,
                    };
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
    };
    if let Err(e) = result {
        eprintln!("tasktrail: {e:#}");
        std::process::exit(1);
    }
}

fn run_config(action: ConfigAction) -> Result<()> {
    use config::group_change as change;
    match action {
        ConfigAction::Show => config::show(),
        ConfigAction::Set { key, value, global } => config::set(&key, &value, global),
        ConfigAction::Profile { action: ProfileAction::List } => config::profile_list(),
        ConfigAction::Profile { action: ProfileAction::Apply { name } } => config::profile_apply(&name),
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
            GroupAction::Import { force } => config::group_import(force),
        },
    }
}

/// A single-thread runtime: the front end does little work itself (PLAN.md, section 2).
pub fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread().enable_all().build()?)
}

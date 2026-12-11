//! `tasktrail`: the Ratatui front end and the small commands around it (PLAN.md, Step 9).

mod bench;
mod input;
mod project;
mod tools;
mod tui;
mod ui;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "tasktrail", version, about = "Kanban task tracker for git repos, with live Claude agents")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Make the git repo of the current folder a TaskTrail project.
    Init,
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
    /// Open TaskTrail on a link (what notification clicks run).
    Open { link: String },
    /// The background daemon.
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
    /// Called by Claude Code hooks in TaskTrail's sessions (internal).
    #[command(hide = true)]
    Hook,
    /// Measure the step 1 performance targets against a running or new daemon.
    Bench {
        /// Lines printed to fill the session's scrollback.
        #[arg(long, default_value_t = 3000)]
        lines: u32,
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
        #[arg(long, default_value = "other")]
        stage: String,
    },
    /// Remove a destination branch's board (it must be empty).
    Remove { branch: String },
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Show whether the daemon runs, its sessions and memory.
    Status,
    /// Stop the daemon and every session it runs.
    Stop,
}

fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        None => tui::run(None),
        Some(Command::Init) => project::init(),
        Some(Command::Rename { name }) => project::rename(name),
        Some(Command::Board { action: BoardAction::List }) => project::board_list(),
        Some(Command::Board { action: BoardAction::Add { branch, stage } }) => project::board_add(branch, &stage),
        Some(Command::Board { action: BoardAction::Remove { branch } }) => project::board_remove(branch),
        Some(Command::Open { link }) => match tasktrail_client::app::parse_link(&link) {
            Some(session) => tui::run(Some(session)),
            None => Err(anyhow::anyhow!("not a TaskTrail link: {link}")),
        },
        Some(Command::Daemon { action: DaemonAction::Status }) => tools::daemon_status(),
        Some(Command::Daemon { action: DaemonAction::Stop }) => tools::daemon_stop(),
        Some(Command::Hook) => tools::hook(),
        Some(Command::Bench { lines }) => bench::run(lines),
    };
    if let Err(e) = result {
        eprintln!("tasktrail: {e:#}");
        std::process::exit(1);
    }
}

/// A single-thread runtime: the front end does little work itself (PLAN.md, section 2).
pub fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread().enable_all().build()?)
}

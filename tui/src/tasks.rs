//! `tasktrail task ...`: drive the board from the command line, for scripts and for AI
//! agents that have no terminal UI. Every command talks to the daemon, the only writer of
//! project data, and does what the same key does in the board: nothing is asked, so a
//! step that needs a decision says what to add (`--yes`, `--merge whole`) and stops.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{json, Value};
use tasktrail_client::conn::{self, Connected};
use tasktrail_core::model::PLAN_READY;
use tasktrail_core::settings::ReviewGate;
use tasktrail_proto::{
    AgentRole, AgentStatus, Board, BoardKind, BranchList, CardMeta, CardStage, CheckState, ClientKind, ClientMsg, DaemonMsg, MergeMode,
    PlacementState, Priority, ProjectView, TimelineEvent, WorkChoice,
};

/// Cards fetched per Claude run in a batch import (the adapter's `FETCH_RUN`).
const FETCH_RUN: usize = 5;

/// How long a quick change may take to be confirmed.
const QUICK: u64 = 30;
/// A merge or a checkout with an install step may take a while.
const SLOW: u64 = 900;

#[derive(Args)]
pub struct TaskArgs {
    /// The project: its id, its name, or a folder in it (default: $TASKTRAIL_PROJECT, else
    /// the project of the current folder).
    #[arg(long, global = true, value_name = "ID|NAME|PATH")]
    project: Option<String>,
    /// Print JSON instead of text (for scripts and agents).
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    action: TaskCmd,
}

#[derive(Subcommand)]
pub enum TaskCmd {
    /// List the tasks, board by board.
    #[command(visible_alias = "ls")]
    List {
        /// Only this board (name, id or branch; for example "wip" or develop).
        #[arg(long)]
        board: Option<String>,
    },
    /// Everything about one task: its board, story, plan, branch, agents, checks and history.
    Show {
        /// The task: its id (TT-3) or number (3).
        card: String,
    },
    /// Add a task to the To do board.
    Add {
        title: String,
        /// What to build and why: the more you say, the better the plan.
        #[arg(long)]
        story: Option<String>,
        /// Read the story from a file ("-" is standard input).
        #[arg(long, value_name = "FILE", conflicts_with = "story")]
        story_file: Option<PathBuf>,
        /// Also start its Planner (the same as `task plan` after it).
        #[arg(long)]
        plan: bool,
        /// Its task number, for a task that isn't in VivaOS (BUG-12; a bare 45 is TT-45).
        /// Left out: TT-<n>, or the work log's NV- id with the VivaOS adapter.
        #[arg(long, value_name = "NUMBER")]
        id: Option<String>,
    },
    /// Bring VivaOS cards onto To do by their codes (TK-0084,TK-0091): each one says
    /// imported, already on the board, or not found (PLAN-29, 29.2).
    Import {
        /// The VivaOS codes, comma separated (or several arguments).
        #[arg(required = true, value_delimiter = ',', num_args = 1..)]
        codes: Vec<String>,
        /// The VivaOS project they are in: a code can be in more than one project (left
        /// out, VivaOS's first match).
        #[arg(long, value_name = "NAME")]
        vivaos_project: Option<String>,
    },
    /// Where tasks are, across every project (the same as `tasktrail -f`, always as text):
    /// project, board, branch and merges. --project keeps the search to those projects
    /// (comma separated). Exit code 3 when some were not found, 2 for an unknown project.
    Find {
        /// The tasks, comma separated (or several arguments): TK-0084,TT-3.
        #[arg(required = true, value_delimiter = ',', num_args = 1..)]
        ids: Vec<String>,
    },
    /// The task's time (PLAN-29, 29.8): start, end, span, size, buffer, total, logged and
    /// what is left to log.
    Time {
        /// The task: its id (TT-3), code (TK-0084) or number (3).
        card: String,
    },
    /// Time the tracker took for the task, in minutes: it counts as logged, so it isn't
    /// logged again. The Commit & log skill runs it after logging the time it was given.
    Logged {
        /// The task: its id (TT-3), code (TK-0084) or number (3).
        card: String,
        /// Minutes logged.
        minutes: u32,
    },
    /// Change a task's title or story.
    Edit {
        /// The task: its id (TT-3) or number (3).
        card: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        story: Option<String>,
        /// Read the story from a file ("-" is standard input).
        #[arg(long, value_name = "FILE", conflicts_with = "story")]
        story_file: Option<PathBuf>,
        /// How big it is: S, M, L or XL.
        #[arg(long)]
        size: Option<String>,
    },
    /// Make a task a part of another, and say what has to be done before it.
    Link {
        /// The task: its id (TT-3) or number (3).
        card: String,
        /// The task it is a part of (or "none").
        #[arg(long, value_name = "CARD")]
        parent: Option<String>,
        /// The tasks to be done first, comma separated (or "none"). Shown on the board; it
        /// holds no agent back.
        #[arg(long, value_name = "CARDS", value_delimiter = ',')]
        needs: Vec<String>,
    },
    /// The changes an agent proposes on a task: list them, apply them or drop them.
    Changes {
        /// The task: its id (TT-3) or number (3) (default: the agent's own card).
        card: Option<String>,
        /// Apply these, by their numbers in the list, or "all".
        #[arg(long, value_name = "N,N|all", value_delimiter = ',')]
        apply: Vec<String>,
        /// Drop these, by their numbers in the list, or "all".
        #[arg(long, value_name = "N,N|all", value_delimiter = ',', conflicts_with = "apply")]
        drop: Vec<String>,
    },
    /// Archive finished tasks of a branch column.
    Archive {
        /// The tasks: ids (TT-3) or numbers (3).
        #[arg(required = true, num_args = 1..)]
        cards: Vec<String>,
    },
    /// Move a task to another board (the same as moving it in the app).
    ///
    /// A board is named by its name ("Review"), its id (review) or, for a branch column,
    /// the branch (develop). Moving into a branch column merges the task's work into that
    /// branch on this computer; nothing is pushed.
    Move {
        /// The task: its id (TT-3) or number (3).
        card: String,
        board: String,
        /// Place it at this position on the board (0 is the top).
        #[arg(long)]
        index: Option<u32>,
        /// When the task's branch holds other work too: bring the whole branch, or only
        /// the task's own commits.
        #[arg(long, value_enum)]
        merge: Option<MergeHow>,
        /// With --merge own: other tasks sharing the branch whose commits come along.
        #[arg(long = "with", value_name = "CARD")]
        with: Vec<String>,
        /// Go ahead although an agent is working on the task and would be stopped.
        #[arg(long)]
        yes: bool,
    },
    /// Start the Planner on a task: it writes the plan, and the task waits for approval.
    ///
    /// The Planner plans from the code, so a task with no worktree gets its branch and
    /// worktree first, on Planning: from --from, else the project's default source branch,
    /// else the one used last time, else the checkout's branch.
    Plan {
        /// The task: its id (TT-3) or number (3).
        card: String,
        /// The branch to start from.
        #[arg(long, value_name = "BRANCH")]
        from: Option<String>,
        /// Name the new branch yourself.
        #[arg(long, value_name = "NAME", conflicts_with = "existing")]
        branch: Option<String>,
        /// The branch prefix instead of last time's (for example fix).
        #[arg(long, conflicts_with = "existing")]
        prefix: Option<String>,
        /// Work on a branch that exists already instead of making one.
        #[arg(long, value_name = "BRANCH")]
        existing: Option<String>,
    },
    /// Approve the plan: the task goes to Work in Progress and the Worker starts in its
    /// worktree (made now, for a task planned without one).
    ///
    /// A branch made here starts from --from, else the project's default source branch,
    /// else the one used last time, and is named as the app names it (the project's
    /// pattern).
    Approve {
        /// The task: its id (TT-3) or number (3).
        card: String,
        /// The branch to start from.
        #[arg(long, value_name = "BRANCH")]
        from: Option<String>,
        /// Name the new branch yourself.
        #[arg(long, value_name = "NAME", conflicts_with = "existing")]
        branch: Option<String>,
        /// The branch prefix instead of last time's (for example fix).
        #[arg(long, conflicts_with = "existing")]
        prefix: Option<String>,
        /// Work on a branch that exists already instead of making one.
        #[arg(long, value_name = "BRANCH")]
        existing: Option<String>,
    },
    /// Start or resume one of the task's agents (the same as `c` in the app), or give the
    /// task to one of your card agents where it is (`@`): on To do, Ready to merge, your
    /// columns and branch columns.
    Agent {
        /// The task: its id (TT-3) or number (3).
        card: String,
        /// planner, worker, reviewer, or the name of one of your agents (Researcher and
        /// Helper are ready-made: giving one adds it to your agents).
        agent: String,
        /// For one of your agents: what it should do or know this time.
        #[arg(long)]
        note: Option<String>,
    },
    /// Switch one of the task's agents to another CLI and carry its work over (PLAN-30,
    /// 30.17a; the same as `O` on the board). A running agent switches between turns, or
    /// when its turn ends; --now cuts the turn off. Prints what it did.
    Switch {
        /// The task: its id (TT-3) or number (3).
        card: String,
        /// The CLI: claude, opencode or codex.
        cli: Cli,
        /// The agent: planner, worker, reviewer or one of yours (default: the running one,
        /// else the task's next one).
        #[arg(long)]
        role: Option<String>,
        /// The model (default: the CLI's model for that agent in the settings).
        #[arg(long)]
        model: Option<String>,
        /// Every agent of the task.
        #[arg(long, conflicts_with = "role")]
        all: bool,
        /// Switch at once, also in the middle of a turn (what it wrote stays).
        #[arg(long)]
        now: bool,
    },
    /// Run the project's checks (tests, lint) in the task's worktree and wait for them.
    Checks {
        /// The task: its id (TT-3) or number (3).
        card: String,
    },
    /// Start or stop the task's dev server.
    Dev {
        /// The task: its id (TT-3) or number (3).
        card: String,
        what: DevWhat,
    },
    /// Set how soon a task's Worker gets a free slot.
    Priority {
        /// The task: its id (TT-3) or number (3).
        card: String,
        level: PriorityArg,
    },
    /// Set how strictly a task's review is held.
    Gate {
        /// The task: its id (TT-3) or number (3).
        card: String,
        /// enforce: approved only when everything is tested and in order; warn: it moves on
        /// and the timeline says what was missing; project: as the project's setting.
        gate: GateArg,
    },
    /// List a task's review findings, or accept one as it is.
    Findings {
        /// The task: its id (TT-3) or number (3).
        card: String,
        /// Take this open finding (F2) as it is: it no longer blocks the approval.
        #[arg(long, value_name = "ID")]
        accept: Option<String>,
    },
    /// Set the branch a task is heading to (or "none").
    Target {
        /// The task: its id (TT-3) or number (3).
        card: String,
        branch: String,
    },
    /// Print an agent session's output (the latest by default).
    Log {
        /// The task: its id (TT-3) or number (3).
        card: String,
        /// The session number, as `task show` lists them.
        n: Option<u32>,
    },
    /// Wait until something is true of the task, then print it. Exits 2 on a timeout.
    Wait {
        /// The task: its id (TT-3) or number (3).
        card: String,
        /// plan-ready, idle (no agent is working on it), waiting (it needs you), or a
        /// board (for example review).
        #[arg(long, default_value = "idle")]
        until: String,
        /// Seconds to wait.
        #[arg(long, default_value_t = 600)]
        timeout: u64,
    },
    /// Delete a task and its history, with what it made (PLAN-32). With no part named, the
    /// project's defaults apply (Settings: "When a card is deleted"). A part that would
    /// lose work is kept unless --force is given, and the output says what was kept and why.
    Delete {
        /// The task: its id (TT-3) or number (3).
        card: String,
        /// Needed: there is no undo for the card itself.
        #[arg(long)]
        yes: bool,
        /// Its worktree folder (with its node_modules).
        #[arg(long)]
        worktree: bool,
        /// Its local branch, helper branches and port block (implies --worktree, as before).
        #[arg(long)]
        branch: bool,
        /// Its session history: TaskTrail's logs of its agent runs and the CLIs' own files.
        #[arg(long)]
        sessions: bool,
        /// Every part.
        #[arg(long)]
        all: bool,
        /// Also a part with unsaved work (uncommitted changes, commits only here): kept in a
        /// backup for 30 days first (`tasktrail deleted`).
        #[arg(long)]
        force: bool,
        /// Wait for the background job; exit 1 if a step failed.
        #[arg(long)]
        wait: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Cli {
    Claude,
    Opencode,
    Codex,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum MergeHow {
    /// The whole task branch, with any other work on it.
    Whole,
    /// Only the task's own commits.
    Own,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum DevWhat {
    Start,
    Stop,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum GateArg {
    Enforce,
    Warn,
    /// The project's setting again.
    Project,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum PriorityArg {
    Low,
    Normal,
    High,
}

pub fn run(args: TaskArgs) -> Result<()> {
    let TaskArgs { project, json, action } = args;
    if let TaskCmd::Find { ids } = action {
        // --project filters here instead of picking the one project (PLAN-29, 29.3a).
        return crate::find::run_plain(ids, project.into_iter().collect(), json);
    }
    // Adding a task needs no card of the board: the project's info is enough (PLAN-34
    // 34.3.4), so a run of adds doesn't send the whole board each time.
    let light = matches!(&action, TaskCmd::Add { id: None, plan: false, .. });
    crate::runtime()?.block_on(async move {
        let mut s = Session::open(project.as_deref(), json, light).await?;
        s.run(action).await
    })
}

/// An open project and its connection.
struct Session {
    c: Connected,
    view: ProjectView,
    project: String,
    json: bool,
}

impl Session {
    async fn open(project: Option<&str>, json: bool, light: bool) -> Result<Session> {
        let given = project.map(str::to_string).or_else(|| std::env::var("TASKTRAIL_PROJECT").ok()).filter(|p| !p.trim().is_empty());
        let path = match given {
            None => crate::project::cwd()?,
            Some(p) if std::path::Path::new(&p).is_dir() => p,
            Some(p) => project_path(&p).await?,
        };
        let (c, view) = if light { crate::project::find_at(path).await? } else { crate::project::open_at(path).await? };
        let project = view.meta.id.clone();
        Ok(Session { c, view, project, json })
    }

    /// The first message `pick` takes, or the daemon's error, or a timeout.
    async fn wait<T>(&mut self, secs: u64, what: &str, mut pick: impl FnMut(DaemonMsg) -> Option<T>) -> Result<T> {
        let deadline = Duration::from_secs(secs);
        tokio::time::timeout(deadline, async {
            while let Some(msg) = self.c.inbox.recv().await {
                if let DaemonMsg::Error { message } = msg {
                    bail!("{message}");
                }
                // An agent's: it waits for the user, and the agent goes on.
                if let DaemonMsg::Proposed { name, text, .. } = &msg {
                    if self.json {
                        println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "proposed": true, "id": name, "done": text }))?);
                    } else {
                        println!("{text}");
                    }
                    std::process::exit(0);
                }
                if let Some(t) = pick(msg) {
                    return Ok(t);
                }
            }
            bail!("the daemon closed the connection")
        })
        .await
        .with_context(|| format!("the daemon did not confirm {what} in {secs}s"))?
    }

    fn send(&self, msg: ClientMsg) {
        self.c.link.send(msg);
    }

    /// The board's cards, when the session was opened without them (`FindProject`).
    async fn ensure_cards(&mut self) -> Result<()> {
        if !self.view.cards.is_empty() {
            return Ok(());
        }
        self.send(ClientMsg::OpenProject { path: self.view.meta.repo_path.clone() });
        let view = self
            .wait(QUICK, "the board", |m| match m {
                DaemonMsg::ProjectOpened { project } => Some(project),
                _ => None,
            })
            .await?;
        self.view = view;
        Ok(())
    }

    fn card_id(&self, input: &str) -> Result<String> {
        // A card this agent proposed: the daemon knows it.
        let new = input.trim().to_lowercase();
        if new.strip_prefix("new-").is_some_and(|n| n.parse::<u32>().is_ok()) && own_card().is_some() {
            return Ok(new);
        }
        resolve_card(&self.view, input)
    }

    fn board_name(&self, id: &str) -> String {
        self.view.boards.iter().find(|b| b.id == id).map(|b| b.name.clone()).unwrap_or_else(|| id.to_string())
    }

    /// The card as the daemon has it now, with its story, plan and history.
    async fn fetch(&mut self, card: &str) -> Result<Detail> {
        self.send(ClientMsg::GetCard { project: self.project.clone(), card: card.to_string() });
        let id = card.to_string();
        self.wait(QUICK, "the task", move |m| match m {
            DaemonMsg::CardDetail { card, story, plan, timeline, .. } if card.id == id => Some(Detail { card, story, plan, timeline, urls: None }),
            _ => None,
        })
        .await
    }

    /// Where the card's app runs, checked now by the daemon (PLAN-29, 29.10).
    async fn urls(&mut self, card: &str) -> Option<tasktrail_core::urls::TaskUrls> {
        if !self.view.cards.iter().any(|c| c.id == card && c.workspace.is_some()) {
            return None;
        }
        self.send(ClientMsg::GetDevUrl { project: self.project.clone(), card: card.to_string() });
        let id = card.to_string();
        self.wait(QUICK, "the task's address", move |m| match m {
            DaemonMsg::DevUrl { card, urls, .. } if card == id => Some(urls),
            _ => None,
        })
        .await
        .ok()
        .flatten()
    }

    /// Prints the task as it is now (a line, or its JSON).
    async fn report(&mut self, card: &str, what: &str) -> Result<()> {
        let d = self.fetch(card).await?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "done": what, "task": self.card_json(&d.card) }))?);
        } else {
            println!("{what}");
            println!("  {}", self.line(&d.card));
        }
        Ok(())
    }

    async fn run(&mut self, action: TaskCmd) -> Result<()> {
        match action {
            TaskCmd::List { board } => {
                self.list(board.as_deref())?;
                // What this agent proposed is part of what there is, for it.
                match own_card() {
                    Some(own) if !self.json && board.is_none() => self.changes(&own, true).await,
                    _ => Ok(()),
                }
            }
            TaskCmd::Link { card, parent, needs } => {
                let id = self.card_id(&card)?;
                if parent.is_none() && needs.is_empty() {
                    bail!("nothing to link: give --parent or --needs");
                }
                let none = |s: &str| s.trim().eq_ignore_ascii_case("none");
                let parent = parent.map(|p| if none(&p) { Ok(String::new()) } else { self.card_id(&p) }).transpose()?;
                let needs = match needs.as_slice() {
                    [] => None,
                    [n] if none(n) => Some(vec![]),
                    list => Some(list.iter().map(|n| self.card_id(n)).collect::<Result<Vec<_>>>()?),
                };
                self.send(ClientMsg::LinkCard { project: self.project.clone(), card: id.clone(), parent, needs });
                self.confirm_card(&id, "the link").await?;
                self.report(&id, &format!("{id} linked.")).await
            }
            TaskCmd::Changes { card, apply, drop } => {
                let id = match card {
                    Some(c) => self.card_id(&c)?,
                    None => own_card().context("which task? give its id, as in `tasktrail task changes TT-3`")?,
                };
                if apply.is_empty() && drop.is_empty() {
                    return self.changes(&id, false).await;
                }
                let list = self.get_changes(&id).await?;
                let given = if apply.is_empty() { &drop } else { &apply };
                let mut ids = vec![];
                for g in given {
                    if g.eq_ignore_ascii_case("all") {
                        ids = list.iter().map(|c| c.id).collect();
                        break;
                    }
                    let n: u32 = g.trim().parse().with_context(|| format!("'{g}' is no number of the list"))?;
                    if !list.iter().any(|c| c.id == n) {
                        bail!("there is no change {n} on {id}: `tasktrail task changes {id}` lists them");
                    }
                    ids.push(n);
                }
                if ids.is_empty() {
                    bail!("{id} has no proposed changes");
                }
                let (project, card) = (self.project.clone(), id.clone());
                let count = ids.len();
                self.send(if apply.is_empty() { ClientMsg::DropChanges { project, card, ids } } else { ClientMsg::ApplyChanges { project, card, ids } });
                let mut said = format!("{count} dropped.");
                let left = self.wait(SLOW, "the changes", |m| match m {
                    DaemonMsg::Notice { text } => {
                        said = text;
                        None
                    }
                    DaemonMsg::Changes { list, .. } => Some(list),
                    _ => None,
                }).await?;
                let failed = left.iter().any(|c| c.problem.is_some());
                let mut text = said;
                for c in &left {
                    text.push_str(&format!("\n  {}", change_line(c)));
                }
                self.say(json!({ "ok": !failed, "left": left }), &text)?;
                if failed && !apply.is_empty() {
                    std::process::exit(1);
                }
                Ok(())
            }
            TaskCmd::Archive { cards } => {
                let ids = cards.iter().map(|c| self.card_id(c)).collect::<Result<Vec<_>>>()?;
                self.send(ClientMsg::ArchiveCards { project: self.project.clone(), cards: ids.clone() });
                let mut left = ids.clone();
                let done = self.wait(QUICK, "the archiving", move |m| match m {
                    DaemonMsg::CardRemoved { card, .. } => {
                        left.retain(|c| *c != card);
                        left.is_empty().then(|| "archived".to_string())
                    }
                    // It names the ones that stay, and why.
                    DaemonMsg::Notice { text } => Some(text),
                    _ => None,
                }).await?;
                let text = if done == "archived" { format!("{} archived.", ids.join(", ")) } else { done };
                self.say(json!({ "ok": true, "done": text }), &text)
            }
            TaskCmd::Show { card } => {
                let id = self.card_id(&card)?;
                let mut d = self.fetch(&id).await?;
                d.urls = self.urls(&id).await;
                self.show(&d)
            }
            TaskCmd::Add { title, story, story_file, plan, id } => self.add(title, read_story(story, story_file)?, plan, id).await,
            TaskCmd::Import { codes, vivaos_project } => self.import(&codes, vivaos_project.as_deref()).await,
            TaskCmd::Find { .. } => unreachable!("find runs before a project is opened"),
            TaskCmd::Time { card } => {
                let id = self.card_id(&card)?;
                self.time(&id)
            }
            TaskCmd::Logged { card, minutes } => {
                let id = self.card_id(&card)?;
                if minutes == 0 {
                    bail!("give the minutes logged, more than 0");
                }
                self.send(ClientMsg::AddLogged { project: self.project.clone(), card: id.clone(), minutes });
                self.confirm_card(&id, "the logged time").await?;
                self.report(&id, &format!("{} logged on {id}.", tasktrail_core::tasktime::span_text(u64::from(minutes) * 60))).await
            }
            TaskCmd::Edit { card, title, story, story_file, size } => {
                let id = self.card_id(&card)?;
                let story = read_story(story, story_file)?;
                if title.is_none() && story.is_none() && size.is_none() {
                    bail!("nothing to change: give --title, --story, --story-file or --size");
                }
                if let Some(size) = size {
                    if title.is_some() || story.is_some() {
                        bail!("--size goes on its own: run the command once for it, and once for the title or story");
                    }
                    let size = tasktrail_core::tasktime::TaskSize::parse(&size).with_context(|| format!("unknown size '{size}' (S, M, L, XL)"))?;
                    self.send(ClientMsg::SetCardSize { project: self.project.clone(), card: id.clone(), size: Some(size) });
                    self.confirm_card(&id, "the size").await?;
                    return self.report(&id, &format!("{id} is {}.", size.label())).await;
                }
                self.send(ClientMsg::UpdateCard { project: self.project.clone(), card: id.clone(), title, story });
                self.confirm_card(&id, "the change").await?;
                self.report(&id, &format!("{id} updated.")).await
            }
            TaskCmd::Move { card, board, index, merge, with, yes } => self.move_card(&card, &board, index, merge, &with, yes).await,
            TaskCmd::Plan { card, from, branch, prefix, existing } => self.plan(&card, from, branch, prefix, existing).await,
            TaskCmd::Approve { card, from, branch, prefix, existing } => self.approve(&card, from, branch, prefix, existing).await,
            TaskCmd::Agent { card, agent, note } => {
                let id = self.card_id(&card)?;
                let role = AgentRole::custom(&agent);
                // On its own column it is started like the built-in ones.
                let home = self.fetch(&id).await?.card.home_board;
                let own = !role.is_custom() || self.view.boards.iter().any(|b| b.id == home && b.agent() == Some(role));
                if own {
                    if note.is_some() {
                        bail!("--note is for one of your agents on a board without an agent; the {} reads the task's instruction (`p` in the app)", role.name());
                    }
                    return self.start_agent(&id, role).await;
                }
                let note = note.unwrap_or_default();
                self.start_with(&id, role, ClientMsg::GiveAgent { project: self.project.clone(), card: id.clone(), agent, note, cols: 120, rows: 30 }).await
            }
            TaskCmd::Switch { card, cli, role, model, all, now } => {
                let id = self.card_id(&card)?;
                let provider = match cli {
                    Cli::Claude => tasktrail_proto::Provider::Claude,
                    Cli::Opencode => tasktrail_proto::Provider::Opencode,
                    Cli::Codex => tasktrail_proto::Provider::Codex,
                };
                let role = role.map(|r| AgentRole::custom(&r));
                self.send(ClientMsg::SwitchAgent { project: self.project.clone(), card: id.clone(), role, all, provider, model, now });
                let wanted = id.clone();
                let text = self.wait(QUICK, "the switch", move |m| match m {
                    DaemonMsg::Switched { card, text, .. } if card == wanted => Some(text),
                    _ => None,
                }).await?;
                if self.json {
                    println!("{}", serde_json::to_string_pretty(&json!({ "ok": true, "done": text }))?);
                } else {
                    println!("{text}");
                }
                Ok(())
            }
            TaskCmd::Checks { card } => self.checks(&card).await,
            TaskCmd::Dev { card, what } => self.dev(&card, what).await,
            TaskCmd::Gate { card, gate } => {
                // The Reviewer doesn't choose how strictly it is held.
                if std::env::var("TASKTRAIL_CARD").is_ok_and(|c| !c.is_empty()) {
                    bail!("only the user changes a task's review gate");
                }
                let id = self.card_id(&card)?;
                let gate = match gate {
                    GateArg::Enforce => Some(ReviewGate::Enforce),
                    GateArg::Warn => Some(ReviewGate::Warn),
                    GateArg::Project => None,
                };
                self.send(ClientMsg::SetCardGate { project: self.project.clone(), card: id.clone(), gate });
                self.confirm_card(&id, "the review gate").await?;
                let label = tasktrail_core::review::gate_label(gate, self.view.meta.settings.review_gate);
                self.report(&id, &format!("{id}'s review gate: {label}.")).await
            }
            TaskCmd::Findings { card, accept } => {
                let id = self.card_id(&card)?;
                let Some(finding) = accept else { return self.findings(&id) };
                if std::env::var("TASKTRAIL_CARD").is_ok_and(|c| !c.is_empty()) {
                    bail!("only the user accepts a finding");
                }
                self.send(ClientMsg::AcceptFinding { project: self.project.clone(), card: id.clone(), id: finding.clone() });
                self.confirm_card(&id, "the finding").await?;
                self.report(&id, &format!("{id}: {} is accepted as it is.", finding.trim().to_uppercase())).await
            }
            TaskCmd::Priority { card, level } => {
                let id = self.card_id(&card)?;
                let priority = match level {
                    PriorityArg::Low => Priority::Low,
                    PriorityArg::Normal => Priority::Normal,
                    PriorityArg::High => Priority::High,
                };
                self.send(ClientMsg::SetCardPriority { project: self.project.clone(), card: id.clone(), priority });
                self.confirm_card(&id, "the priority").await?;
                self.report(&id, &format!("{id} has {} priority.", priority.label())).await
            }
            TaskCmd::Target { card, branch } => {
                let id = self.card_id(&card)?;
                let target = (!branch.eq_ignore_ascii_case("none")).then(|| branch.clone());
                self.send(ClientMsg::SetCardTarget { project: self.project.clone(), card: id.clone(), target: target.clone() });
                self.confirm_card(&id, "the target").await?;
                let said = match target {
                    Some(t) => format!("{id} is heading to {t}."),
                    None => format!("{id} is heading nowhere in particular."),
                };
                self.report(&id, &said).await
            }
            TaskCmd::Log { card, n } => self.log(&card, n).await,
            TaskCmd::Wait { card, until, timeout } => self.until(&card, &until, timeout).await,
            TaskCmd::Delete { card, yes, worktree, branch, sessions, all, force, wait } => {
                let id = self.card_id(&card)?;
                if !yes {
                    bail!("deleting {id} can't be undone: add --yes to do it");
                }
                // Only proposed yet: there is nothing to check.
                if id.starts_with("new-") {
                    self.send(ClientMsg::DeleteCard { project: self.project.clone(), card: id.clone(), parts: Default::default() });
                    return self.wait(QUICK, "the delete", |_| None).await;
                }
                let d = self.view.meta.settings.delete;
                let named = worktree || branch || sessions;
                let mut parts = if all {
                    tasktrail_proto::DeleteParts::all()
                } else if named {
                    tasktrail_proto::DeleteParts { worktree: worktree || branch, branch, sessions, ..Default::default() }
                } else {
                    tasktrail_proto::DeleteParts { worktree: d.worktree, branch: d.branch, sessions: d.sessions, ..Default::default() }
                };
                // The same checks as the dialog: what would be kept, and why.
                self.send(ClientMsg::DeletePreview { project: self.project.clone(), card: id.clone() });
                let want = id.clone();
                let preview = self.wait(QUICK, "the delete's checks", move |m| match m {
                    DaemonMsg::DeletePreview { card, preview, .. } if card == want => Some(preview),
                    _ => None,
                }).await?;
                let mut kept: Vec<(&str, String)> = Vec::new();
                for (name, on, part) in [("worktree", parts.worktree, &preview.worktree), ("branch", parts.branch, &preview.branch), ("sessions", parts.sessions, &preview.sessions)] {
                    if !on || !part.present {
                        continue;
                    }
                    if !part.can {
                        kept.push((name, part.reason.clone().unwrap_or_else(|| "kept".into())));
                    } else if let Some(w) = &part.warning {
                        if !force {
                            kept.push((name, format!("kept: {w} (--force deletes it after a backup)")));
                        }
                    }
                }
                if force {
                    parts.force_worktree = parts.worktree && preview.worktree.warning.is_some();
                    parts.force_branch = parts.branch && preview.branch.warning.is_some();
                }
                self.send(ClientMsg::DeleteCard { project: self.project.clone(), card: id.clone(), parts });
                let gone = id.clone();
                self.wait(QUICK, "the delete", move |m| matches!(m, DaemonMsg::CardRemoved { card, .. } if card == gone).then_some(())).await?;
                let mut text = format!("{id} deleted.");
                for (name, why) in &kept {
                    text.push_str(&format!("\n  {name}: {why}"));
                }
                let mut value = json!({ "ok": true, "done": format!("{id} deleted"), "kept": kept.iter().map(|(n, w)| json!({ "part": n, "why": w })).collect::<Vec<_>>() });
                if wait {
                    // Asked again each second: a tool connection gets the list only when it asks.
                    let start = std::time::Instant::now();
                    let job = loop {
                        self.send(ClientMsg::GetJobs);
                        let want = id.clone();
                        let found = self
                            .wait(QUICK, "the background jobs", move |m| match m {
                                DaemonMsg::Jobs { jobs } => Some(jobs.into_iter().find(|j| j.card == want && j.kind == tasktrail_proto::JobKind::DeleteCard && matches!(j.state, tasktrail_proto::JobState::Done | tasktrail_proto::JobState::Failed))),
                                _ => None,
                            })
                            .await?;
                        if let Some(j) = found {
                            break j;
                        }
                        if start.elapsed() > Duration::from_secs(SLOW) {
                            bail!("the background job for {id} didn't finish in {SLOW}s: `tasktrail jobs` shows where it is");
                        }
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    };
                    let summary = job.summary();
                    if !summary.is_empty() {
                        text.push_str(&format!("\n  {summary}"));
                    }
                    let failed = job.state == tasktrail_proto::JobState::Failed;
                    if failed {
                        for st in &job.steps {
                            if let tasktrail_proto::StepState::Failed { error, holder, next } = &st.state {
                                text.push_str(&format!("\n  {} failed: {}{}. {next}", st.label, error, holder.as_ref().map(|h| format!(" ({h})")).unwrap_or_default()));
                            }
                        }
                    }
                    value["job"] = serde_json::to_value(&job)?;
                    self.say(value, &text)?;
                    if failed {
                        std::process::exit(1);
                    }
                    return Ok(());
                }
                self.say(value, &text)
            }
        }
    }

    /// Prints text, or the JSON when asked for.
    fn say(&self, value: Value, text: &str) -> Result<()> {
        if self.json {
            println!("{}", serde_json::to_string_pretty(&value)?);
        } else {
            println!("{text}");
        }
        Ok(())
    }

    async fn get_changes(&mut self, card: &str) -> Result<Vec<tasktrail_proto::Change>> {
        self.send(ClientMsg::GetChanges { project: self.project.clone(), card: card.to_string() });
        let id = card.to_string();
        self.wait(QUICK, "the proposed changes", move |m| match m {
            DaemonMsg::Changes { card, list, .. } if card == id => Some(list),
            _ => None,
        })
        .await
    }

    /// `quiet`: says nothing when there are none.
    async fn changes(&mut self, card: &str, quiet: bool) -> Result<()> {
        let list = self.get_changes(card).await?;
        if self.json {
            println!("{}", serde_json::to_string_pretty(&list)?);
            return Ok(());
        }
        if list.is_empty() {
            if !quiet {
                println!("{card} has no proposed changes.");
            }
            return Ok(());
        }
        println!("\nProposed on {card}, waiting for the user ({})", list.len());
        for c in &list {
            println!("  {}", change_line(c));
        }
        Ok(())
    }

    // --- reading -------------------------------------------------------------------------

    fn list(&self, only: Option<&str>) -> Result<()> {
        let only = only.map(|b| resolve_board(&self.view, b)).transpose()?.map(|b| b.id.clone());
        let boards: Vec<&Board> = self.view.boards.iter().filter(|b| only.as_ref().is_none_or(|o| *o == b.id)).collect();
        let cards_of = |b: &Board| -> Vec<&CardMeta> { b.card_ids.iter().filter_map(|id| self.view.cards.iter().find(|c| c.id == *id)).collect() };
        if self.json {
            let out: Vec<Value> = boards.iter().flat_map(|b| cards_of(b)).map(|c| self.card_json(c)).collect();
            println!("{}", serde_json::to_string_pretty(&out)?);
            return Ok(());
        }
        let total: usize = boards.iter().map(|b| b.card_ids.len()).sum();
        println!("{} · {total} task{}", self.view.meta.name, if total == 1 { "" } else { "s" });
        for b in boards {
            let cards = cards_of(b);
            println!("\n{} ({}) [{}]", b.name, cards.len(), b.id);
            for c in cards {
                println!("  {}", self.line(c));
            }
        }
        Ok(())
    }

    fn show(&self, d: &Detail) -> Result<()> {
        let c = &d.card;
        if self.json {
            let mut v = self.card_json(c);
            if let Some(u) = &d.urls {
                v["url"] = json!(u.open_url());
                v["dev"] = json!(u);
            }
            v["story"] = json!(d.story);
            v["plan"] = json!(d.plan);
            v["timeline"] = json!(d.timeline.iter().map(|t| json!({ "at": t.at, "kind": t.kind, "detail": t.detail })).collect::<Vec<_>>());
            v["sessions"] = json!(c.sessions.iter().map(|s| json!({ "n": s.n, "role": s.role.key(), "model": s.model, "started_at": s.started_at, "ended_at": s.ended_at })).collect::<Vec<_>>());
            println!("{}", serde_json::to_string_pretty(&v)?);
            return Ok(());
        }
        println!("{} {}", c.code(), c.title);
        println!("board     {} [{}]", self.board_name(&c.home_board), c.home_board);
        if let Some(w) = &c.waits {
            println!("waiting   {w}");
        }
        if c.priority != Priority::Normal {
            println!("priority  {}", c.priority.label());
        }
        if !c.open_findings.is_empty() {
            println!("findings  {} open", c.open_findings.join(", "));
        }
        println!("gate      {}", tasktrail_core::review::gate_label(c.review_gate, self.view.meta.settings.review_gate));
        if let Some(t) = &c.target {
            println!("heading   {t}");
        }
        let is_done = |id: &str| self.is_done(id);
        if let Some(l) = tasktrail_core::cardwork::links_line(c, is_done) {
            println!("links     {l}");
        }
        if let Some(p) = &c.parent {
            println!("part of   {}", self.view.cards.iter().find(|c| c.id == *p).map_or(p.clone(), |c| format!("{} {}", c.code(), c.title)));
        }
        if c.changes > 0 {
            println!("proposed  {} change{} to look at: `tasktrail task changes {}`", c.changes, if c.changes == 1 { "" } else { "s" }, c.code());
        }
        if let Some(w) = &c.workspace {
            println!("branch    {}", w.branch);
            println!("worktree  {}", w.worktree);
            if let Some(e) = tasktrail_core::tasktime::editor_note(c) {
                println!("editor    {e}");
            }
            match &d.urls {
                Some(u) => u.lines().iter().for_each(|l| println!("dev       {l}")),
                None => {
                    if let Some(u) = w.url() {
                        println!("dev url   {u}");
                    }
                }
            }
        }
        for a in &c.agents {
            println!("{:<9} {} · {}", a.role.name().to_lowercase(), status_label(&a.status), if a.model.is_empty() { "default model" } else { &a.model });
        }
        if let Some(k) = &c.checks {
            println!("checks    {}", checks_label(k));
        }
        for (label, value) in self.time_lines(c) {
            println!("{:<9} {value}", if label.is_empty() { "time".to_string() } else { label.to_lowercase() });
        }
        for p in &c.placements {
            println!("merge     {}: {}", p.branch, placement_label(&p.state));
        }
        for s in &c.sessions {
            println!("session   {} {} · {}", s.n, s.role.key(), if s.ended_at.is_some() { "ended" } else { "running" });
        }
        println!("\nStory\n{}", if d.story.trim().is_empty() { "(none)" } else { d.story.trim() });
        if let Some(p) = d.plan.as_deref().filter(|p| !p.trim().is_empty()) {
            println!("\nPlan\n{}", p.trim());
        }
        if !d.timeline.is_empty() {
            println!("\nHistory");
            for t in d.timeline.iter().rev().take(10).rev() {
                println!("  {:<10} {}: {}", ago(t.at), t.kind, t.detail);
            }
        }
        Ok(())
    }

    /// Whether a linked card is done: on a branch column, or archived.
    fn is_done(&self, id: &str) -> bool {
        let home = self.view.cards.iter().find(|c| c.id == id).map(|c| c.home_board.as_str());
        home.is_none_or(|h| self.view.boards.iter().any(|b| b.id == h && matches!(b.kind, BoardKind::Destination { .. })))
    }

    /// The time panel's lines for a card (29.8).
    fn time_lines(&self, c: &CardMeta) -> Vec<(&'static str, String)> {
        let cards: std::collections::HashMap<String, CardMeta> = self.view.cards.iter().map(|c| (c.id.clone(), c.clone())).collect();
        let notes = tasktrail_core::tasktime::time_notes(c, &cards);
        tasktrail_core::tasktime::panel_lines(c, &self.view.meta.settings.worklog.buffer, tasktrail_core::model::now(), &notes)
    }

    /// `task time`.
    fn time(&self, id: &str) -> Result<()> {
        let c = self.view.cards.iter().find(|c| c.id == id).with_context(|| format!("no task {id}"))?;
        let table = &self.view.meta.settings.worklog.buffer;
        if self.json {
            let t = tasktrail_core::tasktime::TaskTime::of(c, table, tasktrail_core::model::now());
            println!("{}", serde_json::to_string_pretty(&json!({ "id": c.id, "code": c.code(), "time": t, "size": c.size, "logs": c.tracker.is_some() && c.cloned_from.is_none() }))?);
            return Ok(());
        }
        println!("{} {}", c.code(), c.title);
        for (label, value) in self.time_lines(c) {
            println!("  {label:<8}  {value}");
        }
        Ok(())
    }

    fn card_json(&self, c: &CardMeta) -> Value {
        let ws = c.workspace.as_ref();
        json!({
            "id": c.id,
            "code": c.code(),
            "title": c.title,
            "board": { "id": c.home_board, "name": self.board_name(&c.home_board) },
            "stage": format!("{:?}", c.stage).to_lowercase(),
            "waits": c.waits,
            "parent": c.parent,
            "parts": c.parts,
            "needs": c.needs,
            "proposed": c.changes,
            "plan_ready": plan_ready(c),
            "priority": c.priority.label(),
            "open_findings": c.open_findings,
            "review_gate": tasktrail_core::review::gate_of(c, self.view.meta.settings.review_gate).label(),
            "target": c.target,
            "branch": ws.map(|w| w.branch.clone()),
            "worktree": ws.map(|w| w.worktree.clone()),
            "port": ws.and_then(|w| w.port),
            "url": ws.and_then(|w| w.url()),
            "agents": c.agents.iter().map(|a| json!({ "role": a.role.key(), "status": status_label(&a.status), "model": a.model })).collect::<Vec<_>>(),
            "checks": c.checks.as_ref().map(|k| json!({ "state": format!("{:?}", k.state).to_lowercase(), "files": k.files, "added": k.added, "removed": k.removed, "summary": k.summary })),
            "merges": c.placements.iter().map(|p| json!({ "branch": p.branch, "state": placement_label(&p.state) })).collect::<Vec<_>>(),
            "editor": c.editor.as_ref().map(|e| json!({ "editor": e.editor, "since": e.since, "windows": e.windows })),
            "time": tasktrail_core::tasktime::TaskTime::of(c, &self.view.meta.settings.worklog.buffer, tasktrail_core::model::now()),
        })
    }

    /// One line for a task: its code, title, and what matters about it now.
    fn line(&self, c: &CardMeta) -> String {
        format!("{:<8} {}{}", c.code(), c.title, note(c).map(|n| format!("  · {n}")).unwrap_or_default())
    }

    // --- changing ------------------------------------------------------------------------

    /// The daemon says the card changed (after an edit that sends nothing else).
    async fn confirm_card(&mut self, id: &str, what: &str) -> Result<()> {
        let id = id.to_string();
        self.wait(QUICK, what, move |m| matches!(m, DaemonMsg::CardChanged { card, .. } if card.id == id).then_some(())).await
    }

    /// `task findings`: every finding of the card, from its folder.
    fn findings(&self, id: &str) -> Result<()> {
        let dir = tasktrail_core::store::Store::open_default().card_dir(&self.project, id);
        let sent_back = self.view.cards.iter().any(|c| c.id == id && c.review_rounds > 0);
        let ledger = tasktrail_core::findings::Ledger::read(&dir, sent_back)?;
        if self.json {
            let list: Vec<Value> = ledger.findings.iter().map(|t| json!({ "id": t.finding.id, "state": t.state, "severity": t.finding.severity, "by": t.by, "round": t.round, "file": t.finding.file, "line": t.finding.line, "problem": t.finding.problem, "fix": t.finding.fix })).collect();
            println!("{}", serde_json::to_string_pretty(&list)?);
            return Ok(());
        }
        if ledger.findings.is_empty() {
            println!("{id} has no findings.");
        }
        for t in &ledger.findings {
            let severity = if t.finding.blocking() { "blocking" } else { "minor" };
            println!("{:<4} {:<15} {severity:<8}  {} (round {}, {})", t.finding.id, t.state.label(), tasktrail_core::findings::short(&t.finding.problem), t.round, t.by);
        }
        Ok(())
    }

    /// `task import`: the cards land (or fail) one by one; all are said at the end.
    async fn import(&mut self, codes: &[String], in_project: Option<&str>) -> Result<()> {
        let in_project = in_project.map(str::trim).filter(|p| !p.is_empty()).unwrap_or_default().to_string();
        if self.view.meta.settings.adapter != tasktrail_proto::Adapter::Vivaos {
            bail!("this project doesn't use the VivaOS adapter (tasktrail config, or s → Settings → adapter)");
        }
        let joined = codes.join(",");
        let Some(codes) = tasktrail_proto::tracker_codes(&joined) else {
            bail!("give VivaOS codes, like TK-0084,TK-0091 (to search by title, press i on the board)");
        };
        // (code, outcome, title)
        let mut done: Vec<(String, &'static str, String)> = Vec::new();
        let mut wanted = Vec::new();
        for code in codes {
            match self.view.cards.iter().find(|c| c.is_tracker_item(&code, &in_project, None)) {
                Some(c) => done.push((code, "already on the board", c.title.clone())),
                None => wanted.push(code),
            }
        }
        if !wanted.is_empty() {
            let items = wanted.iter().map(|c| tasktrail_proto::TrackerRef { code: c.clone(), project: in_project.clone(), id: String::new() }).collect();
            self.send(ClientMsg::FetchCards { project: self.project.clone(), items });
            let mut left = wanted.clone();
            let (mut landed, mut gone) = (Vec::new(), Vec::new());
            let secs = SLOW.max(120 * wanted.len().div_ceil(FETCH_RUN) as u64);
            self.wait(secs, "the import", |m| {
                match m {
                    DaemonMsg::CardChanged { card, .. } => {
                        if let Some(i) = left.iter().position(|c| card.is_tracker_item(c, &in_project, None)) {
                            landed.push((left.remove(i), card.title.clone()));
                        }
                    }
                    DaemonMsg::FetchFailed { code, message, .. } => {
                        if let Some(i) = left.iter().position(|c| *c == code) {
                            gone.push((left.remove(i), message));
                        }
                    }
                    _ => {}
                }
                left.is_empty().then_some(())
            })
            .await?;
            for code in &wanted {
                if let Some((_, title)) = landed.iter().find(|(c, _)| c == code) {
                    done.push((code.clone(), "imported", title.clone()));
                } else if let Some((_, why)) = gone.iter().find(|(c, _)| c == code) {
                    let what = if why.contains("not in VivaOS") { "not found in VivaOS" } else if why.contains("already on the board") { "already on the board" } else { "failed" };
                    done.push((code.clone(), what, if what == "failed" { why.clone() } else { String::new() }));
                }
            }
        }
        if self.json {
            let list: Vec<Value> = done.iter().map(|(c, what, t)| json!({ "code": c, "result": what, "title": t })).collect();
            println!("{}", serde_json::to_string_pretty(&list)?);
        } else {
            for (code, what, title) in &done {
                let tail = if title.is_empty() { String::new() } else { format!(": {title}") };
                println!("{code:<9} {what}{tail}");
            }
        }
        if done.iter().any(|(_, what, _)| *what != "imported" && *what != "already on the board") {
            std::process::exit(3);
        }
        Ok(())
    }

    async fn add(&mut self, title: String, story: Option<String>, plan: bool, id: Option<String>) -> Result<()> {
        if title.trim().is_empty() {
            bail!("a task needs a title");
        }
        // The same checks as the new-task dialog (PLAN-29, 29.3b).
        let id = match id.as_deref().map(tasktrail_core::model::typed_task_id).transpose().map_err(anyhow::Error::msg)? {
            Some(Some(id)) => Some(id),
            _ => None,
        };
        if let Some(id) = &id {
            if let Some(c) = self.view.cards.iter().find(|c| c.tags().contains(id)) {
                bail!("{id} is already on the board ({})", c.title);
            }
            if self.view.meta.settings.adapter == tasktrail_proto::Adapter::Vivaos && tasktrail_proto::is_tracker_code(id) && !self.json {
                eprintln!("note: {id} looks like a VivaOS code; it is made as a local task. If it is in VivaOS, `tasktrail task import {id}` brings its story and status.");
            }
        }
        let made = if self.view.meta.settings.adapter == tasktrail_proto::Adapter::Vivaos {
            // A VivaOS task gets its id from vivasync: the new card is the one not seen before.
            self.ensure_cards().await?;
            let known: Vec<String> = self.view.cards.iter().map(|c| c.id.clone()).collect();
            self.send(ClientMsg::CreateCard { project: self.project.clone(), title: title.clone(), story: story.unwrap_or_default(), request: None, id });
            self.wait(QUICK, "the new task", move |m| match m {
                DaemonMsg::CardChanged { card, .. } if !known.contains(&card.id) => Some(card),
                _ => None,
            })
            .await?
        } else {
            // The daemon echoes this id with the new card's (the board's cards aren't needed).
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
            let request = format!("cli-{}-{nanos}", std::process::id());
            self.send(ClientMsg::CreateCard { project: self.project.clone(), title: title.clone(), story: story.unwrap_or_default(), request: Some(request.clone()), id });
            let new_id = self
                .wait(QUICK, "the new task", move |m| match m {
                    DaemonMsg::CardCreated { request: r, card, .. } if r == request => Some(card),
                    _ => None,
                })
                .await?;
            self.fetch(&new_id).await?.card
        };
        if plan {
            // Say the new task first; the Planner's own message follows.
            if !self.json {
                println!("{} added: {}", made.code(), made.title);
            }
            return self.start_agent(&made.id, AgentRole::Planner).await;
        }
        let id = made.id.clone();
        self.report(&id, &format!("{} added to {}.", made.code(), self.board_name(&made.home_board))).await
    }

    async fn move_card(&mut self, card: &str, board: &str, index: Option<u32>, merge: Option<MergeHow>, with: &[String], yes: bool) -> Result<()> {
        let id = self.card_id(card)?;
        let to = resolve_board(&self.view, board)?.clone();
        let d = self.fetch(&id).await?;
        let c = d.card;
        let name = c.code().to_string();
        let leaving = c.home_board != to.id;
        // What the app asks first, or will not do.
        if leaving && to.branch_need() == tasktrail_proto::BranchNeed::Required && c.workspace.is_none() && c.parts.is_empty() {
            bail!("{name} has no branch yet: `tasktrail task approve {name}` makes it and starts the Worker (it also moves the card)");
        }
        if leaving {
            if let Some(role) = self.view.boards.iter().find(|b| b.id == c.home_board).and_then(|b| b.agent()) {
                if c.agent(role).is_some_and(|a| a.status == AgentStatus::Working) && !yes {
                    bail!("the {} is working on {name}: moving it stops the {}. Add --yes to do it", role.name(), role.name());
                }
            }
        }
        // Its parts go along: their agents stop too.
        let mut todo = tasktrail_core::cardwork::parts_to_move(&self.view.boards, &c, &to.id, |id| self.view.cards.iter().find(|c| c.id == id));
        let goes = !todo.is_empty();
        while let Some(part) = todo.pop().filter(|_| !yes) {
            let Some(p) = self.view.cards.iter().find(|c| c.id == part) else { continue };
            if let Some(role) = self.view.boards.iter().find(|b| b.id == p.home_board).and_then(|b| b.agent()) {
                if p.agent(role).is_some_and(|a| a.status == AgentStatus::Working) {
                    bail!("{} is a part of {name} and moves with it, but the {} is working on it: moving it stops the {}. Add --yes to do it", p.code(), role.name(), role.name());
                }
            }
            todo.extend(tasktrail_core::cardwork::parts_to_move(&self.view.boards, p, &to.id, |id| self.view.cards.iter().find(|c| c.id == id)));
        }
        if goes && matches!(to.kind, BoardKind::Destination { .. }) && c.workspace.is_none() {
            bail!("{name} has no branch of its own: merge its parts into {}, and it moves there with the last one", to.name);
        }
        let into = matches!(to.kind, BoardKind::Destination { .. }) && leaving && !(c.workspace.is_none() && !c.parts.is_empty());
        let msg = match (into, merge) {
            (true, Some(how)) => {
                let with = with.iter().map(|w| self.card_id(w)).collect::<Result<Vec<_>>>()?;
                let mode = if matches!(how, MergeHow::Whole) { MergeMode::Whole } else { MergeMode::OwnCommits };
                ClientMsg::MergeCard { project: self.project.clone(), card: id.clone(), board: to.id.clone(), mode, with }
            }
            _ => ClientMsg::MoveCard { project: self.project.clone(), card: id.clone(), board: to.id.clone(), index },
        };
        self.send(msg);
        if into {
            return self.merging(&id, &to).await;
        }
        let (wanted, home) = (id.clone(), to.id.clone());
        // A move shows as the card changing; a reorder on its own board only as the boards.
        self.wait(QUICK, "the move", move |m| match m {
            DaemonMsg::CardChanged { card, .. } if card.id == wanted && card.home_board == home => Some(()),
            DaemonMsg::BoardsChanged { boards, .. } if boards.iter().any(|b| b.id == home && b.card_ids.contains(&wanted)) => Some(()),
            _ => None,
        })
        .await?;
        let mut said = format!("{name} moved to {}.", to.name);
        if matches!(to.kind, BoardKind::Planning) && leaving {
            said.push_str(&format!(" The Planner has not started: `tasktrail task plan {name}` starts it."));
        }
        self.report(&id, &said).await
    }

    /// A move into a branch column: the merge runs; its result is the placement.
    async fn merging(&mut self, id: &str, to: &Board) -> Result<()> {
        let BoardKind::Destination { branch, .. } = &to.kind else { return Ok(()) };
        let (wanted, into) = (id.to_string(), branch.clone());
        enum Step {
            Choice(DaemonMsg),
            Done,
        }
        let step = self
            .wait(SLOW, "the merge", {
                let wanted = wanted.clone();
                move |m| match m {
                    DaemonMsg::MergeChoice { ref card, .. } if *card == wanted => Some(Step::Choice(m)),
                    DaemonMsg::MergeDone { card, .. } if card == wanted => Some(Step::Done),
                    _ => None,
                }
            })
            .await?;
        if let Step::Choice(DaemonMsg::MergeChoice { own, other, sharing, .. }) = step {
            let list = |v: &[tasktrail_proto::CommitLine]| v.iter().take(8).map(|c| format!("    {} {}", &c.hash[..c.hash.len().min(8)], c.subject)).collect::<Vec<_>>().join("\n");
            let mut text = format!(
                "merging {id} into {into} would bring more than its own work.\n  its own commits ({}):\n{}\n  other commits on the branch ({}):\n{}",
                own.len(),
                list(&own),
                other.len(),
                list(&other)
            );
            if !sharing.is_empty() {
                text.push_str(&format!("\n  tasks sharing the branch: {}", sharing.iter().map(|s| s.code.clone()).collect::<Vec<_>>().join(", ")));
            }
            text.push_str(&format!("\nrun it again with --merge whole (the whole branch) or --merge own (only its own commits; --with <task> adds a sharing task's)."));
            bail!("{text}");
        }
        // The merge ran; a failure follows as an error, the result as the card.
        let quiet = Duration::from_secs(3);
        let id = wanted.clone();
        if let Ok(Some(DaemonMsg::Error { message })) = tokio::time::timeout(quiet, async {
            while let Some(m) = self.c.inbox.recv().await {
                if matches!(m, DaemonMsg::Error { .. }) {
                    return Some(m);
                }
            }
            None
        })
        .await
        {
            bail!("{message}");
        }
        let d = self.fetch(&id).await?;
        let state = d.card.placements.iter().find(|p| p.branch == into).map(|p| p.state.clone());
        let said = match &state {
            Some(s) if s.is_in() => format!("{} merged into {into} on this computer (nothing is pushed).", d.card.code()),
            Some(PlacementState::Conflicts { count }) => format!("{} has {count} conflict(s) merging into {into}: resolve them in TaskTrail (open the card and press C).", d.card.code()),
            Some(s) => format!("{} → {into}: {}", d.card.code(), placement_label(s)),
            None => format!("{} was not merged into {into}.", d.card.code()),
        };
        self.report(&id, &said).await?;
        match state {
            Some(s) if s.is_in() => Ok(()),
            _ => std::process::exit(1),
        }
    }

    async fn start_agent(&mut self, id: &str, role: AgentRole) -> Result<()> {
        self.start_with(id, role, ClientMsg::StartAgent { project: self.project.clone(), card: id.to_string(), role, cols: 120, rows: 30 }).await
    }

    /// Starts the agent with `msg`, and says how that went.
    async fn start_with(&mut self, id: &str, role: AgentRole, msg: ClientMsg) -> Result<()> {
        self.send(msg);
        // "The Planner" or "the Worker" of a column another agent was given is that agent.
        let role = self.view.boards.iter().find(|b| !role.is_custom() && b.job() == Some(role)).and_then(|b| b.agent()).unwrap_or(role);
        enum Got {
            Running,
            Queued(u32),
            Remaking,
            Making,
        }
        let (wanted, code) = (id.to_string(), id.to_string());
        let got = self
            .wait(QUICK, &format!("the {}", role.name()), move |m| match m {
                DaemonMsg::SessionStarted { info } if info.card.as_deref() == Some(wanted.as_str()) && info.role.is_some_and(|r| r.name().eq_ignore_ascii_case(role.name())) => Some(Got::Running),
                DaemonMsg::AgentQueued { card, position, .. } if card == wanted => Some(Got::Queued(position)),
                DaemonMsg::Notice { text } if text.contains(&code) && text.contains("making it again") => Some(Got::Remaking),
                DaemonMsg::Notice { text } if text.contains(&code) && text.contains("making its worktree first") => Some(Got::Making),
                _ => None,
            })
            .await?;
        let who = role.name();
        let said = match got {
            Got::Running => format!("The {who} started on {id}. It keeps working without a window: `tasktrail task wait {id}` waits for it."),
            Got::Queued(n) => format!("The {who} for {id} waits for a free slot (place {n})."),
            Got::Remaking => format!("{id}'s worktree folder was gone: made again, then the {who} starts."),
            // The worktree comes first: the Planner starts once it is made.
            Got::Making => return self.wait_planner(id).await,
        };
        self.report(id, &said).await
    }

    /// `task plan`: the Planner on the task, in its worktree; one is made first, from the
    /// options given (else the daemon's defaults).
    async fn plan(&mut self, card: &str, from: Option<String>, branch: Option<String>, prefix: Option<String>, existing: Option<String>) -> Result<()> {
        let id = self.card_id(card)?;
        let d = self.fetch(&id).await?;
        let given = from.is_some() || branch.is_some() || prefix.is_some() || existing.is_some();
        if d.card.workspace.is_some() || !given || d.card.stage != CardStage::Planning {
            if given && d.card.workspace.is_some() {
                bail!("{} has its worktree already ({}): `tasktrail task plan {}` plans there", d.card.code(), d.card.workspace.as_ref().map(|w| w.branch.as_str()).unwrap_or_default(), d.card.code());
            }
            return self.start_agent(&id, AgentRole::Planner).await;
        }
        let code = d.card.code().to_string();
        let choice = self.branch_choice(&id, &code, from, branch, prefix, existing).await?;
        self.send(ClientMsg::PrepareWork { project: self.project.clone(), card: id.clone(), choice, cols: 120, rows: 30 });
        self.wait_planner(&id).await
    }

    /// The task's worktree is being made: waits for it, then for its Planner.
    async fn wait_planner(&mut self, id: &str) -> Result<()> {
        let wanted = id.to_string();
        let planner = self.view.boards.iter().find(|b| b.job() == Some(AgentRole::Planner)).and_then(|b| b.agent()).unwrap_or(AgentRole::Planner);
        self.wait(SLOW, "the worktree, then the Planner", move |m| match m {
            DaemonMsg::SessionStarted { info } if info.card.as_deref() == Some(wanted.as_str()) && info.role == Some(planner) => Some(()),
            _ => None,
        })
        .await?;
        let d = self.fetch(id).await?;
        let branch = d.card.workspace.as_ref().map(|w| w.branch.clone()).unwrap_or_default();
        let said = format!("{id}'s worktree is on {branch}, and the Planner started there. It keeps working without a window: `tasktrail task wait {id}` waits for it.");
        self.report(id, &said).await
    }

    async fn approve(&mut self, card: &str, from: Option<String>, branch: Option<String>, prefix: Option<String>, existing: Option<String>) -> Result<()> {
        let id = self.card_id(card)?;
        let d = self.fetch(&id).await?;
        let c = d.card;
        let code = c.code().to_string();
        if let Some(ws) = &c.workspace {
            // Its worktree is made (on Planning, before the plan): approving is starting the
            // Worker there, which takes the card to Work in Progress.
            if from.is_some() || branch.is_some() || prefix.is_some() || existing.is_some() {
                bail!("{code} works on {} already (made before its plan): approve it without --from, --branch, --prefix or --existing", ws.branch);
            }
            return self.start_agent(&id, AgentRole::Worker).await;
        }
        let choice = self.branch_choice(&id, &code, from, branch, prefix, existing).await?;
        self.send(ClientMsg::StartWork { project: self.project.clone(), card: id.clone(), choice });
        let wanted = id.clone();
        let notes = self
            .wait(SLOW, "the workspace", move |m| match m {
                DaemonMsg::WorkDone { card, notes, .. } if card == wanted => Some(notes),
                _ => None,
            })
            .await?;
        let d = self.fetch(&id).await?;
        let ws = d.card.workspace.as_ref();
        let mut said = format!(
            "{code} approved: it works on {}{}, and its Worker is starting.",
            ws.map(|w| w.branch.as_str()).unwrap_or("its new branch"),
            ws.and_then(|w| w.port).map(|p| format!(" (port {p})")).unwrap_or_default()
        );
        for n in notes {
            said.push_str(&format!("\n  {n}"));
        }
        self.report(&id, &said).await
    }

    /// The branch a task's worktree is made on, from the command's options: an existing
    /// branch, or a new one from --from (else the default source, else last time's).
    async fn branch_choice(&mut self, id: &str, code: &str, from: Option<String>, branch: Option<String>, prefix: Option<String>, existing: Option<String>) -> Result<WorkChoice> {
        let id = id.to_string();
        let choice = match existing {
            Some(branch) => WorkChoice::Existing { branch, use_primary: false },
            None => {
                self.send(ClientMsg::GetBranches { project: self.project.clone(), card: id.clone() });
                let wanted = id.clone();
                let list: BranchList = self.wait(QUICK, "the branch list", move |m| match m {
                    DaemonMsg::Branches { card, list, .. } if card == wanted => Some(list),
                    _ => None,
                })
                .await?;
                let meta = &self.view.meta;
                let default_source = meta.settings.default_source.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let source = from.or_else(|| default_source.map(str::to_string)).or_else(|| meta.last_source.clone());
                let Some(source) = source else {
                    bail!("which branch should {code} start from? give --from <branch> (one of: {})", list.sources.join(", "));
                };
                if !list.sources.iter().any(|s| *s == source) {
                    bail!("{source} is not a branch to start from here (one of: {})", list.sources.join(", "));
                }
                let prefix = prefix.or_else(|| meta.last_prefix.clone()).unwrap_or_else(|| "feature".into());
                let name = match branch {
                    Some(b) => b,
                    None => {
                        let env = meta.last_env.clone().filter(|e| list.environments.contains(e)).or_else(|| list.environments.first().cloned());
                        tasktrail_core::naming::build(
                            &meta.settings.branch_pattern,
                            &tasktrail_core::naming::BranchParts { prefix: prefix.clone(), env, feature: tasktrail_core::naming::feature_from(&code) },
                        )
                    }
                };
                if let Some(p) = tasktrail_core::naming::branch_problem(&name) {
                    bail!("{name}: {p}");
                }
                WorkChoice::New { source, branch: name, prefix }
            }
        };
        Ok(choice)
    }

    async fn checks(&mut self, card: &str) -> Result<()> {
        let id = self.card_id(card)?;
        let since = now().saturating_sub(2);
        self.send(ClientMsg::RunChecks { project: self.project.clone(), card: id.clone() });
        let wanted = id.clone();
        let mut running = false;
        let state = self
            .wait(SLOW, "the checks", move |m| match m {
                DaemonMsg::CardChanged { card, .. } if card.id == wanted => match card.checks {
                    Some(k) if k.state == CheckState::Running => {
                        running = true;
                        None
                    }
                    Some(k) if running || k.at >= since => Some(k),
                    _ => None,
                },
                _ => None,
            })
            .await?;
        let said = format!("{id} checks: {}", checks_label(&state));
        self.report(&id, &said).await?;
        if state.state == CheckState::Failed {
            std::process::exit(1);
        }
        Ok(())
    }

    async fn dev(&mut self, card: &str, what: DevWhat) -> Result<()> {
        let id = self.card_id(card)?;
        let wanted = id.clone();
        match what {
            DevWhat::Start => {
                self.send(ClientMsg::RunDev { project: self.project.clone(), card: id.clone() });
                let text = self
                    .wait(SLOW, "the dev server", move |m| match m {
                        DaemonMsg::Notice { text } if text.contains(&wanted) => Some(text),
                        _ => None,
                    })
                    .await?;
                let d = self.fetch(&id).await?;
                let url = self.urls(&id).await.map(|u| u.open_url().to_string()).or_else(|| d.card.workspace.as_ref().and_then(|w| w.url()));
                self.say(json!({ "ok": true, "done": text, "url": url }), &format!("{text}{}", url.map(|u| format!(" · {u}")).unwrap_or_default()))
            }
            DevWhat::Stop => {
                self.send(ClientMsg::StopDev { project: self.project.clone(), card: id.clone() });
                let text = self
                    .wait(QUICK, "the dev server to stop", move |m| match m {
                        DaemonMsg::Notice { text } if text.contains(&wanted) => Some(text),
                        _ => None,
                    })
                    .await?;
                self.say(json!({ "ok": true, "done": text }), &text)
            }
        }
    }

    async fn log(&mut self, card: &str, n: Option<u32>) -> Result<()> {
        let id = self.card_id(card)?;
        let d = self.fetch(&id).await?;
        let n = match n.or_else(|| d.card.sessions.last().map(|s| s.n)) {
            Some(n) => n,
            None => bail!("no agent has run on {} yet", d.card.code()),
        };
        self.send(ClientMsg::GetSessionLog { project: self.project.clone(), card: id.clone(), n });
        let wanted = id.clone();
        let text = self
            .wait(QUICK, "the log", move |m| match m {
                DaemonMsg::SessionLog { card, n: got, text, .. } if card == wanted && got == n => Some(text),
                _ => None,
            })
            .await?;
        match text {
            Ok(text) if self.json => self.say(json!({ "ok": true, "session": n, "log": text }), ""),
            Ok(text) => {
                print!("{text}");
                if !text.ends_with('\n') {
                    println!();
                }
                Ok(())
            }
            Err(why) => bail!("{why}"),
        }
    }

    async fn until(&mut self, card: &str, until: &str, timeout: u64) -> Result<()> {
        let id = self.card_id(card)?;
        let board = match until {
            "plan-ready" | "idle" | "waiting" => None,
            b => Some(resolve_board(&self.view, b).map_err(|e| anyhow::anyhow!("--until is plan-ready, idle, waiting or a board: {e}"))?.id.clone()),
        };
        let done = |c: &CardMeta| match until {
            "plan-ready" => plan_ready(c),
            "waiting" => c.waits.is_some(),
            "idle" => !c.agents.iter().any(|a| matches!(a.status, AgentStatus::Queued | AgentStatus::Starting | AgentStatus::Working)),
            _ => board.as_deref() == Some(c.home_board.as_str()),
        };
        let start = Instant::now();
        let mut d = self.fetch(&id).await?;
        while !done(&d.card) {
            let left = timeout.saturating_sub(start.elapsed().as_secs());
            let wanted = id.clone();
            let woke = tokio::time::timeout(Duration::from_secs(left.max(1)), async {
                while let Some(m) = self.c.inbox.recv().await {
                    match m {
                        DaemonMsg::CardChanged { card, .. } if card.id == wanted => return Ok(()),
                        DaemonMsg::Error { message } => return Err(anyhow::anyhow!(message)),
                        _ => {}
                    }
                }
                Err(anyhow::anyhow!("the daemon closed the connection"))
            })
            .await;
            match woke {
                Ok(r) => r?,
                Err(_) => {
                    eprintln!("tasktrail: {id} is not {until} after {timeout}s");
                    std::process::exit(2);
                }
            }
            d = self.fetch(&id).await?;
        }
        let said = format!("{} is {until}.", d.card.code());
        self.report(&id, &said).await
    }
}

/// The card of the agent that runs this command.
fn own_card() -> Option<String> {
    std::env::var("TASKTRAIL_SESSION").ok().filter(|s| !s.is_empty())?;
    std::env::var("TASKTRAIL_CARD").ok().filter(|c| !c.is_empty())
}

fn change_line(c: &tasktrail_proto::Change) -> String {
    let name = c.name.as_ref().map(|n| format!("{n}: ")).unwrap_or_default();
    let why = c.problem.as_ref().map(|p| format!("  ⚠ {p}")).unwrap_or_default();
    format!("{}. {name}{}{why}", c.id, c.text)
}

struct Detail {
    card: CardMeta,
    story: String,
    plan: Option<String>,
    timeline: Vec<TimelineEvent>,
    /// For `show`: where its app runs, checked now.
    urls: Option<tasktrail_core::urls::TaskUrls>,
}

/// The folder of a project known by its id or name.
async fn project_path(given: &str) -> Result<String> {
    let mut c = conn::connect(ClientKind::Tool, "task", true).await?;
    c.link.send(ClientMsg::ListProjects);
    let list = crate::project::wait(&mut c, |m| match m {
        DaemonMsg::Projects { list } => Some(list),
        _ => None,
    })
    .await?;
    let hit = list.iter().find(|p| p.id == given).or_else(|| list.iter().find(|p| p.name.eq_ignore_ascii_case(given)));
    match hit {
        Some(p) => Ok(p.repo_path.clone()),
        None => bail!("no project '{given}' (known: {})", list.iter().map(|p| p.name.clone()).collect::<Vec<_>>().join(", ")),
    }
}

fn read_story(story: Option<String>, file: Option<PathBuf>) -> Result<Option<String>> {
    match file {
        None => Ok(story),
        Some(p) if p.as_os_str() == "-" => {
            let mut s = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
            Ok(Some(s))
        }
        Some(p) => Ok(Some(std::fs::read_to_string(&p).with_context(|| format!("reading {}", p.display()))?)),
    }
}

/// A task by its id (`TT-3`), code, an older id, or just its number (`3`).
pub fn resolve_card(view: &ProjectView, input: &str) -> Result<String> {
    let q = input.trim();
    let hit = |c: &&CardMeta| c.id.eq_ignore_ascii_case(q) || c.code().eq_ignore_ascii_case(q) || c.aliases.iter().any(|a| a.eq_ignore_ascii_case(q));
    if let Some(c) = view.cards.iter().find(hit) {
        return Ok(c.id.clone());
    }
    if let Ok(n) = q.parse::<u64>() {
        let number = |c: &&CardMeta| c.id.rsplit('-').next().and_then(|s| s.parse::<u64>().ok()) == Some(n);
        let mut hits = view.cards.iter().filter(number);
        if let (Some(c), None) = (hits.next(), hits.next()) {
            return Ok(c.id.clone());
        }
    }
    bail!("no task '{q}' in {}: `tasktrail task list` shows them", view.meta.name)
}

fn slug(s: &str) -> String {
    s.trim().to_lowercase().replace(['_', ' '], "-")
}

/// A board by its id, its name, a short name (todo, plan, wip, review, ready), or the
/// branch of a branch column.
pub fn resolve_board<'a>(view: &'a ProjectView, input: &str) -> Result<&'a Board> {
    let q = slug(input);
    let short = |b: &Board| -> &'static [&'static str] {
        match b.kind {
            BoardKind::Todo => &["todo", "to-do", "backlog"],
            BoardKind::Planning => &["planning", "plan"],
            BoardKind::WorkInProgress => &["wip", "work", "doing", "in-progress", "work-in-progress"],
            BoardKind::Review => &["review"],
            BoardKind::ReadyToMerge => &["ready", "ready-to-merge"],
            _ => &[],
        }
    };
    let by = |f: &dyn Fn(&Board) -> bool| view.boards.iter().find(|b| f(b));
    let found = by(&|b| slug(&b.id) == q || slug(&b.name) == q)
        .or_else(|| by(&|b| short(b).contains(&q.as_str())))
        .or_else(|| by(&|b| matches!(&b.kind, BoardKind::Destination { branch, .. } if slug(branch) == q)))
        .or_else(|| {
            let hits: Vec<&Board> = view.boards.iter().filter(|b| slug(&b.name).starts_with(&q)).collect();
            (hits.len() == 1).then(|| hits[0])
        });
    found.with_context(|| {
        format!(
            "no board '{}' here. The boards are: {}",
            input.trim(),
            view.boards.iter().map(|b| format!("{} ({})", b.name, b.id)).collect::<Vec<_>>().join(", ")
        )
    })
}

fn plan_ready(c: &CardMeta) -> bool {
    c.stage == CardStage::Planning && c.waits.as_deref().is_some_and(|w| w.starts_with(PLAN_READY))
}

/// What matters about a task right now, in a few words.
fn note(c: &CardMeta) -> Option<String> {
    if plan_ready(c) {
        return Some(format!("plan ready: `tasktrail task approve {}`", c.code()));
    }
    if let Some(w) = &c.waits {
        return Some(w.clone());
    }
    // The latest to start: an earlier agent's record may not have caught up with its stop.
    let active = |a: &&tasktrail_proto::AgentRecord| matches!(a.status, AgentStatus::Working | AgentStatus::Starting | AgentStatus::Queued);
    if let Some(a) = c.agents.iter().filter(active).max_by_key(|a| a.started_at) {
        return Some(format!("{} {}", a.role.name().to_lowercase(), status_label(&a.status)));
    }
    c.workspace.as_ref().map(|w| w.branch.clone())
}

fn status_label(s: &AgentStatus) -> String {
    match s {
        AgentStatus::Queued => "queued".into(),
        AgentStatus::Starting => "starting".into(),
        AgentStatus::Stalled => "stalled".into(),
        AgentStatus::Idle => "idle".into(),
        AgentStatus::Working => "working".into(),
        AgentStatus::WaitingForInput => "waiting for input".into(),
        AgentStatus::Done => "done".into(),
        AgentStatus::Failed => "failed".into(),
        AgentStatus::Interrupted => "interrupted".into(),
        AgentStatus::Exited { code } => format!("exited ({code})"),
        limited @ AgentStatus::Limited { .. } => limited.label(),
    }
}

fn checks_label(k: &tasktrail_proto::Checks) -> String {
    let size = format!("{} file(s), +{} -{}", k.files, k.added, k.removed);
    match k.state {
        CheckState::Running => "running".into(),
        CheckState::Passed => format!("passed · {size}"),
        CheckState::Failed => format!("FAILED · {size}{}", if k.summary.is_empty() { String::new() } else { format!("\n{}", k.summary) }),
        CheckState::None => format!("no check command · {size}"),
    }
}

fn placement_label(s: &PlacementState) -> String {
    match s {
        PlacementState::Merging => "merging".into(),
        PlacementState::Conflicts { count } => format!("{count} conflict(s) to resolve"),
        PlacementState::HookFailed { output } => format!("a git hook stopped it: {}", output.lines().next().unwrap_or("")),
        PlacementState::Blocked { reason } => format!("blocked: {reason}"),
        PlacementState::Merged { commit } => format!("merged ({}), not pushed", &commit[..commit.len().min(8)]),
        PlacementState::Pushed { commit } => format!("merged and pushed ({})", &commit[..commit.len().min(8)]),
        PlacementState::Found => "already in the branch".into(),
    }
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn ago(at: u64) -> String {
    let s = now().saturating_sub(at);
    match s {
        0..=59 => format!("{s}s ago"),
        60..=3599 => format!("{}m ago", s / 60),
        3600..=86399 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Wrap {
        #[command(flatten)]
        task: TaskArgs,
    }

    #[test]
    fn import_and_add_read_their_arguments() {
        // PLAN-29, 29.2 and 29.3b.
        let w = Wrap::try_parse_from(["task", "import", "TK-0084,TK-0091", "ST-0050", "--json"]).unwrap();
        match w.task.action {
            TaskCmd::Import { codes, .. } => assert_eq!(codes, ["TK-0084", "TK-0091", "ST-0050"]),
            _ => panic!("not import"),
        }
        assert!(w.task.json);
        let w = Wrap::try_parse_from(["task", "find", "TK-0084,TT-3", "--project", "financfy"]).unwrap();
        assert_eq!(w.task.project.as_deref(), Some("financfy"));
        match w.task.action {
            TaskCmd::Find { ids } => assert_eq!(ids, ["TK-0084", "TT-3"]),
            _ => panic!("not find"),
        }
        let w = Wrap::try_parse_from(["task", "logged", "TK-0084", "240"]).unwrap();
        assert!(matches!(w.task.action, TaskCmd::Logged { card, minutes: 240 } if card == "TK-0084"));
        let w = Wrap::try_parse_from(["task", "time", "TK-0084", "--json"]).unwrap();
        assert!(matches!(w.task.action, TaskCmd::Time { card } if card == "TK-0084") && w.task.json);
        assert!(Wrap::try_parse_from(["task", "import"]).is_err(), "at least one code");
        let w = Wrap::try_parse_from(["task", "add", "Crash on save", "--id", "BUG-12"]).unwrap();
        assert!(matches!(w.task.action, TaskCmd::Add { id: Some(id), .. } if id == "BUG-12"));
    }

    /// PLAN.md, 45.5: the hook knows what every command does to cards, a new one too.
    #[test]
    fn every_command_has_its_place_in_the_card_rules() {
        use clap::CommandFactory;
        let cmd = Wrap::command();
        for sub in cmd.get_subcommands() {
            for name in std::iter::once(sub.get_name()).chain(sub.get_all_aliases()) {
                assert!(tasktrail_core::cardwork::is_known(name), "add `{name}` to core::cardwork::group_of");
            }
        }
        assert!(cmd.get_subcommands().count() > 15);
    }
}

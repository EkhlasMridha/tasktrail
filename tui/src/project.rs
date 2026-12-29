//! `tasktrail init` and `tasktrail board ...`: project commands. They go through the daemon,
//! the only writer of project data (PLAN.md, section 3).

use std::time::Duration;

use anyhow::{bail, Context, Result};
use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{BoardKind, ClientKind, ClientMsg, DaemonMsg, ProjectView, Stage, BranchNeed, ReturnRule};

/// Long enough for a first `git` call on a cold disk and a daemon start.
const TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) fn cwd() -> Result<String> {
    Ok(std::env::current_dir()?.display().to_string())
}

/// Waits for the first message `pick` accepts; a daemon error ends the wait.
pub(crate) async fn wait<T>(c: &mut Connected, mut pick: impl FnMut(DaemonMsg) -> Option<T>) -> Result<T> {
    tokio::time::timeout(TIMEOUT, async {
        while let Some(msg) = c.inbox.recv().await {
            if let DaemonMsg::Error { message } = msg {
                bail!("{message}");
            }
            if let Some(t) = pick(msg) {
                return Ok(t);
            }
        }
        bail!("the daemon closed the connection")
    })
    .await
    .context("the daemon did not answer")?
}

pub fn init() -> Result<()> {
    let path = cwd()?;
    crate::runtime()?.block_on(async {
        let mut c = conn::connect(ClientKind::Tool, "init", true).await?;
        c.link.send(ClientMsg::InitProject { path: path.clone() });
        wait(&mut c, |m| match m {
            DaemonMsg::ProjectInitialized { project, created } => {
                if created {
                    println!("{} is now a TaskTrail project ({}).", project.name, project.id);
                    println!("Boards: To do, Planning, Work in Progress, Review, Ready to merge. Run `tasktrail` to open them.");
                    println!("To merge into a branch, add a column for it:");
                    println!("  tasktrail board add <branch> --stage dev|staging|production|other");
                    println!("Change settings with `tasktrail config ...` or s in the app.");
                } else {
                    println!("{} is already a TaskTrail project ({}).", project.name, project.id);
                }
                Some(Ok(()))
            }
            DaemonMsg::NoProject { reason, .. } => Some(Err(anyhow::anyhow!(reason))),
            _ => None,
        })
        .await?
    })
}

/// Opens the project of the current folder.
pub(crate) async fn open() -> Result<(Connected, ProjectView)> {
    open_at(cwd()?).await
}

/// Opens the project of a folder.
pub(crate) async fn open_at(path: String) -> Result<(Connected, ProjectView)> {
    let mut c = conn::connect(ClientKind::Tool, "board", true).await?;
    c.link.send(ClientMsg::OpenProject { path });
    let view = wait(&mut c, |m| match m {
        DaemonMsg::ProjectOpened { project } => Some(Ok(project)),
        DaemonMsg::NoProject { repo_root: Some(_), .. } => {
            Some(Err(anyhow::anyhow!("this repo is not a TaskTrail project yet: run `tasktrail init` first")))
        }
        DaemonMsg::NoProject { reason, .. } => Some(Err(anyhow::anyhow!(reason))),
        _ => None,
    })
    .await??;
    Ok((c, view))
}

/// Finds the project of a folder for a command that doesn't print the board (PLAN-34
/// 34.3.4): its info and boards come back, not its cards (the view's cards are empty).
pub(crate) async fn find_at(path: String) -> Result<(Connected, ProjectView)> {
    let mut c = conn::connect(ClientKind::Tool, "board", true).await?;
    c.link.send(ClientMsg::FindProject { path });
    let view = wait(&mut c, |m| match m {
        DaemonMsg::ProjectFound { project, boards } => Some(Ok(ProjectView { meta: project, boards, cards: Vec::new() })),
        DaemonMsg::NoProject { repo_root: Some(_), .. } => {
            Some(Err(anyhow::anyhow!("this repo is not a TaskTrail project yet: run `tasktrail init` first")))
        }
        DaemonMsg::NoProject { reason, .. } => Some(Err(anyhow::anyhow!(reason))),
        _ => None,
    })
    .await??;
    Ok((c, view))
}

pub fn board_list() -> Result<()> {
    crate::runtime()?.block_on(async {
        let (_c, view) = open().await?;
        println!("{} ({})", view.meta.name, view.meta.id);
        for (i, b) in view.boards.iter().enumerate() {
            let kind = match &b.kind {
                BoardKind::Destination { stage, .. } => stage.label(),
                BoardKind::Todo => "to do",
                BoardKind::Planning => "planning",
                BoardKind::WorkInProgress => "work in progress",
                BoardKind::Review => "review",
                BoardKind::ReadyToMerge => "ready to merge",
                BoardKind::Regular => "regular",
                BoardKind::Agent { .. } => "agent",
            };
            let agent = match &b.setup.agent {
                Some(agent) => format!(" · {agent}"),
                None => view.meta.settings.board_agents.get(&b.id).map(|a| format!(" · {}{}", a.agent, if a.on_arrival { "" } else { " (by hand)" })).unwrap_or_default(),
            };
            println!("  {}. {:<24} {:<18} {} card(s){agent}", i + 1, b.name, kind, b.card_ids.len());
        }
        Ok(())
    })
}

pub fn board_add(branch: String, stage: Option<&str>) -> Result<()> {
    let stage = match stage {
        Some(s) => Stage::parse(s).with_context(|| format!("unknown stage '{s}' (dev, staging, production, other)"))?,
        None => Stage::guess(&branch),
    };
    change(ClientMsg::AddBoard { project: String::new(), branch: branch.clone(), stage }, |v| {
        println!("Added the {branch} board ({}) to {}.", stage.label(), v.meta.name);
    })
}

pub fn board_remove(branch: String) -> Result<()> {
    let board = tasktrail_proto::Board::destination_id(&branch);
    change(ClientMsg::RemoveBoard { project: String::new(), board }, |v| {
        println!("Removed the {branch} board from {}.", v.meta.name);
    })
}

pub fn rename(name: Vec<String>) -> Result<()> {
    let name = name.join(" ");
    change(ClientMsg::RenameProject { project: String::new(), name: name.clone() }, |v| {
        println!("Renamed {} to {name} (the project id {} stays).", v.meta.name, v.meta.id);
    })
}

/// `board agent <board> <name|none>`: who takes the cards of a board with no agent of its own.
pub fn board_agent(board: &str, agent: &str, on_arrival: bool) -> Result<()> {
    crate::runtime()?.block_on(async {
        let (mut c, view) = open().await?;
        let b = view.boards.iter().find(|b| b.id == board || b.name.eq_ignore_ascii_case(board)).with_context(|| {
            let names: Vec<&str> = view.boards.iter().filter(|b| b.kind.takes_guests()).map(|b| b.name.as_str()).collect();
            format!("no board called {board} (boards an agent can be given: {})", names.join(", "))
        })?;
        let agent = Some(agent.trim().to_string()).filter(|a| !a.eq_ignore_ascii_case("none") && !a.is_empty());
        c.link.send(ClientMsg::SetBoardAgent { project: view.meta.id.clone(), board: b.id.clone(), agent, on_arrival });
        let set = wait(&mut c, |m| match m {
            DaemonMsg::ProjectChanged { project } if project.id == view.meta.id => Some(project.settings.board_agents.get(&b.id).cloned()),
            _ => None,
        })
        .await?;
        println!("{}", match set {
            Some(a) if a.on_arrival => format!("The {} takes every card that comes to {}.", a.agent, b.name),
            Some(a) => format!("The {} works on {}, on the cards you give it (`tasktrail task agent <card> {}`).", a.agent, b.name, a.agent),
            None => format!("{} has no agent.", b.name),
        });
        Ok(())
    })
}

/// What `tasktrail board set` changes; `None`: left as it is.
pub struct BoardChange {
    pub name: Option<String>,
    pub agent: Option<String>,
    pub branch: Option<String>,
    pub returns: Option<String>,
    pub rules: Option<std::path::PathBuf>,
    pub default_rules: bool,
}

pub fn board_set(board: &str, to: BoardChange) -> Result<()> {
    let rules = match &to.rules {
        Some(path) => {
            let text = std::fs::read_to_string(path).with_context(|| format!("can't read {}", path.display()))?;
            Some(Box::new(toml::from_str::<tasktrail_core::rules::RoleRules>(&text).with_context(|| format!("{} isn't a column's rules", path.display()))?))
        }
        None => None,
    };
    crate::runtime()?.block_on(async {
        let (mut c, view) = open().await?;
        let b = view.boards.iter().find(|b| b.id == board || b.name.eq_ignore_ascii_case(board)).with_context(|| {
            let names: Vec<&str> = view.boards.iter().map(|b| b.name.as_str()).collect();
            format!("no column called {board} (there are: {})", names.join(", "))
        })?;
        let mut setup = b.setup.clone();
        if let Some(agent) = &to.agent {
            setup.agent = Some(agent.trim().to_string()).filter(|a| !a.is_empty() && !a.eq_ignore_ascii_case("default"));
        }
        if let Some(branch) = &to.branch {
            setup.branch = Some(match branch.as_str() {
                "not-needed" => BranchNeed::NotNeeded,
                "made-here" => BranchNeed::MadeHere,
                _ => BranchNeed::Required,
            });
        }
        if let Some(returns) = &to.returns {
            setup.returns = Some(match returns.as_str() {
                "always" => ReturnRule::Always,
                "until-branched" => ReturnRule::NotOnceBranched,
                _ => ReturnRule::NeverOnceLeft,
            });
        }
        if to.default_rules {
            setup.rules = None;
        }
        if rules.is_some() {
            setup.rules = rules.clone();
        }
        let name = to.name.clone().unwrap_or_else(|| b.name.clone());
        let id = b.id.clone();
        c.link.send(ClientMsg::SetBoard { project: view.meta.id.clone(), board: id.clone(), name, setup });
        let now = wait(&mut c, |m| match m {
            DaemonMsg::BoardsChanged { project, boards } if *project == view.meta.id => boards.iter().find(|b| b.id == id).cloned(),
            _ => None,
        })
        .await?;
        let agent = now.setup.agent.as_deref().map(|a| format!(", worked by the {a}")).unwrap_or_default();
        println!("{}: branch {}, come back {}{agent}{}.", now.name, now.branch_need().label(), now.returns().label(), if now.setup.rules.is_some() { ", with its own restrictions" } else { "" });
        Ok(())
    })
}

/// Sends a change for the current project and waits for the daemon to apply it.
fn change(mut msg: ClientMsg, done: impl FnOnce(&ProjectView)) -> Result<()> {
    crate::runtime()?.block_on(async {
        let (mut c, view) = open().await?;
        match &mut msg {
            ClientMsg::AddBoard { project, .. }
            | ClientMsg::RemoveBoard { project, .. }
            | ClientMsg::RenameProject { project, .. } => *project = view.meta.id.clone(),
            _ => {}
        }
        c.link.send(msg);
        wait(&mut c, |m| matches!(m, DaemonMsg::BoardsChanged { .. } | DaemonMsg::ProjectChanged { .. }).then_some(())).await?;
        done(&view);
        Ok(())
    })
}

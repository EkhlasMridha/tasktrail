//! `tasktrail init` and `tasktrail board ...`: project commands. They go through the daemon,
//! the only writer of project data (PLAN.md, section 3).

use std::time::Duration;

use anyhow::{bail, Context, Result};
use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{BoardKind, ClientKind, ClientMsg, DaemonMsg, ProjectView, Stage};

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

pub fn init(profile: Option<String>) -> Result<()> {
    let path = cwd()?;
    crate::runtime()?.block_on(async {
        let mut c = conn::connect(ClientKind::Tool, "init", true).await?;
        c.link.send(ClientMsg::InitProject { path: path.clone(), profile: profile.clone() });
        wait(&mut c, |m| match m {
            DaemonMsg::ProjectInitialized { project, created } => {
                if created {
                    println!("{} is now a TaskTrail project ({}).", project.name, project.id);
                    match &project.profile {
                        Some(p) => println!("Settings and destination boards come from the {p} profile."),
                        None => {
                            println!("Boards: Planning, Work in Progress. Add a destination branch with");
                            println!("  tasktrail board add <branch> --stage dev|staging|production|other");
                        }
                    }
                    println!("Change settings with `tasktrail config ...` or s in the app.");
                } else {
                    println!("{} is already a TaskTrail project ({}).", project.name, project.id);
                    if profile.is_some() {
                        println!("Its settings were kept; apply a profile with `tasktrail config profile apply <name>`.");
                    }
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
    let path = cwd()?;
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

pub fn board_list() -> Result<()> {
    crate::runtime()?.block_on(async {
        let (_c, view) = open().await?;
        println!("{} ({})", view.meta.name, view.meta.id);
        for (i, b) in view.boards.iter().enumerate() {
            let kind = match &b.kind {
                BoardKind::Destination { stage, .. } => stage.label(),
                BoardKind::Planning => "planning",
                BoardKind::WorkInProgress => "work in progress",
                BoardKind::Review => "review",
                BoardKind::ReadyToMerge => "ready to merge",
                BoardKind::Regular => "regular",
                BoardKind::Agent { .. } => "agent",
            };
            println!("  {}. {:<24} {:<18} {} card(s)", i + 1, b.name, kind, b.card_ids.len());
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

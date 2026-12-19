//! `tasktrail deleted list | restore | forget` (PLAN-32, 32.3.3): the backups kept when a
//! delete removed a branch with work only here, or uncommitted changes.

use std::time::Duration;

use anyhow::{Context, Result};
use tasktrail_client::conn;
use tasktrail_proto::{Backup, ClientKind, ClientMsg, DaemonMsg, DeletedAction};

/// Asks the daemon, in the current folder's project.
pub fn run(action: DeletedAction, card: Option<String>, as_name: Option<String>, project: Option<String>, json: bool) -> Result<()> {
    let store = tasktrail_core::store::Store::open_default();
    let project = match project.or_else(|| std::env::var("TASKTRAIL_PROJECT").ok().filter(|p| !p.trim().is_empty())) {
        Some(p) => p,
        None => std::env::current_dir()
            .ok()
            .and_then(|here| tasktrail_core::repo::discover(&here).ok())
            .filter(|r| store.exists(&r.id))
            .map(|r| r.id)
            .context("no project: run it in a TaskTrail project's folder, or give --project")?,
    };
    let card = card.map(|c| if c.chars().all(|ch| ch.is_ascii_digit()) { format!("TT-{c}") } else { c.to_uppercase() });
    let (list, notes) = crate::runtime()?.block_on(async {
        tokio::time::timeout(Duration::from_secs(30), async {
            let mut c = conn::connect(ClientKind::Tool, "deleted", true).await?;
            c.link.send(ClientMsg::Deleted { project: project.clone(), action, card: card.clone(), as_name: as_name.clone() });
            while let Some(msg) = c.inbox.recv().await {
                match msg {
                    DaemonMsg::Backups { list, notes, .. } => return Ok((list, notes)),
                    DaemonMsg::Error { message } => anyhow::bail!(message),
                    _ => {}
                }
            }
            anyhow::bail!("the daemon closed the connection")
        })
        .await
        .context("TaskTrail did not answer")?
    })?;
    if json {
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({ "backups": list, "notes": notes }))?);
        return Ok(());
    }
    for n in &notes {
        println!("{n}");
    }
    if action == DeletedAction::List {
        if list.is_empty() {
            println!("No backups of deleted work are kept.");
        }
        for b in &list {
            println!("{}", line(b));
        }
    }
    Ok(())
}

/// "TT-12  feature/login  2026-12-19  3 commits, changes kept  "Fix the login redirect"".
fn line(b: &Backup) -> String {
    let date = tasktrail_core::proc::utc(b.at).chars().take(10).collect::<String>();
    let mut what = Vec::new();
    if b.commits > 0 {
        what.push(format!("{} commit{}", b.commits, if b.commits == 1 { "" } else { "s" }));
    }
    if b.changes.is_some() {
        what.push("changes kept".into());
    }
    format!("{:<8} {:<28} {date}  {:<24} \"{}\"", b.card, b.branch, what.join(", "), b.title)
}

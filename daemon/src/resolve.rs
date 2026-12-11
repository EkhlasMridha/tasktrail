//! The built-in resolver's daemon side (PLAN.md, Step 6, build step 7): loading an open
//! merge's conflicts, keeping the choices to continue later, writing the resolved files
//! before the merge commit, and asking Claude to resolve them.
//!
//! The choices themselves live in the front end while the resolver is open; the daemon
//! stays the only writer of the data folder and the merge worktree.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use tasktrail_core::store::write_atomic;
use tasktrail_proto::{ClientMsg, ConflictSession, DaemonMsg, FixOutcome, MergeProgress};
use tasktrail_resolver::claude::{self, Control, FixJob};
use tasktrail_setup::dev;

use crate::merges::MergeEvent;
use crate::state::{ClientId, Daemon, Event};

/// Where the resolver's choices for one merge are kept, in the card's folder.
pub(crate) fn saved_path(card_dir: &Path, branch: &str) -> PathBuf {
    let safe: String = branch.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '.' { c } else { '_' }).collect();
    card_dir.join(format!("resolve-{safe}.json"))
}

pub(crate) fn load_saved(card_dir: &Path, branch: &str) -> Option<MergeProgress> {
    serde_json::from_str(&std::fs::read_to_string(saved_path(card_dir, branch)).ok()?).ok()
}

fn run_key(project: &str, card: &str, branch: &str) -> String {
    format!("{project}/{card}/{branch}")
}

/// The `claude` program for a resolve run (`TASKTRAIL_CLAUDE` overrides it, as for agents).
pub(crate) fn claude_process() -> std::process::Command {
    let program = std::env::var("TASKTRAIL_CLAUDE").ok().filter(|p| !p.is_empty()).unwrap_or_else(|| "claude".into());
    let lower = program.to_lowercase();
    if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        let mut c = tasktrail_core::proc::command("cmd.exe");
        c.args(["/d", "/c", &program]);
        c
    } else {
        tasktrail_core::proc::command(program)
    }
}

impl Daemon {
    pub(crate) fn on_resolve_message(&mut self, client: ClientId, msg: ClientMsg) -> Result<()> {
        match msg {
            ClientMsg::OpenResolver { project, card, branch } => self.open_resolver(client, project, card, branch),
            ClientMsg::SaveResolver { project, card, branch, progress } => {
                self.open_placement(&project, &card, &branch)?;
                let path = saved_path(&self.store.card_dir(&project, &card), &branch);
                match progress {
                    Some(p) => write_atomic(&path, serde_json::to_string_pretty(&p)?.as_bytes()),
                    None => {
                        let _ = std::fs::remove_file(path);
                        Ok(())
                    }
                }
            }
            ClientMsg::ResolveCommit { project, card, branch, progress } => self.finish_merge(client, project, card, branch, Some(progress)),
            ClientMsg::ResolveWithClaude { project, card, branch, conflicts, instruction, session, model } => {
                self.resolve_with_claude(client, project, card, branch, conflicts, instruction, session, model)
            }
            ClientMsg::StopResolveClaude { project, card, branch } => {
                if let Some(pid) = self.resolve_runs.get(&run_key(&project, &card, &branch)).and_then(|c| c.stop()) {
                    dev::kill_tree(pid);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// The task branch of a card with an open merge into `branch`, and the merge worktree.
    fn merge_sides(&mut self, project: &str, card: &str, branch: &str) -> Result<(String, PathBuf)> {
        let pl = self.open_placement(project, card, branch)?;
        let p = self.project_mut(project)?;
        let task = p.state.cards.get(card).and_then(|c| c.workspace.as_ref()).map(|w| w.branch.clone()).context("the card has no branch")?;
        Ok((task, PathBuf::from(pl.merge_worktree.unwrap_or_default())))
    }

    fn open_resolver(&mut self, client: ClientId, project: String, card: String, branch: String) -> Result<()> {
        let (task, dir) = self.merge_sides(&project, &card, &branch)?;
        let card_dir = self.store.card_dir(&project, &card);
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let result = ConflictSession::load(&dir, &task, &branch)
                .map(|s| (s, load_saved(&card_dir, &branch)))
                .map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Merge(MergeEvent::Resolver { client, project, card, branch, result }));
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_with_claude(
        &mut self,
        client: ClientId,
        project: String,
        card: String,
        branch: String,
        conflicts: String,
        instruction: Option<String>,
        session: Option<String>,
        model: Option<String>,
    ) -> Result<()> {
        let key = run_key(&project, &card, &branch);
        if self.resolve_runs.contains_key(&key) {
            bail!("Claude is still working on these conflicts: wait for it, or stop it (K)");
        }
        let (task, dir) = self.merge_sides(&project, &card, &branch)?;
        let title = self.project_mut(&project)?.state.cards.get(&card).map(|c| c.title.clone()).unwrap_or_default();
        let job = FixJob { dir, card: card.clone(), title, task, into: branch.clone(), conflicts, instruction, session, model };
        let ctl = Arc::new(Control::default());
        self.resolve_runs.insert(key, ctl.clone());
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let result = claude::fix_conflicts(job, claude_process, &ctl).map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Merge(MergeEvent::Fixes { client, project, card, branch, result }));
        });
        Ok(())
    }

    pub(crate) fn on_resolver_loaded(
        &mut self,
        client: ClientId,
        project: String,
        card: String,
        branch: String,
        result: Result<(ConflictSession, Option<MergeProgress>), String>,
    ) {
        match result {
            Ok((session, saved)) => self.send(client, &DaemonMsg::ResolverOpened { project, card, branch, session, saved }),
            Err(message) => self.send(client, &DaemonMsg::Error { message: format!("{card}: {message}") }),
        }
    }

    pub(crate) fn on_resolver_fixes(&mut self, client: ClientId, project: String, card: String, branch: String, result: Result<FixOutcome, String>) {
        self.resolve_runs.remove(&run_key(&project, &card, &branch));
        self.send(client, &DaemonMsg::ResolverFixes { project, card, branch, result });
    }
}

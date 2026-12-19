//! Build step 10 in the daemon: a task in several repos of a linked group ("also open
//! in", PLAN.md 6.1 #3), and cleaning up a finished task (6.1 #2, #9).
//!
//! Linked repos get the same branch, so the builtin engine gives them the same port block
//! (each its own slot). Merging the card merges each linked branch into the same-named
//! destination there; a linked merge that doesn't go cleanly is left for the user.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{now, AgentRole, BoardKind, Linked, Placement, PlacementState};
use tasktrail_proto::{CardId, ClientMsg, DaemonMsg, ProjectId};
use tasktrail_setup::cleanup::{self, Target};
use tasktrail_setup::merge::{self, MergeCtx, Outcome, Presence};
use tasktrail_setup::{Choice, Ctx};
use tracing::info;

use crate::projects::timeline;
use crate::state::{ClientId, Daemon, Event};

pub enum LinkedEvent {
    Opened { client: ClientId, project: ProjectId, card: CardId, made: Vec<Linked>, notes: Vec<String> },
    Merged { client: ClientId, project: ProjectId, card: CardId, placements: Vec<(String, Placement)>, notes: Vec<String> },
    Planned { client: ClientId, project: ProjectId, card: CardId, plan: cleanup::Plan },
    Cleaned { client: ClientId, project: ProjectId, card: CardId, result: Result<Vec<String>, String> },
}

/// What git says about a linked branch: per project, its presence in each destination
/// and the merge commits now on origin.
pub struct LinkedCheck {
    pub project: String,
    pub presence: Vec<(String, Presence)>,
    pub pushed: Vec<String>,
}

/// A linked repo's setup context: its own TaskTrail settings when it is a project too.
pub(crate) fn ctx_for(store: &tasktrail_core::store::Store, base: &Ctx, repo: &Path) -> Ctx {
    let info = tasktrail_core::repo::discover(repo).ok();
    let settings = info
        .as_ref()
        .filter(|i| store.exists(&i.id))
        .and_then(|i| store.load_meta(&i.id).ok())
        .map(|m| m.settings)
        .unwrap_or_default();
    let deps = tasktrail_setup::deps::DepsCtx {
        repo_id: info.as_ref().filter(|i| store.exists(&i.id)).map(|i| i.id.clone()).unwrap_or_default(),
        name: info.as_ref().map(|i| i.name.clone()).unwrap_or_default(),
        ..base.deps.clone()
    };
    Ctx { primary: repo.to_path_buf(), origin: info.and_then(|i| i.origin), settings, global: base.global.clone(), groups: base.groups.clone(), deps }
}

fn exists(repo: &Path, r: &str) -> bool {
    tasktrail_core::proc::git(repo, &["rev-parse", "--verify", "-q", r]).is_ok()
}

impl Daemon {
    pub(crate) fn on_linked_message(&mut self, client: ClientId, msg: ClientMsg) {
        let result = match msg {
            ClientMsg::OpenAlso { project, card, repos } => self.open_also(client, &project, &card, repos),
            ClientMsg::CleanUpCard { project, card, confirm } => self.clean_up_card(client, &project, &card, confirm),
            _ => Ok(()),
        };
        if let Err(e) = result {
            self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
        }
    }

    pub(crate) fn destinations(&mut self, project: &str) -> Result<Vec<String>> {
        Ok(self
            .project_mut(project)?
            .state
            .boards
            .iter()
            .filter_map(|b| match &b.kind {
                BoardKind::Destination { branch, .. } => Some(branch.clone()),
                _ => None,
            })
            .collect())
    }

    fn open_also(&mut self, client: ClientId, project: &str, card: &str, repos: Vec<String>) -> Result<()> {
        let c = self.project_mut(project)?.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        let Some(ws) = c.workspace.clone() else { bail!("{card} has no workspace yet: w picks its branch first") };
        let (base, destinations, _) = self.work_ctx(project)?;
        let Some((group, me)) = base.groups.find(base.origin.as_deref(), &base.primary.display().to_string()) else {
            bail!("this repo isn't in a linked group (s → settings → groups)");
        };
        let g = base.groups.get(&group).cloned().expect("found");
        let mut jobs = Vec::new();
        let mut notes = Vec::new();
        for name in repos {
            if name == me || c.linked.iter().any(|l| l.project == name) {
                continue;
            }
            let Some(r) = g.repos.get(&name) else {
                notes.push(format!("{name} isn't in the group {group}"));
                continue;
            };
            match r.paths.iter().map(|p| PathBuf::from(p.as_str())).find(|p| p.exists()) {
                Some(path) => jobs.push((name, path)),
                None => notes.push(format!("{name}: no checkout on this machine (group {group} lists {})", r.paths.join(", "))),
            }
        }
        if jobs.is_empty() {
            bail!("{}", if notes.is_empty() { "nothing to open".to_string() } else { notes.join("; ") });
        }
        let store = self.store.clone();
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        let shell = store.shell_log(&project, &card);
        tokio::task::spawn_blocking(move || {
            let _shell = tasktrail_core::proc::log_to(shell);
            let mut made = Vec::new();
            for (name, repo) in jobs {
                let ctx = ctx_for(&store, &base, &repo);
                let has = |b: &str| exists(&repo, &format!("refs/heads/{b}")) || exists(&repo, &format!("refs/remotes/origin/{b}"));
                let source = ws.fork_point.as_ref().map(|f| f.branch.clone());
                let choice = if has(&ws.branch) {
                    Choice::Existing { branch: ws.branch.clone(), use_primary: false }
                } else if let Some(s) = source.filter(|s| has(s)) {
                    Choice::New { source: s, branch: ws.branch.clone() }
                } else {
                    notes.push(format!("{name}: has neither {} nor its source branch", ws.branch));
                    continue;
                };
                match tasktrail_setup::start(&ctx, &choice, &destinations, &mut |_| {}) {
                    Ok((w, more)) => {
                        notes.extend(more.into_iter().map(|n| format!("{name}: {n}")));
                        made.push(Linked { project: name, repo: repo.display().to_string(), workspace: w, placements: vec![] });
                    }
                    Err(e) => notes.push(format!("{name}: {e:#}")),
                }
            }
            let _ = events.blocking_send(Event::Linked(LinkedEvent::Opened { client, project, card, made, notes }));
        });
        Ok(())
    }

    /// After the card merged into `into`: the same for each linked repo that has `into`.
    pub(crate) fn merge_linked(&mut self, client: ClientId, project: &str, card: &str, into: &str) -> Result<()> {
        let c = self.project_mut(project)?.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        if c.linked.is_empty() {
            return Ok(());
        }
        let settings = self.project_mut(project)?.state.meta.settings.merge.clone();
        let merges = self.store.data_dir().join("merges").join(project);
        let events = self.events.clone();
        let (project, card, into) = (project.to_string(), card.to_string(), into.to_string());
        let shell = self.store.shell_log(&project, &card);
        tokio::task::spawn_blocking(move || {
            let _shell = tasktrail_core::proc::log_to(shell);
            let mut placements = Vec::new();
            let mut notes = Vec::new();
            for l in &c.linked {
                let repo = PathBuf::from(&l.repo);
                if !exists(&repo, &format!("refs/heads/{into}")) && !exists(&repo, &format!("refs/remotes/origin/{into}")) {
                    notes.push(format!("{}: has no {into}, skipped", l.project));
                    continue;
                }
                let ctx = MergeCtx { primary: repo.clone(), settings: settings.clone(), merges_dir: merges.join(&l.project) };
                let tree = PathBuf::from(&l.workspace.worktree);
                let first = !l.placements.iter().any(|p| p.state.is_in());
                match merge::start(&ctx, &l.workspace.branch, &into, Some(&tree), &mut |_| {}) {
                    Ok(Outcome::Merged { commit, .. }) => {
                        notes.push(format!("{}: merged into {into}", l.project));
                        if first && l.workspace.created && !l.workspace.in_primary {
                            notes.extend(merge::clean_up_task(&repo, &tree).map(|n| format!("{}: {n}", l.project)));
                        }
                        let pl = Placement { branch: into.clone(), state: PlacementState::Merged { commit }, at: now(), merge_worktree: None, base: None, newer_commits: false, picked: None };
                        placements.push((l.project.clone(), pl));
                    }
                    Ok(Outcome::Conflicts { worktree, .. } | Outcome::HookFailed { worktree, .. } | Outcome::Blocked { worktree, .. }) => {
                        merge::cancel(&ctx, Path::new(&worktree));
                        notes.push(format!("{}: doesn't merge cleanly into {into}: merge {} there by hand", l.project, l.workspace.branch));
                    }
                    Err(e) => notes.push(format!("{}: {e:#}", l.project)),
                }
            }
            let _ = events.blocking_send(Event::Linked(LinkedEvent::Merged { client, project, card, placements, notes }));
        });
        Ok(())
    }

    /// Checks one card's linked branches (in a refresh's background job).
    pub(crate) fn check_linked(c: &tasktrail_core::model::CardMeta, destinations: &[String]) -> Vec<LinkedCheck> {
        c.linked
            .iter()
            .map(|l| {
                let repo = Path::new(&l.repo);
                let fork = l.workspace.fork_point.as_ref().map(|f| f.commit.as_str());
                let presence = merge::presence(repo, &l.workspace.branch, fork, destinations).unwrap_or_default();
                let pushed = l
                    .placements
                    .iter()
                    .filter_map(|p| match &p.state {
                        PlacementState::Merged { commit } if merge::on_origin(repo, commit, &p.branch) => Some(p.branch.clone()),
                        _ => None,
                    })
                    .collect();
                LinkedCheck { project: l.project.clone(), presence, pushed }
            })
            .collect()
    }

    /// Puts a refresh's linked checks on the card; whether anything changed.
    pub(crate) fn apply_linked(linked: &mut [Linked], checks: &[LinkedCheck], at: u64) -> bool {
        let before: Vec<Vec<Placement>> = linked.iter().map(|l| l.placements.clone()).collect();
        for check in checks {
            let Some(l) = linked.iter_mut().find(|l| l.project == check.project) else { continue };
            for branch in &check.pushed {
                if let Some(pl) = l.placements.iter_mut().find(|p| p.branch == *branch) {
                    if let PlacementState::Merged { commit } = &pl.state {
                        pl.state = PlacementState::Pushed { commit: commit.clone() };
                    }
                }
            }
            for (branch, presence) in &check.presence {
                let inside = presence.local || presence.origin;
                match l.placements.iter_mut().find(|p| p.branch == *branch) {
                    Some(pl) => pl.newer_commits = !inside,
                    None if inside => l.placements.push(Placement {
                        branch: branch.clone(),
                        state: PlacementState::Found,
                        at,
                        merge_worktree: None,
                        base: None,
                        newer_commits: false,
                        picked: None,
                    }),
                    None => {}
                }
            }
        }
        linked.iter().map(|l| &l.placements).ne(before.iter())
    }

    fn clean_up_card(&mut self, client: ClientId, project: &str, card: &str, confirm: bool) -> Result<()> {
        let c = self.project_mut(project)?.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        let Some(ws) = c.workspace.clone() else { bail!("{card} has no workspace to clean up") };
        if c.placements.iter().any(|p| p.state.is_open()) {
            bail!("{card} has an open merge: finish or cancel it first");
        }
        if confirm {
            if self.agent_session(card, AgentRole::Worker).is_some() {
                bail!("{card}'s Worker is running in the worktree: stop it first");
            }
            if self.sessions.values().any(|s| s.info.card.as_deref() == Some(card) && s.info.role.is_none() && s.pty.is_some()) {
                bail!("{card} has a session running in the worktree (dev server?): stop it first");
            }
            // The worktree goes: a Worker waiting for a slot couldn't start in it.
            self.dequeue(project, card, true);
        }
        let destinations = self.destinations(project)?;
        let helpers: Vec<String> = c.placements.iter().filter_map(|p| p.picked.as_ref().map(|k| k.branch.clone())).collect();
        let copies = c.placements.iter().any(|p| p.picked.is_some() && p.state.is_in() && !p.newer_commits);
        let shared_with: Vec<String> = self.sharers(project, card).iter().map(|s| s.code().to_string()).collect();
        let mut targets = vec![Target {
            repo: PathBuf::from(&self.project_mut(project)?.state.meta.repo_path),
            branch: ws.branch.clone(),
            worktree: Some(PathBuf::from(&ws.worktree)),
            created: ws.created,
            in_primary: ws.in_primary,
            helpers,
            destinations: destinations.clone(),
            landed_as_copies: copies,
            shared_with,
        }];
        for l in &c.linked {
            targets.push(Target {
                repo: PathBuf::from(&l.repo),
                branch: l.workspace.branch.clone(),
                worktree: Some(PathBuf::from(&l.workspace.worktree)),
                created: l.workspace.created,
                in_primary: l.workspace.in_primary,
                helpers: vec![],
                destinations: destinations.clone(),
                landed_as_copies: false,
                shared_with: vec![],
            });
        }
        let registry = self.store.global_settings().port_registry_path();
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        let shell = self.store.shell_log(&project, &card);
        tokio::task::spawn_blocking(move || {
            let _shell = tasktrail_core::proc::log_to(shell);
            let mut plan = cleanup::Plan::default();
            for t in &targets {
                let p = cleanup::plan(t);
                plan.steps.extend(p.steps);
                plan.blocked.extend(p.blocked);
            }
            if !confirm || !plan.blocked.is_empty() {
                let _ = events.blocking_send(Event::Linked(LinkedEvent::Planned { client, project, card, plan }));
                return;
            }
            let mut notes = Vec::new();
            let mut result = Ok(());
            for t in &targets {
                match cleanup::run(t, registry.as_deref()) {
                    Ok(n) => notes.extend(n),
                    Err(e) => {
                        result = Err(format!("{e:#} (done before it: {})", if notes.is_empty() { "nothing".into() } else { notes.join(", ") }));
                        break;
                    }
                }
            }
            let result = result.map(|()| notes);
            let _ = events.blocking_send(Event::Linked(LinkedEvent::Cleaned { client, project, card, result }));
        });
        Ok(())
    }

    pub(crate) fn on_linked_event(&mut self, event: LinkedEvent) {
        let store = self.store.clone();
        let (client, result) = match event {
            LinkedEvent::Opened { client, project, card, made, mut notes } => {
                let names: Vec<String> = made.iter().map(|l| l.project.clone()).collect();
                let r = self.change_card_pub(&project, &card, |c| c.linked.extend(made)).map(|()| {
                    if !names.is_empty() {
                        timeline(&store, &project, &card, now(), "linked", &format!("also open in {}", names.join(", ")));
                        notes.insert(0, format!("{card} is also open in {}", names.join(", ")));
                    }
                    notes
                });
                (client, r)
            }
            LinkedEvent::Merged { client, project, card, placements, notes } => {
                let r = self
                    .change_card_pub(&project, &card, |c| {
                        for (name, pl) in placements {
                            if let Some(l) = c.linked.iter_mut().find(|l| l.project == name) {
                                l.placements.retain(|p| p.branch != pl.branch);
                                l.placements.push(pl);
                            }
                        }
                    })
                    .map(|()| {
                        if !notes.is_empty() {
                            timeline(&store, &project, &card, now(), "merge", &format!("linked repos: {}", notes.join("; ")));
                        }
                        notes
                    });
                (client, r)
            }
            LinkedEvent::Planned { client, project, card, plan } => {
                self.send(client, &DaemonMsg::CleanupPlan { project, card, steps: plan.steps, blocked: plan.blocked });
                (client, Ok(vec![]))
            }
            LinkedEvent::Cleaned { client, project, card, result } => {
                let r = result.map_err(anyhow::Error::msg).and_then(|notes| {
                    info!(project, card, "cleaned up");
                    self.change_card_pub(&project, &card, |c| {
                        c.workspace = None;
                        c.linked.clear();
                    })?;
                    timeline(&store, &project, &card, now(), "cleaned", &notes.join(", "));
                    Ok(vec![format!("{card} cleaned up: {}", notes.join(", "))])
                });
                (client, r)
            }
        };
        match result {
            Ok(notes) if !notes.is_empty() => self.send(client, &DaemonMsg::Notice { text: notes.join("; ") }),
            Ok(_) => {}
            Err(e) => self.send(client, &DaemonMsg::Error { message: format!("{e:#}") }),
        }
    }
}

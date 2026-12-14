//! Merges and placements in the daemon (PLAN.md, Steps 6 and 7).
//!
//! Moving a card to a destination board merges its branch there; git runs on blocking
//! threads and its results come back as [`MergeEvent`]s. Placements are checked against
//! git (local and `origin`) on refresh.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{now, AgentRole, AgentStatus, BoardKind, CardStage, MergeMode, Picked, Placement, PlacementState};
use tasktrail_proto::{CardId, ClientMsg, ConflictSession, DaemonMsg, FixOutcome, MergeProgress, ProjectId};
use tasktrail_setup::dev;
use tasktrail_setup::merge::{self, MergeCtx, Outcome, Presence};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{ClientId, Daemon, Event};

pub enum MergeEvent {
    Progress { client: ClientId, project: ProjectId, card: CardId, text: String },
    Done {
        client: ClientId,
        project: ProjectId,
        card: CardId,
        branch: String,
        /// The card's home moves to this destination board when it merges.
        home: Option<String>,
        /// Only the task's own commits were merged, from this helper branch.
        picked: Option<Picked>,
        result: Result<(Outcome, Vec<String>), String>,
    },
    Refreshed { client: Option<ClientId>, project: ProjectId, cards: Vec<CardCheck>, notes: Vec<String> },
    /// The resolver's conflicts were loaded (build step 7).
    Resolver {
        client: ClientId,
        project: ProjectId,
        card: CardId,
        branch: String,
        result: Result<(ConflictSession, Option<MergeProgress>), String>,
    },
    /// Claude answered about the conflicts.
    Fixes { client: ClientId, project: ProjectId, card: CardId, branch: String, result: Result<FixOutcome, String> },
    /// The resolved files could not be written: the merge stays open.
    ResolveFailed { client: ClientId, project: ProjectId, card: CardId, message: String },
}

/// What git says about one card's branches.
pub struct CardCheck {
    card: CardId,
    presence: Vec<(String, Presence)>,
    /// Open merges: branch → conflicted files left.
    conflicts: Vec<(String, u32)>,
    /// Merge commits now on origin.
    pushed: Vec<String>,
    /// The task branch's tip.
    tip: Option<String>,
    /// The same for the card's linked repos.
    linked: Vec<crate::linked::LinkedCheck>,
}

fn busy_key(project: &str, card: &str) -> String {
    format!("{project}/{card}/merge")
}

impl Daemon {
    pub(crate) fn on_merge_message(&mut self, client: ClientId, msg: ClientMsg) {
        let result = match msg {
            ClientMsg::FinishMerge { project, card, branch } => self.finish_merge(client, project, card, branch, None),
            ClientMsg::CancelMerge { project, card, branch } => self.cancel_merge(client, &project, &card, &branch),
            ClientMsg::OpenMerge { project, card, branch } => self.open_merge(&project, &card, &branch),
            ClientMsg::Refresh { project } => self.refresh_placements(Some(client), &project, true),
            msg => self.on_resolve_message(client, msg),
        };
        if let Err(e) = result {
            self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
        }
    }

    fn merge_ctx(&mut self, project: &str) -> Result<MergeCtx> {
        let merges_dir = self.store.data_dir().join("merges").join(project);
        let p = self.project_mut(project)?;
        Ok(MergeCtx { primary: p.state.meta.repo_path.clone().into(), settings: p.state.meta.settings.merge.clone(), merges_dir })
    }

    /// A card moved to a destination board: merge its branch there (Step 6). Without a
    /// `mode`, a branch that would bring other tasks' commits asks first (Step 7).
    pub(crate) fn request_merge(&mut self, client: ClientId, project: &str, card: &str, board: &str, mode: Option<MergeMode>) -> Result<()> {
        let p = self.project_mut(project)?;
        let b = p.state.board(board).with_context(|| format!("no board {board}"))?;
        let BoardKind::Destination { branch: into, .. } = b.kind.clone() else { bail!("{board} is not a destination board") };
        let c = p.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        let Some(ws) = c.workspace.clone() else {
            bail!("{card} has no branch yet: w picks it, then move the card again");
        };
        if let Some(open) = c.placements.iter().find(|pl| pl.state.is_open()) {
            bail!("the merge into {} is still open: finish (C) or cancel (X) it on the card first", open.branch);
        }
        if c.agent(AgentRole::Worker).is_some_and(|a| a.status == AgentStatus::Working) && self.agent_session(card, AgentRole::Worker).is_some() {
            bail!("the Worker is still working on {card}: wait for it, or stop it (c, then Ctrl+C), then move the card again");
        }
        if c.agent(AgentRole::Reviewer).is_some_and(|a| a.status == AgentStatus::Working) && self.agent_session(card, AgentRole::Reviewer).is_some() {
            bail!("the Reviewer is still reviewing {card}: wait for it, or stop it, then move the card again");
        }
        let ctx = self.merge_ctx(project)?;
        let tags = c.tags();
        let fork = ws.fork_point.as_ref().map(|f| f.commit.clone());
        if mode.is_none() {
            match merge::incoming(&ctx.primary, &ws.branch, &into, &tags, fork.as_deref()) {
                Ok(inc) if !inc.other.is_empty() => {
                    self.send(client, &DaemonMsg::MergeChoice {
                        project: project.into(),
                        card: card.into(),
                        board: board.into(),
                        branch: into,
                        own: inc.own,
                        other: inc.other,
                    });
                    return Ok(());
                }
                Ok(_) => {}
                Err(e) => warn!(project, card, "couldn't list the incoming commits: {e:#}"),
            }
        }
        let own_only = mode == Some(MergeMode::OwnCommits);
        if !self.busy.insert(busy_key(project, card)) {
            bail!("{card} is already being merged");
        }
        // The Worker and Reviewer (idle) and the dev server stop before a merge (rule 2);
        // a queued one stops waiting.
        self.dequeue(project, card, true);
        self.stop_agent(card, AgentRole::Worker);
        self.stop_agent(card, AgentRole::Reviewer);
        let dev_pid = self.dev_pid(card);
        // The first merge removes the worktree TaskTrail made (rule 6, 6.1 #2).
        let first = !c.placements.iter().any(|pl| pl.state.is_in());
        let clean_up = first && ws.created && !ws.in_primary;
        let home = (c.stage != CardStage::Merged).then(|| board.to_string());

        self.set_placement(project, card, Placement {
            branch: into.clone(),
            state: PlacementState::Merging,
            at: now(),
            merge_worktree: None,
            base: None,
            newer_commits: false,
            picked: None,
        })?;
        let what = if own_only { format!("only the task's own commits of {}", ws.branch) } else { ws.branch.clone() };
        timeline(&self.store, project, card, now(), "merge", &format!("merging {what} into {into}"));

        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        tokio::task::spawn_blocking(move || {
            if let Some(pid) = dev_pid {
                dev::kill_tree(pid);
            }
            if let Some(port) = ws.port {
                dev::stop_port(port);
            }
            let mut progress = |text: &str| {
                let _ = events.blocking_send(Event::Merge(MergeEvent::Progress {
                    client,
                    project: project.clone(),
                    card: card.clone(),
                    text: text.into(),
                }));
            };
            let tree = PathBuf::from(&ws.worktree);
            let mut picked = None;
            let result = (|| {
                // Only the task's own commits: picked onto a helper branch, merged from there.
                let from = if own_only {
                    let inc = merge::incoming(&ctx.primary, &ws.branch, &into, &tags, fork.as_deref())?;
                    if inc.own.is_empty() {
                        bail!("{} has no commits of its own to bring into {into}", ws.branch);
                    }
                    let hashes: Vec<String> = inc.own.iter().map(|c| c.hash.clone()).collect();
                    let task_tip = tasktrail_core::proc::git(&ctx.primary, &["rev-parse", &ws.branch])?.trim().to_string();
                    let branch = merge::pick_own(&ctx, &ws.branch, &into, &hashes, &mut progress)?;
                    picked = Some(Picked { branch: branch.clone(), task_tip });
                    branch
                } else {
                    ws.branch.clone()
                };
                let outcome = merge::start(&ctx, &from, &into, Some(&tree), &mut progress)?;
                let mut notes = Vec::new();
                if clean_up && matches!(outcome, Outcome::Merged { .. }) {
                    notes.extend(merge::clean_up_task(&ctx.primary, &tree));
                }
                Ok((outcome, notes))
            })()
            .map_err(|e: anyhow::Error| format!("{e:#}"));
            let _ = events.blocking_send(Event::Merge(MergeEvent::Done { client, project, card, branch: into, home, picked, result }));
        });
        Ok(())
    }

    /// The pty pid of the card's running dev server.
    fn dev_pid(&mut self, card: &str) -> Option<u32> {
        let id = self
            .sessions
            .iter()
            .find(|(_, s)| s.info.card.as_deref() == Some(card) && s.info.role.is_none() && s.pty.is_some())
            .map(|(id, _)| id.clone())?;
        let pty = self.sessions.get_mut(&id)?.pty.as_mut()?;
        let pid = pty.pid;
        let _ = pty.killer.kill();
        pid
    }

    pub(crate) fn open_placement(&mut self, project: &str, card: &str, branch: &str) -> Result<Placement> {
        let p = self.project_mut(project)?;
        let c = p.state.cards.get(card).with_context(|| format!("no card {card}"))?;
        let pl = c.placement(branch).cloned().with_context(|| format!("{card} has no merge into {branch}"))?;
        if !pl.state.is_open() || pl.merge_worktree.is_none() {
            bail!("the merge of {card} into {branch} isn't open");
        }
        Ok(pl)
    }

    /// Commits an open merge. With `resolved` (the built-in resolver's choices) the
    /// conflicted files are written and staged first.
    pub(crate) fn finish_merge(&mut self, client: ClientId, project: ProjectId, card: CardId, branch: String, resolved: Option<MergeProgress>) -> Result<()> {
        let pl = self.open_placement(&project, &card, &branch)?;
        if resolved.is_some() && !matches!(pl.state, PlacementState::Conflicts { .. }) {
            bail!("the merge of {card} into {branch} has no conflicts left: C commits it");
        }
        if !self.busy.insert(busy_key(&project, &card)) {
            bail!("{card} is already being merged");
        }
        let c = self.project_mut(&project)?.state.cards.get(&card).cloned().expect("card");
        let ws = c.workspace.clone();
        let first = !c.placements.iter().any(|p| p.state.is_in());
        let clean_up = first && ws.as_ref().is_some_and(|w| w.created && !w.in_primary);
        let home = (c.stage != CardStage::Merged)
            .then(|| self.project_mut(&project).ok()?.state.boards.iter().find(|b| matches!(&b.kind, BoardKind::Destination { branch: x, .. } if *x == branch)).map(|b| b.id.clone()))
            .flatten();
        let ctx = self.merge_ctx(&project)?;
        let events = self.events.clone();
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || {
            let worktree = PathBuf::from(pl.merge_worktree.as_deref().unwrap_or_default());
            if let Some(progress) = resolved {
                let task = ws.as_ref().map(|w| w.branch.as_str()).unwrap_or_default();
                let written = ConflictSession::load(&worktree, task, &branch).and_then(|mut s| {
                    let (_, skipped) = progress.apply(&mut s);
                    if skipped > 0 {
                        bail!("{skipped} conflict(s) changed since they were chosen: open the resolver again");
                    }
                    s.write_all()?;
                    Ok(s.total())
                });
                match written {
                    Ok(n) => timeline(&store, &project, &card, now(), "resolved", &format!("{n} conflict(s) resolved in the built-in resolver, merging into {branch}")),
                    Err(e) => {
                        let message = format!("{card}: {e:#}");
                        let _ = events.blocking_send(Event::Merge(MergeEvent::ResolveFailed { client, project, card, message }));
                        return;
                    }
                }
            }
            let result = merge::finish(&ctx, &worktree, &branch, pl.base.as_deref().unwrap_or_default())
                .map(|outcome| {
                    let mut notes = Vec::new();
                    if let (true, Outcome::Merged { .. }, Some(ws)) = (clean_up, &outcome, &ws) {
                        notes.extend(merge::clean_up_task(&ctx.primary, Path::new(&ws.worktree)));
                    }
                    (outcome, notes)
                })
                .map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Merge(MergeEvent::Done { client, project, card, branch, home, picked: pl.picked, result }));
        });
        Ok(())
    }

    fn cancel_merge(&mut self, client: ClientId, project: &str, card: &str, branch: &str) -> Result<()> {
        let pl = self.open_placement(project, card, branch)?;
        let ctx = self.merge_ctx(project)?;
        merge::cancel(&ctx, Path::new(pl.merge_worktree.as_deref().unwrap_or_default()));
        let _ = std::fs::remove_file(crate::resolve::saved_path(&self.store.card_dir(project, card), branch));
        self.remove_placement(project, card, branch)?;
        timeline(&self.store, project, card, now(), "merge", &format!("merge into {branch} cancelled"));
        self.send(client, &DaemonMsg::Notice { text: format!("{card}: the merge into {branch} is cancelled") });
        // It may be in the branch from an earlier merge.
        self.refresh_placements(None, project, false)
    }

    fn open_merge(&mut self, project: &str, card: &str, branch: &str) -> Result<()> {
        let pl = self.open_placement(project, card, branch)?;
        let editor = self.store.global_settings().editor;
        dev::open_editor(&editor, pl.merge_worktree.as_deref().unwrap_or_default())
    }

    pub(crate) fn on_merge_event(&mut self, event: MergeEvent) {
        match event {
            MergeEvent::Progress { client, project, card, text } => {
                self.send(client, &DaemonMsg::WorkProgress { project, card, text })
            }
            MergeEvent::Done { client, project, card, branch, home, picked, result } => {
                self.busy.remove(&busy_key(&project, &card));
                if let Err(e) = self.merge_done(client, &project, &card, &branch, home, picked, result) {
                    self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
                }
            }
            MergeEvent::Refreshed { client, project, cards, notes } => {
                if let Err(e) = self.apply_checks(&project, cards) {
                    warn!(project, "placements not updated: {e:#}");
                }
                if let Some(c) = client {
                    let text = match notes.first() {
                        Some(n) => format!("Branches checked ({n})"),
                        None => "Branches checked".into(),
                    };
                    self.send(c, &DaemonMsg::Notice { text });
                }
            }
            MergeEvent::Resolver { client, project, card, branch, result } => self.on_resolver_loaded(client, project, card, branch, result),
            MergeEvent::Fixes { client, project, card, branch, result } => self.on_resolver_fixes(client, project, card, branch, result),
            MergeEvent::ResolveFailed { client, project, card, message } => {
                self.busy.remove(&busy_key(&project, &card));
                self.send(client, &DaemonMsg::Error { message });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn merge_done(
        &mut self,
        client: ClientId,
        project: &str,
        card: &str,
        branch: &str,
        home: Option<String>,
        picked: Option<Picked>,
        result: Result<(Outcome, Vec<String>), String>,
    ) -> Result<()> {
        let at = now();
        let (outcome, notes) = match result {
            Ok(r) => r,
            Err(message) => {
                // Nothing changed in git: forget the placement (refresh puts back an earlier one).
                self.remove_placement(project, card, branch)?;
                timeline(&self.store, project, card, at, "merge", &format!("merge into {branch} failed: {message}"));
                self.refresh_placements(None, project, false)?;
                bail!(message);
            }
        };
        let open = |state, worktree: String, base: String| Placement {
            branch: branch.into(),
            state,
            at,
            merge_worktree: Some(worktree),
            base: Some(base),
            newer_commits: false,
            picked: None,
        };
        let (placement, text) = match outcome {
            Outcome::Merged { commit, notes: more } => {
                let short = &commit[..commit.len().min(10)];
                timeline(&self.store, project, card, at, "merged", &format!("merged into {branch} ({short})"));
                let mut text = format!("{card} merged into {branch} ({short}), not pushed");
                for n in more.iter().chain(&notes) {
                    text.push_str(" · ");
                    text.push_str(n);
                }
                let pl = Placement { branch: branch.into(), state: PlacementState::Merged { commit }, at, merge_worktree: None, base: None, newer_commits: false, picked: None };
                (pl, text)
            }
            Outcome::Conflicts { worktree, base, files } => {
                let count = files.len() as u32;
                timeline(&self.store, project, card, at, "conflicts", &format!("{count} conflicted file(s) merging into {branch}: {}", files.join(", ")));
                let text = format!("{card}: {count} conflict(s) merging into {branch}. On the card: R resolves them (E in the editor), C commits once resolved, X cancels");
                (open(PlacementState::Conflicts { count }, worktree, base), text)
            }
            Outcome::HookFailed { worktree, base, output } => {
                let first = output.lines().find(|l| !l.trim().is_empty()).unwrap_or("").to_string();
                timeline(&self.store, project, card, at, "merge", &format!("a hook stopped the merge into {branch}: {first}"));
                let text = format!("{card}: a git hook stopped the merge into {branch}: {first}. Fix it (E opens the editor), then C");
                (open(PlacementState::HookFailed { output }, worktree, base), text)
            }
            Outcome::Blocked { worktree, base, reason } => {
                let text = format!("{card}: {reason}");
                (open(PlacementState::Blocked { reason }, worktree, base), text)
            }
        };
        let placement = Placement { picked, ..placement };
        let merged = placement.state.is_in();
        if merged {
            // The resolver's saved choices are done with.
            let _ = std::fs::remove_file(crate::resolve::saved_path(&self.store.card_dir(project, card), branch));
        }
        self.set_placement(project, card, placement)?;
        if let (true, Some(home)) = (merged, home) {
            self.move_home(project, card, &home)?;
        }
        if merged {
            self.merge_linked(client, project, card, branch)?;
        }
        info!(project, card, branch, "{text}");
        self.send(client, &DaemonMsg::Notice { text });
        Ok(())
    }

    /// The card now lives on a destination board (its stage becomes Merged).
    fn move_home(&mut self, project: &str, card: &str, board: &str) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let (meta, _) = p.state.move_card(card, board, None, now())?;
        store.save_card(project, &meta)?;
        store.save_boards(&p.state)?;
        let boards = p.state.boards.clone();
        self.notify(project, &[
            DaemonMsg::CardChanged { project: project.into(), card: meta },
            DaemonMsg::BoardsChanged { project: project.into(), boards },
        ]);
        Ok(())
    }

    fn set_placement(&mut self, project: &str, card: &str, placement: Placement) -> Result<()> {
        self.change_card(project, card, |c| {
            c.placements.retain(|p| p.branch != placement.branch);
            c.placements.push(placement);
        })
    }

    fn remove_placement(&mut self, project: &str, card: &str, branch: &str) -> Result<()> {
        self.change_card(project, card, |c| c.placements.retain(|p| p.branch != branch))
    }

    pub(crate) fn change_card_pub(&mut self, project: &str, card: &str, change: impl FnOnce(&mut tasktrail_core::model::CardMeta)) -> Result<()> {
        self.change_card(project, card, change)
    }

    fn change_card(&mut self, project: &str, card: &str, change: impl FnOnce(&mut tasktrail_core::model::CardMeta)) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        change(c);
        let meta = c.clone();
        store.save_card(project, &meta)?;
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        Ok(())
    }

    /// Checks every card's branches against git (Step 7): `fetch` first on the refresh
    /// key; without it on open and after merges.
    pub(crate) fn refresh_placements(&mut self, client: Option<ClientId>, project: &str, fetch: bool) -> Result<()> {
        let p = self.project_mut(project)?;
        let dir = PathBuf::from(&p.state.meta.repo_path);
        let destinations: Vec<String> = p
            .state
            .boards
            .iter()
            .filter_map(|b| match &b.kind {
                BoardKind::Destination { branch, .. } => Some(branch.clone()),
                _ => None,
            })
            .collect();
        let cards: Vec<_> = p.state.cards.values().filter(|c| c.workspace.is_some()).cloned().collect();
        let events = self.events.clone();
        let project = project.to_string();
        tokio::task::spawn_blocking(move || {
            let mut notes = Vec::new();
            if fetch {
                notes.extend(merge::fetch(&dir));
            }
            let checks = cards
                .iter()
                .map(|c| {
                    let ws = c.workspace.as_ref().expect("workspace");
                    let fork = ws.fork_point.as_ref().map(|f| f.commit.as_str());
                    let presence = merge::presence(&dir, &ws.branch, fork, &destinations).unwrap_or_default();
                    let conflicts = c
                        .placements
                        .iter()
                        .filter(|p| matches!(p.state, PlacementState::Conflicts { .. }))
                        .filter_map(|p| Some((p.branch.clone(), merge::conflicted(Path::new(p.merge_worktree.as_ref()?)).len() as u32)))
                        .collect();
                    let pushed = c
                        .placements
                        .iter()
                        .filter_map(|p| match &p.state {
                            PlacementState::Merged { commit } if merge::on_origin(&dir, commit, &p.branch) => Some(p.branch.clone()),
                            _ => None,
                        })
                        .collect();
                    let tip = tasktrail_core::proc::git(&dir, &["rev-parse", "--verify", "-q", &ws.branch]).ok().map(|t| t.trim().to_string());
                    let linked = Daemon::check_linked(c, &destinations);
                    CardCheck { card: c.id.clone(), presence, conflicts, pushed, tip, linked }
                })
                .collect();
            let _ = events.blocking_send(Event::Merge(MergeEvent::Refreshed { client, project, cards: checks, notes }));
        });
        Ok(())
    }

    fn apply_checks(&mut self, project: &str, checks: Vec<CardCheck>) -> Result<()> {
        let store = self.store.clone();
        let at = now();
        let p = self.project_mut(project)?;
        let mut changed = Vec::new();
        for check in checks {
            let Some(c) = p.state.cards.get_mut(&check.card) else { continue };
            let before = c.placements.clone();
            for (branch, count) in &check.conflicts {
                if let Some(pl) = c.placements.iter_mut().find(|p| p.branch == *branch) {
                    pl.state = PlacementState::Conflicts { count: *count };
                }
            }
            for branch in &check.pushed {
                if let Some(pl) = c.placements.iter_mut().find(|p| p.branch == *branch) {
                    if let PlacementState::Merged { commit } = &pl.state {
                        pl.state = PlacementState::Pushed { commit: commit.clone() };
                        timeline(&store, project, &c.id, at, "pushed", &format!("the merge into {branch} is on origin"));
                    }
                }
            }
            for (branch, presence) in &check.presence {
                let inside = presence.local || presence.origin;
                match c.placements.iter_mut().find(|p| p.branch == *branch) {
                    Some(pl) if pl.state.is_open() => {}
                    // Picked commits are copies: newer means the task moved on since.
                    Some(pl) if pl.picked.is_some() => {
                        pl.newer_commits = check.tip.as_ref().is_some_and(|t| pl.picked.as_ref().is_some_and(|p| p.task_tip != *t))
                    }
                    Some(pl) => pl.newer_commits = !inside,
                    None if inside => {
                        timeline(&store, project, &c.id, at, "found", &format!("the task's commits are in {branch}"));
                        c.placements.push(Placement {
                            branch: branch.clone(),
                            state: PlacementState::Found,
                            at,
                            merge_worktree: None,
                            base: None,
                            newer_commits: false,
                            picked: None,
                        });
                    }
                    None => {}
                }
            }
            let linked_changed = Daemon::apply_linked(&mut c.linked, &check.linked, at);
            if c.placements != before || linked_changed {
                store.save_card(project, c)?;
                changed.push(c.clone());
            }
        }
        let msgs: Vec<DaemonMsg> = changed.into_iter().map(|card| DaemonMsg::CardChanged { project: project.into(), card }).collect();
        if !msgs.is_empty() {
            self.notify(project, &msgs);
        }
        Ok(())
    }
}

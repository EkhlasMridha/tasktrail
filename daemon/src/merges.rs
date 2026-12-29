//! Merges and placements in the daemon (PLAN.md, Steps 6 and 7).
//!
//! Moving a card to a destination board merges its branch there; git runs on blocking
//! threads and its results come back as [`MergeEvent`]s. Placements are checked against
//! git (local and `origin`) on refresh.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use tasktrail_core::commit_code::Owners;
use tasktrail_core::model::{now, AgentRole, AgentStatus, BoardKind, CardMeta, CardStage, MergeMode, Picked, Placement, PlacementState};
use tasktrail_proto::{CardId, ClientMsg, ConflictSession, DaemonMsg, FixOutcome, MergeProgress, ProjectId, SharingCard};
use tasktrail_setup::dev;
use tasktrail_setup::merge::{self, MergeCtx, Outcome, Picking, Presence};
use tasktrail_setup::snapshot::GitSnapshot;
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{ClientId, Daemon, Event};

/// The lock that lets one merge at a time run in a repo.
fn merge_lock(repo: &Path) -> Arc<Mutex<()>> {
    static LOCKS: Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>> = Mutex::new(BTreeMap::new());
    LOCKS.lock().unwrap_or_else(|e| e.into_inner()).entry(repo.to_path_buf()).or_default().clone()
}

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
    /// `moved`: the task branches whose tip moved since the last check (`None`: no check
    /// before to compare with).
    Refreshed { clients: Vec<ClientId>, project: ProjectId, cards: Vec<CardCheck>, notes: Vec<String>, moved: Option<HashSet<String>>, why: &'static str },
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

/// A project's branch check in flight, and what was asked while it ran: it runs once more
/// when it ends, with a fetch if any of them wanted one, answering every window that asked.
#[derive(Debug, Default)]
pub(crate) struct CheckFlight {
    pub(crate) again: Option<Again>,
}

#[derive(Debug, Default)]
pub(crate) struct Again {
    pub(crate) fetch: bool,
    pub(crate) clients: Vec<ClientId>,
    pub(crate) why: &'static str,
}

/// What a branch check reads of a card: its branches, fork points and the placements that
/// need git (open merges, merges not on origin yet), and the same for its linked repos.
pub(crate) struct CardGit {
    id: CardId,
    branch: String,
    fork: Option<String>,
    conflicts: Vec<(String, String)>,
    merged: Vec<(String, String)>,
    linked: Vec<LinkedGit>,
}

pub(crate) struct LinkedGit {
    project: String,
    repo: PathBuf,
    branch: String,
    fork: Option<String>,
    merged: Vec<(String, String)>,
}

fn merged_of(placements: &[Placement]) -> Vec<(String, String)> {
    placements
        .iter()
        .filter_map(|p| match &p.state {
            PlacementState::Merged { commit } => Some((p.branch.clone(), commit.clone())),
            _ => None,
        })
        .collect()
}

impl CardGit {
    fn of(c: &tasktrail_core::model::CardMeta) -> Option<CardGit> {
        let ws = c.workspace.as_ref()?;
        Some(CardGit {
            id: c.id.clone(),
            branch: ws.branch.clone(),
            fork: ws.fork_point.as_ref().map(|f| f.commit.clone()),
            conflicts: c
                .placements
                .iter()
                .filter(|p| matches!(p.state, PlacementState::Conflicts { .. }))
                .filter_map(|p| Some((p.branch.clone(), p.merge_worktree.clone()?)))
                .collect(),
            merged: merged_of(&c.placements),
            linked: c
                .linked
                .iter()
                .map(|l| LinkedGit {
                    project: l.project.clone(),
                    repo: PathBuf::from(&l.repo),
                    branch: l.workspace.branch.clone(),
                    fork: l.workspace.fork_point.as_ref().map(|f| f.commit.clone()),
                    merged: merged_of(&l.placements),
                })
                .collect(),
        })
    }
}

/// Each repo's last branch snapshot, and whether a merge commit is on `origin/<branch>` by
/// (repo, commit, origin's tip): an answer that never changes (34.3.2 item 2).
#[derive(Clone, Default)]
pub(crate) struct GitFacts {
    snapshots: std::sync::Arc<std::sync::Mutex<HashMap<PathBuf, GitSnapshot>>>,
    on_origin: std::sync::Arc<std::sync::Mutex<HashMap<(PathBuf, String, String), bool>>>,
}

impl GitFacts {
    /// The repo's snapshot now, made from its last one; with the branches that moved.
    fn snapshot(&self, dir: &Path, destinations: &[String]) -> (Option<GitSnapshot>, Option<HashSet<String>>) {
        let last = self.snapshots.lock().unwrap_or_else(|e| e.into_inner()).get(dir).cloned();
        match GitSnapshot::take(dir, destinations, last.as_ref()) {
            Ok(snap) => {
                let moved = last.as_ref().map(|l| snap.moved_since(l));
                self.snapshots.lock().unwrap_or_else(|e| e.into_inner()).insert(dir.to_path_buf(), snap.clone());
                (Some(snap), moved)
            }
            Err(e) => {
                warn!(repo = %dir.display(), "branch snapshot failed, asking per card: {e:#}");
                (None, None)
            }
        }
    }

    /// Whether `commit` is in `origin/<branch>`: asked of git only when origin's tip is new.
    fn on_origin(&self, dir: &Path, snap: Option<&GitSnapshot>, commit: &str, branch: &str) -> bool {
        let Some(snap) = snap else { return merge::on_origin(dir, commit, branch) };
        let Some(tip) = snap.origin_tip(branch) else { return false };
        let key = (dir.to_path_buf(), commit.to_string(), tip.to_string());
        if let Some(known) = self.on_origin.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return *known;
        }
        let known = merge::on_origin(dir, commit, branch);
        let mut seen = self.on_origin.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() > 50_000 {
            seen.clear();
        }
        seen.insert(key, known);
        known
    }
}

/// The old check runs beside the snapshot and differences are logged, while the snapshot
/// is new (PLAN-34 pick 6): `TASKTRAIL_GIT_SHADOW=1`.
fn shadow_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("TASKTRAIL_GIT_SHADOW").is_ok_and(|v| v == "1"))
}

/// Where a task branch's commits are, from the snapshot, else (no snapshot, or a branch it
/// doesn't list) from git as before. With the shadow on, both, and any difference logged.
fn presence_of(snap: Option<&GitSnapshot>, dir: &Path, card: &str, branch: &str, fork: Option<&str>, destinations: &[String]) -> Vec<(String, Presence)> {
    let fast = snap.and_then(|s| s.presence(branch, fork, destinations));
    let answer = match &fast {
        Some(p) => p.clone(),
        None => merge::presence(dir, branch, fork, destinations),
    };
    if shadow_on() && fast.is_some() {
        let old = merge::presence(dir, branch, fork, destinations);
        if old != answer {
            warn!(card, branch, ?old, new = ?answer, "branch snapshot differs from the per-card check");
            tasktrail_core::metrics::line("shadow_diff", 0, format_args!("card={card} branch={branch}"));
        }
    }
    answer.unwrap_or_default()
}

/// A whole branch check (on the git lane): a snapshot per repo, then every card from it.
#[allow(clippy::type_complexity)]
fn check_branches(facts: &GitFacts, dir: &Path, destinations: &[String], cards: &[CardGit], fetch: bool) -> (Vec<CardCheck>, Vec<String>, Option<HashSet<String>>) {
    let mut notes = Vec::new();
    if fetch {
        notes.extend(merge::fetch(dir));
    }
    let (snap, moved) = facts.snapshot(dir, destinations);
    // Linked repos: one snapshot each, made when a card first needs it.
    let mut linked_snaps: HashMap<PathBuf, Option<GitSnapshot>> = HashMap::new();
    let checks = cards
        .iter()
        .map(|c| {
            let presence = presence_of(snap.as_ref(), dir, &c.id, &c.branch, c.fork.as_deref(), destinations);
            let conflicts = c.conflicts.iter().map(|(b, tree)| (b.clone(), merge::conflicted(Path::new(tree)).len() as u32)).collect();
            let pushed = c.merged.iter().filter(|(b, commit)| facts.on_origin(dir, snap.as_ref(), commit, b)).map(|(b, _)| b.clone()).collect();
            let tip = match snap.as_ref().and_then(|s| s.tip(&c.branch)) {
                Some(t) => Some(t.to_string()),
                None => tasktrail_core::proc::git(dir, &["rev-parse", "--verify", "-q", &c.branch]).ok().map(|t| t.trim().to_string()),
            };
            let linked = c
                .linked
                .iter()
                .map(|l| {
                    let ls = linked_snaps.entry(l.repo.clone()).or_insert_with(|| facts.snapshot(&l.repo, destinations).0);
                    let presence = presence_of(ls.as_ref(), &l.repo, &c.id, &l.branch, l.fork.as_deref(), destinations);
                    let pushed = l.merged.iter().filter(|(b, commit)| facts.on_origin(&l.repo, ls.as_ref(), commit, b)).map(|(b, _)| b.clone()).collect();
                    crate::linked::LinkedCheck { project: l.project.clone(), presence, pushed }
                })
                .collect();
            CardCheck { card: c.id.clone(), presence, conflicts, pushed, tip, linked }
        })
        .collect();
    (checks, notes, moved)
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

    pub(crate) fn merge_ctx(&mut self, project: &str) -> Result<MergeCtx> {
        let merges_dir = self.store.data_dir().join("merges").join(project);
        let p = self.project_mut(project)?;
        Ok(MergeCtx { primary: p.state.meta.repo_path.clone().into(), settings: p.state.meta.settings.merge.clone(), merges_dir })
    }

    /// A card moved to a destination board: merge its branch there (Step 6). Without a
    /// `mode`, a branch that would bring other tasks' commits, or one other cards share,
    /// asks first (Step 7, 23.6). `with`: sharing cards whose commits come along with
    /// the card's own (they move with it).
    pub(crate) fn request_merge(&mut self, client: ClientId, project: &str, card: &str, board: &str, mode: Option<MergeMode>, with: Vec<CardId>) -> Result<()> {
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
        let (worker, reviewer) = (self.agent_for(project, AgentRole::Worker), self.agent_for(project, AgentRole::Reviewer));
        if c.agent(worker).is_some_and(|a| a.status == AgentStatus::Working) && self.agent_session(card, worker).is_some() {
            bail!("the Worker is still working on {card}: wait for it, or stop it (c, then Ctrl+C), then move the card again");
        }
        if c.agent(reviewer).is_some_and(|a| a.status == AgentStatus::Working) && self.agent_session(card, reviewer).is_some() {
            bail!("the Reviewer is still reviewing {card}: wait for it, or stop it, then move the card again");
        }
        let ctx = self.merge_ctx(project)?;
        let fork = ws.fork_point.as_ref().map(|f| f.commit.clone());
        // Other cards on the same branch (23.6): untagged commits are nobody's own, and
        // a whole-branch merge takes their work too, so they move with it.
        let sharers = self.sharers(project, card);
        let untagged = sharers.is_empty();
        let own_only = mode == Some(MergeMode::OwnCommits);
        let carry: Vec<CardMeta> = if own_only {
            sharers.iter().filter(|s| with.contains(&s.id)).cloned().collect()
        } else {
            sharers.clone()
        };
        for s in &carry {
            for role in s.agent_roles().into_iter().filter(|r| r.works_in_tree()) {
                if s.agent(role).is_some_and(|a| a.status == AgentStatus::Working) && self.agent_session(&s.id, role).is_some() {
                    bail!("{}'s {} is still working on the shared branch: wait for it, or stop it, then move the card again", s.code(), role.name());
                }
            }
            if s.placements.iter().any(|pl| pl.state.is_open()) {
                bail!("{} (sharing the branch) has an open merge: finish or cancel it first", s.code());
            }
        }
        let owners_of = |c: &CardMeta| self.projects.get(project).map(|p| Owners::of(c, p.state.cards.values())).unwrap_or_default();
        let mut owners = owners_of(&c);
        for s in carry.iter().filter(|_| own_only) {
            owners.and(owners_of(s));
        }
        if mode.is_none() {
            match merge::incoming(&ctx.primary, &ws.branch, &into, &owners, fork.as_deref(), untagged) {
                Ok(inc) if !inc.other.is_empty() || !sharers.is_empty() => {
                    let mut sharing = Vec::new();
                    let mut theirs = Vec::new();
                    for s in &sharers {
                        let commits = merge::incoming(&ctx.primary, &ws.branch, &into, &owners_of(s), fork.as_deref(), false).map(|i| i.own).unwrap_or_default();
                        sharing.push(SharingCard { id: s.id.clone(), code: s.code().to_string(), title: s.title.clone(), commits: commits.len() as u32 });
                        theirs.push((s.id.clone(), commits.into_iter().map(|c| c.hash).collect::<Vec<_>>()));
                    }
                    let mine: Vec<String> = inc.own.iter().map(|c| c.hash.clone()).collect();
                    let needs = merge::depends_on(&ctx.primary, &mine, &theirs);
                    self.send(client, &DaemonMsg::MergeChoice {
                        project: project.into(),
                        card: card.into(),
                        board: board.into(),
                        branch: into,
                        own: inc.own,
                        other: inc.other,
                        sharing,
                        needs,
                    });
                    return Ok(());
                }
                Ok(_) => {}
                Err(e) => warn!(project, card, "couldn't list the incoming commits: {e:#}"),
            }
        }
        if !self.busy.insert(busy_key(project, card)) {
            bail!("{card} is already being merged");
        }
        // The Worker and Reviewer (idle) and the dev server stop before a merge (rule 2);
        // a queued one stops waiting.
        self.dequeue(project, card, true);
        let (worker, reviewer) = (self.agent_for(project, AgentRole::Worker), self.agent_for(project, AgentRole::Reviewer));
        self.stop_agent(card, worker);
        self.stop_agent(card, reviewer);
        for s in &carry {
            self.dequeue(project, &s.id, true);
            self.stop_agent(&s.id, worker);
            self.stop_agent(&s.id, reviewer);
        }
        let dev_pid = self.dev_pid(card);
        // The first merge removes the worktree TaskTrail made (rule 6, 6.1 #2), once no
        // other card works in it any more.
        let first = !c.placements.iter().any(|pl| pl.state.is_in());
        let clean_up = first && ws.created && !ws.in_primary && sharers.iter().all(|s| carry.iter().any(|k| k.id == s.id));
        let with: Vec<CardId> = if own_only { carry.iter().map(|s| s.id.clone()).collect() } else { Vec::new() };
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
        let what = match (own_only, carry.is_empty()) {
            (true, true) => format!("only the task's own commits of {}", ws.branch),
            (true, false) => format!("the commits of {} and {} on {}", c.code(), carry.iter().map(|s| s.code()).collect::<Vec<_>>().join(", "), ws.branch),
            (false, true) => ws.branch.clone(),
            (false, false) => format!("{} (with {})", ws.branch, carry.iter().map(|s| s.code()).collect::<Vec<_>>().join(", ")),
        };
        timeline(&self.store, project, card, now(), "merge", &format!("merging {what} into {into}"));

        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        let shell = self.store.shell_log(&project, &card);
        tokio::task::spawn_blocking(move || {
            let _shell = tasktrail_core::proc::log_to(shell);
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
            let one = merge_lock(&ctx.primary);
            let result = (|| {
                // Merges in one repo run one after another: each starts from the branch as the
                // one before left it.
                let _one = one.lock().unwrap_or_else(|e| e.into_inner());
                // Only the task's own commits: picked onto a helper branch, merged from there.
                let from = if own_only {
                    let inc = merge::incoming(&ctx.primary, &ws.branch, &into, &owners, fork.as_deref(), untagged)?;
                    if inc.own.is_empty() {
                        bail!("{} has no commits of its own to bring into {into}", ws.branch);
                    }
                    let hashes: Vec<String> = inc.own.iter().map(|c| c.hash.clone()).collect();
                    let task_tip = tasktrail_core::proc::git(&ctx.primary, &["rev-parse", &ws.branch])?.trim().to_string();
                    let helper = merge::picked_branch(&ws.branch, &into);
                    match merge::pick_own(&ctx, &ws.branch, &into, &hashes, &mut progress)? {
                        Picking::Done(branch) => {
                            picked = Some(Picked { branch: branch.clone(), task_tip, picking: None, with: with.clone() });
                            branch
                        }
                        // A commit conflicts: the resolver takes it from here (23.6).
                        Picking::Conflicts { worktree, base, files, rest } => {
                            picked = Some(Picked { branch: helper, task_tip, picking: Some(rest), with: with.clone() });
                            return Ok((Outcome::Conflicts { worktree, base, files }, Vec::new()));
                        }
                    }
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
        let carry = self.carried(&project, &card, pl.picked.as_ref());
        let alone = self.sharers(&project, &card).iter().all(|s| carry.contains(&s.id));
        let clean_up = first && alone && ws.as_ref().is_some_and(|w| w.created && !w.in_primary);
        let home = (c.stage != CardStage::Merged)
            .then(|| self.project_mut(&project).ok()?.state.boards.iter().find(|b| matches!(&b.kind, BoardKind::Destination { branch: x, .. } if *x == branch)).map(|b| b.id.clone()))
            .flatten();
        let ctx = self.merge_ctx(&project)?;
        let events = self.events.clone();
        let store = self.store.clone();
        let shell = store.shell_log(&project, &card);
        tokio::task::spawn_blocking(move || {
            let _shell = tasktrail_core::proc::log_to(shell);
            let worktree = PathBuf::from(pl.merge_worktree.as_deref().unwrap_or_default());
            let what = if pl.picked.as_ref().is_some_and(|k| k.picking.is_some()) { "picking its commits for" } else { "merging into" };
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
                    Ok(n) => timeline(&store, &project, &card, now(), "resolved", &format!("{n} conflict(s) resolved in the built-in resolver, {what} {branch}")),
                    Err(e) => {
                        let message = format!("{card}: {e:#}");
                        let _ = events.blocking_send(Event::Merge(MergeEvent::ResolveFailed { client, project, card, message }));
                        return;
                    }
                }
            }
            let mut picked = pl.picked.clone();
            let base = pl.base.clone().unwrap_or_default();
            let result = (|| -> Result<Outcome> {
                // A pick waiting on its conflicts (23.6): go on with it, then merge the
                // helper branch as usual.
                let Some(rest) = picked.as_ref().and_then(|k| k.picking.clone()) else {
                    return merge::finish(&ctx, &worktree, &branch, &base);
                };
                let task = ws.as_ref().map(|w| w.branch.clone()).unwrap_or_default();
                let mut progress = |text: &str| {
                    let _ = events.blocking_send(Event::Merge(MergeEvent::Progress { client, project: project.clone(), card: card.clone(), text: text.into() }));
                };
                match merge::continue_pick(&ctx, &task, &branch, &worktree, &base, &rest)? {
                    Picking::Conflicts { worktree, base, files, rest } => {
                        if let Some(k) = picked.as_mut() {
                            k.picking = Some(rest);
                        }
                        Ok(Outcome::Conflicts { worktree, base, files })
                    }
                    Picking::Done(helper) => {
                        if let Some(k) = picked.as_mut() {
                            k.picking = None;
                            k.branch = helper.clone();
                        }
                        let tree = ws.as_ref().map(|w| PathBuf::from(&w.worktree));
                        merge::start(&ctx, &helper, &branch, tree.as_deref(), &mut progress)
                    }
                }
            })()
                .map(|outcome| {
                    let mut notes = Vec::new();
                    if let (true, Outcome::Merged { .. }, Some(ws)) = (clean_up, &outcome, &ws) {
                        notes.extend(merge::clean_up_task(&ctx.primary, Path::new(&ws.worktree)));
                    }
                    (outcome, notes)
                })
                .map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Merge(MergeEvent::Done { client, project, card, branch, home, picked, result }));
        });
        Ok(())
    }

    /// The sharing cards that move with `card` when its merge lands (23.6): all of them
    /// with the whole branch, the picked ones with only some commits.
    fn carried(&self, project: &str, card: &str, picked: Option<&Picked>) -> Vec<CardId> {
        match picked {
            Some(k) => k.with.clone(),
            None => self.sharers(project, card).into_iter().map(|s| s.id).collect(),
        }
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
                self.send(client, &DaemonMsg::MergeDone { project: project.clone(), card: card.clone() });
                if let Err(e) = self.merge_done(client, &project, &card, &branch, home, picked, result) {
                    self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
                }
            }
            MergeEvent::Refreshed { clients, project, cards, notes, moved, why } => {
                if let Err(e) = self.apply_checks(&project, cards) {
                    warn!(project, "placements not updated: {e:#}");
                }
                // A commit, checkout or merge may have changed a worktree's lockfile
                // (PLAN-31): the worktrees whose branch moved get their dependencies again
                // (34.3.2 item 7), all of them only when there was nothing to compare with.
                match moved {
                    Some(moved) if !moved.is_empty() => self.deps_after_refs(&project, Some(&moved)),
                    None if why == "refs" => self.deps_after_refs(&project, None),
                    _ => {}
                }
                for c in clients {
                    let text = match notes.first() {
                        Some(n) => format!("Branches checked ({n})"),
                        None => "Branches checked".into(),
                    };
                    self.send(c, &DaemonMsg::Notice { text });
                }
                // Asked again while it ran: once more, now.
                if let Some(again) = self.branch_checks.remove(&project).and_then(|f| f.again) {
                    if self.projects.contains_key(&project) {
                        if let Err(e) = self.start_branch_check(again.clients, &project, again.fetch, again.why) {
                            warn!(project, "branches not checked: {e:#}");
                        }
                    }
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
                let what = if picked.as_ref().is_some_and(|k| k.picking.is_some()) { "picking its commits for" } else { "merging into" };
                timeline(&self.store, project, card, at, "conflicts", &format!("{count} conflicted file(s) {what} {branch}: {}", files.join(", ")));
                let text = format!("{card}: {count} conflict(s) {what} {branch}. On the card: R resolves them (E in the editor), C goes on once resolved, X cancels");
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
        // The cards moving with it, worked out before its own placement changes.
        let carry = if placement.state.is_in() { self.carried(project, card, picked.as_ref()) } else { Vec::new() };
        let placement = Placement { picked, ..placement };
        let merged = placement.state.is_in();
        if merged {
            // The resolver's saved choices are done with.
            let _ = std::fs::remove_file(crate::resolve::saved_path(&self.store.card_dir(project, card), branch));
        }
        self.set_placement(project, card, placement.clone())?;
        if let (true, Some(home)) = (merged, home) {
            self.move_home(project, card, &home)?;
        }
        if merged {
            self.merge_linked(client, project, card, branch)?;
        }
        let mut text = text;
        if merged && !carry.is_empty() {
            let moved = self.carry_along(project, card, &carry, &placement)?;
            if !moved.is_empty() {
                text.push_str(&format!(" · {} moved with it (sharing the branch)", moved.join(", ")));
            }
        }
        info!(project, card, branch, "{text}");
        self.send(client, &DaemonMsg::Notice { text });
        Ok(())
    }

    /// Sharing cards whose work landed with `card`'s merge (23.6) get the same placement
    /// and move to the same board. Returns their codes.
    fn carry_along(&mut self, project: &str, card: &str, carry: &[CardId], placement: &Placement) -> Result<Vec<String>> {
        let code = self.projects.get(project).and_then(|p| p.state.cards.get(card)).map(|c| c.code().to_string()).unwrap_or_else(|| card.to_string());
        let home = self.projects.get(project).and_then(|p| p.state.cards.get(card)).map(|c| c.home_board.clone());
        let mut moved = Vec::new();
        for id in carry {
            let Some(other) = self.projects.get(project).and_then(|p| p.state.cards.get(id)).cloned() else { continue };
            let pl = Placement { picked: placement.picked.clone().map(|k| Picked { with: Vec::new(), ..k }), ..placement.clone() };
            self.set_placement(project, id, pl)?;
            timeline(&self.store, project, id, now(), "merged", &format!("merged into {} with {code} (sharing the branch)", placement.branch));
            if other.stage != CardStage::Merged {
                if let Some(home) = &home {
                    if let Err(e) = self.move_home(project, id, home) {
                        warn!(project, card = id, "not moved with {card}: {e:#}");
                    }
                }
            }
            moved.push(other.code().to_string());
        }
        Ok(moved)
    }

    /// The card now lives on a destination board (its stage becomes Merged).
    fn move_home(&mut self, project: &str, card: &str, board: &str) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let guest = p.state.cards.get(card).and_then(|c| c.guest_here()).map(|g| g.role);
        let (meta, from) = p.state.move_card(card, board, None, now())?;
        store.save_card(project, &meta)?;
        store.save_boards(&p.state)?;
        let boards = p.state.boards.clone();
        let home = meta.home_board.clone();
        self.notify(project, &[
            DaemonMsg::CardChanged { project: project.into(), card: meta },
            DaemonMsg::BoardsChanged { project: project.into(), boards },
        ]);
        if from != home {
            if let Some(role) = guest {
                self.leave_board(project, card, role);
            }
            self.on_moved(project, card, &from, &home);
            self.guest_arrives(project, card);
            self.parent_follows(project, card);
        }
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
        self.refresh_placements_for(client, project, fetch, if fetch { "fetch" } else { "merge" })
    }

    /// As [`Daemon::refresh_placements`], saying why for the timing lines: `refs` (a settled
    /// ref change), `open`, `merge` or `fetch`.
    pub(crate) fn refresh_placements_for(&mut self, client: Option<ClientId>, project: &str, fetch: bool, why: &'static str) -> Result<()> {
        // One check per project at a time (PLAN-34 34.3.2 item 4): a trigger while one runs
        // marks it to run again once, and returns.
        if let Some(flight) = self.branch_checks.get_mut(project) {
            let again = flight.again.get_or_insert_with(|| Again { why, ..Default::default() });
            again.fetch |= fetch;
            again.clients.extend(client);
            return Ok(());
        }
        self.start_branch_check(client.into_iter().collect(), project, fetch, why)
    }

    fn start_branch_check(&mut self, clients: Vec<ClientId>, project: &str, fetch: bool, why: &'static str) -> Result<()> {
        let _timed = tasktrail_core::metrics::timer("refresh_placements");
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
        // Only what the check needs of each card, not the whole card (finding 6).
        let cards: Vec<CardGit> = p.state.cards.values().filter_map(CardGit::of).collect();
        let events = self.events.clone();
        let project = project.to_string();
        let facts = self.git_facts.clone();
        self.branch_checks.insert(project.clone(), CheckFlight::default());
        self.git_lane.run(move || {
            // The whole check, start to end, and the git processes it started (PLAN-34 34.3.9).
            let (started, git0) = (tasktrail_core::metrics::start(), tasktrail_core::metrics::git_here());
            // A check that panics still ends its flight, or the project is never checked again.
            let work = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check_branches(&facts, &dir, &destinations, &cards, fetch)));
            let (checks, notes, moved) = work.unwrap_or_else(|_| (Vec::new(), vec!["the check failed".to_string()], Some(HashSet::new())));
            if let Some(t) = started {
                let git = tasktrail_core::metrics::git_here() - git0;
                tasktrail_core::metrics::took("branch_check", t, format_args!("why={why} cards={} dests={} git={git}", cards.len(), destinations.len()));
            }
            let _ = events.blocking_send(Event::Merge(MergeEvent::Refreshed { clients, project, cards: checks, notes, moved, why }));
        });
        Ok(())
    }

    fn apply_checks(&mut self, project: &str, checks: Vec<CardCheck>) -> Result<()> {
        let store = self.store.clone();
        let at = now();
        let p = self.project_mut(project)?;
        let mut changed = Vec::new();
        // Work now on origin in the task's source branch: its VivaOS card is ready for test.
        let mut on_source = Vec::new();
        for check in checks {
            let Some(c) = p.state.cards.get_mut(&check.card) else { continue };
            let source = c.workspace.as_ref().and_then(source_branch);
            let before = c.placements.clone();
            for (branch, count) in &check.conflicts {
                // The check ran off the event loop: the merge may have finished meanwhile.
                if let Some(pl) = c.placements.iter_mut().find(|p| p.branch == *branch && matches!(p.state, PlacementState::Conflicts { .. })) {
                    pl.state = PlacementState::Conflicts { count: *count };
                }
            }
            for branch in &check.pushed {
                if let Some(pl) = c.placements.iter_mut().find(|p| p.branch == *branch) {
                    if let PlacementState::Merged { commit } = &pl.state {
                        pl.state = PlacementState::Pushed { commit: commit.clone() };
                        timeline(&store, project, &c.id, at, "pushed", &format!("the merge into {branch} is on origin"));
                        if source.as_deref() == Some(branch.as_str()) {
                            on_source.push((c.id.clone(), branch.clone()));
                        }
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
                        // Merged outside TaskTrail (a merge request, say) and on origin.
                        if presence.origin && source.as_deref() == Some(branch.as_str()) {
                            on_source.push((c.id.clone(), branch.clone()));
                        }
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
        for (card, branch) in on_source {
            self.sync_tracker_status(project, &card, crate::tracker::StatusMove::Pushed { branch });
        }
        Ok(())
    }
}

/// The branch the task's work started from: the one its new branch was made from, else
/// the one its fork point is on.
fn source_branch(ws: &tasktrail_core::model::Workspace) -> Option<String> {
    match &ws.origin {
        tasktrail_core::model::WorkspaceOrigin::NewFromSource { source } => Some(source.clone()),
        tasktrail_core::model::WorkspaceOrigin::Existing => ws.fork_point.as_ref().map(|f| f.branch.clone()),
    }
    .map(|b| b.strip_prefix("origin/").map(str::to_string).unwrap_or(b))
    .filter(|b| !b.trim().is_empty())
}

//! Workspaces and dev servers in the daemon (PLAN.md, Steps 2 and 4).
//!
//! git, setup providers and port checks run on blocking threads; their results come
//! back to the event loop as [`WorkEvent`]s, which change cards and tell the windows.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{now, AgentRole, BoardKind, CardStage, Linked, Workspace, WIP};
use tasktrail_proto::{
    BranchList, CardId, ClientMsg, DaemonMsg, OpenTarget, ProjectId, SessionId, WorkChoice,
};
use tasktrail_core::settings::SetupProvider;
use tasktrail_setup::{commit_hook, dev, mother, Choice, Ctx};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{ClientId, Daemon, Event, SessionExtra};

/// How long to wait for a new dev server's port before giving up on opening the browser.
const DEV_START_WAIT: Duration = Duration::from_secs(180);

pub enum WorkEvent {
    Branches { client: ClientId, project: ProjectId, card: CardId, result: Result<BranchList, String> },
    RepoBranches { client: ClientId, project: ProjectId, result: Result<BranchList, String> },
    /// `client`: who asked; `None`: TaskTrail did it by itself, and every window hears.
    Progress { client: Option<ClientId>, project: ProjectId, card: CardId, text: String },
    /// How far a worktree is that TaskTrail makes by itself.
    Making { project: ProjectId, card: CardId, text: String },
    /// The editor command ran for the card's worktree: the timeline says so (29.7 A).
    EditorOpened { project: ProjectId, card: CardId, editor: String },
    Started {
        client: Option<ClientId>,
        project: ProjectId,
        card: CardId,
        prefix: Option<String>,
        /// The source branch of a new branch, remembered for next time.
        source: Option<String>,
        /// Why the worktree was made again, if it was: a merged card going back to Work in
        /// Progress (Step 7), or a worktree folder that went missing.
        remade: Option<Remade>,
        /// The card stays where it is (a clone on Planning) instead of going to Work in
        /// Progress.
        stay: bool,
        result: Result<(Workspace, Vec<String>), String>,
    },
    DevReady { client: ClientId, project: ProjectId, card: CardId, result: Result<DevPlan, String> },
    /// The branch TaskTrail made by itself when the Planner finished (PLAN.md, 23.1).
    /// `stay`: made for planning, the card stays on Planning (see `auto_workspace`).
    AutoStarted { project: ProjectId, card: CardId, prefix: String, source: String, stay: bool, result: Result<(Workspace, Vec<String>), String> },
    Notice { client: ClientId, text: String },
    /// A worktree's shared dependencies changed (PLAN-31).
    Deps { project: ProjectId, card: CardId, ws: Box<Workspace> },
    DepsStatus { client: ClientId, project: ProjectId, status: tasktrail_proto::DepsStatusView },
    /// Old store folders that cleanup emptied.
    DepsDrained { dirs: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remade {
    Reopen,
    Missing,
}

pub struct DevPlan {
    ws: Workspace,
    command: String,
    notes: Vec<String>,
    /// The port already answers: only the browser opens.
    already: bool,
    /// From the environment's env file, as `wtk open` passes them (`with-env.js`).
    env: Vec<(String, String)>,
    /// The group's mother, started first when the card's repo is one of its children.
    mother: Option<Box<MotherPlan>>,
}

/// The mother's dev server for a child's card: its worktree of the same branch.
pub struct MotherPlan {
    /// The group's name for it.
    name: String,
    /// Its primary checkout.
    repo: String,
    ws: Workspace,
    /// `None`: it runs already (its port answers), so it isn't started.
    command: Option<String>,
    env: Vec<(String, String)>,
}

/// The title of a mother's dev server started for `card`: `dev · <card> · <mother> on <port>`.
fn mother_title(card: &str, name: &str, port: Option<u32>) -> String {
    let on = port.map(|p| format!(" on {p}")).unwrap_or_default();
    format!("{}{card} · {name}{on}", tasktrail_proto::DEV_TITLE)
}

/// Ends what is left of the dev servers `kill_dev` killed: the shell's children (node, ...)
/// don't go with it on Windows. Returns how many programs were stopped.
pub(crate) fn end_dev(stops: &[(Option<u32>, Option<u32>)]) -> usize {
    let mut stopped = 0;
    for (pid, port) in stops {
        if let Some(pid) = pid {
            dev::kill_tree(*pid);
            stopped += 1;
        }
        stopped += port.map(dev::stop_port).unwrap_or(0);
    }
    stopped
}

/// The port in a mother's dev server title.
fn mother_title_port(title: &str) -> Option<u32> {
    title.rsplit_once(" on ").and_then(|(_, p)| p.parse().ok())
}

/// The dev command, after the install command when it hasn't run in the worktree yet.
fn with_install(ctx: &Ctx, ws: &Workspace, command: String) -> String {
    match &ctx.settings.install {
        Some(install) if !ws.installed && !install.trim().is_empty() => format!("{install} && {command}"),
        _ => command,
    }
}

/// The mother's worktree of the child's branch (found or made), both worktrees' env files
/// pointing at each other's port, and its dev command unless it runs already. Off the
/// event loop.
fn mother_plan(ctx: &Ctx, ws: &Workspace, name: &str, mctx: &Ctx, destinations: &[String], installed: bool) -> Result<(MotherPlan, Vec<String>)> {
    let (mut mws, made) = mother::workspace(mctx, ws, destinations)?;
    let mut notes: Vec<String> = made.into_iter().map(|n| format!("{name}: {n}")).collect();
    // A worktree TaskTrail didn't just make was set up by whoever made it.
    mws.installed |= installed || !mws.created;
    notes.extend(mother::sync_ports(ctx, ws, mctx, &mws)?);
    let command = match mws.port.is_some_and(dev::is_listening) {
        true => None,
        false => Some(with_install(
            mctx,
            &mws,
            dev::command(mctx, &mws).with_context(|| format!("{name} (the mother) has no way to start: give it a dev command in its own project settings, or as its dev command in the linked group"))?,
        )),
    };
    let env = dev::env_vars(mctx, &mws);
    Ok((MotherPlan { name: name.to_string(), repo: mctx.primary.display().to_string().replace('\\', "/"), ws: mws, command, env }, notes))
}

/// What the timeline calls the editor the command opens: `code -n {path}` is VS Code.
fn editor_name(template: &str) -> String {
    let program = template.split_whitespace().next().unwrap_or("");
    let program = program.trim_matches('"').replace('\\', "/");
    let base = program.rsplit('/').next().unwrap_or("").to_lowercase();
    let base = base.strip_suffix(".exe").or_else(|| base.strip_suffix(".cmd")).unwrap_or(&base).to_string();
    match base.as_str() {
        "code" | "code-insiders" => "VS Code".into(),
        "cursor" => "Cursor".into(),
        "codium" => "VSCodium".into(),
        "" => "the editor".into(),
        other => format!("the editor ({other})"),
    }
}

fn key(project: &str, card: &str) -> String {
    format!("{project}/{card}")
}

impl Daemon {
    pub(crate) fn on_work_message(&mut self, client: ClientId, msg: ClientMsg) {
        let result = match msg {
            ClientMsg::GetBranches { project, card } => self.get_branches(client, project, card),
            ClientMsg::ListBranches { project } => self.list_branches(client, project),
            ClientMsg::StartWork { project, card, choice } => self.start_work(client, project, card, choice, false),
            ClientMsg::CloneCard { project, card, choice } => self.clone_card(client, project, card, choice),
            ClientMsg::PrepareWork { project, card, choice, cols, rows } => self.prepare_work(client, project, card, choice, cols, rows),
            ClientMsg::RunDev { project, card } => self.run_dev(client, project, card),
            ClientMsg::StopDev { project, card } => self.stop_dev(client, &project, &card),
            ClientMsg::GetDevUrl { project, card } => {
                self.send_dev_url(client, project, card);
                Ok(())
            }
            ClientMsg::OpenWorkspace { project, card, target } => self.open_workspace(client, &project, &card, target),
            ClientMsg::RecreateWorktree { project, card } => self.remake(Some(client), &project, &card, Remade::Missing),
            ClientMsg::RunChecks { project, card } => {
                self.set_check_tries(&project, &card, 0);
                self.run_checks(Some(client), &project, &card, false)
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
        }
    }

    /// What the setup engine needs: the project's settings, global settings and groups,
    /// destination branches in board order, and which card works on which branch.
    pub(crate) fn work_ctx(&mut self, project: &str) -> Result<(Ctx, Vec<String>, HashMap<String, CardId>)> {
        let global = self.store.global_settings();
        let groups = self.store.groups()?;
        let data_dir = self.store.data_dir().to_path_buf();
        let p = self.project_mut(project)?;
        let meta = &p.state.meta;
        let deps = tasktrail_setup::deps::DepsCtx { repo_id: meta.id.clone(), name: meta.name.clone(), data_dir, holder: String::new() };
        let ctx = Ctx {
            primary: meta.repo_path.clone().into(),
            origin: meta.origin.clone(),
            settings: meta.settings.clone(),
            global,
            groups,
            deps,
        };
        let destinations = p
            .state
            .boards
            .iter()
            .filter_map(|b| match &b.kind {
                BoardKind::Destination { branch, .. } => Some(branch.clone()),
                _ => None,
            })
            .collect();
        let linked = p
            .state
            .cards
            .values()
            .filter_map(|c| c.workspace.as_ref().map(|w| (w.branch.clone(), c.id.clone())))
            .collect();
        Ok((ctx, destinations, linked))
    }

    fn card_workspace(&mut self, project: &str, card: &str) -> Result<Workspace> {
        let p = self.project_mut(project)?;
        let c = p.state.cards.get(card).with_context(|| format!("no card {card}"))?;
        c.workspace.clone().with_context(|| format!("{card} has no workspace yet: move it to Work in Progress first"))
    }

    /// The card's workspace, with its folder there to work in.
    pub(crate) fn ready_workspace(&mut self, project: &str, card: &str) -> Result<Workspace> {
        let ws = self.card_workspace(project, card)?;
        if !std::path::Path::new(&ws.worktree).exists() {
            self.check_worktrees(project);
            bail!("{card}'s worktree folder {} is gone: w makes it again from {}", ws.worktree, ws.branch);
        }
        Ok(ws)
    }

    fn get_branches(&mut self, client: ClientId, project: ProjectId, card: CardId) -> Result<()> {
        let (ctx, destinations, mut linked) = self.work_ctx(&project)?;
        linked.retain(|_, c| *c != card);
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let result = tasktrail_setup::branch_list(&ctx, &linked, &destinations).map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Work(WorkEvent::Branches { client, project, card, result }));
        });
        Ok(())
    }

    /// Every branch of the repo, for a new branch column; ones with a column already left out.
    fn list_branches(&mut self, client: ClientId, project: ProjectId) -> Result<()> {
        let (ctx, destinations, linked) = self.work_ctx(&project)?;
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let result = tasktrail_setup::branch_list(&ctx, &linked, &destinations)
                .map(|mut list| {
                    list.branches.retain(|b| !destinations.contains(&b.name));
                    list
                })
                .map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Work(WorkEvent::RepoBranches { client, project, result }));
        });
        Ok(())
    }

    /// A clone of the card on Planning (see `ClientMsg::CloneCard`): the card with its story
    /// and plan, then its worktree from `choice`; it stays on Planning.
    fn clone_card(&mut self, client: ClientId, project: ProjectId, from: CardId, choice: WorkChoice) -> Result<()> {
        if matches!(choice, WorkChoice::Share { .. }) {
            bail!("a clone works on a branch of its own: choose its source branch (or an existing branch)");
        }
        let store = self.store.clone();
        let p = self.project_mut(&project)?;
        let original = p.state.cards.get(&from).with_context(|| format!("no card {from}"))?.clone();
        let code = original.code().to_string();
        if let (WorkChoice::Existing { branch, .. }, Some(ws)) = (&choice, &original.workspace) {
            if *branch == ws.branch {
                bail!("{code} works on {branch}: its clone needs another branch");
            }
        }
        let at = now();
        let card = p.state.clone_card(&from, at)?;
        let id = card.id.clone();
        let story = store.read_story(&project, &from);
        let card = p.state.set_has_story(&id, !story.trim().is_empty())?;
        store.save_new_card(&project, &card)?;
        store.save_boards(&p.state)?;
        store.write_story(&project, &id, &story)?;
        // The original's plan is the clone's first draft: its Planner adapts it.
        if let Some(plan) = store.read_plan(&project, &from).filter(|p| !p.trim().is_empty()) {
            tasktrail_core::channel::post(&store.card_dir(&project, &id), AgentRole::Planner.name(), tasktrail_core::channel::Topic::Plan, &plan)?;
        }
        let boards = p.state.boards.clone();
        timeline(&store, &project, &id, at, "created", &format!("clone of {code}: the same task, done again on another branch"));
        timeline(&store, &project, &from, at, "cloned", &format!("cloned to {id}, to do it again on another branch"));
        info!(project, card = id, from, "cloned");
        self.notify(&project, &[
            DaemonMsg::CardChanged { project: project.clone(), card },
            DaemonMsg::BoardsChanged { project: project.clone(), boards },
        ]);
        self.send(client, &DaemonMsg::WorkProgress { project: project.clone(), card: id.clone(), text: format!("clone of {code}: creating the worktree…") });
        self.start_work(client, project, id, choice, true)
    }

    /// The worktree of a card on Planning, chosen in the Workspace dialog: it stays on
    /// Planning, and its Planner starts there once the worktree is made.
    fn prepare_work(&mut self, client: ClientId, project: ProjectId, card: CardId, choice: WorkChoice, cols: u16, rows: u16) -> Result<()> {
        let c = self.projects.get(&project).and_then(|p| p.state.cards.get(&card)).with_context(|| format!("no card {card}"))?;
        if c.stage != CardStage::Planning {
            bail!("{card} is past Planning: its branch is made when it moves to Work in Progress");
        }
        if c.workspace.is_some() {
            bail!("{card} has its worktree already: c starts its Planner");
        }
        let after = crate::agents::AfterRemake { role: AgentRole::Planner, cols, rows, client: Some(client) };
        self.after_remake.insert(key(&project, &card), after);
        // Being made already (asked before the window left the project, say): the Planner
        // starts in that one.
        if self.making.contains_key(&key(&project, &card)) {
            self.send_making(client, &project);
            self.send(client, &DaemonMsg::Notice { text: format!("{card}'s worktree is already being made: its Planner starts there when it is ready") });
            return Ok(());
        }
        let shared = matches!(choice, WorkChoice::Share { .. });
        let result = self.start_work(client, project.clone(), card.clone(), choice, true);
        if result.is_err() {
            self.after_remake.remove(&key(&project, &card));
        } else if shared {
            // Nothing to make: the Planner starts at once.
            self.started_after_remake(&project, &card, Ok(()));
        }
        result
    }

    pub(crate) fn start_work(&mut self, client: ClientId, project: ProjectId, card: CardId, choice: WorkChoice, stay: bool) -> Result<()> {
        if let WorkChoice::Share { card: with } = &choice {
            return self.share_workspace(client, project, card, with, stay);
        }
        // A delete still removing this folder or branch name: the workspace waits for it
        // instead of failing (PLAN-32 32.3.8).
        if let Ok((ctx, _, _)) = self.work_ctx(&project) {
            let branch = match &choice {
                WorkChoice::New { branch, .. } | WorkChoice::Existing { branch, .. } => branch.clone(),
                WorkChoice::Share { .. } => String::new(),
            };
            let folder = tasktrail_setup::workspace::worktree_path(&ctx, &branch);
            let new_branch = matches!(choice, WorkChoice::New { .. });
            if let Some((job, by)) = self.reserved_by(Some(&folder), &ctx.primary, new_branch.then_some(branch.as_str())) {
                let text = format!("{by}'s delete is still removing this folder or branch: {card}'s workspace starts when it is done");
                info!(project, card, job, "workspace waits for a delete");
                self.jobs.waiting.entry(job).or_default().push(crate::jobs::WaitingStart { project: project.clone(), card: card.clone(), choice, stay, client });
                self.notify(&project, &[DaemonMsg::WorkProgress { project: project.clone(), card: card.clone(), text: text.clone() }, DaemonMsg::Notice { text }]);
                return Ok(());
            }
        }
        if !self.begin_making(&project, &card) {
            bail!("{card}'s workspace is already being made");
        }
        let made = self.work_ctx(&project);
        let (ctx, destinations, _) = match made {
            Ok(m) => m,
            Err(e) => {
                self.end_making(&project, &card);
                return Err(e);
            }
        };
        let mut ctx = ctx;
        ctx.deps.holder = card.to_string();
        let (choice, prefix, source) = match choice {
            WorkChoice::New { source, branch, prefix } => (Choice::New { source: source.clone(), branch }, Some(prefix), Some(source)),
            WorkChoice::Existing { branch, use_primary } => (Choice::Existing { branch, use_primary }, None, None),
            WorkChoice::Share { .. } => unreachable!("shared above"),
        };
        let events = self.events.clone();
        let tasktrail_exe = tasktrail_core::paths::sibling_exe("tasktrail");
        let worktree_card = self.worktree_card_job(&project, &card);
        let shell = self.store.shell_log(&project, &card);
        tokio::task::spawn_blocking(move || {
            let _shell = tasktrail_core::proc::log_to(shell);
            let mut progress = |text: &str| {
                let _ = events.blocking_send(Event::Work(WorkEvent::Progress {
                    client: Some(client),
                    project: project.clone(),
                    card: card.clone(),
                    text: text.to_string(),
                }));
            };
            let result = make_workspace(&ctx, &choice, &destinations, &tasktrail_exe, worktree_card.as_ref(), &mut progress);
            let result = result.map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Work(WorkEvent::Started { client: Some(client), project, card, prefix, source, remade: None, stay, result }));
        });
        Ok(())
    }

    /// The card works in another card's worktree, on its branch (PLAN.md, 23.6): nothing
    /// is made, the workspace is the same. One agent at a time works there.
    fn share_workspace(&mut self, client: ClientId, project: ProjectId, card: CardId, with: &str, stay: bool) -> Result<()> {
        if with == card {
            bail!("{card} can't share its own worktree");
        }
        let p = self.project_mut(&project)?;
        let me = p.state.cards.get(&card).with_context(|| format!("no card {card}"))?;
        let own = me.workspace.clone();
        let other = p.state.cards.get(with).with_context(|| format!("no card {with}"))?;
        let code = other.code().to_string();
        let Some(ws) = other.workspace.clone() else { bail!("{code} has no worktree to share yet") };
        if other.stage == CardStage::Merged {
            bail!("{code} is merged: its worktree is done with");
        }
        if ws.in_primary {
            bail!("{code} works in the main checkout: only a worktree of its own can be shared");
        }
        if ws.missing || !std::path::Path::new(&ws.worktree).exists() {
            bail!("{code}'s worktree folder {} is gone: w on {code} makes it again first", ws.worktree);
        }
        // A card with a worktree of its own it hasn't used yet (made for its Planner) joins
        // the other one instead (PLAN-36): its own goes.
        let old = match own {
            Some(own) if own.same_worktree(&ws) => bail!("{card} works in {code}'s worktree already"),
            Some(own) => Some(self.can_leave_workspace(&project, &card, &own)?),
            None => None,
        };
        let mut notes = vec![match self.worktree_limit(&project) {
            Some(1) => format!("joined {code}'s worktree: its agents take turns there"),
            _ => format!("joined {code}'s worktree"),
        }];
        self.adopt_workspace(&project, &card, ws, None, None, None, stay)?;
        if let Some(old) = old {
            notes.push(format!("its own worktree {} goes", old.worktree.as_ref().map(|w| w.display().to_string()).unwrap_or_default()));
            self.leave_workspace(&project, &card, old);
        }
        timeline(&self.store, &project, &card, now(), "workspace", &format!("shares {code}'s worktree"));
        timeline(&self.store, &project, with, now(), "workspace", &format!("{card} shares this worktree"));
        self.send(client, &DaemonMsg::WorkDone { project, card, notes });
        Ok(())
    }

    /// Whether `card` may give up its own worktree to join another card's (PLAN-36): only
    /// one it hasn't worked in. Its branch has no commits of its own, the worktree has no
    /// uncommitted changes, nothing runs there, no other card works there, and the card
    /// has no linked repos. What to remove comes back.
    fn can_leave_workspace(&mut self, project: &str, card: &str, own: &Workspace) -> Result<tasktrail_setup::cleanup::Target> {
        let c = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned().with_context(|| format!("no card {card}"))?;
        if !c.linked.is_empty() {
            bail!("{card} works in linked repos too: it keeps its own worktrees");
        }
        if let Some(other) = self.sharers(project, card).first() {
            bail!("{} works in {card}'s worktree too: it keeps it", other.code());
        }
        if self.sessions.values().any(|s| s.info.card.as_deref() == Some(card) && s.pty.is_some()) {
            bail!("{card} has an agent or dev server running in its own worktree: stop it first");
        }
        let repo = std::path::PathBuf::from(&self.project_mut(project)?.state.meta.repo_path);
        if own.created && !own.in_primary && !own.missing && std::path::Path::new(&own.worktree).is_dir() {
            let tree = std::path::Path::new(&own.worktree);
            let changed = tasktrail_core::proc::git(tree, &["status", "--porcelain", "--untracked-files=no"]).map_or(true, |o| !o.trim().is_empty());
            if changed {
                bail!("{card}'s own worktree has uncommitted changes: commit or drop them first");
            }
        }
        let made_branch = matches!(own.origin, tasktrail_core::model::WorkspaceOrigin::NewFromSource { .. });
        if made_branch {
            let Some(fork) = own.fork_point.as_ref() else { bail!("{card}'s branch {} may have work of its own: it keeps it", own.branch) };
            let range = format!("{}..refs/heads/{}", fork.commit, own.branch);
            let count = tasktrail_core::proc::git(&repo, &["rev-list", "--count", &range]).ok().and_then(|o| o.trim().parse::<u32>().ok());
            if count != Some(0) {
                bail!("{card} has commits of its own on {}: it keeps its worktree", own.branch);
            }
        }
        let destinations = self.destinations(project)?;
        self.dequeue(project, card, true);
        Ok(tasktrail_setup::cleanup::Target {
            repo,
            // Only a branch TaskTrail made for it, with nothing on it, goes too.
            branch: if made_branch { own.branch.clone() } else { String::new() },
            worktree: (own.created && !own.in_primary).then(|| std::path::PathBuf::from(&own.worktree)),
            created: own.created,
            in_primary: own.in_primary,
            helpers: vec![],
            destinations,
            landed_as_copies: false,
            shared_with: vec![],
        })
    }

    /// Removes the worktree (and branch) a card left for another card's (PLAN-36), off the
    /// event loop: a worktree's files can take a while to go. What happened goes on the
    /// card's timeline.
    fn leave_workspace(&mut self, project: &str, card: &str, old: tasktrail_setup::cleanup::Target) {
        let store = self.store.clone();
        let registry = store.global_settings().port_registry_path();
        let (project, card) = (project.to_string(), card.to_string());
        tokio::task::spawn_blocking(move || {
            let branch = !old.branch.is_empty();
            let removed = tasktrail_setup::cleanup::remove(&old, branch, true, registry.as_deref());
            let text = if removed.notes.is_empty() { "its own worktree was removed".to_string() } else { removed.notes.join("; ") };
            info!(project, card, "left its own worktree: {text}");
            timeline(&store, &project, &card, now(), "workspace", &format!("left its own worktree: {text}"));
        });
    }

    /// Reopen: a merged card goes back to Work in Progress. Its worktree, removed after
    /// the first merge, is made again from the task branch; the fork point stays.
    pub(crate) fn reopen(&mut self, client: ClientId, project: &str, card: &str) -> Result<()> {
        self.remake(Some(client), project, card, Remade::Reopen)
    }

    /// Makes the card's worktree again from its branch (the fork point stays). `client`:
    /// who asked (`None`: an agent's start found the folder gone).
    pub(crate) fn remake(&mut self, client: Option<ClientId>, project: &str, card: &str, why: Remade) -> Result<()> {
        let old = self.card_workspace(project, card)?;
        if !self.begin_making(project, card) {
            bail!("{card}'s workspace is already being made");
        }
        let made = self.work_ctx(project);
        let (ctx, destinations, _) = match made {
            Ok(m) => m,
            Err(e) => {
                self.end_making(project, card);
                return Err(e);
            }
        };
        let mut ctx = ctx;
        ctx.deps.holder = card.to_string();
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        let shell = self.store.shell_log(&project, &card);
        tokio::task::spawn_blocking(move || {
            let _shell = tasktrail_core::proc::log_to(shell);
            let mut progress = |text: &str| {
                let _ = events.blocking_send(Event::Work(WorkEvent::Progress { client, project: project.clone(), card: card.clone(), text: text.to_string() }));
            };
            // A folder deleted by hand is still in git's list until pruned: the worktree
            // would look made already.
            if let Err(e) = tasktrail_core::proc::git(&ctx.primary, &["worktree", "prune"]) {
                warn!("git worktree prune: {e:#}");
            }
            let choice = Choice::Existing { branch: old.branch.clone(), use_primary: false };
            let result = tasktrail_setup::start(&ctx, &choice, &destinations, &mut progress)
                .map(|(mut ws, notes)| {
                    ws.fork_point = old.fork_point.clone().or(ws.fork_point);
                    (ws, notes)
                })
                .map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Work(WorkEvent::Started { client, project, card, prefix: None, source: None, remade: Some(why), stay: false, result }));
        });
        Ok(())
    }

    fn run_dev(&mut self, client: ClientId, project: ProjectId, card: CardId) -> Result<()> {
        let ws = self.ready_workspace(&project, &card)?;
        if self.dev_session(&card).is_some() {
            bail!("{card}'s dev server is already running (l shows its output)");
        }
        let (mut ctx, destinations, _) = self.work_ctx(&project)?;
        ctx.deps.holder = card.clone();
        // A child of a linked group runs with its mother (unless this card runs it already).
        let mother = mother::of(&ctx).filter(|_| self.mother_sessions(&card).is_empty());
        let mctx = mother.as_ref().and_then(|m| m.repo.as_ref()).map(|r| crate::linked::ctx_for(&self.store, &ctx, r));
        let mother_installed = mother.as_ref().is_some_and(|m| {
            self.projects
                .get(&project)
                .and_then(|p| p.state.cards.get(&card))
                .is_some_and(|c| c.linked.iter().any(|l| l.project == m.name && l.workspace.installed))
        });
        let events = self.events.clone();
        let shell = self.store.shell_log(&project, &card);
        tokio::task::spawn_blocking(move || {
            let _shell = tasktrail_core::proc::log_to(shell);
            let result = (|| {
                let mut ws = ws;
                // Ports and env files again, as `wtk open` does.
                let mut notes = tasktrail_setup::refresh(&ctx, &mut ws)?;
                // Shared dependencies replace the install-once prefix: a cheap key check,
                // and the matching copy (or an install) when the lockfile changed (PLAN-31).
                if tasktrail_setup::deps::wanted(&ctx, &ws) {
                    let before = ws.installed;
                    ws.installed = false;
                    let adopt = matches!(ws.provider, SetupProvider::Script | SetupProvider::Worktrunk);
                    let mut progress = |text: &str| {
                        let _ = events.blocking_send(Event::Work(WorkEvent::Progress { client: Some(client), project: project.clone(), card: card.clone(), text: text.to_string() }));
                    };
                    notes.extend(tasktrail_setup::deps::for_workspace(&ctx, &mut ws, adopt, false, &mut progress));
                    if !ws.installed {
                        match ws.deps.as_ref().and_then(|d| d.note.clone()) {
                            Some(failed) if failed.starts_with("dependencies not set up") => bail!("{failed}"),
                            _ => ws.installed = before,
                        }
                    }
                }
                let mother = match (mother, mctx) {
                    (None, _) => None,
                    (Some(m), None) => {
                        notes.push(format!("{} (the mother project) has no checkout on this machine: not started", m.name));
                        None
                    }
                    (Some(m), Some(mctx)) => match mother_plan(&ctx, &ws, &m.name, &mctx, &destinations, mother_installed) {
                        Ok((plan, more)) => {
                            notes.extend(more);
                            Some(Box::new(plan))
                        }
                        Err(e) => {
                            notes.push(format!("{} (the mother project) not started: {e:#}", m.name));
                            None
                        }
                    },
                };
                let command = with_install(&ctx, &ws, dev::command(&ctx, &ws)?);
                let already = ws.port.is_some_and(dev::is_listening);
                let env = dev::env_vars(&ctx, &ws);
                Ok::<_, anyhow::Error>(DevPlan { ws, command, notes, already, mother, env })
            })()
            .map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Work(WorkEvent::DevReady { client, project, card, result }));
        });
        Ok(())
    }

    /// The card's running dev server session, titled `dev · <card>`: the card's agents,
    /// Commit & log sessions and its mother's dev server are the card's too, but aren't it.
    pub(crate) fn dev_session(&self, card: &str) -> Option<SessionId> {
        let title = format!("{}{card}", tasktrail_proto::DEV_TITLE);
        self.sessions
            .iter()
            .find(|(_, s)| s.info.card.as_deref() == Some(card) && s.pty.is_some() && s.info.title == title)
            .map(|(id, _)| id.clone())
    }

    /// The mother's dev servers started for the card (its repo is a group's child).
    fn mother_sessions(&self, card: &str) -> Vec<SessionId> {
        let prefix = format!("{}{card} · ", tasktrail_proto::DEV_TITLE);
        self.sessions
            .iter()
            .filter(|(_, s)| s.info.card.as_deref() == Some(card) && s.pty.is_some() && s.info.title.starts_with(&prefix))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Kills the card's dev server and the mother's started with it. Returns the (pty pid,
    /// port) of each, the card's own first, for `end_dev` off the event loop.
    pub(crate) fn kill_dev(&mut self, card: &str, port: Option<u32>) -> Vec<(Option<u32>, Option<u32>)> {
        let mut stops = Vec::new();
        let own = self.dev_session(card);
        let mothers = self.mother_sessions(card);
        for id in own.iter().chain(&mothers) {
            if let Some(s) = self.sessions.get_mut(id) {
                let port = if Some(id) == own.as_ref() { port } else { mother_title_port(&s.info.title) };
                if let Some(pty) = s.pty.as_mut() {
                    stops.push((pty.pid, port));
                    let _ = pty.killer.kill();
                }
            }
        }
        if own.is_none() {
            stops.insert(0, (None, port));
        }
        stops
    }

    /// Stops the card's dev server, and the mother's started with it.
    fn stop_dev(&mut self, client: ClientId, project: &str, card: &str) -> Result<()> {
        let ws = self.card_workspace(project, card)?;
        let stops = self.kill_dev(card, ws.port);
        self.write_dev_json(project, card);
        let events = self.events.clone();
        let card = card.to_string();
        tokio::task::spawn_blocking(move || {
            let stopped = end_dev(&stops);
            let text = match (stopped, stops.len() > 1) {
                (0, _) => format!("{card}'s dev server wasn't running"),
                (_, true) => format!("{card}'s dev server and its mother project's stopped"),
                _ => format!("{card}'s dev server stopped"),
            };
            let _ = events.blocking_send(Event::Work(WorkEvent::Notice { client, text }));
        });
        Ok(())
    }

    fn open_workspace(&mut self, client: ClientId, project: &str, card: &str, target: OpenTarget) -> Result<()> {
        let ws = self.ready_workspace(project, card)?;
        match target {
            OpenTarget::Browser => {
                let url = dev::browse_url(&ws).context("this task has no port")?;
                dev::open_url(&url)?;
                let text = if ws.port.is_some_and(dev::is_listening) {
                    format!("{url} opened in the browser")
                } else {
                    format!("{url} opened; its dev server isn't running (r starts it)")
                };
                self.send(client, &DaemonMsg::Notice { text });
            }
            OpenTarget::Editor => {
                let editor = self.store.global_settings().editor;
                self.send(client, &DaemonMsg::Notice { text: format!("Opening {} in the editor…", ws.worktree) });
                // Off the event loop: it waits to see whether the command failed.
                let events = self.events.clone();
                let (project, card) = (project.to_string(), card.to_string());
                tokio::task::spawn_blocking(move || match dev::open_editor(&editor, &ws.worktree) {
                    Err(e) => {
                        let text = format!("Couldn't open the editor: {e:#}");
                        let _ = events.blocking_send(Event::Work(WorkEvent::Notice { client, text }));
                    }
                    Ok(()) => {
                        let editor = editor_name(&editor);
                        let _ = events.blocking_send(Event::Work(WorkEvent::EditorOpened { project, card, editor }));
                    }
                });
            }
        }
        Ok(())
    }

    pub(crate) fn on_work_event(&mut self, event: WorkEvent) {
        match event {
            WorkEvent::Branches { client, project, card, result } => match result {
                Ok(list) => self.send(client, &DaemonMsg::Branches { project, card, list }),
                Err(message) => self.send(client, &DaemonMsg::Error { message }),
            },
            WorkEvent::RepoBranches { client, project, result } => match result {
                Ok(list) => self.send(client, &DaemonMsg::RepoBranches { project, list }),
                Err(message) => self.send(client, &DaemonMsg::Error { message }),
            },
            WorkEvent::Making { project, card, text } => self.making_is_at(&project, &card, &text),
            WorkEvent::Progress { client, project, card, text } => {
                self.making_is_at(&project, &card, &text);
                self.tell(client, &DaemonMsg::WorkProgress { project, card, text })
            }
            WorkEvent::Notice { client, text } => self.send(client, &DaemonMsg::Notice { text }),
            WorkEvent::EditorOpened { project, card, editor } => {
                timeline(&self.store, &project, &card, now(), "editor", &format!("opened in {editor}"));
                self.editor_launched_here(&project, &card);
            }
            WorkEvent::Started { client, project, card, prefix, source, remade, stay, result } => {
                self.end_making(&project, &card);
                let outcome = result.map_err(anyhow::Error::msg).and_then(|(ws, notes)| {
                    self.adopt_workspace(&project, &card, ws, prefix, source, remade, stay)?;
                    Ok(notes)
                });
                match outcome {
                    Ok(notes) => {
                        self.tell(client, &DaemonMsg::WorkDone { project: project.clone(), card: card.clone(), notes });
                        // A clone's worktree is ready: Planning may start its Planner, there.
                        if stay {
                            self.created(&project, &card);
                        }
                        // An agent that found the folder gone starts now.
                        self.started_after_remake(&project, &card, Ok(()));
                    }
                    Err(e) => {
                        let message = format!("{e:#}");
                        timeline(&self.store, &project, &card, now(), "workspace", &format!("the worktree wasn't made: {message}"));
                        if client.is_some() || !self.after_remake.contains_key(&key(&project, &card)) {
                            self.tell(client, &DaemonMsg::Error { message: message.clone() });
                        }
                        self.started_after_remake(&project, &card, Err(format!("its worktree couldn't be made again: {message}")));
                    }
                }
            }
            WorkEvent::AutoStarted { project, card, prefix, source, stay, result } => self.on_auto_workspace(project, card, prefix, source, stay, result),
            WorkEvent::Deps { project, card, ws } => self.on_deps_done(&project, &card, *ws),
            WorkEvent::DepsStatus { client, project, status } => self.send(client, &DaemonMsg::DepsStatus { project, status }),
            WorkEvent::DepsDrained { dirs } => self.on_deps_drained(dirs),
            WorkEvent::DevReady { client, project, card, result } => {
                let outcome = result.map_err(anyhow::Error::msg).and_then(|plan| self.start_dev(client, &project, &card, plan));
                if let Err(e) = outcome {
                    self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
                }
            }
        }
    }

    /// To the client that asked, or to every window when TaskTrail did it by itself or the
    /// one that asked is closed.
    fn tell(&mut self, client: Option<ClientId>, msg: &DaemonMsg) {
        match client.filter(|c| self.clients.contains_key(c)) {
            Some(client) => self.send(client, msg),
            None => self.broadcast_ui(msg),
        }
    }

    /// Takes the card for making its worktree, and says so in every window on the project;
    /// `false`: something is at work on it already.
    pub(crate) fn begin_making(&mut self, project: &str, card: &str) -> bool {
        if !self.busy.insert(key(project, card)) {
            return false;
        }
        let text = "creating the worktree…".to_string();
        self.making.insert(key(project, card), text.clone());
        self.notify(project, &[DaemonMsg::Making { project: project.into(), card: card.into(), text: Some(text) }]);
        true
    }

    /// The card's worktree is made, or wasn't.
    pub(crate) fn end_making(&mut self, project: &str, card: &str) {
        self.busy.remove(&key(project, card));
        self.making.remove(&key(project, card));
        self.notify(project, &[DaemonMsg::Making { project: project.into(), card: card.into(), text: None }]);
    }

    fn making_is_at(&mut self, project: &str, card: &str, text: &str) {
        let Some(at) = self.making.get_mut(&key(project, card)) else { return };
        *at = text.to_string();
        self.notify(project, &[DaemonMsg::Making { project: project.into(), card: card.into(), text: Some(text.into()) }]);
    }

    /// The project's worktrees being made now, for a window that has just opened it.
    pub(crate) fn send_making(&mut self, client: ClientId, project: &str) {
        let now: Vec<(CardId, String)> =
            self.making.iter().filter_map(|(k, text)| Some((k.strip_prefix(project)?.strip_prefix('/')?.to_string(), text.clone()))).collect();
        for (card, text) in now {
            self.send(client, &DaemonMsg::Making { project: project.into(), card, text: Some(text) });
        }
    }

    /// Saves a new workspace on the card; a card in Planning moves to Work in Progress,
    /// unless it should `stay` (a clone).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn adopt_workspace(&mut self, project: &str, card: &str, ws: Workspace, prefix: Option<String>, source: Option<String>, remade: Option<Remade>, stay: bool) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let at = now();
        let summary = format!(
            "{} at {}{}",
            ws.branch,
            ws.worktree,
            ws.port.map(|port| format!(", port {port}")).unwrap_or_default()
        );
        let deps_line = ws.deps.as_ref().map(|d| d.line.clone()).filter(|l| !l.is_empty());
        let mut meta = p.state.set_workspace(card, Some(ws), at)?;
        let mut moved = None;
        let mut left = None;
        if meta.stage != CardStage::WorkInProgress && !stay {
            let guest = meta.guest_here().map(|g| g.role);
            let (m, from) = p.state.move_card(card, WIP, None, at)?;
            meta = m;
            if from != WIP {
                left = p.state.board(&from).and_then(|b| AgentRole::of_kind(&b.kind)).or(guest);
            }
            moved = Some(p.state.board(&from).map(|b| b.name.clone()).unwrap_or(from));
        }
        // A new branch's choices are offered first next time, and used by quick start.
        let before = p.state.meta.clone();
        if prefix.is_some() {
            p.state.meta.last_prefix = prefix;
            p.state.meta.last_source = source;
            p.state.meta.last_env = meta.workspace.as_ref().and_then(|w| w.env.clone());
        }
        let prefix_changed = p.state.meta != before;
        if prefix_changed {
            store.save_meta(&p.state.meta)?;
        }
        store.save_card(project, &meta)?;
        store.save_boards(&p.state)?;
        timeline(&store, project, card, at, "workspace", &summary);
        if let Some(line) = &deps_line {
            timeline(&store, project, card, at, "deps", line);
        }
        match remade {
            Some(Remade::Reopen) => timeline(&store, project, card, at, "reopened", "back to Work in Progress; the worktree was made again from the task branch"),
            Some(Remade::Missing) => timeline(&store, project, card, at, "workspace", "the worktree folder was gone: made again from the task branch"),
            None => {}
        }
        if let Some(from) = &moved {
            timeline(&store, project, card, at, "moved", &format!("{from} → Work in Progress"));
        }
        info!(project, card, "workspace ready: {summary}");
        let (boards, pmeta) = (p.state.boards.clone(), p.state.meta.clone());
        let mut msgs = vec![DaemonMsg::CardChanged { project: project.into(), card: meta }];
        if moved.is_some() {
            msgs.push(DaemonMsg::BoardsChanged { project: project.into(), boards });
        }
        if prefix_changed {
            msgs.push(DaemonMsg::ProjectChanged { project: pmeta });
        }
        self.notify(project, &msgs);
        // The card's address for its agents (29.10).
        self.write_dev_json(project, card);
        if moved.is_some() {
            // The board it left keeps its agent no longer (PLAN.md 27): the Planner stops.
            if let Some(role) = left {
                self.leave_board(project, card, role);
            }
            // Work in Progress may start its Worker by itself (PLAN.md, 23.1).
            self.arrived(project, card, WIP);
            self.sync_tracker_status(project, card, crate::tracker::StatusMove::Working);
            self.parent_follows(project, card);
        }
        Ok(())
    }

    fn start_dev(&mut self, client: ClientId, project: &str, card: &str, plan: DevPlan) -> Result<()> {
        let DevPlan { mut ws, command, mut notes, already, mother, env: file_env } = plan;
        // The mother first: the child's links point at it.
        if let Some(m) = mother {
            notes.insert(0, self.start_mother(project, card, *m)?);
        }
        let url = dev::browse_url(&ws);
        if already {
            self.save_workspace(project, card, ws)?;
            if let Some(url) = &url {
                let _ = dev::open_url(url);
                let mut text = format!("Already running: {url} opened");
                if !notes.is_empty() {
                    text = format!("{text} ({})", notes.join("; "));
                }
                self.send(client, &DaemonMsg::Notice { text });
            }
            return Ok(());
        }
        let argv = if cfg!(windows) {
            vec!["cmd.exe".into(), "/d".into(), "/s".into(), "/c".into(), command.clone()]
        } else {
            vec!["sh".into(), "-c".into(), command.clone()]
        };
        let mut env = file_env.clone();
        env.push(("TASKTRAIL_CARD".to_string(), card.to_string()));
        if let Some(port) = ws.port {
            env.push(("PORT".into(), port.to_string()));
        }
        let title = format!("{}{card}", tasktrail_proto::DEV_TITLE);
        let extra = SessionExtra { env, project: Some(project.to_string()), card: Some(card.to_string()), ..Default::default() };
        let id = self.start_session(Some(argv), Some(ws.worktree.clone()), title, 120, 30, extra)?;
        info!(project, card, session = id, command, "dev server started");
        let info = self.sessions[&id].info.clone();
        self.broadcast_ui(&DaemonMsg::SessionChanged { info });
        ws.installed = true;
        let port = ws.port;
        self.save_workspace(project, card, ws)?;
        self.write_dev_json(project, card);
        // The board stays in front (PLAN-37 37.3): say how to see its output.
        let mut text = format!("Starting {card}'s dev server ({command}) · r shows its output");
        if !notes.is_empty() {
            text = format!("{text} ({})", notes.join("; "));
        }
        self.send(client, &DaemonMsg::Notice { text });

        // Open the browser once the port answers.
        if let (Some(port), Some(url)) = (port, url) {
            let events = self.events.clone();
            let card = card.to_string();
            tokio::task::spawn_blocking(move || {
                let start = Instant::now();
                while start.elapsed() < DEV_START_WAIT {
                    if dev::is_listening(port) {
                        let _ = dev::open_url(&url);
                        let text = format!("{card}'s dev server is up: {url}");
                        let _ = events.blocking_send(Event::Work(WorkEvent::Notice { client, text }));
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(500));
                }
                warn!(port, "dev server port never answered");
            });
        }
        Ok(())
    }

    /// Starts the mother's dev server for a child's card (unless its port answers already),
    /// and keeps a worktree TaskTrail made for it on the card, so cleaning the card up
    /// removes it. Returns a note for the user.
    fn start_mother(&mut self, project: &str, card: &str, m: MotherPlan) -> Result<String> {
        let MotherPlan { name, repo, mut ws, command, env: file_env } = m;
        let port = ws.port;
        let at = port.map(|p| format!(" on {p}")).unwrap_or_default();
        let note = match command {
            None => format!("{name} already runs{at}"),
            Some(command) => {
                let argv = if cfg!(windows) {
                    vec!["cmd.exe".into(), "/d".into(), "/s".into(), "/c".into(), command.clone()]
                } else {
                    vec!["sh".into(), "-c".into(), command.clone()]
                };
                let mut env = file_env.clone();
        env.push(("TASKTRAIL_CARD".to_string(), card.to_string()));
                if let Some(p) = port {
                    env.push(("PORT".into(), p.to_string()));
                }
                let extra = SessionExtra { env, project: Some(project.to_string()), card: Some(card.to_string()), ..Default::default() };
                let id = self.start_session(Some(argv), Some(ws.worktree.clone()), mother_title(card, &name, port), 120, 30, extra)?;
                info!(project, card, session = id, command, "mother's dev server started");
                let info = self.sessions[&id].info.clone();
                self.broadcast_ui(&DaemonMsg::SessionChanged { info });
                ws.installed = true;
                format!("{name} (the mother project) started first{at}")
            }
        };
        let known = self.project_mut(project)?.state.cards.get(card).is_some_and(|c| c.linked.iter().any(|l| l.project == name));
        if known || ws.created {
            let made = !known;
            self.change_card_pub(project, card, |c| match c.linked.iter_mut().find(|l| l.project == name) {
                Some(l) => l.workspace = ws,
                None => c.linked.push(Linked { project: name.clone(), repo, workspace: ws, placements: vec![] }),
            })?;
            if made {
                timeline(&self.store, project, card, now(), "linked", &format!("also open in {name}, the mother project, to run with it"));
            }
        }
        Ok(note)
    }

    /// Saves a changed workspace (ports, env, installed) and tells the windows.
    pub(crate) fn save_workspace(&mut self, project: &str, card: &str, ws: Workspace) -> Result<()> {
        let store = self.store.clone();
        let old = self.task_urls(project, card).ok();
        let p = self.project_mut(project)?;
        if p.state.cards.get(card).and_then(|c| c.workspace.as_ref()) == Some(&ws) {
            return Ok(());
        }
        let old_line = p.state.cards.get(card).and_then(|c| c.workspace.as_ref()).and_then(|w| w.deps.as_ref()).map(|d| d.line.clone()).unwrap_or_default();
        let new_line = ws.deps.as_ref().map(|d| d.line.clone()).unwrap_or_default();
        let meta = p.state.set_workspace(card, Some(ws), now())?;
        store.save_card(project, &meta)?;
        if !new_line.is_empty() && new_line != old_line {
            timeline(&store, project, card, now(), "deps", &new_line);
        }
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        // A new address: dev.json again, and the card's running agents are told (29.10).
        self.address_maybe_changed(project, card, old);
        Ok(())
    }
}

/// Repos whose hooks this daemon run installed (and whether vivasync tagged commits then).
fn hooks_set() -> &'static std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, bool>> {
    static SET: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, bool>>> = std::sync::OnceLock::new();
    SET.get_or_init(Default::default)
}

/// Due unless this run already installed them with the same vivasync setting.
fn hooks_due(primary: &std::path::Path, vivasync: bool) -> bool {
    hooks_set().lock().unwrap_or_else(|e| e.into_inner()).get(primary) != Some(&vivasync)
}

fn hooks_done(primary: &std::path::Path, vivasync: bool) {
    hooks_set().lock().unwrap_or_else(|e| e.into_inner()).insert(primary.to_path_buf(), vivasync);
}

/// Makes a card's workspace (off the event loop): the worktree, then commit tagging, the
/// agents' push stop and vivasync's card for it.
pub(crate) fn make_workspace(
    ctx: &Ctx,
    choice: &Choice,
    destinations: &[String],
    tasktrail_exe: &std::path::Path,
    worktree_card: Option<&(tasktrail_vivaos::Vivasync, String)>,
    progress: &mut dyn FnMut(&str),
) -> Result<(Workspace, Vec<String>)> {
    let (ws, mut notes) = tasktrail_setup::start(ctx, choice, destinations, progress)?;
    // The repo's hooks, once per repo per daemon run, not once per worktree (PLAN-34
    // 34.3.7 item 3): a burst of approvals doesn't write the same files a hundred times.
    if hooks_due(&ctx.primary, ctx.global.integrations.vivasync) {
        let _turn = tasktrail_setup::repo_lane::turn(&ctx.primary);
        let mut ok = true;
        // Without vivasync, TaskTrail tags commits itself (PLAN.md, Step 11).
        if !ctx.global.integrations.vivasync {
            match commit_hook::install(&ctx.primary, tasktrail_exe) {
                Ok(note) => notes.extend(note),
                Err(e) => {
                    ok = false;
                    notes.push(format!("commit tagging not set up: {e:#}"))
                }
            }
        }
        // Agents under rules never push (PLAN.md, 23.3).
        match commit_hook::install_pre_push(&ctx.primary) {
            Ok(note) => notes.extend(note),
            Err(e) => {
                ok = false;
                notes.push(format!("the agents' push stop not set up: {e:#}"))
            }
        }
        if ok {
            hooks_done(&ctx.primary, ctx.global.integrations.vivasync);
        }
    }
    // vivasync tags commits from the branch name, else from the worktree's card.
    if let Some((viva, code)) = worktree_card {
        if !ws.branch.to_uppercase().contains(code.as_str()) {
            if let Err(e) = viva.set_worktree_card(std::path::Path::new(&ws.worktree), code) {
                notes.push(format!("commits here may not be tagged with {code}: {e:#}"));
            }
        }
    }
    Ok((ws, notes))
}

#[cfg(test)]
mod editor_tests {
    use super::editor_name;

    #[test]
    fn the_timeline_names_the_editor() {
        assert_eq!(editor_name("code -n {path}"), "VS Code");
        assert_eq!(editor_name("\"C:\\Users\\me\\AppData\\Local\\Programs\\cursor\\Cursor.exe\" {path}"), "Cursor");
        assert_eq!(editor_name("/usr/bin/codium {path}"), "VSCodium");
        assert_eq!(editor_name("subl {path}"), "the editor (subl)");
    }
}

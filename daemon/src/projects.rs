//! Projects in the daemon: opening, `tasktrail init`, and card and board changes.
//!
//! The daemon is the only writer of project data (PLAN.md, section 3). Each change is
//! applied in memory, saved, and sent to every front end that has the project open.
//! Finding a repo runs git, so it happens off the event loop.

use std::collections::HashSet;

use anyhow::{Context, Result};
use tasktrail_core::model::{now, AgentRole, BoardKind, ProjectMeta, TimelineEvent};
use tasktrail_core::project::ProjectState;
use tasktrail_core::repo;
use tasktrail_core::rules::{self, CustomAgent};
use tasktrail_proto::{CardId, ClientMsg, DaemonMsg, ProjectId, ProjectView};
use tracing::{info, warn};

use crate::state::{ClientId, Daemon, Event};

pub struct Loaded {
    pub state: ProjectState,
    pub subscribers: HashSet<ClientId>,
    /// Since when nobody has it open and no agent runs in it: it stays in memory 10
    /// minutes more, so a run of CLI calls reads it from disk once (PLAN-34 34.3.4, pick 4).
    pub idle_since: Option<std::time::Instant>,
    /// Each card's folder for sharing, to notice when one changes.
    pub worktrees: std::collections::HashMap<CardId, String>,
}

/// How long a project nobody has open stays in memory (PLAN-34 pick 4).
pub(crate) const KEEP_IDLE: std::time::Duration = std::time::Duration::from_secs(600);

/// What looking up a path found.
pub enum Found {
    Project(Box<ProjectState>),
    /// A git repo that is not a TaskTrail project yet.
    NotInitialized { repo_root: String },
    Initialized { state: Box<ProjectState>, created: bool },
    Failed(String),
}

/// How long one loop event moves cards of a batch before it leaves the rest for later.
const MOVE_SLICE: std::time::Duration = std::time::Duration::from_millis(60);

/// Cards moved together (PLAN-37 37.2), and how far it has got.
pub(crate) struct MoveBatch {
    client: ClientId,
    project: String,
    board: String,
    rest: std::collections::VecDeque<CardId>,
    /// Moved so far: the next one goes in below them.
    placed: usize,
    total: usize,
    failed: Vec<String>,
}

impl Daemon {
    pub(crate) fn on_project_message(&mut self, client: ClientId, msg: ClientMsg) {
        let result = match msg {
            ClientMsg::OpenProject { path } => {
                self.find_project(client, path, false, false);
                Ok(())
            }
            ClientMsg::FindProject { path } => {
                self.find_project(client, path, false, true);
                Ok(())
            }
            ClientMsg::InitProject { path } => {
                self.find_project(client, path, true, false);
                Ok(())
            }
            ClientMsg::SetProjectSettings { project, settings } => self.set_settings(client, &project, *settings),
            ClientMsg::GetConfig => self.send_config(Some(client)),
            ClientMsg::SetGlobalSettings { settings } => self.set_global_settings(client, *settings),
            ClientMsg::ChangeSetting { project, path, was, value, request } => {
                let error = self.change_setting(client, project.as_deref(), &path, was, value).err().map(|e| format!("{e:#}"));
                self.send(client, &DaemonMsg::SettingSaved { request, error });
                Ok(())
            }
            ClientMsg::SetGroups { groups } => self.store.save_groups(&groups).and_then(|()| self.send_config(None)),
            ClientMsg::GetRules { project } => {
                self.note_rules(project.as_deref());
                let view = self.rules_view(project);
                self.send(client, &DaemonMsg::Rules(Box::new(view)));
                Ok(())
            }
            ClientMsg::SetRules { project, rules } => self.set_rules(client, project, &rules),
            ClientMsg::OpenRulesFile { project } => self.open_rules_file(client, project),
            ClientMsg::GetDepsStatus { project } => self.send_deps_status(client, &project),
            ClientMsg::MoveDepsCopies => {
                self.move_deps_copies(client);
                Ok(())
            }
            msg @ (ClientMsg::FinishMerge { .. }
            | ClientMsg::CancelMerge { .. }
            | ClientMsg::OpenMerge { .. }
            | ClientMsg::Refresh { .. }
            | ClientMsg::OpenResolver { .. }
            | ClientMsg::SaveResolver { .. }
            | ClientMsg::ResolveCommit { .. }
            | ClientMsg::ResolveWithClaude { .. }
            | ClientMsg::StopResolveClaude { .. }) => {
                self.on_merge_message(client, msg);
                Ok(())
            }
            msg @ (ClientMsg::OpenAlso { .. } | ClientMsg::CleanUpCard { .. }) => {
                self.on_linked_message(client, msg);
                Ok(())
            }
            msg @ (ClientMsg::SearchCards { .. }
            | ClientMsg::FetchCard { .. }
            | ClientMsg::LookupCards { .. }
            | ClientMsg::FetchCards { .. }
            | ClientMsg::MakeTrackerTask { .. }
            | ClientMsg::CommitAndLog { .. }
            | ClientMsg::LogWork { .. }
            | ClientMsg::GetStatusRules { .. }
            | ClientMsg::SaveStatusRule { .. }) => {
                self.on_tracker_message(client, msg);
                Ok(())
            }
            ClientMsg::SetBoardAgent { project, board, agent, on_arrival } => self.set_board_agent(&project, &board, agent.as_deref(), on_arrival),
            msg @ (ClientMsg::StartAgent { .. }
            | ClientMsg::GiveAgent { .. }
            | ClientMsg::ResumeSession { .. }
            | ClientMsg::GetSessionLog { .. }
            | ClientMsg::SetCardModel { .. }
            | ClientMsg::SetCardEffort { .. }
            | ClientMsg::SetCardProvider { .. }
            | ClientMsg::SwitchAgent { .. }
            | ClientMsg::ListProviders { .. }
            | ClientMsg::OpenAgentFile { .. }
            | ClientMsg::SetCardPrompt { .. }
            | ClientMsg::SetCardPriority { .. }
            | ClientMsg::SetCardGate { .. }
            | ClientMsg::AcceptFinding { .. }
            | ClientMsg::Replan { .. }
            | ClientMsg::LeaveQueue { .. }) => {
                self.on_agent_message(client, msg);
                Ok(())
            }
            msg @ (ClientMsg::GetBranches { .. }
            | ClientMsg::ListBranches { .. }
            | ClientMsg::StartWork { .. }
            | ClientMsg::CloneCard { .. }
            | ClientMsg::PrepareWork { .. }
            | ClientMsg::RunDev { .. }
            | ClientMsg::StopDev { .. }
            | ClientMsg::GetDevUrl { .. }
            | ClientMsg::OpenWorkspace { .. }
            | ClientMsg::RecreateWorktree { .. }
            | ClientMsg::RunChecks { .. }) => {
                self.on_work_message(client, msg);
                Ok(())
            }
            ClientMsg::CloseProject { project } => {
                self.unsubscribe(client, &project);
                Ok(())
            }
            msg @ (ClientMsg::SetCardSize { .. } | ClientMsg::SetCardBuffer { .. } | ClientMsg::AddLogged { .. }) => {
                self.on_time_message(client, msg);
                Ok(())
            }
            ClientMsg::EditorOpened { path, editor } => {
                self.editor_opened(client, &path, &editor);
                Ok(())
            }
            ClientMsg::EditorFocus { focused } => {
                self.editor_focus(client, focused);
                Ok(())
            }
            ClientMsg::FindCards { ids, projects } => {
                self.find_cards(client, &ids, &projects);
                Ok(())
            }
            ClientMsg::ListProjects => {
                let list = self.project_entries();
                self.send(client, &DaemonMsg::Projects { list });
                Ok(())
            }
            // A typed task number is the user's, not the work log's (PLAN-29, 29.3b).
            ClientMsg::CreateCard { project, title, story, request, id: None } if self.uses_vivaos(&project) => {
                self.create_vivaos_card(client, &project, &title, &story, request)
            }
            ClientMsg::CreateCard { project, title, story, request, id } => {
                self.create_card(&project, &title, &story, id.as_deref()).map(|card| {
                    if let Some(request) = request {
                        self.send(client, &DaemonMsg::CardCreated { project, request, card });
                    }
                })
            }
            ClientMsg::UpdateCard { project, card, title, story } => {
                self.update_card(&project, &card, title.as_deref(), story.as_deref())
            }
            ClientMsg::LinkCard { project, card, parent, needs } => self.link_card(&project, &card, parent.as_deref(), needs.as_deref()),
            msg @ (ClientMsg::GetChanges { .. } | ClientMsg::ApplyChanges { .. } | ClientMsg::EditChange { .. } | ClientMsg::DropChanges { .. } | ClientMsg::SendBackChanges { .. }) => {
                self.on_changes_message(client, msg)
            }
            ClientMsg::SetCardTarget { project, card, target } => self.set_card_target(&project, &card, target.as_deref()),
            ClientMsg::MoveCard { project, card, board, index } => self.move_one(client, &project, &card, &board, index.map(|i| i as usize), true),
            ClientMsg::MoveCards { project, cards, board } => {
                self.move_many(client, &project, &cards, &board);
                Ok(())
            }
            ClientMsg::MergeCard { project, card, board, mode, with } => self.request_merge(client, &project, &card, &board, Some(mode), with),
            ClientMsg::DeleteCard { project, card, parts } => self.delete_card(&project, &card, parts),
            ClientMsg::ArchiveCards { project, cards } => {
                self.archive_cards(client, &project, cards);
                Ok(())
            }
            ClientMsg::UnarchiveCards { project, cards } => self.unarchive_cards(client, &project, &cards),
            ClientMsg::ListArchive { project, branch, query, page, per_page } => {
                self.list_archive(client, &project, branch, query, page, per_page);
                Ok(())
            }
            ClientMsg::GetJobs => {
                let jobs = self.job_views();
                self.send(client, &DaemonMsg::Jobs { jobs });
                Ok(())
            }
            ClientMsg::JobAction { job, action } => self.job_action(client, &job, action),
            ClientMsg::DeletePreview { project, card } => self.delete_preview(client, &project, &card),
            ClientMsg::Deleted { project, action, card, as_name } => self.deleted(client, &project, action, card.as_deref(), as_name.as_deref()),
            ClientMsg::GetCard { project, card } => self.card_detail(client, &project, &card),
            ClientMsg::AddBoard { project, branch, stage } => self.change_boards(&project, |p| {
                p.add_destination(&branch, stage).map(|_| ())
            }),
            ClientMsg::AddColumn { project, name } => self.change_boards(&project, |p| p.add_regular(&name).map(|_| ())),
            ClientMsg::RenameProject { project, name } => self.rename_project(&project, &name),
            ClientMsg::RemoveBoard { project, board } => self.remove_board(&project, &board),
            ClientMsg::SetBoard { project, board, name, setup } => self.set_board(&project, &board, &name, setup),
            ClientMsg::MinimizeBoard { project, board, minimized } => {
                self.change_boards(&project, |p| p.set_minimized(&board, minimized))
            }
            other => {
                warn!(?other, "message not handled");
                Ok(())
            }
        };
        if let Err(e) = result {
            self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
        }
    }

    /// Looks up the repo of `path` (git, disk) on a blocking thread. `init` is set for
    /// `tasktrail init`.
    fn find_project(&mut self, client: ClientId, path: String, init: bool, light: bool) {
        let store = self.store.clone();
        let events = self.events.clone();
        let loaded: HashSet<ProjectId> = self.projects.keys().cloned().collect();
        tokio::task::spawn_blocking(move || {
            let found = match repo::discover(std::path::Path::new(&path)) {
                Err(e) => Found::Failed(format!("{e:#}")),
                Ok(info) if store.exists(&info.id) => {
                    let state = if loaded.contains(&info.id) {
                        // Already in memory: the event loop uses its own copy.
                        Ok(ProjectState::new(meta_of(&info)))
                    } else {
                        store.load(&info.id)
                    };
                    match state {
                        Ok(state) if init => Found::Initialized { state: Box::new(state), created: false },
                        Ok(state) => Found::Project(Box::new(state)),
                        Err(e) => Found::Failed(format!("{e:#}")),
                    }
                }
                Ok(info) if init => {
                    let state = ProjectState::new(meta_of(&info));
                    match store.create(&state) {
                        Ok(()) => Found::Initialized { state: Box::new(state), created: true },
                        Err(e) => Found::Failed(format!("{e:#}")),
                    }
                }
                Ok(info) => Found::NotInitialized { repo_root: info.primary.display().to_string() },
            };
            let _ = events.blocking_send(Event::ProjectFound { client, path, found, light });
        });
    }

    pub(crate) fn on_project_found(&mut self, client: ClientId, path: String, found: Found, light: bool) {
        match found {
            Found::Failed(reason) => {
                self.send(client, &DaemonMsg::NoProject { path, repo_root: None, reason })
            }
            Found::NotInitialized { repo_root } => self.send(
                client,
                &DaemonMsg::NoProject {
                    path,
                    repo_root: Some(repo_root),
                    reason: "this repo is not a TaskTrail project yet".into(),
                },
            ),
            Found::Initialized { state, created } => {
                // Not kept in memory: nobody has it open yet (or the open copy is newer).
                let meta = match self.projects.get(&state.meta.id) {
                    Some(p) => p.state.meta.clone(),
                    None => state.meta.clone(),
                };
                if created {
                    info!(project = meta.id, path = meta.repo_path, "project created");
                    if meta.settings.adapter == tasktrail_core::settings::Adapter::Vivaos {
                        self.mirror_repo(Some(client), meta.repo_path.clone().into());
                    }
                }
                self.send(client, &DaemonMsg::ProjectInitialized { project: meta, created });
            }
            Found::Project(state) => {
                // Already in memory and watched: it is up to date, so opening it checks
                // nothing again (PLAN-34 34.3.2 item 5). The first load checks, as before.
                let fresh = !self.projects.contains_key(&state.meta.id) || !self.git_watchers.contains_key(&state.meta.id);
                let id = self.adopt(*state).state.meta.id.clone();
                let loaded = self.projects.get_mut(&id).expect("just adopted");
                loaded.subscribers.insert(client);
                loaded.idle_since = None;
                if light {
                    // A command that doesn't print the board: no 6 MB of cards (34.3.4).
                    let (meta, boards) = (loaded.state.meta.clone(), loaded.state.boards.clone());
                    self.send(client, &DaemonMsg::ProjectFound { project: meta, boards });
                } else {
                    let view = ProjectView {
                        meta: loaded.state.meta.clone(),
                        boards: loaded.state.boards.clone(),
                        cards: loaded.state.cards.values().cloned().collect(),
                    };
                    self.send(client, &DaemonMsg::ProjectOpened { project: view });
                    let list = self.queue_list();
                    self.send(client, &DaemonMsg::Queue { list });
                }
                if fresh {
                    // Worktree folders deleted while it was closed show at once.
                    self.check_worktrees(&id);
                    // Which branches the cards are in, as git says now (no fetch: that's F).
                    if let Err(e) = self.refresh_placements_for(None, &id, false, "open") {
                        warn!(project = id, "placements not checked: {e:#}");
                    }
                }
            }
        }
    }

    /// Every registered project, by name, with its sessions running now.
    fn project_entries(&self) -> Vec<tasktrail_proto::ProjectEntry> {
        let mut list: Vec<tasktrail_proto::ProjectEntry> = self
            .store
            .projects()
            .into_iter()
            .map(|p| {
                let live: Vec<&tasktrail_proto::SessionInfo> = self
                    .sessions
                    .values()
                    .filter(|s| s.pty.is_some() && s.info.project.as_deref() == Some(p.id.as_str()))
                    .map(|s| &s.info)
                    .collect();
                // The name as it is now (a rename changes the open copy first).
                let name = self.projects.get(&p.id).map(|l| l.state.meta.name.clone()).unwrap_or(p.name);
                tasktrail_proto::ProjectEntry {
                    exists: std::path::Path::new(&p.repo_path).exists(),
                    running: live.len() as u32,
                    waiting: live.iter().filter(|s| s.status == tasktrail_proto::AgentStatus::WaitingForInput).count() as u32,
                    id: p.id,
                    name,
                    repo_path: p.repo_path,
                }
            })
            .collect();
        list.sort_by_key(|p| p.name.to_lowercase());
        list
    }

    /// Keeps the copy already in memory, if there is one.
    pub(crate) fn adopt(&mut self, mut state: ProjectState) -> &Loaded {
        let id = state.meta.id.clone();
        if !self.projects.contains_key(&id) {
            let (worktrees, numbered) = crate::worktree_tags::index(&mut state);
            if numbered {
                if let Err(e) = self.store.save_meta(&state.meta) {
                    tracing::warn!(project = %id, "the shared worktrees' numbers not saved: {e:#}");
                }
            }
            self.projects.insert(id.clone(), Loaded { state, subscribers: HashSet::new(), idle_since: None, worktrees });
            self.mark_interrupted(&id);
            self.clear_lost_editors(&id);
            self.watch_git(&id);
            // The user's agents have their boards (PLAN.md, 23.7 phase 6).
            self.sync_agent_boards(&id);
        }
        &self.projects[&id]
    }

    fn unsubscribe(&mut self, client: ClientId, project: &str) {
        if let Some(p) = self.projects.get_mut(project) {
            p.subscribers.remove(&client);
            // Nobody looking and no agent running: the memory is freed 10 minutes from now
            // (`drop_idle_projects`); it is read again on the next open after that.
            let idle = p.subscribers.is_empty();
            if idle && !self.has_live_agents(project) {
                if let Some(p) = self.projects.get_mut(project) {
                    p.idle_since.get_or_insert_with(std::time::Instant::now);
                }
            }
        }
    }

    /// Frees the projects nobody has had open, with no agent running, for 10 minutes.
    pub(crate) fn drop_idle_projects(&mut self) {
        let old: Vec<ProjectId> = self
            .projects
            .iter()
            .filter(|(_, p)| p.subscribers.is_empty() && p.idle_since.is_some_and(|t| t.elapsed() >= KEEP_IDLE))
            .map(|(id, _)| id.clone())
            .collect();
        for id in old {
            if self.has_live_agents(&id) {
                if let Some(p) = self.projects.get_mut(&id) {
                    p.idle_since = None;
                }
                continue;
            }
            self.projects.remove(&id);
            self.git_watchers.remove(&id);
            self.git_fetched.remove(&id);
            self.branch_checks.remove(&id);
        }
    }

    pub(crate) fn leave_projects(&mut self, client: ClientId) {
        let ids: Vec<ProjectId> = self.projects.keys().cloned().collect();
        for id in ids {
            self.unsubscribe(client, &id);
        }
    }

    pub(crate) fn project_mut(&mut self, id: &str) -> Result<&mut Loaded> {
        self.projects.get_mut(id).with_context(|| format!("project {id} is not open"))
    }

    pub(crate) fn notify(&mut self, project: &str, msgs: &[DaemonMsg]) {
        let _timed = tasktrail_core::metrics::timer("notify");
        // The cards' time follows what they are now (PLAN-29, 29.8).
        let (msgs, ended) = self.track_times(project, msgs);
        let Some(p) = self.projects.get(project) else { return };
        let subscribers: Vec<ClientId> = p.subscribers.iter().copied().collect();
        for m in &msgs {
            self.send_to(&subscribers, m);
        }
        // A folder two cards share now gets its number.
        self.tag_worktrees(project, &msgs);
        // An editor window on a changed card hears its new column (29.7 C).
        for m in &msgs {
            if let DaemonMsg::CardChanged { card, .. } = m {
                self.tell_editors(project, &card.id);
            }
        }
        for card in ended {
            self.on_task_ended(project, &card);
        }
    }

    pub(crate) fn create_card(&mut self, project: &str, title: &str, story: &str, typed: Option<&str>) -> Result<CardId> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let at = now();
        if let Some(Ok(Some(id))) = typed.map(tasktrail_core::model::typed_task_id) {
            crate::archive::refuse_archived(&store, project, &id)?;
        }
        let card = match typed.filter(|t| !t.trim().is_empty()) {
            Some(t) => p.state.create_card_typed(t, title, at)?,
            None => p.state.create_card(title, at)?,
        };
        let card = p.state.set_has_story(&card.id, !story.trim().is_empty())?;
        store.save_card(project, &card)?;
        store.write_story(project, &card.id, story)?;
        store.save_boards(&p.state)?;
        timeline(&store, project, &card.id, at, "created", "local task");
        let boards = p.state.boards.clone();
        let id = card.id.clone();
        self.notify(project, &[
            DaemonMsg::CardChanged { project: project.into(), card },
            DaemonMsg::BoardsChanged { project: project.into(), boards },
        ]);
        // Planning may start its Planner by itself (PLAN.md, 23.1).
        self.created(project, &id);
        self.guest_arrives(project, &id);
        Ok(id)
    }

    fn set_card_target(&mut self, project: &str, card: &str, target: Option<&str>) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let before = p.state.cards.get(card).and_then(|c| c.target.clone());
        let meta = p.state.set_target(card, target)?;
        if meta.target == before {
            return Ok(());
        }
        store.save_card(project, &meta)?;
        let detail = meta.target.as_deref().map(|t| format!("heading to {t}")).unwrap_or_else(|| "no target branch".into());
        timeline(&store, project, card, now(), "target", &detail);
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        Ok(())
    }

    fn update_card(&mut self, project: &str, card: &str, title: Option<&str>, story: Option<&str>) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let at = now();
        let mut meta = p.state.touch_card(card, at)?;
        if let Some(title) = title {
            if title.trim() != meta.title {
                meta = p.state.rename_card(card, title, at)?;
                timeline(&store, project, card, at, "renamed", &meta.title);
            }
        }
        if let Some(story) = story {
            store.write_story(project, card, story)?;
            meta = p.state.set_has_story(card, !story.trim().is_empty())?;
            timeline(&store, project, card, at, "story edited", "");
        }
        store.save_card(project, &meta)?;
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        if story.is_some() {
            // A new story: the review rounds start again (PLAN-29, 29.9).
            self.reset_rounds(project, card);
            self.recheck_prompt(project, card);
        }
        Ok(())
    }

    /// One card to `board`, as a client asks it: to a destination column a merge (Step 6);
    /// back to a work column whose worktree is gone a reopen (Step 7); else a move.
    /// `boards`: send the boards after the move (a batch sends them once at its end).
    /// The card's parts go along (`groups`).
    pub(crate) fn move_one(&mut self, client: ClientId, project: &str, card: &str, board: &str, index: Option<usize>, boards: bool) -> Result<()> {
        let parts = self.parts_going(project, card, board);
        let to_destination = self.projects.get(project).is_some_and(|p| {
            let home = p.state.cards.get(card).map(|c| c.home_board.as_str());
            p.state.board(board).is_some_and(|b| matches!(b.kind, BoardKind::Destination { .. })) && home != Some(board)
        });
        let reopen = self.projects.get(project).is_some_and(|p| {
            p.state.board(board).is_some_and(|b| b.kind.is_work())
                && p.state.cards.get(card).and_then(|c| c.workspace.as_ref()).is_some_and(|w| !std::path::Path::new(&w.worktree).exists())
        });
        // A card without a branch whose parts are all there has nothing to merge: it only moves.
        let empty = parts.is_empty() && self.projects.get(project).and_then(|p| p.state.cards.get(card)).is_some_and(|c| c.workspace.is_none() && !c.parts.is_empty());
        if to_destination && !parts.is_empty() {
            self.merge_group(client, project, card, parts, board)
        } else if to_destination && !empty {
            self.request_merge(client, project, card, board, None, Vec::new())
        } else if reopen {
            self.reopen(client, project, card)?;
            if !parts.is_empty() {
                self.move_parts(client, project, card, parts, board);
                self.boards_after_batch(project);
            }
            Ok(())
        } else {
            let from = self.projects.get(project).and_then(|p| p.state.cards.get(card)).map(|c| c.home_board.clone());
            let moved = self.move_card_with(project, card, board, index, boards);
            if moved.is_ok() && from.as_deref() != Some(board) {
                self.arrived_by_hand(project, card, board);
                if !parts.is_empty() {
                    self.move_parts(client, project, card, parts, board);
                    if boards {
                        self.boards_after_batch(project);
                    }
                }
            }
            moved
        }
    }

    /// Several cards of one column to `board` (PLAN-37 37.2), in the order given: each as
    /// [`Self::move_one`] does it, at the top of `board` in that order. A card that can't go
    /// stays where it is; one notice says how many went and why the others didn't.
    fn move_many(&mut self, client: ClientId, project: &str, cards: &[CardId], board: &str) {
        let batch = MoveBatch { client, project: project.to_string(), board: board.to_string(), rest: cards.iter().cloned().collect(), placed: 0, total: cards.len(), failed: Vec::new() };
        self.move_batch(batch);
    }

    /// Moves the batch's next cards for up to [`MOVE_SLICE`] of the loop's time, then leaves
    /// the rest to a later event, so 6,000 cards never hold the loop for seconds.
    pub(crate) fn move_batch(&mut self, mut b: MoveBatch) {
        let start = std::time::Instant::now();
        while let Some(card) = b.rest.pop_front() {
            let label = self.projects.get(&b.project).and_then(|p| p.state.cards.get(&card)).map(|m| m.code().to_string()).unwrap_or_else(|| card.clone());
            match self.move_one(b.client, &b.project, &card, &b.board, Some(b.placed), false) {
                Ok(()) => b.placed += 1,
                Err(e) => b.failed.push(format!("{label}: {e:#}")),
            }
            if start.elapsed() >= MOVE_SLICE && !b.rest.is_empty() {
                self.boards_after_batch(&b.project);
                let events = self.events.clone();
                tokio::spawn(async move {
                    let _ = events.send(Event::MoveMore(Box::new(b))).await;
                });
                return;
            }
        }
        self.boards_after_batch(&b.project);
        let name = self.projects.get(&b.project).and_then(|p| p.state.board(&b.board)).map(|x| x.name.clone()).unwrap_or_else(|| b.board.clone());
        let text = if b.failed.is_empty() {
            format!("Moved {} to {name}", b.placed)
        } else {
            format!("Moved {} of {} to {name} · {}", b.placed, b.total, b.failed.join(" · "))
        };
        info!(project = b.project, board = b.board, moved = b.placed, failed = b.failed.len(), "cards moved together");
        self.send(b.client, &DaemonMsg::Notice { text });
    }

    /// The boards saved and sent once per slice of a batch, not once per card (each is
    /// every card's id).
    fn boards_after_batch(&mut self, project: &str) {
        if let Some(p) = self.projects.get(project) {
            if let Err(e) = self.store.save_boards(&p.state) {
                warn!(project, "saving the boards after a batch move: {e:#}");
            }
            let boards = p.state.boards.clone();
            self.notify(project, &[DaemonMsg::BoardsChanged { project: project.into(), boards }]);
        }
    }

    pub(crate) fn move_card(&mut self, project: &str, card: &str, board: &str, index: Option<usize>) -> Result<()> {
        self.move_card_with(project, card, board, index, true)
    }

    /// [`Self::move_card`]; `send_boards` false leaves the boards for the caller to send.
    fn move_card_with(&mut self, project: &str, card: &str, board: &str, index: Option<usize>, send_boards: bool) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let at = now();
        let guest = p.state.cards.get(card).and_then(|c| c.guest_here()).map(|g| g.role);
        let was_merged = p.state.cards.get(card).is_some_and(|c| c.stage == tasktrail_core::model::CardStage::Merged);
        let had_work = p.state.cards.get(card).is_some_and(|c| c.stage == tasktrail_core::model::CardStage::WorkInProgress && c.sessions.iter().any(|s| s.role == p.state.agent_for(AgentRole::Worker)));
        let (meta, from) = p.state.move_card(card, board, index, at)?;
        store.save_card(project, &meta)?;
        // A batch saves and sends the boards once at its end.
        if send_boards {
            store.save_boards(&p.state)?;
        }
        if from != meta.home_board {
            let name = |id: &str| p.state.board(id).map(|b| b.name.clone()).unwrap_or_else(|| id.to_string());
            timeline(&store, project, card, at, "moved", &format!("{} → {}", name(&from), name(&meta.home_board)));
        }
        let boards = if send_boards { p.state.boards.clone() } else { Vec::new() };
        // The board decides, not the stage: on a regular column a card keeps its stage,
        // and its agents carry on as they were.
        let kind = p.state.board(&meta.home_board).map(|b| b.kind.clone());
        let home = meta.home_board.clone();
        // Back to planning with its work begun (a board's Return setting allows it): the
        // Worker is told to read the plan again when it next goes on.
        let planned_again = had_work && from != home && meta.stage == tasktrail_core::model::CardStage::Planning;
        let to_wip = kind == Some(BoardKind::WorkInProgress);
        if to_wip && was_merged {
            timeline(&store, project, card, at, "reopened", "back to Work in Progress in its worktree");
        }
        // Every agent works on its own board only (PLAN.md 27): the agent of the board the
        // card leaves stops (c resumes it once the card is back), or stops waiting for a slot.
        let left = (from != home).then(|| p.state.board(&from).and_then(|b| b.agent()).or(guest)).flatten();
        let mut msgs = vec![DaemonMsg::CardChanged { project: project.into(), card: meta }];
        if send_boards {
            msgs.push(DaemonMsg::BoardsChanged { project: project.into(), boards });
        }
        self.notify(project, &msgs);
        if planned_again {
            let worker = self.agent_for(project, AgentRole::Worker);
            self.keep_step(project, card, worker, "The card went back to planning since you last worked on it. Read the plan again before you go on, and follow it where it differs from what you had.");
        }
        if let Some(role) = left {
            self.leave_board(project, card, role);
        }
        if from != home {
            self.branch_on_arrival(project, card);
            self.on_moved(project, card, &from, &home);
            self.look_at_review(project, card);
            if home == tasktrail_core::model::REVIEW {
                self.sync_testing_rule(project, card);
            }
            if to_wip {
                self.sync_tracker_status(project, card, crate::tracker::StatusMove::Working);
            }
            self.guest_arrives(project, card);
            self.parent_follows(project, card);
        }
        Ok(())
    }

    /// Deletes a card (PLAN-32 32.3.1): its open merges are cancelled and its programs
    /// stop, the card leaves the board at once and its folder leaves `cards/`, and what
    /// was ticked goes in a background job: the worktree folder, the branch, the session
    /// history. The job checks each part again and keeps one that would lose work unless
    /// it was ticked with its warning showing.
    fn delete_card(&mut self, project: &str, card: &str, parts: tasktrail_core::jobs::DeleteParts) -> Result<()> {
        use crate::jobs::{new_job, push, stop_deadline, stop_label, Stored, Work};
        let store = self.store.clone();
        let p = self.projects.get(project).with_context(|| format!("project {project} is not open"))?;
        let c = p.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        let project_name = p.state.meta.name.clone();
        let repo = std::path::PathBuf::from(&p.state.meta.repo_path);
        let targets = if parts.worktree || parts.branch { self.cleanup_targets(project, card, repo) } else { vec![] };
        // Its open merges are cancelled first (as X does), so no merge worktree is left.
        if c.placements.iter().any(|pl| pl.state.is_open()) {
            if let Ok(ctx) = self.merge_ctx(project) {
                for pl in c.placements.iter().filter(|pl| pl.state.is_open()) {
                    tasktrail_setup::merge::cancel(&ctx, std::path::Path::new(pl.merge_worktree.as_deref().unwrap_or_default()));
                    let _ = std::fs::remove_file(crate::resolve::saved_path(&store.card_dir(project, card), &pl.branch));
                }
            }
        }
        // Its agents, dev server and Commit & log stop; the job waits until they have.
        let mut stopping = Vec::new();
        for s in self.sessions.values_mut().filter(|s| s.info.card.as_deref() == Some(card)) {
            if let Some(pty) = s.pty.as_mut() {
                pty.stop();
                stopping.push(match s.info.role {
                    Some(r) => format!("the {}", r.name()),
                    None if s.info.title.starts_with(tasktrail_proto::DEV_TITLE) => "the dev server".into(),
                    None => "Commit & log".into(),
                });
            }
        }
        for s in self.sessions.keys().cloned().collect::<Vec<_>>() {
            if self.sessions.get(&s).is_some_and(|x| x.info.card.as_deref() == Some(card) && x.pty.is_some()) {
                self.stopped_agents.insert(s);
            }
        }
        stopping.sort();
        stopping.dedup();
        let what = format!("Delete {card} \"{}\"", c.title);
        let mut job = Stored { job: new_job(tasktrail_core::jobs::JobKind::DeleteCard, project, &project_name, card, &c.title, what), work: vec![] };
        let id = job.job.id.clone();
        push(&mut job, stop_label(&stopping), Work::Stop { card: card.into(), deadline: stop_deadline(), again: false }, stopping.is_empty());
        let linked = targets.len() > 1;
        let repo_label = |name: &Option<String>, t: &tasktrail_setup::cleanup::Target| -> String {
            if !linked {
                return String::new();
            }
            let n = name.clone().unwrap_or_else(|| t.repo.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default());
            format!(" ({n})")
        };
        if parts.worktree {
            for (name, t) in targets.iter().filter(|(_, t)| t.worktree.as_ref().is_some_and(|w| w.exists())) {
                push(&mut job, format!("Remove the worktree folder{}", repo_label(name, t)), Work::Folder { target: t.clone(), force: parts.force_worktree }, false);
            }
        }
        if parts.branch {
            let registry = store.global_settings().port_registry_path();
            for (name, t) in &targets {
                if tasktrail_setup::git::exists(&t.repo, &format!("refs/heads/{}", t.branch)) {
                    push(&mut job, format!("Delete the branch {}{}", t.branch, repo_label(name, t)), Work::Branch { target: t.clone(), force: parts.force_branch, registry: registry.clone() }, false);
                }
            }
        }
        // Unticked session history is kept, readable (decision 8); the rest of the card's
        // folder goes to the trash.
        let mut kept_folder = None;
        let mut cli = Vec::new();
        if parts.sessions {
            // The cards of a group share conversations: another card's stays.
            let others: std::collections::HashSet<&str> = self.projects.get(project).into_iter().flat_map(|p| p.state.cards.values()).filter(|o| o.id != c.id).flat_map(|o| o.sessions.iter().map(|r| r.session_id.as_str())).collect();
            cli = c.sessions.iter().filter(|r| !r.session_id.is_empty() && !others.contains(r.session_id.as_str())).map(|r| crate::cli_history::CliSession { provider: r.provider, id: r.session_id.clone(), transcript: r.transcript.clone() }).collect();
        } else {
            match store.keep_sessions(project, &c, &tasktrail_core::proc::utc(now()).chars().take(10).collect::<String>()) {
                Ok(k) => kept_folder = k,
                Err(e) => warn!(project, card, "session history not kept apart: {e:#}"),
            }
        }
        let size = tasktrail_setup::remove_tree::count(&store.sessions_dir(project, card)).1;
        let p = self.project_mut(project)?;
        p.state.delete_card(card)?;
        self.dequeue(project, card, false);
        let p = self.project_mut(project)?;
        store.save_boards(&p.state)?;
        let boards = p.state.boards.clone();
        // The folder leaves `cards/` at once (32.3.5): renamed into the trash, or marked
        // while a session file is still open, so the card can't come back on the next start.
        let trashed = crate::trash::move_card_out(&store, project, card, &id).unwrap_or_else(|| store.trashed_card(project, card, &id));
        let label = if parts.sessions {
            if size > 0 { format!("Delete the session history ({})", tasktrail_core::jobs::size_text(size)) } else { "Delete the session history".into() }
        } else {
            "Remove the card".into()
        };
        push(&mut job, label, Work::CardFolder { path: trashed, cli, card: Some((project.to_string(), card.to_string())) }, !parts.sessions);
        if let (Some(k), Some(last)) = (kept_folder, job.job.steps.last_mut()) {
            last.folder = Some(k.display().to_string());
            last.notes.push(format!("session history kept in {}", k.display()));
            job.job.kept.push("kept the session history".into());
        }
        self.add_job(job);
        self.unlink_deleted(project, card);
        self.notify(project, &[
            DaemonMsg::CardRemoved { project: project.into(), card: card.into() },
            DaemonMsg::BoardsChanged { project: project.into(), boards },
        ]);
        Ok(())
    }

    fn rename_project(&mut self, project: &str, name: &str) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let old = p.state.meta.name.clone();
        p.state.rename(name)?;
        store.save_meta(&p.state.meta)?;
        info!(project, old, new = p.state.meta.name, "project renamed");
        let meta = p.state.meta.clone();
        self.notify(project, &[DaemonMsg::ProjectChanged { project: meta }]);
        Ok(())
    }

    fn set_settings(&mut self, client: ClientId, project: &str, settings: tasktrail_core::settings::ProjectSettings) -> Result<()> {
        let store = self.store.clone();
        let global = store.global_settings();
        let p = self.project_mut(project)?;
        // Shared dependencies: the store folder must be on the project's drive (PLAN-31).
        tasktrail_setup::deps::check_project_save(&p.state.meta, &settings, &global.deps, store.data_dir()).map_err(|r| anyhow::anyhow!("{r}"))?;
        let old_settings = p.state.meta.settings.clone();
        self.deps_project_change(project, &old_settings, &settings);
        let p = self.project_mut(project)?;
        let was = p.state.meta.settings.adapter;
        p.state.set_settings(settings)?;
        store.save_meta(&p.state.meta)?;
        let meta = p.state.meta.clone();
        if was != meta.settings.adapter && meta.settings.adapter == tasktrail_core::settings::Adapter::Vivaos {
            self.mirror_repo(Some(client), meta.repo_path.clone().into());
        }
        self.notify(project, &[DaemonMsg::ProjectChanged { project: meta }]);
        let running: Vec<String> = self.agent_links.values().filter(|l| l.project == project).map(|l| l.card.clone()).collect();
        for card in running {
            let urls = self.task_urls(project, &card).ok();
            self.sync_app_hosts(project, &card, urls.as_ref());
        }
        // More agents at once in one worktree (PLAN-36) starts the ones waiting for it.
        self.pump_queue();
        Ok(())
    }

    /// The data folder chosen in the settings, for the next daemon start; empty: the
    /// default. The data moves there then (`paths::pin_data_dir`).
    fn choose_data_folder(&mut self, client: ClientId, folder: Option<String>, settings: &mut tasktrail_core::settings::GlobalSettings) -> Result<()> {
        use tasktrail_core::paths;
        let folder = folder.map(|f| f.trim().trim_matches('"').to_string()).filter(|f| !f.is_empty()).map(std::path::PathBuf::from);
        let target = folder.clone().unwrap_or_else(paths::default_data_dir);
        // The folder chosen for the next start, else the one in use now.
        let chosen = paths::read_choice().map(|c| c.folder).unwrap_or_else(paths::data_dir);
        if paths::same_dir(&target, &chosen) {
            return Ok(());
        }
        let now = self.store.data_dir().to_path_buf();
        let moving = paths::choose_data_dir(folder.as_deref(), &now)?;
        // Shared dependencies stay in the old folder (PLAN-31, pick 22).
        let pinned = if paths::same_dir(&target, &now) { vec![] } else { self.deps_data_move(settings, &target) };
        info!(folder = %target.display(), moving, "data folder chosen for the next start");
        let restart = "close every TaskTrail window (or run `tasktrail daemon stop`) to restart it";
        let text = if paths::same_dir(&target, &now) {
            format!("TaskTrail keeps its data in {}", target.display())
        } else if moving {
            format!("TaskTrail's data moves to {} when the daemon restarts (copied from {}, which stays as it is): {restart}", target.display(), now.display())
        } else {
            format!("TaskTrail uses the data already in {} when the daemon restarts: {restart}", target.display())
        };
        let text = if pinned.is_empty() {
            text
        } else {
            format!("{text}. Shared dependencies stay in {}: {} keep sharing from there (set as their own folder, on their drive)", now.join("deps").display(), pinned.join(", "))
        };
        self.send(client, &DaemonMsg::Notice { text });
        Ok(())
    }

    fn set_global_settings(&mut self, client: ClientId, mut settings: tasktrail_core::settings::GlobalSettings) -> Result<()> {
        let folder = settings.data_folder.take();
        let old = self.store.global_settings();
        tasktrail_setup::deps::check_global_save(&self.store, &settings.deps, &old.deps).map_err(|r| anyhow::anyhow!("{r}"))?;
        self.deps_global_change(&mut settings);
        self.choose_data_folder(client, folder, &mut settings)?;
        self.store.save_global_settings(&settings)?;
        tasktrail_vivaos::mcp::set_enabled(settings.integrations.vivaos_bridge);
        self.send_config(None)?;
        // A higher limit, or no more turns in the browser, starts waiting agents at once.
        self.refresh_browser();
        self.pump_queue();
        Ok(())
    }

    /// Global settings as the windows see them: the data folder is the one chosen for the
    /// next start, else the one in use, so the setting says where the data is, also when
    /// nobody has chosen.
    fn shown_global_settings(&self) -> tasktrail_core::settings::GlobalSettings {
        let mut settings = self.store.global_settings();
        settings.data_folder = Some(tasktrail_core::paths::read_choice().map(|c| c.folder).unwrap_or_else(tasktrail_core::paths::data_dir).display().to_string());
        settings
    }

    /// `ChangeSetting`: one field over the settings as they are now, so what another window
    /// changed meanwhile stays; refused if it changed this field.
    fn change_setting(&mut self, client: ClientId, project: Option<&str>, path: &str, was: serde_json::Value, value: serde_json::Value) -> Result<()> {
        let mut now = match project {
            Some(p) => serde_json::to_value(&self.project_mut(p)?.state.meta.settings)?,
            None => serde_json::to_value(self.shown_global_settings())?,
        };
        let field = now.pointer_mut(path).ok_or_else(|| anyhow::anyhow!("there is no setting {path}"))?;
        if *field != was && *field != value {
            let shown = match field {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            anyhow::bail!("it was changed meanwhile, to {shown}");
        }
        *field = value;
        match project {
            Some(p) => {
                let settings: tasktrail_core::settings::ProjectSettings = serde_json::from_value(now)?;
                let problems = settings.problems();
                anyhow::ensure!(problems.is_empty(), "{}", problems.join("; "));
                self.set_settings(client, p, settings)
            }
            None => {
                let settings: tasktrail_core::settings::GlobalSettings = serde_json::from_value(now)?;
                let problems = settings.problems();
                anyhow::ensure!(problems.is_empty(), "{}", problems.join("; "));
                self.set_global_settings(client, settings)
            }
        }
    }

    /// Sends global settings and groups to one client, or to every window
    /// after a change.
    pub(crate) fn send_config(&mut self, to: Option<ClientId>) -> Result<()> {
        let msg = DaemonMsg::Config {
            settings: self.shown_global_settings(),
            groups: self.store.groups()?,
        };
        let chosen = tasktrail_core::paths::read_choice().map(|c| c.folder).filter(|f| !tasktrail_core::paths::same_dir(f, self.store.data_dir()));
        let waiting = DaemonMsg::RestartPending { data_folder: chosen.map(|f| f.display().to_string()) };
        let to = match to {
            Some(c) => vec![c],
            None => self.clients.keys().copied().collect(),
        };
        self.send_to(&to, &msg);
        self.send_to(&to, &waiting);
        Ok(())
    }

    fn card_detail(&mut self, client: ClientId, project: &str, card: &str) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let meta = p.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        let msg = DaemonMsg::CardDetail {
            project: project.into(),
            story: store.read_story(project, card),
            plan: store.read_plan(project, card),
            timeline: store.read_timeline(project, card),
            reports: tasktrail_core::channel::reports(&store.card_dir(project, card)),
            card: meta,
        };
        self.send(client, &msg);
        // Commits made by hand show too, the next moment.
        self.refresh_commits(project, card);
        Ok(())
    }

    /// Removes a board. An agent's board goes with its agent: the agent leaves this
    /// project's rules (one all projects have is turned off here), and its column goes
    /// too when no card is on it.
    fn remove_board(&mut self, project: &str, board: &str) -> Result<()> {
        let role = self.project_mut(project)?.state.boards.iter().find(|b| b.id == board).and_then(|b| match &b.kind {
            BoardKind::Agent { role, .. } => Some(role.clone()),
            _ => None,
        });
        let Some(name) = role else {
            return self.change_boards(project, |p| p.remove_board(board).map(|_| ()));
        };
        let data = self.store.data_dir().to_path_buf();
        let global = rules::read_global(&data)?;
        let mut own = rules::read(&rules::project_path(&data, project))?.unwrap_or_default();
        let role = AgentRole::custom(&name);
        own.agents.retain(|a| a.role() != role);
        if global.agent(role).is_some() {
            own.agents.push(CustomAgent { name: name.clone(), off: true, ..Default::default() });
        }
        self.save_rules(Some(project.to_string()), &own)?;
        // Its board is a regular column now; an empty one goes.
        let empty = self.project_mut(project)?.state.boards.iter().any(|b| b.id == board && b.card_ids.is_empty());
        if empty {
            self.change_boards(project, |p| p.remove_board(board).map(|_| ()))?;
        }
        Ok(())
    }

    /// A board's name and settings, at once or not at all. Cards on it whose stage the
    /// new settings change are saved too.
    fn set_board(&mut self, project: &str, board: &str, name: &str, setup: tasktrail_core::model::BoardSetup) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let mut state = p.state.clone();
        if state.board(board).is_some_and(|b| b.name != name.trim()) {
            state.rename_board(board, name)?;
        }
        state.set_board_setup(board, setup)?;
        let changed: Vec<_> = state.cards.values().filter(|c| p.state.cards.get(&c.id) != Some(*c)).cloned().collect();
        p.state = state;
        store.save_boards(&p.state)?;
        let mut msgs = vec![DaemonMsg::BoardsChanged { project: project.into(), boards: p.state.boards.clone() }];
        for card in changed {
            store.save_card(project, &card)?;
            msgs.push(DaemonMsg::CardChanged { project: project.into(), card });
        }
        self.notify(project, &msgs);
        Ok(())
    }

    fn change_boards(&mut self, project: &str, change: impl FnOnce(&mut ProjectState) -> Result<()>) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        change(&mut p.state)?;
        store.save_boards(&p.state)?;
        let boards = p.state.boards.clone();
        self.notify(project, &[DaemonMsg::BoardsChanged { project: project.into(), boards }]);
        self.tidy_board_agents(project);
        Ok(())
    }
}

fn meta_of(info: &repo::RepoInfo) -> ProjectMeta {
    ProjectMeta {
        id: info.id.clone(),
        name: info.name.clone(),
        repo_path: info.primary.display().to_string(),
        origin: info.origin.clone(),
        created_at: now(),
        settings: Default::default(),
        last_prefix: None,
        last_source: None,
        last_env: None, worktree_tags: Default::default(),
    }
}

/// History is best effort: a failed write must not undo the change itself.
pub(crate) fn timeline(store: &tasktrail_core::store::Store, project: &str, card: &str, at: u64, kind: &str, detail: &str) {
    let event = TimelineEvent { at, kind: kind.into(), detail: detail.into() };
    if let Err(e) = store.append_timeline(project, card, &event) {
        warn!(card, "timeline not written: {e:#}");
    }
}

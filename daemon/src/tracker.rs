//! The VivaOS adapter in the daemon (PLAN.md, Step 8; build step 9): `NV-` ids for local
//! tasks, cards fetched from VivaOS, "make it a VivaOS task", "Commit & log", the status
//! rules of destination branches and the repo list in vivasync's `config.json`.
//!
//! Projects without the adapter only use "Commit & log" (when they set a log action).

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use tasktrail_core::commit_code::{commit_code, tracked};
use tasktrail_core::model::{now, TaskKind, Tracker};
use tasktrail_core::settings::Adapter;
use tasktrail_proto::{CardId, ClientMsg, DaemonMsg, ProjectId, SessionId, StatusRule};
use tasktrail_vivaos::{rules, tracker, Fetched, Hit, NewStory, Vivasync, ADAPTER};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{ClientId, Daemon, Event, SessionExtra};

/// What the log action is told about a part of a tracker task, so it has nothing to ask:
/// whose code it was given, and which of the tracker's projects that is in.
fn part_note(part: &str, task: &Tracker) -> String {
    // It goes on a command line: only what a project name needs.
    let project: String = task.project.chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.')).collect();
    let id = task.id.as_deref().filter(|i| !i.is_empty() && i.chars().all(|c| c.is_ascii_alphanumeric())).map(|i| format!(" (id {i})")).unwrap_or_default();
    let code = &task.code;
    format!(" - {code} is in the project {project}{id}. The work is {part}, a TaskTrail part of {code}: commit, comment and log it on {code}, and don't ask which task it belongs to.")
}

pub enum TrackerEvent {
    /// A local task's id came back (from vivasync, or made here when it failed).
    LocalId { client: ClientId, project: ProjectId, title: String, story: String, id: String, note: Option<String>, request: Option<String> },
    /// Headers of the cards a search found.
    Found { client: ClientId, project: ProjectId, query: String, result: Result<Vec<Hit>, String> },
    /// Headers of a list of codes, one per code (PLAN-29, 29.2).
    LookedUp { client: ClientId, project: ProjectId, codes: Vec<String>, result: Result<Vec<Hit>, String> },
    Fetched { client: ClientId, project: ProjectId, code: String, id: String, result: Result<(Fetched, Vec<String>), String> },
    /// A local task is now a VivaOS story with this code.
    Made { client: ClientId, project: ProjectId, card: CardId, tracker_project: String, result: Result<(String, Vec<String>), String> },
    /// The status rules were saved (notes), or refused.
    RulesSaved { client: ClientId, project: ProjectId, result: Result<Vec<String>, String> },
    /// Time was logged on the card's VivaOS task (or not).
    Logged { client: ClientId, project: ProjectId, card: CardId, minutes: u32, result: Result<(), String> },
    /// The task's time (minutes) was put on its VivaOS card, or not (worklog.rs).
    TimeLogged { project: ProjectId, card: CardId, minutes: u32, result: Result<tasktrail_vivaos::worklog::Logged, String> },
    /// A card came to Ready to merge with changes in its worktree.
    Leftovers { project: ProjectId, card: CardId },
    /// Something done in the background has a note for the user.
    Notes { client: Option<ClientId>, notes: Vec<String> },
    /// The card's VivaOS status was set (to this status), or not.
    StatusSet { project: ProjectId, card: CardId, code: String, why: String, result: Result<String, String> },
}

/// Where a card's work went, for its VivaOS status.
pub enum StatusMove {
    /// It went to Work in Progress.
    Working,
    /// Its merge into its source branch reached origin.
    Pushed { branch: String },
}

/// The VivaOS codes of a batch: uppercased, duplicates and non-codes dropped, at most
/// `LOOKUP_LIMIT` (PLAN-29, 29.2).
/// The cards of a batch fetch: VivaOS codes, each card once (by its id, else its code in
/// its project), at most `LOOKUP_LIMIT`.
fn batch_items(items: &[tasktrail_vivaos::ItemRef]) -> Vec<tasktrail_vivaos::ItemRef> {
    let mut out: Vec<tasktrail_vivaos::ItemRef> = Vec::new();
    for i in items {
        let i = tasktrail_vivaos::ItemRef { code: i.code.trim().to_uppercase(), project: i.project.trim().to_string(), id: i.id.trim().to_string() };
        let same = |o: &tasktrail_vivaos::ItemRef| if !o.id.is_empty() && !i.id.is_empty() { o.id == i.id } else { o.code == i.code && o.project.eq_ignore_ascii_case(&i.project) };
        if tasktrail_vivaos::is_code(&i.code) && !out.iter().any(same) {
            out.push(i);
        }
    }
    out.truncate(tasktrail_vivaos::tracker::LOOKUP_LIMIT);
    out
}

fn batch_codes(codes: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in codes.iter().map(|c| c.trim().to_uppercase()) {
        if tasktrail_vivaos::is_code(&c) && !out.contains(&c) {
            out.push(c);
        }
    }
    out.truncate(tasktrail_vivaos::tracker::LOOKUP_LIMIT);
    out
}

/// A local `NV-` id when vivasync can't make one.
fn local_task_id() -> String {
    let hex = uuid::Uuid::new_v4().simple().to_string();
    format!("NV-{}", hex[..6].to_ascii_uppercase())
}

impl Daemon {
    pub(crate) fn on_tracker_message(&mut self, client: ClientId, msg: ClientMsg) {
        // A fetch that can't start still ends its tile on the board.
        if let ClientMsg::FetchCard { project, item } = &msg {
            if let Err(e) = self.fetch_card(client, project, item) {
                let code = item.code.trim().to_uppercase();
                self.send(client, &DaemonMsg::FetchFailed { project: project.clone(), code, message: format!("{e:#}") });
            }
            return;
        }
        if let ClientMsg::FetchCards { project, items } = &msg {
            if let Err(e) = self.fetch_cards(client, project, items) {
                for i in batch_items(items) {
                    self.send(client, &DaemonMsg::FetchFailed { project: project.clone(), code: i.code, message: format!("{e:#}") });
                }
            }
            return;
        }
        let result = match msg {
            ClientMsg::SearchCards { project, query, tracker_project } => self.search_cards(client, &project, query, tracker_project),
            ClientMsg::LookupCards { project, codes, tracker_project } => self.lookup_cards(client, &project, codes, tracker_project),
            ClientMsg::MakeTrackerTask { project, card, tracker_project, status } => self.make_tracker_task(client, &project, &card, tracker_project, status),
            ClientMsg::CommitAndLog { project, card, cols, rows } => self.commit_and_log(client, &project, &card, cols, rows),
            ClientMsg::LogWork { project, card, minutes, note } => self.log_work(client, &project, &card, minutes, note),
            ClientMsg::GetStatusRules { project } => self.send_status_rules(client, &project),
            ClientMsg::SaveStatusRule { project, branch, rule } => self.save_status_rule(client, &project, branch, rule),
            _ => Ok(()),
        };
        if let Err(e) = result {
            self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
        }
    }

    /// The project uses the VivaOS adapter.
    pub(crate) fn uses_vivaos(&mut self, project: &str) -> bool {
        self.project_mut(project).is_ok_and(|p| p.state.meta.settings.adapter == Adapter::Vivaos)
    }

    /// vivasync, when the integration is on and it can be found.
    pub(crate) fn vivasync(&self) -> Option<Vivasync> {
        let global = self.store.global_settings();
        if !global.integrations.vivasync {
            return None;
        }
        Vivasync::find(global.vivasync_config_path().as_deref())
    }

    fn need_vivaos(&mut self, project: &str) -> Result<()> {
        if !self.uses_vivaos(project) {
            bail!("this project doesn't use the VivaOS adapter (Settings → adapter)");
        }
        Ok(())
    }

    fn repo_of(&mut self, project: &str) -> Result<PathBuf> {
        Ok(PathBuf::from(&self.project_mut(project)?.state.meta.repo_path))
    }

    /// A new local task with the adapter: its `NV-` id comes from vivasync's work log.
    pub(crate) fn create_vivaos_card(&mut self, client: ClientId, project: &str, title: &str, story: &str, request: Option<String>) -> Result<()> {
        if title.trim().is_empty() {
            bail!("a card needs a title");
        }
        let repo = self.repo_of(project)?;
        let viva = self.vivasync();
        let events = self.events.clone();
        let (project, title, story) = (project.to_string(), title.trim().to_string(), story.to_string());
        tokio::task::spawn_blocking(move || {
            let (id, note) = match viva.map(|v| v.new_task(&repo, &title)) {
                Some(Ok(id)) => (id, None),
                Some(Err(e)) => (local_task_id(), Some(format!("not in the work log ({e:#}); the id was made here"))),
                None => (local_task_id(), None),
            };
            let _ = events.blocking_send(Event::Tracker(TrackerEvent::LocalId { client, project, title, story, id, note, request }));
        });
        Ok(())
    }

    /// Only the cards' headers: the user picks one, and only that one is fetched in full.
    fn search_cards(&mut self, client: ClientId, project: &str, query: String, tracker_project: Option<String>) -> Result<()> {
        self.need_vivaos(project)?;
        let repo = self.repo_of(project)?;
        let model = self.store.global_settings().models.fetcher;
        let events = self.events.clone();
        let project = project.to_string();
        tokio::task::spawn_blocking(move || {
            let result = tracker::search(crate::slim::vivaos_claude(&repo), &repo, &query, tracker_project.as_deref(), &model).map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Tracker(TrackerEvent::Found { client, project, query, result }));
        });
        Ok(())
    }

    /// The headers of the codes typed as a list, in one run (PLAN-29, 29.2).
    fn lookup_cards(&mut self, client: ClientId, project: &str, codes: Vec<String>, tracker_project: Option<String>) -> Result<()> {
        self.need_vivaos(project)?;
        let codes = batch_codes(&codes);
        if codes.is_empty() {
            bail!("no VivaOS codes (like ST-0050) to look up");
        }
        let repo = self.repo_of(project)?;
        let model = self.store.global_settings().models.fetcher;
        let events = self.events.clone();
        let project = project.to_string();
        tokio::task::spawn_blocking(move || {
            let result = tracker::lookup(crate::slim::vivaos_claude(&repo), &repo, &codes, tracker_project.as_deref(), &model).map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Tracker(TrackerEvent::LookedUp { client, project, codes, result }));
        });
        Ok(())
    }

    /// Several cards at once (PLAN-29, 29.2): fetched in runs of `FETCH_RUN`, side by side,
    /// each card landing or failing by itself, in the list's order within its run.
    fn fetch_cards(&mut self, client: ClientId, project: &str, items: &[tasktrail_vivaos::ItemRef]) -> Result<()> {
        self.need_vivaos(project)?;
        let items = batch_items(items);
        if items.is_empty() {
            bail!("no VivaOS codes (like ST-0050) to fetch");
        }
        // The ones already on the board fail at once; the others are fetched.
        let mut wanted = Vec::new();
        for item in items {
            match self.on_board(project, &item)? {
                Some(message) => self.send(client, &DaemonMsg::FetchFailed { project: project.into(), code: item.code, message }),
                None => wanted.push(item),
            }
        }
        let repo = self.repo_of(project)?;
        let model = self.store.global_settings().models.fetcher;
        let viva = self.vivasync();
        for run in wanted.chunks(tasktrail_vivaos::tracker::FETCH_RUN) {
            let run = run.to_vec();
            let (repo, model, viva, events, project) = (repo.clone(), model.clone(), viva.clone(), self.events.clone(), project.to_string());
            tokio::task::spawn_blocking(move || {
                let results = match tracker::fetch_many(crate::slim::vivaos_claude(&repo), &repo, &run, &model) {
                    Ok(r) => r.into_iter().map(|(item, r)| (item, r.map_err(|e| format!("{e:#}")))).collect(),
                    Err(e) => run.iter().map(|c| (c.clone(), Err(format!("{e:#}")))).collect::<Vec<_>>(),
                };
                for (item, result) in results {
                    let (code, id) = (item.code, item.id);
                    let result = result.map(|f| {
                        let mut notes = Vec::new();
                        if let Some(v) = &viva {
                            if let Err(e) = v.classify(&repo, &f.code, &f.project, &f.title) {
                                notes.push(format!("{} is not in vivasync's card list: {e:#}", f.code));
                            }
                        }
                        (f, notes)
                    });
                    let _ = events.blocking_send(Event::Tracker(TrackerEvent::Fetched { client, project: project.clone(), code, id, result }));
                }
            });
        }
        Ok(())
    }

    /// Why the VivaOS card `item` names can't come onto the board: it is there already
    /// (the same VivaOS id, else the same code in the same VivaOS project).
    fn on_board(&mut self, project: &str, item: &tasktrail_vivaos::ItemRef) -> Result<Option<String>> {
        let id = Some(item.id.as_str()).filter(|i| !i.trim().is_empty());
        let p = self.project_mut(project)?;
        Ok(p.state.cards.values().find(|c| c.is_tracker_item(&item.code, &item.project, id)).map(|c| {
            let wherein = c.tracker.as_ref().map(|t| format!(" in {}", t.project)).filter(|w| w.len() > 4).unwrap_or_default();
            format!("{}{wherein} is already on the board ({}: {})", item.code, c.id, c.title)
        }))
    }

    fn fetch_card(&mut self, client: ClientId, project: &str, item: &tasktrail_vivaos::ItemRef) -> Result<()> {
        self.need_vivaos(project)?;
        let code = item.code.trim().to_uppercase();
        if !tasktrail_vivaos::is_code(&code) {
            bail!("\"{code}\" is not a VivaOS code (like ST-0050)");
        }
        let item = tasktrail_vivaos::ItemRef { code: code.clone(), ..item.clone() };
        if let Some(why) = self.on_board(project, &item)? {
            bail!("{why}");
        }
        let id = item.id.clone();
        if let Some(c) = self.store.archived(project).iter().find(|c| c.tracker.as_ref().is_some_and(|t| crate::archive::same_item(t, &code, &item.project, Some(id.as_str()).filter(|i| !i.is_empty())))) {
            bail!("{code} is archived ({}: {}); unarchive it from its branch column with Ctrl+O", c.id, c.title);
        }
        let repo = self.repo_of(project)?;
        let model = self.store.global_settings().models.fetcher;
        let viva = self.vivasync();
        let events = self.events.clone();
        let project = project.to_string();
        tokio::task::spawn_blocking(move || {
            let result = tracker::fetch(crate::slim::vivaos_claude(&repo), &repo, &item, &model)
                .map(|f| {
                    let mut notes = Vec::new();
                    if let Some(v) = &viva {
                        if let Err(e) = v.classify(&repo, &f.code, &f.project, &f.title) {
                            notes.push(format!("{} is not in vivasync's card list: {e:#}", f.code));
                        }
                    }
                    (f, notes)
                })
                .map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Tracker(TrackerEvent::Fetched { client, project, code, id, result }));
        });
        Ok(())
    }

    fn make_tracker_task(&mut self, client: ClientId, project: &str, card: &str, tracker_project: String, status: String) -> Result<()> {
        self.need_vivaos(project)?;
        if tracker_project.trim().is_empty() || status.trim().is_empty() {
            bail!("choose the VivaOS project and status");
        }
        let store = self.store.clone();
        let meta = self.project_mut(project)?.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        if let Some(t) = &meta.tracker {
            bail!("{card} is already VivaOS {}", t.code);
        }
        let body = store.read_plan(project, card).filter(|p| !p.trim().is_empty()).unwrap_or_else(|| store.read_story(project, card));
        let story = NewStory { project: tracker_project.clone(), status, title: meta.title.clone(), story: body };
        let repo = self.repo_of(project)?;
        let worktree = meta.workspace.as_ref().map(|w| PathBuf::from(&w.worktree)).filter(|p| p.exists());
        let model = self.store.global_settings().models.fetcher;
        let viva = self.vivasync();
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        self.send(client, &DaemonMsg::Notice { text: format!("Creating {card} in VivaOS ({tracker_project})…") });
        tokio::task::spawn_blocking(move || {
            let result = tracker::create(crate::slim::vivaos_claude(&repo), &repo, &story, &model)
                .map(|code| {
                    let mut notes = Vec::new();
                    if let Some(v) = &viva {
                        if let Err(e) = v.classify(&repo, &code, &story.project, &story.title) {
                            notes.push(format!("{code} is not in vivasync's card list: {e:#}"));
                        }
                        // New commits in the worktree get the VivaOS code.
                        if let Some(tree) = &worktree {
                            if let Err(e) = v.set_worktree_card(tree, &code) {
                                notes.push(format!("the worktree still tags commits with the old id: {e:#}"));
                            }
                        }
                    }
                    (code, notes)
                })
                .map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Tracker(TrackerEvent::Made { client, project, card, tracker_project, result }));
        });
        Ok(())
    }

    /// Logs time on the card's VivaOS task: what the user confirmed, suggested from the
    /// agents' working time.
    fn log_work(&mut self, client: ClientId, project: &str, card: &str, minutes: u32, note: String) -> Result<()> {
        self.need_vivaos(project)?;
        let meta = self.project_mut(project)?.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        let Some(t) = meta.tracker.clone() else {
            bail!("{card} is a local task: make it a VivaOS task first (T)");
        };
        if minutes == 0 || minutes > 24 * 60 {
            bail!("log between 1 minute and 24 hours");
        }
        let note = if note.trim().is_empty() { meta.title.clone() } else { note.trim().to_string() };
        let repo = self.repo_of(project)?;
        let model = self.store.global_settings().models.fetcher;
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        self.send(client, &DaemonMsg::Notice { text: format!("Logging {} on {} in VivaOS…", crate::watch::duration_text(u64::from(minutes) * 60), t.code) });
        tokio::task::spawn_blocking(move || {
            let item = tasktrail_vivaos::ItemRef { code: t.code.clone(), project: t.project.clone(), id: t.id.clone().unwrap_or_default() };
            let result = tracker::log_work(crate::slim::vivaos_claude(&repo), &repo, &item, minutes, &note, &model).map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Tracker(TrackerEvent::Logged { client, project, card, minutes, result }));
        });
        Ok(())
    }

    /// "Commit & log" (PLAN.md, Step 8) when the user asks (`L`): opens its session.
    fn commit_and_log(&mut self, client: ClientId, project: &str, card: &str, cols: u16, rows: u16) -> Result<()> {
        // By hand: what is left of the task's time, or none (PLAN-29, 29.8).
        let time = {
            let p = self.project_mut(project)?;
            let meta = p.state.cards.get(card).with_context(|| format!("no card {card}"))?;
            crate::tasktime::time_left(meta, &p.state.meta.settings.worklog.buffer, now())
        };
        let id = self.start_commit_log(project, card, cols, rows, "by hand", time)?;
        let info = self.sessions[&id].info.clone();
        self.send(client, &DaemonMsg::SessionStarted { info });
        Ok(())
    }

    /// Runs the project's log action in the card's worktree: a Claude skill (`/name`) in
    /// its own Claude session on the commit model, given the task id so the commit is
    /// tagged with it; any other action as a command. A run already going is returned.
    pub(crate) fn start_commit_log(&mut self, project: &str, card: &str, cols: u16, rows: u16, why: &str, time: crate::tasktime::LogTime) -> Result<SessionId> {
        let key = format!("{project}/{card}");
        if let Some(id) = self.commit_runs.get(&key).filter(|id| self.sessions.get(*id).is_some_and(|s| s.pty.is_some())) {
            return Ok(id.clone());
        }
        let p = self.project_mut(project)?;
        let commit = p.state.meta.settings.commit.clone();
        let Some(action) = commit.action().map(str::to_string) else {
            bail!("no \"Commit & log\" action is set for this project (Settings → commit)");
        };
        let meta = p.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        let Some(ws) = meta.workspace.clone().filter(|w| Path::new(&w.worktree).exists()) else {
            bail!("{card} has no worktree: move it to Work in Progress first");
        };
        // A part of a tracker task commits and logs on that task (PLAN.md, 49).
        let top = tracked(&meta, |id| p.state.cards.get(id)).filter(|t| t.id != meta.id).cloned();
        let code = top.as_ref().unwrap_or(&meta).code().to_string();
        let store = self.store.clone();
        // The app's address, as the card's agents have it (PLAN-29, 29.10).
        let urls = self.task_urls(project, card).map(|u| u.env()).unwrap_or_default();
        let id = if action.starts_with('/') {
            // Claude's skill: while Claude is at its limit, it waits and runs at the reset
            // (PLAN-30.md, 30.17b, decision 21).
            if self.commit_waits_for_limit(project, card, why, time) {
                bail!("Commit & log waits for Claude's usage limit: it runs at the reset, and the changes stay in the worktree");
            }
            let model = commit.model.trim().to_string();
            if let Some(why) = tasktrail_core::settings::model_problem(&model) {
                bail!("the Commit & log model: {why}");
            }
            // The task id as the skill's input: the commit gets it whatever the branch says.
            // `--time 4h00m` or `--no-time`: the skill logs only what it is given (29.8).
            let mut prompt = format!("{action} {code} {}", time.flag());
            if let Some(t) = top.as_ref().and_then(|t| t.tracker.as_ref()) {
                prompt.push_str(&part_note(&meta.id, t));
            }
            let extra = SessionExtra {
                env: [vec![("TASKTRAIL_CARD".into(), card.to_string()), ("TASKTRAIL_LOG_TIME".into(), time.env())], urls.clone()].concat(),
                project: Some(project.to_string()),
                card: Some(card.to_string()),
                role: None,
                agent: Some(crate::providers::AgentLaunch {
                    provider: tasktrail_proto::Provider::Claude,
                    session_id: crate::providers::new_session_id(tasktrail_proto::Provider::Claude),
                    resume: false,
                    model: Some(model.clone()).filter(|m| !m.is_empty()),
                    add_dir: None,
                    prompt: Some(prompt.clone()),
                    prompt_on_resume: false,
                    capabilities: Default::default(),
                    sandbox: false,
                    guard: None,
                    workdir: Some(std::path::PathBuf::from(&ws.worktree)),
                }),
            };
            let commit_model = model.clone();
            let id = self.start_session(None, Some(ws.worktree.clone()), format!("{code}{} · {}", tasktrail_proto::COMMIT_TITLE, meta.title), cols, rows, extra)?;
            let on = if model.is_empty() { "Claude's default model".to_string() } else { model };
            timeline(&store, project, card, now(), "commit-log", &format!("Commit & log ({why}): {prompt} on {on}"));
            self.begin_commit_run(project, card, &commit_model);
            id
        } else {
            let argv = vec!["cmd.exe".to_string(), "/d".into(), "/k".into(), action.clone()];
            let extra = SessionExtra { env: [vec![("TASKTRAIL_CARD".into(), code.clone()), ("TASKTRAIL_LOG_TIME".into(), time.env())], urls].concat(), project: Some(project.to_string()), card: Some(card.to_string()), role: None, agent: None };
            let id = self.start_session(Some(argv), Some(ws.worktree.clone()), format!("{code}{}", tasktrail_proto::COMMIT_TITLE), cols, rows, extra)?;
            timeline(&store, project, card, now(), "commit-log", &format!("Commit & log ({why}): {action}"));
            id
        };
        info!(project, card, session = id, why, "commit & log started");
        self.commit_runs.insert(key, id.clone());
        let info = self.sessions[&id].info.clone();
        self.broadcast_ui(&DaemonMsg::SessionChanged { info });
        Ok(id)
    }

    fn rules_path(&self) -> Result<PathBuf> {
        self.store.global_settings().vivasync_config_path().context("vivasync's config.json can't be found (no home folder)")
    }

    fn send_status_rules(&mut self, client: ClientId, project: &str) -> Result<()> {
        self.need_vivaos(project)?;
        let repo = self.repo_of(project)?;
        let rules = rules::read(&self.rules_path()?, &repo)?;
        self.send(client, &DaemonMsg::StatusRules { project: project.into(), rules });
        Ok(())
    }

    fn save_status_rule(&mut self, client: ClientId, project: &str, branch: String, rule: Option<StatusRule>) -> Result<()> {
        self.need_vivaos(project)?;
        let repo = self.repo_of(project)?;
        let path = self.rules_path()?;
        let viva = self.vivasync();
        let events = self.events.clone();
        let project = project.to_string();
        tokio::task::spawn_blocking(move || {
            let result = rules::save(&path, viva.as_ref(), |c| {
                let key = rules::add_repo(c, &repo);
                rules::set_rule(c, &key, &branch, rule.as_ref())
            })
            .map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Tracker(TrackerEvent::RulesSaved { client, project, result }));
        });
        Ok(())
    }

    /// Moves the card's VivaOS task to the status of where its work now is, whatever its
    /// status in VivaOS: "In progress" when it goes to Work in Progress, the source
    /// branch's "ready for test" once its merge there is pushed. Local tasks and projects
    /// without the adapter are left alone; the outcome goes on the card's history.
    pub(crate) fn sync_tracker_status(&mut self, project: &str, card: &str, to: StatusMove) {
        if !self.uses_vivaos(project) {
            return;
        }
        let Ok(p) = self.project_mut(project) else { return };
        let Some(meta) = p.state.cards.get(card) else { return };
        let Some(t) = meta.tracker.clone().filter(|t| t.adapter == ADAPTER) else { return };
        let repo = PathBuf::from(&p.state.meta.repo_path);
        let issue = t.kind == TaskKind::Issue;
        let found = self.rules_path().and_then(|path| rules::read(&path, &repo)).unwrap_or_else(|e| {
            warn!(project, card, "status rules not read: {e:#}");
            Default::default()
        });
        let (status, fallback, why) = match &to {
            StatusMove::Working => (found.working_status(&t.project, issue), None, "it is in Work in Progress".to_string()),
            StatusMove::Pushed { branch } => match found.tested_status(branch, &t.project, issue) {
                Some((s, f)) => (s, f, format!("its merge into {branch} is pushed")),
                None => {
                    let text = format!("its merge into {branch} is pushed, but no ready-for-test status is known for {} (add a status rule for {branch})", t.project);
                    timeline(&self.store, project, card, now(), "tracker", &format!("VivaOS status not changed: {text}"));
                    return;
                }
            },
        };
        let model = self.store.global_settings().models.fetcher;
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        info!(project, card, code = t.code, status, "VivaOS status move");
        tokio::task::spawn_blocking(move || {
            let result = tracker::set_status(crate::slim::vivaos_claude(&repo), &repo, &t.code, &t.project, &status, fallback.as_deref(), &model).map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::Tracker(TrackerEvent::StatusSet { project, card, code: t.code, why, result }));
        });
    }

    /// A new project with the adapter goes into vivasync's repo list, so vivasync tags,
    /// logs and tracks its commits too (PLAN.md, Step 8).
    pub(crate) fn mirror_repo(&mut self, client: Option<ClientId>, repo: PathBuf) {
        let Some(viva) = self.vivasync() else { return };
        let Ok(path) = self.rules_path() else { return };
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let known = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()).and_then(|v| rules::repo_key(&v, &repo));
            if known.is_some() {
                return;
            }
            let notes = match rules::save(&path, Some(&viva), |c| {
                let key = rules::add_repo(c, &repo);
                info!(key, "repo added to vivasync");
                Ok(())
            }) {
                Ok(mut notes) => {
                    notes.insert(0, "vivasync now tracks this repo too".into());
                    notes
                }
                Err(e) => vec![format!("vivasync doesn't know this repo: {e:#}")],
            };
            let _ = events.blocking_send(Event::Tracker(TrackerEvent::Notes { client, notes }));
        });
    }

    /// The worktree's own card in vivasync, when the branch name doesn't carry the code.
    pub(crate) fn worktree_card_job(&mut self, project: &str, card: &str) -> Option<(Vivasync, String)> {
        if !self.uses_vivaos(project) {
            return None;
        }
        let cards = &self.projects.get(project)?.state.cards;
        let code = commit_code(cards.get(card)?, |id| cards.get(id)).to_string();
        Some((self.vivasync()?, code))
    }

    /// The card became a part of another, or of none: vivasync tags new commits in its
    /// worktree with the code they go to now.
    pub(crate) fn retag_worktree(&mut self, project: &str, card: &str) {
        let tree = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.workspace.as_ref()).map(|w| PathBuf::from(&w.worktree));
        let Some(tree) = tree.filter(|t| t.exists()) else { return };
        let Some((viva, code)) = self.worktree_card_job(project, card) else { return };
        tokio::task::spawn_blocking(move || {
            if let Err(e) = viva.set_worktree_card(&tree, &code) {
                warn!(code, "the worktree still tags commits with the old id: {e:#}");
            }
        });
    }

    pub(crate) fn on_tracker_event(&mut self, event: TrackerEvent) {
        let (client, result) = match event {
            TrackerEvent::Found { client, project, query, result } => {
                self.send(client, &DaemonMsg::SearchResults { project, query, result });
                return;
            }
            TrackerEvent::LookedUp { client, project, codes, result } => {
                self.send(client, &DaemonMsg::LookupResults { project, codes, result });
                return;
            }
            TrackerEvent::LocalId { client, project, title, story, id, note, request } => {
                let r = self.add_card(&project, &id, &title, &story, None, "local task").map(|()| note.into_iter().collect());
                // The window's "creating the task…" tile goes (PLAN-29, 29.5).
                if let (Ok(_), Some(request)) = (&r, request) {
                    self.send(client, &DaemonMsg::CardCreated { project: project.clone(), request, card: id.clone() });
                }
                (Some(client), r)
            }
            TrackerEvent::Fetched { client, project, code, id, result } => {
                let r = result.map_err(anyhow::Error::msg).and_then(|(f, notes)| {
                    let kind = if f.kind.eq_ignore_ascii_case("issue") { TaskKind::Issue } else { TaskKind::Task };
                    // VivaOS's id, as it answered (else as it was asked for): the card's own.
                    let vid = Some(f.id.trim().to_string()).filter(|i| !i.is_empty()).or_else(|| Some(id.trim().to_string()).filter(|i| !i.is_empty()));
                    let t = Tracker { adapter: ADAPTER.into(), code: f.code.clone(), project: f.project.clone(), kind, id: vid.clone(), fetched_at: Some(now()) };
                    let vid = vid.map(|i| format!(", VivaOS id {i}")).unwrap_or_default();
                    let what = format!("from VivaOS: {} {} in {} ({}{vid})", kind.label(), f.code, f.project, f.status);
                    self.add_card(&project, &f.code, &f.title, &f.story, Some(t), &what)?;
                    Ok(notes)
                });
                if let Err(e) = &r {
                    // Said on the card's tile, which then goes.
                    warn!("tracker: {e:#}");
                    self.send(client, &DaemonMsg::FetchFailed { project, code, message: format!("{e:#}") });
                    return;
                }
                (Some(client), r)
            }
            TrackerEvent::Made { client, project, card, tracker_project, result } => {
                let r = result.map_err(anyhow::Error::msg).and_then(|(code, notes)| {
                    self.set_tracker(&project, &card, Tracker { adapter: ADAPTER.into(), code, project: tracker_project, kind: TaskKind::Task, id: None, fetched_at: None })?;
                    Ok(notes)
                });
                (Some(client), r)
            }
            TrackerEvent::RulesSaved { client, project, result } => {
                let r = result.map_err(anyhow::Error::msg).and_then(|notes| {
                    self.send_status_rules(client, &project)?;
                    let mut out = vec!["Status rule saved in vivasync's config".to_string()];
                    out.extend(notes);
                    Ok(out)
                });
                (Some(client), r)
            }
            TrackerEvent::TimeLogged { project, card, minutes, result } => return self.on_time_logged(&project, &card, minutes, result),
            TrackerEvent::Leftovers { project, card } => return self.on_leftovers(&project, &card),
            TrackerEvent::Notes { client, notes } => (client, Ok(notes)),
            TrackerEvent::StatusSet { project, card, code, why, result } => {
                let (detail, text) = match &result {
                    Ok(status) => (format!("VivaOS status → {status}: {why}"), format!("{code} is now {status} in VivaOS")),
                    Err(e) => (format!("VivaOS status not changed ({why}): {e}"), format!("{code}: VivaOS status not changed: {e}")),
                };
                match &result {
                    Ok(_) => info!(project, card, "{detail}"),
                    Err(_) => warn!(project, card, "{detail}"),
                }
                timeline(&self.store, &project, &card, now(), "tracker", &detail);
                self.notify(&project, &[DaemonMsg::Notice { text }]);
                return;
            }
            TrackerEvent::Logged { client, project, card, minutes, result } => {
                let r = result.map_err(anyhow::Error::msg).and_then(|()| self.add_logged(&project, &card, minutes));
                (Some(client), r)
            }
        };
        let Some(client) = client else { return };
        match result {
            Ok(notes) if !notes.is_empty() => self.send(client, &DaemonMsg::Notice { text: notes.join("; ") }),
            Ok(_) => {}
            Err(e) => {
                warn!("tracker: {e:#}");
                self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
            }
        }
    }

    /// The time logged in VivaOS no longer counts as unlogged on the card.
    pub(crate) fn add_logged(&mut self, project: &str, card: &str, minutes: u32) -> Result<Vec<String>> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        let secs = u64::from(minutes) * 60;
        c.logged_secs += secs;
        let meta = c.clone();
        store.save_card(project, &meta)?;
        let time = crate::watch::duration_text(secs);
        timeline(&store, project, card, now(), "worklog", &format!("{time} logged in VivaOS"));
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta.clone() }]);
        Ok(vec![format!("{time} logged on {}", meta.code())])
    }

    fn add_card(&mut self, project: &str, id: &str, title: &str, story: &str, tracker: Option<Tracker>, what: &str) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let at = now();
        // A tracker card's id is its own even when its code repeats (another project's).
        let card = match tracker {
            Some(t) => {
                let archived = store.archived(project);
                if let Some(c) = archived.iter().find(|c| c.tracker.as_ref().is_some_and(|x| crate::archive::same_item(x, &t.code, &t.project, t.id.as_deref()))) {
                    anyhow::bail!("{} is archived already ({}: {}); unarchive it from its branch column with Ctrl+O", t.code, c.id, c.title);
                }
                let reserved = archived.into_iter().map(|c| c.id).collect();
                p.state.import_card_beside(title, at, t, &reserved)?
            }
            None => {
                crate::archive::refuse_archived(&store, project, id)?;
                p.state.create_card_with_id(id, title, at, None)?
            }
        };
        let card = p.state.set_has_story(&card.id, !story.trim().is_empty())?;
        let id = card.id.clone();
        store.save_new_card(project, &card)?;
        store.write_story(project, &card.id, story)?;
        store.save_boards(&p.state)?;
        timeline(&store, project, &card.id, at, "created", what);
        let boards = p.state.boards.clone();
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card }, DaemonMsg::BoardsChanged { project: project.into(), boards }]);
        self.guest_arrives(project, &id);
        Ok(())
    }

    fn set_tracker(&mut self, project: &str, card: &str, t: Tracker) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let at = now();
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        let detail = format!("now VivaOS {} in {}; commits tagged #{}: still count", t.code, t.project, c.id);
        c.tracker = Some(t);
        c.updated_at = at;
        let meta = c.clone();
        store.save_card(project, &meta)?;
        timeline(&store, project, card, at, "tracker", &detail);
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        Ok(())
    }
}

#[cfg(test)]
mod batch_tests {
    #[test]
    fn a_parts_note_names_the_task_and_is_safe_on_a_command_line() {
        let task = serde_json::json!({"adapter": "vivaos", "code": "TK-0104", "project": "Shop \"A\" & B", "kind": "task", "id": "11458"});
        let note = super::part_note("TT-15", &serde_json::from_value(task).unwrap());
        assert!(note.contains("TK-0104 is in the project Shop A  B (id 11458)") && note.contains("TT-15, a TaskTrail part of TK-0104"), "{note}");
        assert!(!note.contains(['"', '&', '%', '\n']), "{note}");
    }

    #[test]
    fn a_batch_keeps_codes_once_in_order() {
        // PLAN-29, 29.2.
        let codes: Vec<String> = [" tk-0084", "TK-0091", "TK-0084", "nope", "ST-0050"].map(String::from).into();
        assert_eq!(super::batch_codes(&codes), ["TK-0084", "TK-0091", "ST-0050"]);
        let many: Vec<String> = (100..140).map(|n| format!("TK-0{n}")).collect();
        assert_eq!(super::batch_codes(&many).len(), tasktrail_vivaos::tracker::LOOKUP_LIMIT);
    }
}

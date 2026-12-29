//! Card agents (PLAN.md, Steps 3 and 5): the Planner on Planning cards, the Worker in
//! Work in Progress. Each is a Claude session the daemon owns; its status is kept on the
//! card so it shows on the board and can be resumed after the daemon restarts.

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{now, AgentRecord, AgentRole, AgentStatus, CardMeta, CardStage, Provider, RunStart, WIP};
use tasktrail_proto::{CardId, ClientMsg, DaemonMsg, ProjectId, ProviderInfo, SessionId};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::providers::{self, AgentLaunch};
use crate::state::{ClientId, Daemon, Event, SessionExtra};

/// Which card agent a session is.
#[derive(Debug, Clone)]
pub struct AgentLink {
    pub project: ProjectId,
    pub card: CardId,
    pub role: AgentRole,
    /// Its run among the card's sessions (`SessionRecord::n`).
    pub run: u32,
    /// What it asked for with `tasktrail agent …`, done when its turn ends (PLAN.md, 23.4).
    pub pending: Option<tasktrail_proto::AgentAction>,
    /// A Planner started again after the work began: it updates the plan and tells the
    /// Worker; the card stays on its board.
    pub replan: bool,
}

/// What asking for an agent did: started it (or it was running), or queued it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Started {
    Session(SessionId),
    /// Every Worker slot is taken: it waits, at this place in the queue (1: next).
    Queued(u32),
    /// The card's worktree folder was gone: it is being made again from the branch, and
    /// the agent starts when it is there.
    Remaking { branch: String },
    /// The card had no worktree: it is being made on Planning, so the Planner plans from
    /// the code, and the Planner starts in it when it is there.
    Making,
    /// Its slot is held while what its prompt needs from git is read off the event loop;
    /// it starts when that comes back (PLAN-34 34.3.3 item 1).
    Preparing,
}

/// What an agent's prompt needs from git, read on the git lane before it starts (PLAN-34
/// 34.3.3 item 1): the Reviewer's facts, a clone's original's lock files, a hand-over's
/// worktree state.
#[derive(Debug, Clone, Default)]
pub(crate) struct Prepared {
    pub(crate) facts: Option<crate::review::ReviewFacts>,
    pub(crate) clone_locks: Option<Vec<String>>,
    pub(crate) work: Option<crate::context::WorkState>,
    /// The size of the Planner's conversation, for a Worker that may carry it on.
    pub(crate) planner_context: Option<u64>,
    /// It was never compacted: what the Planner was told is still in it.
    pub(crate) planner_whole: bool,
}

/// The inputs of a prepare job, all owned so it runs on the git lane.
pub(crate) struct PrepareJob {
    meta: CardMeta,
    facts: Option<(tasktrail_core::model::Workspace, Option<tasktrail_core::settings::CheckSettings>)>,
    clone: Option<(String, tasktrail_core::model::Workspace)>,
    work: Option<String>,
    /// The Planner's conversation, to read its size and whether it is whole.
    planner: Option<String>,
    /// Which flags Claude Code has, when the agent needs some.
    flags: bool,
}

impl PrepareJob {
    pub(crate) fn run(self) -> Prepared {
        if self.flags {
            crate::slim::slim();
        }
        Prepared {
            facts: self.facts.map(|(ws, checks)| crate::review::ReviewFacts::of(&self.meta, &ws, &crate::checks::base_of(&ws), checks.as_ref(), None)),
            clone_locks: self.clone.map(|(repo, ws)| clone_locks(&repo, &ws)),
            work: self.work.map(|w| crate::context::WorkState::read(&w)),
            planner_whole: self.planner.as_ref().is_some_and(|id| crate::worker_start::planner_whole(&self.meta, id)),
            planner_context: self.planner.and_then(|id| crate::worker_start::planner_context(&self.meta, &id)),
        }
    }
}

/// The lock files a clone's original changed, which stay out of its diff (PLAN-30.md, 30.5).
fn clone_locks(checkout: &str, ws: &tasktrail_core::model::Workspace) -> Vec<String> {
    let range = format!("{}...{}", crate::checks::base_of(ws), ws.branch);
    let names = tasktrail_core::proc::git(std::path::Path::new(checkout), &["diff", "--name-only", &range]).unwrap_or_default();
    crate::review::lock_files(&names)
}

/// An agent's turn that ended with no verdict: when (its `Stop` hook's stamp), and whether
/// the user answered it since.
#[derive(Debug, Clone)]
pub(crate) struct NoVerdict {
    pub(crate) stop: Option<u64>,
    pub(crate) user_acted: bool,
}

/// An agent whose start waits for its git facts: its slot is held meanwhile.
#[derive(Debug, Clone)]
pub(crate) struct Preparing {
    pub(crate) cols: u16,
    pub(crate) rows: u16,
    /// The window that asked for it: its session opens there when it starts.
    pub(crate) client: Option<ClientId>,
}

/// An agent to start once its card's worktree is made again (`Daemon::after_remake`).
#[derive(Debug, Clone)]
pub struct AfterRemake {
    pub role: AgentRole,
    pub cols: u16,
    pub rows: u16,
    /// Who asked for it: its session opens there.
    pub client: Option<ClientId>,
}

/// A Worker's turn, as its hooks tell it: what moves its card between Work in Progress
/// and Review.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// The user sent it a prompt: it works again.
    Started,
    /// It stopped and waits for the user (the `Stop` hook, or a clean exit).
    Finished,
}

impl Daemon {
    pub(crate) fn on_agent_message(&mut self, client: ClientId, msg: ClientMsg) {
        let result = match msg {
            ClientMsg::StartAgent { project, card, role, cols, rows } => {
                // "The Planner", "the Worker", "the Reviewer" of a column another agent was
                // given is that agent.
                let job = role;
                let role = if role.is_custom() { role } else { self.agent_for(&project, role) };
                // The same agent may work on the column the card is on: the job asked for says
                // where it goes.
                if role != job {
                    if let Err(e) = self.bring_to_job(&project, &card, job) {
                        return self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
                    }
                }
                // At a send-back brake, `c` on the Worker is one more round (PLAN-29, 29.9).
                self.one_more_round(&project, &card, role);
                // A finished card, before the move takes it off its board (PLAN-30.md, 30.15b).
                self.note_finished(&project, &card, role);
                // The user asked for this agent: the card goes to its board first (PLAN.md 27).
                let started = self.bring_to_board(&project, &card, role).and_then(|()| self.start_agent(&project, &card, role, cols, rows, false));
                started.map(|started| match started {
                    Started::Session(id) => {
                        let info = self.sessions[&id].info.clone();
                        self.send(client, &DaemonMsg::SessionStarted { info: info.clone() });
                        let others: Vec<ClientId> =
                            self.ui_clients().into_iter().filter(|c| *c != client).collect();
                        self.send_to(&others, &DaemonMsg::SessionChanged { info });
                    }
                    Started::Queued(position) => {
                        let limit = self.worker_limit().unwrap_or(0) as u32;
                        let waits = self.projects.get(&project).and_then(|p| p.state.cards.get(&card)).and_then(|c| c.waits.clone()).filter(|w| crate::shared::is_worktree_wait(w));
                        self.send(client, &DaemonMsg::AgentQueued { project, card, role, position, limit, waits });
                    }
                    Started::Remaking { branch } => {
                        // Its session opens here when it starts.
                        let key = format!("{project}/{card}");
                        if let Some(a) = self.after_remake.get_mut(&key) {
                            a.client = Some(client);
                        }
                        let text = format!("{card}'s worktree folder was gone: making it again from {branch}; the {} starts after", role.name());
                        self.send(client, &DaemonMsg::Notice { text });
                    }
                    Started::Making => {
                        let key = format!("{project}/{card}");
                        if let Some(a) = self.after_remake.get_mut(&key) {
                            a.client = Some(client);
                        }
                        let text = format!("{card}: making its worktree first, so the {} plans from the code; it starts there after", role.name());
                        self.send(client, &DaemonMsg::Notice { text });
                    }
                    // Its session opens in this window when it starts.
                    Started::Preparing => {
                        if let Some(p) = self.preparing.get_mut(&(project.clone(), card.clone(), role)) {
                            p.client = Some(client);
                        }
                        // Or it goes on when its last run has ended.
                        let ending = self.agent_session(&card, role).filter(|id| self.switch_restarts.contains_key(id));
                        if let Some(id) = ending {
                            self.restart_asked.insert(id, client);
                        }
                    }
                })
            }
            ClientMsg::GiveAgent { project, card, agent, note, cols, rows } => match self.give_card(&project, &card, &agent, &note, false) {
                Ok(role) => {
                    return self.on_agent_message(client, ClientMsg::StartAgent { project, card, role, cols, rows });
                }
                Err(e) => Err(e),
            },
            ClientMsg::Replan { project, card, cols, rows } => {
                let planner = self.agent_for(&project, AgentRole::Planner);
                self.note_finished(&project, &card, planner);
                let started = self.begin_replan(&project, &card).and_then(|()| self.start_agent(&project, &card, planner, cols, rows, false));
                if started.is_err() {
                    self.replans.remove(&(project.clone(), card.clone()));
                }
                started.map(|started| {
                    if let Started::Session(id) = started {
                        let info = self.sessions[&id].info.clone();
                        self.send(client, &DaemonMsg::SessionStarted { info: info.clone() });
                        let others: Vec<ClientId> = self.ui_clients().into_iter().filter(|c| *c != client).collect();
                        self.send_to(&others, &DaemonMsg::SessionChanged { info });
                    }
                })
            }
            ClientMsg::ResumeSession { project, card, n, cols, rows } => match self.resume_run(&project, &card, n) {
                Ok(role) => {
                    return self.on_agent_message(client, ClientMsg::StartAgent { project, card, role, cols, rows });
                }
                Err(e) => Err(e),
            },
            ClientMsg::GetSessionLog { project, card, n } => self.send_session_log(client, &project, &card, n),
            ClientMsg::AcceptFinding { project, card, id } => self.accept_finding(&project, &card, &id),
            ClientMsg::SetCardGate { project, card, gate } => self.set_card_gate(&project, &card, gate),
            ClientMsg::SetCardPriority { project, card, priority } => self.set_card_priority(&project, &card, priority).map(|()| self.pump_queue()),
            ClientMsg::LeaveQueue { project, card } => self.leave_queue(&project, &card),
            ClientMsg::SetCardModel { project, card, role, model } => self.set_card_model(&project, &card, role, model),
            ClientMsg::SetCardEffort { project, card, role, provider, effort } => self.set_card_effort(&project, &card, role, provider, effort),
            ClientMsg::SetCardPrompt { project, card, instruction, template } => self.set_card_prompt(&project, &card, instruction, template),
            ClientMsg::SetCardProvider { project, card, role, provider } => self.set_card_provider(&project, &card, role, provider),
            ClientMsg::SwitchAgent { project, card, role, all, provider, model, now } => {
                self.switch_agent(&project, &card, role, all, provider, model, now, tasktrail_core::model::SwitchReason::User).map(|text| {
                    self.send(client, &DaemonMsg::Switched { project, card, text });
                })
            }
            ClientMsg::ListProviders { refresh } => {
                self.list_providers(client, refresh);
                Ok(())
            }
            ClientMsg::OpenAgentFile { role } => self.open_agent_file(client, role),
            _ => Ok(()),
        };
        if let Err(e) = result {
            self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
        }
    }

    /// The user starts an agent on a finished card (decision 14 of PLAN-30.md): a new
    /// conversation there gets the card's earlier work.
    pub(crate) fn note_finished(&mut self, project: &str, card: &str, role: AgentRole) {
        let Some(p) = self.projects.get(project) else { return };
        let Some(c) = p.state.cards.get(card) else { return };
        if c.is_finished(&p.state.boards) {
            self.finished_starts.insert((project.to_string(), card.to_string(), role));
        }
    }

    /// The live session of a card's agent.
    pub(crate) fn agent_session(&self, card: &str, role: AgentRole) -> Option<SessionId> {
        self.agent_links
            .iter()
            .find(|(id, l)| l.card == card && l.role == role && self.sessions.get(*id).is_some_and(|s| s.pty.is_some()))
            .map(|(id, _)| id.clone())
    }

    /// Every agent works on its own board and nowhere else (PLAN.md 27): the Planner on
    /// Planning, the Worker on Work in Progress, the Reviewer on Review, the user's agents
    /// on their own columns, or on a card the user gave them where no agent works (PLAN.md
    /// 45). Every path that starts an agent checks this.
    pub(crate) fn agent_may_run(&self, project: &str, card: &str, role: AgentRole) -> Result<()> {
        let p = self.projects.get(project).with_context(|| format!("no project {project}"))?;
        let c = p.state.cards.get(card).with_context(|| format!("no card {card}"))?;
        let own = p.state.board_of(role, c).unwrap_or_else(|| role.board().to_string());
        if c.works_here(role) {
            return Ok(());
        }
        let name = |id: &str| p.state.board(id).map(|b| b.name.clone()).unwrap_or_else(|| id.to_string());
        bail!("the {} works only on {}, and {} is on {}", role.name(), name(&own), c.code(), name(&c.home_board))
    }

    /// The card goes to the column with this job, when it is on another one.
    fn bring_to_job(&mut self, project: &str, card: &str, job: AgentRole) -> Result<()> {
        let p = self.projects.get(project).with_context(|| format!("no project {project}"))?;
        let c = p.state.cards.get(card).with_context(|| format!("no card {card}"))?;
        let Some(to) = p.state.boards.iter().find(|b| b.job() == Some(job)).map(|b| b.id.clone()) else { return Ok(()) };
        if c.home_board == to || c.guest_here().is_some() {
            return Ok(());
        }
        if job == AgentRole::Planner && c.stage != CardStage::Planning {
            bail!("planning is locked while {card} is past Planning: the Worker works from the plan as it was");
        }
        if job != AgentRole::Planner && c.workspace.is_none() {
            bail!("{card} has no branch yet: w (or W) makes it, then the work can start");
        }
        self.move_card(project, card, &to, None)
    }

    /// The user starts an agent on a card that is on another board: the card moves to the
    /// agent's board first (the move's own rules apply: nothing goes back to Planning once
    /// it has a branch). An agent that works in the worktree needs one before the move.
    pub(crate) fn bring_to_board(&mut self, project: &str, card: &str, role: AgentRole) -> Result<()> {
        let p = self.projects.get(project).with_context(|| format!("no project {project}"))?;
        let c = p.state.cards.get(card).with_context(|| format!("no card {card}"))?;
        let own = p.state.board_of(role, c).unwrap_or_else(|| role.board().to_string());
        let job = p.state.board(&own).and_then(|b| b.job()).unwrap_or(role);
        if c.works_here(role) {
            return Ok(());
        }
        if p.state.board(&own).is_none() && role.is_custom() {
            bail!("the {} has no board of its own: give it a card with @ on a board without an agent", role.name());
        }
        if p.state.board(&own).is_none() {
            bail!("there is no board for the {} in this project", role.name());
        }
        if job == AgentRole::Planner && c.stage != CardStage::Planning {
            bail!("planning is locked while {card} is past Planning: the Worker works from the plan as it was");
        }
        if job != AgentRole::Planner && c.workspace.is_none() {
            bail!("{card} has no branch yet: w (or W) makes it, then the {} can start", role.name());
        }
        info!(project, card, role = role.name(), to = own, "the user starts an agent off its board: the card moves to it first");
        self.move_card(project, card, &own, None)
    }

    /// Starts (or resumes) a card's agent; a running one is returned as it is. A Worker
    /// over the limit waits in the queue instead (PLAN.md, section 22); `from_queue`: the
    /// queue starts it, its slot is already free.
    pub(crate) fn start_agent(&mut self, project: &str, card: &str, role: AgentRole, cols: u16, rows: u16, from_queue: bool) -> Result<Started> {
        let _timed = tasktrail_core::metrics::timer("start_agent");
        // A re-plan (`Replan`): the Planner runs once on a card that is past Planning.
        let replan = role == self.agent_for(project, AgentRole::Planner) && self.replans.contains(&(project.to_string(), card.to_string()));
        // What it does this time: the job of the column, or its own.
        let job = if replan { AgentRole::Planner } else { self.job_of(project, card, role) };
        let stage = self.project_mut(project)?.state.cards.get(card).map(|c| c.stage);
        if job == AgentRole::Planner && !replan && stage.is_some_and(|s| s != CardStage::Planning) {
            bail!("planning is locked while {card} is past Planning: re-plan it from its agents (c, then p) to plan again from where the work is");
        }
        // Only on its own board: the queue, an arrival or a remake may come after a move.
        if !replan {
            self.agent_may_run(project, card, role)?;
        }
        if let Some(id) = self.agent_session(card, role) {
            // Stopped by the move to another column it also works on: it goes on once that
            // run has ended.
            if self.stopped_agents.contains(&id) && self.was_given_column(project, role) {
                self.switch_restarts.insert(id, (cols, rows));
                return Ok(Started::Preparing);
            }
            return Ok(Started::Session(id));
        }
        // Already being prepared: it starts when its facts come back.
        if self.preparing.contains_key(&(project.to_string(), card.to_string(), role)) {
            return Ok(Started::Preparing);
        }
        // The Planner plans from the code as it is: a card on Planning with no worktree
        // gets one first (from the default source branch), then the Planner starts in it.
        if job == AgentRole::Planner && !replan && self.makes_branch(project, card) {
            let has_ws = self.projects.get(project).and_then(|p| p.state.cards.get(card)).is_some_and(|c| c.workspace.is_some());
            if !has_ws {
                return self.make_then_plan(project, card, cols, rows);
            }
        }
        // An agent the user gave the card, on a board without one.
        let guest = self.guest(project, card).filter(|g| g.role == role);
        // Every agent but the Planner works in the card's worktree: a folder that went
        // missing is made again from the card's branch first, then the agent starts. (One
        // given the card reads the main checkout then.)
        if job != AgentRole::Planner && guest.is_none() {
            let ws = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.workspace.clone());
            if let Some(ws) = ws.filter(|w| !w.in_primary && !std::path::Path::new(&w.worktree).exists()) {
                return self.remake_then_start(project, card, role, cols, rows, &ws.branch);
            }
        }
        // A card waits once: a Planner asked for while another of its agents waits starts at once.
        let waiting = self.queue.iter().find(|w| w.project == project && w.card == card).map(|w| w.role);
        let queues = !from_queue && !(job == AgentRole::Planner && waiting.is_some_and(|w| w != role));
        if queues {
            if let Some(pos) = self.queue_position(project, card) {
                return Ok(Started::Queued(pos));
            }
        }
        let global = self.store.global_settings();
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let meta = p.state.cards.get(card).cloned().with_context(|| format!("no card {card}"))?;
        let repo = p.state.meta.repo_path.clone();
        let dir = store.card_dir(project, card);
        let checkout = repo.clone();
        let provider = meta.providers.get(&role).copied().unwrap_or(global.provider);
        // The card's model belongs to its provider; else that provider's default.
        let model = meta.models.get(&role).cloned().or_else(|| global.default_model(provider, role)).unwrap_or_default();
        if let Some(why) = tasktrail_core::settings::model_problem(&model) {
            anyhow::bail!("the {}'s model: {why}; pick another in the Run agent panel (p)", role.name());
        }
        // One that worked on another board has its conversation about something else.
        let previous = ran_before(&meta, role).filter(|_| match &guest {
            Some(g) => crate::guests::goes_on(&meta, role, &g.board),
            None => !role.is_custom() || meta.sessions.iter().rev().find(|s| s.role == role).is_none_or(|s| s.guest.is_none()),
        }).cloned();
        // Decide first, cheaply (PLAN-34 34.3.3 item 1): an agent that waits builds nothing
        // until it leaves the queue.
        // Over the limit, or another card's agent in its
        // shared worktree (PLAN.md, 23.6): it joins the queue, and the queue starts what it
        // can (closing an idle Worker if that makes room).
        let blocked = if queues && !meta.only_reads(role) {
            self.worktree_block(project, card, role).or_else(|| self.sharer_waiting(project, card, role))
        } else {
            None
        };
        // One the user gives the card starts at once; a board's agent waits its turn.
        let limited = guest.as_ref().is_none_or(|g| g.arrived) && self.worker_limit().is_some();
        let browser = if from_queue { None } else { self.browser_wait(project, card, role) };
        if queues && (blocked.is_some() || browser.is_some() || limited) {
            let full = limited && self.worker_limit().is_some_and(|limit| self.workers_running() >= limit);
            // With a place free, the ones in the queue wait for something of their own (their
            // worktree, their CLI's limit): that holds no other card back.
            if blocked.is_some() || browser.is_some() || full {
                let record = match previous.clone() {
                    Some(a) => a,
                    None => AgentRecord { role, provider, model: model.clone(), session_id: String::new(), status: AgentStatus::Queued, started_at: now() },
                };
                let waiting = crate::queue::Waiting { project: project.into(), card: card.into(), role, cols, rows, seq: 0, previous: previous.clone() };
                let why = match (&blocked, &browser) {
                    (Some(b), _) => b.text(),
                    (None, Some(why)) => why.clone(),
                    _ => "every slot is taken".to_string(),
                };
                let pos = self.enqueue(waiting, record, &why);
                if let Some(b) = &blocked {
                    let text = self.worktree_wait(project, card, b);
                    self.set_waits(project, card, Some(text));
                } else if browser.is_some() {
                    self.set_waits(project, card, browser);
                }
                self.pump_queue();
                if self.preparing.contains_key(&(project.to_string(), card.to_string(), role)) {
                    return Ok(Started::Preparing);
                }
                return Ok(match self.agent_session(card, role) {
                    Some(id) => Started::Session(id),
                    None => Started::Queued(self.queue_position(project, card).unwrap_or(pos)),
                });
            }
        }
        // Prepare: what the prompt needs from git is read on the git lane, its slot held
        // meanwhile; it starts when that comes back.
        let key = (project.to_string(), card.to_string(), role);
        let prepared = match self.prepared.remove(&key) {
            Some(p) => p,
            None => match self.prepare_inputs(project, &meta, role, provider) {
                Some(job) => {
                    self.preparing.insert(key.clone(), Preparing { cols, rows, client: None });
                    let events = self.events.clone();
                    self.git_lane.run(move || {
                        let t = tasktrail_core::metrics::start();
                        // A job that panics still lets the agent start (its slot is held).
                        let prepared = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job.run())).unwrap_or_default();
                        if let Some(t) = t {
                            tasktrail_core::metrics::took("agent_prepare", t, format_args!("role={}", key.2.name()));
                        }
                        let _ = events.blocking_send(Event::Prepared { project: key.0, card: key.1, role: key.2, prepared: Box::new(prepared) });
                    });
                    return Ok(Started::Preparing);
                }
                None => Prepared::default(),
            },
        };
        // A conversation another agent has open now (the Worker carrying on the Planner's, while
        // the Planner plans again) isn't opened twice. One told to stop is on its way out.
        let in_use = |id: &str| {
            self.agent_links.iter().any(|(sid, l)| {
                !(l.card == card && l.role == role)
                    && !self.stopped_agents.contains(sid)
                    && self.sessions.get(sid).is_some_and(|s| s.pty.is_some() && s.info.agent_session_id.as_deref() == Some(id))
            })
        };
        // The cards of a group on one worktree share a conversation per agent: on its first
        // start here, it goes on in the one it had on the group's card before (PLAN.md, 51).
        let group = if guest.is_none() { self.group(project, card) } else { Vec::new() };
        let new_here = previous.as_ref().is_none_or(|a| !resumable(&meta, a.provider, &a.session_id)) && !meta.switches.get(&role).is_some_and(|s| s.pending);
        let folder = meta.workspace.as_ref().map(|w| w.worktree.clone()).unwrap_or_default();
        let shared = crate::shared::conversations_of(&group, role, provider, &model)
            .into_iter()
            .find(|(_, s)| new_here && providers::can_resume_in(provider, &s.session_id, &folder))
            .filter(|(_, s)| !in_use(&s.session_id))
            .map(|(code, s)| (code.to_string(), s.session_id.clone()));
        // The Worker's first start may carry on the Planner's conversation on the Worker's
        // model (same CLI only): it knows the plan as the Planner worked it out, and gets
        // its own prompt as the next message (worker_start.rs).
        let planning = self.agent_for(project, AgentRole::Planner);
        let planner = meta.agent(planning).filter(|_| job == AgentRole::Worker && planning != role && previous.is_none() && shared.is_none()).cloned();
        let project_settings = self.projects.get(project).map(|p| p.state.meta.settings.clone()).unwrap_or_default();
        let chosen = crate::capabilities::for_start(&meta, role, provider, None, &global, &project_settings);
        let choice = planner.as_ref().map(|p| {
            let plan = store.read_plan(project, card).map(|p| crate::checks::text_hash(&p));
            let talk = crate::worker_start::PlannerTalk {
                same_cli: p.provider == provider,
                saved: resumable(&meta, p.provider, &p.session_id),
                // One that was told to stop is on its way out.
                in_use: self.agent_session(card, planning).is_some_and(|id| !self.stopped_agents.contains(&id)),
                same_model: p.model == model,
                same_tools: crate::capabilities::of_conversation(&meta, &p.session_id) == chosen,
                edited: meta.plan_seen.is_some() && plan.is_some() && plan != meta.plan_seen,
                context: prepared.planner_context,
            };
            // The group's Planners go on in that conversation, its Workers in one of their own.
            if !group.is_empty() {
                return (false, "the group's Workers share one, apart from the Planners'".to_string());
            }
            crate::worker_start::choose(&global.agents, &talk)
        });
        let continues = choice.as_ref().is_some_and(|(continues, _)| *continues);
        let start_reason = match &shared {
            Some((code, _)) => Some(format!("{code}'s {}, of the same group and worktree", role.name())),
            None => choice.map(|(_, why)| why),
        };
        // Where the Worker may not have the Planner's conversation, the plan hands over more.
        let hands_over = job == AgentRole::Planner && {
            let worker = meta.providers.get(&self.agent_for(project, AgentRole::Worker)).copied().unwrap_or(global.provider);
            worker != provider || !group.is_empty() || global.agents.worker_start() != tasktrail_core::settings::WorkerStart::Always
        };
        // The user's own instructions for this agent replace its job (agents\<agent>.md).
        let own_raw = tasktrail_core::agent_files::read(store.data_dir(), role).map(|(_, text)| text);
        let exe = crate::review::slashes(&tasktrail_core::paths::sibling_exe("tasktrail"));
        // What the agents after the Planner work from, out of the card's channel.
        let brief = || brief_part(&meta.title, store.read_plan(project, card).as_deref(), &store.read_story(project, card), &dir, &exe);
        if role.is_custom() && job != role && !self.custom_agents(project).iter().any(|a| a.role() == role) {
            bail!("there is no agent called {} in the rules any more (Settings → Agent rules)", role.name());
        }
        let (cwd, prompt, own) = match job {
            AgentRole::Planner => {
                if meta.stage != CardStage::Planning && !replan {
                    bail!("planning is locked while {card} is past Planning: the Worker works from the plan as it was");
                }
                let story = store.read_story(project, card);
                // Always in the card's worktree when it has one; before the branch, the checkout.
                let cwd = meta.workspace.as_ref().filter(|w| std::path::Path::new(&w.worktree).exists()).map(|w| w.worktree.clone()).unwrap_or(repo);
                let own = own_job(own_raw.as_deref(), role, &meta, &cwd, &checkout, &dir);
                let job = if replan { replan_prompt(&meta, &dir, &exe, own.is_some()) } else { planner_prompt(&meta, &dir, &exe, own.is_some(), hands_over) };
                (cwd, format!("{}\n\n---\n\n{}", story_part(&story, &meta.title, &dir), job), own)
            }
            AgentRole::Worker => {
                let Some(ws) = meta.workspace.clone() else {
                    bail!("{card} has no workspace yet: move it to Work in Progress first");
                };
                if !std::path::Path::new(&ws.worktree).exists() {
                    bail!("{card}'s worktree folder {} is gone: w makes it again from {}", ws.worktree, ws.branch);
                }
                let commit = self.projects.get(project).map(|p| p.state.meta.settings.commit.clone()).unwrap_or_default();
                let shared: Vec<String> = self.sharers(project, card).iter().map(|s| s.code().to_string()).collect();
                let own = own_job(own_raw.as_deref(), role, &meta, &ws.worktree, &checkout, &dir);
                // Carrying on the Planner: the plan and story are already in the
                // conversation, unless the plan was changed by hand since (PLAN-30.md, 30.7).
                let plan = continues.then(|| {
                    let plan = store.read_plan(project, card).map(|p| crate::checks::text_hash(&p));
                    plan.is_some() && plan == meta.plan_seen
                });
                let prompt = worker_prompt(&meta, &ws, &exe, &commit, &shared, own.is_some(), plan);
                // The plan it wrote in this conversation isn't given to it twice.
                let prompt = if plan == Some(true) { prompt } else { format!("{}\n\n---\n\n{prompt}", brief()) };
                (ws.worktree.clone(), prompt, own)
            }
            AgentRole::Reviewer => {
                let Some(ws) = meta.workspace.clone() else {
                    bail!("{card} has no workspace: there is nothing to review yet");
                };
                if !std::path::Path::new(&ws.worktree).exists() {
                    bail!("{card}'s worktree folder {} is gone: w makes it again from {}", ws.worktree, ws.branch);
                }
                let base = crate::checks::base_of(&ws);
                let shared: Vec<String> = self.sharers(project, card).iter().map(|s| s.code().to_string()).collect();
                let own = own_job(own_raw.as_deref(), role, &meta, &ws.worktree, &checkout, &dir);
                let checks = self.projects.get(project).map(|p| p.state.meta.settings.checks.clone());
                let facts = prepared.facts.clone().unwrap_or_else(|| crate::review::ReviewFacts::of(&meta, &ws, &base, checks.as_ref(), None));
                let prompt = crate::review::reviewer_prompt(&meta, &ws, &tracker_part(&meta, false), &shared, own.is_some(), &facts);
                (ws.worktree.clone(), format!("{}\n\n---\n\n{prompt}", brief()), own)
            }
            AgentRole::Custom(name) if guest.is_some() => {
                let guest = guest.as_ref().expect("checked");
                let Some(agent) = self.custom_agents(project).into_iter().find(|a| a.role() == role) else {
                    bail!("there is no agent called {name} in the rules any more (Settings → Agent rules)");
                };
                let ws = crate::guests::worktree_of(&meta);
                let cwd = ws.map_or(repo, |w| w.worktree.clone());
                let own = own_job(own_raw.as_deref(), role, &meta, &cwd, &checkout, &dir);
                let changes = ws.filter(|_| !meta.commits.is_empty()).map(|w| {
                    let base = crate::checks::base_of(w);
                    let facts = prepared.facts.clone().unwrap_or_else(|| crate::review::ReviewFacts::of(&meta, w, &base, None, None));
                    let range = format!("{base}...HEAD");
                    format!(" The task's changes: `git log --oneline {base}..HEAD` and `{}`.{}", facts.diff(&range), facts.locks_line(&range))
                });
                let board = self.board_name(project, &guest.board);
                let prompt = crate::guests::prompt(agent.role().name(), &board, &meta, guest, &tracker_part(&meta, false), changes.as_deref().unwrap_or_default());
                (cwd, format!("{}\n\n---\n\n{prompt}", brief()), own)
            }
            AgentRole::Custom(name) => {
                if !self.custom_agents(project).iter().any(|a| a.role() == role) {
                    bail!("there is no agent called {name} in the rules any more (Settings → Agent rules)");
                }
                let Some(ws) = meta.workspace.clone() else {
                    bail!("{card} has no workspace: w picks its branch first");
                };
                if !std::path::Path::new(&ws.worktree).exists() {
                    bail!("{card}'s worktree folder {} is gone: w makes it again from {}", ws.worktree, ws.branch);
                }
                let base = crate::checks::base_of(&ws);
                let shared: Vec<String> = self.sharers(project, card).iter().map(|s| s.code().to_string()).collect();
                let board = self.board_name(project, role.board());
                let facts = prepared.facts.clone().unwrap_or_else(|| crate::review::ReviewFacts::of(&meta, &ws, &base, None, None));
                let own = own_job(own_raw.as_deref(), role, &meta, &ws.worktree, &checkout, &dir);
                let prompt = crate::review::custom_prompt(name, &board, &meta, &ws, &base, &tracker_part(&meta, false), &shared, &facts, own.is_some());
                (ws.worktree.clone(), format!("{}\n\n---\n\n{prompt}", brief()), own)
            }
        };
        // A clone: what the original's agents did, to do the same here.
        let prompt = match meta.cloned_from.as_deref() {
            Some(from) => {
                let original = self.projects.get(project).and_then(|p| p.state.cards.get(from)).cloned();
                // The lock files the original changed stay out of its diff (PLAN-30.md, 30.5).
                let locks = prepared.clone_locks.clone().or_else(|| original.as_ref().and_then(|o| o.workspace.as_ref()).map(|w| clone_locks(&checkout, w)));
                let part = clone_part(from, original.as_ref(), meta.workspace.as_ref(), &store.card_dir(project, from), &store.sessions_dir(project, from), &locks.unwrap_or_default());
                format!("{prompt}\n\n{part}")
            }
            None => prompt,
        };
        // Resume only the same CLI on the same model, and only a conversation the CLI saved:
        // an agent that never got its prompt left none, so it starts afresh.
        // One that is open in another agent isn't opened twice: this one starts afresh (on a
        // finished card too, decision 16 of PLAN-30.md).
        let own_talk = previous.as_ref().filter(|a| !continues && a.provider == provider && a.model == model && resumable(&meta, provider, &a.session_id) && !in_use(&a.session_id)).cloned();
        let resume = continues || shared.is_some() || own_talk.is_some();
        // Its own, which went on with other cards since: it is told which card it is back on.
        let back_on = own_talk.as_ref().is_some_and(|a| {
            let last = meta.sessions.iter().filter(|s| s.session_id == a.session_id).map(|s| s.started_at).max().unwrap_or(0);
            let cards = self.projects.get(project).into_iter().flat_map(|p| p.state.cards.values());
            cards.filter(|c| c.id != card).flat_map(|c| &c.sessions).any(|s| s.session_id == a.session_id && s.started_at >= last)
        });
        let back_on = back_on.then(|| tasktrail_core::team::back_on(role, &meta, &dir));
        // The user's rules for this agent (PLAN.md, 23.2): its job goes into the prompt, its
        // permissions only to the guard, which checks every tool call.
        // The column whose restrictions hold beside the agent's rules (PLAN-47); a re-plan
        // is Planning's work, wherever the card is.
        let column = if replan { tasktrail_core::model::PLANNING.to_string() } else { meta.home_board.clone() };
        let (mut rules, mut guard) = agent_rules(&store, project, card, role, &cwd, &checkout, &dir, Some(column))?;
        // A worktree whose node_modules are hard links to a stored copy: installs go through
        // `tasktrail deps run`, so shared files are never rewritten (PLAN-31, 31.3.6).
        if meta.workspace.as_ref().and_then(|w| w.deps.as_ref()).is_some_and(|d| d.hard_links && d.shared) {
            guard.builtin.push(tasktrail_core::rules::deps_rule());
            rules.rules.push(tasktrail_core::rules::deps_rule());
        }
        if job == AgentRole::Reviewer && self.holds_diff(project, card, provider) {
            guard.set_testing(true);
        }
        if meta.only_reads(role) {
            guard.places.reads_only = true;
            guard.builtin.extend(tasktrail_core::permissions::reading_only(role));
        }
        // The user's file is the whole job: the rules' job text gives way (their rules stay).
        if own_raw.is_some() {
            rules.job.clear();
        }
        // The agent directory is there when it asks (PLAN.md, 23.5): one line, nothing more.
        let own_exe = guard.places.tasktrail.replace('\\', "/");
        let team = match &guest {
            Some(_) => tasktrail_core::team::guest_line(&own_exe),
            None => tasktrail_core::team::prompt_line(&own_exe, role),
        };
        // What it may do to cards.
        let team = match tasktrail_core::cardwork::prompt_line(&own_exe, &rules.cards, role) {
            Some(cards) => format!("{team}\n{cards}"),
            None => team,
        };
        // What the user's agents found out before.
        let team = match tasktrail_core::channel::reports_line(&dir, &own_exe, role) {
            Some(reports) => format!("{team}\n{reports}"),
            None => team,
        };
        // Whom it may ask, as the user's settings say now.
        let own_id = shared.as_ref().map(|(_, id)| id.clone()).or_else(|| if continues { planner.as_ref() } else { own_talk.as_ref() }.map(|a| a.session_id.clone()));
        let ask = tasktrail_core::team::ask_line(&guard.places.tasktrail.replace('\\', "/"), &crate::ask::may_ask(&global.ask, &self.agents_of(project), &meta, role, own_id.as_deref()));
        let team = match &ask {
            Some(ask) => format!("{team}\n{ask}"),
            None => team,
        };
        // Where the task's app runs, for every agent; the Planner only once it has a
        // workspace (PLAN-29, 29.10).
        let urls = self.task_urls(project, card);
        guard.places.apps = urls.as_ref().map(|u| u.own_hosts()).unwrap_or_default();
        guard.places.curl = job == AgentRole::Reviewer;
        // A conversation of its own that it goes on with keeps the tools it began with, but
        // not the effort: that is always the one chosen now.
        let capabilities = own_talk.as_ref().map_or(chosen, |a| crate::capabilities::for_start(&meta, role, provider, Some(&a.session_id), &global, &project_settings));
        guard.browser = crate::browser::guard_for(job, &capabilities, urls.as_ref().ok(), &project_settings);
        let exe = guard.places.tasktrail.replace('\\', "/");
        let address = match (&urls, meta.workspace.is_some()) {
            (_, false) => String::new(),
            (u, true) => format!("\n{}", tasktrail_core::urls::prompt_line(u.as_ref().ok(), u.as_ref().err().map_or("", |w| w.as_str()), matches!(job, AgentRole::Worker | AgentRole::Reviewer), &exe)),
        };
        let address = if job == AgentRole::Reviewer && urls.is_ok() { format!("{address} `curl` to that address runs too.") } else { address };
        let address = format!("{address}{}", crate::capabilities::browser_line(&capabilities, provider));
        // Who sizes the task, for the buffer of its logged time (PLAN-29, 29.8).
        let size = tasktrail_core::tasktime::size_prompt(&exe, &job, meta.size.as_ref()).map(|l| format!("\n{l}")).unwrap_or_default();
        // A new conversation where this role (or the card) worked before (PLAN-30.md, 30.15a,
        // 30.15b, 30.17a), after the role's own prompt and before the rules: after a switch,
        // the hand-over; on a finished card, its earlier work; else one line naming the
        // earlier sessions. A resumed conversation has them already.
        let switch = meta.switches.get(&role).filter(|s| s.pending).cloned();
        let finished = self.finished_starts.contains(&(project.to_string(), card.to_string(), role));
        let sessions_dir = store.sessions_dir(project, card);
        let context_part = match (context_kind(switch.is_some(), resume && shared.is_none(), finished), &switch) {
            (ContextKind::Handover, Some(sw)) => {
                let work = prepared.work.clone().or_else(|| meta.workspace.as_ref().map(|w| crate::context::WorkState::read(&w.worktree))).unwrap_or_default();
                Some(crate::context::handover(&meta, role, sw, &dir, &sessions_dir, &work, &exe))
            }
            (ContextKind::EarlierWork, _) => crate::context::earlier_work(&meta, &sessions_dir, &exe),
            (ContextKind::Pointer, _) => earlier_part(&meta, role, false, &exe).or_else(|| {
                // A Worker with a conversation of its own: where the Planner's is.
                let planned = job == AgentRole::Worker && meta.sessions.iter().any(|s| s.role == planning && planning != role);
                planned.then(|| tasktrail_core::context::planner_line(&exe, &meta))
            }),
            _ => None,
        };
        let prompt = match context_part {
            Some(part) => format!("{prompt}\n\n{part}"),
            None => prompt,
        };
        // Switched back to a conversation its first CLI still has: what happened meanwhile
        // is typed in after it resumes.
        if let (Some(sw), true) = (&switch, resume) {
            let text = crate::context::catch_up(&meta, role, sw, &dir, &sessions_dir, &exe);
            let key = (card.to_string(), role);
            let text = match self.take_followup(project, card, role) {
                // Asked again while it waited for a slot: once is enough.
                Some(other) if other.starts_with(&text) => other,
                Some(other) => format!("{text}\n\n{other}"),
                None => text,
            };
            self.followups.insert(key, text);
        }
        let prompt = format!("{prompt}\n\n{}\n{team}{size}{address}", tasktrail_core::rules::prompt_part(&rules, &guard.places));
        // [instruction][template][story and the role's job] (PLAN.md, section 20).
        let template = meta.template.as_deref().and_then(|n| global.template(n)).or_else(|| {
            global.default_template(meta.kind()).and_then(|n| global.template(n))
        });
        // What its instructions are made of, to tell a resumed conversation when they change.
        let parts = Instructions { job: own_raw.as_deref().unwrap_or(&rules.job), instruction: meta.instruction.as_deref().unwrap_or(""), template: template.map_or("", |t| t.text.as_str()) };
        let whole = |instruction: &str, template: &str| {
            let prompt = compose(Some(instruction), Some(template), prompt.clone());
            // The user's own file is who the agent is: it opens the prompt (PLAN-30, 30.18).
            match &own {
                Some(own) => who_you_are(own, prompt),
                None => prompt,
            }
        };
        // All of it, to read again after its conversation was compacted.
        let all = whole(parts.instruction, parts.template);
        tasktrail_core::store::write_atomic(&tasktrail_core::team::prompt_path(&dir, role), all.as_bytes())?;
        let prompt = match (&shared, planner.as_ref().filter(|_| continues)) {
            (Some((code, _)), _) => format!("{}\n\n{all}", next_card(code, role, meta.code())),
            (None, Some(p)) => {
                // The Planner was given the card's instruction and template in this conversation.
                let has = if prepared.planner_whole { parts.in_conversation(&meta, &p.session_id) } else { (false, false) };
                let still = if has.0 || has.1 { STILL_HOLDS } else { "" };
                format!("{PLANNER_OVER}{still}\n\n{}", whole(if has.0 { "" } else { parts.instruction }, if has.1 { "" } else { parts.template }))
            }
            (None, None) => all,
        };
        let session_id = match (&shared, &planner, &own_talk) {
            (Some((_, id)), _, _) => id.clone(),
            (None, Some(p), _) if continues => p.session_id.clone(),
            (None, _, Some(a)) => a.session_id.clone(),
            _ => providers::new_session_id(provider),
        };
        // What TaskTrail has to tell it this time (the Reviewer's findings, a new review
        // round): in the first prompt of a new session, and the prompt a resumed one starts
        // with. It isn't typed in: a CLI that is still loading takes the text and the Enter
        // as one paste, and the step then waits in its input box for the user.
        let followup = self.take_followup(project, card, role);
        // One that a restart must not lose is on the card as well.
        let kept = self.projects.get(project).and_then(|p| p.state.cards.get(card)).is_some_and(|c| c.next_steps.contains_key(&role));
        let mut prompt = prompt;
        // Its own conversation, but from a column with another job: it gets these instructions.
        let new_job = own_talk.is_some() && meta.jobs.get(&role).copied().unwrap_or(role) != job;
        if new_job {
            prompt = format!("{NEW_JOB}\n\n{prompt}");
        }
        // A new session, or another's carried on: the prompt goes in at the start.
        let sends_prompt = own_talk.is_none() || new_job;
        // The prompt has its instructions; a resumed conversation has the ones it was given,
        // or unknown ones (a run from before they were kept), which nothing is said about.
        let had = if sends_prompt { Some(parts.key()) } else { meta.sessions.iter().rev().find(|s| s.role == role && s.session_id == session_id).and_then(|s| s.instructions.clone()) };
        let changed = match &had {
            Some(had) if *had != parts.key() => {
                let own = own.as_deref().unwrap_or(&rules.job);
                let file = dir.join(tasktrail_core::agent_files::file_name(role).replace(".md", ".instructions.md"));
                tasktrail_core::store::write_atomic(&file, parts.changed_since(had, own).as_bytes())?;
                let note = format!("The user changed your instructions since this conversation began: read {} first. What it says replaces what you were told before.", file.display().to_string().replace('\\', "/"));
                Some(crate::review::NewInstructions { note, key: parts.key() })
            }
            _ => None,
        };
        // A resumed conversation has its instructions: it is given its next step alone, after
        // the note that they changed.
        let step = followup.as_ref().filter(|_| !sends_prompt).map(|text| {
            let text = ask.as_ref().map_or(text.clone(), |ask| format!("{text} {ask}"));
            let text = match &changed {
                Some(new) => format!("{} {text}", new.note),
                None => text,
            };
            match &back_on {
                Some(back) => format!("{back} {text}"),
                None => text,
            }
        });
        let (had, changed) = match (&step, changed) {
            (Some(_), Some(new)) => (Some(new.key), None),
            (_, changed) => (had, changed),
        };
        // Resumed with nothing to do yet: Claude is told as it resumes (its hook), another CLI
        // with TaskTrail's next message.
        let changed = match back_on.filter(|_| step.is_none()) {
            Some(_) if provider == Provider::Claude => {
                guard.back_on = true;
                changed
            }
            Some(back) => {
                let (note, key) = changed.map_or((None, had.clone().unwrap_or_default()), |c| (Some(c.note), c.key));
                Some(crate::review::NewInstructions { note: [Some(back), note].into_iter().flatten().collect::<Vec<_>>().join(" "), key })
            }
            None => changed,
        };
        match (&step, &followup) {
            (Some(step), _) => prompt = step.clone(),
            (None, Some(text)) => prompt = format!("{prompt}\n\n{text}"),
            _ => {}
        }
        let title = format!("{card} {} · {}", role.name(), meta.title);
        let sent = sends_prompt.then(|| prompt.clone());
        let extra = SessionExtra {
            env: {
                let mut env = vec![("TASKTRAIL_CARD".into(), card.to_string()), ("TASKTRAIL_PROJECT".into(), project.to_string()), crate::devurl::role_env(role)];
                env.extend(urls.as_ref().map(|u| u.env()).unwrap_or_default());
                env
            },
            project: Some(project.to_string()),
            card: Some(card.to_string()),
            role: Some(role),
            agent: Some(AgentLaunch {
                provider,
                session_id: session_id.clone(),
                resume,
                model: Some(model.clone()).filter(|m| !m.is_empty()),
                add_dir: Some(dir.clone()),
                prompt: Some(prompt),
                prompt_on_resume: sends_prompt || step.is_some(),
                capabilities: capabilities.clone(),
                sandbox: provider == Provider::Codex && global.agents.codex_sandbox,
                guard: Some(guard),
                workdir: Some(std::path::PathBuf::from(&cwd)),
            }),
        };
        let mut unmet: Vec<String> = capabilities.unsupported(provider).into_iter().map(|w| format!("{} {w}", provider.name())).collect();
        if provider == Provider::Claude {
            unmet.extend(crate::capabilities::claude_notes(&capabilities, std::path::Path::new(&cwd)));
        }
        unmet.extend(crate::capabilities::playwright_missing(&capabilities));
        let id = match self.start_session(None, Some(cwd), title, cols, rows, extra) {
            Ok(id) => id,
            Err(e) => {
                if let Some(text) = followup {
                    self.followups.insert((card.to_string(), role), text);
                }
                return Err(e);
            }
        };
        if let Some(new) = changed {
            self.new_instructions.insert(id.clone(), new);
            timeline(&store, project, card, now(), "agent", &format!("the {}'s instructions changed: it is told with TaskTrail's next message to it", role.name()));
        }
        // A resumed one's step stays on the card until its turn starts (`on_worker_turn`): a
        // resume that fails doesn't lose it.
        if followup.is_some() && kept && step.is_none() {
            self.step_given(project, card, role);
        }
        self.clear_worktree_wait(project, card);
        if let Some(g) = &guest {
            let board = g.board.clone();
            self.edit_card(project, card, |c| c.guest.as_mut().filter(|g| g.board == board).is_some_and(|g| std::mem::take(&mut g.done)));
        }
        if role.works_in_tree() && !meta.only_reads(role) {
            self.note_worktree_start(project, card);
        }
        self.write_dev_json(project, card);
        info!(project, card, role = role.name(), session = id, resume, "agent started");

        // As the session says: starting (a prompt was given) or idle (resumed, waiting).
        let status = self.sessions.get(&id).map(|s| s.info.status.clone()).unwrap_or(AgentStatus::Starting);
        let record = AgentRecord { role, provider, model, session_id, status, started_at: now() };
        // Every run is kept on the card, with its output (PLAN.md, 23.5).
        let start = match (continues, resume) {
            _ if shared.is_some() => RunStart::Shared,
            (true, _) => RunStart::ContinuedPlanner,
            (false, true) => RunStart::Resumed,
            (false, false) => RunStart::Fresh,
        };
        let began = crate::history::Began { start, start_reason: start_reason.clone(), instructions: had, guest: guest.as_ref().map(|g| g.board.clone()), capabilities: Some(capabilities).filter(|c| !c.is_default()) };
        let run = self.begin_run(project, card, &id, &record, began);
        if let Some(old) = Some(provider).filter(|p| *p == Provider::Claude).and_then(|_| tasktrail_core::rules::old_claude(crate::slim::claude_version())) {
            timeline(&store, project, card, record.started_at, "rule", &old);
        }
        if !unmet.is_empty() {
            timeline(&store, project, card, record.started_at, "agent", &format!("the {} started without all its settings: {}", role.name(), unmet.join("; ")));
        }
        self.context_started(&id, &dir, sent.as_deref());
        if let Some(step) = &step {
            self.note_typed(&id, step);
        }
        // The hand-over (or catch-up) and the finished card's part were given.
        self.finished_starts.remove(&(project.to_string(), card.to_string(), role));
        if switch.is_some() {
            self.edit_card(project, card, |c| match c.switches.get_mut(&role) {
                Some(sw) if sw.pending => {
                    sw.pending = false;
                    true
                }
                _ => false,
            });
        }
        self.edit_card(project, card, |c| {
            let was = c.jobs.get(&role).copied();
            if job == role {
                c.jobs.remove(&role);
            } else {
                c.jobs.insert(role, job);
            }
            was != c.jobs.get(&role).copied()
        });
        self.replans.remove(&(project.to_string(), card.to_string()));
        self.agent_links.insert(id.clone(), AgentLink { project: project.into(), card: card.into(), role, run, pending: None, replan });
        if job == AgentRole::Reviewer {
            self.browser_started(&id);
        }
        let what = if shared.is_some() {
            "goes on in a conversation of its group"
        } else if continues {
            "carries on the Planner's conversation"
        } else if resume {
            "resumed"
        } else {
            "started"
        };
        let why = match &start_reason {
            Some(why) if resume => format!(": {why}"),
            Some(why) => format!(" in a conversation of its own: {why}"),
            None => String::new(),
        };
        timeline(&store, project, card, record.started_at, "agent", &format!("{} {what} ({}){why}", role.name(), describe(provider, &record.model)));
        self.save_agent(project, card, record)?;
        Ok(Started::Session(id))
    }

    /// The card's worktree folder is gone: it is made again from `branch`, and the agent
    /// starts when it is there (`started_after_remake`).
    /// What an agent's start will need from git or a transcript, to read on the git lane;
    /// `None` when it needs nothing (a Planner, most Workers' first start).
    fn prepare_inputs(&self, project: &str, meta: &CardMeta, role: AgentRole, provider: Provider) -> Option<PrepareJob> {
        let ws = meta.workspace.clone().filter(|w| std::path::Path::new(&w.worktree).exists());
        let job = self.job_of(project, &meta.id, role);
        let facts = match (&job, &ws) {
            (AgentRole::Reviewer, Some(w)) => {
                let checks = self.projects.get(project).map(|p| p.state.meta.settings.checks.clone());
                Some((w.clone(), checks))
            }
            (AgentRole::Custom(_), Some(w)) => Some((w.clone(), None)),
            _ => None,
        };
        let repo = self.projects.get(project).map(|p| p.state.meta.repo_path.clone()).unwrap_or_default();
        let clone = meta.cloned_from.as_deref().and_then(|from| self.projects.get(project)?.state.cards.get(from)?.workspace.clone()).map(|w| (repo, w));
        let work = meta.switches.get(&role).filter(|s| s.pending).and(ws.clone()).map(|w| w.worktree);
        let may_continue = job == AgentRole::Worker && ran_before(meta, role).is_none() && self.store.global_settings().agents.worker_start() != tasktrail_core::settings::WorkerStart::Never;
        let planner = meta.agent(self.agent_for(project, AgentRole::Planner)).filter(|p| may_continue && p.provider == provider).map(|p| p.session_id.clone());
        let flags = provider == Provider::Claude && !crate::slim::known() && {
            let settings = self.projects.get(project).map(|p| p.state.meta.settings.clone()).unwrap_or_default();
            let resumes = meta.agent(role).map(|a| a.session_id.as_str()).filter(|id| !id.is_empty());
            let either = |id| !crate::capabilities::for_start(meta, role, provider, id, &self.store.global_settings(), &settings).is_default();
            either(None) || either(resumes)
        };
        if facts.is_none() && clone.is_none() && work.is_none() && planner.is_none() && !flags {
            return None;
        }
        Some(PrepareJob { meta: meta.clone(), facts, clone, work, planner, flags })
    }

    /// An agent's git facts came back from the lane: it starts now, in the slot it held.
    /// The card may have moved, its agent been stopped or the card gone meanwhile: then the
    /// start fails its checks, is dropped, and the slot goes to the next in the queue.
    pub(crate) fn on_prepared(&mut self, project: String, card: String, role: AgentRole, prepared: Prepared) {
        let key = (project.clone(), card.clone(), role);
        let Some(wait) = self.preparing.remove(&key) else { return };
        self.prepared.insert(key.clone(), prepared);
        let who = role.name();
        match self.start_agent(&project, &card, role, wait.cols, wait.rows, true) {
            Ok(Started::Session(id)) => {
                if let Some(info) = self.sessions.get(&id).map(|s| s.info.clone()) {
                    let others: Vec<ClientId> = self.ui_clients().into_iter().filter(|c| Some(*c) != wait.client).collect();
                    if let Some(client) = wait.client {
                        self.send(client, &DaemonMsg::SessionStarted { info: info.clone() });
                    }
                    self.send_to(&others, &DaemonMsg::SessionChanged { info });
                }
            }
            Ok(_) => {}
            Err(e) => {
                warn!(project, card, "the {who} didn't start after its facts were read: {e:#}");
                timeline(&self.store.clone(), &project, &card, now(), "agent", &format!("the {who} didn't start: {e:#}"));
                self.notify(&project, &[DaemonMsg::Notice { text: format!("{card}'s {who} didn't start: {e:#}") }]);
            }
        }
        self.prepared.remove(&key);
        // The slot it held is free again if it didn't start.
        self.pump_queue();
    }

    fn remake_then_start(&mut self, project: &str, card: &str, role: AgentRole, cols: u16, rows: u16, branch: &str) -> Result<Started> {
        let key = format!("{project}/{card}");
        let client = self.after_remake.get(&key).and_then(|a| a.client);
        self.after_remake.insert(key.clone(), AfterRemake { role, cols, rows, client });
        // Already being made (by `w`, or an earlier start): the agent waits for that.
        if !self.busy.contains(&key) {
            if let Err(e) = self.remake(None, project, card, crate::work::Remade::Missing) {
                self.after_remake.remove(&key);
                return Err(e);
            }
            info!(project, card, role = role.name(), branch, "worktree folder gone: making it again before the agent starts");
            timeline(&self.store.clone(), project, card, now(), "workspace", &format!("the worktree folder was gone: making it again from {branch}, then the {} starts", role.name()));
        }
        Ok(Started::Remaking { branch: branch.to_string() })
    }

    /// The card on Planning has no worktree: it is made now, staying on Planning, from the
    /// default source branch (else last time's, else the checkout's branch), named as quick
    /// start names it; the Planner starts in it when it is there.
    fn make_then_plan(&mut self, project: &str, card: &str, cols: u16, rows: u16) -> Result<Started> {
        let key = format!("{project}/{card}");
        let client = self.after_remake.get(&key).and_then(|a| a.client);
        self.after_remake.insert(key.clone(), AfterRemake { role: self.agent_for(project, AgentRole::Planner), cols, rows, client });
        // Already being made (by the branch dialog, or an earlier start): the Planner waits.
        if !self.busy.contains(&key) {
            if let Err(e) = self.auto_workspace(project, card, None, true) {
                self.after_remake.remove(&key);
                return Err(e);
            }
            info!(project, card, "no worktree yet: making it before the Planner starts");
            timeline(&self.store.clone(), project, card, now(), "workspace", "no worktree yet: making it, so the Planner plans from the code");
        }
        Ok(Started::Making)
    }

    /// The card's workspace was made (again), or making it failed: the agent waiting for
    /// it starts, or the card says why it didn't.
    pub(crate) fn started_after_remake(&mut self, project: &str, card: &str, made: Result<(), String>) {
        let Some(after) = self.after_remake.remove(&format!("{project}/{card}")) else { return };
        let who = after.role.name();
        let result = made.map_err(anyhow::Error::msg).and_then(|()| self.start_agent(project, card, after.role, after.cols, after.rows, false));
        match result {
            Ok(Started::Session(id)) => {
                let Some(info) = self.sessions.get(&id).map(|s| s.info.clone()) else { return };
                let others: Vec<ClientId> = self.ui_clients().into_iter().filter(|c| Some(*c) != after.client).collect();
                if let Some(client) = after.client {
                    self.send(client, &DaemonMsg::SessionStarted { info: info.clone() });
                }
                self.send_to(&others, &DaemonMsg::SessionChanged { info });
                self.set_waits(project, card, None);
            }
            Ok(Started::Queued(_) | Started::Preparing) => {
                let waits = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.waits.clone());
                if !waits.as_deref().is_some_and(crate::shared::is_worktree_wait) {
                    self.set_waits(project, card, None);
                }
            }
            // Gone again, already: don't go round in circles.
            Ok(Started::Remaking { .. } | Started::Making) => {
                self.after_remake.remove(&format!("{project}/{card}"));
            }
            Err(e) => {
                warn!(card, "the {who} didn't start after the worktree was made again: {e:#}");
                timeline(&self.store.clone(), project, card, now(), "agent", &format!("the {who} didn't start: {e:#}"));
                self.set_waits(project, card, Some(format!("the {who} didn't start: {e:#}")));
                self.notify(project, &[DaemonMsg::Notice { text: format!("{card}'s {who} didn't start: {e:#}") }]);
            }
        }
    }

    /// The card's prompt: the instruction (empty: none) and the template (`None`: the
    /// default for its kind). Saved with a template on a card with a story, the card is
    /// ready (PLAN.md, section 20).
    fn set_card_prompt(&mut self, project: &str, card: &str, instruction: Option<String>, template: Option<String>) -> Result<()> {
        let store = self.store.clone();
        let global = store.global_settings();
        let instruction = instruction.map(|b| b.trim().to_string()).filter(|b| !b.is_empty());
        let template = template.map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        if let Some(t) = &template {
            if global.template(t).is_none() {
                bail!("there is no prompt template \"{t}\"");
            }
        }
        let has_story = !store.read_story(project, card).trim().is_empty();
        let p = self.project_mut(project)?;
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        let ready = template.is_some() && has_story;
        if c.instruction == instruction && c.template == template && c.prompt_ready == ready {
            return Ok(());
        }
        c.instruction = instruction;
        c.template = template;
        c.prompt_ready = ready;
        c.updated_at = now();
        let meta = c.clone();
        store.save_card(project, &meta)?;
        let what = match (&meta.template, ready) {
            (Some(t), true) => format!("prompt ready (template \"{t}\")"),
            (Some(_), false) => "prompt saved; not ready: the card has no story yet".into(),
            (None, _) => "prompt saved; not ready: no template chosen".into(),
        };
        timeline(&store, project, card, meta.updated_at, "prompt", &what);
        let mut msgs = vec![DaemonMsg::CardChanged { project: project.into(), card: meta.clone() }];
        if meta.template.is_some() && !ready {
            msgs.push(DaemonMsg::Notice { text: format!("{card}: {what}") });
        }
        self.notify(project, &msgs);
        Ok(())
    }

    /// The story changed: a card with a prompt template is ready while it has a story.
    pub(crate) fn recheck_prompt(&mut self, project: &str, card: &str) {
        let store = self.store.clone();
        let has_story = !store.read_story(project, card).trim().is_empty();
        let Ok(p) = self.project_mut(project) else { return };
        let Some(c) = p.state.cards.get_mut(card) else { return };
        let ready = c.template.is_some() && has_story;
        if c.prompt_ready == ready {
            return;
        }
        c.prompt_ready = ready;
        let meta = c.clone();
        if let Err(e) = store.save_card(project, &meta) {
            warn!(card, "not saved: {e:#}");
        }
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
    }

    /// Keeps the card's record for the role (one per role) and tells the windows.
    pub(crate) fn save_agent(&mut self, project: &str, card: &str, record: AgentRecord) -> Result<()> {
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        c.agents.retain(|a| a.role != record.role);
        c.agents.push(record);
        c.agents.sort_by_key(|a| a.role);
        let meta = c.clone();
        store.save_card(project, &meta)?;
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        Ok(())
    }

    /// A card agent's session changed status (a hook event or its exit): the card keeps
    /// the status that matters after a restart. A Planner that stops may have a new plan.
    pub(crate) fn on_agent_status(&mut self, session: &SessionId) {
        let _timed = tasktrail_core::metrics::timer("on_agent_status");
        let (Some(link), Some(s)) = (self.agent_links.get(session).cloned(), self.sessions.get(session)) else { return };
        let stopped_by_us = self.stopped_agents.contains(session);
        let status = match &s.info.status {
            AgentStatus::Exited { .. } if stopped_by_us => AgentStatus::Done,
            AgentStatus::Exited { code: 0 } => AgentStatus::Done,
            AgentStatus::Exited { .. } => AgentStatus::Failed,
            other => other.clone(),
        };
        let stopped = matches!(s.info.status, AgentStatus::Idle | AgentStatus::Exited { .. });
        let Ok(p) = self.project_mut(&link.project) else { return };
        let Some(record) = p.state.cards.get(&link.card).and_then(|c| c.agent(link.role)).cloned() else { return };
        // Its turn had ended already: what changed in the plan since isn't its work.
        let was_idle = record.status == AgentStatus::Idle;
        if record.status != status {
            if let Err(e) = self.save_agent(&link.project, &link.card, AgentRecord { status, ..record }) {
                warn!(card = link.card, "agent status not saved: {e:#}");
            }
        }
        let job = if link.replan { AgentRole::Planner } else { self.job_of(&link.project, &link.card, link.role) };
        if stopped && !was_idle && job == AgentRole::Planner {
            self.pick_up_plan(&link.project, &link.card);
        }
        // Who works and who waits for the user decides whose turn in the browser it is.
        if job == AgentRole::Reviewer {
            self.refresh_browser();
        }
    }

    /// Reads the plan the Planner wrote and tells the windows when it changed.
    fn pick_up_plan(&mut self, project: &str, card: &str) {
        let store = self.store.clone();
        let Some(plan) = store.read_plan(project, card) else { return };
        let seen = crate::checks::text_hash(&plan);
        if self.edit_card(project, card, |c| c.plan_seen.replace(seen.clone()) != Some(seen)).is_none() {
            return;
        }
        timeline(&store, project, card, now(), "planned", "the Planner wrote the plan");
        self.notify(project, &[DaemonMsg::PlanChanged { project: project.into(), card: card.into(), plan }]);
    }

    /// The card's model for a role, for the card's provider of that role; the last model
    /// picked becomes that provider's default for the role (PLAN.md, Step 9). `None` goes
    /// back to the default.
    fn set_card_model(&mut self, project: &str, card: &str, role: AgentRole, model: Option<String>) -> Result<()> {
        let model = model.map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
        if let Some(why) = model.as_deref().and_then(tasktrail_core::settings::model_problem) {
            anyhow::bail!("{why}");
        }
        let store = self.store.clone();
        let mut global = store.global_settings();
        let provider = {
            let p = self.project_mut(project)?;
            let c = p.state.cards.get(card).with_context(|| format!("no card {card}"))?;
            c.providers.get(&role).copied().unwrap_or(global.provider)
        };
        if let Some(m) = &model {
            let slot = global.default_model_mut(provider, role);
            if slot != m {
                *slot = m.clone();
                store.save_global_settings(&global)?;
                self.send_config(None)?;
            }
        }
        let p = self.project_mut(project)?;
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        match model {
            Some(m) => c.models.insert(role, m),
            None => c.models.remove(&role),
        };
        let meta = c.clone();
        store.save_card(project, &meta)?;
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        Ok(())
    }

    /// The card's effort for a role on one CLI, from its next start. `None` goes back to what
    /// the settings say, which never change here: the choice is this card's only.
    fn set_card_effort(&mut self, project: &str, card: &str, role: AgentRole, provider: Provider, effort: Option<String>) -> Result<()> {
        let level = effort.map(|e| e.trim().to_string()).unwrap_or_default();
        if let Some(why) = tasktrail_core::capabilities::effort_problem(&level) {
            bail!("{why}");
        }
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        if c.effort(role, provider).unwrap_or_default() == level {
            return Ok(());
        }
        if level.is_empty() {
            c.efforts.remove(&role);
        } else {
            c.efforts.insert(role, tasktrail_core::model::CardEffort { provider, level });
        }
        c.updated_at = now();
        let meta = c.clone();
        store.save_card(project, &meta)?;
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        Ok(())
    }

    /// The card's provider for a role (`None`: the default one). The default provider
    /// changes only in the settings, so one card's choice doesn't move the others. A
    /// change clears the card's model for the role: model names don't carry over.
    fn set_card_provider(&mut self, project: &str, card: &str, role: AgentRole, provider: Option<Provider>) -> Result<()> {
        let store = self.store.clone();
        let default = store.global_settings().provider;
        let p = self.project_mut(project)?;
        let c = p.state.cards.get_mut(card).with_context(|| format!("no card {card}"))?;
        let before = c.providers.get(&role).copied().unwrap_or(default);
        let after = provider.unwrap_or(default);
        let mut changed = c.providers.get(&role).copied() != provider;
        match provider {
            Some(p) => c.providers.insert(role, p),
            None => c.providers.remove(&role),
        };
        if before != after {
            changed |= c.models.remove(&role).is_some();
        }
        if !changed {
            return Ok(());
        }
        c.updated_at = now();
        let meta = c.clone();
        store.save_card(project, &meta)?;
        if before != after {
            timeline(&store, project, card, meta.updated_at, "agent", &format!("{} uses {} from its next start", role.name(), after.name()));
        }
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta }]);
        Ok(())
    }

    /// Which agent CLIs run here: from the cache, else checked off the event loop.
    fn list_providers(&mut self, client: ClientId, refresh: bool) {
        if !refresh {
            if let Some(list) = self.providers.clone() {
                self.send(client, &DaemonMsg::Providers { list });
                return;
            }
        }
        if let Some(waiting) = self.providers_waiting.as_mut() {
            waiting.push(client);
            return;
        }
        self.providers_waiting = Some(vec![client]);
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let _ = events.blocking_send(Event::Providers(providers::detect()));
        });
    }

    pub(crate) fn on_providers(&mut self, list: Vec<ProviderInfo>) {
        info!(found = ?list.iter().map(|p| (p.provider.key(), p.installed())).collect::<Vec<_>>(), "agent providers checked");
        self.providers = Some(list.clone());
        let waiting = self.providers_waiting.take().unwrap_or_default();
        self.send_to(&waiting, &DaemonMsg::Providers { list });
    }

    /// Codex told its session id (its `SessionStart` hook): the card keeps it, so `c`
    /// resumes that session after a restart.
    pub(crate) fn learn_agent_session_id(&mut self, session: &SessionId) {
        let (Some(link), Some(id)) =
            (self.agent_links.get(session).cloned(), self.sessions.get(session).and_then(|s| s.info.agent_session_id.clone()))
        else {
            return;
        };
        let Ok(p) = self.project_mut(&link.project) else { return };
        let Some(record) = p.state.cards.get(&link.card).and_then(|c| c.agent(link.role)).cloned() else { return };
        if record.session_id == id {
            return;
        }
        if let Err(e) = self.save_agent(&link.project, &link.card, AgentRecord { session_id: id, ..record }) {
            warn!(card = link.card, "agent session id not saved: {e:#}");
        }
    }

    /// Stops a card's running agent; its exit then counts as done, not failed.
    pub(crate) fn stop_agent(&mut self, card: &str, role: AgentRole) {
        // Being prepared: it won't start when its facts come back.
        self.preparing.retain(|(_, c, r), _| !(c == card && *r == role));
        if let Some(id) = self.agent_session(card, role) {
            if let Some(pty) = self.sessions.get_mut(&id).and_then(|s| s.pty.as_mut()) {
                info!(card, session = id, role = role.name(), "stopping the agent");
                pty.stop();
                self.stopped_agents.insert(id);
            }
        }
    }

    /// The card left `role`'s board: that agent stops (its conversation is kept, so it
    /// resumes when the card comes back), and a Worker waiting for a slot leaves the queue.
    pub(crate) fn leave_board(&mut self, project: &str, card: &str, role: AgentRole) {
        if self.queue.iter().any(|w| w.project == project && w.card == card && w.role == role) {
            self.dequeue(project, card, true);
        }
        // Being prepared: dropped, its slot freed.
        if self.preparing.remove(&(project.to_string(), card.to_string(), role)).is_some() {
            self.pump_queue();
        }
        if self.agent_session(card, role).is_some() {
            info!(project, card, role = role.name(), "the card left the agent's board: the agent stops");
            timeline(&self.store.clone(), project, card, now(), "agent", &format!("the {} stopped: the card left its board", role.name()));
            self.stop_agent(card, role);
        }
    }

    /// A board agent's turn started or ended (PLAN.md 27). Ending it, the agent's
    /// `tasktrail agent …` request is carried out; an agent that ended its turn without one
    /// (a question, or it forgot) leaves the card where it is, for the user. Nothing moves
    /// the card just because a turn started or ended.
    pub(crate) fn on_worker_turn(&mut self, session: &SessionId, turn: Turn) {
        if turn == Turn::Finished {
            self.commit_run_ended(session);
            self.commit_turn_ended(session);
        }
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        // A turn, begun or ended: it has the step it was resumed with. One still to be typed
        // in stays on the card.
        if !self.pending_input.contains_key(session) {
            self.step_given(&link.project, &link.card, link.role);
        }
        // What the turn does to git is compared: the rules see commands, not scripts.
        match turn {
            Turn::Started => self.turn_began(session),
            Turn::Finished => self.turn_ended(session),
        }
        // What the agent asked for with `tasktrail agent …` comes first (PLAN.md, 23.4).
        if turn == Turn::Finished && self.carry_out_event(session) {
            self.no_verdict.remove(session);
            return;
        }
        // The user answered it: what it waited for is settled, and so is an old request. A
        // verdict from before that arrives now is only a note (PLAN-34 pick 7).
        if turn == Turn::Started {
            if let Some(nv) = self.no_verdict.get_mut(session) {
                nv.user_acted = true;
            }
            self.set_pending(session, None);
            let waits = self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card)).is_some_and(|c| c.waits.is_some());
            if waits && self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card)).is_some_and(|c| c.works_here(link.role)) {
                self.set_waits(&link.project, &link.card, None);
            }
            return;
        }
        // The Planner talks with the user until the plan is right: its turns end often.
        let job = if link.replan { AgentRole::Planner } else { self.job_of(&link.project, &link.card, link.role) };
        if job == AgentRole::Planner {
            return;
        }
        if self.waits_for_browser(session) {
            return;
        }
        // Ended its turn with no verdict: the card waits for the user on the agent's board.
        let card = self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card));
        if card.is_some_and(|c| c.works_here(link.role) && c.waits.is_none() && !c.guest_here().is_some_and(|g| g.done)) {
            let who = link.role.name();
            info!(card = link.card, role = who, "the agent stopped without a verdict");
            let (why, toast) = match job {
                AgentRole::Reviewer => ("the Reviewer stopped without approving or sending it back".to_string(), "The Reviewer stopped without a verdict: it needs you".to_string()),
                AgentRole::Worker => ("the Worker stopped without saying it is done".to_string(), "The Worker stopped without saying it is done: it needs you".to_string()),
                _ => (format!("the {who} stopped without saying it is done or sending it back"), format!("The {who} stopped without saying it is done: it needs you")),
            };
            self.set_waits(&link.project, &link.card, Some(why));
            self.toast(crate::watch::Toast::NeedsYou, session, &toast);
            // Its verdict may still be on its way (PLAN-34 34.3.5): one stamped before this
            // turn's end counts when it comes.
            let stop = self.stop_stamps.get(session).copied();
            self.no_verdict.insert(session.clone(), NoVerdict { stop, user_acted: false });
        }
    }

    /// The Worker said it is done and its turn ended: the checks run while the card is
    /// still on Work in Progress, so a failure goes back to the Worker there; when they
    /// pass, the card moves on (`worker_moves_on`).
    pub(crate) fn worker_done(&mut self, link: &AgentLink) {
        // After a send-back: a "done" that changed nothing waits for the user (PLAN-29, 29.9).
        let card = self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card)).cloned();
        if let Some((c, head)) = card.as_ref().and_then(|c| c.sent_back_head.clone().map(|h| (c, h))) {
            let now_state = c.workspace.as_ref().and_then(|w| crate::sendback::worktree_state(std::path::Path::new(&w.worktree)));
            self.edit_card(&link.project, &link.card, |c| c.sent_back_head.take().is_some());
            if crate::sendback::nothing_changed(&head, now_state.as_ref().map(|(h, clean)| (h.as_str(), *clean))) {
                let session = self.agent_session_of(link);
                self.brake(session.as_ref(), &link.project, &link.card, c.review_rounds, "the Worker changed nothing for the Reviewer's findings");
                return;
            }
        }
        timeline(&self.store.clone(), &link.project, &link.card, now(), "agent", "the Worker is done: the checks run");
        if let Err(e) = self.run_checks(None, &link.project, &link.card, true) {
            warn!(card = link.card, "no checks: {e:#}");
            self.worker_moves_on(&link.project, &link.card);
        }
    }

    /// The Worker's work is done and checked: the card leaves Work in Progress for the next
    /// board (Review, or one of the user's agents), and the Worker stops with it.
    pub(crate) fn worker_moves_on(&mut self, project: &str, card: &str) -> bool {
        let _timed = tasktrail_core::metrics::timer("worker_moves_on");
        let home = self.projects.get(project).and_then(|p| p.state.cards.get(card)).map(|c| c.home_board.clone());
        if home.as_deref() != Some(WIP) {
            // The user moved it meanwhile: their move stands.
            return false;
        }
        let to = self.next_board(project, AgentRole::Worker);
        let link = self.agent_session(card, self.agent_for(project, AgentRole::Worker)).and_then(|id| self.agent_links.get(&id).cloned());
        info!(card, "the Worker is done and checked: the card moves to {to}");
        if let Err(e) = self.move_card(project, card, &to, None) {
            warn!(card, "not moved to {to}: {e:#}");
            let name = self.board_name(project, &to);
            timeline(&self.store.clone(), project, card, now(), "agent", &format!("the Worker is done, but the card couldn't move to {name}: {e:#}"));
            return false;
        }
        if let Some(link) = link {
            self.note_run_move(&link, &to);
        }
        true
    }

    /// Agents that were running (or queued) when the daemon last stopped show as
    /// Interrupted: the queue lives in memory only.
    pub(crate) fn mark_interrupted(&mut self, project: &str) {
        self.close_interrupted_runs(project);
        let store = self.store.clone();
        let live: Vec<(CardId, AgentRole)> = self
            .agent_links
            .iter()
            .filter(|(id, l)| l.project == project && self.sessions.get(*id).is_some_and(|s| s.pty.is_some()))
            .map(|(_, l)| (l.card.clone(), l.role))
            .collect();
        let Some(p) = self.projects.get_mut(project) else { return };
        for c in p.state.cards.values_mut() {
            let mut changed = false;
            for a in &mut c.agents {
                let running = matches!(a.status, AgentStatus::Working | AgentStatus::WaitingForInput | AgentStatus::Idle | AgentStatus::Queued | AgentStatus::Starting | AgentStatus::Stalled);
                if running && !live.contains(&(c.id.clone(), a.role)) {
                    a.status = AgentStatus::Interrupted;
                    changed = true;
                }
            }
            if changed {
                if let Err(e) = store.save_card(project, c) {
                    warn!(card = c.id, "not saved: {e:#}");
                }
            }
        }
    }

    /// The project has a running agent: it stays in memory with no window open.
    /// A Worker waiting in the queue counts: it starts later.
    pub(crate) fn has_live_agents(&self, project: &str) -> bool {
        self.queue.iter().any(|w| w.project == project)
            || self
                .agent_links
                .iter()
                .any(|(id, l)| l.project == project && self.sessions.get(id).is_some_and(|s| s.pty.is_some()))
    }
}

/// "Codex · gpt-5", "Claude · opus", "opencode (its default model)".
pub(crate) fn describe(provider: Provider, model: &str) -> String {
    if model.is_empty() {
        format!("{} (its default model)", provider.name())
    } else {
        format!("{} · {model}", provider.name())
    }
}

/// Where a branch came from: its source branch, else its fork point's.
fn source_of(ws: &tasktrail_core::model::Workspace) -> Option<&str> {
    match &ws.origin {
        tasktrail_core::model::WorkspaceOrigin::NewFromSource { source } => Some(source),
        tasktrail_core::model::WorkspaceOrigin::Existing => ws.fork_point.as_ref().map(|f| f.branch.as_str()),
    }
}

/// A clone's agents learn how the original was done (PLAN.md, section 24): its branch and
/// commits, its plan, and its agents' sessions, to do the same change on this branch.
fn clone_part(
    from: &str,
    original: Option<&CardMeta>,
    here: Option<&tasktrail_core::model::Workspace>,
    dir: &std::path::Path,
    sessions: &std::path::Path,
    locks: &[String],
) -> String {
    let slash = |p: &std::path::Path| p.display().to_string().replace('\\', "/");
    let Some(o) = original else {
        return format!(
            "## This task is a clone\n\nIt is a clone of {from}, the same task done for another version of the project; \
             {from} is no longer on the board. Its plan was copied to this card's plan."
        );
    };
    let code = o.code();
    let mut text = format!("## This task is a clone\n\nThe same task was already done as {code} \"{}\" for another version of the project", o.title.replace('"', "'"));
    if let Some(ws) = &o.workspace {
        text.push_str(&format!(", on branch {}", ws.branch));
        if let Some(src) = source_of(ws) {
            text.push_str(&format!(" (made from {src})"));
        }
    }
    text.push('.');
    if let Some(ws) = here {
        text.push_str(&format!(" Here it is done again on branch {}", ws.branch));
        if let Some(src) = source_of(ws) {
            text.push_str(&format!(" (made from {src})"));
        }
        text.push('.');
    }
    text.push_str(
        " The two versions of the code differ, so don't cherry-pick or merge the original's commits: \
         read how it was done there and make the same change fit this code. Leave the original's branch and files unchanged.\n",
    );
    if let Some(ws) = &o.workspace {
        let base = crate::checks::base_of(ws);
        let facts = crate::review::ReviewFacts { locks: locks.to_vec(), ..Default::default() };
        let range = format!("{base}...{}", ws.branch);
        text.push_str(&format!(
            "\n- What it changed: `git log --oneline {base}..{b}` and `{diff}` (the branches are in this repo).{locks}",
            b = ws.branch,
            diff = facts.diff(&range),
            locks = facts.locks_line(&range),
        ));
    } else if !o.commits.is_empty() && o.parent.is_some() {
        // A part's commits may carry its parent's code, as the other parts' do.
        let hashes: Vec<String> = o.commits.iter().map(|c| c.hash.chars().take(10).collect()).collect();
        text.push_str(&format!("\n- Its commits: {} (`git show <hash>` for each).", hashes.join(", ")));
    } else if !o.commits.is_empty() {
        text.push_str(&format!("\n- Its commits are tagged {code}: `git log --oneline --all --grep {code}`."));
    }
    if tasktrail_core::channel::latest(dir, tasktrail_core::channel::Topic::Plan).is_some() {
        let exe = slash(&tasktrail_core::paths::sibling_exe("tasktrail"));
        text.push_str(&format!("\n- Its plan: `{exe} channel {from} --only plan` (this card's plan started as a copy of it)."));
    }
    // Every run of its agents, in order: its context file (PLAN-30.md, 30.15a), else the
    // CLI's own transcript when known, else its output.
    let runs: Vec<String> = o
        .sessions
        .iter()
        .filter_map(|s| {
            let context = tasktrail_core::context::file(sessions, s.n);
            let file = context.exists().then(|| slash(&context)).or_else(|| s.transcript.clone().filter(|t| std::path::Path::new(t).exists())).or_else(|| {
                let log = sessions.join(format!("{}.log", s.n));
                log.exists().then(|| slash(&log))
            })?;
            Some(format!("  - {} session {}: {}", s.role.name(), s.n, file.replace('\\', "/")))
        })
        .collect();
    if !runs.is_empty() {
        text.push_str(
            "\n- What its agents did, session by session (read them for the decisions made, what failed and what the user asked for; \
             a `.context.md` file is that session's conversation without its tool calls, with its full record named at the top):\n",
        );
        text.push_str(&runs.join("\n"));
    }
    text
}

/// What a start adds from the card's earlier work (PLAN-30.md, 30.15a, 30.15b, 30.17a).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContextKind {
    /// A resumed conversation has its own context (switched back, it gets the catch-up).
    Nothing,
    /// After a switch: "Carrying on from <CLI>".
    Handover,
    /// A new conversation on a finished card: "Earlier work on this card".
    EarlierWork,
    /// Any other new conversation: one line naming the earlier sessions, if there were any.
    Pointer,
}

pub(crate) fn context_kind(switched: bool, resume: bool, finished: bool) -> ContextKind {
    match (resume, switched, finished) {
        (true, _, _) => ContextKind::Nothing,
        (false, true, _) => ContextKind::Handover,
        (false, false, true) => ContextKind::EarlierWork,
        (false, false, false) => ContextKind::Pointer,
    }
}

/// The card's record of `role`, unless all it says is that its first start waits in the queue.
fn ran_before(meta: &CardMeta, role: AgentRole) -> Option<&AgentRecord> {
    meta.agent(role).filter(|a| a.status != AgentStatus::Queued || !a.session_id.is_empty() || meta.sessions.iter().any(|s| s.role == role))
}

/// The CLI still has the conversation: Claude's transcript, Codex's rollout (or the
/// transcript its hook named), opencode at its word (PLAN-30.md, 30.15b).
pub(crate) fn resumable(meta: &CardMeta, provider: Provider, session_id: &str) -> bool {
    if providers::can_resume(provider, session_id) {
        return true;
    }
    provider == Provider::Codex
        && !session_id.is_empty()
        && meta.sessions.iter().any(|s| s.session_id == session_id && s.transcript.as_ref().is_some_and(|t| std::path::Path::new(t).is_file()))
}

/// For a new conversation (not a resumed one) of a role that ran on the card before: the
/// line naming its earlier sessions' context (PLAN-30.md, 30.15a, decision 10).
fn earlier_part(meta: &CardMeta, role: AgentRole, resume: bool, exe: &str) -> Option<String> {
    (!resume && meta.sessions.iter().any(|s| s.role == role)).then(|| tasktrail_core::context::earlier_line(exe, meta, role))
}

/// What the plan holds beside the steps, for a Worker that wasn't there when it was made.
const HANDOVER: &str = " End the plan with a short section \"## Handover\" for a Worker who hasn't seen this conversation: the decisions made and why, the files \
     and symbols that matter and what you found in them, what you ruled out, and how to test the result.";

/// Opens the Worker's prompt when it carries on the Planner's conversation.
const PLANNER_OVER: &str = "Your work as this card's Planner is over. From this message on you are its Worker: what you were told as the Planner (your job, \
     what you may change, how to finish) no longer applies, and what follows does.";

/// Opens an agent's prompt when it goes on in the conversation it had on another card of
/// the group.
fn next_card(before: &str, role: AgentRole, code: &str) -> String {
    format!(
        "Your work on {before} in this conversation is over. From this message on you are the {} of {code}, the next card of the same group, in the same worktree. \
         Use what you know of the code and the group, but what you were told about the earlier card (its task, plan, findings, and whether it is done) no longer \
         applies. What follows does.",
        role.name()
    )
}

/// Follows it when the card's instruction or template isn't repeated.
const STILL_HOLDS: &str = " The user's instruction and template at the start of the Planner's prompt still hold.";

/// The user's instructions an agent works by, each kept by its hash.
struct Instructions<'a> {
    /// Its own file, else its job in the rules.
    job: &'a str,
    /// The card's.
    instruction: &'a str,
    template: &'a str,
}

impl Instructions<'_> {
    /// The hashes of the parts, in order: what a run's record keeps.
    fn key(&self) -> String {
        [self.job, self.instruction, self.template].map(|t| crate::checks::text_hash(t.trim())).join("-")
    }

    /// Whether a conversation still has this card's instruction, and this template, word for
    /// word. For one that wasn't compacted.
    fn in_conversation(&self, card: &CardMeta, session_id: &str) -> (bool, bool) {
        let had = card.sessions.iter().rev().find(|r| r.session_id == session_id).and_then(|r| r.instructions.clone()).unwrap_or_default();
        let new = self.key();
        let same: Vec<bool> = had.split('-').zip(new.split('-')).map(|(a, b)| a == b).collect();
        let holds = |i: usize, text: &str| !text.trim().is_empty() && same.get(i) == Some(&true);
        (holds(1, self.instruction), holds(2, self.template))
    }

    /// The parts that aren't the ones of the key `had`, as the agent reads them. `job`: the
    /// job with its placeholders filled in.
    fn changed_since(&self, had: &str, job: &str) -> String {
        let old: Vec<&str> = had.split('-').collect();
        let new = self.key();
        let mut out = "# Your instructions, as they are now\n".to_string();
        for ((i, now), (what, text)) in new.split('-').enumerate().zip([("Who you are and your job", job), ("This card's instruction", self.instruction), ("The prompt template", self.template)]) {
            if old.get(i) == Some(&now) {
                continue;
            }
            let text = if text.trim().is_empty() { "(The user removed this: go by TaskTrail's messages.)" } else { text.trim() };
            out.push_str(&format!("\n## {what}\n\n{text}\n"));
        }
        out
    }
}

/// The prompt in the user's order: [instruction][template][the rest], each part
/// separated by a rule, empty parts left out (PLAN.md, section 20).
fn compose(instruction: Option<&str>, template: Option<&str>, rest: String) -> String {
    let mut parts: Vec<&str> = [instruction, template].into_iter().flatten().map(str::trim).filter(|p| !p.is_empty()).collect();
    parts.push(&rest);
    parts.join("\n\n---\n\n")
}

/// Longer stories stay in their file: the whole prompt goes on a command line, which
/// Windows caps at 32K characters.
const STORY_INLINE: usize = 8000;

/// The story part of the Planner's prompt: the story itself, or where to read it. A task
/// with no story is planned from its title, and the Planner is told how: read the code,
/// ask what the title leaves open, and show what it assumed.
fn story_part(story: &str, title: &str, dir: &std::path::Path) -> String {
    let file = dir.join("story.md");
    let story = story.trim();
    if story.is_empty() {
        format!(
            "## Story\n\nThis task has no written story, only a title:\n\n> {title}\n\n\
             Treat the title as the whole request. Before you write the plan:\n\
             1. Read the code the title points at, so the plan is concrete.\n\
             2. If the title leaves out something you can't safely guess (what exactly to change, where, or what \"done\" looks like), \
             ask the user in this terminal and wait for the answer. Don't invent requirements.\n\
             3. Start the plan with an **Assumptions** list: everything you decided because the story didn't say. End it with \
             **Open questions** for anything still unanswered.\n\n\
             (If the user adds a story later, it will be in {}.)",
            file.display(),
            title = title.replace('\n', " ").trim(),
        )
    } else if story.chars().count() > STORY_INLINE {
        format!("## Story\n\nThe story is long: read it in {}.", file.display())
    } else {
        format!("## Story\n\n{story}")
    }
}

/// The brief at the top of an agent's task, or how to read it when it is long.
fn brief_part(title: &str, plan: Option<&str>, story: &str, dir: &std::path::Path, exe: &str) -> String {
    let text = brief_text(title, plan, story);
    if text.chars().count() <= STORY_INLINE {
        return format!("## The brief\n\n{}", text.trim_end());
    }
    let story_file = crate::review::slashes(&dir.join("story.md"));
    let show = tasktrail_core::channel::show(exe, "plan");
    match plan.map(str::trim).filter(|p| !p.is_empty()) {
        // Only the story makes it long: the plan is what counts, so it is given.
        Some(plan) if plan.chars().count() <= STORY_INLINE => {
            format!("## The brief\n\n{plan}\n\n---\n\nThe plan above was made from the story in {story_file}; where they differ, the plan wins.")
        }
        Some(_) => format!("## The brief\n\nThe plan is long: read it with `{show}`. It was made from the story in {story_file}; where they differ, the plan wins."),
        None => format!("## The brief\n\nThe story is long: read it in {story_file}."),
    }
}

/// The Worker's brief: the plan, with the story it came from below it (the plan may leave
/// out details the story has); the story alone when there is no plan.
fn brief_text(title: &str, plan: Option<&str>, story: &str) -> String {
    let (plan, story) = (plan.map(str::trim).filter(|p| !p.is_empty()), story.trim());
    match (plan, story.is_empty()) {
        (Some(plan), false) => format!("{plan}\n\n---\n\n## The original story\n\nThe plan above was made from this; where they differ, the plan wins.\n\n{story}\n"),
        (Some(plan), true) => format!("{plan}\n"),
        (None, false) => format!("{story}\n"),
        (None, true) => format!("{title}\n"),
    }
}

/// Where the task lives in its tracker, and how to see what the brief can't carry: the
/// card's screenshots, attachments and newest comments. The Planner (`first`) is told to
/// read the card; the agents after it, that the story already holds it as it was when it
/// was imported, and that they can read it when they need more (PLAN-30.md, 30.6).
fn tracker_part(card: &CardMeta, first: bool) -> String {
    let Some(t) = &card.tracker else { return String::new() };
    if t.adapter != tasktrail_vivaos::ADAPTER {
        return format!(" The task is {} in {}.", t.code, t.adapter);
    }
    if !first {
        let when = t.fetched_at.map(|at| format!("on {}", &tasktrail_core::model::utc_time(at)[..10])).unwrap_or_else(|| "when it was imported".into());
        return format!(
            " The task is VivaOS card {code} (project \"{project}\"). The VivaOS card's description and comments, as they were \
             {when}, are in the story. If you need its screenshots or later comments, read it with vivaos_get_item \
             (include [\"images\"]).",
            code = t.code,
            project = t.project.replace('"', "'"),
        );
    }
    format!(
        " The task is VivaOS card {code} (project \"{project}\"). If you have the VivaOS tools, first read the card with \
         vivaos_get_item and include [\"images\"] to see its screenshots and attachments, and read its latest comments: \
         they show what the result should look like and may add requirements made after the brief was written.",
        code = t.code,
        project = t.project.replace('"', "'"),
    )
}

/// An agent's rules as they are now, and what the guard needs to check them. Refuses to
/// start an agent whose rules don't read: it would run unchecked.
fn agent_rules(
    store: &tasktrail_core::store::Store,
    project: &str,
    card: &str,
    role: AgentRole,
    cwd: &str,
    repo: &str,
    dir: &std::path::Path,
    board: Option<String>,
) -> Result<(tasktrail_core::rules::RoleRules, tasktrail_core::rules::GuardSession)> {
    use tasktrail_core::rules;
    let data = store.data_dir();
    let global = rules::read_global(data).context("the agent rules (Settings → Rules)")?;
    let project_path = rules::project_path(data, project);
    let own = rules::read(&project_path).context("this project's agent rules (Settings → Rules)")?;
    let problems: Vec<String> = global.problems().into_iter().chain(own.iter().flat_map(|r| r.problems())).collect();
    if !problems.is_empty() {
        bail!("the agent rules need fixing first (Settings → Rules): {}", problems.join("; "));
    }
    let merged = rules::merge(&global, own.as_ref(), role);
    let builtin = rules::always_on(data, &tasktrail_core::paths::daemon_dir(), &global, own.as_ref(), role);
    let places = rules::Places {
        worktree: cwd.to_string(),
        repo: repo.to_string(),
        card: dir.display().to_string(),
        ..Default::default()
    }
    .with_machine();
    let guard = rules::GuardSession {
        role,
        project: project.to_string(),
        card: card.to_string(),
        places,
        global_rules: rules::global_path(data),
        project_rules: project_path,
        builtin,
        browser: Default::default(),
        back_on: false,
        board,
        boards: store.project_dir(project).join("boards.json"),
    };
    Ok((merged, guard))
}

/// The user's own instructions for an agent (`agents\\<agent>.md`), with the task's values
/// in its placeholders.
/// What an agent is told when its conversation goes on on a column with another job.
const NEW_JOB: &str = "This task moved to another column, and your job on it changed with it. What follows replaces the instructions for your last job; what you know about the task still holds.";

fn own_job(raw: Option<&str>, role: AgentRole, meta: &CardMeta, cwd: &str, repo: &str, dir: &std::path::Path) -> Option<String> {
    let raw = raw?;
    let slash = |p: std::path::PathBuf| p.display().to_string().replace('\\', "/");
    let exe = crate::review::slashes(&tasktrail_core::paths::sibling_exe("tasktrail"));
    // The one who makes it sends it; the others look at it.
    let on_channel = |maker: AgentRole, part: &str| {
        let how = if role == maker { format!("{exe} agent send") } else { tasktrail_core::channel::show(&exe, part) };
        format!("the card's channel (`{how}`)")
    };
    let values = [
        ("code", meta.code().to_string()),
        ("title", meta.title.clone()),
        ("story", slash(dir.join("story.md"))),
        ("plan", on_channel(AgentRole::Planner, "plan")),
        ("brief", format!("the brief (already in this conversation; `{}` shows the plan again)", tasktrail_core::channel::show(&exe, "plan"))),
        ("review", on_channel(AgentRole::Reviewer, "review")),
        ("branch", meta.workspace.as_ref().map(|w| w.branch.clone()).unwrap_or_default()),
    ];
    let text = tasktrail_core::agent_files::fill(raw, &values);
    let places = tasktrail_core::rules::Places { worktree: cwd.to_string(), repo: repo.to_string(), card: dir.display().to_string(), ..Default::default() }.with_machine();
    Some(places.fill(&text))
}

/// The user's own file for the agent first, as who it is, then the rest of the prompt.
pub(crate) fn who_you_are(own: &str, rest: String) -> String {
    format!("## Who you are\n\n{}\n\n---\n\n{rest}", own.trim())
}

/// The heading over what TaskTrail adds when the user's own file is the agent's identity.
pub(crate) const THIS_TASK: &str = "## This task (from TaskTrail)";

/// `hands_over`: the Worker may start in a conversation of its own.
fn planner_prompt(card: &CardMeta, dir: &std::path::Path, exe: &str, own: bool, hands_over: bool) -> String {
    let handover = if hands_over { HANDOVER } else { "" };
    let story = dir.join("story.md");
    let send = send_plan(exe);
    let tracker = tracker_part(card, true);
    if own {
        return format!(
            "{THIS_TASK}\n\nThis is task {id} \"{title}\". On TaskTrail's board you are this card's Planner. The story above is \
             also in {story}. {send}{handover}{tracker}",
            id = card.id,
            title = card.title.replace('"', "'"),
            story = story.display(),
        );
    }
    format!(
        "You are the Planner for task {id} \"{title}\". The story above is also in {story}. \
         Rewrite it into a clear plan of what will actually be done: scope, steps, files likely touched, open questions. \
         Read the code to make the plan concrete. \
         {send}{handover} \
         If the story leaves a question only the user can answer, ask it before you finish. \
         If the user later tells you what to add, drop, split or change, send the updated plan.{tracker}",
        id = card.id,
        title = card.title.replace('"', "'"),
        story = story.display(),
    )
}

/// How the Planner hands its plan over.
fn send_plan(exe: &str) -> String {
    format!(
        "Send the plan as Markdown to the card's channel with `{exe} agent send`, not to a file: {}. Send it once, when it is ready; a later one replaces the \
         whole plan. A plan over 12,000 characters goes in parts: `agent send`, then `agent send --add` for each next part.",
        tasktrail_core::channel::on_stdin()
    )
}

/// The Planner's job when the work has begun: the plan changes, the code doesn't.
fn replan_prompt(card: &CardMeta, dir: &std::path::Path, exe: &str, own: bool) -> String {
    let (show, send) = (tasktrail_core::channel::show(exe, "plan"), send_plan(exe));
    let story = dir.join("story.md");
    let work = card
        .workspace
        .as_ref()
        .map(|w| format!(" The work is on branch {} in {}; read what was done so far with `git log` and `git diff` from where it started.", w.branch, w.worktree))
        .unwrap_or_default();
    if own {
        return format!(
            "{THIS_TASK}\n\nThis is task {id} \"{title}\", planned again: the work has already begun.{work} On TaskTrail's board \
             you are this card's Planner. `{show}` shows the current plan (the story is in {story}). \
             {send} When the updated plan is sent, run \
             `tasktrail agent done`: the Worker is then told to read it.{tracker}",
            id = card.id,
            title = card.title.replace('"', "'"),
            story = story.display(),
            tracker = tracker_part(card, true),
        );
    }
    format!(
        "You are the Planner for task {id} \"{title}\", planning again: the work has already begun.{work} \
         `{show}` shows the current plan (the story is in {story}). \
         Read the plan and what was done, then ask the user what they want changed if they haven't said. \
         The updated plan says what is done, what remains, and what changed and why. {send} \
         When it is sent, run `tasktrail agent done`: the Worker is then told to read it.{tracker}",
        id = card.id,
        title = card.title.replace('"', "'"),
        story = story.display(),
        tracker = tracker_part(card, true),
    )
}

/// Whether a card's plan can be written again: the work has begun, with a worktree, and
/// no agent is running on it. The Planner then starts once, past Planning.
impl Daemon {
    pub(crate) fn begin_replan(&mut self, project: &str, card: &str) -> Result<()> {
        let p = self.projects.get(project).with_context(|| format!("no project {project}"))?;
        let c = p.state.cards.get(card).with_context(|| format!("no card {card}"))?;
        if c.stage != CardStage::WorkInProgress {
            bail!("{} isn't being worked on: on Planning its Planner just runs again (c)", c.code());
        }
        if c.workspace.is_none() {
            bail!("{} has no worktree to plan from", c.code());
        }
        let busy = self.agent_links.iter().find(|(id, l)| l.project == project && l.card == card && self.sessions.get(*id).is_some_and(|s| s.pty.is_some())).map(|(_, l)| l.role);
        if let Some(role) = busy {
            bail!("the {} is working on {}: stop it first (c, then x), then plan again", role.name(), c.code());
        }
        self.replans.insert((project.to_string(), card.to_string()));
        // A new plan: the review rounds start again (PLAN-29, 29.9).
        self.reset_rounds(project, card);
        Ok(())
    }
}

/// `continued`: the Worker carries on the Planner's conversation, and the plan is still
/// the one it wrote there (`Some(true)`) or was changed by hand since (`Some(false)`).
fn worker_prompt(
    card: &CardMeta,
    ws: &tasktrail_core::model::Workspace,
    exe: &str,
    commit: &tasktrail_core::settings::CommitSettings,
    shared: &[String],
    own: bool,
    continued: Option<bool>,
) -> String {
    let mut run = String::new();
    if !shared.is_empty() {
        // PLAN.md, 23.6: one agent at a time works here, and commits are told apart by card.
        run = format!(" {} share this branch and worktree: work only on this task, and leave no uncommitted changes when you finish.", shared.join(", "));
    }
    // With Commit & log after the Worker, one commit per finished turn, made by it.
    let commits = if commit.commits_for_worker() {
        format!(
            "Don't commit: when you finish, TaskTrail runs {} on your changes, which commits them.",
            commit.action().unwrap_or_default()
        )
    } else {
        "Commit your work on this branch with clear messages as you go (TaskTrail tags them with the task id).".to_string()
    };
    let brief = match continued {
        Some(true) => format!("the plan you wrote in this conversation, with the story you planned from (`{}` shows the plan, should you lose it)", tasktrail_core::channel::show(exe, "plan")),
        Some(false) => "above: the plan was changed by hand after you wrote it in this conversation, so go by the one above".to_string(),
        None => "above".to_string(),
    };
    if own {
        return format!(
            "{THIS_TASK}\n\nThis is task {id} \"{title}\". On TaskTrail's board you are this card's Worker. Your brief is {brief}; \
             you work in this worktree, on branch {branch}.{run} {commits}{tracker}",
            id = card.id,
            title = card.title.replace('"', "'"),
            branch = ws.branch,
            tracker = tracker_part(card, false),
        );
    }
    format!(
        "You are the Worker for task {id} \"{title}\". Your brief is {brief}: do that work in this worktree, \
         on branch {branch}.{run} {commits} When you are done, say what you changed and what is left.{tracker}",
        id = card.id,
        title = card.title.replace('"', "'"),
        branch = ws.branch,
        tracker = tracker_part(card, false),
    )
}

#[cfg(test)]
mod tests {
    use super::{brief_text, compose, story_part, tracker_part, STORY_INLINE};

    #[test]
    fn the_prompt_is_instruction_then_template_then_the_rest() {
        assert_eq!(compose(Some(" Keep the API. "), Some("Plan in steps."), "Story".into()), "Keep the API.\n\n---\n\nPlan in steps.\n\n---\n\nStory");
        assert_eq!(compose(Some("  "), Some("Plan in steps."), "Story".into()), "Plan in steps.\n\n---\n\nStory", "no instruction: optional");
        assert_eq!(compose(None, None, "Story".into()), "Story");
    }

    #[test]
    fn a_continued_conversation_isnt_given_the_template_twice() {
        let parts = |instruction, template| super::Instructions { job: "x", instruction, template };
        let was = parts("Keep the API.", "Plan in steps.");
        let run = serde_json::json!([{"n": 1, "role": "planner", "session_id": "a", "started_at": 1, "instructions": was.key()}]);
        let known = tasktrail_core::model::CardMeta { sessions: serde_json::from_value(run).unwrap(), ..Default::default() };
        assert_eq!(was.in_conversation(&known, "a"), (true, true));
        assert_eq!(parts("Another.", "Plan in steps.").in_conversation(&known, "a"), (false, true));
        assert_eq!(parts("", "").in_conversation(&known, "a"), (false, false));
        assert_eq!(was.in_conversation(&known, "b"), (false, false), "another conversation");
    }

    #[test]
    fn the_brief_is_the_plan_then_the_story() {
        let b = brief_text("T", Some("Do A then B."), "As a user I want A.");
        assert!(b.starts_with("Do A then B.") && b.contains("## The original story") && b.contains("As a user I want A."), "{b}");
        assert_eq!(brief_text("T", None, "Story"), "Story\n");
        assert_eq!(brief_text("T", Some("  "), ""), "T\n", "nothing written: the title");
    }

    #[test]
    fn the_brief_is_in_the_prompt_unless_it_is_long() {
        let dir = std::path::Path::new("/c/T");
        let part = |plan: Option<&str>, story: &str| super::brief_part("T", plan, story, dir, "tt");
        let long = "x".repeat(STORY_INLINE + 1);
        let short = part(Some("Do A."), "As a user.");
        assert!(short.starts_with("## The brief\n\nDo A.") && short.contains("As a user."), "{short}");
        let story = part(Some("Do A."), &long);
        assert!(story.contains("Do A.") && story.contains("/c/T/story.md") && !story.contains(&long), "the plan is still given");
        let plan = part(Some(&long), "As a user.");
        assert!(plan.contains("`tt channel --only plan`") && plan.contains("/c/T/story.md") && plan.len() < 500, "{plan}");
        assert!(part(None, &long).contains("read it in /c/T/story.md"));
    }

    #[test]
    fn vivaos_cards_point_the_agent_at_their_screenshots() {
        let mut card: tasktrail_core::model::CardMeta = serde_json::from_str(r#"{"id":"TK-0084","title":"x","stage":"planning","home_board":"planning","created_at":1,"updated_at":1}"#).unwrap();
        assert_eq!(tracker_part(&card, true), "", "a local card has no tracker");
        card.tracker = Some(tasktrail_core::model::Tracker { adapter: "vivaos".into(), code: "TK-0084".into(), project: "Garments".into(), kind: Default::default(), id: None, fetched_at: None });
        let t = tracker_part(&card, true);
        assert!(t.contains("VivaOS card TK-0084") && t.contains("[\"images\"]") && !t.contains("Change nothing"), "the rules say so, not the prompt: {t}");
        assert!(t.contains("first read the card"), "the Planner reads it: {t}");
        // The agents after the Planner: the story has it, as of the import.
        let later = tracker_part(&card, false);
        assert!(later.contains("as they were when it was imported") && later.contains("[\"images\"]") && !later.contains("first read"), "{later}");
        card.tracker.as_mut().unwrap().fetched_at = Some(1_797_283_126);
        let later = tracker_part(&card, false);
        assert!(later.contains("as they were on 2026-12-14, are in the story"), "{later}");
        assert!(!later.contains("Change nothing"), "{later}");
    }

    pub(crate) fn test_ws(branch: &str) -> tasktrail_core::model::Workspace {
        tasktrail_core::model::Workspace {
            branch: branch.into(),
            worktree: "/w".into(),
            origin: tasktrail_core::model::WorkspaceOrigin::Existing,
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        }
    }

    #[test]
    fn a_worker_carrying_on_the_planner_isnt_given_the_plan_again() {
        let card: tasktrail_core::model::CardMeta = serde_json::from_str(r#"{"id":"TK-1","title":"x","stage":"work_in_progress","home_board":"wip","created_at":1,"updated_at":1}"#).unwrap();
        let ws = test_ws("feature/TK-1");
        let commit = tasktrail_core::settings::CommitSettings::default();
        let same = super::worker_prompt(&card, &ws, "tt", &commit, &[], false, Some(true));
        assert!(same.contains("Your brief is the plan you wrote in this conversation, with the story you planned from (`tt channel --only plan` shows the plan, should you lose it): do that work"), "{same}");
        let edited = super::worker_prompt(&card, &ws, "tt", &commit, &[], false, Some(false));
        assert!(edited.contains("Your brief is above: the plan was changed by hand"), "{edited}");
        let usual = super::worker_prompt(&card, &ws, "tt", &commit, &[], false, None);
        assert!(usual.contains("Your brief is above: do that work in this worktree"), "{usual}");
        let own = super::worker_prompt(&card, &ws, "tt", &commit, &[], true, Some(true));
        assert!(own.contains("Your brief is the plan you wrote in this conversation") && own.contains("this card's Worker"), "{own}");
    }

    #[test]
    fn the_users_file_is_who_the_agent_is_and_the_task_stays() {
        let mut card: tasktrail_core::model::CardMeta = serde_json::from_str(r#"{"id":"TK-7","title":"Totals","stage":"work_in_progress","home_board":"wip","created_at":1,"updated_at":1}"#).unwrap();
        card.tracker = Some(tasktrail_core::model::Tracker { adapter: "vivaos".into(), code: "TK-7".into(), project: "Garments".into(), kind: Default::default(), id: None, fetched_at: None });
        card.workspace = Some(test_ws("feature/TK-7"));
        card.checks = Some(tasktrail_core::model::Checks { state: tasktrail_core::model::CheckState::Passed, at: 1, files: 1, added: 2, ..Default::default() });
        let ws = test_ws("feature/TK-7");
        let dir = std::path::Path::new("/cards/TK-7");
        let commit = tasktrail_core::settings::CommitSettings::default();
        let shared = vec!["TK-8".to_string()];
        let facts = crate::review::ReviewFacts { checked: Some("cargo test".into()), locks: vec!["Cargo.lock".into()], names: vec!["src/a.rs".into()], ..Default::default() };
        let tracker = tracker_part(&card, false);
        // Each role's prompt, without the user's file and with it, and what it must still hold.
        let parts: Vec<(&str, Box<dyn Fn(bool) -> String>, Vec<&str>)> = vec![
            ("Planner", Box::new(|own| super::planner_prompt(&card, dir, "tt", own, true)), vec!["/cards/TK-7/story.md", "`tt agent send`", "replaces the whole plan", "## Handover", "VivaOS card TK-7"]),
            ("Planner", Box::new(|own| super::replan_prompt(&card, dir, "tt", own)), vec!["`tt channel --only plan`", "`tt agent send`", "/cards/TK-7/story.md", "feature/TK-7", "tasktrail agent done", "VivaOS card TK-7"]),
            ("Worker", Box::new(|own| super::worker_prompt(&card, &ws, "tt", &commit, &shared, own, None)), vec!["Your brief is above", "feature/TK-7", "TK-8 share this branch", "Commit your work", "VivaOS card TK-7"]),
            ("Reviewer", Box::new(|own| crate::review::reviewer_prompt(&card, &ws, &tracker, &[], own, &facts)), vec![
                "feature/TK-7", "the brief above", "src/a.rs", "checks passed", "Don't run that command again",
                "agent tested --result passed", "Verdict: approve", "not to a file", "VivaOS card TK-7",
            ]),
            ("Security", Box::new(|own| crate::review::custom_prompt("Security", "Audit", &card, &ws, "abc", &tracker, &[], &facts, own)), vec![
                "Audit board", "feature/TK-7", "the brief above", "abc...HEAD", "Cargo.lock", "VivaOS card TK-7",
            ]),
        ];
        for (role, prompt, needed) in &parts {
            // The card folder here is `/cards/TK-7`; on Windows `join` adds `\\` after it.
            let (theirs, mine) = (prompt(false).replace('\\', "/"), prompt(true).replace('\\', "/"));
            assert!(theirs.contains(&format!("You are the {role}")), "{theirs}");
            assert!(!mine.contains("You are the") && mine.starts_with(super::THIS_TASK), "{mine}");
            assert!(mine.contains("This is task TK-7") && mine.contains(&format!("On TaskTrail's board you are this card's {role}")), "{mine}");
            for n in needed {
                assert!(theirs.contains(n) && mine.contains(n), "{role}: {n} missing\n{theirs}\n---\n{mine}");
            }
        }
        // What an agent may do is the rules', which `tasktrail hook` checks: no prompt says it.
        for (role, prompt, _) in &parts {
            for text in [prompt(false), prompt(true)] {
                for limit in ["Don't change", "unchanged", "Change nothing"] {
                    assert!(!text.contains(limit), "{role}: {limit}\n{text}");
                }
            }
        }
        // The file opens the prompt, ahead of the card's instruction and template.
        let whole = super::who_you_are("  I am the careful one.\n", compose(Some("Keep the API."), None, super::worker_prompt(&card, &ws, "tt", &commit, &[], true, None)));
        assert!(whole.starts_with("## Who you are\n\nI am the careful one.\n\n---\n\nKeep the API.\n\n---\n\n## This task (from TaskTrail)"), "{whole}");
    }

    #[test]
    fn only_changed_instructions_are_told() {
        let old = super::Instructions { job: "Be careful. {brief}", instruction: "Keep the API.", template: "" };
        let same = super::Instructions { job: "Be careful. {brief}\n", ..old };
        assert_eq!(old.key(), same.key(), "spaces at the ends don't count");
        let new = super::Instructions { job: "Be quick. {brief}", instruction: "", ..old };
        let text = new.changed_since(&old.key(), "Be quick. /c/brief.md");
        assert!(text.contains("Be quick. /c/brief.md") && text.contains("## This card's instruction\n\n(The user removed this"), "{text}");
        assert!(!text.contains("template"), "{text}");
    }

    #[test]
    fn long_stories_stay_in_their_file() {
        let dir = std::path::Path::new("C:/cards/TT-1");
        assert_eq!(story_part(" As a user I want X. ", "T", dir), "## Story\n\nAs a user I want X.");
        assert!(story_part(&"x".repeat(STORY_INLINE + 1), "T", dir).contains("read it in"));
        let none = story_part("", "Add CSV export", dir);
        assert!(none.contains("only a title") && none.contains("> Add CSV export") && none.contains("**Assumptions**") && none.contains("ask the user"), "{none}");
    }

    #[test]
    fn what_a_start_adds_from_the_cards_earlier_work() {
        use super::{context_kind, ContextKind};
        // A finished card whose Worker still has its conversation: nothing added.
        assert_eq!(context_kind(false, true, true), ContextKind::Nothing);
        // Its transcript gone (or open in another agent, decision 16), or a Reviewer that
        // never ran there: the earlier work.
        assert_eq!(context_kind(false, false, true), ContextKind::EarlierWork);
        // A card that isn't finished: only the line (decision 10).
        assert_eq!(context_kind(false, false, false), ContextKind::Pointer);
        // A switch: the hand-over, also on a finished card; switched back and resumed: the
        // catch-up is typed in instead.
        assert_eq!(context_kind(true, false, true), ContextKind::Handover);
        assert_eq!(context_kind(true, true, false), ContextKind::Nothing);
    }

    #[test]
    fn a_new_conversation_of_a_role_that_ran_before_is_told_where_its_sessions_are() {
        use tasktrail_core::model::{AgentRole, SessionRecord};
        let mut p = tasktrail_core::project::ProjectState::new(tasktrail_core::model::ProjectMeta {
            id: "p".into(),
            name: "p".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let mut c = p.create_card("Invoice export", 1).unwrap();
        assert_eq!(super::earlier_part(&c, AgentRole::Worker, false, "tt"), None, "nothing ran before");
        c.sessions.push(SessionRecord {
            n: 1,
            guest: None,
            role: AgentRole::Worker,
            provider: Default::default(),
            model: String::new(),
            session_id: "abc".into(),
            started_at: 0,
            ended_at: Some(1),
            outcome: None,
            last: None,
            resumed: false,
            blocked: 0,
            moves: vec![],
            transcript: None,
            usage: None,
            stats: None,
            start: None,
            round: None,
            instructions: None,
            start_reason: None,
            capabilities: None,
        });
        let line = super::earlier_part(&c, AgentRole::Worker, false, "C:/tt/tasktrail.exe").unwrap();
        assert_eq!(line, format!("Your earlier sessions on this card are in `C:/tt/tasktrail.exe context {} --role worker`.", c.id));
        assert_eq!(super::earlier_part(&c, AgentRole::Worker, true, "tt"), None, "a resumed conversation has them");
        assert_eq!(super::earlier_part(&c, AgentRole::Reviewer, false, "tt"), None, "another role never ran");
    }

    #[test]
    fn a_clone_is_told_how_the_original_was_done() {
        use tasktrail_core::model::{AgentRole, ForkPoint, SessionRecord, Workspace, WorkspaceOrigin};
        let tmp = std::env::temp_dir().join(format!("tt-clone-part-{}", std::process::id()));
        let sessions = tmp.join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(tmp.join("plan.md"), "the plan").unwrap();
        std::fs::write(sessions.join("2.log"), "worker output").unwrap();
        let ws = |branch: &str, source: &str, fork: Option<&str>| Workspace {
            branch: branch.into(),
            worktree: "/w".into(),
            origin: WorkspaceOrigin::NewFromSource { source: source.into() },
            fork_point: fork.map(|c| ForkPoint { branch: source.into(), commit: c.into() }),
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: false,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        };
        let mut p = tasktrail_core::project::ProjectState::new(tasktrail_core::model::ProjectMeta {
            id: "p".into(),
            name: "p".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None, worktree_tags: Default::default(),
        });
        let mut o = p.create_card("Invoice export", 1).unwrap();
        o.workspace = Some(ws("feature/client-a@tt-1", "client-a", Some("abc123")));
        let run = |n: u32, role| SessionRecord {
            n,
            guest: None,
            role,
            provider: Default::default(),
            model: String::new(),
            session_id: String::new(),
            started_at: 0,
            ended_at: None,
            outcome: None,
            last: None,
            resumed: false,
            blocked: 0,
            moves: vec![],
            transcript: None,
            usage: None,
            stats: None,
            start: None,
            round: None,
            instructions: None,
            start_reason: None,
            capabilities: None,
        };
        // Session 1 left no output: only session 2 is listed, by its log; session 3 by its
        // context file, not its transcript (PLAN-30.md, 30.15a).
        std::fs::write(sessions.join("3.context.md"), "# TT-1 · Worker · session 3").unwrap();
        std::fs::write(sessions.join("3.log"), "worker output").unwrap();
        let transcript = tmp.join("abc.jsonl");
        std::fs::write(&transcript, "{}").unwrap();
        let mut third = run(3, AgentRole::Worker);
        third.transcript = Some(transcript.display().to_string());
        o.sessions = vec![run(1, AgentRole::Planner), run(2, AgentRole::Worker), third];
        let here = ws("feature/client-b@tt-2", "client-b", None);
        let t = super::clone_part(&o.id, Some(&o), Some(&here), &tmp, &sessions, &[]);
        assert!(t.contains("on branch feature/client-a@tt-1 (made from client-a)") && t.contains("on branch feature/client-b@tt-2 (made from client-b)"), "{t}");
        assert!(t.contains("don't cherry-pick") && t.contains("git diff abc123...feature/client-a@tt-1"), "{t}");
        assert!(t.contains("--only plan` (this card's plan started as a copy") && t.contains("Worker session 2:") && !t.contains("Planner session 1"), "{t}");
        assert!(t.contains("2.log") && t.contains("Worker session 3: ") && t.contains("sessions/3.context.md") && !t.contains("abc.jsonl"), "{t}");
        let gone = super::clone_part("TT-9", None, None, &tmp, &sessions, &[]);
        let locked = super::clone_part(&o.id, Some(&o), Some(&here), &tmp, &sessions, &["Cargo.lock".to_string()]);
        assert!(locked.contains("':(exclude)Cargo.lock'") && locked.contains("Lock files changed too (Cargo.lock)"), "{locked}");
        assert!(gone.contains("TT-9 is no longer on the board"), "{gone}");
        let _ = std::fs::remove_dir_all(&tmp);
    }
}

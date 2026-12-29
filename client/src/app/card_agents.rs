//! A card's agents (`c`): every agent that ran on the card, the running ones first.
//! Enter opens a running one, resumes a stopped one (on a finished card it shows the
//! session, and the card stays), or offers to take a queued Worker
//! out of the queue; `n` runs one from the Run agent panel; `x` stops one. `Q` on the
//! board (or the ■ on a tile) stops the card's running agent.

use tasktrail_proto::{AgentRole, AgentStatus, CardId, ClientMsg, Provider, SessionId};

use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode};

/// One agent of a card, as the agents list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    pub role: AgentRole,
    pub provider: Provider,
    /// Empty: the provider's default.
    pub model: String,
    pub status: AgentStatus,
    /// Its live session, while it runs.
    pub session: Option<SessionId>,
    /// Its place in the queue, while its Worker waits for a slot.
    pub queued: Option<u32>,
    /// What it did last.
    pub activity: Option<String>,
    pub started_at: u64,
    /// The card's session (its `n`) that going back to it resumes.
    pub resume: Option<u32>,
}

impl AgentRow {
    pub fn running(&self) -> bool {
        self.session.is_some()
    }
}

impl App {
    /// The card's agents: running ones first, then the latest started.
    pub fn card_agents(&self, card: &str) -> Vec<AgentRow> {
        let Some(meta) = self.model().and_then(|m| m.cards.get(card)) else { return vec![] };
        let resume = |role: AgentRole| meta.sessions.iter().rev().find(|s| s.role == role && !s.session_id.is_empty()).map(|s| s.n);
        let queued = |role: AgentRole| self.queue_position(card).filter(|_| self.queue.iter().any(|q| q.card == card && q.role == role));
        let live = self.agent_sessions(card);
        let mut rows: Vec<AgentRow> = meta
            .agents
            .iter()
            .map(|a| {
                let s = live.iter().find(|s| s.role == Some(a.role));
                AgentRow {
                    role: a.role,
                    provider: s.and_then(|s| s.provider).unwrap_or(a.provider),
                    model: a.model.clone(),
                    status: s.map(|s| s.status.clone()).unwrap_or_else(|| a.status.clone()),
                    session: s.map(|s| s.id.clone()),
                    queued: queued(a.role),
                    activity: s.and_then(|s| s.last_event.clone()),
                    started_at: a.started_at,
                    resume: resume(a.role),
                }
            })
            .collect();
        // A live session the card has no record of yet (it is just starting).
        let unrecorded: Vec<_> = live.iter().filter(|s| !rows.iter().any(|r| Some(r.role) == s.role)).collect();
        for s in unrecorded {
            let role = s.role.expect("agent sessions have a role");
            rows.push(AgentRow {
                role,
                provider: s.provider.unwrap_or_default(),
                model: meta.models.get(&role).cloned().unwrap_or_default(),
                status: s.status.clone(),
                session: Some(s.id.clone()),
                queued: None,
                activity: s.last_event.clone(),
                started_at: u64::MAX,
                resume: None,
            });
        }
        // A Worker waiting for its first slot.
        let project = self.model().map(|m| m.meta.id.clone()).unwrap_or_default();
        for q in self.queue.iter().filter(|q| q.project == project && q.card == card) {
            if !rows.iter().any(|r| r.role == q.role) {
                rows.push(AgentRow {
                    role: q.role,
                    provider: meta.providers.get(&q.role).copied().unwrap_or_else(|| self.default_provider()),
                    model: meta.models.get(&q.role).cloned().unwrap_or_default(),
                    status: AgentStatus::Queued,
                    session: None,
                    queued: Some(q.position),
                    activity: None,
                    started_at: u64::MAX,
                    resume: None,
                });
            }
        }
        rows.sort_by_key(|r| (!r.running(), r.queued.is_none(), std::cmp::Reverse(r.started_at)));
        rows
    }

    /// `c`: the card's agents. A card no agent has worked on yet starts its own agent
    /// straight away (the Planner on To do), with the card's provider and model; the panel
    /// only opens when it can't start, to say why. `n` in the list opens it to change them.
    /// A finished card starts nothing: its list opens, empty.
    pub(super) fn open_card_agents(&mut self, card: CardId) -> Vec<Effect> {
        let finished = self.takes_back(&card, self.agent_role(&card)).is_some();
        if !finished && self.card_agents(&card).is_empty() {
            let effects = self.open_agent_panel(card.clone(), super::agents::PANEL_PROVIDER);
            let stuck = match &self.dialog {
                Some(Dialog::Agent(f)) => f.blocked.is_some() || self.provider_problem(f.provider).is_some(),
                _ => true,
            };
            if !stuck {
                return self.finish_agent_panel(true);
            }
            return effects;
        }
        self.dialog = Some(Dialog::CardAgents { card, index: 0 });
        vec![]
    }

    pub(super) fn on_key_card_agents(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::CardAgents { card, index }) = self.dialog.clone() else { return vec![] };
        let list = self.card_agents(&card);
        let last = list.len().saturating_sub(1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.dialog = Some(Dialog::CardAgents { card, index: index.saturating_sub(1) }),
            KeyCode::Down | KeyCode::Char('j') => self.dialog = Some(Dialog::CardAgents { card, index: (index + 1).min(last) }),
            KeyCode::Char('n') => return self.open_agent_panel(card, super::agents::PANEL_PROVIDER),
            KeyCode::Enter => match list.get(index) {
                None => return self.open_agent_panel(card, super::agents::PANEL_PROVIDER),
                Some(row) => return self.go_to_agent(card, row.clone()),
            },
            KeyCode::Char('x') => match list.get(index) {
                Some(row) if row.running() => self.ask_stop(card, row),
                Some(row) => self.message = Some(format!("The {} on {card} isn't running.", row.role.name())),
                None => {}
            },
            KeyCode::Char('H') => return self.open_sessions(card),
            KeyCode::Char('p') => return self.replan(card),
            _ => self.dialog = None,
        }
        vec![]
    }

    /// `p` in the card's agents: plan again once the work has begun. The Planner runs
    /// read-only in the worktree, the card stays where it is, and the Worker is told the
    /// plan changed.
    fn replan(&mut self, card: CardId) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        let Some(meta) = self.model().and_then(|m| m.cards.get(&card)) else { return vec![] };
        if meta.stage == tasktrail_proto::CardStage::Planning {
            self.message = Some(format!("{card} is still on Planning: n runs its Planner"));
            return vec![];
        }
        if meta.workspace.is_none() || meta.stage != tasktrail_proto::CardStage::WorkInProgress {
            self.message = Some(format!("{card} has no work going on to plan again"));
            return vec![];
        }
        if !self.agent_sessions(&card).is_empty() {
            self.message = Some(format!("An agent is working on {card}: stop it first (x), then plan again"));
            return vec![];
        }
        if let Some(why) = self.provider_problem(self.default_provider()) {
            self.message = Some(format!("The Planner can't start: {} is {why}", self.default_provider().name()));
            return vec![];
        }
        self.dialog = None;
        let (cols, rows) = self.term_area;
        self.focus = Some(card.clone());
        self.set_busy(&card, "starting the Planner…", super::busy::Until::Session);
        self.message = Some(format!("Planning {card} again: the Worker is told when the plan changes"));
        vec![Effect::Send(ClientMsg::Replan { project, card, cols, rows })]
    }

    /// Enter on an agent: open it, take it out of the queue, or go back to its session.
    fn go_to_agent(&mut self, card: CardId, row: AgentRow) -> Vec<Effect> {
        if let Some(id) = row.session {
            return self.open_session(id);
        }
        if let Some(position) = row.queued {
            self.dialog = Some(Dialog::LeaveQueue { card, position });
            return vec![];
        }
        if self.takes_back(&card, row.role).is_some() {
            let last = self.card_sessions(&card).into_iter().find(|s| s.role == row.role);
            let Some(s) = last else {
                self.message = Some(format!("No session of the {} was kept on {card}.", row.role.name()));
                return vec![];
            };
            return self.open_session_log(card, s.n, row.role);
        }
        // Past Planning the Planner is done for good: the card's own agent runs instead.
        if row.role == AgentRole::Planner && self.planning_locked(&card) {
            let next = self.agent_role(&card);
            let effects = self.open_agent_panel(card.clone(), super::agents::PANEL_PROVIDER);
            self.message = Some(format!("Planning is locked now {card} is past Planning: run the {} instead", next.name()));
            return effects;
        }
        let Some(n) = row.resume else {
            self.message = Some(format!("The {} on {card} can't be resumed: its CLI never told its session id. n runs a new one.", row.role.name()));
            return vec![];
        };
        let Some(project) = self.project_id() else { return vec![] };
        self.dialog = None;
        let (cols, rows) = self.term_area;
        self.message = Some(format!("Going back to the {} on {card}…", row.role.name()));
        vec![Effect::Send(ClientMsg::ResumeSession { project, card, n, cols, rows })]
    }

    /// The card has left Planning: its Planner can't run again.
    pub(super) fn planning_locked(&self, card: &str) -> bool {
        self.model().and_then(|m| m.cards.get(card)).is_some_and(|c| c.stage != tasktrail_proto::CardStage::Planning)
    }

    fn ask_stop(&mut self, card: CardId, row: &AgentRow) {
        let Some(session) = row.session.clone() else { return };
        self.dialog = Some(Dialog::StopAgent { card, role: row.role, session });
    }

    /// `Q` (or the ■ on the tile): stop the card's running agent, after a yes.
    pub(super) fn stop_key(&mut self, card: CardId) -> Vec<Effect> {
        let running: Vec<AgentRow> = self.card_agents(&card).into_iter().filter(AgentRow::running).collect();
        match running.as_slice() {
            [] => self.message = Some(format!("No agent runs on {card}.")),
            [row] => self.ask_stop(card, row),
            _ => {
                self.message = Some(format!("{} agents run on {card}: choose one, x stops it.", running.len()));
                self.dialog = Some(Dialog::CardAgents { card, index: 0 });
            }
        }
        vec![]
    }

    pub(super) fn on_key_stop_agent(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::StopAgent { card, role, session }) = self.dialog.take() else { return vec![] };
        if !matches!(key.code, KeyCode::Char('y') | KeyCode::Enter) {
            return vec![];
        }
        self.message = Some(format!("Stopping the {} on {card}… (c resumes it later)", role.name()));
        vec![Effect::Send(ClientMsg::KillSession { session })]
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use tasktrail_core::model::{AgentRecord, SessionRecord};
    use tasktrail_proto::{DaemonMsg, SessionInfo};

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    fn record(role: AgentRole, status: AgentStatus, started_at: u64) -> AgentRecord {
        AgentRecord { role, provider: Provider::Claude, model: String::new(), session_id: format!("{}-id", role.name()), status, started_at }
    }

    fn session(n: u32, role: AgentRole) -> SessionRecord {
        SessionRecord {
            n,
            guest: None,
            role,
            provider: Provider::Claude,
            model: String::new(),
            session_id: format!("{}-id", role.name()),
            started_at: n as u64,
            ended_at: Some(n as u64),
            outcome: Some(AgentStatus::Done),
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
        }
    }

    fn live(card: &str, role: AgentRole) -> DaemonMsg {
        DaemonMsg::SessionChanged {
            info: SessionInfo {
                id: format!("s-{}", role.name()),
                title: card.into(),
                status: AgentStatus::Working,
                last_event: Some("Edit src/main.rs".into()),
                agent_session_id: None,
                provider: Some(Provider::Claude),
                card: Some(card.into()),
                role: Some(role),
                project: Some("p".into()),
            },
        }
    }

    /// The first card with a Planner that finished and a Worker, both resumable.
    fn app_with_agents() -> (App, CardId) {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        let c = p.cards.get_mut(&card).unwrap();
        c.agents = vec![record(AgentRole::Planner, AgentStatus::Done, 1), record(AgentRole::Worker, AgentStatus::Interrupted, 2)];
        c.sessions = vec![session(1, AgentRole::Planner), session(2, AgentRole::Worker)];
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        (app, card)
    }

    /// A card with its branch, on `board`.
    fn on_board(board: &str) -> (App, CardId) {
        let (mut app, mut p) = open_app(&["a"]);
        let id = app.selected_card().unwrap();
        let ws = tasktrail_proto::Workspace {
            branch: "feature/x".into(),
            worktree: "/r.x".into(),
            origin: tasktrail_proto::WorkspaceOrigin::Existing,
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
        };
        p.set_workspace(&id, Some(ws), 1).unwrap();
        let (card, _) = p.move_card(&id, board, None, 2).unwrap();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card });
        app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
        (app, id)
    }

    #[test]
    fn moving_a_card_off_the_board_of_a_working_agent_asks_first() {
        let (mut app, card) = on_board(tasktrail_core::model::WIP);
        app.on_daemon(live(&card, AgentRole::Worker));
        assert!(app.move_to(card.clone(), "review".into(), None).is_empty());
        assert!(matches!(&app.dialog, Some(Dialog::ConfirmMove { role: AgentRole::Worker, to, .. }) if to == "Review"), "{:?}", app.dialog);
        let effects = app.on_key(Key::plain(KeyCode::Char('y')));
        assert!(matches!(sent(&effects).as_slice(), [ClientMsg::MoveCard { board, .. }] if board == "review"), "{effects:?}");
        // Any other key keeps the card where it is.
        app.move_to(card.clone(), "review".into(), None);
        assert!(sent(&app.on_key(Key::plain(KeyCode::Char('n')))).is_empty());
        assert!(app.dialog.is_none());
    }

    #[test]
    fn an_idle_agent_or_another_boards_agent_doesnt_hold_the_move() {
        let (mut app, card) = on_board(tasktrail_core::model::WIP);
        // Only the Reviewer runs (it works on Review): leaving WiP stops nobody working.
        app.on_daemon(live(&card, AgentRole::Reviewer));
        let effects = app.move_to(card.clone(), "review".into(), None);
        assert!(matches!(sent(&effects).as_slice(), [ClientMsg::MoveCard { .. }]), "{effects:?}");
        assert!(app.dialog.is_none());
    }

    #[test]
    fn the_run_panel_says_when_the_card_moves_to_the_agents_board_first() {
        let (app, card) = on_board(tasktrail_core::model::REVIEW);
        assert_eq!(app.moves_for(&card, AgentRole::Worker).as_deref(), Some("Work in Progress"));
        assert_eq!(app.moves_for(&card, AgentRole::Reviewer), None);
    }

    #[test]
    fn c_on_a_card_without_agents_starts_its_agent_and_n_in_the_list_opens_the_panel() {
        let (mut app, card) = {
            let (app, _) = open_app(&["a"]);
            let card = app.selected_card().unwrap();
            (app, card)
        };
        let effects = app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::StartAgent { role: AgentRole::Planner, card: ref c, .. }] if *c == card), "{effects:?}");
        assert!(app.dialog.is_none());
        assert!(app.card_agents(&card).is_empty(), "nothing is listed until it is running");
    }

    #[test]
    fn the_list_puts_running_agents_first_and_enter_opens_or_resumes() {
        let (mut app, card) = app_with_agents();
        let rows = app.card_agents(&card);
        assert_eq!(rows.iter().map(|r| r.role).collect::<Vec<_>>(), [AgentRole::Worker, AgentRole::Planner], "latest first");

        // The Planner runs again: it comes first, and Enter opens its live session.
        app.on_daemon(live(&card, AgentRole::Planner));
        let rows = app.card_agents(&card);
        assert_eq!((rows[0].role, rows[0].running()), (AgentRole::Planner, true));
        app.on_key(Key::plain(KeyCode::Char('c')));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::Attach { .. }, ..]), "{effects:?}");
        app.close_session();

        // The stopped Worker: Enter goes back to its session.
        app.screen = super::super::Screen::Board;
        app.on_key(Key::plain(KeyCode::Char('c')));
        app.on_key(Key::plain(KeyCode::Down));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::ResumeSession { n: 2, .. }]), "{effects:?}");
        assert!(app.dialog.is_none());
    }

    #[test]
    fn enter_on_the_planner_past_planning_offers_the_worker_instead() {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        let c = p.cards.get_mut(&card).unwrap();
        c.stage = tasktrail_proto::CardStage::WorkInProgress;
        c.home_board = tasktrail_core::model::WIP.into();
        c.agents = vec![record(AgentRole::Planner, AgentStatus::Done, 1)];
        c.sessions = vec![session(1, AgentRole::Planner)];
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(matches!(&app.dialog, Some(Dialog::CardAgents { .. })), "{:?}", app.dialog);
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(!sent(&effects).iter().any(|m| matches!(m, ClientMsg::ResumeSession { .. } | ClientMsg::StartAgent { .. })), "the locked Planner isn't resumed: {effects:?}");
        assert!(matches!(&app.dialog, Some(Dialog::Agent(f)) if f.role == AgentRole::Worker), "{:?}", app.dialog);
        assert!(app.message.as_deref().is_some_and(|m| m.contains("run the Worker instead")), "{:?}", app.message);
    }

    #[test]
    fn on_a_finished_card_enter_shows_the_session_and_going_back_asks_first() {
        for board in [tasktrail_core::model::READY, "dev"] {
            let (mut app, mut p) = open_app(&["a"]);
            p.boards.push(tasktrail_core::model::Board { id: "dev".into(), name: "Dev".into(), kind: tasktrail_core::model::BoardKind::Destination { branch: "dev".into(), stage: tasktrail_proto::Stage::Dev }, card_ids: vec![], minimized: false, setup: Default::default() });
            let card = app.selected_card().unwrap();
            let c = p.cards.get_mut(&card).unwrap();
            c.stage = tasktrail_proto::CardStage::WorkInProgress;
            c.home_board = board.into();
            app.on_daemon(DaemonMsg::BoardsChanged { project: "p".into(), boards: p.boards.clone() });
            app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });

            // No agent has run on it: `c` starts none, and the list says so.
            assert!(app.open_card_agents(card.clone()).is_empty());
            assert!(matches!(&app.dialog, Some(Dialog::CardAgents { .. })), "{:?}", app.dialog);

            let c = p.cards.get_mut(&card).unwrap();
            c.agents = vec![record(AgentRole::Planner, AgentStatus::Done, 1), record(AgentRole::Worker, AgentStatus::Done, 2)];
            c.sessions = vec![session(1, AgentRole::Planner), session(2, AgentRole::Worker), session(3, AgentRole::Worker)];
            app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
            app.open_card_agents(card.clone());
            let effects = app.on_key(Key::plain(KeyCode::Enter));
            assert!(matches!(sent(&effects)[..], [ClientMsg::GetSessionLog { n: 3, .. }]), "{effects:?}");
            // The Planner's too, though planning is locked.
            app.open_card_agents(card.clone());
            app.on_key(Key::plain(KeyCode::Down));
            let effects = app.on_key(Key::plain(KeyCode::Enter));
            assert!(matches!(sent(&effects)[..], [ClientMsg::GetSessionLog { n: 1, .. }]), "{effects:?}");

            // Going back to a session moves the card: only after a yes.
            app.open_sessions(card.clone());
            assert!(app.on_key(Key::plain(KeyCode::Char('c'))).is_empty());
            assert!(matches!(&app.dialog, Some(Dialog::ConfirmResume { n: 3, to, .. }) if to == "Work in Progress"), "{:?}", app.dialog);
            assert!(app.on_key(Key::plain(KeyCode::Char('n'))).is_empty() && app.dialog.is_none());
            app.open_sessions(card.clone());
            app.on_key(Key::plain(KeyCode::Char('c')));
            let effects = app.on_key(Key::plain(KeyCode::Char('y')));
            assert!(matches!(sent(&effects)[..], [ClientMsg::ResumeSession { n: 3, .. }]), "{effects:?}");
        }
    }

    #[test]
    fn q_stops_the_running_agent_after_a_yes() {
        let (mut app, card) = app_with_agents();
        app.on_key(Key::plain(KeyCode::Char('Q')));
        assert_eq!(app.message.as_deref(), Some(format!("No agent runs on {card}.").as_str()));
        assert!(app.dialog.is_none());

        app.on_daemon(live(&card, AgentRole::Worker));
        app.on_key(Key::plain(KeyCode::Char('Q')));
        assert!(matches!(&app.dialog, Some(Dialog::StopAgent { role: AgentRole::Worker, .. })), "{:?}", app.dialog);
        assert!(app.on_key(Key::plain(KeyCode::Char('n'))).is_empty(), "no keeps it running");
        assert!(app.dialog.is_none());

        app.on_key(Key::plain(KeyCode::Char('Q')));
        let effects = app.on_key(Key::plain(KeyCode::Char('y')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::KillSession { session }] if session == "s-Worker"), "{effects:?}");

        // Two running: Q opens the list to choose, x stops the chosen one.
        app.on_daemon(live(&card, AgentRole::Planner));
        app.on_key(Key::plain(KeyCode::Char('Q')));
        assert!(matches!(&app.dialog, Some(Dialog::CardAgents { .. })), "{:?}", app.dialog);
        app.on_key(Key::plain(KeyCode::Char('x')));
        assert!(matches!(&app.dialog, Some(Dialog::StopAgent { .. })), "{:?}", app.dialog);
    }

    #[test]
    fn clicking_the_stop_button_on_a_tile_asks_to_stop() {
        let (mut app, card) = app_with_agents();
        app.on_daemon(live(&card, AgentRole::Worker));
        let click = crate::mouse::Target::CardKey { col: 0, row: 0, key: Key::plain(KeyCode::Char('Q')) };
        app.on_mouse(crate::mouse::Mouse::click(click));
        assert!(matches!(&app.dialog, Some(Dialog::StopAgent { .. })), "{:?}", app.dialog);
    }
}

//! A card's agent sessions (PLAN.md, 23.5): `H` in the card's agents (`c`) lists every
//! run of its agents; Enter shows one's output, `c` goes back to it.

use tasktrail_proto::{AgentRole, CardId, ClientMsg};

use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode};

impl App {
    /// The card's sessions, newest first.
    pub fn card_sessions(&self, card: &str) -> Vec<tasktrail_core::model::SessionRecord> {
        let mut list = self.model().and_then(|m| m.cards.get(card)).map(|c| c.sessions.clone()).unwrap_or_default();
        list.reverse();
        list
    }

    /// `H` in the card's agents (`c`).
    pub(super) fn open_sessions(&mut self, card: CardId) -> Vec<Effect> {
        if self.card_sessions(&card).is_empty() {
            self.message = Some(format!("No agent has run on {card} yet."));
            return vec![];
        }
        self.dialog = Some(Dialog::Sessions { card, index: 0 });
        vec![]
    }

    /// `$` in the card view: what TaskTrail itself ran for the card (the shell log).
    pub(super) fn open_shell_log(&mut self, card: CardId) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        let title = format!("{card}: shell log (git, merges, worktrees run by TaskTrail)");
        self.dialog = Some(Dialog::SessionLog { card: card.clone(), n: 0, title, text: None, scroll: 0 });
        vec![Effect::Send(ClientMsg::GetSessionLog { project, card, n: 0 })]
    }

    /// The output of one session of the card's agents, to read.
    pub(super) fn open_session_log(&mut self, card: CardId, n: u32, role: AgentRole) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        let title = format!("{card} · {} session {n}", role.name());
        self.dialog = Some(Dialog::SessionLog { card: card.clone(), n, title, text: None, scroll: 0 });
        vec![Effect::Send(ClientMsg::GetSessionLog { project, card, n })]
    }

    fn resume_session(&mut self, card: CardId, n: u32) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        self.dialog = None;
        let (cols, rows) = self.term_area;
        self.message = Some(format!("Going back to session {n}…"));
        vec![Effect::Send(ClientMsg::ResumeSession { project, card, n, cols, rows })]
    }

    /// Going back to a session of a finished card, which moves the card.
    pub(super) fn on_key_confirm_resume(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::ConfirmResume { card, n, .. }) = self.dialog.take() else { return vec![] };
        if !matches!(key.code, KeyCode::Char('y') | KeyCode::Enter) {
            return vec![];
        }
        self.resume_session(card, n)
    }

    pub(super) fn on_key_card_history(&mut self, key: Key) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        match self.dialog.clone() {
            Some(Dialog::Sessions { card, index }) => {
                let list = self.card_sessions(&card);
                let last = list.len().saturating_sub(1);
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => self.dialog = Some(Dialog::Sessions { card, index: index.saturating_sub(1) }),
                    KeyCode::Down | KeyCode::Char('j') => self.dialog = Some(Dialog::Sessions { card, index: (index + 1).min(last) }),
                    KeyCode::Enter => {
                        let Some(s) = list.get(index) else { return vec![] };
                        return self.open_session_log(card, s.n, s.role);
                    }
                    KeyCode::Char('c') => {
                        let Some(s) = list.get(index) else { return vec![] };
                        if s.session_id.is_empty() {
                            self.message = Some(format!("Session {} can't be resumed: its CLI never told its session id.", s.n));
                            return vec![];
                        }
                        if s.role == AgentRole::Planner && self.planning_locked(&card) {
                            self.message = Some(format!("Session {} is the Planner's: planning is locked now {card} is past Planning (Enter shows its log)", s.n));
                            return vec![];
                        }
                        if let Some(to) = self.takes_back(&card, s.role) {
                            self.dialog = Some(Dialog::ConfirmResume { card, n: s.n, role: s.role, to });
                            return vec![];
                        }
                        return self.resume_session(card, s.n);
                    }
                    // Back to the card's agents, where the list was opened from.
                    _ => self.dialog = Some(Dialog::CardAgents { card, index: 0 }),
                }
            }
            Some(Dialog::SessionLog { card, n, title, text, scroll }) => {
                let lines = match &text {
                    Some(Ok(t)) => t.lines().count() as u16,
                    _ => 0,
                };
                let scroll = match key.code {
                    KeyCode::Up | KeyCode::Char('k') => scroll.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') => scroll.saturating_add(1).min(lines),
                    KeyCode::PageUp => scroll.saturating_sub(20),
                    KeyCode::PageDown | KeyCode::Char(' ') => scroll.saturating_add(20).min(lines),
                    KeyCode::Home | KeyCode::Char('g') => 0,
                    KeyCode::End | KeyCode::Char('G') => lines.saturating_sub(10),
                    KeyCode::Char('r') => {
                        self.dialog = Some(Dialog::SessionLog { card: card.clone(), n, title, text: None, scroll });
                        return vec![Effect::Send(ClientMsg::GetSessionLog { project, card, n })];
                    }
                    _ if n == 0 => {
                        // The shell log has no list behind it.
                        self.dialog = None;
                        return vec![];
                    }
                    _ => {
                        // Back to the list, on this session.
                        let index = self.card_sessions(&card).iter().position(|s| s.n == n).unwrap_or(0);
                        self.dialog = Some(Dialog::Sessions { card, index });
                        return vec![];
                    }
                };
                self.dialog = Some(Dialog::SessionLog { card, n, title, text, scroll });
            }
            _ => {}
        }
        vec![]
    }

    /// A session's output arrived: shown from its end, where the agent finished.
    pub(super) fn on_session_log(&mut self, card: CardId, n: u32, text: Result<String, String>) {
        if let Some(Dialog::SessionLog { card: c, n: m, text: shown, scroll, .. }) = &mut self.dialog {
            if *c == card && *m == n {
                let lines = text.as_ref().map(|t| t.lines().count() as u16).unwrap_or(0);
                *scroll = if shown.is_none() { lines.saturating_sub(30) } else { (*scroll).min(lines) };
                *shown = Some(text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use tasktrail_core::model::{AgentRole, AgentStatus, CardMeta, Provider, SessionRecord};
    use tasktrail_proto::DaemonMsg;

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    fn app_with_card(f: impl FnOnce(&mut CardMeta)) -> (App, CardId) {
        let (mut app, p) = open_app(&["a"]);
        let mut card = p.cards.values().next().unwrap().clone();
        f(&mut card);
        let id = card.id.clone();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card });
        (app, id)
    }

    fn run(n: u32, role: AgentRole) -> SessionRecord {
        SessionRecord {
            n,
            guest: None,
            role,
            provider: Provider::Claude,
            model: "opus".into(),
            session_id: format!("id{n}"),
            started_at: 1,
            ended_at: Some(2),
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

    #[test]
    fn the_shell_log_opens_as_session_zero_and_closes_on_any_key() {
        let (mut app, card) = app_with_card(|_| {});
        let effects = app.open_shell_log(card.clone());
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetSessionLog { n: 0, .. }]), "{effects:?}");
        app.on_session_log(card, 0, Ok("2026-12-14 21:00:00 UTC  $ git status
".into()));
        assert!(matches!(&app.dialog, Some(Dialog::SessionLog { n: 0, text: Some(Ok(_)), .. })));
        app.on_key_card_history(Key::plain(KeyCode::Esc));
        assert!(app.dialog.is_none());
    }

    #[test]
    fn lists_sessions_newest_first_and_opens_or_resumes_one() {
        let (mut app, card) = app_with_card(|c| c.sessions = vec![run(1, AgentRole::Planner), run(2, AgentRole::Worker)]);
        app.open_sessions(card.clone());
        assert!(matches!(&app.dialog, Some(Dialog::Sessions { index: 0, .. })));
        assert_eq!(app.card_sessions(&card)[0].n, 2);
        let effects = app.on_key_card_history(Key::plain(KeyCode::Enter));
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetSessionLog { n: 2, .. }]), "{effects:?}");
        app.on_session_log(card.clone(), 2, Ok("a\nb\n".into()));
        assert!(matches!(&app.dialog, Some(Dialog::SessionLog { text: Some(Ok(_)), .. })));
        app.on_key_card_history(Key::plain(KeyCode::Esc));
        app.on_key_card_history(Key::plain(KeyCode::Down));
        let effects = app.on_key_card_history(Key::plain(KeyCode::Char('c')));
        assert!(matches!(sent(&effects)[..], [ClientMsg::ResumeSession { n: 1, .. }]), "{effects:?}");
        assert!(app.dialog.is_none());
    }
}

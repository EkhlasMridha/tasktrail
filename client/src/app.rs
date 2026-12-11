//! Front-end state and behavior for build step 1: a list of agent sessions and the live
//! window of one of them. Boards and cards replace the list in step 2.
//!
//! The front end feeds in daemon messages, keys and its window size, draws what is here,
//! and sends the returned messages. All decisions live here, so a GPUI app behaves the same.

use tasktrail_proto::{ClientMsg, DaemonMsg, SessionId, SessionInfo};

use crate::keys::{terminal_bytes, Key, KeyCode};
use crate::term::TermView;

/// What the front end should do after an input.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Send(ClientMsg),
    Quit,
}

/// What a new session runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NewSession {
    Claude,
    /// The user's shell, for trying the terminal without starting Claude.
    Shell,
}

#[derive(Debug, Default)]
pub struct App {
    pub sessions: Vec<SessionInfo>,
    pub selected: usize,
    /// The session whose live window is open, if any.
    pub attached: Option<SessionId>,
    pub term: TermView,
    /// One line of feedback for the status bar.
    pub message: Option<String>,
    pub daemon_pid: Option<u32>,
    /// Size the front end can give the live window: (cols, rows).
    term_area: (u16, u16),
    /// Session to open as soon as the session list arrives (`tasktrail open <link>`).
    pending_open: Option<SessionId>,
    pub cwd: Option<String>,
}

impl App {
    pub fn new(cwd: Option<String>, open: Option<SessionId>) -> Self {
        App { cwd, pending_open: open, ..App::default() }
    }

    /// Messages to send right after connecting.
    pub fn on_connect(&self) -> Vec<Effect> {
        vec![Effect::Send(ClientMsg::ListSessions)]
    }

    pub fn selected_session(&self) -> Option<&SessionInfo> {
        self.sessions.get(self.selected)
    }

    pub fn attached_info(&self) -> Option<&SessionInfo> {
        let id = self.attached.as_ref()?;
        self.sessions.iter().find(|s| &s.id == id)
    }

    /// Applies a daemon message. Returns what to send in reply and whether the screen
    /// changed (the front end redraws only then).
    pub fn on_daemon(&mut self, msg: DaemonMsg) -> (Vec<Effect>, bool) {
        let mut effects = Vec::new();
        match msg {
            DaemonMsg::Welcome { pid, .. } => self.daemon_pid = Some(pid),
            DaemonMsg::Sessions { list } => {
                self.sessions = list;
                self.clamp_selection();
                if let Some(id) = self.pending_open.take() {
                    effects.extend(self.open(id));
                }
            }
            DaemonMsg::SessionStarted { info } => {
                let id = info.id.clone();
                self.upsert(info);
                // A session this front end just asked for: open it.
                effects.extend(self.open(id));
            }
            DaemonMsg::SessionChanged { info } => self.upsert(info),
            DaemonMsg::SessionGone { session } => {
                self.sessions.retain(|s| s.id != session);
                self.clamp_selection();
                if self.attached.as_ref() == Some(&session) {
                    self.attached = None;
                }
            }
            DaemonMsg::TermGrid { session, cols, rows, lines, cursor } => {
                if self.attached.as_ref() != Some(&session) {
                    return (effects, false);
                }
                self.term.set_full(cols, rows, lines, cursor);
            }
            DaemonMsg::TermRows { session, rows, cursor } => {
                if self.attached.as_ref() != Some(&session) {
                    return (effects, false);
                }
                self.term.apply_rows(rows, cursor);
            }
            DaemonMsg::OpenSession { session } => effects.extend(self.open(session)),
            DaemonMsg::Error { message } => self.message = Some(message),
            DaemonMsg::Pong { .. } | DaemonMsg::Status(_) => return (effects, false),
        }
        (effects, true)
    }

    pub fn on_key(&mut self, key: Key) -> Vec<Effect> {
        if self.attached.is_some() {
            return self.on_key_attached(key);
        }
        self.message = None;
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => vec![Effect::Quit],
            KeyCode::Up | KeyCode::Char('k') => {
                self.selected = self.selected.saturating_sub(1);
                vec![]
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.selected + 1 < self.sessions.len() {
                    self.selected += 1;
                }
                vec![]
            }
            KeyCode::Enter => match self.selected_session() {
                Some(s) => {
                    let id = s.id.clone();
                    self.open(id)
                }
                None => vec![],
            },
            KeyCode::Char('n') => self.start(NewSession::Claude),
            KeyCode::Char('t') => self.start(NewSession::Shell),
            KeyCode::Char('x') => match self.selected_session() {
                Some(s) => vec![Effect::Send(ClientMsg::KillSession { session: s.id.clone() })],
                None => vec![],
            },
            _ => vec![],
        }
    }

    fn on_key_attached(&mut self, key: Key) -> Vec<Effect> {
        let id = self.attached.clone().expect("checked by caller");
        if key.is_leave_terminal() {
            return self.close();
        }
        match terminal_bytes(&key, false) {
            Some(data) => vec![Effect::Send(ClientMsg::TermInput { session: id, data })],
            None => vec![],
        }
    }

    /// Pasted text goes straight to the attached session.
    pub fn on_paste(&mut self, text: String) -> Vec<Effect> {
        match &self.attached {
            Some(id) => vec![Effect::Send(ClientMsg::TermInput { session: id.clone(), data: text })],
            None => vec![],
        }
    }

    /// The front end tells how much room the live window has. Sends a resize when it
    /// changed and a session is open.
    pub fn set_term_area(&mut self, cols: u16, rows: u16) -> Vec<Effect> {
        if self.term_area == (cols, rows) {
            return vec![];
        }
        self.term_area = (cols, rows);
        match &self.attached {
            Some(id) => vec![Effect::Send(ClientMsg::TermResize { session: id.clone(), cols, rows })],
            None => vec![],
        }
    }

    pub fn open(&mut self, id: SessionId) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.attached.as_ref() == Some(&id) {
            return effects;
        }
        if let Some(old) = self.attached.take() {
            effects.push(Effect::Send(ClientMsg::Detach { session: old }));
        }
        if let Some(i) = self.sessions.iter().position(|s| s.id == id) {
            self.selected = i;
        }
        self.term = TermView::default();
        self.attached = Some(id.clone());
        let (cols, rows) = self.term_area;
        if cols > 0 && rows > 0 {
            effects.push(Effect::Send(ClientMsg::TermResize { session: id.clone(), cols, rows }));
        }
        effects.push(Effect::Send(ClientMsg::Attach { session: id.clone() }));
        effects.push(Effect::Send(ClientMsg::Focus { session: Some(id) }));
        effects
    }

    fn close(&mut self) -> Vec<Effect> {
        let Some(id) = self.attached.take() else { return vec![] };
        self.term = TermView::default();
        vec![
            Effect::Send(ClientMsg::Detach { session: id }),
            Effect::Send(ClientMsg::Focus { session: None }),
        ]
    }

    fn start(&mut self, kind: NewSession) -> Vec<Effect> {
        let (cols, rows) = self.term_area;
        let (cmd, title) = match kind {
            NewSession::Claude => (None, "Claude".to_string()),
            NewSession::Shell => (Some(vec![default_shell()]), "Shell".to_string()),
        };
        let n = self.sessions.len() + 1;
        vec![Effect::Send(ClientMsg::StartSession {
            cmd,
            cwd: self.cwd.clone(),
            title: format!("{title} {n}"),
            cols: cols.max(20),
            rows: rows.max(5),
        })]
    }

    fn upsert(&mut self, info: SessionInfo) {
        match self.sessions.iter_mut().find(|s| s.id == info.id) {
            Some(s) => *s = info,
            None => self.sessions.push(info),
        }
    }

    fn clamp_selection(&mut self) {
        if self.selected >= self.sessions.len() {
            self.selected = self.sessions.len().saturating_sub(1);
        }
    }
}

fn default_shell() -> String {
    if cfg!(windows) {
        std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".into())
    } else {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into())
    }
}

/// `tasktrail://session/<id>` → the session id.
pub fn parse_link(link: &str) -> Option<SessionId> {
    let rest = link.strip_prefix("tasktrail://")?;
    let id = rest.strip_prefix("session/")?.trim_end_matches('/');
    (!id.is_empty()).then(|| id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_proto::AgentStatus;

    fn info(id: &str) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            title: id.into(),
            status: AgentStatus::Working,
            last_event: None,
            claude_session_id: None,
        }
    }

    #[test]
    fn opening_a_session_detaches_the_old_one() {
        let mut app = App::new(None, None);
        app.set_term_area(80, 24);
        app.on_daemon(DaemonMsg::Sessions { list: vec![info("s1"), info("s2")] });
        app.open("s1".into());
        let effects = app.open("s2".into());
        assert_eq!(effects[0], Effect::Send(ClientMsg::Detach { session: "s1".into() }));
        assert!(effects.contains(&Effect::Send(ClientMsg::Attach { session: "s2".into() })));
        assert_eq!(app.selected, 1);
    }

    #[test]
    fn keys_go_to_the_session_until_ctrl_bracket() {
        let mut app = App::new(None, None);
        app.on_daemon(DaemonMsg::Sessions { list: vec![info("s1")] });
        app.open("s1".into());
        let e = app.on_key(Key::plain(KeyCode::Char('q')));
        assert_eq!(e, vec![Effect::Send(ClientMsg::TermInput { session: "s1".into(), data: "q".into() })]);
        app.on_key(Key::ctrl(']'));
        assert!(app.attached.is_none());
        assert_eq!(app.on_key(Key::plain(KeyCode::Char('q'))), vec![Effect::Quit]);
    }

    #[test]
    fn link_opens_after_the_list_arrives() {
        let mut app = App::new(None, parse_link("tasktrail://session/s2"));
        let (effects, _) = app.on_daemon(DaemonMsg::Sessions { list: vec![info("s1"), info("s2")] });
        assert!(effects.contains(&Effect::Send(ClientMsg::Attach { session: "s2".into() })));
        assert_eq!(parse_link("https://x"), None);
    }
}

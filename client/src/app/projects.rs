//! Switching projects in one window (`P`): the registered projects with their running
//! sessions; picking one closes the open project and opens that one. The session list
//! (`a`) shows only the open project's sessions.

use tasktrail_proto::{ClientMsg, ProjectEntry, SessionInfo};

use super::{App, Dialog, Effect, ProjectStatus, Screen};
use crate::keys::{Key, KeyCode};

impl App {
    /// The sessions that belong to the open project (all of them when none is open).
    pub fn project_sessions(&self) -> Vec<&SessionInfo> {
        let open = self.project_id();
        self.sessions.iter().filter(|s| open.is_none() || s.project == open).collect()
    }

    /// `P`: the project switcher; the list comes from the daemon.
    pub(super) fn open_projects(&mut self) -> Vec<Effect> {
        self.dialog = Some(Dialog::Projects { list: None, index: 0 });
        vec![Effect::Send(ClientMsg::ListProjects)]
    }

    /// The list arrived: the open project is selected.
    pub(super) fn on_projects(&mut self, list: Vec<ProjectEntry>) {
        let open = self.project_id();
        if let Some(Dialog::Projects { list: slot, index }) = &mut self.dialog {
            *index = list.iter().position(|p| Some(&p.id) == open.as_ref()).unwrap_or(0);
            *slot = Some(list);
        }
    }

    pub(super) fn on_key_projects(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::Projects { list, index }) = &mut self.dialog else { return vec![] };
        let len = list.as_ref().map_or(0, Vec::len);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('P') => self.dialog = None,
            KeyCode::Up | KeyCode::Char('k') => *index = index.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => *index = (*index + 1).min(len.saturating_sub(1)),
            KeyCode::Home | KeyCode::Char('g') => *index = 0,
            KeyCode::End | KeyCode::Char('G') => *index = len.saturating_sub(1),
            KeyCode::Char(c @ '1'..='9') => {
                let i = c as usize - '1' as usize;
                if i < len {
                    *index = i;
                    return self.pick_project();
                }
            }
            KeyCode::Enter => return self.pick_project(),
            _ => {}
        }
        vec![]
    }

    fn pick_project(&mut self) -> Vec<Effect> {
        let Some(Dialog::Projects { list: Some(list), index }) = &self.dialog else { return vec![] };
        let Some(entry) = list.get(*index).cloned() else { return vec![] };
        if !entry.exists {
            self.message = Some(format!("{} isn't there any more: {}", entry.name, entry.repo_path));
            return vec![];
        }
        self.dialog = None;
        self.switch_project(entry)
    }

    /// Leaves the open project and opens `entry` in this window: what belonged to the
    /// old board goes; settings, sessions and the daemon connection stay.
    pub(super) fn switch_project(&mut self, entry: ProjectEntry) -> Vec<Effect> {
        let current = self.project_id();
        if current.as_deref() == Some(entry.id.as_str()) {
            return vec![];
        }
        let mut out = Vec::new();
        if let Some(project) = current {
            out.push(Effect::Send(ClientMsg::CloseProject { project }));
        }
        self.path = Some(entry.repo_path.clone());
        self.project = ProjectStatus::Loading;
        if !matches!(self.screen, Screen::Sessions | Screen::Settings) {
            self.screen = Screen::Board;
        }
        self.card = None;
        self.col = 0;
        self.rows.clear();
        self.focus = None;
        self.filter = Default::default();
        self.filtering = false;
        self.moving = None;
        self.drag = None;
        self.setting_up = None;
        self.quick_form = None;
        self.busy.clear();
        self.making.clear();
        self.fetching.clear();
        self.resolver = None;
        self.status_rules = None;
        self.selected = 0;
        self.message = Some(format!("Opening {}…", entry.name));
        out.push(Effect::Send(ClientMsg::OpenProject { path: entry.repo_path }));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use tasktrail_proto::{AgentStatus, DaemonMsg};

    fn entry(id: &str, name: &str) -> ProjectEntry {
        ProjectEntry { id: id.into(), name: name.into(), repo_path: format!("D:/{name}"), exists: true, running: 0, waiting: 0 }
    }

    fn session(id: &str, project: Option<&str>) -> SessionInfo {
        SessionInfo {
            id: id.into(),
            title: id.into(),
            status: AgentStatus::Working,
            last_event: None,
            agent_session_id: None,
            provider: None,
            card: None,
            role: None,
            project: project.map(String::from),
        }
    }

    #[test]
    fn the_session_list_shows_the_open_projects_sessions() {
        let (mut app, _) = open_app(&["a"]);
        app.on_daemon(DaemonMsg::Sessions { list: vec![session("s1", Some("p")), session("s2", Some("other")), session("s3", None)] });
        let ids: Vec<&str> = app.project_sessions().iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, ["s1"]);
        app.screen = Screen::Sessions;
        app.on_key(Key::plain(KeyCode::Down));
        assert_eq!(app.selected_session().map(|s| s.id.as_str()), Some("s1"), "only one to choose from");
    }

    #[test]
    fn switching_projects_closes_the_old_and_opens_the_new() {
        let (mut app, _) = open_app(&["a"]);
        let effects = app.on_key(Key::plain(KeyCode::Char('P')));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::ListProjects)]), "{effects:?}");
        app.on_daemon(DaemonMsg::Projects { list: vec![entry("other", "inventory"), entry("p", "repo")] });
        let Some(Dialog::Projects { index, .. }) = &app.dialog else { panic!() };
        assert_eq!(*index, 1, "the open project is selected");
        app.on_key(Key::plain(KeyCode::Up));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        let sent: Vec<&ClientMsg> = effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect();
        assert!(matches!(sent[..], [ClientMsg::CloseProject { project }, ClientMsg::OpenProject { path }] if project == "p" && path == "D:/inventory"), "{sent:?}");
        assert!(matches!(app.project, ProjectStatus::Loading) && app.dialog.is_none());
        assert_eq!(app.path.as_deref(), Some("D:/inventory"));
    }

    #[test]
    fn picking_the_open_project_does_nothing() {
        let (mut app, _) = open_app(&["a"]);
        app.on_key(Key::plain(KeyCode::Char('P')));
        app.on_daemon(DaemonMsg::Projects { list: vec![entry("p", "repo")] });
        assert!(app.on_key(Key::plain(KeyCode::Enter)).is_empty());
        assert!(matches!(app.project, ProjectStatus::Open(_)));
    }
}

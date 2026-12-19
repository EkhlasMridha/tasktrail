//! Build step 10 in the client: opening a card's branch in other repos of the linked group
//! (`A` on a card) and cleaning up a finished card (`D`).

use tasktrail_proto::{CardId, ClientMsg, DaemonMsg};

use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode};

/// One project of the group in the "also open in" dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlsoOption {
    pub name: String,
    pub path: String,
    pub ticked: bool,
    /// The card is already open there.
    pub open: bool,
}

impl App {
    /// `A` on a card: the other projects of this repo's linked group.
    pub(super) fn open_also(&mut self, card: CardId) -> Vec<Effect> {
        let Some(m) = self.model() else { return vec![] };
        let Some(c) = m.cards.get(&card) else { return vec![] };
        if c.workspace.is_none() {
            self.message = Some(format!("{card} has no workspace yet: w picks its branch first"));
            return vec![];
        }
        let Some(config) = &self.config else {
            self.message = Some("Reading the linked groups… press A again".into());
            return vec![Effect::Send(ClientMsg::GetConfig)];
        };
        let Some((group, me)) = config.groups.find(m.meta.origin.as_deref(), &m.meta.repo_path) else {
            self.message = Some("This repo isn't in a linked group (s → settings → groups)".into());
            return vec![];
        };
        let g = config.groups.get(&group).expect("found");
        let options: Vec<AlsoOption> = g
            .repos
            .iter()
            .filter(|(n, _)| **n != me)
            .map(|(n, r)| AlsoOption {
                name: n.clone(),
                path: r.paths.first().cloned().unwrap_or_default(),
                ticked: false,
                open: c.linked.iter().any(|l| l.project == *n),
            })
            .collect();
        if options.is_empty() {
            self.message = Some(format!("{group} has no other projects"));
            return vec![];
        }
        self.dialog = Some(Dialog::AlsoOpen { card, group, options, index: 0 });
        vec![]
    }

    /// `D` on a card: ask the daemon what cleaning up would do.
    pub(super) fn ask_clean_up(&mut self, card: CardId) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        if self.model().and_then(|m| m.cards.get(&card)).is_some_and(|c| c.workspace.is_none()) {
            self.message = Some(format!("{card} has no workspace to clean up"));
            return vec![];
        }
        self.message = Some(format!("{card}: checking what can be cleaned up…"));
        vec![Effect::Send(ClientMsg::CleanUpCard { project, card, confirm: false })]
    }

    pub(super) fn on_linked_daemon(&mut self, msg: DaemonMsg) {
        if let DaemonMsg::CleanupPlan { project, card, steps, blocked } = msg {
            if self.project_id().as_deref() == Some(project.as_str()) {
                self.message = None;
                self.dialog = Some(Dialog::Cleanup { card, steps, blocked });
            }
        }
    }

    pub(super) fn on_key_linked_dialog(&mut self, key: Key) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        match self.dialog.as_mut() {
            Some(Dialog::AlsoOpen { card, options, index, .. }) => match key.code {
                KeyCode::Esc => self.dialog = None,
                KeyCode::Up => *index = index.saturating_sub(1),
                KeyCode::Down => *index = (*index + 1).min(options.len().saturating_sub(1)),
                KeyCode::Char(' ') => {
                    if let Some(o) = options.get_mut(*index).filter(|o| !o.open) {
                        o.ticked = !o.ticked;
                    }
                }
                KeyCode::Enter => {
                    let repos: Vec<String> = options.iter().filter(|o| o.ticked).map(|o| o.name.clone()).collect();
                    if repos.is_empty() {
                        self.message = Some("Space ticks the projects to open it in".into());
                        return vec![];
                    }
                    let card = card.clone();
                    self.dialog = None;
                    self.message = Some(format!("{card}: opening its branch in {}…", repos.join(", ")));
                    return vec![Effect::Send(ClientMsg::OpenAlso { project, card, repos })];
                }
                _ => {}
            },
            Some(Dialog::Cleanup { card, blocked, .. }) => match key.code {
                KeyCode::Char('y') | KeyCode::Enter if blocked.is_empty() => {
                    let card = card.clone();
                    self.dialog = None;
                    self.message = Some(format!("{card}: cleaning up…"));
                    return vec![Effect::Send(ClientMsg::CleanUpCard { project, card, confirm: true })];
                }
                KeyCode::Char('y') | KeyCode::Enter => {}
                _ => self.dialog = None,
            },
            _ => {}
        }
        vec![]
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use crate::settings::ConfigView;
    use tasktrail_proto::{Group, GroupRepo, Groups, Workspace, WorkspaceOrigin};

    fn with_workspace() -> (App, CardId) {
        let (mut app, mut p) = open_app(&["a"]);
        let id = p.boards[0].card_ids[0].clone();
        let ws = Workspace {
            branch: "feature/x".into(),
            worktree: "/r.x".into(),
            origin: WorkspaceOrigin::Existing,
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
        let card = p.set_workspace(&id, Some(ws), 1).unwrap();
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card });
        app.card = Some(super::super::CardView { id: id.clone(), ..Default::default() });
        app.screen = super::super::Screen::Card;
        (app, id)
    }

    #[test]
    fn opens_the_branch_in_other_group_projects() {
        let (mut app, _) = with_workspace();
        let effects = app.on_key(Key::plain(KeyCode::Char('A')));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::GetConfig)]));
        let mut g = Group::default();
        g.repos.insert("app".into(), GroupRepo { paths: vec!["/r".into()], ..Default::default() });
        g.repos.insert("inventory".into(), GroupRepo { paths: vec!["/inv".into()], ..Default::default() });
        g.repos.insert("api".into(), GroupRepo { paths: vec!["/api".into()], ..Default::default() });
        let mut groups = Groups::default();
        groups.insert("fin".into(), g);
        app.config = Some(ConfigView { settings: Default::default(), groups });
        app.on_key(Key::plain(KeyCode::Char('A')));
        let Some(Dialog::AlsoOpen { options, .. }) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert_eq!(options.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(), ["inventory", "api"]);
        assert!(app.on_key(Key::plain(KeyCode::Enter)).is_empty(), "nothing ticked");
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Char(' ')));
        let effects = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::OpenAlso { repos, .. })] if repos == &["api".to_string()]), "{effects:?}");
    }

    #[test]
    fn cleanup_asks_then_confirms() {
        let (mut app, id) = with_workspace();
        let effects = app.on_key(Key::plain(KeyCode::Char('D')));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::CleanUpCard { confirm: false, .. })]));
        app.on_daemon(DaemonMsg::CleanupPlan { project: "p".into(), card: id.clone(), steps: vec!["remove".into()], blocked: vec!["dirty".into()] });
        assert!(app.on_key(Key::plain(KeyCode::Char('y'))).is_empty(), "blocked: nothing to confirm");
        app.on_daemon(DaemonMsg::CleanupPlan { project: "p".into(), card: id, steps: vec!["remove".into()], blocked: vec![] });
        let effects = app.on_key(Key::plain(KeyCode::Char('y')));
        assert!(matches!(&effects[..], [Effect::Send(ClientMsg::CleanUpCard { confirm: true, .. })]));
    }
}

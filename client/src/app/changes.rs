//! Looking at the changes an agent proposes for cards (PLAN.md, 45.6): the list, with the
//! selected one in full; apply the ticked ones, edit, drop, or send the list back.

use std::collections::HashSet;

use tasktrail_proto::{CardId, Change, ClientMsg};

use super::{App, Dialog, Effect, Key, KeyCode};
use crate::text::{TextArea, TextInput};

/// Editing a proposed card or story.
#[derive(Debug, Clone)]
pub struct ChangeEdit {
    pub id: u32,
    /// `None`: the change leaves the title as it is.
    pub title: Option<TextInput>,
    pub story: Option<TextArea>,
    pub on_story: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ChangesForm {
    pub card: CardId,
    /// `None` until it is read. In the order it is applied.
    pub list: Option<Vec<Change>>,
    pub index: usize,
    /// Not ticked: they stay on the list.
    pub off: HashSet<u32>,
    /// First line shown of the selected one.
    pub scroll: usize,
    pub edit: Option<ChangeEdit>,
    /// The comment to send the list back with.
    pub comment: Option<TextInput>,
    /// `d` or `D` was pressed: y drops these (empty: none asked).
    pub dropping: Vec<u32>,
    /// The ticked ones are being applied.
    pub applying: bool,
}

impl ChangesForm {
    pub fn selected(&self) -> Option<&Change> {
        self.list.as_ref()?.get(self.index)
    }

    pub fn ticked(&self) -> Vec<u32> {
        self.list.iter().flatten().map(|c| c.id).filter(|id| !self.off.contains(id)).collect()
    }
}

/// A change's title and story, where it has them.
pub fn words(c: &Change) -> (Option<&str>, Option<&str>) {
    match &c.msg {
        ClientMsg::CreateCard { title, story, .. } => (Some(title), Some(story)),
        ClientMsg::UpdateCard { title, story, .. } => (title.as_deref(), story.as_deref()),
        _ => (None, None),
    }
}

impl App {
    /// How many changes wait on the card.
    pub fn changes_on(&self, card: &str) -> u32 {
        self.model().and_then(|m| m.cards.get(card)).map_or(0, |c| c.changes)
    }

    pub(super) fn open_changes(&mut self, card: CardId) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        self.dialog = Some(Dialog::Changes(Box::new(ChangesForm { card: card.clone(), ..Default::default() })));
        vec![Effect::Send(ClientMsg::GetChanges { project, card })]
    }

    /// The daemon's list. The user's own order and ticks stay; new ones come last.
    pub(super) fn on_changes(&mut self, card: CardId, list: Vec<Change>) {
        let Some(Dialog::Changes(f)) = &mut self.dialog else { return };
        if f.card != card {
            return;
        }
        if list.is_empty() {
            self.dialog = None;
            return;
        }
        let order: Vec<u32> = f.list.iter().flatten().map(|c| c.id).collect();
        let at = f.selected().map(|c| c.id);
        let mut list = list;
        list.sort_by_key(|c| order.iter().position(|o| *o == c.id).unwrap_or(usize::MAX));
        f.index = list.iter().position(|c| Some(c.id) == at).unwrap_or(f.index.min(list.len() - 1));
        f.list = Some(list);
        f.applying = false;
    }

    /// The open list has more, or less, than what is shown: read again.
    pub(super) fn refresh_changes(&self, card: &str) -> Vec<Effect> {
        let Some(Dialog::Changes(f)) = &self.dialog else { return vec![] };
        let shown = f.list.as_ref().map(|l| l.len() as u32);
        if f.card != card || f.applying || shown.is_none() || shown == Some(self.changes_on(card)) {
            return vec![];
        }
        let Some(project) = self.project_id() else { return vec![] };
        vec![Effect::Send(ClientMsg::GetChanges { project, card: card.to_string() })]
    }

    pub(super) fn on_key_changes(&mut self, key: Key) -> Vec<Effect> {
        let project = self.project_id();
        let (cols, rows) = self.term_area;
        let Some(Dialog::Changes(f)) = &mut self.dialog else { return vec![] };
        let Some(project) = project else { return vec![] };
        if f.edit.is_some() {
            return self.on_key_change_edit(key, project);
        }
        if let Some(comment) = &mut f.comment {
            match key.code {
                KeyCode::Esc => f.comment = None,
                KeyCode::Enter if comment.text().trim().is_empty() => self.message = Some("Say what should be different.".into()),
                KeyCode::Enter => {
                    let msg = ClientMsg::SendBackChanges { project, card: f.card.clone(), comment: comment.text().trim().to_string(), cols, rows };
                    self.dialog = None;
                    return vec![Effect::Send(msg)];
                }
                _ => {
                    comment.on_key(&key);
                }
            }
            return vec![];
        }
        let ids = std::mem::take(&mut f.dropping);
        if !ids.is_empty() {
            return match key.code {
                KeyCode::Char('y') => vec![Effect::Send(ClientMsg::DropChanges { project, card: f.card.clone(), ids })],
                _ => vec![],
            };
        }
        let len = f.list.as_ref().map_or(0, Vec::len);
        let step = |f: &mut ChangesForm, down: bool| {
            f.scroll = 0;
            f.index = if down { (f.index + 1).min(len.saturating_sub(1)) } else { f.index.saturating_sub(1) };
        };
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.dialog = None,
            _ if len == 0 || f.applying => {}
            KeyCode::Up | KeyCode::Down | KeyCode::Char('K' | 'J') if key.mods.shift || matches!(key.code, KeyCode::Char(_)) => {
                let down = matches!(key.code, KeyCode::Down | KeyCode::Char('J'));
                let from = f.index;
                step(f, down);
                if let Some(l) = &mut f.list {
                    l.swap(from, f.index);
                }
            }
            KeyCode::Up | KeyCode::Char('k') => step(f, false),
            KeyCode::Down | KeyCode::Char('j') => step(f, true),
            KeyCode::PageUp => f.scroll = f.scroll.saturating_sub(5),
            KeyCode::PageDown => f.scroll += 5,
            KeyCode::Char(' ') => {
                if let Some(id) = f.selected().map(|c| c.id) {
                    if !f.off.remove(&id) {
                        f.off.insert(id);
                    }
                }
            }
            KeyCode::Char('a') => {
                let all: Vec<u32> = f.list.iter().flatten().map(|c| c.id).collect();
                f.off = if f.off.is_empty() { all.into_iter().collect() } else { HashSet::new() };
            }
            KeyCode::Char('d') => f.dropping = f.selected().map(|c| c.id).into_iter().collect(),
            KeyCode::Char('D') => f.dropping = f.list.iter().flatten().map(|c| c.id).collect(),
            KeyCode::Char('r') => f.comment = Some(TextInput::default()),
            KeyCode::Char('e') => {
                let Some(c) = f.selected() else { return vec![] };
                let (title, story) = words(c);
                if title.is_none() && story.is_none() {
                    self.message = Some("Only a card's title and story can be edited: d drops this one, r sends the list back.".into());
                    return vec![];
                }
                let edit = ChangeEdit { id: c.id, title: title.map(TextInput::new), story: story.map(TextArea::new), on_story: title.is_none() };
                f.edit = Some(edit);
            }
            KeyCode::Enter => {
                let ids = f.ticked();
                if ids.is_empty() {
                    self.message = Some("Nothing is ticked: Space ticks one, a all.".into());
                    return vec![];
                }
                f.applying = true;
                return vec![Effect::Send(ClientMsg::ApplyChanges { project, card: f.card.clone(), ids })];
            }
            _ => {}
        }
        vec![]
    }

    fn on_key_change_edit(&mut self, key: Key, project: String) -> Vec<Effect> {
        let Some(Dialog::Changes(f)) = &mut self.dialog else { return vec![] };
        let card = f.card.clone();
        let Some(e) = &mut f.edit else { return vec![] };
        let save = key.mods.ctrl && key.code == KeyCode::Char('s') || !e.on_story && key.code == KeyCode::Enter;
        match key.code {
            KeyCode::Esc => f.edit = None,
            _ if save => {
                let title = e.title.as_ref().map(|t| t.text().trim().to_string());
                if title.as_deref() == Some("") {
                    self.message = Some("A task needs a title.".into());
                    return vec![];
                }
                let msg = ClientMsg::EditChange { project, card, id: e.id, title, story: e.story.as_ref().map(|s| s.text()) };
                f.edit = None;
                return vec![Effect::Send(msg)];
            }
            KeyCode::Tab | KeyCode::BackTab if e.title.is_some() && e.story.is_some() => e.on_story = !e.on_story,
            _ => match (&mut e.title, &mut e.story) {
                (_, Some(story)) if e.on_story => {
                    story.on_key(&key);
                }
                (Some(title), _) => {
                    title.on_key(&key);
                }
                _ => {}
            },
        }
        vec![]
    }

    pub(super) fn paste_changes(&mut self, text: &str) {
        let Some(Dialog::Changes(f)) = &mut self.dialog else { return };
        let line = text.replace(['\r', '\n'], " ");
        match (&mut f.edit, &mut f.comment) {
            (Some(ChangeEdit { story: Some(s), on_story: true, .. }), _) => s.insert_str(text),
            (Some(ChangeEdit { title: Some(t), .. }), _) => t.insert_str(&line),
            (None, Some(c)) => c.insert_str(&line),
            _ => {}
        }
    }

    pub(super) fn changes_hint(f: &ChangesForm) -> &'static str {
        match f {
            ChangesForm { edit: Some(e), .. } if e.on_story => "Ctrl+S save · Tab title · Esc cancel",
            ChangesForm { edit: Some(_), .. } => "Enter save · Tab story · Esc cancel",
            ChangesForm { comment: Some(_), .. } => "say what should be different · Enter send it back · Esc cancel",
            ChangesForm { dropping, .. } if !dropping.is_empty() => "y drop · any other key keeps",
            ChangesForm { applying: true, .. } => "applying…",
            _ => "Enter apply the ticked · Space tick · a all or none · e edit · Shift+↑↓ order · d drop (D all) · r send back · PgUp PgDn scroll · Esc later",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::open_app_with_todo;
    use crate::keys::Mods;
    use tasktrail_proto::DaemonMsg;

    fn press(app: &mut App, code: KeyCode) -> Vec<ClientMsg> {
        app.on_key(Key::plain(code)).into_iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    fn new_card(id: u32, title: &str) -> Change {
        let msg = ClientMsg::CreateCard { project: "p".into(), title: title.into(), story: "s".into(), request: None, id: None };
        Change { id, from: "Splitter".into(), name: Some(format!("new-{id}")), text: format!("New card: {title}"), msg, base: None, problem: None }
    }

    /// The app with a card on which `n` changes wait, their list open.
    fn open(n: u32) -> (App, CardId) {
        let (mut app, mut p) = open_app_with_todo(&["a"]);
        let id = app.selected_card().unwrap();
        let mut card = p.cards.remove(&id).unwrap();
        card.changes = n;
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card });
        assert!(matches!(&press(&mut app, KeyCode::Char('@'))[..], [ClientMsg::GetChanges { .. }]));
        let list = (1..=n).map(|i| new_card(i, &format!("part {i}"))).collect();
        app.on_daemon(DaemonMsg::Changes { project: "p".into(), card: id.clone(), list });
        (app, id)
    }

    fn form(app: &App) -> &ChangesForm {
        let Some(Dialog::Changes(f)) = &app.dialog else { panic!("{:?}", app.dialog) };
        f
    }

    #[test]
    fn the_ticked_ones_are_applied_in_the_users_order() {
        let (mut app, id) = open(3);
        // The second one stays; the third goes first.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::Down);
        let up = Key { code: KeyCode::Up, mods: Mods { shift: true, ..Default::default() } };
        app.on_key(up);
        app.on_key(up);
        assert_eq!(form(&app).index, 0);
        let sent = press(&mut app, KeyCode::Enter);
        assert!(matches!(&sent[..], [ClientMsg::ApplyChanges { card, ids, .. }] if *card == id && *ids == [3, 1]), "{sent:?}");
        // What is left stays on screen; an empty list closes the window.
        app.on_daemon(DaemonMsg::Changes { project: "p".into(), card: id.clone(), list: vec![new_card(2, "part 2")] });
        assert_eq!(form(&app).list.as_ref().unwrap().len(), 1);
        app.on_daemon(DaemonMsg::Changes { project: "p".into(), card: id, list: vec![] });
        assert!(app.dialog.is_none());
    }

    #[test]
    fn one_is_edited_dropped_or_the_list_sent_back() {
        let (mut app, _) = open(2);
        press(&mut app, KeyCode::Char('e'));
        press(&mut app, KeyCode::Char('!'));
        let sent = press(&mut app, KeyCode::Enter);
        assert!(matches!(&sent[..], [ClientMsg::EditChange { id: 1, title: Some(t), .. }] if t == "part 1!"), "{sent:?}");
        press(&mut app, KeyCode::Char('d'));
        assert!(press(&mut app, KeyCode::Char('n')).is_empty(), "kept");
        press(&mut app, KeyCode::Char('d'));
        assert!(matches!(&press(&mut app, KeyCode::Char('y'))[..], [ClientMsg::DropChanges { ids, .. }] if *ids == [1]));
        press(&mut app, KeyCode::Char('D'));
        assert!(matches!(&press(&mut app, KeyCode::Char('y'))[..], [ClientMsg::DropChanges { ids, .. }] if *ids == [1, 2]));
        press(&mut app, KeyCode::Char('r'));
        assert!(press(&mut app, KeyCode::Enter).is_empty(), "needs a comment");
        app.on_paste("smaller\nparts".into());
        let sent = press(&mut app, KeyCode::Enter);
        assert!(matches!(&sent[..], [ClientMsg::SendBackChanges { comment, .. }] if comment == "smaller parts"), "{sent:?}");
        assert!(app.dialog.is_none());
    }
}

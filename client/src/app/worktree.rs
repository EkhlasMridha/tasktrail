//! `=` on a card that shares its worktree: the list of the cards in that folder.

use tasktrail_proto::CardId;

use super::{App, Dialog, Effect, Key, KeyCode};
use crate::board::Filter;

/// A row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRow {
    pub id: CardId,
    pub code: String,
    pub title: String,
    pub column: String,
    /// The board filter hides it.
    pub filtered: bool,
}

impl App {
    /// The cards of the folder, in the board's order.
    pub fn worktree_members(&self, key: &str) -> Vec<MemberRow> {
        let Some(m) = self.model() else { return vec![] };
        let filter = Filter::parse(&self.filter.text());
        m.group_members(key)
            .into_iter()
            .map(|c| MemberRow {
                id: c.id.clone(),
                code: c.code().to_string(),
                title: c.title.clone(),
                column: m.boards.iter().find(|b| b.id == c.home_board).map_or_else(String::new, |b| b.name.clone()),
                filtered: !m.keeps(&filter, c),
            })
            .collect()
    }

    pub(super) fn open_worktree(&mut self, card: CardId) -> Vec<Effect> {
        let Some(key) = self.model().and_then(|m| m.group_of(&card)).map(|g| g.key.to_string()) else {
            self.message = Some("This task doesn't share its worktree with another.".into());
            return vec![];
        };
        let index = self.worktree_members(&key).iter().position(|r| r.id == card).unwrap_or(0);
        self.dialog = Some(Dialog::Worktree { key, card, index });
        vec![]
    }

    pub(super) fn on_key_worktree(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::Worktree { key: folder, mut card, mut index }) = self.dialog.take() else { return vec![] };
        let rows = self.worktree_members(&folder);
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return vec![],
            KeyCode::Enter => return self.open_card_view(card),
            KeyCode::Up | KeyCode::Char('k') => index = index.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => index = (index + 1).min(rows.len().saturating_sub(1)),
            _ => {}
        }
        if let Some(row) = rows.get(index) {
            card = row.id.clone();
        }
        self.dialog = Some(Dialog::Worktree { key: folder, card, index });
        vec![]
    }

    /// After the cards changed: the list keeps its card, or takes the nearest row left, and
    /// closes when the folder is shared no more.
    pub(super) fn settle_worktree_list(&mut self) {
        let Some(Dialog::Worktree { key, card, index }) = &self.dialog else { return };
        let rows = self.worktree_members(key);
        if rows.is_empty() {
            self.dialog = None;
            self.message = Some("This worktree is no longer shared".into());
            return;
        }
        let at = rows.iter().position(|r| r.id == *card).unwrap_or((*index).min(rows.len() - 1));
        if let Some(Dialog::Worktree { card, index, .. }) = &mut self.dialog {
            (*card, *index) = (rows[at].id.clone(), at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::open_app_with_todo;
    use crate::app::Screen;
    use tasktrail_core::model::{CardMeta, CardStage, Workspace, WorktreeTags};
    use tasktrail_proto::{DaemonMsg, WorkspaceOrigin};

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        app.on_key(Key::plain(code))
    }

    fn ids(app: &App) -> Vec<CardId> {
        let mut ids: Vec<CardId> = app.model().unwrap().cards.keys().cloned().collect();
        ids.sort();
        ids
    }

    fn put(app: &mut App, id: &str, folder: Option<&str>, change: impl FnOnce(&mut CardMeta)) {
        let mut card = app.model().unwrap().cards[id].clone();
        card.workspace = folder.map(|f| Workspace {
            branch: "feat/x".into(),
            worktree: f.into(),
            origin: WorkspaceOrigin::Existing,
            fork_point: None,
            env: None,
            port: None,
            domain: None,
            host: None,
            host_unlisted: false,
            provider: Default::default(),
            installed: true,
            in_primary: false,
            created: true,
            missing: false,
            deps: None,
        });
        change(&mut card);
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card });
    }

    fn number(app: &mut App, folders: &[&str]) {
        let mut meta = app.model().unwrap().meta.clone();
        meta.worktree_tags = WorktreeTags::default();
        for f in folders {
            meta.worktree_tags.assign(f);
        }
        app.on_daemon(DaemonMsg::ProjectChanged { project: meta });
    }

    #[test]
    fn a_group_follows_the_cards_folders() {
        let (mut app, _) = open_app_with_todo(&["a", "b", "c"]);
        let c = ids(&app);
        put(&mut app, &c[0], Some("D:\\w\\shop"), |_| {});
        put(&mut app, &c[1], Some("d:/w/shop/"), |_| {});
        number(&mut app, &["d:/w/shop"]);
        let m = app.model().unwrap();
        let g = m.group_of(&c[0]).unwrap();
        assert_eq!((g.label().as_str(), g.pattern().as_str(), g.cards.len()), ("WT-01", ":+", 2));
        assert!(m.group_of(&c[2]).is_none());
        // The same name in another folder is another worktree.
        put(&mut app, &c[2], Some("d:/other/shop"), |_| {});
        assert!(app.model().unwrap().group_of(&c[2]).is_none());
        // Merged cards don't count.
        put(&mut app, &c[1], Some("d:/w/shop"), |m| m.stage = CardStage::Merged);
        assert!(app.model().unwrap().group_of(&c[0]).is_none());
    }

    #[test]
    fn the_list_opens_a_filtered_card_and_closes_with_the_group() {
        let (mut app, _) = open_app_with_todo(&["a", "b", "c"]);
        let c = ids(&app);
        for id in &c {
            put(&mut app, id, Some("d:/w/shop"), |_| {});
        }
        number(&mut app, &["d:/w/shop"]);
        app.filter = crate::text::TextInput::new("a");
        app.fix_selection();
        press(&mut app, KeyCode::Char('='));
        let rows = app.worktree_members("d:/w/shop");
        assert_eq!((rows.len(), rows.iter().filter(|r| r.filtered).count()), (3, 2));
        press(&mut app, KeyCode::Up);
        let Some(Dialog::Worktree { card, index: 1, .. }) = app.dialog.clone() else { panic!("{:?}", app.dialog) };
        // The chosen card leaves: the nearest row is chosen.
        put(&mut app, &card, None, |_| {});
        let Some(Dialog::Worktree { card: next, index: 1, .. }) = app.dialog.clone() else { panic!("{:?}", app.dialog) };
        assert_ne!(next, card);
        let effects = press(&mut app, KeyCode::Enter);
        assert!(app.screen == Screen::Card && app.card.as_ref().unwrap().id == next && app.filter.text() == "a", "{effects:?}");
        // Back on the board, the list again; then the group goes.
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('='));
        put(&mut app, &next, None, |_| {});
        assert!(app.dialog.is_none());
        assert_eq!(app.message.as_deref(), Some("This worktree is no longer shared"));
    }
}

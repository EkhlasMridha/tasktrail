//! Copy, cut and paste in text fields, as in any other text box. Selecting works in the
//! task dialog (new and edit); pasting in every dialog that [`App::on_paste`] knows.

use super::{agents, give, settings_edit, App, Dialog, Effect, Field, ResPopup, Screen, TaskForm};
use crate::keys::{Key, KeyCode};
use crate::mouse::{Mouse, MouseKind, Target};
use crate::text::{Edit, Selectable};

/// Pasted text with plain line breaks (terminals also send `\r`) and no tabs, which a
/// field can't show.
pub(super) fn clean(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ")
}

/// Pasted text for a field of one line.
pub(super) fn one_line(text: &str) -> String {
    text.trim_matches('\n').replace('\n', " ")
}

/// Ctrl+V or Shift+Insert, when the terminal leaves pasting to the program.
pub(super) fn is_paste_key(key: &Key) -> bool {
    let m = key.mods;
    match key.code {
        KeyCode::Char('v' | 'V') => m.ctrl && !m.alt,
        KeyCode::Insert => m.shift && !m.ctrl && !m.alt,
        _ => false,
    }
}

impl TaskForm {
    fn field(&mut self) -> &mut dyn Selectable {
        match self.focus {
            Field::Title => &mut self.title,
            Field::Number => &mut self.number,
            Field::Story => &mut self.story,
        }
    }

    pub(super) fn edit(&mut self, key: &Key) -> Edit {
        self.field().edit(key)
    }

    fn click(&mut self, row: usize, col: usize, extend: bool) {
        match self.focus {
            Field::Title => self.title.click(col, extend),
            Field::Number => self.number.click(col, extend),
            Field::Story => self.story.click(row, col, extend),
        }
    }

    fn select_word(&mut self) {
        match self.focus {
            Field::Title => self.title.select_word(),
            Field::Number => self.number.select_word(),
            Field::Story => self.story.select_word(),
        }
    }
}

impl App {
    /// Whether pasted text has a field to go to (see `on_paste`).
    pub fn takes_paste(&self) -> bool {
        if self.attached.is_some() {
            return true;
        }
        if self.screen == Screen::Resolver && matches!(self.resolver.as_ref().and_then(|v| v.popup.as_ref()), Some(ResPopup::Edit { .. } | ResPopup::Ask(_))) {
            return true;
        }
        match &self.dialog {
            Some(Dialog::Task(f)) => !f.loading && !f.asking_code,
            Some(Dialog::AddColumn(_) | Dialog::Fetch(_) | Dialog::RenameProject { .. } | Dialog::SettingsSearch { .. }) => true,
            Some(Dialog::Agent(f)) => f.preview.is_none() && (f.editor.is_some() || f.field == agents::PANEL_PROMPT),
            Some(Dialog::Changes(f)) => f.edit.is_some() || f.comment.is_some(),
            Some(Dialog::SettingEdit(e)) => matches!(e.editor, settings_edit::Editor::Text(_)),
            Some(Dialog::Give(f)) => f.what == give::GiveFor::Card && f.field == give::GiveField::Note,
            Some(_) => false,
            None => self.filtering,
        }
    }

    /// What an editing key in the task dialog leaves to do.
    pub(super) fn after_edit(&mut self, edit: Edit) -> Vec<Effect> {
        match edit {
            Edit::Copy(text) => self.copy_text(text),
            Edit::NothingSelected => {
                self.message = Some("Nothing is selected: drag over the text, or use Shift+arrows or Ctrl+A".into());
                vec![]
            }
            Edit::Done | Edit::Ignored => vec![],
        }
    }

    /// The left button in the task dialog's fields. `None`: not for us.
    pub(super) fn on_typed_mouse(&mut self, m: &Mouse) -> Option<Vec<Effect>> {
        let Target::Typed { index, row, col } = m.target else { return None };
        if !matches!(m.kind, MouseKind::Down | MouseKind::Drag | MouseKind::Up) {
            return None;
        }
        // The y/n question about the number waits for its answer.
        if matches!(&self.dialog, Some(Dialog::Task(f)) if f.asking_code) {
            return Some(vec![]);
        }
        if m.kind == MouseKind::Down {
            self.select_field(index);
        }
        let copies = self.config.as_ref().is_some_and(|c| c.settings.copy_on_select);
        if let Some(Dialog::Agent(f)) = &mut self.dialog {
            let Some(b) = f.typed_box() else { return Some(vec![]) };
            match m.kind {
                MouseKind::Down if m.triple => b.area.select_all(),
                MouseKind::Down => {
                    b.area.click(row, col, false);
                    if m.double {
                        b.area.select_word();
                    }
                }
                MouseKind::Drag => b.area.click(row, col, true),
                _ => {
                    if let Some(text) = b.area.selected().filter(|_| copies) {
                        return Some(self.copy_text(text));
                    }
                }
            }
            return Some(vec![]);
        }
        let Some(Dialog::Task(form)) = &mut self.dialog else { return Some(vec![]) };
        match m.kind {
            MouseKind::Down if m.triple => form.field().select_all(),
            MouseKind::Down => {
                form.click(row, col, false);
                if m.double {
                    form.select_word();
                }
            }
            MouseKind::Drag => form.click(row, col, true),
            _ => {
                if let Some(text) = form.field().selected().filter(|_| copies) {
                    return Some(self.copy_text(text));
                }
            }
        }
        Some(vec![])
    }

    /// The right button in a field, as in Windows Terminal: copies what is selected, else
    /// pastes.
    pub(super) fn on_right_press(&mut self, target: Target) -> Vec<Effect> {
        let Target::Typed { index, .. } = target else { return vec![] };
        if !self.takes_paste() {
            return vec![];
        }
        self.select_field(index);
        if let Some(Dialog::Agent(f)) = &mut self.dialog {
            let Some(text) = f.typed_box().and_then(|b| b.area.selected()) else { return vec![Effect::Paste] };
            if let Some(b) = f.typed_box() {
                b.area.clear_selection();
            }
            return self.copy_text(text);
        }
        let Some(Dialog::Task(form)) = &mut self.dialog else { return vec![] };
        if let Some(text) = form.field().selected() {
            form.field().clear_selection();
            return self.copy_text(text);
        }
        vec![Effect::Paste]
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{key, open_app};
    use super::*;
    use crate::keys::Mods;

    fn form(app: &App) -> &TaskForm {
        let Some(Dialog::Task(f)) = &app.dialog else { panic!("no task dialog") };
        f
    }

    fn copied(effects: &[Effect]) -> &str {
        let [Effect::Copy(t)] = effects else { panic!("{effects:?}") };
        t
    }

    #[test]
    fn the_task_dialog_copies_cuts_and_pastes() {
        let (mut app, _) = open_app(&[]);
        app.on_key(key('n'));
        app.on_paste("Fix the\tlogin\r\n".into());
        assert_eq!(form(&app).title.text(), "Fix the    login", "one line, no trailing space");
        assert!(app.on_key(Key::ctrl('c')).is_empty(), "nothing selected");
        assert!(app.dialog.is_some());
        app.on_key(Key::ctrl('a'));
        assert_eq!(copied(&app.on_key(Key::ctrl('c'))), "Fix the    login");
        assert_eq!(copied(&app.on_key(Key::ctrl('x'))), "Fix the    login");
        assert_eq!(form(&app).title.text(), "");
        assert!(matches!(app.on_key(Key::ctrl('v'))[..], [Effect::Paste]));
        let shift_insert = Key { code: KeyCode::Insert, mods: Mods { shift: true, ..Mods::default() } };
        assert!(matches!(app.on_key(shift_insert)[..], [Effect::Paste]));
        app.on_key(Key::plain(KeyCode::Tab));
        app.on_key(Key::plain(KeyCode::Tab));
        app.on_paste("one\rtwo\r\nthree".into());
        assert_eq!(form(&app).story.text(), "one\ntwo\nthree");
    }

    #[test]
    fn the_mouse_selects_in_a_field() {
        let (mut app, _) = open_app(&[]);
        app.on_key(key('n'));
        app.on_paste("Fix login".into());
        let at = |col| Target::Typed { index: 0, row: 0, col };
        app.on_mouse(Mouse::click(at(4)));
        app.on_mouse(Mouse::new(MouseKind::Drag, at(9)));
        app.on_mouse(Mouse::new(MouseKind::Up, at(9)));
        assert_eq!(copied(&app.on_mouse(Mouse::new(MouseKind::RightDown, at(1)))), "login");
        assert!(matches!(app.on_mouse(Mouse::new(MouseKind::RightDown, at(1)))[..], [Effect::Paste]), "nothing selected now");
        app.on_mouse(Mouse::double_click(at(1)));
        app.on_paste("Repair".into());
        assert_eq!(form(&app).title.text(), "Repair login");
    }

    #[test]
    fn ctrl_v_on_the_board_pastes_nothing() {
        let (mut app, _) = open_app(&[]);
        assert!(!app.takes_paste());
        assert!(!app.on_key(Key::ctrl('v')).iter().any(|e| matches!(e, Effect::Paste)));
    }
}

//! The settings screen's Board events tab (PLAN.md 26): what TaskTrail does when a card
//! moves from one board to another (remove its worktree, or its branch with the worktree),
//! and the form that makes or changes one.

use tasktrail_core::settings::{MoveAction, MoveEvent};
use tasktrail_proto::ClientMsg;

use super::{App, Dialog, Effect};
use crate::keys::{Key, KeyCode};

/// The form's fields, in order.
pub const FIELD_FROM: usize = 0;
pub const FIELD_TO: usize = 1;
pub const FIELD_ACTION: usize = 2;
/// "Even if not merged": only for removing the branch.
pub const FIELD_FORCE: usize = 3;

/// The Board events form: a new event (`index` none) or a change to one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveEventForm {
    pub index: Option<usize>,
    pub event: MoveEvent,
    pub field: usize,
}

impl MoveEventForm {
    /// The fields shown: the last one only when the branch goes.
    pub fn fields(&self) -> usize {
        if self.event.action == MoveAction::RemoveBranch {
            4
        } else {
            3
        }
    }
}

/// One line of the Board events tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventRow {
    /// An event, at `index` in the project's list.
    Event { index: usize, event: MoveEvent },
    Add,
}

/// The next (or previous) of `options` after `now`.
fn step(options: &[String], now: &str, forward: bool) -> String {
    if options.is_empty() {
        return now.to_string();
    }
    let at = options.iter().position(|o| o == now);
    let len = options.len();
    let to = match at {
        Some(i) if forward => (i + 1) % len,
        Some(i) => (i + len - 1) % len,
        None => 0,
    };
    options[to].clone()
}

impl App {
    /// The project's board events.
    pub fn move_events(&self) -> &[MoveEvent] {
        self.model().map(|m| m.meta.settings.move_events.as_slice()).unwrap_or_default()
    }

    pub fn event_rows(&self) -> Vec<EventRow> {
        let mut rows: Vec<EventRow> = self.move_events().iter().cloned().enumerate().map(|(index, event)| EventRow::Event { index, event }).collect();
        rows.push(EventRow::Add);
        rows
    }

    /// A board's name as the project calls it; empty is any board.
    pub fn board_label(&self, id: &str) -> String {
        if id.is_empty() {
            return "any board".into();
        }
        self.model().and_then(|m| m.boards.iter().find(|b| b.id == id)).map(|b| b.name.clone()).unwrap_or_else(|| format!("{id} (gone)"))
    }

    /// Where a card may come from: any board, or one of them.
    pub fn event_from_options(&self) -> Vec<String> {
        let mut out = vec![String::new()];
        out.extend(self.model().map(|m| m.boards.iter().map(|b| b.id.clone()).collect::<Vec<_>>()).unwrap_or_default());
        out
    }

    /// Where it may go: not a board where agents work in the worktree.
    pub fn event_to_options(&self) -> Vec<String> {
        self.model()
            .map(|m| m.boards.iter().filter(|b| !b.kind.agents_work_in_worktree()).map(|b| b.id.clone()).collect())
            .unwrap_or_default()
    }

    /// The boards a board event fires on, by id: the board's title shows ⚡.
    pub fn event_boards(&self) -> Vec<String> {
        self.move_events().iter().filter(|e| !e.off).map(|e| e.to.clone()).collect()
    }

    /// One event as a line: `Review → Ready to merge: remove the worktree`.
    pub fn event_line(&self, e: &MoveEvent) -> String {
        let force = if e.action == MoveAction::RemoveBranch && e.force { ", even if not merged" } else { "" };
        format!("{} → {}: {}{force}", self.board_label(&e.from), self.board_label(&e.to), e.action.label())
    }

    pub(super) fn on_key_events(&mut self, key: Key) -> Vec<Effect> {
        let row = self.event_rows().get(self.settings.row).cloned();
        match (key.code, row) {
            (KeyCode::Char('n'), _) | (KeyCode::Enter, Some(EventRow::Add)) => self.new_event(),
            (KeyCode::Enter, Some(EventRow::Event { index, event })) => {
                self.dialog = Some(Dialog::MoveEvent(Box::new(MoveEventForm { index: Some(index), event, field: FIELD_FROM })));
            }
            (KeyCode::Char(' '), Some(EventRow::Event { index, .. })) => {
                return self.change_events(|list| list[index].off = !list[index].off);
            }
            (KeyCode::Char(' '), Some(EventRow::Add)) => self.new_event(),
            (KeyCode::Char('d') | KeyCode::Delete, Some(EventRow::Event { index, event })) => {
                self.dialog = Some(Dialog::ConfirmMoveEventRemove { index, line: self.event_line(&event) });
            }
            _ => {}
        }
        vec![]
    }

    fn new_event(&mut self) {
        let to = self.event_to_options();
        if to.is_empty() {
            self.message = Some("Open a project first: board events are set per project.".into());
            return;
        }
        // The first board after the agents' ones (Ready to merge), as a start.
        let ready = self.model().and_then(|m| m.boards.iter().find(|b| b.kind == tasktrail_core::model::BoardKind::ReadyToMerge)).map(|b| b.id.clone());
        let event = MoveEvent { to: ready.unwrap_or_else(|| to[0].clone()), ..Default::default() };
        self.dialog = Some(Dialog::MoveEvent(Box::new(MoveEventForm { index: None, event, field: FIELD_FROM })));
    }

    pub(super) fn on_key_move_event(&mut self, key: Key) -> Vec<Effect> {
        let from_options = self.event_from_options();
        let to_options = self.event_to_options();
        let Some(Dialog::MoveEvent(f)) = self.dialog.as_mut() else { return vec![] };
        let forward = matches!(key.code, KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' '));
        match key.code {
            KeyCode::Esc => self.dialog = None,
            KeyCode::Up | KeyCode::BackTab => f.field = f.field.saturating_sub(1),
            KeyCode::Down | KeyCode::Tab => f.field = (f.field + 1).min(f.fields() - 1),
            KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l' | ' ') => match f.field {
                FIELD_FROM => f.event.from = step(&from_options, &f.event.from, forward),
                FIELD_TO => f.event.to = step(&to_options, &f.event.to, forward),
                FIELD_ACTION => {
                    f.event.action = if f.event.action == MoveAction::RemoveWorktree { MoveAction::RemoveBranch } else { MoveAction::RemoveWorktree };
                }
                _ => f.event.force = !f.event.force,
            },
            KeyCode::Enter => {
                let f = f.clone();
                if f.event.from == f.event.to {
                    self.message = Some("Pick two different boards: the card moves from one to the other.".into());
                    return vec![];
                }
                let mut event = f.event.clone();
                if event.action == MoveAction::RemoveWorktree {
                    event.force = false;
                }
                let line = self.event_line(&event);
                let effects = self.change_events(|list| match f.index {
                    Some(i) if i < list.len() => list[i] = event,
                    _ => list.push(event),
                });
                if !effects.is_empty() {
                    self.dialog = None;
                    self.settings.row = f.index.unwrap_or(self.move_events().len().saturating_sub(1));
                    self.message = Some(format!("Saved: {line}. It runs when a card moves that way."));
                }
                return effects;
            }
            _ => {}
        }
        vec![]
    }

    pub(super) fn on_key_move_event_remove(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::ConfirmMoveEventRemove { index, .. }) = self.dialog else { return vec![] };
        self.dialog = None;
        if matches!(key.code, KeyCode::Char('y') | KeyCode::Enter) {
            let effects = self.change_events(|list| {
                if index < list.len() {
                    list.remove(index);
                }
            });
            self.settings.row = self.settings.row.min(self.move_events().len());
            return effects;
        }
        vec![]
    }

    /// Changes the project's board events and sends its settings, shown at once.
    fn change_events(&mut self, change: impl FnOnce(&mut Vec<MoveEvent>)) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        let Some(mut settings) = self.model().map(|m| m.meta.settings.clone()) else { return vec![] };
        change(&mut settings.move_events);
        let problems = settings.problems();
        if !problems.is_empty() {
            self.message = Some(format!("Not saved: {}", problems.join("; ")));
            return vec![];
        }
        if let Some(m) = self.model_mut(&project) {
            m.meta.settings = settings.clone();
        }
        vec![Effect::Send(ClientMsg::SetProjectSettings { project, settings: Box::new(settings) })]
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use crate::settings::Tab;

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        app.on_key(Key::plain(code))
    }

    fn saved(effects: &[Effect]) -> Vec<MoveEvent> {
        match effects {
            [Effect::Send(ClientMsg::SetProjectSettings { settings, .. })] => settings.move_events.clone(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn board_events_are_made_changed_switched_off_and_removed() {
        let (mut app, _) = open_app(&[]);
        press(&mut app, KeyCode::Char('s'));
        app.settings.tab = Tab::Events;
        app.settings.row = 0;
        assert_eq!(app.event_rows(), [EventRow::Add]);

        // A new one starts as any board → Ready to merge, remove the worktree.
        press(&mut app, KeyCode::Enter);
        let Some(Dialog::MoveEvent(f)) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert_eq!((f.event.from.as_str(), f.event.to.as_str(), f.event.action), ("", "ready", MoveAction::RemoveWorktree));
        assert_eq!(f.fields(), 3, "no \"even if not merged\" for the worktree alone");
        // From: → steps through the boards; Planning first.
        press(&mut app, KeyCode::Right);
        // To: agents' boards aren't offered.
        assert!(!app.event_to_options().iter().any(|b| b == "wip" || b == "review"), "{:?}", app.event_to_options());
        // Event: remove the branch too, even if not merged.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char(' '));
        let Some(Dialog::MoveEvent(f)) = &app.dialog else { panic!() };
        assert_eq!((f.field, f.event.action, f.event.force), (FIELD_FORCE, MoveAction::RemoveBranch, true));
        let events = saved(&press(&mut app, KeyCode::Enter));
        assert_eq!(events, [MoveEvent { from: "planning".into(), to: "ready".into(), action: MoveAction::RemoveBranch, force: true, off: false }]);
        assert!(app.dialog.is_none());
        assert_eq!(app.event_line(&events[0]), "Planning → Ready to merge: remove the branch and its worktree, even if not merged");
        assert_eq!(app.event_boards(), ["ready"]);

        // Space switches it off (kept, does nothing).
        assert_eq!(app.settings.row, 0);
        let events = saved(&press(&mut app, KeyCode::Char(' ')));
        assert!(events[0].off);
        assert!(app.event_boards().is_empty());

        // Enter changes it: back to removing the worktree only drops "even if not merged".
        press(&mut app, KeyCode::Enter);
        if let Some(Dialog::MoveEvent(f)) = &mut app.dialog {
            f.field = FIELD_ACTION;
        }
        press(&mut app, KeyCode::Left);
        let events = saved(&press(&mut app, KeyCode::Enter));
        assert_eq!((events.len(), events[0].action, events[0].force), (1, MoveAction::RemoveWorktree, false));

        // The same board twice is refused.
        press(&mut app, KeyCode::Char('n'));
        if let Some(Dialog::MoveEvent(f)) = &mut app.dialog {
            f.event.from = "ready".into();
        }
        assert!(press(&mut app, KeyCode::Enter).is_empty());
        assert!(app.message.as_deref().unwrap().contains("two different boards"));
        press(&mut app, KeyCode::Esc);

        // d asks first.
        app.settings.row = 0;
        press(&mut app, KeyCode::Char('d'));
        assert!(matches!(&app.dialog, Some(Dialog::ConfirmMoveEventRemove { index: 0, .. })));
        assert!(saved(&press(&mut app, KeyCode::Char('y'))).is_empty());
    }

    #[test]
    fn steps_go_round() {
        let o = vec!["a".to_string(), "b".into(), "c".into()];
        assert_eq!(step(&o, "c", true), "a");
        assert_eq!(step(&o, "a", false), "c");
        assert_eq!(step(&o, "x", true), "a");
    }
}

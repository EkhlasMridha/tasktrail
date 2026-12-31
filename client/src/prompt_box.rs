//! The box a card's prompt (and a template's text) is written in: a text area with undo,
//! and suggestions for the `{{card.…}}` being typed (PLAN.md, section 58).

use tasktrail_core::prompt::{self, Var, VARS};

use crate::keys::{Key, KeyCode};
use crate::text::{Edit, Selectable, TextArea};

/// How many changes can be taken back.
const UNDO: usize = 200;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptBox {
    pub area: TextArea,
    /// It holds a template: `{{card.template}}` isn't offered.
    in_template: bool,
    undo: Vec<TextArea>,
    redo: Vec<TextArea>,
    /// The last change was a letter typed: more of the word is one change with it.
    typing: bool,
    /// The suggestion chosen, and whether Esc closed the list for the variable at hand.
    pick: usize,
    closed: bool,
}

/// The `{{…` the cursor is in: where it is in its line, and the name as typed so far.
struct Partial {
    start: usize,
    end: usize,
    typed: String,
}

impl PromptBox {
    /// A card's prompt. The cursor is where the user's own words go: above the template
    /// and the story when the prompt ends with those.
    pub fn prompt(text: &str) -> Self {
        let own = prompt::own_words(text);
        if own.len() == text.trim().len() {
            return PromptBox { area: TextArea::new(text.trim()), ..Default::default() };
        }
        let mut area = TextArea::new(&format!("{own}\n\n{}", prompt::DEFAULT));
        let last = own.lines().last().unwrap_or("");
        area.set_cursor(own.lines().count().saturating_sub(1), last.chars().count());
        PromptBox { area, ..Default::default() }
    }

    pub fn template(text: &str) -> Self {
        PromptBox { area: TextArea::new(text), in_template: true, ..Default::default() }
    }

    pub fn text(&self) -> String {
        self.area.text()
    }

    /// The text to save; a blank box is the default prompt.
    pub fn saved_text(&self) -> String {
        match self.text().trim() {
            "" => prompt::DEFAULT.to_string(),
            text => text.to_string(),
        }
    }

    /// Why it can't be saved.
    pub fn problem(&self) -> Option<String> {
        prompt::problem(&self.text(), self.in_template)
    }

    fn partial(&self) -> Option<Partial> {
        let (row, at) = self.area.cursor();
        let line: Vec<char> = self.area.lines()[row].chars().collect();
        let open = (0..at.saturating_sub(1)).rev().find(|i| line[*i] == '{' && line[*i + 1] == '{')?;
        let typed = &line[open + 2..at];
        let name = |c: &char| c.is_alphanumeric() || matches!(c, '.' | '_');
        let from = typed.iter().take_while(|c| **c == ' ').count();
        if (open > 0 && line[open - 1] == '\\') || !typed[from..].iter().all(name) {
            return None;
        }
        let mut end = at + line[at..].iter().take_while(|c| name(c)).count();
        let whole: String = line[open + 2 + from..end].iter().collect();
        let gap = line[end..].iter().take_while(|c| **c == ' ').count();
        if line[end + gap..].starts_with(&['}', '}']) {
            end += gap + 2;
            // A finished one: the cursor only passes through it.
            if VARS.iter().any(|v| v.name == whole) {
                return None;
            }
        }
        Some(Partial { start: open, end, typed: typed[from..].iter().collect::<String>().to_lowercase() })
    }

    /// What the `{{` at the cursor can become, best first; empty: no list is shown.
    pub fn suggestions(&self) -> Vec<&'static Var> {
        let Some(p) = self.partial().filter(|_| !self.closed) else { return vec![] };
        let short = |v: &Var| v.name.trim_start_matches("card.").to_string();
        let starts = |v: &Var| v.name.starts_with(&p.typed) || short(v).starts_with(&p.typed);
        let mut list: Vec<&'static Var> = VARS.iter().filter(|v| (starts(v) || v.name.contains(&p.typed)) && !(self.in_template && v.name == prompt::TEMPLATE)).collect();
        list.sort_by_key(|v| !starts(v));
        list
    }

    /// The suggestion Tab and Enter take.
    pub fn picked(&self) -> usize {
        self.pick.min(self.suggestions().len().saturating_sub(1))
    }

    fn take_suggestion(&mut self, var: &Var) {
        let Some(p) = self.partial() else { return };
        let row = self.area.cursor().0;
        self.remember(false);
        self.area.replace_in_line(row, p.start, p.end, &format!("{{{{{}}}}}", var.name));
        self.pick = 0;
    }

    /// Keeps the text as it is now, to come back to.
    fn remember(&mut self, typing: bool) {
        if !(typing && self.typing) {
            self.undo.push(self.area.clone());
            if self.undo.len() > UNDO {
                self.undo.remove(0);
            }
        }
        self.typing = typing;
        self.redo.clear();
    }

    /// Types or pastes `text` at the cursor.
    pub fn insert(&mut self, text: &str) {
        self.remember(false);
        self.area.insert_str(text);
        (self.pick, self.closed) = (0, false);
    }

    /// Puts another text in the box; it can be taken back.
    pub fn replace(&mut self, text: &str) {
        self.remember(false);
        self.area = PromptBox::prompt(text).area;
        (self.pick, self.closed) = (0, false);
    }

    /// The list's keys while it is open. False: the key isn't for it.
    pub fn on_list_key(&mut self, key: &Key) -> bool {
        let list = self.suggestions();
        if list.is_empty() || key.mods.ctrl || key.mods.alt || key.mods.shift {
            return false;
        }
        let at = self.picked();
        match key.code {
            KeyCode::Up => self.pick = (at + list.len() - 1) % list.len(),
            KeyCode::Down => self.pick = (at + 1) % list.len(),
            KeyCode::Tab | KeyCode::Enter => self.take_suggestion(list[at]),
            KeyCode::Esc => self.closed = true,
            _ => return false,
        }
        true
    }

    /// An editing key.
    pub fn on_key(&mut self, key: &Key) -> Edit {
        let ctrl = key.mods.ctrl && !key.mods.alt;
        if ctrl && matches!(key.code, KeyCode::Char('z' | 'y')) {
            let back = key.code == KeyCode::Char('z');
            let (from, to) = if back { (&mut self.undo, &mut self.redo) } else { (&mut self.redo, &mut self.undo) };
            if let Some(area) = from.pop() {
                to.push(std::mem::replace(&mut self.area, area));
            }
            self.typing = false;
            return Edit::Done;
        }
        let before = self.area.clone();
        let edit = self.area.edit(key);
        if self.area.lines() != before.lines() {
            let typing = matches!(key.code, KeyCode::Char(c) if !c.is_whitespace()) && !key.mods.ctrl;
            let after = std::mem::replace(&mut self.area, before);
            self.remember(typing);
            self.area = after;
            (self.pick, self.closed) = (0, false);
        } else {
            self.typing = false;
        }
        edit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(b: &mut PromptBox, text: &str) {
        for c in text.chars() {
            b.on_key(&Key::plain(KeyCode::Char(c)));
        }
    }

    fn names(b: &PromptBox) -> Vec<&'static str> {
        b.suggestions().iter().map(|v| v.name).collect()
    }

    #[test]
    fn suggests_as_you_type_and_fills_in() {
        let mut b = PromptBox::default();
        typed(&mut b, "See {");
        assert!(names(&b).is_empty());
        typed(&mut b, "{");
        assert_eq!(names(&b).len(), VARS.len());
        typed(&mut b, "st");
        assert_eq!(names(&b), ["card.story"], "without its card.");
        assert!(b.on_list_key(&Key::plain(KeyCode::Tab)));
        assert_eq!(b.text(), "See {{card.story}}");
        assert!(names(&b).is_empty() && !b.on_list_key(&Key::plain(KeyCode::Enter)), "done: Enter is the panel's");
        typed(&mut b, " {{card.t");
        assert_eq!(names(&b), ["card.template", "card.title"]);
        b.on_list_key(&Key::plain(KeyCode::Down));
        b.on_list_key(&Key::plain(KeyCode::Enter));
        assert_eq!(b.text(), "See {{card.story}} {{card.title}}");
        typed(&mut b, " {{x");
        assert!(names(&b).is_empty());
        typed(&mut b, " \\{{card");
        assert!(names(&b).is_empty(), "sent as text");
    }

    #[test]
    fn a_wrong_one_is_put_right_in_place_and_esc_closes_the_list() {
        let mut b = PromptBox::default();
        typed(&mut b, "{{card.st}} x");
        for _ in 0..4 {
            b.on_key(&Key::plain(KeyCode::Left));
        }
        assert_eq!(names(&b), ["card.story"]);
        assert!(b.problem().is_some());
        b.on_list_key(&Key::plain(KeyCode::Tab));
        assert_eq!((b.text().as_str(), b.problem()), ("{{card.story}} x", None));
        let mut b = PromptBox::template("");
        typed(&mut b, "{{card.te");
        assert!(names(&b).is_empty(), "no template in a template");
        b.on_key(&Key::plain(KeyCode::Backspace));
        assert_eq!(names(&b), ["card.title"]);
        assert!(b.on_list_key(&Key::plain(KeyCode::Esc)) && names(&b).is_empty());
        typed(&mut b, "i");
        assert_eq!(names(&b), ["card.title"], "typing opens it again");
    }

    #[test]
    fn undoes_a_word_at_a_time() {
        let mut b = PromptBox::default();
        typed(&mut b, "keep it");
        b.insert(" pasted");
        for want in ["keep it", "keep ", "keep", ""] {
            b.on_key(&Key::ctrl('z'));
            assert_eq!(b.text(), want);
        }
        b.on_key(&Key::ctrl('y'));
        assert_eq!(b.text(), "keep");
        typed(&mut b, "s");
        b.on_key(&Key::ctrl('y'));
        assert_eq!(b.text(), "keeps", "a new change ends what could be done again");
    }

    #[test]
    fn opens_with_the_cursor_where_the_users_words_go() {
        let mut b = PromptBox::prompt(prompt::DEFAULT);
        assert_eq!(b.saved_text(), prompt::DEFAULT);
        typed(&mut b, "Keep the API.");
        assert_eq!(b.saved_text(), prompt::with_words("Keep the API."));
        let mut b = PromptBox::prompt(&prompt::with_words("One.\nTwo."));
        typed(&mut b, "!");
        assert_eq!(b.saved_text(), prompt::with_words("One.\nTwo.!"));
        assert_eq!(PromptBox::prompt("{{card.story}}\nLast.").area.cursor(), (1, 5));
        assert_eq!(PromptBox::default().saved_text(), prompt::DEFAULT);
    }
}

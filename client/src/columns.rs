//! The "add a column" dialog: a branch column (pick one of the repo's branches; cards
//! moved there merge into it) or a regular column (a name, for the user's own workflow).

use tasktrail_proto::BranchEntry;

use crate::keys::{Key, KeyCode};
use crate::text::TextInput;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColumnType {
    /// A destination branch: moving a card there merges its branch into it.
    #[default]
    Branch,
    /// A named column; moving a card there does nothing else.
    Regular,
}

/// What the dialog asks the daemon to add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnChoice {
    Branch(String),
    Regular(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColumnResult {
    Stay,
    Cancel,
    Submit(ColumnChoice),
}

#[derive(Debug, Clone, Default)]
pub struct AddColumnForm {
    pub kind: ColumnType,
    /// The regular column's name.
    pub name: TextInput,
    /// Typed to narrow the branch list.
    pub filter: TextInput,
    /// The repo's branches without a column yet; `None` until the daemon answers.
    pub branches: Option<Vec<BranchEntry>>,
    /// Selected row among [`AddColumnForm::matches`].
    pub selected: usize,
    pub problem: Option<String>,
}

impl AddColumnForm {
    /// Branches whose name contains the filter (any case).
    pub fn matches(&self) -> Vec<&BranchEntry> {
        let f = self.filter.text().to_lowercase();
        self.branches.iter().flatten().filter(|b| b.name.to_lowercase().contains(&f)).collect()
    }

    pub fn chosen_branch(&self) -> Option<String> {
        self.matches().get(self.selected).map(|b| b.name.clone())
    }

    /// The text field keys go to: the name, or the branch filter.
    pub fn input_mut(&mut self) -> &mut TextInput {
        match self.kind {
            ColumnType::Branch => &mut self.filter,
            ColumnType::Regular => &mut self.name,
        }
    }

    pub fn on_key(&mut self, key: &Key) -> ColumnResult {
        self.problem = None;
        match key.code {
            KeyCode::Esc => return ColumnResult::Cancel,
            KeyCode::Tab | KeyCode::BackTab => {
                self.kind = match self.kind {
                    ColumnType::Branch => ColumnType::Regular,
                    ColumnType::Regular => ColumnType::Branch,
                };
            }
            KeyCode::Enter => return self.submit(),
            KeyCode::Up if self.kind == ColumnType::Branch => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down if self.kind == ColumnType::Branch => {
                self.selected = (self.selected + 1).min(self.matches().len().saturating_sub(1));
            }
            _ => {
                self.input_mut().on_key(key);
                self.selected = self.selected.min(self.matches().len().saturating_sub(1));
            }
        }
        ColumnResult::Stay
    }

    fn submit(&mut self) -> ColumnResult {
        match self.kind {
            ColumnType::Branch => match self.chosen_branch() {
                Some(b) => ColumnResult::Submit(ColumnChoice::Branch(b)),
                None if self.branches.is_none() => ColumnResult::Stay,
                None => {
                    self.problem = Some("no branch matches: change the filter".into());
                    ColumnResult::Stay
                }
            },
            ColumnType::Regular => {
                let name = self.name.text().trim().to_string();
                if name.is_empty() {
                    self.problem = Some("type a name for the column".into());
                    return ColumnResult::Stay;
                }
                ColumnResult::Submit(ColumnChoice::Regular(name))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> BranchEntry {
        BranchEntry { name: name.into(), remote_only: false, worktree: None, in_primary: false, card: None }
    }

    fn typed(form: &mut AddColumnForm, text: &str) {
        for c in text.chars() {
            form.on_key(&Key::plain(KeyCode::Char(c)));
        }
    }

    #[test]
    fn picks_a_branch_or_names_a_column() {
        let mut f = AddColumnForm::default();
        assert_eq!(f.on_key(&Key::plain(KeyCode::Enter)), ColumnResult::Stay, "branches not here yet");
        f.branches = Some(vec![entry("main"), entry("develop"), entry("release/2.1")]);
        typed(&mut f, "e");
        assert_eq!(f.matches().len(), 2);
        f.on_key(&Key::plain(KeyCode::Down));
        assert_eq!(f.on_key(&Key::plain(KeyCode::Enter)), ColumnResult::Submit(ColumnChoice::Branch("release/2.1".into())));
        typed(&mut f, "zzz");
        assert_eq!(f.on_key(&Key::plain(KeyCode::Enter)), ColumnResult::Stay);
        assert!(f.problem.is_some());

        f.on_key(&Key::plain(KeyCode::Tab));
        assert_eq!(f.kind, ColumnType::Regular);
        assert_eq!(f.on_key(&Key::plain(KeyCode::Enter)), ColumnResult::Stay);
        typed(&mut f, "QA");
        assert_eq!(f.on_key(&Key::plain(KeyCode::Enter)), ColumnResult::Submit(ColumnChoice::Regular("QA".into())));
        assert_eq!(f.filter.text(), "ezzz", "each type keeps its own text");
    }
}

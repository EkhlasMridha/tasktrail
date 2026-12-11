//! The workspace dialog (PLAN.md, Step 2, "Choosing the branch"): a new branch from a
//! source branch (option B), or an existing branch (option A).

use tasktrail_core::naming::{self, BranchParts};
use tasktrail_proto::{BranchEntry, BranchList, CardId, WorkChoice};

use crate::keys::{Key, KeyCode};
use crate::text::TextInput;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkTab {
    New,
    Existing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewField {
    Source,
    Prefix,
    Env,
    Feature,
}

const FIELDS: [NewField; 4] = [NewField::Source, NewField::Prefix, NewField::Env, NewField::Feature];

#[derive(Debug, Clone)]
pub struct WorkForm {
    pub card: CardId,
    pub tab: WorkTab,
    /// `None` until the daemon sends the branches.
    pub list: Option<BranchList>,
    pub pattern: String,
    pub field: NewField,
    /// Typing narrows the source branches; ←→ moves through the matches.
    pub source_filter: TextInput,
    pub source: usize,
    pub prefix: TextInput,
    pub env: usize,
    pub feature: TextInput,
    pub filter: TextInput,
    pub selected: usize,
    /// The picked branch is the primary checkout's: Enter again to accept.
    pub confirm_primary: bool,
    /// Why Enter did nothing.
    pub problem: Option<String>,
}

pub enum FormResult {
    Stay,
    Cancel,
    Submit(WorkChoice),
}

impl WorkForm {
    pub fn new(card: CardId, title: &str, last_prefix: Option<&str>, pattern: &str) -> Self {
        WorkForm {
            card,
            tab: WorkTab::New,
            list: None,
            pattern: pattern.to_string(),
            field: NewField::Feature,
            source_filter: TextInput::default(),
            source: 0,
            prefix: TextInput::new(last_prefix.unwrap_or("feature")),
            env: 0,
            feature: TextInput::new(&naming::feature_from(title)),
            filter: TextInput::default(),
            selected: 0,
            confirm_primary: false,
            problem: None,
        }
    }

    pub fn source_matches(&self) -> Vec<&String> {
        let f = self.source_filter.text().to_lowercase();
        self.list.iter().flat_map(|l| &l.sources).filter(|s| s.to_lowercase().contains(&f)).collect()
    }

    pub fn chosen_source(&self) -> Option<String> {
        self.source_matches().get(self.source).map(|s| s.to_string())
    }

    pub fn environments(&self) -> &[String] {
        self.list.as_ref().map(|l| l.environments.as_slice()).unwrap_or(&[])
    }

    pub fn chosen_env(&self) -> Option<String> {
        self.environments().get(self.env).cloned()
    }

    /// The branch option B makes.
    pub fn branch_name(&self) -> String {
        let parts = BranchParts { prefix: self.prefix.text(), env: self.chosen_env(), feature: self.feature.text() };
        naming::build(&self.pattern, &parts)
    }

    pub fn existing_matches(&self) -> Vec<&BranchEntry> {
        let f = self.filter.text().to_lowercase();
        self.list.iter().flat_map(|l| &l.branches).filter(|b| b.name.to_lowercase().contains(&f)).collect()
    }

    /// Whether the new branch can be made, and why not.
    pub fn new_problem(&self) -> Option<String> {
        let list = self.list.as_ref()?;
        if self.chosen_source().is_none() {
            return Some("pick a source branch".into());
        }
        if self.feature.text().trim().is_empty() {
            return Some("type a feature name".into());
        }
        let name = self.branch_name();
        if let Some(p) = naming::branch_problem(&name) {
            return Some(p);
        }
        if list.branches.iter().any(|b| b.name == name) {
            return Some(format!("{name} already exists: pick it under Existing branch"));
        }
        None
    }

    pub fn on_key(&mut self, key: &Key) -> FormResult {
        self.problem = None;
        match key.code {
            KeyCode::Esc => return FormResult::Cancel,
            KeyCode::Tab | KeyCode::BackTab => {
                self.tab = if self.tab == WorkTab::New { WorkTab::Existing } else { WorkTab::New };
                self.confirm_primary = false;
                return FormResult::Stay;
            }
            _ => {}
        }
        if self.list.is_none() {
            return FormResult::Stay;
        }
        match self.tab {
            WorkTab::New => self.on_key_new(key),
            WorkTab::Existing => self.on_key_existing(key),
        }
    }

    fn on_key_new(&mut self, key: &Key) -> FormResult {
        let at = FIELDS.iter().position(|f| *f == self.field).unwrap_or(0);
        match key.code {
            KeyCode::Up => self.field = FIELDS[at.saturating_sub(1)],
            KeyCode::Down => self.field = FIELDS[(at + 1).min(FIELDS.len() - 1)],
            KeyCode::Enter => {
                if let Some(p) = self.new_problem() {
                    self.problem = Some(p);
                    return FormResult::Stay;
                }
                return FormResult::Submit(WorkChoice::New {
                    source: self.chosen_source().unwrap_or_default(),
                    branch: self.branch_name(),
                    prefix: self.prefix.text().trim().trim_end_matches('/').to_string(),
                });
            }
            KeyCode::Left | KeyCode::Right if matches!(self.field, NewField::Source | NewField::Env) => {
                let count = match self.field {
                    NewField::Source => self.source_matches().len(),
                    _ => self.environments().len(),
                };
                let index = if self.field == NewField::Source { &mut self.source } else { &mut self.env };
                if count > 0 {
                    *index = if key.code == KeyCode::Left { (*index + count - 1) % count } else { (*index + 1) % count };
                }
            }
            _ => match self.field {
                NewField::Source => {
                    if self.source_filter.on_key(key) {
                        self.source = 0;
                    }
                }
                NewField::Prefix => {
                    self.prefix.on_key(key);
                }
                NewField::Feature => {
                    self.feature.on_key(key);
                }
                NewField::Env => {}
            },
        }
        FormResult::Stay
    }

    fn on_key_existing(&mut self, key: &Key) -> FormResult {
        let count = self.existing_matches().len();
        match key.code {
            KeyCode::Up => self.selected = self.selected.saturating_sub(1),
            KeyCode::Down => self.selected = (self.selected + 1).min(count.saturating_sub(1)),
            KeyCode::Enter => {
                let Some(b) = self.existing_matches().get(self.selected).map(|b| (*b).clone()) else {
                    self.problem = Some("no branch matches".into());
                    return FormResult::Stay;
                };
                if b.in_primary && !self.confirm_primary {
                    self.confirm_primary = true;
                    return FormResult::Stay;
                }
                return FormResult::Submit(WorkChoice::Existing { branch: b.name, use_primary: b.in_primary });
            }
            _ => {
                if self.filter.on_key(key) {
                    self.selected = 0;
                    self.confirm_primary = false;
                }
            }
        }
        FormResult::Stay
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> BranchList {
        let entry = |name: &str, in_primary: bool| BranchEntry {
            name: name.into(),
            remote_only: false,
            worktree: None,
            in_primary,
            card: None,
        };
        BranchList {
            branches: vec![entry("main", true), entry("develop", false), entry("feature/dev@old", false)],
            environments: vec!["dev".into(), "stylent".into()],
            sources: vec!["develop".into(), "main".into(), "feature/dev@old".into()],
            primary_branch: Some("main".into()),
        }
    }

    fn press(f: &mut WorkForm, code: KeyCode) -> FormResult {
        f.on_key(&Key::plain(code))
    }

    #[test]
    fn new_branch_from_a_source() {
        let mut f = WorkForm::new("TT-1".into(), "Login page", Some("fix"), "{prefix}/{env}@{feature}");
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay), "nothing before the list arrives");
        f.list = Some(list());
        assert_eq!(f.branch_name(), "fix/dev@login-page");
        // Env → stylent; source narrowed to "main".
        f.field = NewField::Env;
        press(&mut f, KeyCode::Right);
        f.field = NewField::Source;
        for c in "mai".chars() {
            press(&mut f, KeyCode::Char(c));
        }
        let FormResult::Submit(WorkChoice::New { source, branch, prefix }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!((source.as_str(), branch.as_str(), prefix.as_str()), ("main", "fix/stylent@login-page", "fix"));
    }

    #[test]
    fn existing_branch_asks_before_the_primary_checkout() {
        let mut f = WorkForm::new("TT-1".into(), "x", None, "{prefix}/{env}@{feature}");
        f.list = Some(list());
        press(&mut f, KeyCode::Tab);
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay));
        assert!(f.confirm_primary);
        let FormResult::Submit(WorkChoice::Existing { branch, use_primary }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!((branch.as_str(), use_primary), ("main", true));

        let mut f = WorkForm::new("TT-1".into(), "x", None, "{prefix}/{env}@{feature}");
        f.list = Some(list());
        press(&mut f, KeyCode::Tab);
        for c in "old".chars() {
            press(&mut f, KeyCode::Char(c));
        }
        let FormResult::Submit(WorkChoice::Existing { branch, .. }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!(branch, "feature/dev@old");
    }

    #[test]
    fn taken_names_are_refused() {
        let mut f = WorkForm::new("TT-1".into(), "old", Some("feature"), "{prefix}/{env}@{feature}");
        f.list = Some(list());
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay));
        assert!(f.problem.as_deref().unwrap().contains("already exists"));
    }
}

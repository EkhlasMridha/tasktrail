//! The workspace dialog (PLAN.md, Step 2, "Choosing the branch"): a new branch from a
//! source branch (option B), or an existing branch (option A).
//!
//! The new-branch side reads top to bottom: pick what to start from in a list (your own
//! checkout among them, tagged), then the prefix and environment; the part after them is
//! the task number, so the branch names the task. Enter steps on until the last field.

use tasktrail_core::naming::{self, BranchParts};
use tasktrail_proto::{BranchEntry, BranchList, CardId, WorkChoice};

use crate::keys::{Key, KeyCode};
use crate::text::TextInput;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkTab {
    New,
    Existing,
    /// Another card's worktree and branch (PLAN.md, 23.6).
    Share,
}

/// A card whose worktree this one can share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareOption {
    pub card: CardId,
    pub code: String,
    pub title: String,
    pub branch: String,
    /// Other cards already sharing it.
    pub with: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewField {
    Source,
    Prefix,
    Env,
    Feature,
}

/// The fields the user sets, in order; the feature is the task number, not typed.
const FIELDS: [NewField; 3] = [NewField::Source, NewField::Prefix, NewField::Env];

#[derive(Debug, Clone)]
pub struct WorkForm {
    pub card: CardId,
    pub tab: WorkTab,
    /// `None` until the daemon sends the branches.
    pub list: Option<BranchList>,
    pub pattern: String,
    pub field: NewField,
    /// The prefix and environment rows are open (↓ from the source list). Closed, the
    /// dialog asks one thing: where the branch starts; the name follows last time's choices.
    pub more: bool,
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
    /// The choices made last time, picked when the branches arrive.
    pub last_source: Option<String>,
    pub last_env: Option<String>,
    /// Quick start (`W`): submit as soon as the branches arrive, if nothing is wrong.
    pub quick: bool,
    /// Cards with a worktree of their own this card can work in too.
    pub shares: Vec<ShareOption>,
    pub share: usize,
    /// Cloning `card` (`Y`): the branch is the clone's, made now; the clone stays on Planning.
    pub clone: bool,
}

/// What a new branch starts from by default: the choices made last time.
#[derive(Debug, Clone, Default)]
pub struct LastChoice<'a> {
    pub prefix: Option<&'a str>,
    pub source: Option<&'a str>,
    pub env: Option<&'a str>,
}

pub enum FormResult {
    Stay,
    Cancel,
    Submit(WorkChoice),
}

impl WorkForm {
    /// `code` is the task number: the branch's feature part, lower case like the rest.
    pub fn new(card: CardId, code: &str, last: LastChoice, pattern: &str) -> Self {
        WorkForm {
            card,
            tab: WorkTab::New,
            list: None,
            pattern: pattern.to_string(),
            field: NewField::Source,
            more: false,
            source_filter: TextInput::default(),
            source: 0,
            prefix: TextInput::new(last.prefix.unwrap_or("feature")),
            env: 0,
            feature: TextInput::new(&naming::feature_from(code)),
            filter: TextInput::default(),
            selected: 0,
            confirm_primary: false,
            problem: None,
            last_source: last.source.map(str::to_string),
            last_env: last.env.map(str::to_string),
            quick: false,
            shares: Vec::new(),
            share: 0,
            clone: false,
        }
    }

    /// The branches arrived: last time's source and environment are picked. On quick
    /// start, the choice to submit at once, or why it can't be (the dialog then stays).
    pub fn set_list(&mut self, list: BranchList) -> Option<Result<WorkChoice, String>> {
        self.list = Some(list);
        if let Some(i) = self.last_source.as_ref().and_then(|s| self.source_matches().iter().position(|m| *m == s)) {
            self.source = i;
        }
        if let Some(i) = self.last_env.as_ref().and_then(|e| self.environments().iter().position(|m| m == e)) {
            self.env = i;
        }
        if !self.quick {
            return None;
        }
        self.quick = false;
        if self.last_source.is_none() {
            return Some(Err("no branch made here yet: pick its source once, W uses it from then on".into()));
        }
        if self.chosen_source() != self.last_source {
            return Some(Err(format!("{} isn't a branch any more: pick the source", self.last_source.as_deref().unwrap_or_default())));
        }
        Some(match self.new_problem() {
            Some(p) => Err(p),
            None => Ok(self.new_choice()),
        })
    }

    fn new_choice(&self) -> WorkChoice {
        WorkChoice::New {
            source: self.chosen_source().unwrap_or_default(),
            branch: self.branch_name(),
            prefix: self.prefix.text().trim().trim_end_matches('/').to_string(),
        }
    }

    pub fn source_matches(&self) -> Vec<&String> {
        let f = self.source_filter.text().to_lowercase();
        self.list.iter().flat_map(|l| &l.sources).filter(|s| s.to_lowercase().contains(&f)).collect()
    }

    /// What a source branch is, for its tag in the list.
    pub fn source_tag(&self, name: &str) -> Option<&'static str> {
        let list = self.list.as_ref()?;
        if list.primary_branch.as_deref() == Some(name) {
            Some("your checkout")
        } else if list.destinations.iter().any(|d| d == name) {
            Some("destination")
        } else if list.branches.iter().any(|b| b.name == name && b.remote_only) {
            Some("origin only")
        } else {
            None
        }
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
        if self.prefix.text().trim().is_empty() {
            return Some("type a prefix, such as feature or fix".into());
        }
        let name = self.branch_name();
        if let Some(p) = naming::branch_problem(&name) {
            return Some(p);
        }
        if list.branches.iter().any(|b| b.name == name) {
            return Some(format!("{name} already exists: Tab, then pick it under Existing branch"));
        }
        None
    }

    pub fn on_key(&mut self, key: &Key) -> FormResult {
        self.problem = None;
        match key.code {
            KeyCode::Esc => return FormResult::Cancel,
            KeyCode::Tab | KeyCode::BackTab => {
                let tabs = self.tabs();
                let at = tabs.iter().position(|t| *t == self.tab).unwrap_or(0);
                let next = if key.code == KeyCode::Tab { at + 1 } else { at + tabs.len() - 1 };
                self.tab = tabs[next % tabs.len()];
                self.confirm_primary = false;
                return FormResult::Stay;
            }
            _ => {}
        }
        if self.tab == WorkTab::Share {
            return self.on_key_share(key);
        }
        if self.list.is_none() {
            return FormResult::Stay;
        }
        match self.tab {
            WorkTab::New => self.on_key_new(key),
            WorkTab::Existing => self.on_key_existing(key),
            WorkTab::Share => FormResult::Stay,
        }
    }

    /// The tabs shown: Share only when there is a worktree to share.
    pub fn tabs(&self) -> Vec<WorkTab> {
        let mut t = vec![WorkTab::New, WorkTab::Existing];
        if !self.shares.is_empty() {
            t.push(WorkTab::Share);
        }
        t
    }

    fn on_key_share(&mut self, key: &Key) -> FormResult {
        match key.code {
            KeyCode::Up => self.share = self.share.saturating_sub(1),
            KeyCode::Down => self.share = (self.share + 1).min(self.shares.len().saturating_sub(1)),
            KeyCode::Enter => match self.shares.get(self.share) {
                Some(s) => return FormResult::Submit(WorkChoice::Share { card: s.card.clone() }),
                None => self.problem = Some("no other card has a worktree to share".into()),
            },
            _ => {}
        }
        FormResult::Stay
    }

    fn on_key_new(&mut self, key: &Key) -> FormResult {
        let at = FIELDS.iter().position(|f| *f == self.field).unwrap_or(0);
        let sources = self.source_matches().len();
        match key.code {
            // In the list ↑↓ move the pick; past its end ↓ goes on to the name.
            KeyCode::Up if self.field == NewField::Source => self.source = self.source.saturating_sub(1),
            KeyCode::Down if self.field == NewField::Source && self.source + 1 < sources => self.source += 1,
            KeyCode::Up => self.field = FIELDS[at.saturating_sub(1)],
            // Past the end of the source list, ↓ opens the name's prefix and environment.
            KeyCode::Down => {
                self.more = true;
                self.field = FIELDS[(at + 1).min(FIELDS.len() - 1)];
            }
            KeyCode::Enter if self.field == NewField::Source && sources == 0 => {
                self.problem = Some("no branch matches: Backspace widens the filter".into());
            }
            // With the name closed, Enter on the source makes the branch. Only a name that
            // can't be used (it exists already) opens the prefix, to be changed.
            KeyCode::Enter if self.field == NewField::Source && !self.more => match self.new_problem() {
                None => return FormResult::Submit(self.new_choice()),
                Some(p) => {
                    self.more = true;
                    self.field = NewField::Prefix;
                    self.problem = Some(p);
                }
            },
            // Enter steps on to the next field; on the last one (Env, or Prefix with no env
            // files to choose from) it creates the branch.
            KeyCode::Enter if self.field == NewField::Source || (self.field == NewField::Prefix && !self.environments().is_empty()) => {
                self.field = FIELDS[at + 1];
            }
            KeyCode::Enter => {
                if let Some(p) = self.new_problem() {
                    self.problem = Some(p);
                    return FormResult::Stay;
                }
                return FormResult::Submit(self.new_choice());
            }
            KeyCode::Left | KeyCode::Right if self.field == NewField::Env => {
                let count = self.environments().len();
                if count > 0 {
                    self.env = if key.code == KeyCode::Left { (self.env + count - 1) % count } else { (self.env + 1) % count };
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
                NewField::Env | NewField::Feature => {}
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
            destinations: vec!["develop".into()],
        }
    }

    fn press(f: &mut WorkForm, code: KeyCode) -> FormResult {
        f.on_key(&Key::plain(code))
    }

    #[test]
    fn new_branch_from_a_source() {
        let mut f = WorkForm::new("TT-1".into(), "TK-0084", LastChoice { prefix: Some("fix"), ..Default::default() }, "{prefix}/{env}@{feature}");
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay), "nothing before the list arrives");
        f.list = Some(list());
        assert_eq!(f.branch_name(), "fix/dev@tk-0084", "the feature part is the task number");
        assert_eq!(f.field, NewField::Source, "the source is the first choice");
        assert_eq!((f.source_tag("develop"), f.source_tag("main")), (Some("destination"), Some("your checkout")));
        // ↓ picks the next source, the user's own checkout.
        press(&mut f, KeyCode::Down);
        assert_eq!(f.chosen_source().as_deref(), Some("main"));
        // The source is the only question: Enter makes the branch with the prefix and
        // the first environment, and the dialog shows only that name.
        assert!(!f.more);
        let FormResult::Submit(WorkChoice::New { source, branch, prefix }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!((source.as_str(), branch.as_str(), prefix.as_str()), ("main", "fix/dev@tk-0084", "fix"));

        // ↓ past the end of the list opens the prefix and environment, to change them.
        let mut f = WorkForm::new("TT-1".into(), "TK-0084", LastChoice { prefix: Some("fix"), ..Default::default() }, "{prefix}/{env}@{feature}");
        f.list = Some(list());
        f.source = 2;
        press(&mut f, KeyCode::Down);
        assert!(f.more && f.field == NewField::Prefix);
        // Enter steps Prefix → Env; it doesn't create before the last field.
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay));
        assert_eq!(f.field, NewField::Env);
        press(&mut f, KeyCode::Right);
        let FormResult::Submit(WorkChoice::New { branch, .. }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!(branch, "fix/stylent@tk-0084");

        // A name that exists already opens the prefix instead of making the branch.
        let mut f = WorkForm::new("TT-1".into(), "old", LastChoice { prefix: Some("feature"), ..Default::default() }, "{prefix}/{env}@{feature}");
        f.list = Some(list());
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay));
        assert!(f.more && f.field == NewField::Prefix && f.problem.as_deref().is_some_and(|p| p.contains("already exists")), "{:?}", f.problem);
    }

    #[test]
    fn existing_branch_asks_before_the_primary_checkout() {
        let mut f = WorkForm::new("TT-1".into(), "x", LastChoice::default(), "{prefix}/{env}@{feature}");
        f.list = Some(list());
        press(&mut f, KeyCode::Tab);
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay));
        assert!(f.confirm_primary);
        let FormResult::Submit(WorkChoice::Existing { branch, use_primary }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!((branch.as_str(), use_primary), ("main", true));

        let mut f = WorkForm::new("TT-1".into(), "x", LastChoice::default(), "{prefix}/{env}@{feature}");
        f.list = Some(list());
        press(&mut f, KeyCode::Tab);
        for c in "old".chars() {
            press(&mut f, KeyCode::Char(c));
        }
        let FormResult::Submit(WorkChoice::Existing { branch, .. }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!(branch, "feature/dev@old");
    }

    #[test]
    fn last_choices_are_picked_and_quick_start_submits() {
        let last = LastChoice { prefix: Some("fix"), source: Some("main"), env: Some("stylent") };
        let mut f = WorkForm::new("TT-1".into(), "TK-7", last.clone(), "{prefix}/{env}@{feature}");
        assert!(f.set_list(list()).is_none(), "the dialog: nothing submitted");
        assert_eq!((f.chosen_source().as_deref(), f.chosen_env().as_deref()), (Some("main"), Some("stylent")));

        let mut f = WorkForm::new("TT-1".into(), "TK-7", last, "{prefix}/{env}@{feature}");
        f.quick = true;
        let Some(Ok(WorkChoice::New { source, branch, prefix })) = f.set_list(list()) else { panic!() };
        assert_eq!((source.as_str(), branch.as_str(), prefix.as_str()), ("main", "fix/stylent@tk-7", "fix"));

        // Never made a branch here: quick start can't guess the source.
        let mut f = WorkForm::new("TT-1".into(), "TK-7", LastChoice::default(), "{prefix}/{env}@{feature}");
        f.quick = true;
        assert!(f.set_list(list()).unwrap().unwrap_err().contains("pick its source once"));
        // The source is gone.
        let mut f = WorkForm::new("TT-1".into(), "TK-7", LastChoice { source: Some("gone"), ..Default::default() }, "{prefix}/{env}@{feature}");
        f.quick = true;
        assert!(f.set_list(list()).unwrap().unwrap_err().contains("gone isn't a branch"));
        // The branch exists already.
        let mut f = WorkForm::new("TT-1".into(), "old", LastChoice { prefix: Some("feature"), source: Some("main"), env: Some("dev") }, "{prefix}/{env}@{feature}");
        f.quick = true;
        assert!(f.set_list(list()).unwrap().unwrap_err().contains("already exists"));
    }

    #[test]
    fn taken_names_are_refused() {
        let mut f = WorkForm::new("TT-1".into(), "old", LastChoice { prefix: Some("feature"), ..Default::default() }, "{prefix}/{env}@{feature}");
        f.list = Some(list());
        f.field = NewField::Env;
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay));
        assert!(f.problem.as_deref().unwrap().contains("already exists"));
    }

    #[test]
    fn shares_another_cards_worktree() {
        let mut f = WorkForm::new("TT-2".into(), "TT-2", LastChoice::default(), "{prefix}/{env}@{feature}");
        assert_eq!(f.tabs(), [WorkTab::New, WorkTab::Existing], "nothing to share: no Share tab");
        f.shares = vec![ShareOption { card: "TT-1".into(), code: "TT-1".into(), title: "Login".into(), branch: "feature/dev@tt-1".into(), with: vec![] }];
        press(&mut f, KeyCode::BackTab);
        assert_eq!(f.tab, WorkTab::Share, "BackTab goes round to the last tab");
        // It needs no branch list.
        let FormResult::Submit(WorkChoice::Share { card }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!(card, "TT-1");
        press(&mut f, KeyCode::Tab);
        assert_eq!(f.tab, WorkTab::New);
    }
}

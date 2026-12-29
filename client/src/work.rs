//! The workspace dialog (PLAN.md, Step 2, "Choosing the branch"): a new branch from a
//! source branch (option B), or an existing branch (option A).
//!
//! The dialog is made of sections: the tabs, then on the new-branch side where the branch
//! starts, its environment and its prefix (a clone's feature too), and on the others one
//! list. Tab and Shift+Tab go from section to section, and every other key acts only on the
//! section it is in; Enter makes the branch from any of them. The part of the name after
//! the prefix and environment is the task number, so the branch names the task.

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

/// The fields the user sets, in the order they are shown; the feature is the task number,
/// not typed (a clone's can be: see `WorkForm::fields`).
const FIELDS: [NewField; 3] = [NewField::Source, NewField::Env, NewField::Prefix];
const CLONE_FIELDS: [NewField; 4] = [NewField::Source, NewField::Env, NewField::Prefix, NewField::Feature];

#[derive(Debug, Clone)]
pub struct WorkForm {
    pub card: CardId,
    pub tab: WorkTab,
    /// `None` until the daemon sends the branches.
    pub list: Option<BranchList>,
    pub pattern: String,
    pub field: NewField,
    /// The keys are on the tabs, not in the section below them.
    pub on_tabs: bool,
    /// Typing narrows the source branches.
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
    /// Cloning `card` (`Y`): the branch is the clone's, made now; the clone stays where it goes.
    pub clone: bool,
    /// The column the clone goes to.
    pub clone_to: String,
    /// The original's branch, when cloning: the clone can't work on it.
    pub original_branch: Option<String>,
    /// The user typed the clone's feature: it is used as typed.
    pub feature_typed: bool,
    /// Made for planning: the card stays on Planning and its Planner starts in the worktree.
    pub plan: bool,
    /// Moving a card that has a worktree of its own it hasn't used yet (PLAN-36): the
    /// dialog offers only to keep it (this branch, the first row) or to join another
    /// card's worktree.
    pub keep: Option<String>,
    /// Where the card was moving to, for the "keep" row: the board and the place in it.
    pub keep_move: Option<(String, Option<u32>)>,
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
    /// The card keeps the worktree it has (see `WorkForm::keep`): it just moves.
    Keep,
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
            on_tabs: false,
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
            clone_to: tasktrail_core::model::PLANNING.to_string(),
            original_branch: None,
            feature_typed: false,
            plan: false,
            keep: None,
            keep_move: None,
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

    /// The fields in order: a clone's feature can be typed too.
    pub fn fields(&self) -> &'static [NewField] {
        if self.clone {
            &CLONE_FIELDS
        } else {
            &FIELDS
        }
    }

    fn name_with(&self, feature: &str) -> String {
        let parts = BranchParts { prefix: self.prefix.text(), env: self.chosen_env(), feature: feature.to_string() };
        naming::build(&self.pattern, &parts)
    }

    fn taken(&self, name: &str) -> bool {
        self.list.as_ref().is_some_and(|l| l.branches.iter().any(|b| b.name == name))
    }

    /// The branch's feature part. A clone's is the original's task number, so its commits
    /// are tagged with the same task; while that name is taken (the original's branch is
    /// still there), the source branch is added to it: `tt-1-client-b`, then `-2`, `-3`.
    pub fn feature_text(&self) -> String {
        let base = self.feature.text();
        if !self.clone || self.feature_typed || !self.taken(&self.name_with(&base)) {
            return base;
        }
        let source = self.chosen_source().map(|s| naming::feature_from(s.trim_start_matches("origin/"))).unwrap_or_default();
        let first = if source.is_empty() { base.clone() } else { format!("{base}-{source}") };
        let mut candidate = first.clone();
        let mut n = 2;
        while self.taken(&self.name_with(&candidate)) && n < 100 {
            candidate = format!("{first}-{n}");
            n += 1;
        }
        candidate
    }

    /// The branch option B makes.
    pub fn branch_name(&self) -> String {
        self.name_with(&self.feature_text())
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
        if self.clone && self.original_branch.as_deref() == Some(name.as_str()) {
            return Some(format!("{name} is the original's own branch: the clone needs a branch of its own; change the feature or the prefix"));
        }
        if list.branches.iter().any(|b| b.name == name) {
            if self.clone {
                return Some(format!("{name} already exists: change the feature or the prefix, or use it under Existing branch"));
            }
            return Some(format!("{name} already exists: change the prefix, or pick it under Existing branch"));
        }
        if self.clone && self.feature_text().trim().is_empty() {
            return Some("type the feature part of the clone's branch name".into());
        }
        None
    }

    pub fn on_key(&mut self, key: &Key) -> FormResult {
        self.problem = None;
        match key.code {
            KeyCode::Esc => return FormResult::Cancel,
            KeyCode::Tab | KeyCode::BackTab => {
                self.next_section(key.code == KeyCode::BackTab);
                return FormResult::Stay;
            }
            _ if self.on_tabs => {
                let tabs = self.tabs();
                let at = tabs.iter().position(|t| *t == self.tab).unwrap_or(0);
                match key.code {
                    KeyCode::Left => self.pick_tab(tabs[(at + tabs.len() - 1) % tabs.len()]),
                    KeyCode::Right => self.pick_tab(tabs[(at + 1) % tabs.len()]),
                    KeyCode::Down | KeyCode::Enter => self.next_section(false),
                    _ => {}
                }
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

    /// Shows another tab; the keys stay where they are (on the tabs, or in its section).
    pub fn pick_tab(&mut self, tab: WorkTab) {
        self.tab = tab;
        self.confirm_primary = false;
        self.problem = None;
    }

    /// Puts the keys in a section of the new-branch side. An environment can't be picked
    /// when there are none.
    pub fn go_to(&mut self, field: NewField) {
        if self.sections().contains(&field) {
            self.field = field;
            self.on_tabs = false;
        }
    }

    /// The sections of the new-branch side that the keys can be in.
    fn sections(&self) -> Vec<NewField> {
        let has_env = !self.environments().is_empty();
        self.fields().iter().copied().filter(|f| *f != NewField::Env || has_env).collect()
    }

    /// Tab, and Shift+Tab (`back`): the next section, round through the tabs.
    fn next_section(&mut self, back: bool) {
        self.confirm_primary = false;
        // The other tabs have one section: their list.
        let sections = if self.tab == WorkTab::New { self.sections() } else { vec![self.field] };
        // The tabs are a stop when there is another one to go to.
        let tabs = usize::from(self.tabs().len() > 1);
        let count = sections.len() + tabs;
        let at = if self.on_tabs { 0 } else { sections.iter().position(|f| *f == self.field).unwrap_or(0) + tabs };
        let next = if back { at + count - 1 } else { at + 1 } % count;
        self.on_tabs = next < tabs;
        if !self.on_tabs {
            self.field = sections[next - tabs];
        }
    }

    /// The tabs shown: Share only when there is a worktree to share.
    pub fn tabs(&self) -> Vec<WorkTab> {
        if self.keep.is_some() {
            return vec![WorkTab::Share];
        }
        let mut t = vec![WorkTab::New, WorkTab::Existing];
        if !self.shares.is_empty() {
            t.push(WorkTab::Share);
        }
        t
    }

    /// The rows of the Share tab: keeping its own worktree first, when it has one.
    pub fn share_rows(&self) -> usize {
        self.shares.len() + usize::from(self.keep.is_some())
    }

    /// The card whose worktree the selected row joins; `None` on the "keep" row.
    pub fn share_pick(&self) -> Option<&ShareOption> {
        let skip = usize::from(self.keep.is_some());
        self.share.checked_sub(skip).and_then(|i| self.shares.get(i))
    }

    fn on_key_share(&mut self, key: &Key) -> FormResult {
        match key.code {
            KeyCode::Up => self.share = self.share.saturating_sub(1),
            KeyCode::Down => self.share = (self.share + 1).min(self.share_rows().saturating_sub(1)),
            KeyCode::Enter => match self.share_pick() {
                Some(s) => return FormResult::Submit(WorkChoice::Share { card: s.card.clone() }),
                None if self.keep.is_some() && self.share == 0 => return FormResult::Keep,
                None => self.problem = Some("no other card has a worktree to share".into()),
            },
            _ => {}
        }
        FormResult::Stay
    }

    fn on_key_new(&mut self, key: &Key) -> FormResult {
        match key.code {
            // Enter makes the branch from any section. When it can't, the keys go where
            // that can be put right.
            KeyCode::Enter => {
                let Some(p) = self.new_problem() else { return FormResult::Submit(self.new_choice()) };
                if self.chosen_source().is_none() {
                    self.field = NewField::Source;
                } else if self.prefix.text().trim().is_empty() {
                    self.field = NewField::Prefix;
                } else if matches!(self.field, NewField::Source | NewField::Env) {
                    // A clone changes its feature; another task its prefix.
                    self.field = if self.clone { NewField::Feature } else { NewField::Prefix };
                }
                self.problem = Some(p);
            }
            // In the list ↑↓ move the pick, and stop at its ends; the other sections are one
            // line each, so there they go to the one above or below.
            KeyCode::Up if self.field == NewField::Source => self.source = self.source.saturating_sub(1),
            KeyCode::Down if self.field == NewField::Source => self.source = (self.source + 1).min(self.source_matches().len().saturating_sub(1)),
            KeyCode::Up => self.next_section(true),
            KeyCode::Down if self.sections().last() != Some(&self.field) => self.next_section(false),
            KeyCode::Down => {}
            KeyCode::Left | KeyCode::Right if self.field == NewField::Env => {
                let count = self.environments().len();
                if count > 0 {
                    self.env = if key.code == KeyCode::Left { (self.env + count - 1) % count } else { (self.env + 1) % count };
                }
            }
            _ => match self.field {
                NewField::Source => {
                    let before = self.source_filter.text();
                    self.source_filter.on_key(key);
                    if self.source_filter.text() != before {
                        self.source = 0;
                    }
                }
                NewField::Prefix => {
                    self.prefix.on_key(key);
                }
                NewField::Feature if self.clone => {
                    if !self.feature_typed {
                        // What it showed is what gets edited.
                        self.feature = TextInput::new(&self.feature_text());
                        self.feature_typed = true;
                    }
                    self.feature.on_key(key);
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
                if self.clone && self.original_branch.as_deref() == Some(b.name.as_str()) {
                    self.problem = Some(format!("{} is the original's own branch: the clone needs another one", b.name));
                    return FormResult::Stay;
                }
                if b.in_primary && !self.confirm_primary {
                    self.confirm_primary = true;
                    return FormResult::Stay;
                }
                return FormResult::Submit(WorkChoice::Existing { branch: b.name, use_primary: b.in_primary });
            }
            _ => {
                let before = self.filter.text();
                self.filter.on_key(key);
                if self.filter.text() != before {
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

    /// A clone of TT-1, whose branch feature/tt-1 still exists, onto client-b.
    fn clone_form() -> WorkForm {
        let mut f = WorkForm::new("TT-1".into(), "TT-1", LastChoice { prefix: Some("feature"), ..Default::default() }, "{prefix}/{feature}");
        f.clone = true;
        f.original_branch = Some("feature/tt-1".into());
        let entry = |name: &str| BranchEntry { name: name.into(), remote_only: false, worktree: None, in_primary: name == "main", card: None };
        f.list = Some(BranchList {
            branches: vec![entry("main"), entry("client-b"), entry("feature/tt-1"), entry("feature/tt-1-client-b")],
            environments: vec![],
            sources: vec!["main".into(), "client-b".into(), "origin/client-c".into()],
            primary_branch: Some("main".into()),
            destinations: vec![],
        });
        f
    }

    #[test]
    fn a_clone_gets_a_branch_of_its_own() {
        let mut f = clone_form();
        // From client-c: the original's code with the source added, as the name is taken.
        f.source = 2;
        assert_eq!(f.branch_name(), "feature/tt-1-client-c");
        let FormResult::Submit(WorkChoice::New { branch, source, .. }) = press(&mut f, KeyCode::Enter) else { panic!("{:?}", f.problem) };
        assert_eq!((branch.as_str(), source.as_str()), ("feature/tt-1-client-c", "origin/client-c"));
        // From client-b, whose suffixed name is taken too: a number follows.
        let mut f = clone_form();
        f.source = 1;
        assert_eq!(f.branch_name(), "feature/tt-1-client-b-2");
    }

    #[test]
    fn a_clones_feature_can_be_typed_and_never_the_originals_branch() {
        let mut f = clone_form();
        f.source = 1;
        // The clone's sections end with the feature, after the prefix; there are no
        // environments to stop at.
        press(&mut f, KeyCode::Tab);
        assert_eq!(f.field, NewField::Prefix);
        press(&mut f, KeyCode::Tab);
        assert_eq!(f.field, NewField::Feature);
        for _ in 0.."client-b-2".len() + 1 {
            press(&mut f, KeyCode::Backspace);
        }
        assert_eq!(f.feature.text(), "tt-1");
        let problem = f.new_problem().unwrap();
        assert!(problem.contains("original's own branch") && problem.contains("change the feature"), "{problem}");
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay));
        for c in "-b".chars() {
            press(&mut f, KeyCode::Char(c));
        }
        let FormResult::Submit(WorkChoice::New { branch, .. }) = press(&mut f, KeyCode::Enter) else { panic!("{:?}", f.problem) };
        assert_eq!(branch, "feature/tt-1-b");
        // Under Existing branch, the original's is refused.
        let mut f = clone_form();
        f.pick_tab(WorkTab::Existing);
        for c in "feature/tt-1".chars() {
            press(&mut f, KeyCode::Char(c));
        }
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay));
        assert!(f.problem.as_deref().is_some_and(|p| p.contains("original's own branch")), "{:?}", f.problem);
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
        // Enter makes the branch, with the prefix and the first environment.
        let FormResult::Submit(WorkChoice::New { source, branch, prefix }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!((source.as_str(), branch.as_str(), prefix.as_str()), ("main", "fix/dev@tk-0084", "fix"));

        // Set in any section, in any order, and made from the one the keys are in.
        let mut f = WorkForm::new("TT-1".into(), "TK-0084", LastChoice { prefix: Some("fix"), ..Default::default() }, "{prefix}/{env}@{feature}");
        f.list = Some(list());
        press(&mut f, KeyCode::Tab);
        press(&mut f, KeyCode::Right);
        let FormResult::Submit(WorkChoice::New { branch, .. }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!(branch, "fix/stylent@tk-0084");

        // A name that exists already goes to the prefix instead of making the branch.
        let mut f = WorkForm::new("TT-1".into(), "old", LastChoice { prefix: Some("feature"), ..Default::default() }, "{prefix}/{env}@{feature}");
        f.list = Some(list());
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay));
        assert!(f.field == NewField::Prefix && f.problem.as_deref().is_some_and(|p| p.contains("already exists")), "{:?}", f.problem);
    }

    #[test]
    fn each_section_is_reached_and_changed_on_its_own() {
        let mut f = WorkForm::new("TT-1".into(), "TK-0084", LastChoice { prefix: Some("fix"), ..Default::default() }, "{prefix}/{env}@{feature}");
        f.list = Some(list());
        let at = |f: &WorkForm| (f.on_tabs, f.field);
        // Tab goes through them and round; Shift+Tab the other way.
        let round = [(false, NewField::Env), (false, NewField::Prefix), (true, NewField::Prefix), (false, NewField::Source)];
        for want in round {
            press(&mut f, KeyCode::Tab);
            assert_eq!(at(&f), want);
        }
        for want in [(true, NewField::Source), (false, NewField::Prefix), (false, NewField::Env), (false, NewField::Source)] {
            press(&mut f, KeyCode::BackTab);
            assert_eq!(at(&f), want);
        }
        assert_eq!(f.tab, WorkTab::New, "Tab doesn't leave the new branch");
        // The list keeps ↑↓ and ←→ to itself: no other section changes under them.
        for _ in 0..5 {
            press(&mut f, KeyCode::Down);
        }
        press(&mut f, KeyCode::Right);
        assert_eq!((at(&f), f.source, f.env), ((false, NewField::Source), 2, 0));
        // A long list needn't be walked to get past it, and its pick stays.
        press(&mut f, KeyCode::Tab);
        press(&mut f, KeyCode::Left);
        assert_eq!((f.source, f.chosen_env().as_deref()), (2, Some("stylent")));
        // The one-line sections also go up and down.
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Down);
        assert_eq!(at(&f), (false, NewField::Prefix));
        press(&mut f, KeyCode::Up);
        press(&mut f, KeyCode::Up);
        assert_eq!(at(&f), (false, NewField::Source));
        // Without environments there is nothing to stop at.
        f.list.as_mut().unwrap().environments.clear();
        press(&mut f, KeyCode::Tab);
        assert_eq!(at(&f), (false, NewField::Prefix));
        f.go_to(NewField::Env);
        assert_eq!(at(&f), (false, NewField::Prefix));
        // Moving a card that has a worktree offers one list: Tab has nowhere to go.
        f.keep = Some("feature/x".into());
        f.tab = WorkTab::Share;
        press(&mut f, KeyCode::Tab);
        assert!(!f.on_tabs);
    }

    #[test]
    fn existing_branch_asks_before_the_primary_checkout() {
        let mut f = WorkForm::new("TT-1".into(), "x", LastChoice::default(), "{prefix}/{env}@{feature}");
        f.list = Some(list());
        f.pick_tab(WorkTab::Existing);
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay));
        assert!(f.confirm_primary);
        let FormResult::Submit(WorkChoice::Existing { branch, use_primary }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!((branch.as_str(), use_primary), ("main", true));

        let mut f = WorkForm::new("TT-1".into(), "x", LastChoice::default(), "{prefix}/{env}@{feature}");
        f.list = Some(list());
        f.pick_tab(WorkTab::Existing);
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
    fn a_card_with_its_own_worktree_keeps_it_or_joins_another() {
        let mut f = WorkForm::new("TT-2".into(), "TT-2", LastChoice::default(), "{prefix}/{feature}");
        f.shares = vec![ShareOption { card: "TT-1".into(), code: "TT-1".into(), title: "Login".into(), branch: "feature/tt-1".into(), with: vec![] }];
        f.keep = Some("feature/tt-2".into());
        f.tab = WorkTab::Share;
        assert_eq!(f.tabs(), [WorkTab::Share], "only keep or join");
        assert_eq!(f.share_rows(), 2);
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Keep), "the first row keeps its own");
        press(&mut f, KeyCode::Down);
        press(&mut f, KeyCode::Down);
        let FormResult::Submit(WorkChoice::Share { card }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!(card, "TT-1");
    }

    #[test]
    fn shares_another_cards_worktree() {
        let mut f = WorkForm::new("TT-2".into(), "TT-2", LastChoice::default(), "{prefix}/{env}@{feature}");
        assert_eq!(f.tabs(), [WorkTab::New, WorkTab::Existing], "nothing to share: no Share tab");
        f.shares = vec![ShareOption { card: "TT-1".into(), code: "TT-1".into(), title: "Login".into(), branch: "feature/dev@tt-1".into(), with: vec![] }];
        press(&mut f, KeyCode::BackTab);
        press(&mut f, KeyCode::Left);
        assert_eq!((f.tab, f.on_tabs), (WorkTab::Share, true), "← goes round to the last tab");
        // It needs no branch list. Enter on the tabs only goes into the list.
        assert!(matches!(press(&mut f, KeyCode::Enter), FormResult::Stay));
        let FormResult::Submit(WorkChoice::Share { card }) = press(&mut f, KeyCode::Enter) else { panic!() };
        assert_eq!(card, "TT-1");
        press(&mut f, KeyCode::Tab);
        press(&mut f, KeyCode::Right);
        assert_eq!(f.tab, WorkTab::New);
    }
}

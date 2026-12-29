//! The "add a column" dialog: a branch column (pick one of the repo's branches; cards
//! moved there merge into it) or a regular column (a name, for the user's own workflow).

use tasktrail_core::cardwork::{Answer, Group};
use tasktrail_core::permissions::{GitLevel, ReadLevel, ShellLevel, WriteLevel};
use tasktrail_proto::{Board, BoardId, BoardKind, BoardSetup, BranchEntry, BranchNeed, ReturnRule, RulesFile};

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

/// The rows of a column's settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardField {
    Name,
    Branch,
    Return,
    /// Which agent does this column's job.
    Agent,
    /// One restriction of the column's own, by its place in [`LIMITS`].
    Limit(usize),
}

/// The restrictions a column can have, with what each can be; the first is no limit.
pub const LIMITS: [(&str, &[&str]); 12] = [
    ("Files", &["no limit", "worktree only", "only plan/review"]),
    ("Reading", &["no limit", "project only"]),
    ("Secrets", &["no limit", "not read"]),
    ("Commands", &["no limit", "read and test", "read-only"]),
    ("Git", &["no limit", "merge", "commit", "read-only"]),
    ("Web", &["no limit", "off"]),
    ("Make cards", &["no limit", "you approve", "no"]),
    ("Edit cards", &["no limit", "you approve", "no"]),
    ("Move cards", &["no limit", "you approve", "no"]),
    ("Run on cards", &["no limit", "you approve", "no"]),
    ("Merge cards", &["no limit", "you approve", "no"]),
    ("Remove cards", &["no limit", "you approve", "no"]),
];

const WRITE: [Option<WriteLevel>; 3] = [None, Some(WriteLevel::Worktree), Some(WriteLevel::Notes)];
const READ: [Option<ReadLevel>; 2] = [None, Some(ReadLevel::Project)];
const ALLOW: [Option<bool>; 2] = [None, Some(false)];
const SHELL: [Option<ShellLevel>; 3] = [None, Some(ShellLevel::Test), Some(ShellLevel::Read)];
const GIT: [Option<GitLevel>; 4] = [None, Some(GitLevel::Merge), Some(GitLevel::Commit), Some(GitLevel::Read)];
const ANSWER: [Option<Answer>; 3] = [None, Some(Answer::Ask), Some(Answer::No)];
const ACTIONS: [Group; 6] = [Group::Create, Group::Edit, Group::Move, Group::Run, Group::Merge, Group::Remove];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoardResult {
    Stay,
    Cancel,
    Submit { name: String, setup: BoardSetup },
}

/// A column's settings (`,` on the board, PLAN-47).
#[derive(Debug, Clone)]
pub struct BoardForm {
    pub board: BoardId,
    pub name: TextInput,
    pub branch: BranchNeed,
    pub returns: ReturnRule,
    /// The agent given this column's job; `None`: the column's own.
    pub agent: Option<String>,
    /// The user's agents, to choose from.
    pub agents: Vec<String>,
    pub field: BoardField,
    /// The board as it came, to tell which values it can have and what it starts with.
    pub of: Board,
    /// The restrictions shown: its own, else what it starts with.
    pub rules: tasktrail_core::rules::RoleRules,
    /// The user changed a restriction: they are the column's own now.
    pub limited: bool,
}

impl BoardForm {
    pub fn new(board: &Board, agents: Vec<String>) -> BoardForm {
        let mut form = BoardForm {
            board: board.id.clone(),
            name: TextInput::new(&board.name),
            branch: board.branch_need(),
            returns: board.returns(),
            agent: board.setup.agent.clone(),
            agents,
            field: BoardField::Name,
            of: board.clone(),
            rules: board.setup.rules.as_deref().cloned().unwrap_or_else(|| tasktrail_core::board_rules::starting(&board.kind, &RulesFile::defaults(), None)),
            limited: false,
        };
        if !form.renames() {
            form.field = BoardField::Branch;
        }
        form
    }

    /// An agent's column is named in its rules.
    pub fn renames(&self) -> bool {
        !matches!(self.of.kind, BoardKind::Agent { .. })
    }

    pub fn fields(&self) -> Vec<BoardField> {
        let mut out = vec![BoardField::Branch, BoardField::Return];
        if self.renames() {
            out.insert(0, BoardField::Name);
        }
        if self.of.takes_agent() {
            out.push(BoardField::Agent);
        }
        out.extend((0..LIMITS.len()).map(BoardField::Limit));
        out
    }

    /// The Branch values this board can have.
    pub fn branches(&self) -> Vec<BranchNeed> {
        BranchNeed::ALL.into_iter().filter(|n| self.of.branch_problem(*n).is_none()).collect()
    }

    pub fn setup(&self) -> BoardSetup {
        // Only what differs from what such a board starts with is kept.
        let plain = Board { setup: BoardSetup::default(), ..self.of.clone() };
        BoardSetup {
            branch: (self.branch != plain.branch_need()).then_some(self.branch),
            returns: (self.returns != plain.returns()).then_some(self.returns),
            agent: self.agent.clone(),
            rules: if self.limited { Some(Box::new(self.rules.clone())) } else { self.of.setup.rules.clone() },
        }
    }

    /// Where restriction `i` stands among its values.
    pub fn limit_at(&self, i: usize) -> usize {
        fn at<T: PartialEq + Copy>(all: &[Option<T>], now: Option<T>) -> usize {
            all.iter().position(|x| *x == now).unwrap_or(0)
        }
        let p = &self.rules.permissions;
        match i {
            0 => at(&WRITE, p.write),
            1 => at(&READ, p.read),
            2 => at(&ALLOW, p.secrets),
            3 => at(&SHELL, p.shell),
            4 => at(&GIT, p.git),
            5 => at(&ALLOW, p.web),
            _ => {
                let mut cards = self.rules.cards.clone();
                at(&ANSWER, cards.group_mut(ACTIONS[i - 6]).and_then(|a| *a))
            }
        }
    }

    fn set_limit(&mut self, i: usize, back: bool) {
        let n = LIMITS[i].1.len();
        let to = (self.limit_at(i) + if back { n - 1 } else { 1 }) % n;
        let p = &mut self.rules.permissions;
        match i {
            0 => p.write = WRITE[to],
            1 => p.read = READ[to],
            2 => p.secrets = ALLOW[to],
            3 => p.shell = SHELL[to],
            4 => p.git = GIT[to],
            5 => p.web = ALLOW[to],
            _ => {
                if let Some(slot) = self.rules.cards.group_mut(ACTIONS[i - 6]) {
                    *slot = ANSWER[to];
                }
            }
        }
        self.limited = true;
    }

    pub fn on_key(&mut self, key: &Key) -> BoardResult {
        let fields = self.fields();
        let at = fields.iter().position(|f| *f == self.field).unwrap_or(0);
        match key.code {
            KeyCode::Esc => return BoardResult::Cancel,
            KeyCode::Enter => return BoardResult::Submit { name: self.name.text().trim().to_string(), setup: self.setup() },
            KeyCode::Tab | KeyCode::Down => self.field = fields[(at + 1) % fields.len()],
            KeyCode::BackTab | KeyCode::Up => self.field = fields[(at + fields.len() - 1) % fields.len()],
            _ if self.field == BoardField::Name => {
                self.name.on_key(key);
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => {
                let back = key.code == KeyCode::Left;
                match self.field {
                    BoardField::Branch => self.branch = cycle(&self.branches(), self.branch, back),
                    BoardField::Return => self.returns = cycle(&ReturnRule::ALL, self.returns, back),
                    BoardField::Limit(i) => self.set_limit(i, back),
                    BoardField::Agent => {
                        let mut all = vec![None];
                        all.extend(self.agents.iter().cloned().map(Some));
                        // One that was removed from the rules stays choosable until changed.
                        if !all.contains(&self.agent) {
                            all.push(self.agent.clone());
                        }
                        let at = all.iter().position(|a| *a == self.agent).unwrap_or(0);
                        self.agent = all[(at + if back { all.len() - 1 } else { 1 }) % all.len()].clone();
                    }
                    BoardField::Name => {}
                }
            }
            _ => {}
        }
        BoardResult::Stay
    }
}

fn cycle<T: Copy + PartialEq>(all: &[T], now: T, back: bool) -> T {
    let n = all.len();
    match all.iter().position(|x| *x == now) {
        Some(i) => all[if back { (i + n - 1) % n } else { (i + 1) % n }],
        None => all.first().copied().unwrap_or(now),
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
    fn a_columns_settings_keep_only_what_differs() {
        let board = Board { id: "planning".into(), name: "Planning".into(), kind: BoardKind::Planning, card_ids: vec![], minimized: false, setup: Default::default() };
        let mut f = BoardForm::new(&board, vec![]);
        assert_eq!(f.setup(), BoardSetup::default());
        f.on_key(&Key::plain(KeyCode::Tab));
        f.on_key(&Key::plain(KeyCode::Right));
        assert_eq!(f.branch, BranchNeed::NotNeeded, "Planning never requires one");
        f.on_key(&Key::plain(KeyCode::Down));
        f.on_key(&Key::plain(KeyCode::Right));
        let BoardResult::Submit { name, setup } = f.on_key(&Key::plain(KeyCode::Enter)) else { panic!() };
        assert_eq!((name.as_str(), setup.branch, setup.returns), ("Planning", Some(BranchNeed::NotNeeded), Some(ReturnRule::NeverOnceLeft)));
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

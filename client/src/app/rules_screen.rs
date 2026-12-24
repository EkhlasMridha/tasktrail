//! The settings screen's Agent rules tab (PLAN.md, 23.2 and 25): for each agent, where it
//! works, its job, its permissions as checkboxes and choices, its card moves, and the
//! advanced rules written by hand; for all projects or for this one, and a box to test a call.

use tasktrail_core::cardwork::{Answer, CardWork, Group, Work};
use tasktrail_core::access::{self, Access, Act, Allow, Level, Mode};
use tasktrail_core::model::{Board, BoardKind};
use tasktrail_core::rules::{
    self, Arrival, CustomAgent, GitLevel, Moves, Permissions, Places, ReadLevel, Rule, RuleKind, RulesFile, RulesRole, ShellLevel, WriteLevel,
};
use tasktrail_proto::{ClientMsg, RulesView};

use super::{App, Dialog, Effect, InputPurpose};
use crate::keys::{Key, KeyCode};
use crate::text::TextInput;

/// One of an agent's basic permissions, a row of the tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Perm {
    Write,
    Read,
    Secrets,
    Shell,
    Git,
    Web,
}

impl Perm {
    pub const ALL: [Perm; 6] = [Perm::Write, Perm::Read, Perm::Secrets, Perm::Shell, Perm::Git, Perm::Web];

    pub fn label(self) -> &'static str {
        match self {
            Perm::Write => "Can change files in",
            Perm::Read => "Can read files in",
            Perm::Secrets => "Can read secret files (.env, keys)",
            Perm::Shell => "Can run",
            Perm::Git => "Can use git to",
            Perm::Web => "Can use the web (open pages, search)",
        }
    }

    /// What the bottom line says about it.
    pub fn help(self) -> &'static str {
        match self {
            Perm::Write => "Where it may create, change or delete files. TaskTrail stops the rest and tells it why.",
            Perm::Read => "\"The project only\" = the repo, the task's worktree and the card's folder.",
            Perm::Secrets => "Off: it is stopped and told to ask you for what it needs.",
            Perm::Shell => "Which terminal commands run. Pipes and && are checked part by part.",
            Perm::Git => "On its task branch. No agent ever pushes; you push.",
            Perm::Web => "Off: it works only from the code and the card (the task's own app still opens).",
        }
    }

    /// Whether `p` has this one set.
    fn is_set(self, p: &Permissions) -> bool {
        match self {
            Perm::Write => p.write.is_some(),
            Perm::Read => p.read.is_some(),
            Perm::Secrets => p.secrets.is_some(),
            Perm::Shell => p.shell.is_some(),
            Perm::Git => p.git.is_some(),
            Perm::Web => p.web.is_some(),
        }
    }

    fn unset(self, p: &mut Permissions) {
        match self {
            Perm::Write => p.write = None,
            Perm::Read => p.read = None,
            Perm::Secrets => p.secrets = None,
            Perm::Shell => p.shell = None,
            Perm::Git => p.git = None,
            Perm::Web => p.web = None,
        }
    }

    /// Sets the value after (or before) the one in effect; a checkbox flips.
    fn step(self, p: &mut Permissions, effective: &Permissions, forward: bool) {
        fn next<T: Copy + PartialEq>(all: &[T], now: T, forward: bool) -> T {
            let at = all.iter().position(|x| *x == now).unwrap_or(0);
            all[if forward { (at + 1) % all.len() } else { (at + all.len() - 1) % all.len() }]
        }
        let r = effective.resolve();
        match self {
            Perm::Write => p.write = Some(next(&WriteLevel::ALL, r.write, forward)),
            Perm::Read => p.read = Some(next(&ReadLevel::ALL, r.read, forward)),
            Perm::Secrets => p.secrets = Some(!r.secrets),
            Perm::Shell => p.shell = Some(next(&ShellLevel::ALL, r.shell, forward)),
            Perm::Git => p.git = Some(next(&GitLevel::ALL, r.git, forward)),
            Perm::Web => p.web = Some(!r.web),
        }
    }
}

/// One of the card-move choices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MoveOpt {
    /// Moves the card on when done.
    Next,
    /// Starts by itself when a card arrives.
    Start,
    /// The Worker starts again by itself when the Reviewer sends the card back (29.9).
    SendBack,
    /// May send the card back to this earlier board (`planning`, `wip`, `review`).
    Back(String),
}

/// The lists of an agent's access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    /// Files and folders, each with what it may do with them.
    Path,
    Command,
    Tool,
    BlockCommand,
}

impl ListKind {
    pub fn add_label(self) -> &'static str {
        match self {
            ListKind::Path => "+ add a file or folder",
            ListKind::Command => "+ allow a command",
            ListKind::Tool => "+ allow another tool",
            ListKind::BlockCommand => "+ block a command",
        }
    }

    /// What an entry of it says beside its text.
    pub fn says(self) -> &'static str {
        match self {
            ListKind::Path => "",
            ListKind::Command => "may run",
            ListKind::Tool => "may be used",
            ListKind::BlockCommand => "never runs",
        }
    }

    fn title(self) -> &'static str {
        match self {
            ListKind::Path => "A file or folder, e.g. src, docs/api.md or **/*.pem (. is all of the project)",
            ListKind::Command => "A command that may run, e.g. npm test (with * at the end: any arguments)",
            ListKind::Tool => "A tool that may be used, e.g. mcp__github__*",
            ListKind::BlockCommand => "A command that never runs, e.g. npm install",
        }
    }

    fn list(self, a: &mut Access) -> Option<&mut Vec<String>> {
        match self {
            ListKind::Path => None,
            ListKind::Command => Some(&mut a.commands),
            ListKind::Tool => Some(&mut a.tools),
            ListKind::BlockCommand => Some(&mut a.block_commands),
        }
    }
}

/// One line of the Rules tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RulesRow {
    /// A section's title; not selectable.
    Heading(&'static str),
    /// One of TaskTrail's own agents: the board it always works on.
    Board(String),
    /// One of the user's agents: a column agent (`column`) or a card agent.
    Type { column: bool, own: bool },
    /// A column agent: the column it works in; `own`: set in the shown file.
    Column { column: String, own: bool },
    /// A column agent: after Work in Progress (`wip`) or after Review (`review`).
    Place { after: String, own: bool },
    /// The agent's own instructions file (`agents\<agent>.md`); `yours`: it has steps in it.
    OwnFile { path: String, yours: bool },
    Job(String),
    /// A permission: the value in effect, as shown; `on` for a checkbox; `own`: set in the
    /// shown file.
    Perm { perm: Perm, value: String, on: Option<bool>, own: bool },
    /// What the agent may do where nothing below says otherwise.
    Access { mode: Mode, own: bool },
    /// The titles over the files' checkboxes; not selectable.
    FilesHead,
    /// A file or folder with what may be done with it, at `index` of `Access::files`;
    /// `boxes`: with a checkbox for each action too.
    File { index: usize, file: Allow, boxes: bool },
    /// An entry of one of the access list's other lists.
    Listed { kind: ListKind, index: usize, text: String },
    AddListed(ListKind),
    /// What the agent does to cards; `fine`: single settings differ from it.
    Cards { work: Work, fine: bool, open: bool, own: bool },
    /// One of the single settings under it.
    CardGroup { group: Group, answer: Answer, own: bool },
    /// Whether "yes" counts for every card, or its own and that card's parts.
    CardScope { every: bool, own: bool },
    /// A card-move checkbox; `own`: the moves are set in the shown file.
    Move { opt: MoveOpt, label: String, on: bool, own: bool },
    /// An advanced rule of the shown file, at `index` in its list.
    Rule { index: usize, rule: Rule },
    AddRule,
}

impl RulesRow {
    pub fn selectable(&self) -> bool {
        !matches!(self, RulesRow::Heading(_) | RulesRow::FilesHead)
    }

    /// Whether ←→ change it (on other rows they switch tabs).
    pub fn steps(&self) -> bool {
        matches!(self, RulesRow::Type { .. } | RulesRow::Column { .. } | RulesRow::Place { .. } | RulesRow::Perm { .. } | RulesRow::Access { .. } | RulesRow::File { .. } | RulesRow::Move { .. } | RulesRow::Cards { .. } | RulesRow::CardGroup { .. } | RulesRow::CardScope { .. })
    }

    /// A checkbox: on or off.
    pub fn check(&self) -> Option<bool> {
        match self {
            RulesRow::Perm { on, .. } => *on,
            RulesRow::Move { on, .. } => Some(*on),
            _ => None,
        }
    }

    /// What the bottom line says about the row.
    pub fn help(&self) -> String {
        match self {
            RulesRow::Heading(_) | RulesRow::FilesHead => String::new(),
            RulesRow::Access { mode: Mode::Everything, .. } => "No limits but the ones you add below. It still can't push, or change TaskTrail's own files.".into(),
            RulesRow::Access { mode: Mode::Choices, .. } => "The permissions below decide. The files and commands you add here are limited further.".into(),
            RulesRow::Access { mode: Mode::Listed, .. } => "Everything not listed here is stopped. Always allowed: reading the card's folder, and TaskTrail's own commands.".into(),
            RulesRow::File { boxes: true, .. } => "←→ sets what it may do; 1 2 3 4 tick one action. A folder counts with all in it; no access always wins.".into(),
            RulesRow::File { .. } => "←→ no access, or read only. A folder counts with all in it.".into(),
            RulesRow::Listed { kind: ListKind::Command, .. } => "TaskTrail can't see what a program does; files it changes outside the list are found when the agent is done.".into(),
            RulesRow::Listed { .. } => "Enter edits, d removes.".into(),
            RulesRow::AddListed(kind) => format!("{}.", kind.title()),
            RulesRow::Board(_) => "TaskTrail's own agents always work on their own board. Press a to add a column agent or a card agent.".into(),
            RulesRow::Type { column: true, .. } => "It has a column of its own and works on each card that lands there. ←→ makes it a card agent.".into(),
            RulesRow::Type { column: false, .. } => "No column: give it a card with @, or every card of a column without an agent. ←→ makes it a column agent.".into(),
            RulesRow::Column { .. } => "A column of its own, or one of yours: its cards come along. Enter renames its own.".into(),
            RulesRow::Place { .. } => "Where its column sits: after Work in Progress or after Review. K J: before or after your other column agents there.".into(),
            RulesRow::OwnFile { yours: true, .. } => "Your steps for this agent: they replace TaskTrail's job and the extra instructions below. Enter (or i) opens the file.".into(),
            RulesRow::OwnFile { yours: false, .. } => "Write this agent's steps in a Markdown file of your own: they replace TaskTrail's job. Enter (or i) opens it in your editor.".into(),
            RulesRow::Job(_) => "Added to the agent's first message, in your words. Enter types them.".into(),
            RulesRow::Perm { perm, .. } => perm.help().into(),
            RulesRow::Cards { work: Work::Looks, .. } => "It may list, read and find cards, nothing more. Enter shows each action on its own.".into(),
            RulesRow::Cards { work: Work::Proposes, .. } => "New cards, edits and moves wait on its card until you apply them. Enter shows each action on its own.".into(),
            RulesRow::Cards { work: Work::Does, .. } => "New cards, edits and moves happen at once; starting agents, merging and deleting wait for you. Enter shows each action.".into(),
            RulesRow::CardGroup { group, .. } if group.asks_at_most() => "This never happens without your approval.".into(),
            RulesRow::CardGroup { .. } => "No, only with your approval, or by itself.".into(),
            RulesRow::CardScope { .. } => "Where \"yes\" counts. Changes to other cards wait for your approval.".into(),
            RulesRow::Move { opt: MoveOpt::Next, .. } => "Off: the card stays and waits for you to move it.".into(),
            RulesRow::Move { opt: MoveOpt::Start, .. } => "Off: it waits until you press c.".into(),
            RulesRow::Move { opt: MoveOpt::SendBack, .. } => "Off: the card waits in Work in Progress until you press c. Review rounds (Settings) sets how many.".into(),
            RulesRow::Move { opt: MoveOpt::Back(_), .. } => "Its notes become the next agent's instructions there.".into(),
            RulesRow::Rule { .. } => "A rule written by hand. Enter edits, d removes.".into(),
            RulesRow::AddRule => "For what the choices above can't say, e.g. never run `npm install *`.".into(),
        }
    }
}

/// What a project calls one of `planning`, `wip`, `review`.
fn board_name(boards: &[Board], key: &str) -> String {
    if let Some(b) = boards.iter().find(|b| b.id == key) {
        return b.name.clone();
    }
    match key {
        "planning" => "Planning",
        "wip" => "Work in Progress",
        "review" => "Review",
        other => other,
    }
    .to_string()
}

impl App {
    pub(super) fn on_rules(&mut self, view: RulesView) {
        // Another project's rules, or none's: only the part for all projects is news here.
        if view.project != self.project_id() {
            if let Some(mine) = self.rules.as_mut() {
                mine.global = view.global;
                mine.problems = view.problems;
                return;
            }
            if view.project.is_some() {
                return;
            }
        }
        self.rules = Some(view);
        if self.settings.tab == crate::settings::Tab::Rules {
            self.clamp_settings_row();
        }
    }

    /// Whether the Rules tab shows this project's file.
    pub fn rules_here(&self) -> bool {
        self.settings.rules_here && self.model().is_some()
    }

    /// The rules file the Rules tab shows.
    pub fn rules_file(&self) -> Option<&RulesFile> {
        let view = self.rules.as_ref()?;
        Some(if self.rules_here() { &view.project_rules } else { &view.global })
    }

    /// The agents the tab shows: TaskTrail's three, then the user's (for this project, those
    /// it has with the ones for all projects).
    pub fn rules_roles(&self) -> Vec<RulesRole> {
        let Some(view) = &self.rules else { return RulesRole::BUILT_IN.to_vec() };
        let mut out = RulesRole::BUILT_IN.to_vec();
        let here = self.rules_here().then_some(&view.project_rules);
        out.extend(rules::agents(&view.global, here).iter().map(|a| a.role()));
        out
    }

    fn rules_boards(&self) -> &[Board] {
        self.model().map(|m| m.boards.as_slice()).unwrap_or_default()
    }

    /// The shown agent's permissions in effect: in this project, its own over those for all.
    fn rules_permissions(&self) -> Permissions {
        let Some(view) = &self.rules else { return Permissions::default() };
        let who = self.settings.rules_role;
        let global = view.global.role(who).permissions.clone();
        if self.rules_here() {
            view.project_rules.role(who).permissions.over(&global)
        } else {
            global
        }
    }

    /// What an agent may do to cards in effect: the project's over that for all projects.
    pub(super) fn cards_of(&self, who: RulesRole) -> CardWork {
        let Some(view) = &self.rules else { return CardWork::NONE };
        let global = &view.global.role(who).cards;
        if view.project.is_some() { view.project_rules.role(who).cards.over(global) } else { global.clone() }
    }

    /// The same for the shown agent, as the shown file has it.
    fn rules_cards(&self) -> CardWork {
        let who = self.settings.rules_role;
        match &self.rules {
            Some(view) if !self.rules_here() => view.global.role(who).cards.clone(),
            _ => self.cards_of(who),
        }
    }

    /// The shown agent's access list in effect, and whether the shown file sets it.
    fn rules_access(&self) -> (Access, bool) {
        let Some(view) = &self.rules else { return Default::default() };
        let who = self.settings.rules_role;
        let own = self.rules_file().and_then(|f| f.role(who).access.clone());
        let is_own = own.is_some();
        (own.or_else(|| view.global.role(who).access.clone()).unwrap_or_default(), is_own)
    }

    /// Changes the shown agent's access list, in the shown file: a project starts from the
    /// one for all projects.
    fn change_access(&mut self, change: impl FnOnce(&mut Access)) -> Vec<Effect> {
        let who = self.settings.rules_role;
        let here = self.rules_here();
        let (mut access, _) = self.rules_access();
        change(&mut access);
        self.change_rules(|file| {
            file.role_mut(who).access = Some(access).filter(|a| here || *a != Access::default());
            Ok(())
        })
    }

    /// The shown agent's moves in effect, and whether the shown file sets them.
    fn rules_moves(&self) -> (Moves, bool) {
        let who = self.settings.rules_role;
        let Some(file) = self.rules_file() else { return (Moves::default_for(who), false) };
        match (&file.role(who).moves, self.rules_here()) {
            (Some(m), _) => (m.clone(), true),
            (None, true) => (self.rules.as_ref().map(|v| v.global.role(who).moves(who)).unwrap_or_else(|| Moves::default_for(who)), false),
            (None, false) => (Moves::default_for(who), false),
        }
    }

    /// The shown agent, if it is one of the user's, as it works here.
    fn rules_agent(&self) -> Option<CustomAgent> {
        let view = self.rules.as_ref()?;
        let here = self.rules_here().then_some(&view.project_rules);
        rules::agents(&view.global, here).into_iter().find(|a| a.role() == self.settings.rules_role)
    }

    /// The boards before the shown agent's, which it may send a card back to.
    fn earlier_boards(&self) -> Vec<&'static str> {
        match self.settings.rules_role {
            RulesRole::Planner => vec![],
            RulesRole::Worker => vec!["planning"],
            RulesRole::Reviewer => vec!["planning", "wip"],
            RulesRole::Custom(_) => match self.rules_agent() {
                Some(a) if a.after == "wip" => vec!["planning", "wip"],
                _ => vec!["planning", "wip", "review"],
            },
        }
    }

    /// The columns an agent can take over: this project's regular columns.
    pub fn rules_columns(&self) -> Vec<String> {
        self.rules_boards().iter().filter(|b| b.kind == BoardKind::Regular).map(|b| b.name.clone()).collect()
    }

    /// The shown agent, as the tab lists it.
    pub fn rules_rows(&self) -> Vec<RulesRow> {
        let Some(file) = self.rules_file() else { return vec![] };
        let who = self.settings.rules_role;
        let here = self.rules_here();
        let mut rows = vec![RulesRow::Heading("Where it works")];
        if who.is_custom() {
            let entry = file.agent(who).filter(|a| !a.off);
            let (column, after) =
                self.rules_agent().map(|a| (a.column().to_string(), a.after.clone())).unwrap_or_else(|| (who.name().to_string(), "review".into()));
            let has_column = after != rules::NO_COLUMN;
            let own = entry.is_some_and(|a| !here || !a.after.trim().is_empty());
            rows.push(RulesRow::Type { column: has_column, own });
            if has_column {
                rows.push(RulesRow::Column { column, own: entry.is_some_and(|a| !here || !a.column.trim().is_empty()) });
                rows.push(RulesRow::Place { after, own });
            }
        } else {
            rows.push(RulesRow::Board(board_name(self.rules_boards(), who.board())));
        }

        rows.push(RulesRow::Heading("Extra instructions"));
        // The agent's own file, in the data folder the daemon uses.
        if let Some(data) = self.config.as_ref().and_then(|c| c.settings.data_folder.clone()) {
            let data = std::path::Path::new(&data);
            let path = tasktrail_core::agent_files::path(data, who).display().to_string();
            rows.push(RulesRow::OwnFile { path, yours: tasktrail_core::agent_files::read(data, who).is_some() });
        }
        rows.push(RulesRow::Job(file.role(who).job.clone()));

        rows.push(RulesRow::Heading("Access"));
        let (access, own) = self.rules_access();
        let listed = access.listed();
        rows.push(RulesRow::Access { mode: access.mode, own });
        let files = access.files();
        if listed && !files.is_empty() {
            rows.push(RulesRow::FilesHead);
        }
        rows.extend(files.into_iter().enumerate().map(|(index, file)| RulesRow::File { index, file, boxes: listed }));
        rows.push(RulesRow::AddListed(ListKind::Path));
        let mut lists = vec![(ListKind::BlockCommand, &access.block_commands)];
        if listed {
            lists.splice(0..0, [(ListKind::Command, &access.commands), (ListKind::Tool, &access.tools)]);
        }
        for (kind, list) in lists {
            rows.extend(list.iter().cloned().enumerate().map(|(index, text)| RulesRow::Listed { kind, index, text }));
            rows.push(RulesRow::AddListed(kind));
        }

        // With "everything" they don't count.
        let everything = access.mode == Mode::Everything;
        if !everything {
            rows.push(RulesRow::Heading(if listed { "Permissions beside the list" } else { "Permissions" }));
        }
        let mine = &file.role(who).permissions;
        let r = self.rules_permissions().resolve();
        // The list says what these three do.
        for perm in Perm::ALL.into_iter().filter(|p| !everything && (!listed || !matches!(p, Perm::Write | Perm::Read | Perm::Shell))) {
            let (value, on) = match perm {
                Perm::Write => (r.write.label(who).to_string(), None),
                Perm::Read => (r.read.label().to_string(), None),
                Perm::Secrets => (String::new(), Some(r.secrets)),
                Perm::Shell => (r.shell.label().to_string(), None),
                Perm::Git if listed && r.git != GitLevel::Read => (GitLevel::Commit.label().to_string(), None),
                Perm::Git => (r.git.label().to_string(), None),
                Perm::Web => (String::new(), Some(r.web)),
            };
            rows.push(RulesRow::Perm { perm, value, on, own: perm.is_set(mine) });
        }

        rows.push(RulesRow::Heading("Work on cards"));
        let (cards, mine) = (self.rules_cards(), &file.role(who).cards);
        let open = self.settings.cards_open || cards.is_fine();
        rows.push(RulesRow::Cards { work: cards.work_of(who), fine: cards.is_fine(), open, own: !mine.is_empty() });
        if open {
            rows.extend(Group::SET.map(|group| RulesRow::CardGroup { group, answer: cards.answer(who, group), own: mine.clone().group_mut(group).is_some_and(|a| a.is_some()) }));
            if Group::SET.iter().any(|g| cards.answer(who, *g) == Answer::Yes) {
                rows.push(RulesRow::CardScope { every: cards.every_card == Some(true), own: mine.every_card.is_some() });
            }
        }

        rows.push(RulesRow::Heading("Card moves"));
        let (moves, own) = self.rules_moves();
        rows.push(RulesRow::Move { opt: MoveOpt::Next, label: "Moves the card to the next board when it says it's done".into(), on: moves.next, own });
        rows.push(RulesRow::Move { opt: MoveOpt::Start, label: "Starts on its own when a card lands on its board".into(), on: moves.on_arrival == Arrival::Start, own });
        if who == RulesRole::Worker {
            let rounds = self.model().map_or(3, |m| m.meta.settings.review_rounds);
            let label = format!("When the Reviewer sends a task back, the Worker starts again by itself, up to {rounds} rounds");
            rows.push(RulesRow::Move { opt: MoveOpt::SendBack, label, on: moves.on_send_back == Arrival::Start, own });
        }
        for b in self.earlier_boards() {
            let label = format!("Can send the card back to {} with notes", board_name(self.rules_boards(), b));
            rows.push(RulesRow::Move { opt: MoveOpt::Back(b.into()), label, on: moves.back.iter().any(|x| x == b), own });
        }

        // Rules written by hand, where there are any: the access list says most of it simpler.
        if !file.role(who).rules.is_empty() {
            rows.push(RulesRow::Heading(if here { "Advanced rules (this project's own)" } else { "Advanced rules" }));
            rows.extend(file.role(who).rules.iter().cloned().enumerate().map(|(index, rule)| RulesRow::Rule { index, rule }));
            rows.push(RulesRow::AddRule);
        }
        rows
    }

    /// The shown agent's permissions in one sentence, under the agent chips (29.6).
    pub fn rules_summary(&self) -> String {
        let (access, _) = self.rules_access();
        let summary = access.summary(self.settings.rules_role);
        if !summary.is_empty() {
            return summary;
        }
        let summary = tasktrail_core::permissions::summary(self.settings.rules_role, &self.rules_permissions().resolve());
        let limits = access.limits();
        let summary = if limits.is_empty() { summary } else { format!("{summary} Its limits: {limits}.") };
        let (who, cards) = (self.settings.rules_role, self.rules_cards());
        if cards.works(who) { format!("{summary} {}", cards.says(who)) } else { summary }
    }

    /// Moves the selection off a heading: down if it can, else up.
    pub(super) fn settle_rules_row(&mut self) {
        let rows = self.rules_rows();
        if rows.get(self.settings.row).is_none_or(|r| r.selectable()) {
            return;
        }
        let at = self.settings.row;
        let below = (at..rows.len()).find(|&i| rows[i].selectable());
        if let Some(i) = below.or_else(|| (0..at).rev().find(|&i| rows[i].selectable())) {
            self.settings.row = i;
        }
    }

    /// The keys that move around the tab and step its choices; `None` leaves the key to the
    /// settings screen (←→ switch tabs on rows without a choice).
    pub(super) fn on_key_rules_nav(&mut self, key: Key) -> Option<Vec<Effect>> {
        let rows = self.rules_rows();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if let Some(i) = (0..self.settings.row).rev().find(|&i| rows[i].selectable()) {
                    self.settings.row = i;
                }
                Some(vec![])
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if let Some(i) = (self.settings.row + 1..rows.len()).find(|&i| rows[i].selectable()) {
                    self.settings.row = i;
                }
                Some(vec![])
            }
            KeyCode::Left | KeyCode::Right | KeyCode::Char('h' | 'l') if rows.get(self.settings.row).is_some_and(|r| r.steps()) => {
                Some(self.step_rules_row(matches!(key.code, KeyCode::Right | KeyCode::Char('l'))))
            }
            _ => None,
        }
    }

    pub(super) fn on_key_rules(&mut self, key: Key) -> Vec<Effect> {
        let Some(view) = &self.rules else { return vec![] };
        let editable = view.error.is_none();
        let path = if self.rules_here() { view.project_path.clone().unwrap_or_default() } else { view.global_path.clone() };
        let row = self.rules_rows().get(self.settings.row).cloned();
        match key.code {
            KeyCode::Char(c @ ('r' | 'R')) => {
                let roles = self.rules_roles();
                let at = roles.iter().position(|r| *r == self.settings.rules_role).unwrap_or(0);
                let to = if c == 'r' { at + 1 } else { at + roles.len() - 1 };
                self.pick_rules_agent(to % roles.len());
            }
            KeyCode::Char('g') => {
                if self.model().is_none() {
                    self.message = Some("Open a project to give it rules of its own.".into());
                } else {
                    self.settings.rules_here = !self.settings.rules_here;
                    if !self.rules_roles().contains(&self.settings.rules_role) {
                        self.settings.rules_role = RulesRole::Planner;
                    }
                    self.clamp_settings_row();
                }
            }
            // The agent's own instructions file, whatever row is selected.
            KeyCode::Char('i') => return vec![Effect::Send(ClientMsg::OpenAgentFile { role: self.settings.rules_role })],
            // The shown rules file, also one that doesn't read.
            KeyCode::Char('o') => return vec![Effect::Send(ClientMsg::OpenRulesFile { project: self.project_id().filter(|_| self.rules_here()) })],
            KeyCode::Enter if matches!(row, Some(RulesRow::OwnFile { .. })) => {
                return vec![Effect::Send(ClientMsg::OpenAgentFile { role: self.settings.rules_role })];
            }
            KeyCode::Char('t') => {
                self.dialog = Some(Dialog::Input {
                    purpose: InputPurpose::RuleTest,
                    title: format!("Test a call for the {}: write src/a.rs, read .env, tool WebFetch, or a command", self.settings.rules_role.name()),
                    input: TextInput::default(),
                })
            }
            _ if !editable => {
                if matches!(key.code, KeyCode::Enter | KeyCode::Char('n' | 'd' | 'a' | 'x' | 'u' | ' ' | 'K' | 'J')) {
                    self.message = Some(format!("The rules file doesn't read; press o to open it and fix it first: {path}"));
                }
            }
            KeyCode::Char('a') => self.dialog = Some(Dialog::NewAgentType { index: 0 }),
            KeyCode::Char('x') => {
                let who = self.settings.rules_role;
                if who.is_custom() {
                    self.dialog = Some(Dialog::ConfirmAgentRemove { name: who.name().to_string() });
                } else {
                    self.message = Some(format!("The {} is TaskTrail's own: only agents you added can be removed.", who.name()));
                }
            }
            KeyCode::Char(c @ ('K' | 'J')) => return self.move_agent(c == 'J'),
            KeyCode::Char('u') => return self.unset_rules_row(),
            KeyCode::Enter | KeyCode::Char(' ') => {
                // Enter steps a choice too, except where it renames: the column, a file.
                let steps = match &row {
                    Some(RulesRow::Column { .. } | RulesRow::File { .. } | RulesRow::Cards { .. }) => key.code == KeyCode::Char(' '),
                    Some(r) => r.steps(),
                    None => false,
                };
                return if steps { self.step_rules_row(true) } else { self.edit_rules_row() };
            }
            // One action of a file, by its place in the table.
            KeyCode::Char(c @ '1'..='4') => {
                if let Some(RulesRow::File { file, boxes: true, .. }) = row {
                    let mut file = file;
                    file.flip(Act::ALL[c as usize - '1' as usize]);
                    return self.set_file(file);
                }
            }
            KeyCode::Char('n') => self.new_rule_box(),
            KeyCode::Char('d') | KeyCode::Delete => {
                match &row {
                    Some(RulesRow::File { file, .. }) => {
                        let effects = self.change_access(|a| a.remove_file(&file.path));
                        self.clamp_settings_row();
                        return effects;
                    }
                    Some(RulesRow::Listed { kind, index, .. }) => {
                        return self.change_access(|a| {
                            kind.list(a).map(|l| l.remove(*index));
                        })
                    }
                    _ => {}
                }
                if let Some(RulesRow::Rule { index, rule }) = row {
                    self.dialog = Some(Dialog::ConfirmRuleRemove { index, name: rule.label() });
                }
            }
            _ => {}
        }
        vec![]
    }

    /// The key bar, for the selected row.
    pub fn rules_hints(&self) -> &'static str {
        let here = self.rules_here();
        match (self.rules_rows().get(self.settings.row), here) {
            (Some(r), true) if r.check().is_some() => "Space switch · u as for all projects · ↑↓ select · r agent · g all projects · t test a call · o open file · Tab tab · Esc back",
            (Some(r), false) if r.check().is_some() => "Space switch · ↑↓ select · r agent · g this project · t test a call · o open file · a add agent · x remove it · Tab tab · Esc back",
            (Some(RulesRow::Type { .. }), _) => "←→ column agent or card agent · ↑↓ select · r agent · x remove agent · Tab tab · Esc back",
            (Some(RulesRow::Column { .. }), _) => "←→ own column or take one over · Enter rename · ↑↓ select · r agent · x remove agent · Tab tab · Esc back",
            (Some(RulesRow::File { boxes: true, .. }), _) => "←→ what it may do · 1-4 tick an action · Enter edit path · d remove · ↑↓ select · r agent · t test a call · Tab tab · Esc back",
            (Some(RulesRow::File { .. }), _) => "←→ no access or read only · Enter edit path · d remove · ↑↓ select · r agent · t test a call · Tab tab · Esc back",
            (Some(RulesRow::Listed { .. }), _) => "Enter edit · d remove · ↑↓ select · r agent · t test a call · Tab tab · Esc back",
            (Some(RulesRow::Place { .. }), _) => "←→ after WIP or after Review · K J earlier or later · ↑↓ select · r agent · x remove agent · Tab tab · Esc back",
            (Some(r), true) if r.steps() => "←→ choose · u as for all projects · ↑↓ select · r agent · g all projects · t test a call · o open file · Tab tab · Esc back",
            (Some(r), false) if r.steps() => "←→ choose · ↑↓ select · r agent · g this project · t test a call · o open file · a add agent · Tab tab · Esc back",
            (Some(RulesRow::Rule { .. }), _) => "Enter edit · d remove · n new rule · o open rules.toml · ↑↓ select · r agent · t test a call · Tab tab · Esc back",
            (Some(RulesRow::OwnFile { .. }), _) => "Enter (or i) open the agent's instructions file · ↑↓ select · r agent · t test a call · ←→ tab · Esc back",
            _ => "Enter change · ↑↓ select · r agent · g this project/all · t test a call · o open rules.toml · a add agent · x remove it · ←→ tab · Esc back",
        }
    }

    /// Shows the agent at `index` of [`Self::rules_roles`] (a click on its chip, or r).
    pub fn pick_rules_agent(&mut self, index: usize) {
        if let Some(role) = self.rules_roles().get(index) {
            self.settings.rules_role = *role;
            // The same row where there is one, so going through the agents compares them.
            self.clamp_settings_row();
        }
    }

    /// The new agent's type is picked: now its name.
    pub(super) fn name_new_agent(&mut self, column: bool) -> Vec<Effect> {
        let title = if column { "A new column agent: its name (e.g. Security)" } else { "A new card agent: its name (e.g. Splitter)" };
        self.dialog = Some(Dialog::Input { purpose: InputPurpose::NewAgent { column }, title: title.into(), input: TextInput::default() });
        vec![]
    }

    fn new_rule_box(&mut self) {
        self.dialog = Some(Dialog::Input {
            purpose: InputPurpose::RuleEdit(None),
            title: format!("New rule for the {} (kind: {})", self.settings.rules_role.name(), RuleKind::KEYS.join(", ")),
            input: TextInput::new("kind = shell | name =  | deny =  | only =  | message = "),
        });
    }

    fn access_box(&mut self, kind: ListKind, at: Option<usize>, text: &str) {
        self.dialog = Some(Dialog::Input { purpose: InputPurpose::Access(kind, at), title: kind.title().into(), input: TextInput::new(text) });
    }

    /// Sets what may be done with a file; its row stays selected.
    fn set_file(&mut self, file: Allow) -> Vec<Effect> {
        let path = file.path.clone();
        let effects = self.change_access(|a| a.set_file(file));
        self.select_file(&path);
        effects
    }

    fn select_file(&mut self, path: &str) {
        if let Some(row) = self.rules_rows().iter().position(|r| matches!(r, RulesRow::File { file, .. } if file.path == path)) {
            self.settings.row = row;
        }
    }

    /// What was typed for a row of the access list.
    fn finish_access(&mut self, kind: ListKind, at: Option<usize>, text: &str) -> Vec<Effect> {
        let mut text = text.trim().to_string();
        if text.is_empty() {
            return vec![];
        }
        let (access, _) = self.rules_access();
        if kind == ListKind::Path {
            text = text.replace('\\', "/");
            text = text.trim_start_matches("./").trim_end_matches('/').to_string();
            if text.is_empty() {
                text = ".".into();
            }
            if let Some(why) = access::path_problem(&text) {
                self.message = Some(format!("Not saved: {why}"));
                return vec![];
            }
        }
        let there: Vec<String> = match kind {
            ListKind::Path => access.files().into_iter().map(|a| a.path).collect(),
            _ => kind.list(&mut access.clone()).map(|l| l.clone()).unwrap_or_default(),
        };
        if there.iter().enumerate().any(|(i, t)| Some(i) != at && *t == text) {
            self.message = Some(format!("{text} is on the list already."));
            return vec![];
        }
        if kind == ListKind::Path {
            // A new one starts strict: beside a list it is read, else it is limited.
            let level = if access.listed() { Level::ReadOnly } else { Level::NoAccess };
            let old = at.and_then(|i| access.files().into_iter().nth(i));
            let file = old.clone().map_or_else(|| Allow::new(&text, level), |old| Allow { path: text.clone(), ..old });
            let effects = self.change_access(|a| {
                if let Some(old) = old {
                    a.remove_file(&old.path);
                }
                a.set_file(file.clone());
            });
            self.select_file(&text);
            if at.is_none() && !effects.is_empty() {
                self.message = Some(format!("{text}: {}. ←→ changes what it may do with it.", file.label()));
            }
            return effects;
        }
        let shown = text.clone();
        let effects = self.change_access(|a| {
            if let Some(list) = kind.list(a) {
                match at.and_then(|i| list.get_mut(i)) {
                    Some(old) => *old = text,
                    None => list.push(text),
                }
            }
        });
        // The row that was typed is selected.
        let typed = |r: &RulesRow| match r {
            RulesRow::Listed { kind: k, text, .. } => *k == kind && *text == shown,
            _ => false,
        };
        if let Some(row) = self.rules_rows().iter().position(typed) {
            self.settings.row = row;
        }
        effects
    }

    /// Enter on a row that is typed: the job, a rule, the column's name.
    fn edit_rules_row(&mut self) -> Vec<Effect> {
        let who = self.settings.rules_role;
        match self.rules_rows().get(self.settings.row).cloned() {
            Some(RulesRow::Cards { fine, .. }) => {
                self.settings.cards_open = !self.settings.cards_open;
                if fine {
                    self.message = Some("They stay shown while one is set on its own: ←→ on this row puts them all back to the choice.".into());
                }
                return vec![];
            }
            Some(RulesRow::Column { column, .. }) => {
                let taken = self.rules_columns().iter().any(|c| c.eq_ignore_ascii_case(&column));
                self.dialog = Some(Dialog::Input {
                    purpose: InputPurpose::AgentBoard,
                    title: format!("The name of the {}'s own column", who.name()),
                    input: TextInput::new(if taken { who.name() } else { &column }),
                });
            }
            Some(RulesRow::Job(job)) => {
                if job.contains('\n') {
                    let path = self.rules.as_ref().map(|v| if self.rules_here() { v.project_path.clone().unwrap_or_default() } else { v.global_path.clone() });
                    self.message = Some(format!("This job has several lines: press o to change it in {}", path.unwrap_or_default()));
                    return vec![];
                }
                self.dialog = Some(Dialog::Input {
                    purpose: InputPurpose::RuleJob,
                    title: format!("The {}'s job (goes into its first prompt)", who.name()),
                    input: TextInput::new(&job),
                });
            }
            Some(RulesRow::Rule { index, rule }) => {
                self.dialog = Some(Dialog::Input {
                    purpose: InputPurpose::RuleEdit(Some(index)),
                    title: format!("Rule \"{}\"", rule.label()),
                    input: TextInput::new(&rule_line(&rule)),
                });
            }
            Some(RulesRow::File { index, file, .. }) => self.access_box(ListKind::Path, Some(index), &file.path),
            Some(RulesRow::Listed { kind, index, text }) => self.access_box(kind, Some(index), &text),
            Some(RulesRow::AddListed(kind)) => self.access_box(kind, None, ""),
            Some(RulesRow::AddRule) => self.new_rule_box(),
            Some(RulesRow::Board(name)) => {
                self.message = Some(format!("The {} always works on {name}. Press a to add a column agent of your own.", who.name()))
            }
            _ => {}
        }
        vec![]
    }

    /// Changes the selected choice: the next value (or the previous), a checkbox on or off.
    fn step_rules_row(&mut self, forward: bool) -> Vec<Effect> {
        let who = self.settings.rules_role;
        match self.rules_rows().get(self.settings.row).cloned() {
            Some(RulesRow::Perm { perm, .. }) => {
                let effective = self.rules_permissions();
                self.change_rules(|file| {
                    perm.step(&mut file.role_mut(who).permissions, &effective, forward);
                    Ok(())
                })
            }
            Some(RulesRow::Access { mode, .. }) => {
                let at = Mode::ALL.iter().position(|m| *m == mode).unwrap_or(0);
                let to = Mode::ALL[(at + if forward { 1 } else { Mode::ALL.len() - 1 }) % Mode::ALL.len()];
                self.change_access(|a| a.set_mode(to))
            }
            Some(RulesRow::File { file, .. }) => {
                let levels = Level::of_mode(self.rules_access().0.mode);
                // One ticked by hand: to the most, or to the least.
                let to = match file.level().and_then(|l| levels.iter().position(|x| *x == l)) {
                    Some(at) => (at + if forward { 1 } else { levels.len() - 1 }) % levels.len(),
                    None if forward => levels.len() - 1,
                    None => 0,
                };
                self.set_file(Allow::new(&file.path, levels[to]))
            }
            // The one choice sets all of it: the single settings go.
            Some(RulesRow::Cards { work, .. }) => {
                let at = Work::ALL.iter().position(|w| *w == work).unwrap_or(0);
                let to = Work::ALL[(at + if forward { 1 } else { 2 }) % 3];
                self.change_rules(|file| {
                    file.role_mut(who).cards = CardWork { work: Some(to), ..Default::default() };
                    Ok(())
                })
            }
            Some(RulesRow::CardGroup { group, answer, .. }) => {
                let options: &[Answer] = if group.asks_at_most() { &[Answer::No, Answer::Ask] } else { &[Answer::No, Answer::Ask, Answer::Yes] };
                let at = options.iter().position(|a| *a == answer).unwrap_or(0);
                let to = options[(at + if forward { 1 } else { options.len() - 1 }) % options.len()];
                self.change_rules(|file| {
                    if let Some(a) = file.role_mut(who).cards.group_mut(group) {
                        *a = Some(to);
                    }
                    Ok(())
                })
            }
            Some(RulesRow::CardScope { every, .. }) => self.change_rules(|file| {
                file.role_mut(who).cards.every_card = Some(!every);
                Ok(())
            }),
            Some(RulesRow::Move { opt, .. }) => {
                let (mut moves, _) = self.rules_moves();
                match opt {
                    MoveOpt::Next => moves.next = !moves.next,
                    MoveOpt::Start => moves.on_arrival = if moves.on_arrival == Arrival::Start { Arrival::Wait } else { Arrival::Start },
                    MoveOpt::SendBack => moves.on_send_back = if moves.on_send_back == Arrival::Start { Arrival::Wait } else { Arrival::Start },
                    MoveOpt::Back(b) => {
                        if moves.back.contains(&b) {
                            moves.back.retain(|x| *x != b);
                        } else {
                            moves.back.push(b);
                            let order = ["planning", "wip", "review"];
                            moves.back.sort_by_key(|x| order.iter().position(|o| o == x).unwrap_or(order.len()));
                        }
                    }
                }
                self.change_rules(|file| {
                    file.role_mut(who).moves = Some(moves);
                    Ok(())
                })
            }
            Some(RulesRow::Type { column, .. }) => {
                let after = if column { rules::NO_COLUMN } else { "review" };
                self.set_agent(|a| a.after = after.to_string())
            }
            Some(RulesRow::Place { after, .. }) => {
                let after = if after == "wip" { "review" } else { "wip" };
                self.set_agent(|a| a.after = after.to_string())
            }
            Some(RulesRow::Column { column, .. }) => {
                // Its own column (by its name, or the one it was given), then each of the
                // project's columns, to take over.
                let columns = self.rules_columns();
                let own = if columns.iter().any(|c| c.eq_ignore_ascii_case(&column)) { who.name().to_string() } else { column.clone() };
                if columns.is_empty() {
                    self.message = Some("No columns of yours here to take over: add one on the board (A), or press Enter to rename this one.".into());
                    return vec![];
                }
                let options: Vec<String> = std::iter::once(own.clone()).chain(columns).collect();
                let at = options.iter().position(|c| c.eq_ignore_ascii_case(&column)).unwrap_or(0);
                let to = options[if forward { (at + 1) % options.len() } else { (at + options.len() - 1) % options.len() }].clone();
                let column = if to.eq_ignore_ascii_case(who.name()) { String::new() } else { to };
                self.set_agent(|a| a.column = column)
            }
            _ => vec![],
        }
    }

    /// `u`: back to what all projects have (this project's own choice goes).
    fn unset_rules_row(&mut self) -> Vec<Effect> {
        if !self.rules_here() {
            self.message = Some("u is for this project's own choices: g shows them.".into());
            return vec![];
        }
        let who = self.settings.rules_role;
        match self.rules_rows().get(self.settings.row).cloned() {
            Some(RulesRow::Perm { perm, own: true, .. }) => self.change_rules(|file| {
                perm.unset(&mut file.role_mut(who).permissions);
                Ok(())
            }),
            Some(RulesRow::Access { .. } | RulesRow::File { .. } | RulesRow::Listed { .. } | RulesRow::AddListed(_)) if self.rules_access().1 => {
                let effects = self.change_rules(|file| {
                    file.role_mut(who).access = None;
                    Ok(())
                });
                self.clamp_settings_row();
                effects
            }
            Some(RulesRow::Cards { own: true, .. }) => {
                let effects = self.change_rules(|file| {
                    file.role_mut(who).cards = CardWork::NONE;
                    Ok(())
                });
                self.clamp_settings_row();
                effects
            }
            Some(RulesRow::CardGroup { group, own: true, .. }) => self.change_rules(|file| {
                if let Some(a) = file.role_mut(who).cards.group_mut(group) {
                    *a = None;
                }
                Ok(())
            }),
            Some(RulesRow::CardScope { own: true, .. }) => self.change_rules(|file| {
                file.role_mut(who).cards.every_card = None;
                Ok(())
            }),
            Some(RulesRow::Move { own: true, .. }) => self.change_rules(|file| {
                file.role_mut(who).moves = None;
                Ok(())
            }),
            Some(RulesRow::Column { own: true, .. }) => self.set_agent(|a| a.column = String::new()),
            // Only over one for all projects: the project's own agent has nothing to go back to.
            Some(RulesRow::Type { own: true, .. } | RulesRow::Place { own: true, .. }) if self.rules.as_ref().is_some_and(|v| v.global.agent(who).is_some()) => {
                self.set_agent(|a| a.after = String::new())
            }
            _ => {
                self.message = Some("This row is as for all projects already.".into());
                vec![]
            }
        }
    }

    /// Changes the shown agent's entry in the shown file (made there if it has none).
    fn set_agent(&mut self, change: impl FnOnce(&mut CustomAgent)) -> Vec<Effect> {
        let who = self.settings.rules_role;
        self.change_rules(|file| {
            if !file.agents.iter().any(|a| a.role() == who) {
                file.agents.push(CustomAgent { name: who.name().to_string(), ..Default::default() });
            }
            let a = file.agents.iter_mut().find(|a| a.role() == who).ok_or_else(|| "no such agent".to_string())?;
            change(a);
            Ok(())
        })
    }

    /// K / J: the shown agent before or after the next of the user's agents in its place.
    fn move_agent(&mut self, later: bool) -> Vec<Effect> {
        let who = self.settings.rules_role;
        if !who.is_custom() {
            self.message = Some(format!("The {} is TaskTrail's own and keeps its place.", who.name()));
            return vec![];
        }
        if self.rules_here() && self.rules.as_ref().is_some_and(|v| v.global.agent(who).is_some()) {
            self.message = Some(format!("The {} is for all projects: order it there (g).", who.name()));
            return vec![];
        }
        let effects = self.change_rules(|file| {
            let list = &mut file.agents;
            let at = list.iter().position(|a| a.role() == who).ok_or("no such agent")?;
            let after = list[at].place().to_string();
            let near = if later {
                (at + 1..list.len()).find(|&i| list[i].place() == after && !list[i].off)
            } else {
                (0..at).rev().find(|&i| list[i].place() == after && !list[i].off)
            };
            let near = near.ok_or_else(|| format!("the {} is already {}", who.name(), if later { "last" } else { "first" }))?;
            list.swap(at, near);
            Ok(())
        });
        if !effects.is_empty() {
            self.message = Some(format!("The {} moved {} in the flow.", who.name(), if later { "later" } else { "earlier" }));
        }
        effects
    }

    /// What was typed in one of the Rules tab's boxes.
    pub(super) fn finish_rules_input(&mut self, purpose: InputPurpose, text: &str) -> Vec<Effect> {
        let role = self.settings.rules_role;
        match purpose {
            InputPurpose::Access(kind, at) => self.finish_access(kind, at, text),
            InputPurpose::RuleTest => {
                self.message = Some(self.test_call(text));
                vec![]
            }
            InputPurpose::NewAgent { column } => {
                let name = text.trim().to_string();
                if name.is_empty() {
                    return vec![];
                }
                let role = tasktrail_core::model::AgentRole::custom(&name);
                if self.rules_roles().contains(&role) {
                    self.message = Some(format!("There is already an agent called {}.", role.name()));
                    return vec![];
                }
                let effects = self.change_rules(|file| {
                    file.agents.push(CustomAgent::new(&name, if column { "review" } else { rules::NO_COLUMN }));
                    Ok(())
                });
                if !effects.is_empty() {
                    self.settings.rules_role = role;
                    self.clamp_settings_row();
                    self.message = Some(if !column { format!("Added the {name}, a card agent. Write its job and look over its permissions; then @ on a card gives it the card.") } else { format!("Added the {name}, a column agent, with its column after Review. Write its job, and look over its permissions and moves.") });
                }
                effects
            }
            InputPurpose::AgentBoard => {
                let column = text.trim().to_string();
                let column = if column.eq_ignore_ascii_case(role.name()) { String::new() } else { column };
                self.set_agent(|a| a.column = column)
            }
            InputPurpose::RuleJob => self.change_rules(|file| {
                file.role_mut(role).job = text.trim().to_string();
                Ok(())
            }),
            InputPurpose::RuleEdit(at) => {
                let rule = match parse_rule_line(text) {
                    Ok(r) => r,
                    Err(e) => {
                        self.message = Some(format!("Not saved: {e}"));
                        return vec![];
                    }
                };
                let effects = self.change_rules(|file| {
                    let list = &mut file.role_mut(role).rules;
                    match at {
                        Some(i) if i < list.len() => list[i] = rule,
                        _ => list.push(rule),
                    }
                    Ok(())
                });
                // The new rule is selected: the row before "add a rule".
                if at.is_none() && !effects.is_empty() {
                    self.settings.row = self.rules_rows().len().saturating_sub(2);
                }
                effects
            }
            _ => vec![],
        }
    }

    pub(super) fn remove_rule(&mut self, index: usize) -> Vec<Effect> {
        let role = self.settings.rules_role;
        let effects = self.change_rules(|file| {
            let list = &mut file.role_mut(role).rules;
            if index < list.len() {
                list.remove(index);
            }
            Ok(())
        });
        self.clamp_settings_row();
        effects
    }

    /// Removes the shown agent (one of the user's): from the shown file, or, for an agent
    /// all projects have, it is turned off for this project. Its board becomes a regular
    /// column with the cards it holds.
    pub(super) fn remove_agent(&mut self) -> Vec<Effect> {
        let role = self.settings.rules_role;
        let global_has = self.rules.as_ref().is_some_and(|v| v.global.agent(role).is_some());
        let here = self.rules_here();
        let effects = self.change_rules(|file| {
            if here && global_has {
                file.role_mut(role);
                if let Some(a) = file.agents.iter_mut().find(|a| a.role() == role) {
                    *a = CustomAgent { name: a.name.clone(), off: true, ..Default::default() };
                }
            } else {
                file.agents.retain(|a| a.role() != role);
            }
            Ok(())
        });
        if !effects.is_empty() {
            self.settings.rules_role = RulesRole::Planner;
            self.clamp_settings_row();
        }
        effects
    }

    /// Changes a copy of the shown file and sends it, if it has no problems.
    fn change_rules(&mut self, change: impl FnOnce(&mut RulesFile) -> Result<(), String>) -> Vec<Effect> {
        let Some(mut file) = self.rules_file().cloned() else { return vec![] };
        if let Err(e) = change(&mut file) {
            self.message = Some(format!("Not saved: {e}"));
            return vec![];
        }
        let problems = file.problems();
        if !problems.is_empty() {
            self.message = Some(format!("Not saved: {}", problems.join("; ")));
            return vec![];
        }
        let project = if self.rules_here() { self.project_id() } else { None };
        // Shown at once; the daemon's answer replaces it.
        if let Some(view) = self.rules.as_mut() {
            if project.is_some() {
                view.project_rules = file.clone();
            } else {
                view.global = file.clone();
            }
        }
        vec![Effect::Send(ClientMsg::SetRules { project, rules: Box::new(file) })]
    }

    /// Checks a call against the shown agent's rules, as the agent would work under them
    /// in this project.
    fn test_call(&self, call: &str) -> String {
        let Some(view) = &self.rules else { return "The rules haven't come yet.".into() };
        let role = self.settings.rules_role;
        let project = self.model().map(|_| &view.project_rules);
        let mut merged = rules::merge(&view.global, project, role);
        merged.rules.extend(rules::always_on(&tasktrail_core::paths::data_dir(), &tasktrail_core::paths::daemon_dir(), &view.global, project, role));
        let repo = self.model().map(|m| m.meta.repo_path.clone()).unwrap_or_else(|| ".".into());
        let card = match self.project_id() {
            Some(p) => tasktrail_core::store::Store::open_default().card_dir(&p, "CARD").display().to_string(),
            None => "CARD".into(),
        };
        let places = Places { worktree: repo.clone(), repo: repo.clone(), card, ..Default::default() }.with_machine();
        match rules::check_role(&merged, role, &places, &repo, &rules::test_payload(call)) {
            None => format!("Allowed: the {}'s rules let it run `{}`.", role.name(), call.trim()),
            Some(b) => {
                let told = if b.message.trim().is_empty() { b.reason(role) } else { b.message.clone() };
                format!("Stopped by {}: {told}", tasktrail_core::permissions::stopped_by(&b.rule))
            }
        }
    }
}

/// A hand-written rule in plain words, for its row: "plan only · writes only: the card's
/// plan.md; never: …". The raw line stays in its edit box.
pub fn rule_sentence(rule: &Rule) -> String {
    if rule.off {
        return "turns off TaskTrail's rule with this name".into();
    }
    let verb = match rule.kind {
        RuleKind::Write => "writes",
        RuleKind::Read => "reads",
        RuleKind::Shell => "runs",
        RuleKind::Git => "git",
        RuleKind::Tool => "uses the tool",
    };
    let words = |list: &[String]| list.iter().map(|p| in_words(p)).collect::<Vec<_>>().join(", ");
    let mut parts = vec![];
    if !rule.only.is_empty() {
        parts.push(format!("{verb} only: {}", words(&rule.only)));
    }
    if !rule.deny.is_empty() {
        parts.push(format!("never {verb}: {}", words(&rule.deny)));
    }
    parts.join("; ")
}

/// A rule's pattern with its placeholders in words: `{card}/plan.md` → "the card's plan.md".
fn in_words(pattern: &str) -> String {
    let mut out = pattern.to_string();
    for (place, words) in [
        ("{worktree}", "its worktree"),
        ("{card}", "the card's folder"),
        ("{repo}", "the project"),
        ("{temp}", "the temp folder"),
        ("{home}", "your home folder"),
    ] {
        let place_dir = format!("{place}/");
        if let Some(rest) = out.strip_prefix(&place_dir) {
            out = match (place, rest) {
                (_, "**") => words.to_string(),
                ("{card}", file) => format!("the card's {file}"),
                (_, rest) => format!("{rest} in {words}"),
            };
        } else {
            out = out.replace(place, words);
        }
    }
    out
}

/// A rule as one line, for its edit box: `kind = git | name = .. | deny = a, b | only = ..
/// | message = ..` (the message last, as it may hold anything).
pub fn rule_line(rule: &Rule) -> String {
    let mut parts = vec![format!("kind = {}", rule.kind.key()), format!("name = {}", rule.name)];
    if rule.off {
        parts.push("off = yes".into());
    }
    parts.push(format!("deny = {}", rule.deny.join(", ")));
    parts.push(format!("only = {}", rule.only.join(", ")));
    parts.push(format!("message = {}", rule.message));
    parts.join(" | ")
}

/// Reads a rule's edit line back.
pub fn parse_rule_line(text: &str) -> Result<Rule, String> {
    let (head, message) = match text.find("message =").or_else(|| text.find("message=")) {
        Some(at) => {
            let rest = &text[at..];
            let value = rest.split_once('=').map(|(_, v)| v.trim()).unwrap_or("");
            (&text[..at], value.to_string())
        }
        None => (text, String::new()),
    };
    let mut kind = None;
    let mut rule = Rule::new(RuleKind::Shell);
    rule.message = message;
    let list = |v: &str| v.split(", ").map(str::trim).filter(|p| !p.is_empty()).map(str::to_string).collect::<Vec<_>>();
    for part in head.split('|').map(str::trim).filter(|p| !p.is_empty()) {
        let (key, value) = part.split_once('=').ok_or_else(|| format!("\"{part}\" needs a key = value"))?;
        let value = value.trim();
        match key.trim().to_lowercase().as_str() {
            "kind" => kind = Some(RuleKind::from_key(&value.to_lowercase()).ok_or_else(|| format!("kind is one of {}", RuleKind::KEYS.join(", ")))?),
            "name" => rule.name = value.to_string(),
            "deny" => rule.deny = list(value),
            "only" => rule.only = list(value),
            "off" => rule.off = matches!(value.to_lowercase().as_str(), "yes" | "true" | "on" | "1"),
            other => return Err(format!("no \"{other}\": use kind, name, deny, only, off, message")),
        }
    }
    rule.kind = kind.ok_or("give its kind")?;
    if !rule.off && rule.deny.is_empty() && rule.only.is_empty() {
        return Err("give deny or only patterns".into());
    }
    Ok(rule)
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use crate::settings::Tab;
    use tasktrail_proto::DaemonMsg;

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        app.on_key(Key::plain(code))
    }

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    #[test]
    fn rule_lines_read_back() {
        for role in [RulesRole::Planner, RulesRole::Worker, RulesRole::Reviewer] {
            for rule in rules::merge(&RulesFile::defaults(), None, role).rules {
                assert_eq!(parse_rule_line(&rule_line(&rule)).unwrap(), rule);
            }
        }
    }

    #[test]
    fn hand_written_rules_read_as_sentences() {
        let rule = |kind, only: &[&str], deny: &[&str]| Rule {
            name: "x".into(),
            kind,
            only: only.iter().map(|s| s.to_string()).collect(),
            deny: deny.iter().map(|s| s.to_string()).collect(),
            message: String::new(),
            off: false,
        };
        assert_eq!(rule_sentence(&rule(RuleKind::Write, &["{card}/plan.md", "{temp}/**"], &[])), "writes only: the card's plan.md, the temp folder");
        assert_eq!(rule_sentence(&rule(RuleKind::Shell, &[], &["npm install *"])), "never runs: npm install *");
        assert_eq!(rule_sentence(&rule(RuleKind::Read, &["{worktree}/**", "{repo}/docs/**"], &["{home}/.ssh/**"])), "reads only: its worktree, docs/** in the project; never reads: .ssh/** in your home folder");
        assert_eq!(rule_sentence(&rule(RuleKind::Tool, &[], &["WebFetch"])), "never uses the tool: WebFetch");
    }

    #[test]
    fn the_summary_line_follows_the_choices() {
        let (mut app, _) = open_app(&[]);
        rules_tab(&mut app);
        assert!(app.rules_summary().starts_with("The Planner can change only its plan, run only commands that read, only look at git"), "{}", app.rules_summary());
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.settings.rules_role, RulesRole::Worker);
        let row = app.rules_rows().iter().position(|r| matches!(r, RulesRow::Move { opt: MoveOpt::SendBack, on: true, .. }));
        assert!(row.is_some(), "the Worker's send-back row, on by default");
        assert!(matches!(&app.rules_rows()[row.unwrap()], RulesRow::Move { label, .. } if label.ends_with("up to 3 rounds")));
    }

    #[test]
    fn the_agents_own_file_shows_and_opens() {
        let (mut app, _) = open_app(&[]);
        let data = std::env::temp_dir().join(format!("tt-rules-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(data.join("agents")).unwrap();
        std::fs::write(data.join("agents").join("worker.md"), "1. Do it well.\n").unwrap();
        let settings = tasktrail_proto::GlobalSettings { data_folder: Some(data.display().to_string()), ..Default::default() };
        app.on_daemon(DaemonMsg::Config { settings, groups: Default::default() });
        rules_tab(&mut app);
        let own = |app: &App| app.rules_rows().into_iter().find_map(|r| if let RulesRow::OwnFile { yours, .. } = r { Some(yours) } else { None });
        assert_eq!(own(&app), Some(false), "no planner.md: TaskTrail's own job");
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(own(&app), Some(true), "worker.md has steps");
        select(&mut app, |r| matches!(r, RulesRow::OwnFile { .. }));
        assert!(app.rules_hints().starts_with("Enter (or i) open"));
        let effects = press(&mut app, KeyCode::Enter);
        assert!(matches!(sent(&effects)[..], [ClientMsg::OpenAgentFile { role: RulesRole::Worker }]), "{effects:?}");
        let effects = press(&mut app, KeyCode::Up);
        assert!(sent(&effects).is_empty());
        let effects = press(&mut app, KeyCode::Char('i'));
        assert!(matches!(sent(&effects)[..], [ClientMsg::OpenAgentFile { role: RulesRole::Worker }]), "i works from any row");
        // o: the rules file that is shown.
        assert!(matches!(sent(&press(&mut app, KeyCode::Char('o')))[..], [ClientMsg::OpenRulesFile { project: None }]));
        press(&mut app, KeyCode::Char('g'));
        let here = app.project_id();
        assert!(here.is_some() && matches!(sent(&press(&mut app, KeyCode::Char('o')))[..], [ClientMsg::OpenRulesFile { project }] if *project == here));
        // A change for all projects doesn't make the screen forget this project's own.
        app.rules.as_mut().unwrap().project_rules.worker.job = "Mine.".into();
        app.on_daemon(DaemonMsg::Rules(Box::new(RulesView { global: RulesFile::defaults(), global_path: "/d/rules.toml".into(), ..Default::default() })));
        assert_eq!(app.rules.as_ref().unwrap().project_rules.worker.job, "Mine.");
        assert!(app.rules.as_ref().unwrap().project_path.is_some());
        app.rules.as_mut().unwrap().error = Some("line 3".into());
        assert!(!sent(&press(&mut app, KeyCode::Char('o'))).is_empty(), "one that doesn't read is opened to be fixed");
        let _ = std::fs::remove_dir_all(&data);
    }

    /// The settings screen on the Rules tab, with the default rules and this project's
    /// file empty.
    fn rules_tab(app: &mut App) -> Option<String> {
        press(app, KeyCode::Char('s'));
        let project = app.project_id();
        app.on_daemon(DaemonMsg::Rules(Box::new(RulesView {
            global: RulesFile::defaults(),
            global_path: "/d/rules.toml".into(),
            project: project.clone(),
            project_path: Some("/d/projects/p/rules.toml".into()),
            ..Default::default()
        })));
        app.settings.tab = Tab::Rules;
        app.settings.row = 0;
        app.clamp_settings_row();
        project
    }

    /// Selects the row `pick` finds.
    fn select(app: &mut App, pick: impl Fn(&RulesRow) -> bool) {
        app.settings.row = app.rules_rows().iter().position(pick).unwrap_or_else(|| panic!("{:?}", app.rules_rows()));
    }

    fn perm(app: &App, which: Perm) -> (String, Option<bool>, bool) {
        app.rules_rows()
            .into_iter()
            .find_map(|r| match r {
                RulesRow::Perm { perm, value, on, own } if perm == which => Some((value, on, own)),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn rules_tab_shows_permissions_as_choices_and_checkboxes() {
        let (mut app, _) = open_app(&[]);
        rules_tab(&mut app);
        // Headings aren't selected: the first row is the Planner's board.
        assert_eq!(app.rules_rows()[0], RulesRow::Heading("Where it works"));
        assert_eq!(app.settings.row, 1);
        assert_eq!(app.rules_rows()[1], RulesRow::Board("Planning".into()));
        assert_eq!(perm(&app, Perm::Write).0, "only its plan");
        assert_eq!(perm(&app, Perm::Git).0, "only look");
        assert_eq!(perm(&app, Perm::Secrets).1, Some(true));
        // ↓ skips the heading under the board.
        press(&mut app, KeyCode::Down);
        assert_eq!(app.rules_rows()[app.settings.row], RulesRow::Job(String::new()));

        // The Worker may merge: Git one step on, with →.
        press(&mut app, KeyCode::Char('r'));
        assert_eq!(app.settings.rules_role, RulesRole::Worker);
        assert_eq!(perm(&app, Perm::Git).0, "look and commit");
        select(&mut app, |r| matches!(r, RulesRow::Perm { perm: Perm::Git, .. }));
        let effects = press(&mut app, KeyCode::Right);
        let [ClientMsg::SetRules { project: None, rules }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert_eq!(rules.worker.permissions.git, Some(GitLevel::Merge));
        assert_eq!(perm(&app, Perm::Git).0, "commit, merge and rebase");
        let merged = rules::merge(rules, None, RulesRole::Worker);
        assert!(rules::check(&merged.rules, &Places::default(), "/", &rules::test_payload("git merge main")).is_none(), "merging is allowed");
        assert!(rules::check(&merged.rules, &Places::default(), "/", &rules::test_payload("git push")).is_some(), "pushing never is");
        // ← goes back.
        press(&mut app, KeyCode::Left);
        assert_eq!(perm(&app, Perm::Git).0, "look and commit");

        // A checkbox: Space switches it, and the rule it makes stops the call.
        select(&mut app, |r| matches!(r, RulesRow::Perm { perm: Perm::Secrets, .. }));
        assert!(app.hints().starts_with("Space switch"), "{}", app.hints());
        let effects = press(&mut app, KeyCode::Char(' '));
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!() };
        assert_eq!(rules.worker.permissions.secrets, Some(false));
        press(&mut app, KeyCode::Char('t'));
        for c in "read .env".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Enter);
        assert!(app.message.as_deref().unwrap().starts_with("Stopped by the Secret files choice (off)"), "{:?}", app.message);

        // ←→ on a row without a choice still switch tabs.
        select(&mut app, |r| matches!(r, RulesRow::Job(_)));
        press(&mut app, KeyCode::Right);
        assert_eq!(app.settings.tab, Tab::Events);
    }

    #[test]
    fn this_project_sets_its_own_and_u_goes_back_to_all_projects() {
        let (mut app, _) = open_app(&[]);
        let project = rules_tab(&mut app);
        press(&mut app, KeyCode::Char('r'));
        press(&mut app, KeyCode::Char('g'));
        assert!(app.rules_here());
        // Shown as for all projects until set here.
        assert_eq!(perm(&app, Perm::Write), ("its task's worktree".into(), None, false));
        select(&mut app, |r| matches!(r, RulesRow::Perm { perm: Perm::Web, .. }));
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetRules { project: Some(p), rules }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(Some(p.clone()), project);
        assert_eq!(rules.worker.permissions, Permissions { web: Some(false), ..Default::default() });
        assert_eq!(perm(&app, Perm::Web), (String::new(), Some(false), true));
        assert!(app.hints().contains("u as for all projects"));
        let effects = press(&mut app, KeyCode::Char('u'));
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!() };
        assert!(rules.worker.permissions.is_empty());

        // The moves: a checkbox each; the first change copies the moves for all projects.
        select(&mut app, |r| matches!(r, RulesRow::Move { opt: MoveOpt::Start, .. }));
        let effects = press(&mut app, KeyCode::Char(' '));
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!() };
        assert_eq!(rules.worker.moves, Some(Moves { next: true, back: vec![], on_arrival: Arrival::Wait, on_send_back: Arrival::Start }));
        select(&mut app, |r| matches!(r, RulesRow::Move { opt: MoveOpt::Back(b), .. } if b == "planning"));
        let effects = press(&mut app, KeyCode::Char(' '));
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!() };
        assert_eq!(rules.worker.moves.as_ref().unwrap().back, ["planning"]);

        // An advanced rule for this project only.
        assert!(!app.rules_rows().contains(&RulesRow::AddRule), "out of the way until there is one");
        press(&mut app, KeyCode::Char('n'));
        if let Some(Dialog::Input { input, .. }) = &mut app.dialog {
            *input = TextInput::new("kind = shell | name = no installs | deny = npm install * | message = Ask the user.");
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetRules { project: Some(_), rules }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert_eq!(rules.worker.rules[0].name, "no installs");
        assert!(matches!(&app.rules_rows()[app.settings.row], RulesRow::Rule { index: 0, .. }));
        press(&mut app, KeyCode::Char('d'));
        assert!(matches!(app.dialog, Some(Dialog::ConfirmRuleRemove { index: 0, .. })));
        let effects = press(&mut app, KeyCode::Char('y'));
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!() };
        assert!(rules.worker.rules.is_empty());
    }

    fn typed(app: &mut App, text: &str) -> Vec<Effect> {
        text.chars().for_each(|c| drop(press(app, KeyCode::Char(c))));
        press(app, KeyCode::Enter)
    }

    #[test]
    fn an_access_list_is_made_without_typing_a_rule() {
        let (mut app, _) = open_app(&[]);
        rules_tab(&mut app);
        press(&mut app, KeyCode::Char('r'));
        select(&mut app, |r| matches!(r, RulesRow::Access { mode: Mode::Choices, .. }));
        let effects = press(&mut app, KeyCode::Right);
        let [ClientMsg::SetRules { project: None, rules }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert!(rules.worker.access.as_ref().unwrap().listed());
        assert!(app.rules_summary().contains("can't do anything yet"), "{}", app.rules_summary());
        let perms: Vec<Perm> = app.rules_rows().iter().filter_map(|r| if let RulesRow::Perm { perm, .. } = r { Some(*perm) } else { None }).collect();
        assert_eq!(perms, [Perm::Secrets, Perm::Git, Perm::Web], "the list takes the place of the others");

        select(&mut app, |r| *r == RulesRow::AddListed(ListKind::Path));
        press(&mut app, KeyCode::Enter);
        assert!(sent(&typed(&mut app, "../x")).is_empty() && app.message.as_deref().unwrap().contains("without .."));
        press(&mut app, KeyCode::Enter);
        let effects = typed(&mut app, "src\\");
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert_eq!(rules.worker.access.as_ref().unwrap().allow, [Allow::new("src", Level::ReadOnly)]);
        // The new row is selected: → goes through what it may do, 3 ticks "create".
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Char('3'));
        assert!(matches!(&app.rules_rows()[app.settings.row], RulesRow::File { file, .. } if file.can == [Act::Read, Act::Change, Act::Create]));
        // A click on the first checkbox: no reading, so no changing.
        let row = app.settings.row;
        app.on_mouse(crate::mouse::Mouse::click(crate::mouse::Target::Field { index: row, step: crate::mouse::CELL }));
        assert!(matches!(&app.rules_rows()[row], RulesRow::File { file, .. } if file.can == [Act::Create] && file.label() == "create"));
        press(&mut app, KeyCode::Right);
        assert!(matches!(&app.rules_rows()[row], RulesRow::File { file, .. } if file.level() == Some(Level::ReadWrite)));
        // One with no access in it, by the same row.
        select(&mut app, |r| *r == RulesRow::AddListed(ListKind::Path));
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "src/gen");
        press(&mut app, KeyCode::Left);
        assert!(matches!(&app.rules_rows()[app.settings.row], RulesRow::File { file, .. } if file.path == "src/gen" && file.level() == Some(Level::NoAccess)));

        for (kind, text) in [(ListKind::Command, "npm test *"), (ListKind::BlockCommand, "npm install")] {
            select(&mut app, |r| *r == RulesRow::AddListed(kind));
            press(&mut app, KeyCode::Enter);
            typed(&mut app, text);
            assert!(matches!(&app.rules_rows()[app.settings.row], RulesRow::Listed { kind: k, text: t, .. } if (*k, t.as_str()) == (kind, text)));
        }
        let mut test = |call: &str| {
            press(&mut app, KeyCode::Char('t'));
            typed(&mut app, call);
            app.message.clone().unwrap()
        };
        assert!(test("npm test x").starts_with("Allowed"));
        assert!(test("write src/new-file.rs").starts_with("Allowed"));
        assert!(test("write src/gen/x.rs").starts_with("Stopped by a blocked row"));
        assert!(test("cargo build").starts_with("Stopped by the access list"));

        // This project starts from the list for all, and u goes back to it.
        press(&mut app, KeyCode::Char('g'));
        select(&mut app, |r| matches!(r, RulesRow::Listed { kind: ListKind::Command, .. }));
        let effects = press(&mut app, KeyCode::Char('d'));
        let [ClientMsg::SetRules { project: Some(_), rules }] = sent(&effects)[..] else { panic!("{effects:?}") };
        let own = rules.worker.access.as_ref().unwrap();
        assert!(own.commands.is_empty() && own.block == ["src/gen"]);
        assert!(app.rules_rows().iter().any(|r| matches!(r, RulesRow::Access { mode: Mode::Listed, own: true })));
        select(&mut app, |r| matches!(r, RulesRow::Access { .. }));
        press(&mut app, KeyCode::Char('u'));
        assert!(app.rules_rows().iter().any(|r| matches!(r, RulesRow::Listed { kind: ListKind::Command, .. })));
    }

    #[test]
    fn everything_is_allowed_then_a_file_is_limited() {
        let (mut app, _) = open_app(&[]);
        rules_tab(&mut app);
        press(&mut app, KeyCode::Char('r'));
        select(&mut app, |r| matches!(r, RulesRow::Access { .. }));
        press(&mut app, KeyCode::Left);
        assert_eq!(app.rules_summary(), "The Worker can do everything but push.");
        assert!(!app.rules_rows().iter().any(|r| matches!(r, RulesRow::Perm { .. })), "nothing to set there");
        select(&mut app, |r| *r == RulesRow::AddListed(ListKind::Path));
        press(&mut app, KeyCode::Enter);
        let effects = typed(&mut app, "src/config.rs");
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(rules.worker.access.as_ref().unwrap().block, ["src/config.rs"]);
        let effects = press(&mut app, KeyCode::Right);
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        let a = rules.worker.access.as_ref().unwrap();
        assert!(a.block.is_empty() && a.read_only == ["src/config.rs"], "{a:?}");
        let mut test = |call: &str| {
            press(&mut app, KeyCode::Char('t'));
            typed(&mut app, call);
            app.message.clone().unwrap()
        };
        assert!(test("write src/other.rs").starts_with("Allowed") && test("read src/config.rs").starts_with("Allowed") && test("git merge x").starts_with("Allowed"));
        assert!(test("write src/config.rs").starts_with("Stopped by a read-only file"));
        // Another name keeps what it may do; d takes the limit away.
        press(&mut app, KeyCode::Enter);
        typed(&mut app, "x");
        assert!(matches!(&app.rules_rows()[app.settings.row], RulesRow::File { file, .. } if file.path == "src/config.rsx" && file.level() == Some(Level::ReadOnly)));
        press(&mut app, KeyCode::Char('d'));
        assert_eq!(app.rules_summary(), "The Worker can do everything but push.");
        // → is back to the permissions.
        select(&mut app, |r| matches!(r, RulesRow::Access { .. }));
        press(&mut app, KeyCode::Right);
        assert!(app.rules_rows().iter().any(|r| matches!(r, RulesRow::Perm { perm: Perm::Write, .. })));
    }

    #[test]
    fn your_agents_choose_their_column_and_place() {
        let (_, mut p) = open_app(&[]);
        p.add_regular("QA").unwrap();
        let mut app = App::new(Some("/r".into()), None);
        app.on_daemon(DaemonMsg::ProjectOpened {
            project: tasktrail_proto::ProjectView { meta: p.meta.clone(), boards: p.boards.clone(), cards: vec![] },
        });
        rules_tab(&mut app);

        // TaskTrail's own agents can't be removed.
        press(&mut app, KeyCode::Char('x'));
        assert!(app.dialog.is_none());

        // A new column agent for all projects: its own column after Review, no changes allowed.
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Enter);
        for c in "Security".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetRules { project: None, rules }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert_eq!(rules.agents[0].name, "Security");
        let role = app.settings.rules_role;
        assert_eq!(role.name(), "Security");
        assert_eq!(app.rules_rows()[app.settings.row], RulesRow::Type { column: true, own: true });
        select(&mut app, |r| matches!(r, RulesRow::Column { .. }));
        assert_eq!(perm(&app, Perm::Write).0, "no files (notes in temp only)");
        // The same name again is refused.
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Char('1'));
        for c in "security".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        assert!(sent(&press(&mut app, KeyCode::Enter)).is_empty());

        // → takes over the QA column; ← gives it its own again.
        let effects = press(&mut app, KeyCode::Right);
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert_eq!(rules.agents[0].column, "QA");
        let effects = press(&mut app, KeyCode::Left);
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!() };
        assert_eq!(rules.agents[0].column, "");
        // Enter renames its own column.
        press(&mut app, KeyCode::Enter);
        if let Some(Dialog::Input { input, .. }) = &mut app.dialog {
            assert_eq!(input.text(), "Security");
            *input = TextInput::new("Security check");
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!() };
        assert_eq!(rules.agents[0].column, "Security check");

        // Its place: after Work in Progress, and it may then send cards back to Planning
        // and Work in Progress only.
        select(&mut app, |r| matches!(r, RulesRow::Place { .. }));
        let effects = press(&mut app, KeyCode::Right);
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!() };
        assert_eq!(rules.agents[0].after, "wip");
        let backs = app.rules_rows().iter().filter(|r| matches!(r, RulesRow::Move { opt: MoveOpt::Back(_), .. })).count();
        assert_eq!(backs, 2);

        // A second agent there: K and J order them.
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Char('1'));
        for c in "Docs".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        press(&mut app, KeyCode::Enter);
        select(&mut app, |r| matches!(r, RulesRow::Place { .. }));
        press(&mut app, KeyCode::Right);
        let effects = press(&mut app, KeyCode::Char('K'));
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert_eq!(rules.agents.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Docs", "Security"]);
        assert!(sent(&press(&mut app, KeyCode::Char('K'))).is_empty(), "already first");

        // A click on an agent's chip shows it.
        app.on_mouse(crate::mouse::Mouse::click(crate::mouse::Target::Agent(4)));
        assert_eq!(app.settings.rules_role, role);

        // In this project, removing an agent for all projects turns it off here.
        press(&mut app, KeyCode::Char('g'));
        app.settings.rules_role = role;
        press(&mut app, KeyCode::Char('x'));
        assert!(matches!(&app.dialog, Some(Dialog::ConfirmAgentRemove { name }) if name == "Security"));
        let effects = press(&mut app, KeyCode::Char('y'));
        let [ClientMsg::SetRules { project: Some(_), rules }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert!(rules.agents[0].off);
        assert!(!app.rules_roles().contains(&role));
        assert_eq!(app.settings.rules_role, RulesRole::Planner);
    }

    #[test]
    fn a_new_agent_is_a_column_agent_or_a_card_agent() {
        let (mut app, _) = open_app(&[]);
        rules_tab(&mut app);
        press(&mut app, KeyCode::Char('a'));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        for c in "Tidy".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!("{effects:?} {:?}", app.message) };
        assert!(!rules.agents[0].has_column());
        assert!(!app.rules_rows().iter().any(|r| matches!(r, RulesRow::Column { .. } | RulesRow::Place { .. })));

        // A project's own permission doesn't change its type.
        press(&mut app, KeyCode::Char('g'));
        select(&mut app, |r| matches!(r, RulesRow::Perm { perm: Perm::Web, .. }));
        press(&mut app, KeyCode::Char(' '));
        assert!(app.rules_rows().contains(&RulesRow::Type { column: false, own: false }));

        // ← → changes the type.
        select(&mut app, |r| matches!(r, RulesRow::Type { .. }));
        press(&mut app, KeyCode::Right);
        assert!(app.rules_rows().contains(&RulesRow::Type { column: true, own: true }));
    }

    #[test]
    fn clicks_switch_checkboxes_and_step_choices() {
        use crate::mouse::{Mouse, Target};
        let (mut app, _) = open_app(&[]);
        rules_tab(&mut app);
        let web = app.rules_rows().iter().position(|r| matches!(r, RulesRow::Perm { perm: Perm::Web, .. })).unwrap();
        let effects = app.on_mouse(Mouse::click(Target::Field { index: web, step: 0 }));
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(rules.planner.permissions.web, Some(false));
        let shell = app.rules_rows().iter().position(|r| matches!(r, RulesRow::Perm { perm: Perm::Shell, .. })).unwrap();
        let effects = app.on_mouse(Mouse::click(Target::Field { index: shell, step: 1 }));
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!(rules.planner.permissions.shell, Some(ShellLevel::Test));
        // A click on a heading selects the row under it.
        app.on_mouse(Mouse::click(Target::Row(0)));
        assert_eq!(app.settings.row, 1);
    }
}

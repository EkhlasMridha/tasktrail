//! `@` on a card or a column with no agent of its own (PLAN.md, 45): give the card to one
//! of the user's card agents, now, or have that agent take every card that comes to the board.

use tasktrail_core::model::{AgentRole, BoardKind, CardMeta};
use tasktrail_core::{permissions, readymade, rules};
use tasktrail_proto::{BoardId, CardId, ClientMsg};

use super::busy::Until;
use super::{App, Dialog, Effect, Key, KeyCode, Screen};
use crate::settings::Tab;
use crate::text::TextInput;

/// What the agent is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GiveFor {
    /// This card, now.
    Card,
    /// Every card that comes to the board.
    Board,
    /// The board goes without the agent it has.
    Nobody,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GiveField {
    Agent,
    Note,
    For,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GiveForm {
    /// `None`: on an empty column, or the column's agent was clicked.
    pub card: Option<CardId>,
    pub board: BoardId,
    pub board_name: String,
    /// The chosen agent's name; `None`: the first of the list. By name, because the list
    /// can come after the window opened.
    pub picked: Option<String>,
    pub note: TextInput,
    pub what: GiveFor,
    pub field: GiveField,
}

/// A row of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GiveChoice {
    pub name: String,
    pub hint: String,
    /// Not in the user's rules yet: giving it adds it.
    pub ready_made: bool,
}

/// The last row: write a new agent.
pub const NEW_AGENT: &str = "+ a new agent…";

fn first_line(job: &str) -> String {
    let line = job.trim().lines().next().unwrap_or_default();
    line.split(". ").next().unwrap_or(line).trim_end_matches('.').to_string()
}

impl App {
    /// The agent that takes the cards of a board with none of its own.
    pub fn board_agent(&self, board: &str) -> Option<&tasktrail_core::settings::BoardAgent> {
        self.model()?.meta.settings.board_agents.get(board)
    }

    /// The agent the card was given where it is, while it isn't done with it.
    pub fn guest_role(&self, card: &str) -> Option<AgentRole> {
        self.model()?.cards.get(card)?.guest_here().filter(|g| !g.done).map(|g| g.role)
    }

    /// `@`: on a card (`None`: on the column at `col`).
    pub(super) fn open_give(&mut self, card: Option<CardId>, col: usize) -> Vec<Effect> {
        let Some(m) = self.model() else { return vec![] };
        let home = card.as_ref().and_then(|c| m.cards.get(c)).map(|c| c.home_board.clone());
        // A card only placed on a branch column lives elsewhere: it is given there.
        let board = home.or_else(|| m.boards.get(col).map(|b| b.id.clone()));
        let Some(board) = board.and_then(|id| m.boards.iter().find(|b| b.id == id)).cloned() else { return vec![] };
        if !board.kind.takes_guests() {
            let own = AgentRole::of_kind(&board.kind).map_or("an agent", |r| r.name());
            self.message = Some(format!("The {own} works on {}: c starts it. @ gives a card to another agent on boards without one.", board.name));
            return vec![];
        }
        let set = m.meta.settings.board_agents.get(&board.id).map(|a| a.agent.clone());
        let what = if card.is_some() { GiveFor::Card } else { GiveFor::Board };
        self.dialog = Some(Dialog::Give(Box::new(GiveForm { card, board: board.id, board_name: board.name, picked: set, note: TextInput::default(), what, field: GiveField::Agent })));
        if self.rules.as_ref().is_some_and(|v| v.project == self.project_id()) {
            return vec![];
        }
        vec![Effect::Send(ClientMsg::GetRules { project: self.project_id() })]
    }

    /// The user's card agents, the one used last on this board first, then the ready-made ones
    /// they don't have. Without [`NEW_AGENT`].
    pub fn give_choices(&self, board: &str) -> Vec<GiveChoice> {
        let Some(view) = &self.rules else { return vec![] };
        let here = self.project_id().filter(|p| view.project.as_ref() == Some(p)).map(|_| &view.project_rules);
        let agents = rules::agents(&view.global, here);
        let mut out: Vec<GiveChoice> = agents
            .iter()
            .filter(|a| !a.has_column())
            .map(|a| {
                let hint = readymade::find(&a.name).filter(|r| r.job == a.rules.job).map(|r| r.hint.to_string());
                GiveChoice { name: a.role().name().to_string(), hint: hint.unwrap_or_else(|| first_line(&a.rules.job)), ready_made: false }
            })
            .collect();
        let used = |name: &str| {
            let role = AgentRole::custom(name);
            let cards = self.model().map(|m| m.cards.values());
            cards.into_iter().flatten().flat_map(|c| &c.sessions).filter(|s| s.role == role && s.guest.as_deref() == Some(board)).map(|s| s.started_at).max()
        };
        out.sort_by_key(|c| std::cmp::Reverse(used(&c.name)));
        let missing = readymade::ALL.iter().filter(|r| !agents.iter().any(|a| a.name.eq_ignore_ascii_case(r.name)));
        out.extend(missing.map(|r| GiveChoice { name: r.name.into(), hint: r.hint.into(), ready_made: true }));
        out
    }

    /// The chosen row: at the list's length it is [`NEW_AGENT`].
    pub fn give_index(&self, f: &GiveForm) -> usize {
        let list = self.give_choices(&f.board);
        match f.picked.as_deref() {
            Some(NEW_AGENT) => list.len(),
            Some(p) => list.iter().position(|c| c.name.eq_ignore_ascii_case(p)).unwrap_or(0),
            None => 0,
        }
    }

    /// What `For` can be here.
    pub fn give_whats(&self, f: &GiveForm) -> Vec<GiveFor> {
        let mut out = vec![];
        if f.card.is_some() {
            out.push(GiveFor::Card);
        }
        out.push(GiveFor::Board);
        if self.board_agent(&f.board).is_some() {
            out.push(GiveFor::Nobody);
        }
        out
    }

    pub fn give_what_label(&self, f: &GiveForm) -> String {
        match f.what {
            GiveFor::Card => format!("{}, now", f.card.as_deref().map(|c| self.code_of(c)).unwrap_or_default()),
            GiveFor::Board => format!("every card that comes to {}", f.board_name),
            GiveFor::Nobody => format!("no agent for {} any more", f.board_name),
        }
    }

    fn code_of(&self, card: &str) -> String {
        self.model().and_then(|m| m.cards.get(card)).map(|c| c.code().to_string()).unwrap_or_else(|| card.to_string())
    }

    /// What Enter does, in words: the lines under the form.
    pub fn give_says(&self, f: &GiveForm) -> Vec<String> {
        let Some(m) = self.model() else { return vec![] };
        let list = self.give_choices(&f.board);
        let Some(choice) = list.get(self.give_index(f)) else {
            return vec!["Its name comes first, then its job and what it may do.".into()];
        };
        if f.what == GiveFor::Nobody {
            return vec![format!("Cards that come to {} start no agent by themselves.", f.board_name)];
        }
        let kind = m.boards.iter().find(|b| b.id == f.board).map(|b| b.kind.clone()).unwrap_or(BoardKind::Todo);
        let card = f.card.as_ref().and_then(|c| m.cards.get(c)).filter(|_| f.what == GiveFor::Card);
        let mut out = vec![self.give_may(&choice.name, &kind, card)];
        let role = AgentRole::custom(&choice.name);
        let cards = match readymade::find(&choice.name).filter(|_| choice.ready_made) {
            Some(r) => r.agent().rules.cards,
            None => self.cards_of(role),
        };
        if cards.works(role) {
            out.push(cards.says(role).into());
        }
        if f.what == GiveFor::Board {
            let there = m.boards.iter().find(|b| b.id == f.board).map_or(0, |b| b.card_ids.len());
            if there > 0 {
                out.push(format!("The {there} already there {} left alone.", if there == 1 { "is" } else { "are" }));
            }
        }
        if choice.ready_made {
            out.push(format!("Adds the {} to your agents: Settings → Agent rules.", choice.name));
        }
        out
    }

    /// What the agent may do with the code there.
    fn give_may(&self, name: &str, kind: &BoardKind, card: Option<&CardMeta>) -> String {
        let worktree = card.is_none_or(|c| c.workspace.as_ref().is_some_and(|w| !w.in_primary && !w.missing));
        if *kind != BoardKind::Regular || !worktree {
            return "Only reads your code here, and sends you a report. The card stays where it is.".into();
        }
        let role = AgentRole::custom(name);
        let global = self.rules.as_ref().map(|v| v.global.role(role).permissions.clone()).unwrap_or_default();
        let p = self.rules.as_ref().map(|v| v.project_rules.role(role).permissions.over(&global)).unwrap_or(global);
        let p = if self.rules.as_ref().is_some_and(|v| v.global.agent(role).is_none() && v.project_rules.agent(role).is_none()) { permissions::Permissions::for_new_agent() } else { p };
        permissions::summary(role, &p.resolve())
    }

    pub(super) fn on_key_give(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::Give(form)) = &self.dialog else { return vec![] };
        let mut f = (**form).clone();
        let list = self.give_choices(&f.board);
        let mut row = self.give_index(&f);
        let fields = if f.what == GiveFor::Card { vec![GiveField::Agent, GiveField::Note, GiveField::For] } else { vec![GiveField::Agent, GiveField::For] };
        let at = fields.iter().position(|x| *x == f.field).unwrap_or(0);
        match key.code {
            KeyCode::Esc => {
                self.dialog = None;
                return vec![];
            }
            KeyCode::Enter => return self.finish_give(f, list.get(row).cloned()),
            KeyCode::Tab => f.field = fields[(at + 1) % fields.len()],
            KeyCode::BackTab => f.field = fields[(at + fields.len() - 1) % fields.len()],
            KeyCode::Down if f.field == GiveField::Agent => {
                if row == list.len() {
                    f.field = fields[1];
                } else {
                    row += 1;
                }
            }
            KeyCode::Up if f.field == GiveField::Agent => row = row.saturating_sub(1),
            KeyCode::Down => f.field = fields[(at + 1).min(fields.len() - 1)],
            KeyCode::Up => f.field = fields[at.saturating_sub(1)],
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') if f.field == GiveField::For => {
                let whats = self.give_whats(&f);
                let i = whats.iter().position(|w| *w == f.what).unwrap_or(0);
                let step = if key.code == KeyCode::Left { whats.len() - 1 } else { 1 };
                f.what = whats[(i + step) % whats.len()];
            }
            KeyCode::Char('e') if f.field == GiveField::Agent => {
                let Some(choice) = list.get(row).cloned() else { return self.new_agent_from_give() };
                if choice.ready_made {
                    self.message = Some(format!("The {} gets rules of its own once you give it a card.", choice.name));
                    return vec![];
                }
                let out = self.open_agent_rules();
                self.settings.rules_role = AgentRole::custom(&choice.name);
                self.settings.row = 0;
                return out;
            }
            _ if f.field == GiveField::Note => {
                f.note.on_key(&key);
            }
            _ => {}
        }
        if f.field == GiveField::Agent {
            f.picked = Some(list.get(row).map_or(NEW_AGENT.to_string(), |c| c.name.clone()));
        }
        self.dialog = Some(Dialog::Give(Box::new(f)));
        vec![]
    }

    fn open_agent_rules(&mut self) -> Vec<Effect> {
        self.dialog = None;
        let out = self.open_settings();
        self.settings.tab = Tab::Rules;
        self.settings.rules_here = false;
        self.screen = Screen::Settings;
        out
    }

    /// The last row of the list: a new agent, with no column of its own.
    fn new_agent_from_give(&mut self) -> Vec<Effect> {
        let out = self.open_agent_rules();
        self.dialog = Some(Dialog::Input {
            purpose: super::InputPurpose::NewAgent { column: false },
            title: "A new card agent: its name (e.g. Splitter)".into(),
            input: TextInput::default(),
        });
        out
    }

    fn finish_give(&mut self, f: GiveForm, choice: Option<GiveChoice>) -> Vec<Effect> {
        let Some(project) = self.project_id() else { return vec![] };
        if self.rules.is_none() {
            // The list isn't there yet.
            return vec![];
        }
        if f.what == GiveFor::Nobody {
            self.dialog = None;
            self.message = Some(format!("{} has no agent any more.", f.board_name));
            return vec![Effect::Send(ClientMsg::SetBoardAgent { project, board: f.board, agent: None, on_arrival: false })];
        }
        let Some(choice) = choice else { return self.new_agent_from_give() };
        self.dialog = None;
        match (f.what, f.card) {
            (GiveFor::Card, Some(card)) => {
                let (cols, rows) = self.term_area;
                let role = AgentRole::custom(&choice.name);
                let start = ClientMsg::GiveAgent { project, card: card.clone(), agent: choice.name.clone(), note: f.note.text().trim().to_string(), cols, rows };
                // Its CLI is at its usage limit: another CLI first.
                if let Some(effects) = self.offer_fallback(&card, role, start.clone()) {
                    return effects;
                }
                self.focus = Some(card.clone());
                self.set_busy(&card, format!("starting the {}…", choice.name), Until::Session);
                vec![Effect::Send(start)]
            }
            _ => {
                self.message = Some(format!("The {} takes every card that comes to {} (@ on the column changes it).", choice.name, f.board_name));
                vec![Effect::Send(ClientMsg::SetBoardAgent { project, board: f.board, agent: Some(choice.name), on_arrival: true })]
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::open_app_with_todo;
    use tasktrail_core::rules::{CustomAgent, RulesFile, NO_COLUMN};
    use tasktrail_proto::{DaemonMsg, RulesView};

    fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
        app.on_key(Key::plain(code))
    }

    fn sent(effects: &[Effect]) -> Vec<&ClientMsg> {
        effects.iter().filter_map(|e| if let Effect::Send(m) = e { Some(m) } else { None }).collect()
    }

    fn rules(app: &mut App, names: &[&str]) {
        let mut global = RulesFile::defaults();
        for n in names {
            let mut a = CustomAgent::new(n, NO_COLUMN);
            a.rules.job = format!("{n} things. Then more.");
            global.agents.push(a);
        }
        app.on_daemon(DaemonMsg::Rules(Box::new(RulesView { project: Some("p".into()), global, ..Default::default() })));
    }

    fn form(app: &App) -> &GiveForm {
        let Some(Dialog::Give(f)) = &app.dialog else { panic!("{:?}", app.dialog) };
        f
    }

    #[test]
    fn a_card_is_given_to_the_chosen_agent_with_a_note() {
        let (mut app, _) = open_app_with_todo(&["a"]);
        let card = app.selected_card().unwrap();
        let effects = press(&mut app, KeyCode::Char('@'));
        assert!(matches!(sent(&effects)[..], [ClientMsg::GetRules { .. }]));
        // Before the list is there Enter does nothing, and the window stays.
        assert!(press(&mut app, KeyCode::Enter).is_empty() && matches!(app.dialog, Some(Dialog::Give(_))));
        rules(&mut app, &["Splitter"]);
        let list = app.give_choices("todo");
        assert_eq!(list.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["Splitter", "Story writer", "Estimator", "Board tidier", "Researcher", "Helper"]);
        assert_eq!(list[0].hint, "Splitter things");
        assert!(!list[0].ready_made && list[1].ready_made);
        assert!(app.give_says(form(&app)).iter().any(|l| l.contains("you approve them")));
        assert!(app.give_says(form(&app))[0].starts_with("Only reads your code"));
        press(&mut app, KeyCode::Tab);
        for c in "by API e".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::GiveAgent { card: given, agent, note, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert_eq!((given, agent.as_str(), note.as_str()), (&card, "Splitter", "by API e"));
    }

    #[test]
    fn a_column_agent_is_not_offered() {
        let (mut app, _) = open_app_with_todo(&["a"]);
        press(&mut app, KeyCode::Char('@'));
        let mut global = RulesFile::defaults();
        global.agents.push(CustomAgent::new("Security", "review"));
        app.on_daemon(DaemonMsg::Rules(Box::new(RulesView { project: Some("p".into()), global, ..Default::default() })));
        assert!(app.give_choices("todo").iter().all(|c| c.name != "Security"));
    }

    #[test]
    fn a_ready_made_agent_says_it_is_added_and_the_board_can_have_one() {
        let (mut app, _) = open_app_with_todo(&["a"]);
        press(&mut app, KeyCode::Char('@'));
        rules(&mut app, &[]);
        assert!(app.give_says(form(&app)).iter().any(|l| l.contains("Adds the Splitter")));
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::Right);
        assert_eq!(form(&app).what, GiveFor::Board);
        assert!(app.give_says(form(&app)).iter().any(|l| l.contains("1 already there is left alone")));
        let effects = press(&mut app, KeyCode::Enter);
        assert!(matches!(sent(&effects)[..], [ClientMsg::SetBoardAgent { agent: Some(a), on_arrival: true, .. }] if a == "Splitter"), "{effects:?}");
    }

    #[test]
    fn a_board_with_an_agent_of_its_own_says_who_works_there() {
        let (mut app, _) = open_app_with_todo(&[]);
        press(&mut app, KeyCode::Right);
        assert!(press(&mut app, KeyCode::Char('@')).is_empty());
        assert!(app.dialog.is_none());
        assert!(app.message.as_deref().unwrap().contains("The Planner works on Planning"), "{:?}", app.message);
    }

    #[test]
    fn the_last_row_writes_a_new_agent_without_a_column() {
        let (mut app, _) = open_app_with_todo(&["a"]);
        press(&mut app, KeyCode::Char('@'));
        rules(&mut app, &[]);
        for _ in readymade::ALL {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::Enter);
        for c in "Tidy".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let effects = press(&mut app, KeyCode::Enter);
        let [ClientMsg::SetRules { rules, .. }] = sent(&effects)[..] else { panic!("{effects:?}") };
        assert!(!rules.agents[0].has_column());
    }
}

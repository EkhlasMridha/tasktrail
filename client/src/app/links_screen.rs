//! The settings screen's Agent links tab (PLAN.md, 41.1): which agent may ask which other
//! one. The chosen agent is on the left and the others on the right, with an arrow each way.

use tasktrail_core::rules;
use tasktrail_core::settings::AskSettings;
use tasktrail_proto::{ClientMsg, RulesRole};

use super::{App, Effect};
use crate::keys::{Key, KeyCode};

/// The most questions per session that ← → go to.
const MOST: u32 = 20;

/// One thing on the tab that can be selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkRow {
    /// An arrow: `from` may ask `to`, or not.
    Arrow { from: RulesRole, to: RulesRole, on: bool },
    /// Questions per session; 0: no limit.
    PerSession(u32),
}

impl App {
    /// All agents that can be linked: TaskTrail's three, the user's for all projects, and
    /// the open project's own.
    pub fn link_agents(&self) -> Vec<RulesRole> {
        let mut out = RulesRole::BUILT_IN.to_vec();
        if let Some(view) = &self.rules {
            let here = self.model().map(|_| &view.project_rules);
            out.extend(rules::agents(&view.global, here).iter().map(|a| a.role()));
        }
        out
    }

    /// The agent on the left.
    pub fn link_agent(&self) -> RulesRole {
        Some(self.settings.rules_role).filter(|r| self.link_agents().contains(r)).unwrap_or_default()
    }

    fn ask_settings(&self) -> Option<&AskSettings> {
        self.config.as_ref().map(|c| &c.settings.ask)
    }

    /// Two arrows for each other agent, out then in, and the questions per session.
    pub fn link_rows(&self) -> Vec<LinkRow> {
        let Some(ask) = self.ask_settings() else { return vec![] };
        let me = self.link_agent();
        let arrow = |from, to| LinkRow::Arrow { from, to, on: ask.allows(from, to) };
        let mut rows: Vec<LinkRow> = self.link_agents().into_iter().filter(|a| *a != me).flat_map(|a| [arrow(me, a), arrow(a, me)]).collect();
        rows.push(LinkRow::PerSession(ask.per_run));
        rows
    }

    /// Every link that is on, in words.
    pub fn links_summary(&self) -> String {
        let Some(ask) = self.ask_settings() else { return String::new() };
        let agents = self.link_agents();
        let on: Vec<String> = agents.iter().flat_map(|from| ask.targets(*from, &agents).into_iter().map(move |to| format!("{} → {}", from.name(), to.name()))).collect();
        if on.is_empty() {
            "No agent may ask another yet.".into()
        } else {
            format!("On now: {}", on.join(", "))
        }
    }

    /// What the bottom line says about the selected row.
    pub fn links_help(&self) -> String {
        match self.link_rows().get(self.settings.row) {
            Some(LinkRow::Arrow { from, to, on }) => format!(
                "The {} {} the {} about its work on a card. A copy of its conversation answers: the card doesn't move and no slot is used.",
                from.name(),
                if *on { "may ask" } else { "can't ask" },
                to.name()
            ),
            Some(LinkRow::PerSession(_)) => "How many questions an agent may ask in one round of its work (0: no limit). Each one costs tokens: it reads the other's conversation again.".into(),
            None => String::new(),
        }
    }

    pub fn links_hints(&self) -> &'static str {
        match self.link_rows().get(self.settings.row) {
            Some(LinkRow::PerSession(_)) => "←→ fewer or more · ↑↓ select · r agent · a add agent · Tab tab · Esc back",
            _ => "Space on/off · ↑↓ select · r agent · a add agent · ←→ tab · Esc back",
        }
    }

    /// The agent at `index` goes to the left (a click on its chip, or r).
    pub(super) fn pick_link_agent(&mut self, index: usize) {
        if let Some(role) = self.link_agents().get(index) {
            self.settings.rules_role = *role;
            self.clamp_settings_row();
        }
    }

    /// ← → on the questions per session; `None` leaves the key to the settings screen.
    pub(super) fn on_key_links_nav(&mut self, key: Key) -> Option<Vec<Effect>> {
        let Some(LinkRow::PerSession(n)) = self.link_rows().get(self.settings.row).copied() else { return None };
        let n = match key.code {
            KeyCode::Left | KeyCode::Char('h') => n.saturating_sub(1),
            KeyCode::Right | KeyCode::Char('l') => (n + 1).min(MOST.max(n)),
            _ => return None,
        };
        Some(self.change_ask(|ask| ask.per_run = n))
    }

    pub(super) fn on_key_links(&mut self, key: Key) -> Vec<Effect> {
        match key.code {
            KeyCode::Char(c @ ('r' | 'R')) => {
                let n = self.link_agents().len();
                let at = self.link_agents().iter().position(|r| *r == self.link_agent()).unwrap_or(0);
                self.pick_link_agent(if c == 'r' { at + 1 } else { at + n - 1 } % n);
                vec![]
            }
            // The same box as on the Agent rules tab.
            KeyCode::Char('a') => self.on_key_rules(key),
            KeyCode::Enter | KeyCode::Char(' ') => match self.link_rows().get(self.settings.row).copied() {
                Some(LinkRow::Arrow { from, to, on }) => self.change_ask(|ask| ask.set(from, to, !on)),
                _ => vec![],
            },
            _ => vec![],
        }
    }

    fn change_ask(&mut self, change: impl FnOnce(&mut AskSettings)) -> Vec<Effect> {
        let own: Vec<RulesRole> = self.link_agents().into_iter().filter(|r| r.is_custom()).collect();
        // Shown at once; the daemon's answer replaces it.
        let Some(config) = self.config.as_mut() else { return vec![] };
        let ask = &mut config.settings.ask;
        // The one switch from before links, written out so that its arrows can change alone.
        if std::mem::take(&mut ask.own_agents) {
            for from in own {
                RulesRole::BUILT_IN.into_iter().for_each(|to| ask.set(from, to, true));
            }
        }
        change(ask);
        vec![Effect::Send(ClientMsg::SetGlobalSettings { settings: Box::new(config.settings.clone()) })]
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::open_app;
    use super::*;
    use crate::mouse::{Mouse, Target};
    use crate::settings::Tab;
    use tasktrail_core::rules::{CustomAgent, RulesFile};
    use tasktrail_proto::{DaemonMsg, GlobalSettings, RulesView};

    /// The tab, with Security for all projects and Docs for the open one.
    fn links_tab(settings: GlobalSettings) -> App {
        let (mut app, _) = open_app(&[]);
        app.on_key(Key::plain(KeyCode::Char('s')));
        app.on_daemon(DaemonMsg::Config { settings, groups: Default::default() });
        let with = |name: &str| RulesFile { agents: vec![CustomAgent::new(name, "review")], ..Default::default() };
        app.on_daemon(DaemonMsg::Rules(Box::new(RulesView { global: with("Security"), project_rules: with("Docs"), project: app.project_id(), ..Default::default() })));
        app.settings.tab = Tab::Links;
        app.settings.row = 0;
        app
    }

    fn sent(effects: &[Effect]) -> AskSettings {
        let [Effect::Send(ClientMsg::SetGlobalSettings { settings })] = effects else { panic!("{effects:?}") };
        settings.ask.clone()
    }

    #[test]
    fn any_two_agents_are_linked_each_way_alone() {
        let mut app = links_tab(GlobalSettings::default());
        let (security, docs) = (RulesRole::custom("Security"), RulesRole::custom("Docs"));
        assert_eq!(app.link_agents(), [RulesRole::Planner, RulesRole::Worker, RulesRole::Reviewer, security, docs]);
        assert_eq!(app.link_rows().len(), 4 * 2 + 1);
        assert_eq!(app.links_summary(), "No agent may ask another yet.");

        // Security, by its chip: it may ask Docs, and the Worker may ask it.
        app.on_mouse(Mouse::click(Target::Agent(3)));
        assert_eq!(app.link_agent(), security);
        let at = |app: &App, from, to| app.link_rows().iter().position(|r| matches!(r, LinkRow::Arrow { from: f, to: t, .. } if (*f, *t) == (from, to))).unwrap();
        let row = at(&app, security, docs);
        let ask = sent(&app.on_mouse(Mouse::click(Target::Field { index: row, step: 0 })));
        assert!(ask.allows(security, docs) && !ask.allows(docs, security));
        app.settings.row = at(&app, RulesRole::Worker, security);
        assert!(app.links_help().starts_with("The Worker can't ask the Security"), "{}", app.links_help());
        let ask = sent(&app.on_key(Key::plain(KeyCode::Char(' '))));
        assert!(ask.allows(RulesRole::Worker, security) && ask.allows(security, docs), "the first one is kept");
        assert_eq!(app.links_summary(), "On now: Worker → Security, Security → Docs");
        // Off again.
        assert!(!sent(&app.on_key(Key::plain(KeyCode::Enter))).allows(RulesRole::Worker, security));

        // r goes round the agents; the last row steps with ← →, which else switch tabs.
        app.on_key(Key::plain(KeyCode::Char('r')));
        assert_eq!(app.link_agent(), docs);
        app.settings.row = app.link_rows().len() - 1;
        assert_eq!(sent(&app.on_key(Key::plain(KeyCode::Right))).per_run, 4);
        app.settings.row = 0;
        app.on_key(Key::plain(KeyCode::Right));
        assert_eq!(app.settings.tab, Tab::Rules);
    }

    #[test]
    fn the_old_switch_for_your_agents_can_be_changed_arrow_by_arrow() {
        let mut settings = GlobalSettings::default();
        settings.ask.own_agents = true;
        let mut app = links_tab(settings);
        app.pick_link_agent(3);
        assert!(matches!(app.link_rows()[0], LinkRow::Arrow { on: true, .. }));
        let ask = sent(&app.on_key(Key::plain(KeyCode::Char(' '))));
        let security = RulesRole::custom("Security");
        assert!(!ask.own_agents && !ask.allows(security, RulesRole::Planner) && ask.allows(security, RulesRole::Worker));
        assert!(ask.allows(RulesRole::custom("Docs"), RulesRole::Planner));
    }
}

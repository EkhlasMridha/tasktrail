//! `O` on a card: switch one of its agents to another CLI (PLAN-30.md, 30.17a). A small
//! picker offers the CLIs that run here, first the one the agent came from (decision 18),
//! each with its model for that role, and "all agents of this card". The daemon does the
//! switch and says what it did.

use tasktrail_proto::{AgentRole, CardId, ClientMsg, DaemonMsg, Provider};

use super::{App, Dialog, Effect, Key, KeyCode};

/// One choice in the picker.
#[derive(Debug, Clone, PartialEq)]
pub struct SwitchOption {
    pub label: String,
    pub provider: Provider,
    pub model: Option<String>,
    /// The agent to switch; `None` with `all`.
    pub role: Option<AgentRole>,
    pub all: bool,
    /// Switch at once, cutting the running turn off.
    pub now: bool,
    /// Not a switch: these are sent instead (the Run agent panel's "from its next start").
    pub later: Vec<ClientMsg>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SwitchForm {
    pub card: CardId,
    pub role: AgentRole,
    pub options: Vec<SwitchOption>,
    pub index: usize,
}

/// The provider a running agent waits to switch to, from its status line.
fn pending_to(last_event: Option<&str>) -> Option<Provider> {
    let e = last_event?;
    let at = e.find("switches to ")? + "switches to ".len();
    let rest = &e[at..];
    [Provider::Claude, Provider::Opencode, Provider::Codex].into_iter().find(|p| rest.starts_with(&format!("{} after this turn", p.name())))
}

fn f_role(o: &SwitchOption) -> &'static str {
    o.role.map(|r| r.name()).unwrap_or("agent")
}

impl App {
    /// The banner on the board while a CLI is at its usage limit (PLAN-30.md, 30.17b).
    pub fn limit_banner(&self) -> Option<String> {
        let l = self.limits.first()?;
        let now = tasktrail_core::model::now();
        let to = [Provider::Opencode, Provider::Codex, Provider::Claude]
            .into_iter()
            .find(|p| *p != l.provider && self.provider_info(*p).is_some_and(|i| i.problem.is_none()) && !self.limits.iter().any(|x| x.provider == *p));
        let paused = match l.agents.len() {
            0 => String::new(),
            1 => ": 1 agent paused".into(),
            n => format!(": {n} agents paused"),
        };
        let offer = match to {
            Some(p) => format!(". O switches them to {}, or wait.", p.name()),
            None => ". Wait for the reset.".into(),
        };
        Some(format!("{}{paused}{offer}", l.text(now)))
    }

    /// Starting an agent on a CLI at its usage limit: offer another CLI first, so it doesn't
    /// start only to stop at once (PLAN-30.md, 30.17b). `None`: start as usual.
    pub(super) fn offer_fallback(&mut self, card: &CardId, role: AgentRole, start: ClientMsg) -> Option<Vec<Effect>> {
        let meta = self.model()?.cards.get(card)?;
        let current = self.card_provider(meta, role);
        let limit = self.limits.iter().find(|l| l.provider == current)?;
        let text = limit.text(tasktrail_core::model::now());
        let project = self.project_id()?;
        let mut options: Vec<SwitchOption> = [Provider::Opencode, Provider::Codex, Provider::Claude]
            .into_iter()
            .filter(|p| *p != current && self.provider_info(*p).is_some_and(|i| i.problem.is_none()) && !self.limits.iter().any(|l| l.provider == *p))
            .map(|p| SwitchOption {
                label: format!("Start on {} · {} instead", p.name(), self.default_model(p, role).unwrap_or_else(|| "its default model".into())),
                provider: p,
                model: None,
                role: Some(role),
                all: false,
                now: false,
                later: vec![ClientMsg::SwitchAgent { project: project.clone(), card: card.clone(), role: Some(role), all: false, provider: p, model: None, now: false }, start.clone()],
            })
            .collect();
        options.push(SwitchOption { label: format!("Start on {} anyway ({text})", current.name()), provider: current, model: None, role: Some(role), all: false, now: false, later: vec![start] });
        self.dialog = Some(Dialog::Switch(Box::new(SwitchForm { card: card.clone(), role, options, index: 0 })));
        Some(vec![])
    }

    /// The Run agent panel changed a running agent's CLI: switch now, or only from its
    /// next start (PLAN-30.md, 30.17a).
    pub(super) fn ask_switch_now(&mut self, card: CardId, role: AgentRole, provider: Provider, model: Option<String>, effort: Option<ClientMsg>, later: Vec<ClientMsg>) {
        // An effort chosen with it is on the card before the switch.
        let now = effort.zip(self.project_id()).map(|(effort, project)| {
            vec![effort, ClientMsg::SwitchAgent { project, card: card.clone(), role: Some(role), all: false, provider, model: model.clone(), now: false }]
        });
        let shown = model.clone().or_else(|| self.default_model(provider, role)).unwrap_or_else(|| "its default model".into());
        let options = vec![
            SwitchOption {
                label: format!("Switch now to {} · {shown}: its work carries over (between turns, else when this turn ends)", provider.name()),
                provider,
                model: model.clone(),
                role: Some(role),
                all: false,
                now: false,
                later: now.unwrap_or_default(),
            },
            SwitchOption { label: format!("Only from its next start (it keeps running on {} now)", self.model().and_then(|m| m.cards.get(&card)).map(|c| self.card_provider(c, role).name()).unwrap_or("its CLI")), provider, model, role: Some(role), all: false, now: false, later },
        ];
        self.dialog = Some(Dialog::Switch(Box::new(SwitchForm { card, role, options, index: 0 })));
    }

    /// The picker's choices for a card's agent, best first.
    pub fn switch_options(&self, card: &str, role: AgentRole) -> Vec<SwitchOption> {
        let Some(meta) = self.model().and_then(|m| m.cards.get(card)) else { return vec![] };
        let current = self.card_provider(meta, role);
        let runs = |p: Provider| self.provider_info(p).is_some_and(|i| i.problem.is_none());
        let mut order: Vec<Provider> = Vec::new();
        let limited = |p: Provider| self.limits.iter().any(|l| l.provider == p);
        // At a limit, opencode then Codex come first; by hand, the CLI it switched from
        // last: going back (decision 18). A CLI at its own limit comes last.
        let at_limit = limited(current);
        if let Some(sw) = meta.switches.get(&role) {
            if sw.from != current && !at_limit && !limited(sw.from) {
                order.push(sw.from);
            }
        }
        let all = if at_limit { [Provider::Opencode, Provider::Codex, Provider::Claude] } else { [Provider::Claude, Provider::Opencode, Provider::Codex] };
        for p in all.into_iter().filter(|p| !limited(*p)).chain(all.into_iter().filter(|p| limited(*p))) {
            if p != current && !order.contains(&p) {
                order.push(p);
            }
        }
        order.retain(|p| runs(*p));
        let mut out = Vec::new();
        // A switch waiting for the turn's end: pressing again switches at once.
        let pending = self.agent_sessions(card).into_iter().find(|s| s.role == Some(role)).and_then(|s| pending_to(s.last_event.as_deref()));
        if let Some(p) = pending {
            out.push(SwitchOption {
                label: format!("{} now: cut its turn off (what it wrote stays)", p.name()),
                provider: p,
                model: self.default_model(p, role),
                role: Some(role),
                all: false,
                now: true,
                later: vec![],
            });
        }
        let back = meta.switches.get(&role).map(|s| s.from);
        for p in &order {
            let model = self.default_model(*p, role);
            let shown = model.clone().unwrap_or_else(|| "its default model".into());
            let lead = if Some(*p) == back { format!("Back to {}", p.name()) } else { p.name().to_string() };
            out.push(SwitchOption { label: format!("{lead} · {shown}, for the {}", role.name()), provider: *p, model, role: Some(role), all: false, now: false, later: vec![] });
        }
        // Every agent waiting at the limit, on any card (the banner's key).
        let runs_free = |p: Provider| runs(p) && !limited(p);
        let banner = self.limits.iter().find(|l| !l.agents.is_empty()).and_then(|l| {
            let to = [Provider::Opencode, Provider::Codex, Provider::Claude].into_iter().find(|p| *p != l.provider && runs_free(*p))?;
            Some((l, to))
        });
        if let Some((limit, first)) = banner {
            let first = &first;
            out.push(SwitchOption {
                label: format!("{}, for the {} agent(s) at {}'s limit", first.name(), limit.agents.len(), limit.provider.name()),
                provider: *first,
                model: None,
                role: None,
                all: false,
                now: false,
                later: limit
                    .agents
                    .iter()
                    .filter_map(|(c, r)| Some(ClientMsg::SwitchAgent { project: self.project_id()?, card: c.clone(), role: Some(*r), all: false, provider: *first, model: None, now: false }))
                    .collect(),
            });
        }
        if let Some(first) = order.first() {
            out.push(SwitchOption {
                label: format!("{}, for all agents of this card", first.name()),
                provider: *first,
                model: None,
                role: None,
                all: true,
                now: false,
                later: vec![],
            });
        }
        out
    }

    /// `O`: the picker for the card's running agent, else its next one.
    pub(super) fn open_switch(&mut self, card: CardId) -> Vec<Effect> {
        let effects = self.want_providers();
        if self.providers.is_none() {
            self.message = Some("Checking which CLIs run here… press O again in a moment".into());
            return effects;
        }
        let role = self.agent_sessions(&card).first().and_then(|s| s.role).unwrap_or_else(|| self.agent_role(&card));
        let options = self.switch_options(&card, role);
        if options.is_empty() {
            self.message = Some(format!("No other CLI runs here for the {} (Settings → All projects → provider)", role.name()));
            return effects;
        }
        self.dialog = Some(Dialog::Switch(Box::new(SwitchForm { card, role, options, index: 0 })));
        effects
    }

    pub(super) fn on_key_switch(&mut self, key: Key) -> Vec<Effect> {
        let Some(Dialog::Switch(f)) = &mut self.dialog else { return vec![] };
        let last = f.options.len().saturating_sub(1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => f.index = f.index.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => f.index = (f.index + 1).min(last),
            KeyCode::Enter => {
                let (card, o) = (f.card.clone(), f.options[f.index.min(last)].clone());
                self.dialog = None;
                let Some(project) = self.project_id() else { return vec![] };
                if !o.later.is_empty() {
                    let starts = o.later.iter().any(|m| matches!(m, ClientMsg::StartAgent { .. }));
                    let switches = o.later.iter().filter(|m| matches!(m, ClientMsg::SwitchAgent { .. })).count();
                    self.message = Some(match (starts, switches) {
                        (true, _) => format!("Starting the {} on {}…", f_role(&o), o.provider.name()),
                        (false, 0) => format!("{card}: the {} uses {} from its next start", f_role(&o), o.provider.name()),
                        (false, 1) => format!("Switching to {}…", o.provider.name()),
                        (false, n) => format!("Switching {n} agents to {}…", o.provider.name()),
                    });
                    return o.later.into_iter().map(Effect::Send).collect();
                }
                self.message = Some(format!("Switching to {}…", o.provider.name()));
                return vec![Effect::Send(ClientMsg::SwitchAgent { project, card, role: o.role, all: o.all, provider: o.provider, model: o.model, now: o.now })];
            }
            _ => self.dialog = None,
        }
        vec![]
    }

    /// What the daemon did.
    pub(super) fn on_switched(&mut self, msg: &DaemonMsg) {
        if let DaemonMsg::Switched { text, .. } = msg {
            self.message = Some(text.lines().collect::<Vec<_>>().join(" · "));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::tests::open_app;
    use tasktrail_proto::{CliSwitch, ProviderInfo, SwitchReason};

    fn providers(app: &mut App, codex_missing: bool) {
        let info = |provider, problem: Option<&str>| ProviderInfo { provider, version: Some("1".into()), problem: problem.map(str::to_string), models: vec![], labels: Default::default(), efforts: Default::default() };
        let list = vec![info(Provider::Claude, None), info(Provider::Opencode, None), info(Provider::Codex, codex_missing.then_some("not installed"))];
        app.on_daemon(DaemonMsg::Providers { list });
    }

    #[test]
    fn the_picker_offers_the_clis_that_run_here_going_back_first() {
        let (mut app, mut p) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        providers(&mut app, true);
        let roles: Vec<String> = app.switch_options(&card, AgentRole::Planner).iter().map(|o| o.label.clone()).collect();
        assert_eq!(roles.len(), 2, "opencode, and all agents: Codex doesn't run here: {roles:?}");
        assert!(roles[0].starts_with("opencode · ") && roles[0].ends_with("for the Planner"), "{roles:?}");
        assert!(roles[1].contains("for all agents of this card"), "{roles:?}");
        // On opencode after a switch, with Codex installed: back to Claude comes first.
        providers(&mut app, false);
        let c = p.cards.get_mut(&card).unwrap();
        c.providers.insert(AgentRole::Planner, Provider::Opencode);
        c.switches.insert(AgentRole::Planner, CliSwitch { from: Provider::Claude, from_model: String::new(), from_session: "abc".into(), to: Provider::Opencode, reason: SwitchReason::User, at: 0, last_session: None, cut_off: false, pending: false });
        app.on_daemon(DaemonMsg::CardChanged { project: "p".into(), card: p.cards[&card].clone() });
        let opts = app.switch_options(&card, AgentRole::Planner);
        assert!(opts[0].label.starts_with("Back to Claude") && opts[0].provider == Provider::Claude, "{opts:?}");
        assert_eq!(opts[1].provider, Provider::Codex);
        assert!(opts.iter().all(|o| o.provider != Provider::Opencode), "not the CLI it is on");
        // Enter sends the switch; the daemon's answer is what the board shows.
        let effects = app.open_switch(card.clone());
        assert!(effects.is_empty() && matches!(app.dialog, Some(Dialog::Switch(_))), "{:?}", app.dialog);
        let out = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(&out[..], [Effect::Send(ClientMsg::SwitchAgent { provider: Provider::Claude, role: Some(AgentRole::Planner), all: false, now: false, .. })]), "{out:?}");
        app.on_daemon(DaemonMsg::Switched { project: "p".into(), card: card.clone(), text: "The Planner on TT-1 switched to Claude: its next start is there, with the hand-over.".into() });
        assert!(app.message.as_deref().is_some_and(|m| m.contains("switched to Claude")), "{:?}", app.message);
    }

    #[test]
    fn a_pending_switch_is_read_from_the_agents_status() {
        assert_eq!(pending_to(Some("Editing a.rs · switches to opencode after this turn")), Some(Provider::Opencode));
        assert_eq!(pending_to(Some("switches to Codex after this turn")), Some(Provider::Codex));
        assert_eq!(pending_to(Some("Editing a.rs")), None);
    }

    fn limit(card: &str, n: usize) -> tasktrail_proto::UsageLimit {
        tasktrail_proto::UsageLimit {
            provider: Provider::Claude,
            resets_at: Some(tasktrail_core::model::now() + 7200),
            resets: None,
            agents: (0..n).map(|i| (if i == 0 { card.to_string() } else { format!("TT-{}", 90 + i) }, AgentRole::Worker)).collect(),
        }
    }

    #[test]
    fn at_a_limit_the_banner_offers_opencode_for_every_paused_agent() {
        let (mut app, _) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        providers(&mut app, false);
        assert!(app.limit_banner().is_none());
        app.on_daemon(DaemonMsg::Limits { list: vec![limit(&card, 3)] });
        let banner = app.limit_banner().unwrap();
        assert!(banner.starts_with("Claude limit · resets in 2h") && banner.contains("3 agents paused. O switches them to opencode, or wait."), "{banner}");
        // On a card at the limit: opencode first, then Codex (decision 18), and every paused agent.
        let opts = app.switch_options(&card, AgentRole::Planner);
        assert!(opts[0].label.starts_with("opencode") && opts[1].label.starts_with("Codex"), "{opts:?}");
        let every = opts.iter().find(|o| o.label.contains("3 agent(s) at Claude's limit")).expect("the banner's choice");
        assert_eq!(every.later.len(), 3);
        assert!(every.later.iter().all(|m| matches!(m, ClientMsg::SwitchAgent { provider: Provider::Opencode, .. })), "{:?}", every.later);
        // The reset: going back is offered on the same key.
        app.on_daemon(DaemonMsg::Limits { list: vec![] });
        assert!(app.limit_banner().is_none());
        assert!(app.message.as_deref().is_some_and(|m| m.contains("Claude is available again")), "{:?}", app.message);
    }

    #[test]
    fn starting_an_agent_on_a_cli_at_its_limit_offers_another_first() {
        let (mut app, _) = open_app(&["a"]);
        let card = app.selected_card().unwrap();
        providers(&mut app, true);
        app.on_daemon(DaemonMsg::Limits { list: vec![limit(&card, 1)] });
        // c on a card no agent has worked on would start its Planner at once.
        let effects = app.on_key(Key::plain(KeyCode::Char('c')));
        assert!(!effects.iter().any(|e| matches!(e, Effect::Send(ClientMsg::StartAgent { .. }))), "{effects:?}");
        let Some(Dialog::Switch(f)) = &app.dialog else { panic!("{:?}", app.dialog) };
        assert!(f.options[0].label.starts_with("Start on opencode") && f.options.last().unwrap().label.starts_with("Start on Claude anyway"), "{:?}", f.options);
        assert!(!f.options.iter().any(|o| o.provider == Provider::Codex), "Codex doesn't run here");
        let out = app.on_key(Key::plain(KeyCode::Enter));
        assert!(matches!(&out[..], [Effect::Send(ClientMsg::SwitchAgent { provider: Provider::Opencode, .. }), Effect::Send(ClientMsg::StartAgent { .. })]), "{out:?}");
    }

}

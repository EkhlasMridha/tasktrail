//! The user's agents on boards that have no agent of their own (PLAN.md, 45): To do, Ready
//! to merge, regular and branch columns. One is given to a card (`GiveAgent`), or to a board
//! (`ProjectSettings::board_agents`), where it may start as a card arrives. It is kept on the
//! card (`CardMeta::guest`), works on it there, and the card stays.

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{now, AgentRole, BoardKind, CardMeta, Guest};
use tasktrail_core::readymade;
use tasktrail_core::rules;
use tasktrail_core::settings::BoardAgent;
use tasktrail_proto::DaemonMsg;
use tracing::{info, warn};

use crate::agents::AgentLink;
use crate::projects::timeline;
use crate::state::Daemon;

/// The code is only read there: the work is approved or merged, or it is the main checkout.
pub(crate) fn reads_only(kind: &BoardKind, card: &CardMeta) -> bool {
    *kind != BoardKind::Regular || worktree_of(card).is_none()
}

/// The card's own worktree, when it has one that is there.
pub(crate) fn worktree_of(card: &CardMeta) -> Option<&tasktrail_core::model::Workspace> {
    card.workspace.as_ref().filter(|w| !w.in_primary && std::path::Path::new(&w.worktree).exists())
}

/// What an agent is told when it gets the card again and goes on with its conversation.
fn again(code: &str, board: &str, note: &str) -> String {
    let note = if note.is_empty() { "Do your job on it again, for the task as it is now.".to_string() } else { format!("The user's note for this run: {note}") };
    format!("The user gives you {code} again, on the {board} board. {note}")
}

/// The prompt of an agent given the card, before its job.
pub(crate) fn prompt(who: &str, board: &str, card: &CardMeta, guest: &Guest, tracker: &str, changes: &str) -> String {
    let place = match worktree_of(card) {
        Some(w) => format!("You are in the task's worktree (branch {}).{changes}", w.branch),
        None => "You are in the project's main checkout, where the user works too: the task has no worktree here.".to_string(),
    };
    let code = if guest.reads_only { " The code is only read here: put what you would change into your report." } else { "" };
    let note = if guest.note.is_empty() { String::new() } else { format!("\n\n## The user's note for this run\n\n{}", guest.note) };
    format!(
        "You are the {who}, and the user gave you the task {id} \"{title}\", which is on the {board} board; what it is about is in the brief above.{tracker} \
         {place}{code} Do your job below on this task.{note}",
        id = card.code(),
        title = card.title.replace('"', "'"),
    )
}

impl Daemon {
    /// The agent that works on the card at `board`: the board's own, else the one the card
    /// was given there.
    pub(crate) fn role_on(&self, project: &str, card: &str, board: &str) -> Option<AgentRole> {
        self.role_of_board(project, board).or_else(|| self.guest(project, card).filter(|g| g.board == board).map(|g| g.role))
    }

    /// The agent the card was given on the board it is on.
    pub(crate) fn guest(&self, project: &str, card: &str) -> Option<Guest> {
        self.projects.get(project)?.state.cards.get(card)?.guest_here().cloned()
    }

    /// One of the user's card agents by name (a column agent is refused); a ready-made one they don't have yet is added to
    /// the rules for all projects.
    fn agent_named(&mut self, project: &str, name: &str) -> Result<AgentRole> {
        let role = AgentRole::custom(name);
        if !role.is_custom() {
            bail!("the {} works on its own board: c starts it there", role.name());
        }
        let find = |me: &Daemon| me.custom_agents(project).into_iter().find(|a| a.role().name().eq_ignore_ascii_case(role.name()));
        if let Some(a) = find(self) {
            if a.has_column() {
                bail!("the {} is a column agent: it works only on its own column, {}. Give cards to a card agent", a.role().name(), a.column());
            }
            return Ok(a.role());
        }
        let ready = readymade::find(name).with_context(|| format!("there is no agent called {name} (s → Agent rules, then a, adds one)"))?;
        let mut global = rules::read_global(self.store.data_dir())?;
        global.agents.push(ready.agent());
        self.save_rules(None, &global)?;
        find(self).map(|a| a.role()).with_context(|| format!("the {name} is turned off in this project's agent rules"))
    }

    /// Gives a card to one of the user's agents, where the card is now. The agent is started
    /// by the caller.
    pub(crate) fn give_card(&mut self, project: &str, card: &str, agent: &str, note: &str, arrived: bool) -> Result<AgentRole> {
        let p = self.projects.get(project).with_context(|| format!("no project {project}"))?;
        let c = p.state.cards.get(card).with_context(|| format!("no card {card}"))?.clone();
        let board = p.state.board(&c.home_board).with_context(|| format!("{card} is on no board"))?;
        let (kind, board_name) = (board.kind.clone(), board.name.clone());
        if !kind.takes_guests() {
            let own = AgentRole::of_kind(&kind).map_or("an agent", |r| r.name());
            bail!("{} is on {board_name}, where the {own} works: c starts it", c.code());
        }
        for role in c.agent_roles() {
            if self.agent_session(card, role).is_some_and(|id| !self.stopped_agents.contains(&id)) {
                bail!("the {} is on {} now: stop it first (Q)", role.name(), c.code());
            }
        }
        if self.queue.iter().any(|w| w.project == project && w.card == card) || self.preparing.keys().any(|(p, k, _)| p == project && k == card) {
            bail!("an agent is about to start on {} already", c.code());
        }
        let role = self.agent_named(project, agent)?;
        let note = note.trim().to_string();
        // It goes on with its conversation from the same board (`start_agent`): then it is
        // told that this is a new run.
        if goes_on(&c, role, &c.home_board) {
            self.followups.insert((card.to_string(), role), again(c.code(), &board_name, &note));
        }
        let guest = Guest { role, board: c.home_board.clone(), note: note.clone(), arrived, done: false, report: false, reads_only: reads_only(&kind, &c) };
        self.edit_card(project, card, |c| {
            c.guest = Some(guest.clone());
            c.waits = None;
            true
        });
        let how = if arrived { format!("the {} of {board_name} takes the card", role.name()) } else { format!("given to the {}", role.name()) };
        let note = if note.is_empty() { String::new() } else { format!(": {note}") };
        timeline(&self.store.clone(), project, card, now(), "agent", &format!("{how}{note}"));
        Ok(role)
    }

    /// A card came to its board: the board's own agent of the user's starts, if it is set to.
    /// Never for a card an agent made or moved itself, so agents don't set each other off.
    pub(crate) fn guest_arrives(&mut self, project: &str, card: &str) {
        if self.agent_acts {
            return;
        }
        let Some(p) = self.projects.get(project) else { return };
        let Some(home) = p.state.cards.get(card).map(|c| c.home_board.clone()) else { return };
        let Some(set) = p.state.meta.settings.board_agents.get(&home).filter(|b| b.on_arrival).cloned() else { return };
        if !p.state.board(&home).is_some_and(|b| b.kind.takes_guests()) {
            return;
        }
        match self.give_card(project, card, &set.agent, "", true) {
            Ok(_) => self.arrive(project, card, &home, None, true),
            Err(e) => {
                warn!(project, card, "the board's agent didn't start: {e:#}");
                timeline(&self.store.clone(), project, card, now(), "agent", &format!("the {} didn't start by itself: {e:#}", set.agent));
            }
        }
    }

    /// Sets (or takes away) the agent of a board that has none of its own.
    pub(crate) fn set_board_agent(&mut self, project: &str, board: &str, agent: Option<&str>, on_arrival: bool) -> Result<()> {
        let b = self.project_mut(project)?.state.board(board).cloned().with_context(|| format!("no board {board}"))?;
        if !b.kind.takes_guests() {
            bail!("{} has an agent of its own", b.name);
        }
        let set = match agent.map(str::trim).filter(|a| !a.is_empty()) {
            Some(name) => Some(BoardAgent { agent: self.agent_named(project, name)?.name().to_string(), on_arrival }),
            None => None,
        };
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let agents = &mut p.state.meta.settings.board_agents;
        match set {
            Some(set) => agents.insert(board.to_string(), set),
            None => agents.remove(board),
        };
        store.save_meta(&p.state.meta)?;
        let meta = p.state.meta.clone();
        self.notify(project, &[DaemonMsg::ProjectChanged { project: meta }]);
        Ok(())
    }

    /// Boards or agents went: so do the assignments that name them. Says so.
    pub(crate) fn tidy_board_agents(&mut self, project: &str) {
        // Rules that don't read say nothing about which agents there are.
        let data = self.store.data_dir();
        if rules::read_global(data).is_err() || rules::read(&rules::project_path(data, project)).is_err() {
            return;
        }
        let agents: Vec<AgentRole> = self.custom_agents(project).iter().filter(|a| !a.has_column()).map(|a| a.role()).collect();
        let store = self.store.clone();
        let Some(p) = self.projects.get_mut(project) else { return };
        let boards = p.state.boards.clone();
        let mut gone = Vec::new();
        p.state.meta.settings.board_agents.retain(|board, a| {
            let keep = boards.iter().any(|b| b.id == *board && b.kind.takes_guests()) && agents.contains(&AgentRole::custom(&a.agent));
            if !keep {
                let name = boards.iter().find(|b| b.id == *board).map_or(board.as_str(), |b| b.name.as_str());
                gone.push(format!("the {} no longer works on {name}", a.agent));
            }
            keep
        });
        if gone.is_empty() {
            return;
        }
        if let Err(e) = store.save_meta(&p.state.meta) {
            warn!(project, "the boards' agents not saved: {e:#}");
        }
        let meta = p.state.meta.clone();
        self.notify(project, &[DaemonMsg::ProjectChanged { project: meta }, DaemonMsg::Notice { text: gone.join("; ") }]);
    }

    /// The agent is done with the card it was given: the card stays, the agent stops.
    pub(crate) fn guest_done(&mut self, link: &AgentLink) {
        let who = link.role.name();
        let board = self.guest(&link.project, &link.card).map(|g| self.board_name(&link.project, &g.board)).unwrap_or_default();
        info!(card = link.card, role = who, "the agent given the card is done");
        let mut report = false;
        self.edit_card(&link.project, &link.card, |c| {
            c.waits = None;
            let Some(g) = c.guest.as_mut() else { return false };
            g.done = true;
            report = g.report;
            true
        });
        let what = if report { "is done and sent a report" } else { "is done" };
        timeline(&self.store.clone(), &link.project, &link.card, now(), "agent", &format!("the {who} {what}; the card stays on {board}"));
        if let Some(id) = self.agent_session_of(link) {
            self.toast(crate::watch::Toast::Finished, &id, &format!("The {who} {what}"));
        }
        self.stop_agent(&link.card, link.role);
    }
}

/// Whether the agent's last run on the card was from this same board, so that it can go on
/// with that conversation. One from elsewhere was in another folder, with another task.
pub(crate) fn goes_on(card: &CardMeta, role: AgentRole, board: &str) -> bool {
    card.sessions.iter().rev().find(|s| s.role == role).is_some_and(|s| s.guest.as_deref() == Some(board))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_is_only_read_unless_a_worktree_is_on_a_regular_column() {
        let mut card = CardMeta { id: "TT-1".into(), title: "T".into(), ..Default::default() };
        assert!(reads_only(&BoardKind::Regular, &card), "the main checkout");
        let ws = serde_json::json!({ "branch": "feature/x", "worktree": env!("CARGO_MANIFEST_DIR"), "origin": { "kind": "existing" }, "provider": "builtin" });
        card.workspace = Some(serde_json::from_value(ws).unwrap());
        assert!(!reads_only(&BoardKind::Regular, &card));
        assert!(reads_only(&BoardKind::ReadyToMerge, &card) && reads_only(&BoardKind::Todo, &card));
        card.workspace.as_mut().unwrap().in_primary = true;
        assert!(reads_only(&BoardKind::Regular, &card));
    }

    #[test]
    fn the_prompt_has_the_note_and_says_where_it_is() {
        let card = CardMeta { id: "TT-1".into(), title: "Export".into(), ..Default::default() };
        let guest = Guest { role: AgentRole::custom("Researcher"), note: "look at csv".into(), reads_only: true, ..Default::default() };
        let p = prompt("Researcher", "To do", &card, &guest, "", "");
        for text in ["You are the Researcher", "TT-1 \"Export\"", "on the To do board", "main checkout", "only read here", "note for this run\n\nlook at csv"] {
            assert!(p.contains(text), "{text}: {p}");
        }
    }
}

//! A card and its parts move together (PLAN.md, 47): the parts go along when the user moves
//! the card, and the card follows once all its parts are on one column. Nothing to do with
//! the cards that share a worktree (`worktree_tags`).

use anyhow::{bail, Result};
use tasktrail_core::cardwork::{parts_column, parts_to_move};
use tasktrail_core::model::{now, AgentStatus, BoardKind};
use tasktrail_proto::{CardId, DaemonMsg};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{ClientId, Daemon};

impl Daemon {
    /// The parts that go along when `card` moves to `board`. None for an agent's command:
    /// its rules were asked about that one card.
    pub(crate) fn parts_going(&self, project: &str, card: &str, board: &str) -> Vec<CardId> {
        let Some(p) = self.projects.get(project).filter(|_| !self.agent_acts) else { return vec![] };
        let Some(c) = p.state.cards.get(card) else { return vec![] };
        parts_to_move(&p.state.boards, c, board, |id| p.state.cards.get(id))
    }

    /// Moves `parts` below their parent on `board`, each as a move by hand (their own parts
    /// go along with them). One that can't go stays, and the notice says why.
    pub(crate) fn move_parts(&mut self, client: ClientId, project: &str, parent: &str, parts: Vec<CardId>, board: &str) {
        let (mut moved, mut stay) = (0, Vec::new());
        for part in &parts {
            let Some(p) = self.projects.get(project) else { return };
            let code = p.state.cards.get(part).map_or_else(|| part.clone(), |c| c.code().to_string());
            let top = p.state.board(board).and_then(|b| b.card_ids.iter().position(|c| c == parent)).map_or(0, |i| i + 1);
            match self.move_one(client, project, part, board, Some(top + moved), false) {
                Ok(()) => moved += 1,
                Err(e) => stay.push(format!("{code}: {e:#}")),
            }
        }
        info!(project, card = parent, board, moved, stay = stay.len(), "the parts moved with their card");
        let Some(p) = self.projects.get(project) else { return };
        let name = p.state.board(board).map_or(board, |b| &b.name);
        let code = p.state.cards.get(parent).map_or(parent, |c| c.code());
        let mut text = format!("{code}: {moved} part{} moved with it to {name}", if moved == 1 { "" } else { "s" });
        if !stay.is_empty() {
            text.push_str(&format!(" · staying: {}", stay.join(" · ")));
        }
        self.send(client, &DaemonMsg::Notice { text });
    }

    /// A card with parts goes into a branch: its own branch is merged, if it has one, and
    /// those of its parts, each branch once (a merge takes the cards that share it along).
    /// A card without a branch follows when its parts are in (`parent_follows`).
    pub(crate) fn merge_group(&mut self, client: ClientId, project: &str, card: &str, parts: Vec<CardId>, board: &str) -> Result<()> {
        let mut todo = parts;
        todo.insert(0, card.to_string());
        let (mut branches, mut asked, mut problems) = (Vec::new(), 0, Vec::new());
        let mut i = 0;
        while let Some(id) = todo.get(i).cloned() {
            i += 1;
            if id != card {
                todo.extend(self.parts_going(project, &id, board));
            }
            let Some(c) = self.projects.get(project).and_then(|p| p.state.cards.get(&id)) else { continue };
            let code = c.code().to_string();
            let Some(branch) = c.workspace.as_ref().map(|w| w.branch.clone()) else {
                if c.parts.is_empty() {
                    problems.push(format!("{code} has no branch yet"));
                }
                continue;
            };
            if branches.contains(&branch) {
                continue;
            }
            branches.push(branch);
            match self.request_merge(client, project, &id, board, None, Vec::new()) {
                Ok(()) => asked += 1,
                Err(e) => problems.push(format!("{code}: {e:#}")),
            }
        }
        if asked == 0 {
            bail!("nothing to merge: {}", problems.join(" · "));
        }
        if !problems.is_empty() {
            self.send(client, &DaemonMsg::Notice { text: format!("Not merged: {}", problems.join(" · ")) });
        }
        Ok(())
    }

    /// `card` changed its column: once all parts of its parent are on one column, the parent
    /// goes there too, and so on up. It starts no agent there: its work is its parts'.
    pub(crate) fn parent_follows(&mut self, project: &str, card: &str) {
        let Some(p) = self.projects.get(project) else { return };
        let Some(parent) = p.state.cards.get(card).and_then(|c| c.parent.as_ref()).and_then(|id| p.state.cards.get(id)) else { return };
        let Some(board) = parts_column(parent, |id| p.state.cards.get(id)) else { return };
        let Some(to) = p.state.board(&board) else { return };
        let (id, name) = (parent.id.clone(), to.name.clone());
        let working = self
            .sessions
            .values()
            .filter(|s| s.info.card.as_deref() == Some(id.as_str()) && s.pty.is_some() && s.info.status == AgentStatus::Working)
            .find_map(|s| s.info.role);
        // Its own branch counts too: it isn't in a branch column before that is merged.
        let unmerged = match &to.kind {
            BoardKind::Destination { branch, .. } => parent.workspace.is_some() && !parent.placement(branch).is_some_and(|pl| pl.state.is_in()),
            _ => false,
        };
        let why = if let Some(role) = working {
            Some(format!("the {} is working on it", role.name()))
        } else if parent.placements.iter().any(|pl| pl.state.is_open()) {
            Some("it has an open merge".to_string())
        } else if unmerged {
            Some("its own branch isn't merged there".to_string())
        } else {
            None
        };
        let store = self.store.clone();
        if let Some(why) = why {
            timeline(&store, project, &id, now(), "parts", &format!("all its parts are on {name}; it stays: {why}"));
            return;
        }
        let was = std::mem::replace(&mut self.agent_acts, true);
        let moved = self.move_card(project, &id, &board, None);
        self.agent_acts = was;
        match moved {
            Ok(()) => timeline(&store, project, &id, now(), "parts", &format!("all its parts are on {name}: it went there too")),
            Err(e) => {
                warn!(project, card = id, "didn't follow its parts: {e:#}");
                timeline(&store, project, &id, now(), "parts", &format!("all its parts are on {name}; it stays: {e:#}"));
            }
        }
    }
}

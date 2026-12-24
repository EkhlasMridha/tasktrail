//! `tasktrail -f`: where tasks are, across every project the daemon knows (PLAN-29, 29.3a).

use tasktrail_core::project::ProjectState;
use tasktrail_proto::{DaemonMsg, FoundCard, FoundIn};

use crate::state::{ClientId, Daemon};

/// The rows for `ids` over `states`: one per card found, in the order asked, and one with
/// no card for an id no project has.
pub(crate) fn found_rows(states: &[&ProjectState], ids: &[String]) -> Vec<FoundCard> {
    let mut out = Vec::new();
    for asked in ids.iter().map(|i| i.trim()).filter(|i| !i.is_empty()) {
        let before = out.len();
        for state in states {
            for card in state.find_tasks(asked) {
                out.push(FoundCard {
                    asked: asked.to_string(),
                    card: Some(FoundIn {
                        project: state.meta.id.clone(),
                        project_name: state.meta.name.clone(),
                        repo_path: state.meta.repo_path.clone(),
                        id: card.id.clone(),
                        code: card.code().to_string(),
                        title: card.title.clone(),
                        board: state.board_name(card),
                        branch: card.workspace.as_ref().map(|w| w.branch.clone()),
                        merged: card.placements.iter().filter(|p| p.state.is_in()).map(|p| p.branch.clone()).collect(),
                        editor: card.editor.as_ref().map(|e| e.editor.clone()),
                    }),
                });
            }
        }
        if out.len() == before {
            out.push(FoundCard { asked: asked.to_string(), card: None });
        }
    }
    out
}

impl Daemon {
    /// Reads each project (the open copy, else from the store, not kept) and answers Found.
    pub(crate) fn find_cards(&mut self, client: ClientId, ids: &[String], projects: &[String]) {
        let mut read: Vec<ProjectState> = Vec::new();
        let mut open: Vec<String> = Vec::new();
        for p in self.store.projects() {
            if !projects.is_empty() && !projects.iter().any(|w| w == &p.id) {
                continue;
            }
            if self.projects.contains_key(&p.id) {
                open.push(p.id);
            } else if let Ok(state) = self.store.load(&p.id) {
                read.push(state);
            }
        }
        let mut states: Vec<&ProjectState> = open.iter().filter_map(|id| self.projects.get(id).map(|l| &l.state)).collect();
        states.extend(read.iter());
        states.sort_by_key(|s| s.meta.name.to_lowercase());
        let hits = found_rows(&states, ids);
        let searched = states.len() as u32;
        self.send(client, &DaemonMsg::Found { hits, searched });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_core::model::ProjectMeta;

    fn project(id: &str, name: &str) -> ProjectState {
        ProjectState::new(ProjectMeta { id: id.into(), name: name.into(), repo_path: format!("/r/{id}"), origin: None, created_at: 0, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() })
    }

    #[test]
    fn rows_follow_the_ids_and_say_what_is_missing() {
        let mut a = project("a", "financfy");
        let mut b = project("b", "tasktrail");
        a.create_card_typed("TK-0084", "Fix GRN filter", 1).unwrap();
        b.create_card_typed("TK-0084", "Clone", 1).unwrap();
        b.create_card("Export orders", 2).unwrap();
        let ids = vec!["tt-1".to_string(), " ".into(), "TK-0084".into(), "ST-0050".into()];
        let rows = found_rows(&[&a, &b], &ids);
        let got: Vec<(String, Option<String>)> = rows.iter().map(|r| (r.asked.clone(), r.card.as_ref().map(|c| c.project_name.clone()))).collect();
        assert_eq!(
            got,
            vec![
                ("tt-1".into(), Some("tasktrail".into())),
                ("TK-0084".into(), Some("financfy".into())),
                ("TK-0084".into(), Some("tasktrail".into())),
                ("ST-0050".into(), None),
            ]
        );
        let c = rows[0].card.as_ref().unwrap();
        assert_eq!((c.id.as_str(), c.title.as_str(), c.branch.as_deref()), ("TT-1", "Export orders", None));
        assert!(!c.board.is_empty());
    }
}

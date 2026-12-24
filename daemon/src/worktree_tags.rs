//! The numbers of the shared worktrees (`WT-07`): a folder gets one the first time two
//! cards work in it. The number is only a name on the board; nothing is scheduled by it.

use std::collections::{BTreeMap, HashMap};

use tasktrail_core::project::ProjectState;
use tasktrail_proto::{CardId, DaemonMsg};
use tracing::warn;

use crate::state::Daemon;

/// Each card's folder, as it counts for sharing, and the numbers for the folders two or
/// more cards are in already, in the folders' order.
pub(crate) fn index(state: &mut ProjectState) -> (HashMap<CardId, String>, bool) {
    let folders: HashMap<CardId, String> = state.cards.values().filter_map(|c| Some((c.id.clone(), c.shared_worktree_key()?))).collect();
    let mut count: BTreeMap<&str, usize> = BTreeMap::new();
    for key in folders.values() {
        *count.entry(key).or_default() += 1;
    }
    let mut new = false;
    for (key, _) in count.into_iter().filter(|(_, n)| *n > 1) {
        new |= state.meta.worktree_tags.assign(key);
    }
    (folders, new)
}

impl Daemon {
    /// Follows the cards in `msgs`, and numbers a folder that became shared. Only a card
    /// whose folder changed costs a look at the others (agents update cards all the time).
    pub(crate) fn tag_worktrees(&mut self, project: &str, msgs: &[DaemonMsg]) {
        let Some(p) = self.projects.get_mut(project) else { return };
        let mut new = false;
        for m in msgs {
            match m {
                DaemonMsg::CardRemoved { card, .. } => {
                    p.worktrees.remove(card);
                }
                DaemonMsg::CardChanged { card, .. } => {
                    let key = card.shared_worktree_key();
                    if p.worktrees.get(&card.id) == key.as_ref() {
                        continue;
                    }
                    let Some(key) = key else {
                        p.worktrees.remove(&card.id);
                        continue;
                    };
                    p.worktrees.insert(card.id.clone(), key.clone());
                    if !p.state.meta.worktree_tags.by_path.contains_key(&key) && p.worktrees.values().filter(|k| **k == key).count() > 1 {
                        new |= p.state.meta.worktree_tags.assign(&key);
                    }
                }
                _ => {}
            }
        }
        if !new {
            return;
        }
        let meta = p.state.meta.clone();
        if let Err(e) = self.store.save_meta(&meta) {
            warn!(project, "the shared worktrees' numbers not saved: {e:#}");
        }
        self.notify(project, &[DaemonMsg::ProjectChanged { project: meta }]);
    }
}

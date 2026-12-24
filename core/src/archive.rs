//! Archived cards (PLAN-39): finished cards taken off the branch columns. An archived
//! card's folder moves from `cards/` to `archive/`, so opening a project never reads it.
//!
//! ```text
//! projects\<repo-id>\
//!   archive\
//!     index.json            one small entry per card, for the archive view
//!     <card-id>\            the card's folder, as it was under cards\
//! ```
//!
//! The folders are the truth; the index is rebuilt from them when the two disagree.

use std::collections::HashSet;
use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{BoardKind, CardId, CardMeta};
use crate::store::Store;

/// Where a destination column's board id starts.
const DEST: &str = "dest:";

/// What the archive view and the id checks need of an archived card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchivedCard {
    pub id: CardId,
    /// What to show: the tracker's code, else the id.
    pub code: String,
    pub title: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// The branches whose columns showed the card.
    #[serde(default)]
    pub branches: Vec<String>,
    /// The task's git branch, and whether its worktree was still there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_branch: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worktree: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tracker: Option<crate::model::Tracker>,
    #[serde(default)]
    pub archived_at: u64,
}

impl ArchivedCard {
    pub fn of(card: &CardMeta) -> Self {
        let mut branches: Vec<String> = card.home_board.strip_prefix(DEST).map(str::to_string).into_iter().collect();
        for p in &card.placements {
            if !branches.contains(&p.branch) {
                branches.push(p.branch.clone());
            }
        }
        ArchivedCard {
            id: card.id.clone(),
            code: card.code().to_string(),
            title: card.title.clone(),
            tags: card.tags().into_iter().collect(),
            branches,
            git_branch: card.workspace.as_ref().map(|w| w.branch.clone()),
            worktree: card.workspace.as_ref().is_some_and(|w| !w.missing),
            tracker: card.tracker.clone(),
            archived_at: card.archived_at.unwrap_or(0),
        }
    }

    /// The card goes by this id or tag, case ignored.
    pub fn is_called(&self, name: &str) -> bool {
        self.id.eq_ignore_ascii_case(name) || self.tags.iter().any(|t| t.eq_ignore_ascii_case(name))
    }
}

/// Why a card can't be archived, going by the card itself. What runs on it (agents, a dev
/// server, the queue) is the caller's to check. `home`: the kind of its home board.
pub fn archive_block(card: &CardMeta, home: Option<&BoardKind>) -> Option<&'static str> {
    if !matches!(home, Some(BoardKind::Destination { .. })) {
        return Some("it is still being worked on");
    }
    let linked = card.linked.iter().flat_map(|l| &l.placements);
    if card.placements.iter().chain(linked).any(|p| p.state.is_open()) {
        return Some("it has an unfinished merge");
    }
    None
}

/// The archived cards of `branch` (`None`: all) that match `query`: a card number or part
/// of a title. Newest archived first; a number typed in full puts that card on top.
pub fn search<'a>(entries: &'a [ArchivedCard], branch: Option<&str>, query: &str) -> Vec<&'a ArchivedCard> {
    let query = query.trim().to_lowercase();
    let number = (!query.is_empty() && query.chars().all(|c| c.is_ascii_digit())).then(|| format!("-{query}"));
    let exact = |c: &ArchivedCard| c.is_called(&query) || number.as_ref().is_some_and(|n| c.code.ends_with(n.as_str()));
    let mut found: Vec<&ArchivedCard> = entries
        .iter()
        .filter(|c| branch.is_none_or(|b| c.branches.iter().any(|x| x == b)))
        .filter(|c| {
            query.is_empty()
                || c.title.to_lowercase().contains(&query)
                || std::iter::once(&c.code).chain(&c.tags).any(|t| t.to_lowercase().contains(&query))
        })
        .collect();
    found.sort_by(|a, b| exact(b).cmp(&exact(a)).then(b.archived_at.cmp(&a.archived_at)).then(b.id.len().cmp(&a.id.len())).then(b.id.cmp(&a.id)));
    found
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    cards: Vec<ArchivedCard>,
}

impl Store {
    pub fn archive_dir(&self, project: &str) -> PathBuf {
        self.project_dir(project).join("archive")
    }

    /// The archived cards, from the index; rebuilt from the folders when they disagree.
    pub fn archived(&self, project: &str) -> Vec<ArchivedCard> {
        let dir = self.archive_dir(project);
        let folders: HashSet<String> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        if folders.is_empty() {
            return Vec::new();
        }
        let index: Index = std::fs::read(dir.join("index.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if index.cards.len() == folders.len() && index.cards.iter().all(|c| folders.contains(&c.id)) {
            return index.cards;
        }
        let mut cards = index.cards;
        cards.retain(|c| folders.contains(&c.id));
        let known: HashSet<String> = cards.iter().map(|c| c.id.clone()).collect();
        cards.extend(folders.iter().filter(|f| !known.contains(*f)).filter_map(|f| self.read_archived(project, f).ok()).map(|c| ArchivedCard::of(&c)));
        if let Err(e) = self.save_archive_index(project, &cards) {
            tracing::warn!("the archive index wasn't saved: {e:#}");
        }
        cards
    }

    pub fn save_archive_index(&self, project: &str, cards: &[ArchivedCard]) -> Result<()> {
        let bytes = serde_json::to_vec(&Index { cards: cards.to_vec() })?;
        crate::store::write_atomic(&self.archive_dir(project).join("index.json"), &bytes)
    }

    pub fn read_archived(&self, project: &str, card: &str) -> Result<CardMeta> {
        let path = self.archive_dir(project).join(card).join("card.json");
        let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
    }

    /// Moves a card's folder into the archive; `card` carries its `archived_at`. On an
    /// error the folder is where it was. The index is the caller's to save.
    pub fn archive_card(&self, project: &str, card: &CardMeta) -> Result<()> {
        let from = self.card_dir(project, &card.id);
        let to = self.archive_dir(project).join(&card.id);
        if to.exists() {
            bail!("the archive has a {} already", card.id);
        }
        std::fs::create_dir_all(self.archive_dir(project))?;
        self.settle_card(project, card)?;
        if let Err(e) = std::fs::rename(&from, &to) {
            self.remember_card(project, &card.id);
            self.save_card(project, &CardMeta { archived_at: None, ..card.clone() })?;
            return Err(e).with_context(|| format!("moving {} to the archive (a file in it may be open)", from.display()));
        }
        Ok(())
    }

    /// Moves an archived card's folder back. The index is the caller's to save.
    pub fn unarchive_card(&self, project: &str, card: &str) -> Result<CardMeta> {
        let from = self.archive_dir(project).join(card);
        let to = self.card_dir(project, card);
        let mut meta = self.read_archived(project, card)?;
        if to.exists() {
            bail!("there is a folder for {card} among the cards already");
        }
        std::fs::create_dir_all(to.parent().context("no cards folder")?)?;
        std::fs::rename(&from, &to).with_context(|| format!("moving {} back (a file in it may be open)", from.display()))?;
        meta.archived_at = None;
        self.remember_card(project, card);
        self.save_card(project, &meta)?;
        Ok(meta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::ProjectState;

    fn entry(id: &str, title: &str, branch: &str, at: u64) -> ArchivedCard {
        ArchivedCard { id: id.into(), code: id.into(), title: title.into(), tags: vec![id.into()], branches: vec![branch.into()], git_branch: None, worktree: false, tracker: None, archived_at: at }
    }

    #[test]
    fn searches_by_number_and_title() {
        let all = vec![entry("TT-12", "Login page", "dev", 1), entry("TT-120", "Invoice export", "dev", 2), entry("TT-7", "Login retry", "main", 3)];
        let ids = |branch, q| search(&all, branch, q).iter().map(|c| c.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids(None, ""), ["TT-7", "TT-120", "TT-12"]);
        assert_eq!(ids(Some("dev"), ""), ["TT-120", "TT-12"]);
        assert_eq!(ids(None, "LOGIN"), ["TT-7", "TT-12"]);
        assert_eq!(ids(None, "12"), ["TT-12", "TT-120"], "the number typed comes first");
        assert_eq!(ids(None, "tt-7"), ["TT-7"]);
    }

    /// As the daemon writes, behind the caller: a card that came back is saved again.
    #[test]
    fn a_card_that_came_back_is_written_again() {
        let dir = std::env::temp_dir().join(format!("tt-archive-behind-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = Store::new(&dir);
        store.write_behind();
        let mut p = ProjectState::new(crate::model::ProjectMeta { id: "p".into(), name: "p".into(), repo_path: "/r".into(), origin: None, created_at: 0, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() });
        store.create(&p).unwrap();
        let card = p.create_card("Done work", 1).unwrap();
        store.save_card("p", &card).unwrap();
        store.archive_card("p", &CardMeta { archived_at: Some(9), ..card.clone() }).unwrap();
        let back = store.unarchive_card("p", &card.id).unwrap();
        store.save_card("p", &CardMeta { title: "Renamed".into(), ..back }).unwrap();
        store.flush();
        let on_disk = &store.load("p").unwrap().cards[&card.id];
        assert_eq!((on_disk.title.as_str(), on_disk.archived_at), ("Renamed", None));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_card_goes_to_the_archive_and_back() {
        let dir = std::env::temp_dir().join(format!("tt-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::new(&dir);
        let mut p = ProjectState::new(crate::model::ProjectMeta { id: "p".into(), name: "p".into(), repo_path: "/r".into(), origin: None, created_at: 0, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() });
        store.create(&p).unwrap();
        let mut card = p.create_card("Done work", 1).unwrap();
        store.save_card("p", &card).unwrap();
        store.write_story("p", &card.id, "the story").unwrap();
        card.archived_at = Some(9);
        store.archive_card("p", &card).unwrap();
        store.save_boards(&p).unwrap();
        // Not loaded, though the boards still list it; the index is made from the folder.
        let loaded = store.load("p").unwrap();
        assert!(loaded.cards.is_empty() && loaded.boards.iter().all(|b| b.card_ids.is_empty()));
        let listed = store.archived("p");
        assert_eq!((listed.len(), listed[0].title.as_str(), listed[0].archived_at), (1, "Done work", 9));

        let back = store.unarchive_card("p", &card.id).unwrap();
        assert_eq!(back.archived_at, None);
        assert_eq!(store.read_story("p", &card.id), "the story");
        assert!(store.archived("p").is_empty());
        assert!(store.load("p").unwrap().cards.contains_key(&card.id));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

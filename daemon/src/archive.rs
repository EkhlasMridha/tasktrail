//! Archiving cards in the daemon (PLAN-39): off the board and into `archive/`, listed a
//! page at a time, and back again.

use std::collections::VecDeque;

use anyhow::{bail, Result};
use tasktrail_core::archive::{self, ArchivedCard};
use tasktrail_core::model::{now, CardId, Tracker};
use tasktrail_core::store::Store;
use tasktrail_proto::{DaemonMsg, JobState};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{ClientId, Daemon, Event};

/// How long a batch holds the event loop before leaving the rest to a later event.
const SLICE: std::time::Duration = std::time::Duration::from_millis(60);

/// Cards being archived, and how far it has got.
pub struct ArchiveBatch {
    client: ClientId,
    project: String,
    rest: VecDeque<CardId>,
    done: usize,
    total: usize,
    failed: Vec<String>,
}

/// The two name the same tracker item: by its tracker id, else its code in its project.
pub(crate) fn same_item(t: &Tracker, code: &str, project: &str, id: Option<&str>) -> bool {
    match (t.id.as_deref().filter(|i| !i.is_empty()), id) {
        (Some(a), Some(b)) => a == b,
        _ => t.code.eq_ignore_ascii_case(code) && t.project.trim().eq_ignore_ascii_case(project.trim()),
    }
}

/// A new card can't take the number of an archived one.
pub(crate) fn refuse_archived(store: &Store, project: &str, id: &str) -> Result<()> {
    if let Some(c) = store.archived(project).iter().find(|c| c.is_called(id.trim())) {
        bail!("{id} is archived ({}); unarchive it from its branch column with Ctrl+O", c.title);
    }
    Ok(())
}

impl Daemon {
    pub(crate) fn archive_cards(&mut self, client: ClientId, project: &str, cards: Vec<CardId>) {
        let total = cards.len();
        self.archive_batch(ArchiveBatch { client, project: project.to_string(), rest: cards.into(), done: 0, total, failed: Vec::new() });
    }

    /// Why `card` can't be archived now, if it can't.
    fn archive_refusal(&self, project: &str, card: &str) -> Option<String> {
        let p = self.projects.get(project)?;
        let Some(c) = p.state.cards.get(card) else { return Some("it isn't on the board".into()) };
        if let Some(why) = archive::archive_block(c, p.state.board(&c.home_board).map(|b| &b.kind)) {
            return Some(why.into());
        }
        let runs = self.sessions.values().any(|s| s.pty.is_some() && s.info.card.as_deref() == Some(card) && s.info.project.as_deref() == Some(project));
        if runs {
            return Some("an agent or its dev server is running".into());
        }
        if self.queue.iter().any(|w| w.project == project && w.card == card) {
            return Some("its Worker is waiting for a slot".into());
        }
        if self.jobs.list.iter().any(|j| j.job.project == project && j.job.card == card && matches!(j.job.state, JobState::Running | JobState::Waiting)) {
            return Some("a background job is working on it".into());
        }
        None
    }

    /// Archives the batch's next cards for up to [`SLICE`], then the rest later.
    pub(crate) fn archive_batch(&mut self, mut b: ArchiveBatch) {
        let start = std::time::Instant::now();
        let store = self.store.clone();
        let mut index = store.archived(&b.project);
        let mut gone: Vec<CardId> = Vec::new();
        while let Some(card) = b.rest.pop_front() {
            match self.archive_one(&store, &b.project, &card) {
                Ok(entry) => {
                    index.push(entry);
                    gone.push(card);
                    b.done += 1;
                }
                Err(e) => b.failed.push(format!("{card}: {e:#}")),
            }
            if start.elapsed() >= SLICE && !b.rest.is_empty() {
                break;
            }
        }
        if !gone.is_empty() {
            if let Err(e) = store.save_archive_index(&b.project, &index) {
                warn!(project = b.project, "the archive index wasn't saved: {e:#}");
            }
            if let Some(p) = self.projects.get(&b.project) {
                if let Err(e) = store.save_boards(&p.state) {
                    warn!(project = b.project, "saving the boards after archiving: {e:#}");
                }
                let mut msgs: Vec<DaemonMsg> = gone.into_iter().map(|card| DaemonMsg::CardRemoved { project: b.project.clone(), card }).collect();
                msgs.push(DaemonMsg::BoardsChanged { project: b.project.clone(), boards: p.state.boards.clone() });
                msgs.push(DaemonMsg::ArchiveChanged { project: b.project.clone() });
                self.notify(&b.project, &msgs);
            }
        }
        if !b.rest.is_empty() {
            let events = self.events.clone();
            tokio::spawn(async move {
                let _ = events.send(Event::ArchiveMore(Box::new(b))).await;
            });
            return;
        }
        let cards = if b.done == 1 { "card" } else { "cards" };
        let text = if b.failed.is_empty() {
            format!("Archived {} {cards}", b.done)
        } else {
            format!("Archived {} of {} · {}", b.done, b.total, b.failed.join(" · "))
        };
        info!(project = b.project, archived = b.done, failed = b.failed.len(), "cards archived");
        self.send(b.client, &DaemonMsg::Notice { text });
    }

    fn archive_one(&mut self, store: &Store, project: &str, card: &str) -> Result<ArchivedCard> {
        if let Some(why) = self.archive_refusal(project, card) {
            bail!("{why}");
        }
        let at = now();
        let p = self.project_mut(project)?;
        let Some(mut meta) = p.state.cards.get(card).cloned() else { bail!("it isn't on the board") };
        meta.archived_at = Some(at);
        // Written first: it goes along with the folder.
        timeline(store, project, card, at, "archived", "");
        if let Err(e) = store.archive_card(project, &meta) {
            timeline(store, project, card, at, "archive failed", &format!("{e:#}"));
            return Err(e);
        }
        p.state.retire_card(card)?;
        Ok(ArchivedCard::of(&meta))
    }

    pub(crate) fn unarchive_cards(&mut self, client: ClientId, project: &str, cards: &[CardId]) -> Result<()> {
        let store = self.store.clone();
        let mut index = store.archived(project);
        let p = self.project_mut(project)?;
        let at = now();
        let mut back = Vec::new();
        let mut failed = Vec::new();
        for card in cards {
            // Only what the index lists: an id from a client is never a path by itself.
            if !index.iter().any(|c| &c.id == card) {
                failed.push(format!("{card}: it isn't in the archive"));
                continue;
            }
            if p.state.cards.contains_key(card) {
                failed.push(format!("{card}: it is on the board already"));
                continue;
            }
            match store.unarchive_card(project, card).and_then(|meta| p.state.restore_card(meta)) {
                Ok(meta) => {
                    store.save_card(project, &meta)?;
                    timeline(&store, project, card, at, "unarchived", "");
                    index.retain(|c| &c.id != card);
                    back.push(meta);
                }
                Err(e) => failed.push(format!("{card}: {e:#}")),
            }
        }
        let count = back.len();
        if count > 0 {
            store.save_archive_index(project, &index)?;
            store.save_boards(&p.state)?;
            let boards = p.state.boards.clone();
            let mut msgs: Vec<DaemonMsg> = back.into_iter().map(|card| DaemonMsg::CardChanged { project: project.into(), card }).collect();
            msgs.push(DaemonMsg::BoardsChanged { project: project.into(), boards });
            msgs.push(DaemonMsg::ArchiveChanged { project: project.into() });
            self.notify(project, &msgs);
            // Branches may have moved while the cards were away.
            if let Err(e) = self.refresh_placements_for(None, project, false, "unarchive") {
                warn!(project, "checking the branches of unarchived cards: {e:#}");
            }
        }
        let cards_word = if count == 1 { "card" } else { "cards" };
        let text = if failed.is_empty() { format!("Unarchived {count} {cards_word}") } else { format!("Unarchived {count} of {} · {}", cards.len(), failed.join(" · ")) };
        info!(project, unarchived = count, failed = failed.len(), "cards unarchived");
        self.send(client, &DaemonMsg::Notice { text });
        Ok(())
    }

    pub(crate) fn list_archive(&mut self, client: ClientId, project: &str, branch: Option<String>, query: String, page: u32, per_page: u32) {
        let all = self.store.archived(project);
        let found = archive::search(&all, branch.as_deref(), &query);
        let per_page = per_page.clamp(1, 100) as usize;
        let total = found.len();
        let pages = total.div_ceil(per_page).max(1);
        let page = (page as usize).min(pages - 1);
        let cards: Vec<ArchivedCard> = found.into_iter().skip(page * per_page).take(per_page).cloned().collect();
        self.send(client, &DaemonMsg::ArchivePage { project: project.into(), branch, query, page: page as u32, pages: pages as u32, total: total as u32, cards });
    }

    /// The archived cards that share `card`'s git branch: cleanup and delete keep it.
    pub(crate) fn archived_sharers(&self, project: &str, card: &str) -> Vec<String> {
        let branch = self.projects.get(project).and_then(|p| p.state.cards.get(card)).and_then(|c| c.workspace.as_ref()).map(|w| w.branch.clone());
        let Some(branch) = branch else { return Vec::new() };
        self.store.archived(project).into_iter().filter(|c| c.worktree && c.git_branch.as_deref() == Some(branch.as_str())).map(|c| format!("{} (archived)", c.code)).collect()
    }
}

//! Work in flight for one card, shown on its tile rather than in the status bar: a card
//! loading from VivaOS, an agent starting, a workspace being made, Commit & log.

use tasktrail_proto::{CardId, CardMeta, DaemonMsg, SessionInfo};

use super::App;
use crate::board::{PendingKind, PendingTile};

/// What ends a card's busy state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    /// A session for the card starts (or is opened).
    Session,
    /// The card comes back with a tracker reference.
    Tracker,
    /// The workspace is ready.
    WorkDone,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Busy {
    pub text: String,
    pub until: Until,
}

impl App {
    /// Shows `text` on the card's tile until `until` happens (or an error comes).
    pub(super) fn set_busy(&mut self, card: &CardId, text: impl Into<String>, until: Until) {
        self.busy.insert(card.clone(), Busy { text: text.into(), until });
    }

    /// A VivaOS card being loaded: a tile on Planning until it arrives.
    pub(super) fn add_fetching(&mut self, code: String, title: String) {
        self.fetching.retain(|t| t.code != code);
        self.fetching.push(PendingTile { code, title, kind: PendingKind::Import });
    }

    /// A new task whose id comes from vivasync's work log: a "creating the task…" tile
    /// until the daemon answers `CardCreated` with this `request` (PLAN-29, 29.5).
    pub(super) fn add_creating(&mut self, request: String, title: String) {
        self.fetching.push(PendingTile { code: request, title, kind: PendingKind::New });
    }

    /// The tile text of a card: its busy state, or its workspace being made.
    pub fn busy_text(&self, card: &str) -> Option<String> {
        if let Some(b) = self.busy.get(card) {
            return Some(b.text.clone());
        }
        if let Some(text) = self.making.get(card) {
            return Some(text.clone());
        }
        (self.setting_up.as_deref() == Some(card)).then(|| "creating the worktree…".to_string())
    }

    /// Something on the board moves: spinners need frames.
    /// The open task's clock is running, so its time panel changes each minute (29.8).
    pub fn time_ticking(&self) -> bool {
        let Some(view) = self.card.as_ref().filter(|_| self.screen == super::Screen::Card) else { return false };
        self.model().and_then(|m| m.cards.get(&view.id)).is_some_and(|c| tasktrail_core::tasktime::start_of(c).is_some() && c.ended_at.is_none())
    }

    pub fn animating(&self) -> bool {
        !self.busy.is_empty()
            || !self.making.is_empty()
            || !self.fetching.is_empty()
            || self.setting_up.is_some()
            || self.sessions.iter().any(|s| s.card.is_some() && s.role.is_some() && s.status == tasktrail_proto::AgentStatus::Working)
    }

    /// Ends the busy states a daemon message answers.
    pub(super) fn settle_busy(&mut self, msg: &DaemonMsg) {
        match msg {
            DaemonMsg::CardChanged { card, .. } => self.card_arrived(card),
            DaemonMsg::SessionStarted { info } | DaemonMsg::SessionChanged { info } => self.session_for(info),
            // The Worker waits for a slot: nothing starts now.
            DaemonMsg::AgentQueued { card, .. } => self.busy.retain(|c, b| !(c == card && b.until == Until::Session)),
            DaemonMsg::OpenSession { session } => {
                if let Some(card) = self.sessions.iter().find(|s| s.id == *session).and_then(|s| s.card.clone()) {
                    self.busy.retain(|c, b| !(*c == card && b.until == Until::Session));
                }
            }
            // Of a project this window has left: its cards can have the same ids.
            DaemonMsg::Making { project, .. } | DaemonMsg::WorkProgress { project, .. } | DaemonMsg::WorkDone { project, .. } if self.project_id().as_deref() != Some(project.as_str()) => {}
            DaemonMsg::Making { card, text: Some(text), .. } => {
                self.making.insert(card.clone(), text.clone());
            }
            DaemonMsg::Making { card, text: None, .. } => {
                self.making.remove(card);
            }
            // A connection made again, or a project opened: the daemon says what it is making.
            DaemonMsg::ProjectOpened { .. } => self.making.clear(),
            DaemonMsg::WorkProgress { card, text, .. } => {
                self.busy.insert(card.clone(), Busy { text: text.clone(), until: Until::WorkDone });
            }
            DaemonMsg::WorkDone { card, .. } | DaemonMsg::MergeDone { card, .. } => {
                self.busy.retain(|c, b| !(c == card && b.until == Until::WorkDone));
            }
            DaemonMsg::FetchFailed { code, message, .. } => {
                self.fetching.retain(|t| t.code != *code);
                self.message = Some(format!("{code} couldn't be loaded: {message}"));
            }
            DaemonMsg::CardCreated { request, .. } => self.fetching.retain(|t| !(t.kind == PendingKind::New && t.code == *request)),
            // An error can't say which card it was about: nothing waits on. Imports end
            // with FetchFailed; a new task that failed ends here.
            DaemonMsg::Error { .. } => {
                self.busy.clear();
                self.fetching.retain(|t| t.kind != PendingKind::New);
            }
            _ => {}
        }
    }

    fn card_arrived(&mut self, card: &CardMeta) {
        let tags = card.tags();
        self.fetching.retain(|t| t.kind == PendingKind::New || !tags.contains(&t.code));
        if card.tracker.is_some() {
            self.busy.retain(|c, b| !(*c == card.id && b.until == Until::Tracker));
        }
    }

    fn session_for(&mut self, info: &SessionInfo) {
        if let Some(card) = &info.card {
            self.busy.retain(|c, b| !(c == card && b.until == Until::Session));
        }
    }
}

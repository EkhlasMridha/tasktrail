//! The agent CLIs' own files for a deleted card's sessions (PLAN-32, 32.3.6), and the trust
//! entries TaskTrail added for a deleted worktree folder. Filled in by phase 5; until then
//! the session box removes TaskTrail's own records only.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tasktrail_core::model::Provider;

/// One of the card's agent runs, as the CLI knows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CliSession {
    pub provider: Provider,
    /// The CLI's own session id.
    pub id: String,
    /// The transcript file the CLI's hooks named, if they did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
}

/// Removes the CLIs' files for these sessions: bytes freed and notes.
pub(crate) fn remove(_sessions: &[CliSession]) -> (u64, Vec<String>) {
    (0, vec![])
}

/// Removes the trust entries TaskTrail added for a deleted worktree folder.
pub(crate) fn forget_trust(_folder: &Path) {}

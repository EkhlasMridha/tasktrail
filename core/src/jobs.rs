//! Background jobs (PLAN-32, 32.3.8): slow work the daemon runs off the event loop, step by
//! step, kept on disk so a restart resumes it, and shown in the Background jobs window.
//! One card delete is one job; so is a board event's cleanup and **`D`**.

use serde::{Deserialize, Serialize};

use crate::model::{CardId, ProjectId};

pub type JobId = String;

/// What goes with a deleted card besides the card itself (32.3.1). Each box of the delete
/// dialog is one flag. A part whose `force_` flag is off and that turns out to hold work
/// that isn't anywhere else is kept, and the job says so (decision 23). With the flag on
/// it goes after a backup (decision 5).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteParts {
    /// The worktree folder (of the card's repo and every linked repo).
    #[serde(default)]
    pub worktree: bool,
    /// The local branch, its helper branches and its port block.
    #[serde(default)]
    pub branch: bool,
    /// TaskTrail's session records and the agent CLIs' own files for those sessions.
    #[serde(default)]
    pub sessions: bool,
    /// The worktree goes even with uncommitted changes (saved in the backup first).
    #[serde(default)]
    pub force_worktree: bool,
    /// The branch goes even with work that is only here (kept in the backup first).
    #[serde(default)]
    pub force_branch: bool,
}

impl DeleteParts {
    /// Every part, nothing forced.
    pub fn all() -> DeleteParts {
        DeleteParts { worktree: true, branch: true, sessions: true, ..DeleteParts::default() }
    }

    /// The button's words (32.3.2, decision 24): what will go.
    pub fn button(&self, loses: Option<&str>) -> String {
        if let Some(l) = loses {
            return format!("Delete, including {l}");
        }
        match (self.worktree, self.branch, self.sessions) {
            (false, false, false) => "Delete the card only".into(),
            (true, true, true) => "Delete the card and everything it made".into(),
            (true, false, false) => "Delete the card and its folder".into(),
            (false, true, false) => "Delete the card and its branch".into(),
            (false, false, true) => "Delete the card and its session history".into(),
            (true, true, false) => "Delete the card, its folder and its branch".into(),
            (true, false, true) => "Delete the card, its folder and its session history".into(),
            (false, true, true) => "Delete the card, its branch and its session history".into(),
        }
    }
}

/// What a job does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobKind {
    /// A card was deleted.
    DeleteCard,
    /// A board event when a card moved (PLAN.md 26).
    BoardEvent,
    /// **`D`**: cleaning up a finished task.
    Cleanup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Waiting,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "s", rename_all = "snake_case")]
pub enum StepState {
    Waiting,
    Running,
    Done,
    /// Left as it was: kept because it would lose work, skipped by the user, or nothing
    /// to do.
    Skipped { reason: String },
    /// The error in a sentence, the program holding it where it could be found, and what
    /// to do next.
    Failed { error: String, #[serde(default, skip_serializing_if = "Option::is_none")] holder: Option<String>, #[serde(default)] next: String },
}

impl StepState {
    pub fn is_finished(&self) -> bool {
        matches!(self, StepState::Done | StepState::Skipped { .. })
    }
}

/// One line of a job, in the user's words (decision 25).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub label: String,
    pub state: StepState,
    /// Progress, for a folder removal: entries removed of `total`, and bytes.
    #[serde(default)]
    pub done: u64,
    #[serde(default)]
    pub total: u64,
    #[serde(default)]
    pub bytes: u64,
    /// "backup kept 30 days", "origin/feature/login stays on the server".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// A step the window doesn't list (it belongs to no box you ticked, such as moving the
    /// card's own folder when its session history is kept).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
    /// The folder **`o`** opens for this step (a held worktree, a kept session folder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

impl Step {
    pub fn new(label: impl Into<String>) -> Step {
        Step { label: label.into(), state: StepState::Waiting, done: 0, total: 0, bytes: 0, notes: vec![], hidden: false, folder: None }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: JobId,
    pub kind: JobKind,
    pub project: ProjectId,
    /// The project's name, for the window's project column.
    #[serde(default)]
    pub project_name: String,
    /// The card's code and title, kept after the card is gone.
    pub card: CardId,
    #[serde(default)]
    pub title: String,
    /// "Delete TT-12 "Fix the login redirect"".
    pub what: String,
    pub created: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished: Option<u64>,
    pub state: JobState,
    pub steps: Vec<Step>,
    /// What surprised the plan, for the finished job's one line: "kept the branch".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<String>,
    /// Bytes freed.
    #[serde(default)]
    pub freed: u64,
    /// A backup was taken: **`u`** restores it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub restorable: bool,
}

impl Job {
    /// The step running now, if any.
    pub fn running(&self) -> Option<usize> {
        self.steps.iter().position(|s| s.state == StepState::Running)
    }

    /// The first failed step.
    pub fn failed_step(&self) -> Option<usize> {
        self.steps.iter().position(|s| matches!(s.state, StepState::Failed { .. }))
    }

    /// The overall progress, 0–100: finished steps, plus the running step's share.
    pub fn percent(&self) -> u8 {
        let shown: Vec<&Step> = self.steps.iter().collect();
        if shown.is_empty() {
            return 100;
        }
        let mut sum = 0.0;
        for s in &shown {
            sum += match &s.state {
                StepState::Done | StepState::Skipped { .. } => 1.0,
                StepState::Running if s.total > 0 => s.done as f64 / s.total as f64,
                _ => 0.0,
            };
        }
        ((sum / shown.len() as f64) * 100.0).round().min(100.0) as u8
    }

    /// The finished job's line ending: "1.1 GB freed · kept the branch".
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if self.freed > 0 {
            parts.push(format!("{} freed", size_text(self.freed)));
        }
        parts.extend(self.kept.iter().cloned());
        parts.join(" · ")
    }

    /// Done, failed or running, for the window's order: failed first, then running and
    /// waiting, then finished; newest first in each.
    pub fn rank(&self) -> u8 {
        match self.state {
            JobState::Failed => 0,
            JobState::Running | JobState::Waiting => 1,
            JobState::Done => 2,
        }
    }
}

/// Sorts jobs as the window lists them.
pub fn window_order(jobs: &mut [Job]) {
    jobs.sort_by(|a, b| a.rank().cmp(&b.rank()).then(b.created.cmp(&a.created)));
}

/// "1.2 GB", "50 MB", "812 KB".
pub fn size_text(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    if b >= K * K * K {
        format!("{:.1} GB", b / (K * K * K))
    } else if b >= K * K {
        format!("{:.0} MB", b / (K * K))
    } else if b >= K {
        format!("{:.0} KB", b / K)
    } else {
        format!("{bytes} B")
    }
}

/// The action on a job from the window or the CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobAction {
    /// Runs the failed step again (and the rest).
    Retry,
    /// Leaves the failed step: what it would have removed stays.
    Skip,
    /// Takes a finished or failed job off the list.
    Dismiss,
    /// Takes every finished job off the list.
    DismissFinished,
    /// Brings back the branch a finished delete kept in its backup.
    Restore,
}

/// One part of the delete preview (32.3.3): a box of the dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartPreview {
    /// The part exists for this card (no row otherwise).
    pub present: bool,
    /// It can go; otherwise greyed out with `reason`.
    pub can: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// What would be lost: "3 commits are only here (not in develop, not on origin)".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// The button's words when it is ticked with its warning: "3 commits that are only here".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loses: Option<String>,
    /// "D:\work\shop.feature-login", "feature/login", "4 agent runs".
    #[serde(default)]
    pub what: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// Lines under the row: one per linked repo, the fetch age under a branch warning.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub details: Vec<String>,
    /// The branch is checked out in the card's folder: it can go only with the folder (the
    /// dialog greys it while the folder is unticked).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub needs_folder: bool,
}

/// What a delete would do, from the same targets the job uses (32.3.3).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletePreview {
    pub worktree: PartPreview,
    pub branch: PartPreview,
    pub sessions: PartPreview,
    /// "The Worker and the dev server on :3012 stop first."; "Open in VS Code: close it
    /// first…"; "origin/feature/login stays on the server".
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<String>,
    /// The sizes are in (they come in a second message).
    #[serde(default)]
    pub sized: bool,
}

/// One kept backup of a deleted branch (32.3.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backup {
    pub card: CardId,
    #[serde(default)]
    pub title: String,
    /// The repo's primary checkout.
    pub repo: String,
    pub branch: String,
    /// The branch tip, kept as `refs/tasktrail/deleted/<card>/<branch>`.
    pub tip: String,
    /// The uncommitted changes, as a stash commit (`…/<branch>-changes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<String>,
    /// Commits that were only here.
    #[serde(default)]
    pub commits: u32,
    pub at: u64,
    /// The job that took it.
    #[serde(default)]
    pub job: JobId,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_button_names_what_goes() {
        assert_eq!(DeleteParts::default().button(None), "Delete the card only");
        assert_eq!(DeleteParts::all().button(None), "Delete the card and everything it made");
        assert_eq!(DeleteParts { worktree: true, ..Default::default() }.button(None), "Delete the card and its folder");
        assert_eq!(DeleteParts { worktree: true, sessions: true, ..Default::default() }.button(None), "Delete the card, its folder and its session history");
        assert_eq!(DeleteParts::all().button(Some("3 commits that are only here")), "Delete, including 3 commits that are only here");
    }

    #[test]
    fn progress_and_order() {
        let mut j = Job {
            id: "a".into(),
            kind: JobKind::DeleteCard,
            project: "p".into(),
            project_name: "shop".into(),
            card: "TT-1".into(),
            title: "x".into(),
            what: "Delete TT-1".into(),
            created: 1,
            finished: None,
            state: JobState::Running,
            steps: vec![Step::new("a"), Step::new("b")],
            kept: vec![],
            freed: 0,
            restorable: false,
        };
        j.steps[0].state = StepState::Done;
        j.steps[1].state = StepState::Running;
        j.steps[1].total = 4;
        j.steps[1].done = 2;
        assert_eq!(j.percent(), 75);
        let mut done = j.clone();
        done.state = JobState::Done;
        done.created = 9;
        let mut failed = j.clone();
        failed.state = JobState::Failed;
        let mut v = vec![done, j, failed];
        window_order(&mut v);
        assert_eq!(v.iter().map(|j| j.state).collect::<Vec<_>>(), [JobState::Failed, JobState::Running, JobState::Done]);
        assert_eq!(size_text(1_288_490_189), "1.2 GB");
    }
}

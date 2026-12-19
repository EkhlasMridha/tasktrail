//! The Background jobs screen (PLAN-32, 32.3.9): **`y`** on the board (the plan's `t`
//! was already the card's target), or on its own with
//! `tasktrail jobs`. Failed jobs first, then running, then finished, newest first in each;
//! failed and running jobs show their steps; the footer shows only the keys that work on
//! the selected job.

use std::collections::HashSet;

use tasktrail_proto::{ClientMsg, Job, JobAction, JobId, JobState, StepState};

use super::{App, Effect, Screen};
use crate::keys::{Key, KeyCode};

#[derive(Debug, Clone, Default)]
pub struct JobsScreen {
    pub selected: usize,
    /// Jobs whose steps and notes are open (Enter); failed and running ones are open
    /// unless closed.
    pub toggled: HashSet<JobId>,
    pub filter: String,
    pub filtering: bool,
    /// `tasktrail jobs`: the screen alone, without a board (Esc and q quit).
    pub standalone: bool,
}

impl JobsScreen {
    /// Whether a job's steps show.
    pub fn is_open(&self, j: &Job) -> bool {
        let by_default = matches!(j.state, JobState::Failed | JobState::Running | JobState::Waiting);
        by_default != self.toggled.contains(&j.id)
    }
}

/// A key the selected job takes, for the footer (decision 22).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobKey {
    Retry,
    Skip,
    Open,
    Restore,
    Dismiss,
    DismissFinished,
    Window,
}

impl JobKey {
    pub fn chip(self) -> (&'static str, &'static str) {
        match self {
            JobKey::Retry => ("r", "retry"),
            JobKey::Skip => ("s", "skip this step"),
            JobKey::Open => ("o", "open the folder"),
            JobKey::Restore => ("u", "restore the branch"),
            JobKey::Dismiss => ("d", "dismiss"),
            JobKey::DismissFinished => ("D", "dismiss finished"),
            JobKey::Window => ("w", "new window"),
        }
    }
}

impl App {
    /// The jobs the screen lists, filtered by `/`.
    pub fn visible_jobs(&self) -> Vec<&Job> {
        let f = self.jobs_screen.filter.to_lowercase();
        let mut v: Vec<&Job> = self
            .jobs
            .iter()
            .filter(|j| f.is_empty() || j.card.to_lowercase().contains(&f) || j.title.to_lowercase().contains(&f) || j.project_name.to_lowercase().contains(&f) || j.what.to_lowercase().contains(&f))
            .collect();
        v.sort_by(|a, b| a.rank().cmp(&b.rank()).then(b.created.cmp(&a.created)));
        v
    }

    pub fn selected_job(&self) -> Option<&Job> {
        self.visible_jobs().get(self.jobs_screen.selected).copied()
    }

    /// The folder **`o`** opens for a job: the held folder of its failed step, else a kept
    /// session folder.
    pub fn job_folder(j: &Job) -> Option<String> {
        j.failed_step().and_then(|i| j.steps[i].folder.clone()).or_else(|| j.steps.iter().rev().find_map(|s| s.folder.clone()))
    }

    /// The keys that work on the selected job.
    pub fn job_keys(&self) -> Vec<JobKey> {
        let mut keys = Vec::new();
        if let Some(j) = self.selected_job() {
            if j.state == JobState::Failed {
                keys.extend([JobKey::Retry, JobKey::Skip]);
            }
            if App::job_folder(j).is_some() {
                keys.push(JobKey::Open);
            }
            if j.restorable && j.state == JobState::Done {
                keys.push(JobKey::Restore);
            }
            if matches!(j.state, JobState::Done | JobState::Failed) {
                keys.push(JobKey::Dismiss);
            }
        }
        if self.jobs.iter().any(|j| j.state == JobState::Done) {
            keys.push(JobKey::DismissFinished);
        }
        keys.push(JobKey::Window);
        keys
    }

    /// `y`: the Background jobs screen (from the board, or `tasktrail jobs`).
    pub fn open_jobs(&mut self) -> Vec<Effect> {
        self.screen = Screen::Jobs;
        self.jobs_screen.selected = 0;
        vec![Effect::Send(ClientMsg::GetJobs)]
    }

    pub(super) fn on_key_jobs(&mut self, key: Key) -> Vec<Effect> {
        if self.jobs_screen.filtering {
            match key.code {
                KeyCode::Esc => {
                    self.jobs_screen.filtering = false;
                    self.jobs_screen.filter.clear();
                }
                KeyCode::Enter => self.jobs_screen.filtering = false,
                KeyCode::Backspace => {
                    self.jobs_screen.filter.pop();
                }
                KeyCode::Char(c) => self.jobs_screen.filter.push(c),
                _ => {}
            }
            self.jobs_screen.selected = 0;
            return vec![];
        }
        let count = self.visible_jobs().len();
        let job = self.selected_job().cloned();
        let act = |action: JobAction| job.as_ref().map(|j| vec![Effect::Send(ClientMsg::JobAction { job: j.id.clone(), action })]).unwrap_or_default();
        let works = |k: JobKey| self.job_keys().contains(&k);
        match key.code {
            KeyCode::Char('q') if self.jobs_screen.standalone => return vec![Effect::Quit],
            KeyCode::Esc if self.jobs_screen.standalone => return vec![Effect::Quit],
            KeyCode::Esc | KeyCode::Char('y') | KeyCode::Char('q') => self.screen = Screen::Board,
            KeyCode::Up | KeyCode::Char('k') => self.jobs_screen.selected = self.jobs_screen.selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                if self.jobs_screen.selected + 1 < count {
                    self.jobs_screen.selected += 1;
                }
            }
            KeyCode::Enter => {
                if let Some(j) = &job {
                    if !self.jobs_screen.toggled.remove(&j.id) {
                        self.jobs_screen.toggled.insert(j.id.clone());
                    }
                }
            }
            KeyCode::Char('/') => {
                self.jobs_screen.filtering = true;
                self.jobs_screen.filter.clear();
            }
            KeyCode::Char('r') if works(JobKey::Retry) => return act(JobAction::Retry),
            KeyCode::Char('s') if works(JobKey::Skip) => return act(JobAction::Skip),
            KeyCode::Char('u') if works(JobKey::Restore) => return act(JobAction::Restore),
            KeyCode::Char('d') if works(JobKey::Dismiss) => {
                self.jobs_screen.selected = self.jobs_screen.selected.min(count.saturating_sub(2));
                return act(JobAction::Dismiss);
            }
            KeyCode::Char('D') if works(JobKey::DismissFinished) => {
                self.jobs_screen.selected = 0;
                return vec![Effect::Send(ClientMsg::JobAction { job: String::new(), action: JobAction::DismissFinished })];
            }
            KeyCode::Char('o') => {
                if let Some(f) = job.as_ref().and_then(App::job_folder) {
                    return vec![Effect::OpenFolder(f)];
                }
            }
            KeyCode::Char('w') => return vec![Effect::NewWindow(vec!["jobs".into()])],
            _ => {}
        }
        vec![]
    }

    /// The board's status bar text while jobs run or one failed (decision 20): "⟳
    /// deleting TT-12 · y", "⟳ 2 background jobs · y", "✗ TT-9's delete failed · y";
    /// `None` when there is nothing. The flag says it is a failure (warning colour).
    pub fn jobs_status(&self) -> Option<(String, bool)> {
        let failed: Vec<&Job> = self.jobs.iter().filter(|j| j.state == JobState::Failed).collect();
        if let Some(f) = failed.first() {
            return Some((
                if failed.len() == 1 { format!("✗ {}'s {} failed · y", f.card, verb(f)) } else { format!("✗ {} background jobs failed · y", failed.len()) },
                true,
            ));
        }
        let running: Vec<&Job> = self.jobs.iter().filter(|j| matches!(j.state, JobState::Running | JobState::Waiting)).collect();
        match running.len() {
            0 => None,
            1 => Some((format!("⟳ {} {} · y", verb_ing(running[0]), running[0].card), false)),
            n => Some((format!("⟳ {n} background jobs · y"), false)),
        }
    }
}

fn verb(j: &Job) -> &'static str {
    match j.kind {
        tasktrail_proto::JobKind::DeleteCard => "delete",
        _ => "cleanup",
    }
}

fn verb_ing(j: &Job) -> &'static str {
    match j.kind {
        tasktrail_proto::JobKind::DeleteCard => "deleting",
        _ => "cleaning up",
    }
}

/// The line a step shows: its state's mark, its label, and what happened.
pub fn step_mark(s: &StepState) -> &'static str {
    match s {
        StepState::Done => "✓",
        StepState::Running => "⟳",
        StepState::Waiting => "·",
        StepState::Skipped { .. } => "–",
        StepState::Failed { .. } => "✗",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_proto::{DaemonMsg, JobKind, JobStep};

    fn job(id: &str, state: JobState, created: u64) -> Job {
        Job {
            id: id.into(),
            kind: JobKind::DeleteCard,
            project: "p".into(),
            project_name: "shop".into(),
            card: format!("TT-{id}"),
            title: "x".into(),
            what: "Delete".into(),
            created,
            finished: None,
            state,
            steps: vec![JobStep::new("Remove the worktree folder")],
            kept: vec![],
            freed: 0,
            restorable: false,
        }
    }

    #[test]
    fn order_status_bar_and_keys() {
        let mut app = App::default();
        assert_eq!(app.jobs_status(), None);
        let mut failed = job("9", JobState::Failed, 1);
        failed.steps[0].state = StepState::Failed { error: "x".into(), holder: Some("in use by Code.exe (pid 4312)".into()), next: "Close it, then retry".into() };
        failed.steps[0].folder = Some("D:/w".into());
        let mut done = job("3", JobState::Done, 5);
        done.restorable = true;
        app.on_daemon(DaemonMsg::Jobs { jobs: vec![done, job("12", JobState::Running, 3), failed] });
        assert_eq!(app.jobs_status(), Some(("✗ TT-9's delete failed · y".into(), true)));
        app.open_jobs();
        let order: Vec<&str> = app.visible_jobs().iter().map(|j| j.card.as_str()).collect();
        assert_eq!(order, ["TT-9", "TT-12", "TT-3"]);
        assert_eq!(app.job_keys(), [JobKey::Retry, JobKey::Skip, JobKey::Open, JobKey::Dismiss, JobKey::DismissFinished, JobKey::Window]);
        let fx = app.on_key(Key::plain(KeyCode::Char('r')));
        assert!(matches!(&fx[..], [Effect::Send(ClientMsg::JobAction { action: JobAction::Retry, .. })]), "{fx:?}");
        // The finished one: restore works, retry doesn't.
        app.on_key(Key::plain(KeyCode::Down));
        app.on_key(Key::plain(KeyCode::Down));
        assert!(app.job_keys().contains(&JobKey::Restore));
        assert!(app.on_key(Key::plain(KeyCode::Char('r'))).is_empty());
        app.on_key(Key::plain(KeyCode::Esc));
        assert_eq!(app.screen, Screen::Board);
    }
}

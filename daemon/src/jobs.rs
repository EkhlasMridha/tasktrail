//! Background jobs (PLAN-32, 32.3.8): a list of steps the daemon runs in order, off the
//! event loop, kept in `jobs.json` after every step so a restart resumes them, shown in
//! the Background jobs window.
//!
//! - Steps of one job run one after another; every step is safe to run twice.
//! - Git commands on one repo never run at the same time (a per-repo lock), and at most
//!   one folder removal runs per drive (decision 18).
//! - While a job is removing a worktree or branch, the folder and the branch name are
//!   reserved: a new workspace that would use them waits for the job.
//! - Finished jobs stay 7 days or the last 100; failed ones until dismissed (decision 15).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tasktrail_core::jobs::{Job, JobAction, JobId, JobKind, JobState, Step, StepState};
use tasktrail_core::model::now;
use tasktrail_proto::{CardId, DaemonMsg, ProjectId};
use tasktrail_setup::cleanup::Target;
use tasktrail_setup::delete::{self, FolderJob, Outcome};
use tasktrail_setup::remove_tree::Progress;
use tracing::{info, warn};

use crate::state::{Daemon, Event};

/// How long a step keeps trying while a program holds a folder (32.3.7).
pub(crate) const PATIENCE: Duration = Duration::from_secs(30);
/// How long the job waits for the card's programs to exit before stopping them again.
const STOP_WAIT: u64 = 15;
const KEEP_DAYS: u64 = 7;
const KEEP_MAX: usize = 100;

/// What a step does, kept with the job on disk so a restart can resume it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "w", rename_all = "snake_case")]
pub(crate) enum Work {
    /// Waits until the card's sessions (agents, dev server, Commit & log) have exited,
    /// stopping them again after 15 seconds. Runs on the event loop.
    Stop { card: CardId, deadline: u64, again: bool },
    /// Removes a worktree folder (32.3.4). `project`: the registered project the repo
    /// belongs to, for the dependency store's index.
    Folder { target: Target, force: bool },
    /// Deletes a local branch, its helper branches and its port block.
    Branch { target: Target, force: bool, registry: Option<PathBuf> },
    /// Removes the card's folder in the trash (and, with the session box, the agent CLIs'
    /// files for its sessions).
    CardFolder {
        path: PathBuf,
        #[serde(default)]
        cli: Vec<crate::cli_history::CliSession>,
        /// The card, while its folder may still be in `cards/` (marked as being deleted
        /// because a file in it was still open): the step moves it to the trash first.
        #[serde(default)]
        card: Option<(ProjectId, CardId)>,
    },
    /// A board event or **`D`** (32.3.11): the same rules as before, as a job step.
    Board { target: Target, branch: bool, force: bool, registry: Option<PathBuf> },
}

impl Work {
    fn target(&self) -> Option<&Target> {
        match self {
            Work::Folder { target, .. } | Work::Branch { target, .. } | Work::Board { target, .. } => Some(target),
            _ => None,
        }
    }

    /// The repo whose git lock it takes.
    fn repo_key(&self) -> Option<String> {
        self.target().map(|t| key(&t.repo))
    }

    /// The folder whose drive it works on.
    fn folder(&self) -> Option<PathBuf> {
        match self {
            Work::Folder { target, .. } | Work::Board { target, .. } => target.worktree.clone(),
            Work::CardFolder { path, .. } => Some(path.clone()),
            _ => None,
        }
    }
}

fn key(p: &Path) -> String {
    let s = p.display().to_string().replace('\\', "/");
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

fn drive(p: &Path) -> String {
    tasktrail_core::volume::of(p).map(|v| v.id).unwrap_or_else(|_| "?".into())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Stored {
    pub job: Job,
    /// One per step, same order.
    pub work: Vec<Work>,
}

/// The daemon's jobs.
#[derive(Default)]
pub(crate) struct Jobs {
    pub list: Vec<Stored>,
    /// Jobs with a step running now.
    in_flight: HashSet<JobId>,
    /// Repos with a git step running.
    repos: HashSet<String>,
    /// Drives with a folder removal running.
    drives: HashSet<String>,
    /// Workspace starts waiting for a job to free a name: (project, card) per job.
    pub waiting: HashMap<JobId, Vec<crate::jobs::WaitingStart>>,
    tick_pending: bool,
}

/// A `w` that waits for a delete to free its folder or branch name.
#[derive(Debug, Clone)]
pub(crate) struct WaitingStart {
    pub project: ProjectId,
    pub card: CardId,
    pub choice: tasktrail_proto::WorkChoice,
    pub stay: bool,
    pub client: crate::state::ClientId,
}

/// What a step running off the event loop says.
pub(crate) enum JobEvent {
    Progress { job: JobId, step: usize, p: Progress },
    Ended { job: JobId, step: usize, result: Result<Outcome, delete::Fail> },
    /// Time to look again at a job waiting for programs to stop.
    Tick,
}

impl Daemon {
    /// Reads `jobs.json` at start. A step that was running starts again (every step is
    /// safe to run twice); waiting for programs that a restart stopped anyway is done.
    /// Returns the ids of unfinished jobs, whose trash folders stay for them.
    pub(crate) fn load_jobs(&mut self) -> Vec<JobId> {
        let list: Vec<Stored> = std::fs::read(self.store.jobs_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        self.jobs.list = list;
        let mut open = Vec::new();
        for s in &mut self.jobs.list {
            if matches!(s.job.state, JobState::Done) {
                continue;
            }
            open.push(s.job.id.clone());
            for (step, work) in s.job.steps.iter_mut().zip(&s.work) {
                if step.state == StepState::Running {
                    step.state = StepState::Waiting;
                }
                if matches!(work, Work::Stop { .. }) && step.state == StepState::Waiting {
                    step.state = StepState::Done;
                }
            }
            if s.job.state == JobState::Running {
                info!(job = s.job.id, what = s.job.what, "background job resumed after a restart");
            }
        }
        self.pump_jobs();
        open
    }

    fn save_jobs(&mut self) {
        let cut = now().saturating_sub(KEEP_DAYS * 86_400);
        self.jobs.list.retain(|s| s.job.state != JobState::Done || s.job.finished.unwrap_or(0) >= cut);
        let done: Vec<usize> = self.jobs.list.iter().enumerate().filter(|(_, s)| s.job.state == JobState::Done).map(|(i, _)| i).collect();
        if done.len() > KEEP_MAX {
            let mut by_age: Vec<(u64, usize)> = done.iter().map(|&i| (self.jobs.list[i].job.finished.unwrap_or(0), i)).collect();
            by_age.sort();
            let drop: HashSet<usize> = by_age.iter().take(done.len() - KEEP_MAX).map(|(_, i)| *i).collect();
            let mut i = 0;
            self.jobs.list.retain(|_| {
                let keep = !drop.contains(&i);
                i += 1;
                keep
            });
        }
        match serde_json::to_vec_pretty(&self.jobs.list) {
            Ok(bytes) => {
                if let Err(e) = tasktrail_core::store::write_atomic(&self.store.jobs_file(), &bytes) {
                    warn!("jobs.json not saved: {e:#}");
                }
            }
            Err(e) => warn!("jobs not saved: {e}"),
        }
    }

    /// Every job, as the window lists them.
    pub(crate) fn job_views(&self) -> Vec<Job> {
        let mut v: Vec<Job> = self.jobs.list.iter().map(|s| s.job.clone()).collect();
        tasktrail_core::jobs::window_order(&mut v);
        v
    }

    pub(crate) fn broadcast_jobs(&mut self) {
        let jobs = self.job_views();
        self.broadcast_ui(&DaemonMsg::Jobs { jobs });
    }

    /// Adds a job and starts it.
    pub(crate) fn add_job(&mut self, stored: Stored) {
        info!(job = stored.job.id, what = stored.job.what, steps = stored.job.steps.len(), "background job");
        self.jobs.list.push(stored);
        self.save_jobs();
        self.broadcast_jobs();
        self.pump_jobs();
    }

    fn find_job(&self, id: &str) -> Option<usize> {
        self.jobs.list.iter().position(|s| s.job.id == id)
    }

    /// A job of the project is still to end (a failed one can be retried).
    pub(crate) fn has_open_jobs(&self, project: &str) -> bool {
        self.jobs.list.iter().any(|s| s.job.project == project && s.job.state != JobState::Done)
    }

    /// Starts every step that can start now.
    pub(crate) fn pump_jobs(&mut self) {
        let mut changed = false;
        let mut finished = Vec::new();
        let mut tick = false;
        for i in 0..self.jobs.list.len() {
            let id = self.jobs.list[i].job.id.clone();
            if self.jobs.in_flight.contains(&id) || matches!(self.jobs.list[i].job.state, JobState::Done | JobState::Failed) {
                continue;
            }
            let Some(step) = self.jobs.list[i].job.steps.iter().position(|s| s.state == StepState::Waiting || s.state == StepState::Running) else {
                let s = &mut self.jobs.list[i].job;
                s.state = JobState::Done;
                s.finished = Some(now());
                finished.push(i);
                changed = true;
                continue;
            };
            let work = self.jobs.list[i].work[step].clone();
            if let Work::Stop { card, deadline, again } = &work {
                match self.stop_step(card, *deadline, *again) {
                    Some(again) => {
                        if let Work::Stop { again: a, .. } = &mut self.jobs.list[i].work[step] {
                            *a = again;
                        }
                        if self.jobs.list[i].job.steps[step].state != StepState::Running {
                            self.jobs.list[i].job.steps[step].state = StepState::Running;
                            self.jobs.list[i].job.state = JobState::Running;
                            changed = true;
                        }
                        tick = true;
                    }
                    None => {
                        self.jobs.list[i].job.steps[step].state = StepState::Done;
                        changed = true;
                        // The next step may start at once.
                        tick = true;
                    }
                }
                continue;
            }
            let repo = work.repo_key();
            let drv = work.folder().map(|f| drive(&f));
            if repo.as_ref().is_some_and(|r| self.jobs.repos.contains(r)) || drv.as_ref().is_some_and(|d| self.jobs.drives.contains(d)) {
                continue;
            }
            if let Some(r) = &repo {
                self.jobs.repos.insert(r.clone());
            }
            if let Some(d) = &drv {
                self.jobs.drives.insert(d.clone());
            }
            self.jobs.in_flight.insert(id.clone());
            let s = &mut self.jobs.list[i].job;
            s.state = JobState::Running;
            s.steps[step].state = StepState::Running;
            changed = true;
            self.spawn_step(i, step, work, repo, drv);
        }
        for i in finished {
            self.on_job_finished(i);
        }
        if changed {
            self.save_jobs();
            self.broadcast_jobs();
        }
        if tick && !self.jobs.tick_pending {
            self.jobs.tick_pending = true;
            let events = self.events.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(250)).await;
                let _ = events.send(Event::Job(JobEvent::Tick)).await;
            });
        }
    }

    /// The stop step: `None` when the card's programs have all exited (or waiting is
    /// over), `Some(again)` to look again shortly.
    fn stop_step(&mut self, card: &str, deadline: u64, again: bool) -> Option<bool> {
        let running: Vec<String> = self.sessions.iter().filter(|(_, s)| s.info.card.as_deref() == Some(card) && s.pty.is_some()).map(|(id, _)| id.clone()).collect();
        if running.is_empty() {
            return None;
        }
        let t = now();
        if t >= deadline && !again {
            // Still there after 15 seconds: the process trees are killed again.
            for id in &running {
                if let Some(pty) = self.sessions.get_mut(id).and_then(|s| s.pty.as_mut()) {
                    pty.stop();
                }
            }
            return Some(true);
        }
        if t >= deadline + 5 {
            warn!(card, "the card's programs haven't all exited; going on");
            return None;
        }
        Some(again)
    }

    fn spawn_step(&mut self, i: usize, step: usize, work: Work, repo: Option<String>, drv: Option<String>) {
        let job = self.jobs.list[i].job.clone();
        let events = self.events.clone();
        let store = self.store.clone();
        let _ = (repo, drv);
        tokio::task::spawn_blocking(move || {
            let id = job.id.clone();
            let progress_events = events.clone();
            let pid = id.clone();
            let mut report = move |p: Progress| {
                let _ = progress_events.blocking_send(Event::Job(JobEvent::Progress { job: pid.clone(), step, p }));
            };
            let result = run_work(&store, &job, &work, &mut report);
            let _ = events.blocking_send(Event::Job(JobEvent::Ended { job: id, step, result }));
        });
    }

    pub(crate) fn on_job_event(&mut self, event: JobEvent) {
        match event {
            JobEvent::Tick => {
                self.jobs.tick_pending = false;
                self.pump_jobs();
            }
            JobEvent::Progress { job, step, p } => {
                let Some(i) = self.find_job(&job) else { return };
                if let Some(s) = self.jobs.list[i].job.steps.get_mut(step) {
                    s.done = p.done;
                    s.total = p.total;
                    s.bytes = p.bytes;
                }
                self.broadcast_ui(&DaemonMsg::JobProgress { job, step: step as u32, done: p.done, total: p.total, bytes: p.bytes });
            }
            JobEvent::Ended { job, step, result } => {
                self.jobs.in_flight.remove(&job);
                let Some(i) = self.find_job(&job) else { return };
                let work = self.jobs.list[i].work[step].clone();
                if let Some(r) = work.repo_key() {
                    self.jobs.repos.remove(&r);
                }
                if let Some(f) = work.folder() {
                    self.jobs.drives.remove(&drive(&f));
                }
                self.apply_outcome(i, step, &work, result);
                self.save_jobs();
                self.broadcast_jobs();
                self.pump_jobs();
            }
        }
    }

    fn apply_outcome(&mut self, i: usize, step: usize, work: &Work, result: Result<Outcome, delete::Fail>) {
        let project = self.jobs.list[i].job.project.clone();
        match result {
            Ok(o) => {
                let s = &mut self.jobs.list[i].job.steps[step];
                s.notes.extend(o.notes.iter().filter(|n| !n.starts_with("removed ") && !n.starts_with("deleted ")).cloned());
                s.done = s.total.max(s.done);
                match &o.kept {
                    Some(why) => {
                        s.state = StepState::Skipped { reason: why.clone() };
                        let short = why.split(':').next().unwrap_or(why).to_string();
                        let job = &mut self.jobs.list[i].job;
                        job.kept.push(match work {
                            Work::Branch { .. } => format!("{short}: {}", why.split(": ").nth(1).unwrap_or_default()),
                            Work::Board { .. } => why.clone(),
                            _ => short,
                        });
                    }
                    None => s.state = StepState::Done,
                }
                let job = &mut self.jobs.list[i].job;
                job.freed += o.freed;
                if let Some(b) = o.backup {
                    job.restorable = true;
                    let mut list = self.store.backups(&project);
                    // Changes and the branch tip of one branch are one backup.
                    match list.iter_mut().find(|x| x.job == b.job && x.repo == b.repo && x.branch == b.branch) {
                        Some(x) => {
                            if b.changes.is_some() {
                                x.changes = b.changes;
                            } else {
                                x.tip = b.tip;
                                x.commits = b.commits;
                            }
                        }
                        None => list.push(b),
                    }
                    if let Err(e) = self.store.save_backups(&project, &list) {
                        warn!(project, "backup list not saved: {e:#}");
                    }
                }
                // Tidy: the dependency store's index forgets a removed worktree.
                if let (Work::Folder { target, .. } | Work::Board { target, .. }, None) = (work, &o.kept) {
                    self.tidy_after_folder(target);
                }
            }
            Err(f) => {
                warn!(job = self.jobs.list[i].job.id, step, error = f.error, "background job step failed");
                let s = &mut self.jobs.list[i].job.steps[step];
                s.state = StepState::Failed { error: f.error, holder: f.holder, next: f.next };
                s.folder = f.folder.map(|p| p.display().to_string());
                self.jobs.list[i].job.state = JobState::Failed;
                self.on_job_failed(i);
            }
        }
    }

    /// A removed worktree leaves the dependency store's index (32.3.4, step 5), off the
    /// event loop. The CLI trust entries for its path go too (32.3.6).
    fn tidy_after_folder(&mut self, target: &Target) {
        let Some(tree) = target.worktree.clone() else { return };
        if tree.exists() {
            return;
        }
        let store = self.store.clone();
        let repo = target.repo.clone();
        tokio::task::spawn_blocking(move || {
            let global = store.global_settings();
            let Some(reg) = store.projects().into_iter().find(|p| tasktrail_core::paths::same_dir(Path::new(&p.repo_path), &repo)) else { return };
            if let Ok(meta) = store.load_meta(&reg.id) {
                tasktrail_setup::deps::note_unuse(&meta.name, &meta.id, Path::new(&meta.repo_path), &meta.settings, &global.deps, store.data_dir(), &tree);
            }
            crate::cli_history::forget_trust(&tree);
        });
    }

    fn on_job_failed(&mut self, i: usize) {
        let job = self.jobs.list[i].job.clone();
        let step = job.failed_step().and_then(|s| job.steps.get(s));
        let why = match step.map(|s| &s.state) {
            Some(StepState::Failed { error, holder, .. }) => holder.clone().unwrap_or_else(|| error.clone()),
            _ => String::new(),
        };
        let text = format!("{}'s delete failed: {why}", job.card);
        info!(job = job.id, "{text}");
        self.notify(&job.project, &[DaemonMsg::Notice { text: format!("{text} (y: Background jobs)") }]);
        if self.store.global_settings().notifications.problems {
            let events = self.events.clone();
            crate::notify::show(&format!("{}'s delete failed", job.card), &why, move || {
                let _ = events.blocking_send(Event::OpenJobs);
            });
        }
    }

    fn on_job_finished(&mut self, i: usize) {
        let job = self.jobs.list[i].job.clone();
        // A board event or `D`: the card learns what is gone first, then the notice says
        // what happened, as before (PLAN.md 26).
        if job.kind != JobKind::DeleteCard {
            self.after_board_job(i);
        }
        let text = match job.kind {
            JobKind::DeleteCard => {
                let summary = job.summary();
                if summary.is_empty() { format!("{} deleted", job.card) } else { format!("{} deleted ({summary})", job.card) }
            }
            JobKind::BoardEvent | JobKind::Cleanup => {
                let notes: Vec<String> = job.steps.iter().flat_map(|s| s.notes.iter().cloned()).collect();
                let notes = if notes.is_empty() { "nothing to remove".to_string() } else { notes.join("; ") };
                if job.kind == JobKind::Cleanup { format!("{} cleaned up: {notes}", job.card) } else { format!("{}: {}: {notes}", job.card, job.what) }
            }
        };
        info!(job = job.id, "{text}");
        self.notify(&job.project, &[DaemonMsg::Notice { text }]);
        if let Some(waiting) = self.jobs.waiting.remove(&job.id) {
            for w in waiting {
                info!(project = w.project, card = w.card, "a workspace that waited for a delete starts");
                if let Err(e) = self.start_work(w.client, w.project.clone(), w.card.clone(), w.choice, w.stay) {
                    self.send(w.client, &DaemonMsg::Error { message: format!("{e:#}") });
                }
            }
        }
    }

    /// Retry, skip, dismiss or restore, from the window or `tasktrail jobs`.
    pub(crate) fn job_action(&mut self, client: crate::state::ClientId, id: &str, action: JobAction) -> anyhow::Result<()> {
        if action == JobAction::DismissFinished {
            self.jobs.list.retain(|s| s.job.state != JobState::Done);
            self.save_jobs();
            self.broadcast_jobs();
            return Ok(());
        }
        let i = self.find_job(id).ok_or_else(|| anyhow::anyhow!("no background job {id}"))?;
        match action {
            JobAction::Retry | JobAction::Skip => {
                let job = &mut self.jobs.list[i].job;
                let Some(step) = job.failed_step() else { anyhow::bail!("nothing failed in that job") };
                job.steps[step].state = if action == JobAction::Retry {
                    StepState::Waiting
                } else {
                    let what = match &job.steps[step].folder {
                        Some(f) => format!("skipped: {f} stays"),
                        None => "skipped: what it would have removed stays".into(),
                    };
                    job.kept.push(what.clone());
                    StepState::Skipped { reason: what }
                };
                job.state = JobState::Running;
                job.finished = None;
            }
            JobAction::Dismiss => {
                if matches!(self.jobs.list[i].job.state, JobState::Running | JobState::Waiting) {
                    anyhow::bail!("that job is still running");
                }
                self.jobs.list.remove(i);
            }
            JobAction::Restore => {
                let job = self.jobs.list[i].job.clone();
                let mut list = self.store.backups(&job.project);
                let mine: Vec<_> = list.iter().filter(|b| b.job == job.id).cloned().collect();
                if mine.is_empty() {
                    anyhow::bail!("that job kept no backup (or it was restored or forgotten already)");
                }
                let mut notes = Vec::new();
                for b in &mine {
                    let (_, n) = tasktrail_setup::backup::restore(b, None)?;
                    notes.extend(n);
                }
                list.retain(|b| b.job != job.id);
                self.store.save_backups(&job.project, &list)?;
                self.jobs.list[i].job.restorable = false;
                self.jobs.list[i].job.kept.push("branch restored".into());
                self.send(client, &DaemonMsg::Notice { text: format!("{}: {}", job.card, notes.join("; ")) });
            }
            JobAction::DismissFinished => unreachable!(),
        }
        self.save_jobs();
        self.broadcast_jobs();
        self.pump_jobs();
        Ok(())
    }

    /// The job removing this worktree folder or branch, if one is: its card.
    pub(crate) fn reserved_by(&self, folder: Option<&Path>, repo: &Path, branch: Option<&str>) -> Option<(JobId, CardId)> {
        for s in &self.jobs.list {
            if matches!(s.job.state, JobState::Done) {
                continue;
            }
            for (st, w) in s.job.steps.iter().zip(&s.work) {
                if st.state.is_finished() {
                    continue;
                }
                let hit = match w {
                    Work::Folder { target, .. } | Work::Board { target, .. } => folder.is_some_and(|f| target.worktree.as_deref().is_some_and(|t| tasktrail_core::paths::same_dir(t, f))),
                    Work::Branch { target, .. } => branch.is_some_and(|b| b == target.branch) && tasktrail_core::paths::same_dir(&target.repo, repo),
                    _ => false,
                };
                if hit {
                    return Some((s.job.id.clone(), s.job.card.clone()));
                }
            }
        }
        None
    }
}

/// Runs one step off the event loop.
fn run_work(store: &tasktrail_core::store::Store, job: &Job, work: &Work, report: &mut dyn FnMut(Progress)) -> Result<Outcome, delete::Fail> {
    let shell = store.data_dir().join("logs").join("jobs-shell.log");
    let _shell = tasktrail_core::proc::log_to(shell);
    match work {
        Work::Stop { .. } => Ok(Outcome::default()),
        Work::Folder { target, force } => {
            let global = store.global_settings();
            let backup = global.delete.backup_days > 0;
            // A dependency install running in the worktree finishes first (up to 30 s),
            // and none starts while it goes (32.3.4).
            let _lock = target.worktree.as_ref().filter(|w| w.exists()).and_then(|w| {
                let reg = store.projects().into_iter().find(|p| tasktrail_core::paths::same_dir(Path::new(&p.repo_path), &target.repo))?;
                let meta = store.load_meta(&reg.id).ok()?;
                tasktrail_setup::deps::hold_for_delete(&meta.name, &meta.id, Path::new(&meta.repo_path), &meta.settings, &global.deps, store.data_dir(), w, PATIENCE)
            });
            delete::remove_folder(&FolderJob { target, card: &job.card, title: &job.title, job: &job.id, force: *force, patience: PATIENCE, backup }, report)
        }
        Work::Branch { target, force, registry } => {
            let backup = store.global_settings().delete.backup_days > 0;
            delete::delete_branch(target, &job.card, &job.title, &job.id, *force, backup, registry.as_deref())
        }
        Work::CardFolder { path, cli, card } => {
            let mut out = Outcome::default();
            if let Some((p, c)) = card.as_ref().filter(|(p, c)| store.is_deleting(p, c, &job.id)) {
                if crate::trash::retry_move(store, p, c, &job.id, PATIENCE).is_none() {
                    let dir = store.card_dir(p, c);
                    let holder = tasktrail_setup::holders::describe(&tasktrail_setup::holders::find(&dir, None));
                    return Err(delete::Fail { error: format!("couldn't move {} to the trash", dir.display()), next: if holder.is_some() { "Close it, then retry".into() } else { "Retry".into() }, holder, folder: Some(dir) });
                }
            }
            match crate::trash::remove_trashed(path, PATIENCE, report) {
                Ok(p) => out.freed += p.bytes,
                Err(f) => {
                    let holder = tasktrail_setup::holders::describe(&tasktrail_setup::holders::find(path, Some(&f.path)));
                    return Err(delete::Fail { error: f.to_string(), next: if holder.is_some() { "Close it, then retry".into() } else { "Retry".into() }, holder, folder: Some(path.clone()) });
                }
            }
            let (freed, notes) = crate::cli_history::remove(cli);
            out.freed += freed;
            out.notes.extend(notes);
            Ok(out)
        }
        Work::Board { target, branch, force, registry } => Ok(crate::board_events::run_board_step(target, *branch, *force, registry.as_deref(), &job.id, report)),
    }
}

/// A step's line for a stop: "Stop the Worker and the dev server".
pub(crate) fn stop_label(names: &[String]) -> String {
    match names.len() {
        0 => "Stop the card's programs".into(),
        1 => format!("Stop {}", names[0]),
        n => format!("Stop {} and {}", names[..n - 1].join(", "), names[n - 1]),
    }
}

/// A new job's frame.
pub(crate) fn new_job(kind: JobKind, project: &str, project_name: &str, card: &str, title: &str, what: String) -> Job {
    Job {
        id: crate::trash::new_job_id(),
        kind,
        project: project.into(),
        project_name: project_name.into(),
        card: card.into(),
        title: title.into(),
        what,
        created: now(),
        finished: None,
        state: JobState::Waiting,
        steps: vec![],
        kept: vec![],
        freed: 0,
        restorable: false,
    }
}

/// Adds a step to a job being built.
pub(crate) fn push(s: &mut Stored, label: impl Into<String>, work: Work, hidden: bool) {
    let mut step = Step::new(label);
    step.hidden = hidden;
    s.job.steps.push(step);
    s.work.push(work);
}

/// When the card's programs must have stopped by.
pub(crate) fn stop_deadline() -> u64 {
    now() + STOP_WAIT
}


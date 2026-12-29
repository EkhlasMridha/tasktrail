//! Project data on disk (PLAN.md, Step 9: storage):
//!
//! ```text
//! data\
//!   config.json                  registered projects
//!   projects\<repo-id>\
//!     project.json               project info
//!     boards.json                boards and card order
//!     cards\<card-id>\
//!       card.json, story.md, channel.jsonl, timeline.jsonl
//! ```
//!
//! Every file is written to a temporary name and renamed, so a crash never leaves a half
//! written file. Only the daemon writes (PLAN.md, section 3).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::channel::{self, Topic};
use crate::groups::Groups;
use crate::model::*;
use crate::project::ProjectState;
use crate::settings::GlobalSettings;

#[derive(Debug, Clone)]
pub struct Store {
    data: PathBuf,
    /// `config.json`'s settings as last read, shared by every copy of this store (PLAN-34
    /// 34.3.3 item 4): read again only when this process saved it or the file changed.
    settings: std::sync::Arc<std::sync::Mutex<Option<CachedSettings>>>,
    /// Cards and boards written behind the caller (the daemon's event loop), when on.
    writer: Option<std::sync::Arc<crate::writer::Writer>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct GlobalConfig {
    #[serde(default)]
    projects: Vec<RegisteredProject>,
    #[serde(default)]
    settings: GlobalSettings,
    /// `None` until groups are first set up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    groups: Option<Groups>,
    /// Keys TaskTrail doesn't know yet are kept on save.
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisteredProject {
    pub id: ProjectId,
    pub name: String,
    pub repo_path: String,
}

/// The key in `card.json` that marks a card being deleted (PLAN-32 32.3.5).
pub const DELETING: &str = "deleting";

/// What is kept with unticked session history (PLAN-32 32.3.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptCard {
    pub id: CardId,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default)]
    pub sessions: Vec<SessionRecord>,
}

#[derive(Serialize, Deserialize)]
struct BoardsFile {
    boards: Vec<Board>,
    /// The highest task number given (`TT-12`).
    #[serde(default)]
    last_task: u32,
}

/// The global settings as last read, with the file's time and size then.
#[derive(Debug)]
struct CachedSettings {
    settings: GlobalSettings,
    stamp: Option<(std::time::SystemTime, u64)>,
    checked: std::time::Instant,
}

/// A file's modified time and size, when it exists.
fn file_stamp(path: &Path) -> Option<(std::time::SystemTime, u64)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.modified().ok()?, m.len()))
}

impl Store {
    pub fn new(data: impl Into<PathBuf>) -> Self {
        Store { data: data.into(), settings: Default::default(), writer: None }
    }

    /// The store in TaskTrail's data folder.
    pub fn open_default() -> Self {
        Store::new(crate::paths::data_dir())
    }

    pub fn data_dir(&self) -> &Path {
        &self.data
    }

    pub(crate) fn project_dir(&self, id: &str) -> PathBuf {
        self.data.join("projects").join(id)
    }

    pub fn card_dir(&self, project: &str, card: &str) -> PathBuf {
        self.project_dir(project).join("cards").join(card)
    }

    /// Every command TaskTrail itself ran for the card (git, merges, worktrees): `shell.log`.
    pub fn shell_log(&self, project: &str, card: &str) -> PathBuf {
        self.card_dir(project, card).join("shell.log")
    }

    /// Where a card's agent sessions keep their output (PLAN.md, 23.5).
    pub fn sessions_dir(&self, project: &str, card: &str) -> PathBuf {
        self.card_dir(project, card).join("sessions")
    }

    pub fn exists(&self, id: &str) -> bool {
        self.project_dir(id).join("project.json").is_file()
    }

    // --- whole projects ------------------------------------------------------------

    pub fn create(&self, state: &ProjectState) -> Result<()> {
        std::fs::create_dir_all(self.project_dir(&state.meta.id).join("cards"))?;
        self.save_boards(state)?;
        self.save_meta(&state.meta)
    }

    /// Only the project's `project.json` (its settings), without the cards.
    pub fn load_meta(&self, id: &str) -> Result<ProjectMeta> {
        read_json(&self.project_dir(id).join("project.json"))
    }

    /// Writes cards and boards on a thread of their own from now on (PLAN-34 34.3.3 item 3):
    /// the daemon's loop doesn't wait on the disk for them.
    pub fn write_behind(&mut self) {
        if self.writer.is_none() {
            self.writer = Some(crate::writer::Writer::start());
        }
    }

    /// Writes a file behind the caller when the store writes behind (else at once).
    pub fn write_file_behind(&self, path: PathBuf, bytes: Vec<u8>) -> Result<()> {
        match &self.writer {
            Some(w) => {
                w.put(path, bytes);
                Ok(())
            }
            None => write_atomic(&path, &bytes),
        }
    }

    /// Waits until every card and board given so far is on disk.
    pub fn flush(&self) {
        if let Some(w) = &self.writer {
            w.flush();
        }
    }

    pub fn load(&self, id: &str) -> Result<ProjectState> {
        // What waits to be written is part of the project.
        self.flush();
        let t = crate::metrics::start();
        let dir = self.project_dir(id);
        let meta: ProjectMeta = read_json(&dir.join("project.json"))?;
        let (boards, last_task) = match read_json::<BoardsFile>(&dir.join("boards.json")) {
            Ok(f) => (f.boards, f.last_task),
            Err(_) => (ProjectState::new(meta.clone()).boards, 0),
        };
        let mut cards = HashMap::new();
        if let Ok(entries) = std::fs::read_dir(dir.join("cards")) {
            for entry in entries.flatten() {
                // One unreadable card must not hide the whole project. A card being deleted
                // (PLAN-32 32.3.5: its folder couldn't be moved to the trash yet) stays gone.
                let Ok(raw) = read_json::<serde_json::Value>(&entry.path().join("card.json")) else { continue };
                if raw.get(DELETING).is_some() {
                    continue;
                }
                if let Ok(mut card) = serde_json::from_value::<CardMeta>(raw) {
                    // The story file says whether there is a story: older cards don't record it.
                    card.has_story = !self.read_story(id, &card.id).trim().is_empty();
                    cards.insert(card.id.clone(), card);
                }
            }
        }
        let mut state = ProjectState { meta, boards, cards, last_task };
        state.reconcile();
        if let Some(t) = t {
            crate::metrics::took("project_load", t, format_args!("cards={}", state.cards.len()));
        }
        Ok(state)
    }

    /// Saves the project info and keeps its entry in `config.json` in step (name, path).
    pub fn save_meta(&self, meta: &ProjectMeta) -> Result<()> {
        write_json(&self.project_dir(&meta.id).join("project.json"), meta)?;
        self.register(meta)
    }

    pub fn save_boards(&self, state: &ProjectState) -> Result<()> {
        let t = crate::metrics::start();
        let file = BoardsFile { boards: state.boards.clone(), last_task: state.last_task };
        let path = self.project_dir(&state.meta.id).join("boards.json");
        let r = match &self.writer {
            Some(w) => serde_json::to_vec_pretty(&file).map(|bytes| w.put(path, bytes)).map_err(Into::into),
            None => write_json(&path, &file),
        };
        if let Some(t) = t {
            let cards: usize = state.boards.iter().map(|b| b.card_ids.len()).sum();
            crate::metrics::took("boards_write", t, format_args!("cards={cards}"));
        }
        r
    }

    // --- cards ---------------------------------------------------------------------

    pub fn save_card(&self, project: &str, card: &CardMeta) -> Result<()> {
        let t = crate::metrics::start();
        let dir = self.card_dir(project, &card.id);
        let r = match &self.writer {
            Some(w) => serde_json::to_vec_pretty(card).map(|bytes| w.put(dir.join("card.json"), bytes)).map_err(Into::into),
            None => {
                std::fs::create_dir_all(&dir)?;
                write_json(&dir.join("card.json"), card)
            }
        };
        if let Some(t) = t {
            crate::metrics::took("card_write", t, format_args!("card={}", card.id));
        }
        r
    }

    /// A card that is new on the board. Its id may have been a deleted card's (a VivaOS task
    /// imported again): the writer gave up on that folder then, and takes it up again here,
    /// or nothing about the new card would ever be saved. `card.json` is written at once, so
    /// a delete of the old card still finishing sees the folder is another card's now.
    pub fn save_new_card(&self, project: &str, card: &CardMeta) -> Result<()> {
        // The deleted card's folder couldn't be moved yet: once more, so that the new one
        // doesn't start with its files.
        if let Some(job) = self.deleting_job(project, &card.id) {
            if let Err(e) = self.trash_card(project, &card.id, &job) {
                tracing::warn!(project, card = card.id, "the deleted card's folder is still there: {e:#}");
            }
        }
        self.forget_card(project, &card.id);
        self.remember_card(project, &card.id);
        write_json(&self.card_dir(project, &card.id).join("card.json"), card)
    }

    /// The delete a card's `card.json` is marked with (`mark_deleting`).
    fn deleting_job(&self, project: &str, card: &str) -> Option<String> {
        let v = read_json::<serde_json::Value>(&self.card_dir(project, card).join("card.json")).ok()?;
        v.get(DELETING)?.as_str().map(String::from)
    }

    /// Whether the folder in `cards/` is still the one delete `job` is to remove: not when
    /// a new card has the id (its `card.json` has no mark of that delete).
    pub fn is_deleting(&self, project: &str, card: &str, job: &str) -> bool {
        let dir = self.card_dir(project, card);
        match dir.join("card.json").exists() {
            true => self.deleting_job(project, card).as_deref() == Some(job),
            false => dir.exists(),
        }
    }

    /// Puts the card's newest `card.json` on disk and drops anything still waiting, so its
    /// folder can be moved.
    pub(crate) fn settle_card(&self, project: &str, card: &CardMeta) -> Result<()> {
        if let Some(w) = &self.writer {
            w.write_now(&self.card_dir(project, &card.id).join("card.json"));
        }
        self.forget_card(project, &card.id);
        write_json(&self.card_dir(project, &card.id).join("card.json"), card)
    }

    /// The card's folder is in `cards/` again: it is written to as before.
    pub(crate) fn remember_card(&self, project: &str, card: &str) {
        if let Some(w) = &self.writer {
            w.revive(&self.card_dir(project, card));
        }
    }

    /// A card's folder is going away: its waiting writes are dropped, and nothing more is
    /// written there.
    fn forget_card(&self, project: &str, card: &str) {
        if let Some(w) = &self.writer {
            w.forget(&self.card_dir(project, card));
        }
    }

    pub fn delete_card(&self, project: &str, card: &str) -> Result<()> {
        self.forget_card(project, card);
        let dir = self.card_dir(project, card);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).with_context(|| format!("deleting {}", dir.display()))?;
        }
        Ok(())
    }

    // --- deleting cards (PLAN-32, 32.3.5) ------------------------------------------
    //
    // A deleted card's folder is renamed into the project's `.trash` at once (same drive,
    // instant), and removed there by a background job. The loader only reads `cards/`, so
    // the card can't come back on the next start even if the removal fails. When the rename
    // itself fails (a session file still open on Windows), `card.json` is marked
    // `"deleting": <job>` and the loader skips it until the rename succeeds.

    /// The project's trash: `projects/<id>/.trash/`.
    pub fn trash_dir(&self, project: &str) -> PathBuf {
        self.project_dir(project).join(".trash")
    }

    /// Where unticked session history is kept: `projects/<id>/kept/`.
    pub fn kept_dir(&self, project: &str) -> PathBuf {
        self.project_dir(project).join("kept")
    }

    /// Where a deleted card's folder goes for job `job`.
    pub fn trashed_card(&self, project: &str, card: &str, job: &str) -> PathBuf {
        self.trash_dir(project).join(format!("{card}-{job}"))
    }

    /// Moves a deleted card's folder into the trash. Already moved (or never made): done.
    pub fn trash_card(&self, project: &str, card: &str, job: &str) -> Result<PathBuf> {
        // Its newest `card.json` goes with it (or stays for a mark, if the move fails).
        if let Some(w) = &self.writer {
            w.write_now(&self.card_dir(project, card).join("card.json"));
        }
        self.forget_card(project, card);
        let from = self.card_dir(project, card);
        let to = self.trashed_card(project, card, job);
        if !from.exists() {
            return Ok(to);
        }
        std::fs::create_dir_all(self.trash_dir(project))?;
        std::fs::rename(&from, &to).with_context(|| format!("moving {} to the trash", from.display()))?;
        Ok(to)
    }

    /// Marks a deleted card's `card.json` so the loader skips it while its folder can't be
    /// moved to the trash.
    pub fn mark_deleting(&self, project: &str, card: &str, job: &str) -> Result<()> {
        let path = self.card_dir(project, card).join("card.json");
        // Its newest `card.json` first, then nothing more is written behind.
        if let Some(w) = &self.writer {
            w.write_now(&path);
        }
        self.forget_card(project, card);
        let mut v: serde_json::Value = read_json(&path)?;
        if let Some(o) = v.as_object_mut() {
            o.insert(DELETING.into(), serde_json::Value::String(job.into()));
        }
        write_json(&path, &v)
    }

    /// Cards marked as being deleted, with their job: (card, job).
    pub fn deleting_cards(&self, project: &str) -> Vec<(CardId, String)> {
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir(self.project_dir(project).join("cards")) {
            for entry in entries.flatten() {
                if let Ok(v) = read_json::<serde_json::Value>(&entry.path().join("card.json")) {
                    if let (Some(job), Some(id)) = (v.get(DELETING).and_then(|j| j.as_str()), v.get("id").and_then(|i| i.as_str())) {
                        out.push((id.to_string(), job.to_string()));
                    }
                }
            }
        }
        out
    }

    /// What is in the project's trash: (folder, the job that put it there).
    pub fn trash_entries(&self, project: &str) -> Vec<(PathBuf, String)> {
        let Ok(entries) = std::fs::read_dir(self.trash_dir(project)) else { return vec![] };
        entries
            .flatten()
            .map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                // `<card>-<job>`: the job id is the last part (it has no `-`).
                let job = name.rsplit('-').next().unwrap_or_default().to_string();
                (e.path(), job)
            })
            .collect()
    }

    /// Unticked session history (32.3.5, decision 8): the card's `sessions/` and
    /// `shell.log` move to `kept/<card>-<date>/`, with a small `card.json` (code, title,
    /// branch, the session records) so the logs are still readable. Returns the folder,
    /// or `None` when there was nothing to keep.
    pub fn keep_sessions(&self, project: &str, card: &CardMeta, date: &str) -> Result<Option<PathBuf>> {
        let dir = self.card_dir(project, &card.id);
        let sessions = dir.join("sessions");
        let shell = dir.join("shell.log");
        if !sessions.exists() && !shell.exists() && card.sessions.is_empty() {
            return Ok(None);
        }
        let mut kept = self.kept_dir(project).join(format!("{}-{date}", card.id));
        let mut n = 2;
        while kept.exists() {
            kept = self.kept_dir(project).join(format!("{}-{date}-{n}", card.id));
            n += 1;
        }
        std::fs::create_dir_all(&kept)?;
        if sessions.exists() {
            std::fs::rename(&sessions, kept.join("sessions")).with_context(|| format!("keeping {}", sessions.display()))?;
        }
        if shell.exists() {
            std::fs::rename(&shell, kept.join("shell.log")).with_context(|| format!("keeping {}", shell.display()))?;
        }
        let summary = KeptCard {
            id: card.id.clone(),
            title: card.title.clone(),
            branch: card.workspace.as_ref().map(|w| w.branch.clone()),
            sessions: card.sessions.clone(),
        };
        write_json(&kept.join("card.json"), &summary)?;
        Ok(Some(kept))
    }

    /// The backups of deleted branches and changes (PLAN-32 32.3.3): `deleted.json` in the
    /// project's data folder.
    pub fn backups(&self, project: &str) -> Vec<crate::jobs::Backup> {
        read_json(&self.project_dir(project).join("deleted.json")).unwrap_or_default()
    }

    pub fn save_backups(&self, project: &str, list: &[crate::jobs::Backup]) -> Result<()> {
        write_json(&self.project_dir(project).join("deleted.json"), &list)
    }

    /// The background jobs (PLAN-32 32.3.8): `jobs.json` in the data folder.
    pub fn jobs_file(&self) -> PathBuf {
        self.data.join("jobs.json")
    }

    /// The kept session history of `card`, newest first.
    pub fn kept_of(&self, project: &str, card: &str) -> Vec<(PathBuf, KeptCard)> {
        let Ok(entries) = std::fs::read_dir(self.kept_dir(project)) else { return vec![] };
        let mut v: Vec<(PathBuf, KeptCard)> = entries
            .flatten()
            .filter_map(|e| read_json::<KeptCard>(&e.path().join("card.json")).ok().map(|k| (e.path(), k)))
            .filter(|(_, k)| k.id.eq_ignore_ascii_case(card))
            .collect();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        v
    }

    pub fn write_story(&self, project: &str, card: &str, story: &str) -> Result<()> {
        write_atomic(&self.card_dir(project, card).join("story.md"), story.as_bytes())
    }

    pub fn read_story(&self, project: &str, card: &str) -> String {
        std::fs::read_to_string(self.card_dir(project, card).join("story.md")).unwrap_or_default()
    }

    pub fn read_plan(&self, project: &str, card: &str) -> Option<String> {
        channel::latest(&self.card_dir(project, card), Topic::Plan).map(|(text, _)| text)
    }

    /// The Reviewer's last review, and when it was sent (seconds).
    pub fn read_review(&self, project: &str, card: &str) -> Option<(String, u64)> {
        channel::latest(&self.card_dir(project, card), Topic::Review).map(|(text, at)| (text, at / 1000))
    }

    pub fn append_timeline(&self, project: &str, card: &str, event: &TimelineEvent) -> Result<()> {
        let path = self.card_dir(project, card).join("timeline.jsonl");
        let mut line = serde_json::to_vec(event)?;
        line.push(b'\n');
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path)?;
        f.write_all(&line)?;
        Ok(())
    }

    pub fn read_timeline(&self, project: &str, card: &str) -> Vec<TimelineEvent> {
        std::fs::read_to_string(self.card_dir(project, card).join("timeline.jsonl"))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    // --- registered projects -------------------------------------------------------

    pub fn projects(&self) -> Vec<RegisteredProject> {
        read_json::<GlobalConfig>(&self.data.join("config.json")).map(|c| c.projects).unwrap_or_default()
    }

    fn register(&self, meta: &ProjectMeta) -> Result<()> {
        self.update_config(|config| {
            config.projects.retain(|p| p.id != meta.id);
            config.projects.push(RegisteredProject {
                id: meta.id.clone(),
                name: meta.name.clone(),
                repo_path: meta.repo_path.clone(),
            });
            Ok(())
        })
    }

    /// Reads `config.json`, changes it and writes it back. A file that exists but can't
    /// be read is never overwritten.
    fn update_config(&self, change: impl FnOnce(&mut GlobalConfig) -> Result<()>) -> Result<()> {
        let path = self.data.join("config.json");
        let mut config: GlobalConfig = if path.exists() { read_json(&path)? } else { GlobalConfig::default() };
        change(&mut config)?;
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let written = write_json(&path, &config);
        *self.settings.lock().unwrap_or_else(|e| e.into_inner()) = None;
        written
    }

    // --- global settings and groups ------------------------------------------------

    /// The global settings. Kept in memory: the file is looked at (its time and size) at
    /// most once a second, and read again only when it changed or this process saved it.
    pub fn global_settings(&self) -> GlobalSettings {
        let path = self.data.join("config.json");
        let mut cached = self.settings.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = cached.as_mut() {
            if c.checked.elapsed() < std::time::Duration::from_secs(1) {
                return c.settings.clone();
            }
            if file_stamp(&path) == c.stamp {
                c.checked = std::time::Instant::now();
                return c.settings.clone();
            }
        }
        let stamp = file_stamp(&path);
        let mut settings = read_json::<GlobalConfig>(&path).map(|c| c.settings).unwrap_or_default();
        settings.agents.settle();
        *cached = Some(CachedSettings { settings: settings.clone(), stamp, checked: std::time::Instant::now() });
        settings
    }

    pub fn save_global_settings(&self, settings: &GlobalSettings) -> Result<()> {
        let problems = settings.problems();
        if !problems.is_empty() {
            anyhow::bail!("{}", problems.join("; "));
        }
        self.update_config(|c| {
            c.settings = settings.clone();
            c.settings.agents.settle();
            Ok(())
        })
    }

    /// The linked groups (PLAN.md, Step 10); none until some are set up.
    pub fn groups(&self) -> Result<Groups> {
        let config: GlobalConfig = read_json(&self.data.join("config.json")).unwrap_or_default();
        Ok(config.groups.unwrap_or_default())
    }

    /// Saves the groups after checking them.
    pub fn save_groups(&self, groups: &Groups) -> Result<()> {
        let problems = groups.problems(self.global_settings().ports);
        if !problems.is_empty() {
            anyhow::bail!("{}", problems.join("; "));
        }
        self.update_config(|c| {
            c.groups = Some(groups.clone());
            Ok(())
        })
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_atomic(path, &serde_json::to_vec_pretty(value)?)
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::ProjectState;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tt-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn global_settings_and_groups() {
        let dir = temp("global");
        let store = Store::new(&dir);
        let mut s = GlobalSettings::default();
        s.models.worker = "opus".into();
        store.save_global_settings(&s).unwrap();
        assert_eq!(store.global_settings().models.worker, "opus");

        // How the Worker starts: a file from before the setting, then both forms together.
        use crate::settings::WorkerStart;
        let config = dir.join("config.json");
        let agents = || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&config).unwrap()).unwrap()["settings"]["agents"].clone();
        for (old, start) in [(false, WorkerStart::Never), (true, WorkerStart::Always)] {
            let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
            json["settings"]["agents"] = serde_json::json!({ "worker_continues_planner": old });
            std::fs::write(&config, json.to_string()).unwrap();
            assert_eq!(Store::new(&dir).global_settings().agents.worker_start, Some(start));
        }
        for (start, old) in [(WorkerStart::Adaptive, true), (WorkerStart::Never, false)] {
            s.agents.worker_start = Some(start);
            store.save_global_settings(&s).unwrap();
            assert_eq!((agents()["worker_continues_planner"].as_bool(), Store::new(&dir).global_settings().agents.worker_start), (Some(old), Some(start)));
        }

        // No groups until some are saved; then they are read back.
        let mut g = store.groups().unwrap();
        assert!(g.is_empty());
        g.add_group("shop").unwrap();
        let web = crate::groups::GroupRepo { paths: vec!["D:/web".into()], ..Default::default() };
        g.add_project("shop", "web", web, s.ports).unwrap();
        store.save_groups(&g).unwrap();
        assert_eq!(store.groups().unwrap().get("shop").unwrap().parent, "web");
        g.add_group("more").unwrap();
        store.save_groups(&g).unwrap();
        assert_eq!(store.groups().unwrap().len(), 2);
        g.get_mut("shop").unwrap().parent = "nobody".into();
        assert!(store.save_groups(&g).is_err());

        // Unknown keys in config.json survive.
        let path = dir.join("config.json");
        let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        v["future"] = serde_json::json!(1);
        std::fs::write(&path, v.to_string()).unwrap();
        store.save_global_settings(&s).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(v["future"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn projects_round_trip_through_disk() {
        let dir = temp("rt");
        let store = Store::new(&dir);
        let meta = ProjectMeta { id: "host-a-b".into(), name: "b".into(), repo_path: "D:/b".into(), origin: None, created_at: 1, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() };
        let mut p = ProjectState::new(meta);
        store.create(&p).unwrap();
        assert!(store.exists("host-a-b"));
        assert_eq!(store.projects()[0].repo_path, "D:/b");

        let card = p.create_card("Login page", 2).unwrap();
        let card = p.set_has_story(&card.id, true).unwrap();
        store.save_card("host-a-b", &card).unwrap();
        store.write_story("host-a-b", &card.id, "As a user...").unwrap();
        store.append_timeline("host-a-b", &card.id, &TimelineEvent { at: 2, kind: "created".into(), detail: String::new() }).unwrap();
        let (moved, _) = p.move_card(&card.id, WIP, None, 3).unwrap();
        store.save_card("host-a-b", &moved).unwrap();
        store.save_boards(&p).unwrap();

        let loaded = store.load("host-a-b").unwrap();
        assert_eq!(loaded, p);
        assert_eq!(store.read_story("host-a-b", &card.id), "As a user...");
        assert_eq!(store.read_plan("host-a-b", &card.id), None);
        assert_eq!(store.read_timeline("host-a-b", &card.id).len(), 1);

        p.rename("Billing").unwrap();
        store.save_meta(&p.meta).unwrap();
        assert_eq!(store.load("host-a-b").unwrap().meta.name, "Billing");
        assert_eq!(store.projects().len(), 1);
        assert_eq!(store.projects()[0].name, "Billing");

        // A card being deleted whose folder couldn't go to the trash stays gone (32.3.5).
        let doomed = p.create_card("Doomed", 4).unwrap();
        store.save_card("host-a-b", &doomed).unwrap();
        store.save_boards(&p).unwrap();
        store.mark_deleting("host-a-b", &doomed.id, "j7").unwrap();
        p.delete_card(&doomed.id).unwrap();
        store.save_boards(&p).unwrap();
        assert!(!store.load("host-a-b").unwrap().cards.contains_key(&doomed.id));
        assert_eq!(store.deleting_cards("host-a-b"), vec![(doomed.id.clone(), "j7".to_string())]);
        assert!(store.is_deleting("host-a-b", &doomed.id, "j7"));
        let t = store.trash_card("host-a-b", &doomed.id, "j7").unwrap();
        assert!(t.join("card.json").exists() && !store.card_dir("host-a-b", &doomed.id).exists());
        assert_eq!(store.trash_entries("host-a-b"), vec![(t.clone(), "j7".to_string())]);
        assert!(store.load("host-a-b").unwrap().cards.get(&doomed.id).is_none());

        // A new card with a deleted card's id is saved, behind the caller too, and that
        // delete, still finishing, leaves its folder alone.
        let mut behind = store.clone();
        behind.write_behind();
        behind.save_card("host-a-b", &doomed).unwrap();
        behind.mark_deleting("host-a-b", &doomed.id, "j8").unwrap();
        behind.save_new_card("host-a-b", &CardMeta { title: "Again".into(), ..doomed.clone() }).unwrap();
        assert!(!behind.is_deleting("host-a-b", &doomed.id, "j8"));
        behind.save_card("host-a-b", &CardMeta { title: "Again, changed".into(), ..doomed.clone() }).unwrap();
        assert_eq!(behind.load("host-a-b").unwrap().cards[&doomed.id].title, "Again, changed");
        behind.delete_card("host-a-b", &doomed.id).unwrap();

        // Unticked session history is kept, readable.
        std::fs::create_dir_all(store.sessions_dir("host-a-b", &card.id)).unwrap();
        std::fs::write(store.sessions_dir("host-a-b", &card.id).join("1.log"), "hello").unwrap();
        let kept = store.keep_sessions("host-a-b", &card, "2026-12-19").unwrap().unwrap();
        assert_eq!(std::fs::read_to_string(kept.join("sessions/1.log")).unwrap(), "hello");
        assert_eq!(store.kept_of("host-a-b", &card.id)[0].1.title, "Login page");

        store.delete_card("host-a-b", &card.id).unwrap();
        let loaded = store.load("host-a-b").unwrap();
        assert!(loaded.cards.is_empty() && loaded.board(WIP).unwrap().card_ids.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

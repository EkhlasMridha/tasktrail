//! Project data on disk (PLAN.md, Step 9: storage):
//!
//! ```text
//! data\
//!   config.json                  registered projects
//!   projects\<repo-id>\
//!     project.json               project info
//!     boards.json                boards and card order
//!     cards\<card-id>\
//!       card.json, story.md, plan.md, timeline.jsonl
//! ```
//!
//! Every file is written to a temporary name and renamed, so a crash never leaves a half
//! written file. Only the daemon writes (PLAN.md, section 3).

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::*;
use crate::project::ProjectState;

#[derive(Debug, Clone)]
pub struct Store {
    data: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct GlobalConfig {
    #[serde(default)]
    projects: Vec<RegisteredProject>,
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

#[derive(Serialize, Deserialize)]
struct BoardsFile {
    boards: Vec<Board>,
}

impl Store {
    pub fn new(data: impl Into<PathBuf>) -> Self {
        Store { data: data.into() }
    }

    /// The store in TaskTrail's data folder.
    pub fn open_default() -> Self {
        Store::new(crate::paths::data_dir())
    }

    fn project_dir(&self, id: &str) -> PathBuf {
        self.data.join("projects").join(id)
    }

    fn card_dir(&self, project: &str, card: &str) -> PathBuf {
        self.project_dir(project).join("cards").join(card)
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

    pub fn load(&self, id: &str) -> Result<ProjectState> {
        let dir = self.project_dir(id);
        let meta: ProjectMeta = read_json(&dir.join("project.json"))?;
        let boards = match read_json::<BoardsFile>(&dir.join("boards.json")) {
            Ok(f) => f.boards,
            Err(_) => ProjectState::new(meta.clone()).boards,
        };
        let mut cards = HashMap::new();
        if let Ok(entries) = std::fs::read_dir(dir.join("cards")) {
            for entry in entries.flatten() {
                // One unreadable card must not hide the whole project.
                if let Ok(card) = read_json::<CardMeta>(&entry.path().join("card.json")) {
                    cards.insert(card.id.clone(), card);
                }
            }
        }
        let mut state = ProjectState { meta, boards, cards };
        state.reconcile();
        Ok(state)
    }

    /// Saves the project info and keeps its entry in `config.json` in step (name, path).
    pub fn save_meta(&self, meta: &ProjectMeta) -> Result<()> {
        write_json(&self.project_dir(&meta.id).join("project.json"), meta)?;
        self.register(meta)
    }

    pub fn save_boards(&self, state: &ProjectState) -> Result<()> {
        let file = BoardsFile { boards: state.boards.clone() };
        write_json(&self.project_dir(&state.meta.id).join("boards.json"), &file)
    }

    // --- cards ---------------------------------------------------------------------

    pub fn save_card(&self, project: &str, card: &CardMeta) -> Result<()> {
        let dir = self.card_dir(project, &card.id);
        std::fs::create_dir_all(&dir)?;
        write_json(&dir.join("card.json"), card)
    }

    pub fn delete_card(&self, project: &str, card: &str) -> Result<()> {
        let dir = self.card_dir(project, card);
        if dir.exists() {
            std::fs::remove_dir_all(&dir).with_context(|| format!("deleting {}", dir.display()))?;
        }
        Ok(())
    }

    pub fn write_story(&self, project: &str, card: &str, story: &str) -> Result<()> {
        write_atomic(&self.card_dir(project, card).join("story.md"), story.as_bytes())
    }

    pub fn read_story(&self, project: &str, card: &str) -> String {
        std::fs::read_to_string(self.card_dir(project, card).join("story.md")).unwrap_or_default()
    }

    pub fn read_plan(&self, project: &str, card: &str) -> Option<String> {
        std::fs::read_to_string(self.card_dir(project, card).join("plan.md")).ok()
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
        let path = self.data.join("config.json");
        let mut config: GlobalConfig = read_json(&path).unwrap_or_default();
        config.projects.retain(|p| p.id != meta.id);
        config.projects.push(RegisteredProject {
            id: meta.id.clone(),
            name: meta.name.clone(),
            repo_path: meta.repo_path.clone(),
        });
        write_json(&path, &config)
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_atomic(path, &serde_json::to_vec_pretty(value)?)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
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
    fn projects_round_trip_through_disk() {
        let dir = temp("rt");
        let store = Store::new(&dir);
        let meta = ProjectMeta { id: "host-a-b".into(), name: "b".into(), repo_path: "D:/b".into(), origin: None, created_at: 1 };
        let mut p = ProjectState::new(meta);
        store.create(&p).unwrap();
        assert!(store.exists("host-a-b"));
        assert_eq!(store.projects()[0].repo_path, "D:/b");

        let card = p.create_card("Login page", 2).unwrap();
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

        store.delete_card("host-a-b", &card.id).unwrap();
        let loaded = store.load("host-a-b").unwrap();
        assert!(loaded.cards.is_empty() && loaded.board(WIP).unwrap().card_ids.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

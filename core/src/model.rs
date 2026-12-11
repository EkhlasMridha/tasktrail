//! Projects, boards and cards (PLAN.md, data model). Plain data, shared by the daemon and
//! the front ends through `proto`.

use serde::{Deserialize, Serialize};

pub type ProjectId = String;
pub type BoardId = String;
pub type CardId = String;

pub const PLANNING: &str = "planning";
pub const WIP: &str = "wip";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMeta {
    pub id: ProjectId,
    pub name: String,
    /// The primary checkout.
    pub repo_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub created_at: u64,
    /// The profile the settings came from, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(default)]
    pub settings: crate::settings::ProjectSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BoardKind {
    Planning,
    WorkInProgress,
    Destination { branch: String, stage: Stage },
}

/// What a destination branch is, for the progress line on cards (PLAN.md, Step 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Dev,
    Staging,
    Production,
    Other,
}

impl Stage {
    pub fn parse(s: &str) -> Option<Stage> {
        match s.to_ascii_lowercase().as_str() {
            "dev" | "development" => Some(Stage::Dev),
            "staging" | "stage" => Some(Stage::Staging),
            "production" | "prod" => Some(Stage::Production),
            "other" => Some(Stage::Other),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Stage::Dev => "dev",
            Stage::Staging => "staging",
            Stage::Production => "production",
            Stage::Other => "other",
        }
    }
}

/// One board is one column on screen (PLAN.md, Step 9), in this order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    pub id: BoardId,
    pub name: String,
    #[serde(flatten)]
    pub kind: BoardKind,
    /// Cards whose home is this board, top to bottom.
    pub card_ids: Vec<CardId>,
}

impl Board {
    pub fn destination_id(branch: &str) -> BoardId {
        format!("dest:{branch}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardStage {
    Planning,
    WorkInProgress,
    Merged,
}

impl CardStage {
    pub fn of(kind: &BoardKind) -> CardStage {
        match kind {
            BoardKind::Planning => CardStage::Planning,
            BoardKind::WorkInProgress => CardStage::WorkInProgress,
            BoardKind::Destination { .. } => CardStage::Merged,
        }
    }
}

/// What every board view needs about a card. The story, plan and timeline are read only
/// when the card is opened (PLAN.md, section 2: load lazily).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardMeta {
    /// Always the local id: `TT-XXXXXX` (or `NV-XXXXXX` with the VivaOS adapter).
    pub id: CardId,
    pub title: String,
    pub stage: CardStage,
    pub home_board: BoardId,
    pub created_at: u64,
    pub updated_at: u64,
    /// Older ids that still count as this card's (PLAN.md, Step 8).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub aliases: Vec<CardId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimelineEvent {
    pub at: u64,
    pub kind: String,
    pub detail: String,
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A new local task id, `TT-` and six hex digits.
pub fn new_task_id() -> CardId {
    let hex = uuid::Uuid::new_v4().simple().to_string();
    format!("TT-{}", hex[..6].to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_look_right() {
        let id = new_task_id();
        assert_eq!(id.len(), 9);
        assert!(id.starts_with("TT-"));
        assert!(id[3..].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_lowercase()));
    }

    #[test]
    fn boards_serialize_flat() {
        let b = Board {
            id: "dest:financfy-dev".into(),
            name: "financfy-dev".into(),
            kind: BoardKind::Destination { branch: "financfy-dev".into(), stage: Stage::Dev },
            card_ids: vec![],
        };
        let json = serde_json::to_string(&b).unwrap();
        assert!(json.contains(r#""kind":"destination""#) && json.contains(r#""stage":"dev""#));
        assert_eq!(serde_json::from_str::<Board>(&json).unwrap(), b);
    }
}

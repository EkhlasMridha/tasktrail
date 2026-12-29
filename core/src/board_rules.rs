//! A board's own restrictions (PLAN-47). They are checked beside the agent's rules, never
//! merged with them: a step runs only when both allow it, so a board can only restrict.

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::model::{AgentRole, Board, BoardKind};
use crate::permissions::{Permissions, ShellLevel, WriteLevel};
use crate::rules::{self, Block, Places, RoleRules, RulesFile};

/// The agent whose step a board of this kind is: "only its plan" and "only its review"
/// mean that step's, whoever works there.
fn step_role(kind: &BoardKind, agent: AgentRole) -> AgentRole {
    match kind {
        BoardKind::Planning => AgentRole::Planner,
        BoardKind::Review => AgentRole::Reviewer,
        _ => agent,
    }
}

/// What a board starts with: Planning and Review hold any agent as the Planner and the
/// Reviewer are held by default, as far as their rules still say so. A choice the user
/// widened for that agent is left out, so nothing they allowed is taken back.
pub fn starting(kind: &BoardKind, global: &RulesFile, project: Option<&RulesFile>) -> RoleRules {
    let role = match kind {
        BoardKind::Planning => AgentRole::Planner,
        BoardKind::Review => AgentRole::Reviewer,
        _ => return RoleRules::default(),
    };
    let now = rules::merge(global, project, role);
    let mut out = RoleRules::default();
    if now.access.as_ref().is_some_and(|a| a.mode != crate::access::Mode::Choices) {
        return out;
    }
    let shell = if role == AgentRole::Planner { ShellLevel::Read } else { ShellLevel::Test };
    let held = now.permissions.resolve();
    out.permissions = Permissions {
        write: (held.write == WriteLevel::Notes).then_some(WriteLevel::Notes),
        shell: (held.shell as u8 <= shell as u8).then_some(shell),
        git: (held.git == crate::permissions::GitLevel::Read).then_some(crate::permissions::GitLevel::Read),
        ..Default::default()
    };
    out
}

/// The board's restrictions as they are set, or what it starts with.
pub fn of(board: &Board, global: &RulesFile, project: Option<&RulesFile>) -> RoleRules {
    board.setup.rules.as_deref().cloned().unwrap_or_else(|| starting(&board.kind, global, project))
}

/// Why this board refuses the tool call; `None`: it has no objection.
pub fn check(board: &Board, global: &RulesFile, project: Option<&RulesFile>, agent: AgentRole, places: &Places, cwd: &str, payload: &Value) -> Option<Block> {
    let set = of(board, global, project);
    let cards = set.cards.clone();
    let role = step_role(&board.kind, agent);
    let rules = rules::with_permissions(set, role, &[]);
    let block = rules::check_restrictions(&rules, &cards, role, places, cwd, payload)?;
    Some(Block { column: Some(board.name.clone()), ..block })
}

/// The board with this id as `boards.json` has it now.
pub fn read_board(boards: &Path, id: &str) -> Result<Board> {
    #[derive(serde::Deserialize)]
    struct File {
        boards: Vec<Board>,
    }
    let bytes = std::fs::read(boards).with_context(|| format!("reading {}", boards.display()))?;
    let file: File = serde_json::from_slice(&bytes).with_context(|| format!("reading {}", boards.display()))?;
    file.boards.into_iter().find(|b| b.id == id).with_context(|| format!("no column {id} in {}", boards.display()))
}

/// Why these can't be a board's rules: a board has no job or moves of its own.
pub fn problem(rules: &RoleRules) -> Option<String> {
    if !rules.job.trim().is_empty() {
        return Some("a column has no job instructions: they belong to the agent's rules".into());
    }
    if rules.moves.is_some() {
        return Some("a column has no moves of its own here: they belong to the agent's rules".into());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProjectMeta;
    use crate::permissions::GitLevel;
    use crate::project::ProjectState;
    use serde_json::json;

    fn board(id: &str) -> Board {
        let meta: ProjectMeta = serde_json::from_value(json!({"id": "p", "name": "p", "repo_path": "/r", "created_at": 0})).unwrap();
        ProjectState::new(meta).board(id).unwrap().clone()
    }

    fn places() -> Places {
        Places { worktree: "/ws/task".into(), repo: "/ws/repo".into(), card: "/data/cards/TT-1".into(), temp: "/tmp".into(), home: "/home/u".into(), ..Default::default() }
    }

    fn stopped(board: &Board, global: &RulesFile, call: &str) -> Option<Block> {
        check(board, global, None, AgentRole::Worker, &places(), "/ws/task", &rules::test_payload(call))
    }

    #[test]
    fn planning_holds_another_agent_as_the_planner_is_held() {
        let global = RulesFile::defaults();
        let planning = board("planning");
        assert!(stopped(&planning, &global, "git log").is_none());
        let block = stopped(&planning, &global, "git commit -m x").expect("read-only git here");
        assert!(block.reason(AgentRole::Worker).contains("the Planning column's rule"), "{}", block.reason(AgentRole::Worker));
        assert!(stopped(&board("wip"), &global, "git commit -m x").is_none(), "other columns start with none");
    }

    #[test]
    fn a_widened_planner_is_not_narrowed_again() {
        let mut global = RulesFile::defaults();
        global.planner.permissions.git = Some(GitLevel::Commit);
        assert!(stopped(&board("planning"), &global, "git commit -m x").is_none());
    }

    #[test]
    fn what_the_user_set_replaces_what_the_board_starts_with() {
        let global = RulesFile::defaults();
        let mut planning = board("planning");
        planning.setup.rules = Some(Box::default());
        assert!(stopped(&planning, &global, "git commit -m x").is_none(), "removed");
        let mut wip = board("wip");
        let mut set = RoleRules::default();
        set.permissions.git = Some(GitLevel::Read);
        set.cards.create = Some(crate::cardwork::Answer::No);
        wip.setup.rules = Some(Box::new(set));
        assert!(stopped(&wip, &global, "git commit -m x").is_some());
        assert!(stopped(&wip, &global, "tasktrail task add x").is_some());
        assert!(stopped(&wip, &global, "tasktrail task list").is_none());
    }
}

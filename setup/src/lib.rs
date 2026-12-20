//! Workspaces (PLAN.md, Steps 2, 4, 9–11): a task's branch and worktree, made by the
//! project's setup provider; the builtin engine's env files and per-branch ports; the dev
//! server; TaskTrail's commit-tag hook. No UI code.

pub mod backup;
pub mod cleanup;
pub mod commit_hook;
pub mod delete;
pub mod deps;
pub mod dev;
pub mod envfiles;
pub mod git;
pub mod holders;
pub mod merge;
pub mod mother;
pub mod ports;
pub mod remove_tree;
pub mod repo_lane;
pub mod snapshot;
pub mod workspace;

pub use workspace::{branch_list, refresh, start, Choice, Ctx};

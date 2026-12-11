//! Merge conflict resolver logic, copied from prdigger (`518d569`) and changed for
//! TaskTrail (PLAN.md, Step 6): the merge is the task branch into a destination branch in
//! the merge worktree `setup::merge` made; finishing writes and stages the files and the
//! daemon commits with hooks. No UI types: the front ends draw [`view::Resolver`].

pub mod claude;
pub mod conflict;
pub mod highlight;
pub mod view;

pub use conflict::{CFile, Choice, MergeProgress, Session};
pub use view::{Pane, Resolver};

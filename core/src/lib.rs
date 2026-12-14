//! Projects, boards, cards, storage. No UI code, no adapters (PLAN.md, section 3).

pub mod groups;
pub mod model;
pub mod naming;
pub mod paths;
pub mod proc;
pub mod profiles;
pub mod project;
pub mod repo;
pub mod settings;
pub mod store;

/// TaskTrail's version and which build this is: `0.1.0 (build 3f2a9c1, 2026-12-14 10:32)`.
/// The installer stamps the build (`TASKTRAIL_BUILD`: the git commit, whether it had local
/// changes, when it was built); a plain `cargo build` is a "dev build".
pub fn version() -> String {
    format!("{} ({})", env!("CARGO_PKG_VERSION"), option_env!("TASKTRAIL_BUILD").unwrap_or("dev build"))
}

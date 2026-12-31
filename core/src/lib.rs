//! Projects, boards, cards, storage. No UI code, no adapters (PLAN.md, section 3).

pub mod access;
pub mod agent_cli;
pub mod agent_files;
pub mod archive;
pub mod browser;
pub mod capabilities;
pub mod channel;
pub mod commands;
pub mod context;
pub mod findings;
pub mod groups;
pub mod jobs;
pub mod leftovers;
pub mod metrics;
pub mod model;
pub mod naming;
pub mod paths;
pub mod permissions;
pub mod proc;
pub mod project;
pub mod prompt;
pub mod repo;
pub mod cardwork;
pub mod commit_code;
pub mod readymade;
pub mod review;
pub mod rules;
pub mod tasktime;
pub mod team;
pub mod transcript;
pub mod urls;
pub mod usage;
pub mod settings;
pub mod share;
pub mod timer;
pub mod volume;
pub mod store;
pub mod writer;

/// TaskTrail's version number: `0.1.<commits>`, which the installer works out from git
/// (`TASKTRAIL_VERSION`), so it goes up with every install of newer code. A plain
/// `cargo build` has Cargo.toml's version.
pub fn version_number() -> &'static str {
    option_env!("TASKTRAIL_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// The version and which build this is: `0.1.21 (build 3f2a9c1, 2026-12-14 10:32)`. The
/// installer stamps the build (`TASKTRAIL_BUILD`: the git commit, whether it had local
/// changes, when it was built); a plain `cargo build` is a "dev build".
pub fn version() -> String {
    format!("{} ({})", version_number(), option_env!("TASKTRAIL_BUILD").unwrap_or("dev build"))
}

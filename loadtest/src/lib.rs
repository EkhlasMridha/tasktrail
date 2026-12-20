//! The TaskTrail load test kit (PLAN-33). Nothing here ships in the installer.
//!
//! - [`seed`]: the mock board and the fixture repo;
//! - the fake agent CLI (`src/bin/tasktrail-fake-agent.rs`);
//! - [`world`]: the isolation of a run (data folder, pipe, Claude config, repo);
//! - [`term`], [`sample`], [`watch`]: the terminal driver, the process sampler and the
//!   connection that follows the queue;
//! - [`scenarios`] and [`report`]: S0 to S6, the pass marks, `report.md` and `compare`;
//! - [`progress`]: the lines a run prints while it runs.

pub mod progress;
pub mod report;
pub mod rng;
pub mod sample;
pub mod scenarios;
pub mod seed;
pub mod stats;
pub mod term;
pub mod watch;
pub mod world;

use std::path::Path;

/// Bytes and files under a folder.
pub fn du(dir: &Path) -> (u64, u64) {
    let mut bytes = 0;
    let mut files = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                stack.push(e.path());
            } else if t.is_file() {
                files += 1;
                bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    (bytes, files)
}

pub fn now_ms() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

//! The scenarios (PLAN-33, 33.3.4) and the pass marks they check (33.3.5).
//!
//! - S0 the baseline (10 cards, nothing running), S1 the board at each size;
//! - S2 50 tasks at 10 at once, S3 100 tasks one at a time, S4 everything together
//!   ([`queue`]);
//! - S5 a restart in the middle ([`restart`]); S6 the stress run ([`stress`]).

pub mod board;
pub mod queue;
pub mod restart;
pub mod rig;
pub mod stress;

use std::path::PathBuf;

use anyhow::Result;

use crate::report::{Check, Summary, Verdict};
use crate::seed::{self, SeedOpts};
use crate::world::{Bins, World};

#[derive(Clone, Debug)]
pub struct Opts {
    pub scenario: String,
    /// Where each run's world is made.
    pub worlds: PathBuf,
    /// Where results go.
    pub results: PathBuf,
    pub cards: usize,
    /// S1's growth curve.
    pub sizes: Vec<usize>,
    pub tasks: usize,
    /// Agents at once.
    pub limit: u32,
    pub profile: String,
    pub rss_mb: usize,
    pub fail_rate: f64,
    pub repeat: usize,
    pub idle_secs: u64,
    /// j/k presses in S1's scripted session.
    pub keys: usize,
    /// Cards added through the CLI in S1.
    pub adds: usize,
    pub seed: u64,
    pub deps: bool,
    pub commit_log: bool,
    /// Seconds before the run stops and keeps what it has.
    pub time_limit: u64,
    /// The fake agent's durations times this (1: as the profile says).
    pub scale: f64,
    /// S3: cards marked high halfway.
    pub high: usize,
    /// S4: tasks queued behind the first ones.
    pub extra: usize,
    /// Keep the world folder after the run.
    pub keep: bool,
    /// The user's keys while agents run (S2, S4).
    pub play: bool,
    pub bins: Bins,
}

impl Opts {
    pub fn world(&self, label: &str, cards: usize) -> World {
        let name = format!("{}-{label}-{cards}", crate::report::date_stamp().replace(':', ""));
        let mut path = self.worlds.join(&name);
        let mut n = 2;
        while path.exists() {
            path = self.worlds.join(format!("{name}-{n}"));
            n += 1;
        }
        World::new(path, self.bins.clone())
    }

    /// A fresh world with `cards` cards and at least `queue` plan-ready ones.
    pub fn seeded(&self, label: &str, cards: usize, queue: usize, max_workers: u32) -> Result<(World, seed::SeedReport)> {
        let world = self.world(label, cards);
        let plan_ready = queue.max(150.min(cards * 15 / 1000)).min(cards);
        crate::say!("Making the mock board: {cards} cards, {plan_ready} ready to approve, in {}", world.root.display());
        let report = seed::seed(&world, &SeedOpts { cards, seed: self.seed, plan_ready, deps: self.deps, max_workers, ..Default::default() })?;
        crate::say!("Seeded {} cards in {:.1} s", report.cards, report.secs);
        Ok((world, report))
    }

    pub fn done_with(&self, world: &World) {
        if self.keep {
            crate::say!("Kept the world (--keep): {}", world.root.display());
        } else {
            let freed = remove_world(world);
            crate::say!("Removed the world ({:.0} MB)", freed as f64 / 1_048_576.0);
        }
    }
}

/// Removes a run's world (its worktrees too); the bytes it held.
pub fn remove_world(world: &World) -> u64 {
    if world.daemon_answers() {
        world.stop_daemon();
    }
    let (bytes, _) = crate::du(&world.root);
    let _ = std::fs::remove_dir_all(&world.root);
    bytes
}

/// Combines repeated runs: each number is the middle run's, with the spread.
pub fn combine(mut runs: Vec<Summary>) -> Summary {
    if runs.len() <= 1 {
        return runs.pop().unwrap_or_default();
    }
    let mut out = runs[runs.len() / 2].clone();
    out.repeats = runs.len();
    out.secs = runs.iter().map(|r| r.secs).sum();
    for c in &mut out.checks {
        let vals: Vec<f64> = runs.iter().filter_map(|r| r.checks.iter().find(|x| x.key == c.key).and_then(|x| x.value)).collect();
        if vals.len() > 1 {
            c.value = crate::stats::median(&vals);
            c.spread = Some((crate::stats::min(&vals).unwrap(), crate::stats::max(&vals).unwrap()));
            c.verdict = rejudge(c);
        }
    }
    out
}

fn rejudge(c: &Check) -> Verdict {
    let Some(v) = c.value else { return Verdict::Recorded };
    let num = |s: &str| s.split_whitespace().next().and_then(|n| n.parse::<f64>().ok());
    if let Some(rest) = c.mark.strip_prefix("under ") {
        if let Some(l) = num(rest) {
            return if v < l { Verdict::Pass } else { Verdict::Fail };
        }
    }
    if let Some(rest) = c.mark.strip_prefix("at least ") {
        if let Some(l) = num(rest) {
            return if v >= l { Verdict::Pass } else { Verdict::Fail };
        }
    }
    if c.mark == "yes" {
        return if v >= 0.5 { Verdict::Pass } else { Verdict::Fail };
    }
    c.verdict.clone()
}

/// Runs a scenario (with its repeats) and writes its results; the result folders.
pub fn run(opts: &Opts) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(&opts.results)?;
    std::fs::create_dir_all(&opts.worlds)?;
    match opts.scenario.as_str() {
        "s0" => board::s0(opts),
        "s1" => board::s1(opts),
        "s2" => queue::s2(opts),
        "s3" | "s3-high" => queue::s3(opts),
        "s4" => queue::s4(opts),
        "s5" => restart::s5(opts),
        "s6" => stress::s6(opts),
        other => anyhow::bail!("no scenario {other}: s0 to s6 (or s3-high)"),
    }
}

/// The run's commit, short.
pub fn commit() -> String {
    std::process::Command::new("git").args(["rev-parse", "--short", "HEAD"]).current_dir(env!("CARGO_MANIFEST_DIR")).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "nocommit".into())
}

/// The settings a world runs with, for `machine.json`.
pub fn settings_of(world: &World) -> serde_json::Value {
    let store = tasktrail_core::store::Store::new(world.data());
    let g = store.global_settings();
    serde_json::json!({
        "max_workers": g.agents.max_workers,
        "resume_after_restart": g.agents.resume_after_restart,
        "git_fetch_minutes": g.git.fetch_minutes,
    })
}

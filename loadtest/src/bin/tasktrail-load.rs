//! `tasktrail-load`: makes the mock data, runs a scenario, samples the processes, writes
//! the results and compares runs (PLAN-33). Every run is isolated: its own data folder,
//! pipe, Claude config folder and fixture git repo, so the real TaskTrail, its boards and
//! Claude's settings are never touched.

use std::path::PathBuf;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use tasktrail_loadtest::scenarios::{self, Opts};
use tasktrail_loadtest::seed::{self, SeedOpts};
use tasktrail_loadtest::world::{Bins, World};
use tasktrail_loadtest::{report, say, scenarios::remove_world};

#[derive(Parser)]
#[command(name = "tasktrail-load", version, about = "TaskTrail's load test kit (PLAN-33)")]
struct Cli {
    /// Where TaskTrail's programs and the fake agent are (default: next to this program).
    #[arg(long, global = true)]
    bin_dir: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Make a world: the fixture repo and a board of N cards, to open by hand.
    Seed {
        /// The world's folder (default: a new one under the default parent).
        #[arg(long)]
        dir: Option<PathBuf>,
        #[arg(long, default_value_t = 10_000)]
        cards: usize,
        #[arg(long, default_value_t = 150)]
        plan_ready: usize,
        #[arg(long, default_value_t = 33)]
        seed: u64,
        /// Add a package.json with a few hundred packages (pick 4).
        #[arg(long)]
        deps: bool,
        #[arg(long, default_value_t = 10)]
        limit: u32,
    },
    /// Run a scenario: s0 baseline, s1 board, s2 50 at 10, s3 100 one at a time, s4
    /// everything, s5 restart, s6 stress.
    Run {
        scenario: String,
        /// Where results go (default: loadtest/results-local, next to the kept ones).
        #[arg(long)]
        results: Option<PathBuf>,
        /// Where worlds are made (default: %LOCALAPPDATA%\TaskTrail-load or ~/.local/share/tasktrail-load).
        #[arg(long)]
        worlds: Option<PathBuf>,
        #[arg(long, default_value_t = 10_000)]
        cards: usize,
        /// S1: board sizes, comma separated (default 10,1000,2500,5000,10000).
        #[arg(long, value_delimiter = ',')]
        sizes: Vec<usize>,
        /// Tasks approved (S2: 50, S3: 100, S4: 50, S5: 50, S6: 300).
        #[arg(long)]
        tasks: Option<usize>,
        /// Agents at once (S3 always 1).
        #[arg(long, default_value_t = 10)]
        limit: u32,
        /// The fake agent's run times: quick, normal or burst (default per scenario).
        #[arg(long)]
        profile: Option<String>,
        /// Memory each fake agent holds, MB (default: 300 for S2 and S4, else 0).
        #[arg(long)]
        rss_mb: Option<usize>,
        /// S2: also a second pass with this share of crashes, hangs and usage limits each.
        #[arg(long, default_value_t = 0.0)]
        fail_rate: f64,
        /// Runs of the scenario; the report uses the middle one (PLAN-33: 3).
        #[arg(long, default_value_t = 3)]
        repeat: usize,
        /// Seconds of each idle wait in S0 and S1 (PLAN-33: 600).
        #[arg(long, default_value_t = 600)]
        idle_secs: u64,
        /// S1: j/k presses in the scripted session.
        #[arg(long, default_value_t = 200)]
        keys: usize,
        /// S1: cards added through the CLI.
        #[arg(long, default_value_t = 200)]
        adds: usize,
        #[arg(long, default_value_t = 33)]
        seed: u64,
        #[arg(long)]
        deps: bool,
        /// Commit & log on (pick 5: off by default).
        #[arg(long)]
        commit_log: bool,
        /// Seconds before the run stops and keeps what it has (default per scenario).
        #[arg(long)]
        time_limit: Option<u64>,
        /// The fake agent's durations times this (0.5: twice as fast).
        #[arg(long, default_value_t = 1.0)]
        scale: f64,
        /// S3: cards marked high halfway (0: only the first-come run).
        #[arg(long, default_value_t = 20)]
        high: usize,
        /// S4: tasks queued behind the first ones.
        #[arg(long, default_value_t = 100)]
        extra: usize,
        /// Keep each run's world folder (for a look afterwards).
        #[arg(long)]
        keep: bool,
        /// S2: no typing on the board while it runs.
        #[arg(long)]
        no_play: bool,
    },
    /// Two runs side by side; numbers more than 10% worse are flagged.
    Compare {
        run: PathBuf,
        #[arg(long)]
        against: PathBuf,
    },
    /// Remove a world folder (and its worktrees); says how much it freed.
    Clean { dir: PathBuf },
    /// The growth curve from S1 runs at several sizes (their result folders).
    Growth {
        runs: Vec<PathBuf>,
        #[arg(long)]
        results: Option<PathBuf>,
    },
    /// Exits with an error when any of the named checks failed in these runs (for CI):
    /// a check matches when its key ends with one of `--checks` (`all_ready`, `first_come`).
    Gate {
        runs: Vec<PathBuf>,
        #[arg(long, value_delimiter = ',', required = true)]
        checks: Vec<String>,
    },
    /// Copy a run's summary (report.md, machine.json, summary.json) into the kept results.
    Keep {
        run: PathBuf,
        /// The kept results folder (default: loadtest/results in the repo).
        #[arg(long)]
        to: Option<PathBuf>,
    },
}

fn repo_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn main() -> Result<()> {
    tasktrail_loadtest::progress::begin();
    let cli = Cli::parse();
    let bins = cli.bin_dir.clone().map(|dir| Bins { dir }).unwrap_or_else(Bins::next_to_me);
    match cli.cmd {
        Cmd::Seed { dir, cards, plan_ready, seed, deps, limit } => {
            let dir = dir.unwrap_or_else(|| World::default_parent().join(format!("{}-seed-{cards}", report::date_stamp())));
            let world = World::new(dir, bins);
            let r = seed::seed(&world, &SeedOpts { cards, seed, plan_ready: plan_ready.min(cards), deps, max_workers: limit, ..Default::default() })?;
            println!("Seeded {} cards in {:.1} s at {}", r.cards, r.secs, world.root.display());
            println!("Boards: {:?}", r.per_board);
            println!("Data folder: {:.1} MB in {} files", r.data_bytes as f64 / 1_048_576.0, r.data_files);
            println!("\nTo open it by hand (its own daemon, never your real one):");
            for (k, v) in world.env() {
                if cfg!(windows) {
                    println!("  $env:{k} = \"{v}\"");
                } else {
                    println!("  export {k}='{v}'");
                }
            }
            println!("  cd {}\n  tasktrail", world.repo().display());
            Ok(())
        }
        Cmd::Run { scenario, results, worlds, cards, sizes, tasks, limit, profile, rss_mb, fail_rate, repeat, idle_secs, keys, adds, seed, deps, commit_log, time_limit, scale, high, extra, keep, no_play } => {
            bins.check()?;
            let sc = scenario.to_lowercase();
            // `s3-high` is S3's second pass alone, with S3's defaults.
            let kind = if sc == "s3-high" { "s3" } else { sc.as_str() };
            let default_tasks = match kind {
                "s3" => 100,
                "s6" => 300,
                _ => 50,
            };
            let default_profile = match kind {
                "s3" => "quick",
                "s6" => "burst",
                _ => "normal",
            };
            let default_limit = match kind {
                "s2" => 90 * 60,
                "s3" => 3 * 3600,
                "s4" => 2 * 3600,
                "s6" => 2 * 3600,
                _ => 3600,
            };
            let sizes = if sc == "s1" && sizes.is_empty() { vec![10, 1000, 2500, 5000, 10_000] } else { sizes };
            if !(0.0..=0.3).contains(&fail_rate) {
                bail!("--fail-rate is a share per failure kind, 0 to 0.3");
            }
            let opts = Opts {
                scenario: sc.clone(),
                worlds: worlds.unwrap_or_else(World::default_parent),
                results: results.unwrap_or_else(|| repo_dir().join("results-local")),
                cards,
                sizes,
                tasks: tasks.unwrap_or(default_tasks),
                limit,
                profile: profile.unwrap_or_else(|| default_profile.into()),
                rss_mb: rss_mb.unwrap_or(if sc == "s2" || sc == "s4" { 300 } else { 0 }),
                fail_rate,
                repeat,
                idle_secs,
                keys,
                adds,
                seed,
                deps,
                commit_log,
                time_limit: time_limit.unwrap_or(default_limit),
                scale,
                high,
                extra,
                keep,
                play: !no_play,
                bins,
            };
            say!(
                "Load test {}: {} run(s), results in {}, worlds in {}",
                sc.to_uppercase(),
                opts.repeat.max(1),
                opts.results.display(),
                opts.worlds.display()
            );
            say!("Progress shows here; the TUI it drives runs in a hidden terminal of its own, so it isn't shown.");
            let dirs = scenarios::run(&opts)?;
            say!("All done. Report(s):");
            for dir in dirs {
                println!("{}", dir.join("report.md").display());
            }
            Ok(())
        }
        Cmd::Compare { run, against } => {
            let now = report::read(&run)?;
            let before = report::read(&against)?;
            let text = report::compare(&now, &before);
            print!("{text}");
            std::fs::write(run.join(format!("compare-{}.md", against.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())), text)?;
            Ok(())
        }
        Cmd::Clean { dir } => {
            if !dir.join("seed.json").exists() {
                bail!("{} isn't a load-test world (no seed.json): not removed", dir.display());
            }
            let freed = remove_world(&World::new(dir.clone(), bins));
            println!("Removed {} ({:.1} MB freed).", dir.display(), freed as f64 / 1_048_576.0);
            Ok(())
        }
        Cmd::Growth { runs, results } => {
            let mut by_size = Vec::new();
            for r in &runs {
                let s = report::read(r)?;
                by_size.push((s.cards, s));
            }
            let dir = tasktrail_loadtest::scenarios::board::growth(&results.unwrap_or_else(|| repo_dir().join("results-local")), &by_size)?;
            println!("{}", dir.join("report.md").display());
            Ok(())
        }
        Cmd::Gate { runs, checks } => {
            let mut failed = Vec::new();
            let mut seen = 0;
            for run in &runs {
                let s = report::read(run)?;
                for c in s.checks.iter().filter(|c| checks.iter().any(|k| c.key.ends_with(k.as_str()))) {
                    seen += 1;
                    if c.verdict == report::Verdict::Fail {
                        failed.push(format!("{}: {} ({})", s.scenario, c.what, c.note));
                    }
                }
            }
            if seen == 0 {
                bail!("none of the checks {checks:?} are in these runs");
            }
            if !failed.is_empty() {
                bail!("{} check(s) failed:\n  {}", failed.len(), failed.join("\n  "));
            }
            println!("{seen} check(s) passed.");
            Ok(())
        }
        Cmd::Keep { run, to } => {
            let s = report::read(&run)?;
            let to = to.unwrap_or_else(|| repo_dir().join("results")).join(run.file_name().unwrap_or_default());
            std::fs::create_dir_all(&to)?;
            for f in ["report.md", "machine.json", "summary.json"] {
                if run.join(f).exists() {
                    std::fs::copy(run.join(f), to.join(f))?;
                }
            }
            println!("Kept {} ({}) in {}", s.scenario, s.started, to.display());
            Ok(())
        }
    }
}

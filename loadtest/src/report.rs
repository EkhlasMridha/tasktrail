//! What a run writes (PLAN-33, 33.3.7): `machine.json`, the CSVs, `summary.json` (the
//! numbers `compare` reads) and `report.md` (every pass mark with its number and PASS or
//! FAIL, the spread over the repeats, and four small charts drawn as text).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub enum Verdict {
    Pass,
    Fail,
    /// Recorded, with no mark (or no number to judge).
    Recorded,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Check {
    /// Stable key, for `compare`: `s1.key_p95_ms`.
    pub key: String,
    pub what: String,
    pub value: Option<f64>,
    pub unit: String,
    /// The pass mark as written in PLAN-33 33.3.5 (empty: recorded only).
    pub mark: String,
    pub verdict: Verdict,
    /// Spread over the repeats: (lowest, highest).
    #[serde(default)]
    pub spread: Option<(f64, f64)>,
    /// Lower is better (for `compare`'s "10% worse").
    #[serde(default = "yes")]
    pub lower_is_better: bool,
    #[serde(default)]
    pub note: String,
}

fn yes() -> bool {
    true
}

impl Check {
    pub fn under(key: &str, what: &str, value: Option<f64>, unit: &str, limit: f64) -> Check {
        let verdict = match value {
            Some(v) if v < limit => Verdict::Pass,
            Some(_) => Verdict::Fail,
            None => Verdict::Recorded,
        };
        Check { key: key.into(), what: what.into(), value, unit: unit.into(), mark: format!("under {} {unit}", fmt(limit)), verdict, spread: None, lower_is_better: true, note: String::new() }
    }

    /// Passes at or below `limit` (a count that must stay 0, builds that may be 1).
    pub fn at_most(key: &str, what: &str, value: Option<f64>, unit: &str, limit: f64) -> Check {
        let verdict = match value {
            Some(v) if v <= limit => Verdict::Pass,
            Some(_) => Verdict::Fail,
            None => Verdict::Recorded,
        };
        Check { key: key.into(), what: what.into(), value, unit: unit.into(), mark: format!("at most {} {unit}", fmt(limit)).trim_end().to_string(), verdict, spread: None, lower_is_better: true, note: String::new() }
    }

    pub fn at_least(key: &str, what: &str, value: Option<f64>, unit: &str, limit: f64) -> Check {
        let verdict = match value {
            Some(v) if v >= limit => Verdict::Pass,
            Some(_) => Verdict::Fail,
            None => Verdict::Recorded,
        };
        Check { key: key.into(), what: what.into(), value, unit: unit.into(), mark: format!("at least {} {unit}", fmt(limit)), verdict, spread: None, lower_is_better: false, note: String::new() }
    }

    pub fn record(key: &str, what: &str, value: Option<f64>, unit: &str) -> Check {
        Check { key: key.into(), what: what.into(), value, unit: unit.into(), mark: String::new(), verdict: Verdict::Recorded, spread: None, lower_is_better: true, note: String::new() }
    }

    pub fn yes_no(key: &str, what: &str, ok: bool, note: &str) -> Check {
        Check {
            key: key.into(),
            what: what.into(),
            value: Some(if ok { 1.0 } else { 0.0 }),
            unit: String::new(),
            mark: "yes".into(),
            verdict: if ok { Verdict::Pass } else { Verdict::Fail },
            spread: None,
            lower_is_better: false,
            note: note.into(),
        }
    }

    pub fn note(mut self, note: impl Into<String>) -> Check {
        self.note = note.into();
        self
    }

    pub fn higher_is_better(mut self) -> Check {
        self.lower_is_better = false;
        self
    }
}

pub fn fmt(v: f64) -> String {
    if v.abs() >= 100.0 {
        format!("{v:.0}")
    } else if v.abs() >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Summary {
    pub scenario: String,
    pub title: String,
    pub cards: usize,
    pub commit: String,
    pub machine: Machine,
    pub started: String,
    pub secs: f64,
    pub repeats: usize,
    pub checks: Vec<Check>,
    /// Charts drawn as text, by name.
    pub charts: BTreeMap<String, String>,
    pub notes: Vec<String>,
    pub timed_out: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Machine {
    pub os: String,
    pub cpu: String,
    pub cores: u32,
    pub ram_gb: f64,
    pub kernel: String,
    pub tasktrail_version: String,
    pub commit: String,
    pub build: String,
    pub settings: serde_json::Value,
    pub seed: u64,
    pub busy_before: String,
    pub defender_scans_data: String,
    pub disk: String,
}

impl Machine {
    pub fn read(seed: u64, settings: serde_json::Value) -> Machine {
        let m = crate::sample::machine();
        let cpu = if cfg!(windows) {
            std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default()
        } else {
            std::fs::read_to_string("/proc/cpuinfo").ok().and_then(|s| s.lines().find(|l| l.starts_with("model name")).map(|l| l.split(':').nth(1).unwrap_or_default().trim().to_string())).unwrap_or_default()
        };
        let kernel = if cfg!(windows) {
            std::process::Command::new("cmd").args(["/c", "ver"]).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default()
        } else {
            std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_string()).unwrap_or_default()
        };
        let commit = std::process::Command::new("git").args(["rev-parse", "--short", "HEAD"]).current_dir(env!("CARGO_MANIFEST_DIR")).output().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
        let busy = {
            let a = crate::sample::machine();
            std::thread::sleep(std::time::Duration::from_millis(500));
            let b = crate::sample::machine();
            let pct = (b.busy_secs - a.busy_secs) / 0.5 / b.cores.max(1) as f64 * 100.0;
            format!("CPU {pct:.0}% busy, {:.1} GB of {:.1} GB free", b.free_mem as f64 / 1e9, b.total_mem as f64 / 1e9)
        };
        Machine {
            os: std::env::consts::OS.into(),
            cpu,
            cores: m.cores,
            ram_gb: m.total_mem as f64 / (1024.0 * 1024.0 * 1024.0),
            kernel,
            tasktrail_version: tasktrail_core::version().to_string(),
            commit,
            build: if cfg!(debug_assertions) { "debug".into() } else { "release".into() },
            settings,
            seed,
            busy_before: busy,
            defender_scans_data: if cfg!(windows) { "unknown: check Windows Security → Exclusions for the run folder".into() } else { "n/a".into() },
            disk: String::new(),
        }
    }
}

/// Where a run's results go: `results/<date>-<scenario>-<cards>-<commit>/`.
pub fn run_dir(parent: &Path, scenario: &str, cards: usize, commit: &str) -> std::path::PathBuf {
    let date = date_stamp();
    let mut dir = parent.join(format!("{date}-{scenario}-{cards}-{commit}"));
    let mut n = 2;
    while dir.exists() {
        dir = parent.join(format!("{date}-{scenario}-{cards}-{commit}-{n}"));
        n += 1;
    }
    dir
}

/// `2026-12-19T1030` in UTC, from the clock alone.
pub fn date_stamp() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}T{:02}{:02}", rem / 3600, rem % 3600 / 60)
}

pub fn write(dir: &Path, s: &Summary) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("summary.json"), serde_json::to_string_pretty(s)?)?;
    std::fs::write(dir.join("machine.json"), serde_json::to_string_pretty(&s.machine)?)?;
    std::fs::write(dir.join("report.md"), markdown(s))?;
    say_result(dir, s);
    Ok(())
}

/// The run's result on the terminal: the counts, each FAIL, and where the report is.
fn say_result(dir: &Path, s: &Summary) {
    let (pass, fail) = (s.checks.iter().filter(|c| c.verdict == Verdict::Pass).count(), s.checks.iter().filter(|c| c.verdict == Verdict::Fail).count());
    // The growth curve is drawn from earlier runs: it took no time of its own.
    let took = if s.scenario.ends_with("growth") { String::new() } else { format!(" in {}", crate::progress::clock(std::time::Duration::from_secs_f64(s.secs.max(0.0)))) };
    crate::say!(
        "{} finished{took}{}: {pass} pass, {fail} fail, {} recorded",
        s.scenario.to_uppercase(),
        if s.timed_out { " (timed out)" } else { "" },
        s.checks.len() - pass - fail
    );
    for c in s.checks.iter().filter(|c| c.verdict == Verdict::Fail) {
        let value = c.value.map(|v| format!("{} {}", fmt(v), c.unit)).unwrap_or_else(|| "no number".into());
        crate::say!("  FAIL {}: {} (mark: {})", c.what, value.trim_end(), c.mark);
    }
    crate::say!("Report: {}", dir.join("report.md").display());
}

pub fn read(dir: &Path) -> Result<Summary> {
    let raw = std::fs::read_to_string(dir.join("summary.json")).with_context(|| format!("no summary.json in {}", dir.display()))?;
    Ok(serde_json::from_str(&raw)?)
}

fn verdict(c: &Check) -> &'static str {
    match c.verdict {
        Verdict::Pass => "PASS",
        Verdict::Fail => "FAIL",
        Verdict::Recorded => "recorded",
    }
}

pub fn markdown(s: &Summary) -> String {
    let mut o = String::new();
    let _ = writeln!(o, "# {}: {}\n", s.scenario.to_uppercase(), s.title);
    let _ = writeln!(
        o,
        "{} cards · commit {} · {} · {} {} cores, {:.1} GB · {} build · {} run(s) · {:.0} s{}\n",
        s.cards,
        s.commit,
        s.started,
        s.machine.os,
        s.machine.cores,
        s.machine.ram_gb,
        s.machine.build,
        s.repeats,
        s.secs,
        if s.timed_out { " · **TIMED OUT**" } else { "" }
    );
    if s.machine.os != "windows" {
        let _ = writeln!(o, "> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).\n");
    }
    let (pass, fail) = (s.checks.iter().filter(|c| c.verdict == Verdict::Pass).count(), s.checks.iter().filter(|c| c.verdict == Verdict::Fail).count());
    let _ = writeln!(o, "**{pass} pass, {fail} fail**, {} recorded.\n", s.checks.len() - pass - fail);
    let _ = writeln!(o, "| What | Number | Pass mark | Result | Spread | Note |\n|---|---|---|---|---|---|");
    for c in &s.checks {
        let v = c.value.map(|v| if c.unit.is_empty() && c.mark == "yes" { if v >= 0.5 { "yes".to_string() } else { "no".to_string() } } else { format!("{} {}", fmt(v), c.unit) }).unwrap_or_else(|| "–".into());
        let spread = c.spread.map(|(a, b)| format!("{}–{}", fmt(a), fmt(b))).unwrap_or_default();
        let _ = writeln!(o, "| {} | {} | {} | {} | {} | {} |", c.what, v.trim(), c.mark, verdict(c), spread, c.note.replace('|', "/"));
    }
    if !s.charts.is_empty() {
        let _ = writeln!(o, "\n## Over time\n\n```");
        for (name, chart) in &s.charts {
            let _ = writeln!(o, "{name:<22} {chart}");
        }
        let _ = writeln!(o, "```");
    }
    if !s.notes.is_empty() {
        let _ = writeln!(o, "\n## Notes\n");
        for n in &s.notes {
            let _ = writeln!(o, "- {n}");
        }
    }
    let _ = writeln!(o, "\nMachine: {} ({}), {}, TaskTrail {} at {}. Before the run: {}.", s.machine.cpu, s.machine.kernel, s.machine.os, s.machine.tasktrail_version, s.machine.commit, s.machine.busy_before);
    o
}

/// Two runs side by side; numbers more than 10% worse are flagged.
pub fn compare(now: &Summary, before: &Summary) -> String {
    let mut o = String::new();
    let _ = writeln!(o, "# {} compared\n\nNow: {} ({}, {}) · before: {} ({}, {})\n", now.scenario.to_uppercase(), now.started, now.commit, now.machine.os, before.started, before.commit, before.machine.os);
    if now.machine.os != before.machine.os || now.machine.cpu != before.machine.cpu {
        let _ = writeln!(o, "> The two runs are on different machines: compare with care.\n");
    }
    let _ = writeln!(o, "| What | Before | Now | Change | |\n|---|---|---|---|---|");
    let mut worse = 0;
    for c in &now.checks {
        let Some(b) = before.checks.iter().find(|b| b.key == c.key) else { continue };
        let (Some(x), Some(y)) = (b.value, c.value) else { continue };
        let change = if x.abs() > 1e-9 { (y - x) / x.abs() * 100.0 } else { 0.0 };
        let bad = if c.lower_is_better { change > 10.0 } else { change < -10.0 };
        if bad {
            worse += 1;
        }
        let _ = writeln!(o, "| {} | {} {} | {} {} | {:+.0}% | {} |", c.what, fmt(x), c.unit, fmt(y), c.unit, change, if bad { "**worse**" } else { "" });
    }
    let _ = writeln!(o, "\n{worse} number(s) more than 10% worse.");
    o
}

//! What every live scenario uses: the daemon with its timing switch, the sampler, the
//! TUI in its terminal, the harness's watch, and the readers for the logs they write.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::sample;
use crate::term::{KeyTime, Tui};
use crate::world::World;

#[derive(Clone, Debug, Default)]
pub struct Row {
    pub t: f64,
    pub who: String,
    pub pid: u32,
    pub rss: u64,
    pub private: u64,
    pub cpu: f64,
    pub handles: u64,
    pub threads: u64,
}

#[derive(Clone, Debug, Default)]
pub struct MRow {
    pub t: f64,
    pub free: u64,
    pub page: u64,
    pub busy: f64,
    pub cores: u32,
    pub agents: usize,
}

#[derive(Default)]
pub struct Samples {
    pub rows: Vec<Row>,
    pub machine: Vec<MRow>,
}

pub struct Sampler {
    pub data: Arc<Mutex<Samples>>,
    pub tui_pid: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

fn who(name: &str, pid: u32, daemon: u32, tui: u32) -> String {
    if pid == daemon {
        "daemon".into()
    } else if pid == tui {
        "tui".into()
    } else if name.starts_with("tasktrail-fake") {
        "agent".into()
    } else {
        "other".into()
    }
}

impl Sampler {
    pub fn start(world: &World, t0: Instant) -> Sampler {
        let data = Arc::new(Mutex::new(Samples::default()));
        let tui_pid = Arc::new(AtomicU32::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (d, tp, st, w) = (data.clone(), tui_pid.clone(), stop.clone(), world.clone());
        let handle = std::thread::spawn(move || {
            let mut next = Instant::now();
            while !st.load(Ordering::Relaxed) {
                let t = t0.elapsed().as_secs_f64();
                let daemon = w.daemon_pid().unwrap_or(0);
                let tui = tp.load(Ordering::Relaxed);
                let parents = sample::parents();
                let mut pids = if daemon > 0 { sample::tree(daemon, &parents) } else { vec![] };
                if tui > 0 && !pids.contains(&tui) {
                    pids.push(tui);
                }
                let mut rows = Vec::new();
                let mut agents = 0;
                for pid in pids {
                    let name = sample::name(pid);
                    let w = who(&name, pid, daemon, tui);
                    if w == "other" {
                        // `tasktrail hook`, git, the checks: too short-lived to matter here.
                        continue;
                    }
                    if w == "agent" {
                        agents += 1;
                    }
                    if let Some(s) = sample::proc(pid) {
                        rows.push(Row { t, who: w, pid, rss: s.rss, private: s.private, cpu: s.cpu_secs, handles: s.handles, threads: s.threads });
                    }
                }
                let m = sample::machine();
                let mut g = d.lock().unwrap();
                g.rows.extend(rows);
                g.machine.push(MRow { t, free: m.free_mem, page: m.page_used, busy: m.busy_secs, cores: m.cores, agents });
                drop(g);
                next += Duration::from_secs(1);
                let now = Instant::now();
                if next > now {
                    std::thread::sleep(next - now);
                } else {
                    next = now;
                }
            }
        });
        Sampler { data, tui_pid, stop, handle: Some(handle) }
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Samples {
    pub fn of(&self, who: &str, from: f64, to: f64) -> Vec<&Row> {
        self.rows.iter().filter(|r| r.who == who && r.t >= from && r.t <= to).collect()
    }

    /// Highest and average resident memory of `who`, MB.
    pub fn mem_mb(&self, who: &str, from: f64, to: f64) -> (Option<f64>, Option<f64>) {
        // Several processes of one kind (agents) sum per second.
        let mut per_t: HashMap<u64, f64> = HashMap::new();
        for r in self.of(who, from, to) {
            *per_t.entry((r.t * 10.0) as u64).or_default() += r.rss as f64 / 1_048_576.0;
        }
        let v: Vec<f64> = per_t.into_values().collect();
        (crate::stats::max(&v), crate::stats::mean(&v))
    }

    /// CPU of one process kind, % of one core: average over the window, and the highest
    /// one-second value.
    pub fn cpu_pct(&self, who: &str, from: f64, to: f64) -> (Option<f64>, Option<f64>) {
        let mut by_pid: HashMap<u32, Vec<(f64, f64)>> = HashMap::new();
        for r in self.of(who, from, to) {
            by_pid.entry(r.pid).or_default().push((r.t, r.cpu));
        }
        let mut per_sec: HashMap<u64, f64> = HashMap::new();
        let mut total = 0.0;
        for pts in by_pid.values() {
            for w in pts.windows(2) {
                let dt = w[1].0 - w[0].0;
                if dt <= 0.0 {
                    continue;
                }
                let used = (w[1].1 - w[0].1).max(0.0);
                total += used;
                *per_sec.entry(w[1].0 as u64).or_default() += used / dt * 100.0;
            }
        }
        let span = to.min(self.rows.last().map(|r| r.t).unwrap_or(to)) - from;
        let avg = (span > 0.0 && !by_pid.is_empty()).then(|| total / span * 100.0);
        (avg, crate::stats::max(&per_sec.into_values().collect::<Vec<_>>()))
    }

    pub fn last(&self, who: &str, at_or_before: f64) -> Option<&Row> {
        self.rows.iter().filter(|r| r.who == who && r.t <= at_or_before).last()
    }

    pub fn free_mem_min_gb(&self, from: f64, to: f64) -> Option<f64> {
        crate::stats::min(&self.machine.iter().filter(|m| m.t >= from && m.t <= to).map(|m| m.free as f64 / 1e9).collect::<Vec<_>>())
    }

    pub fn page_growth_mb(&self, from: f64, to: f64) -> Option<f64> {
        let v: Vec<&MRow> = self.machine.iter().filter(|m| m.t >= from && m.t <= to).collect();
        Some((v.last()?.page as f64 - v.first()?.page as f64) / 1_048_576.0)
    }

    pub fn write_csv(&self, path: &Path) -> Result<()> {
        let mut s = String::from("t,who,pid,rss_mb,private_mb,cpu_secs,handles,threads\n");
        for r in &self.rows {
            s.push_str(&format!("{:.1},{},{},{:.1},{:.1},{:.2},{},{}\n", r.t, r.who, r.pid, r.rss as f64 / 1_048_576.0, r.private as f64 / 1_048_576.0, r.cpu, r.handles, r.threads));
        }
        for m in &self.machine {
            s.push_str(&format!("{:.1},machine,0,{:.1},{:.1},{:.2},{},{}\n", m.t, m.free as f64 / 1_048_576.0, m.page as f64 / 1_048_576.0, m.busy, m.agents, m.cores));
        }
        std::fs::write(path, s)?;
        Ok(())
    }
}

/// One line of a timing log (`TASKTRAIL_METRICS`, `TASKTRAIL_FRAME_LOG`).
#[derive(Clone, Debug)]
pub struct MLine {
    pub ms: u128,
    pub kind: String,
    pub us: f64,
    pub fields: HashMap<String, String>,
}

pub fn read_metrics(path: &Path) -> Vec<MLine> {
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    raw.lines()
        .filter_map(|l| {
            let mut p = l.splitn(4, '\t');
            let ms = p.next()?.parse().ok()?;
            let kind = p.next()?.to_string();
            let us = p.next()?.parse().ok()?;
            let fields = p.next().unwrap_or_default().split(' ').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect();
            Some(MLine { ms, kind, us, fields })
        })
        .collect()
}

/// One line of the fake agents' log.
#[derive(Clone, Debug)]
pub struct FLine {
    pub ms: u128,
    pub session: String,
    pub role: String,
    pub card: String,
    pub event: String,
    pub detail: HashMap<String, String>,
    pub raw: String,
}

pub fn read_fake(path: &Path) -> Vec<FLine> {
    let raw = std::fs::read_to_string(path).unwrap_or_default();
    raw.lines()
        .filter_map(|l| {
            let p: Vec<&str> = l.splitn(6, '\t').collect();
            if p.len() < 5 {
                return None;
            }
            let detail_raw = p.get(5).copied().unwrap_or_default();
            let detail = detail_raw.split(' ').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect();
            Some(FLine { ms: p[0].parse().ok()?, session: p[1].into(), role: p[2].into(), card: p[3].into(), event: p[4].into(), detail, raw: detail_raw.into() })
        })
        .collect()
}

/// A live run: the world's daemon (with its timing log), the sampler, and maybe the TUI.
pub struct Rig {
    pub world: World,
    pub out: PathBuf,
    pub t0: Instant,
    pub t0_ms: u128,
    pub metrics: PathBuf,
    pub frames: PathBuf,
    pub daemon: Option<Child>,
    pub sampler: Sampler,
    pub tui: Option<Tui>,
    /// Extra variables for the daemon (the fake agent's profile and so on).
    pub daemon_env: Vec<(String, String)>,
    pub keys: Vec<(f64, KeyTime)>,
}

impl Rig {
    pub fn new(world: &World, out: &Path, daemon_env: Vec<(String, String)>) -> Result<Rig> {
        std::fs::create_dir_all(out)?;
        // The harness's own connection goes to this world's daemon only.
        world.enter();
        let t0 = Instant::now();
        Ok(Rig {
            world: world.clone(),
            out: out.to_path_buf(),
            t0,
            t0_ms: crate::now_ms(),
            metrics: out.join("daemon-metrics.log"),
            frames: out.join("tui-frames.log"),
            daemon: None,
            sampler: Sampler::start(world, t0),
            tui: None,
            daemon_env,
            keys: Vec::new(),
        })
    }

    pub fn at(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    /// The daemon's variables: the world's, the timing log, the scenario's.
    pub fn daemon_vars(&self) -> Vec<(String, String)> {
        let mut v = vec![("TASKTRAIL_METRICS".to_string(), self.metrics.display().to_string())];
        v.extend(self.daemon_env.iter().cloned());
        v
    }

    pub fn start_daemon(&mut self) -> Result<f64> {
        let t = Instant::now();
        crate::say!("Starting the daemon");
        self.daemon = Some(self.world.start_daemon(&self.daemon_vars())?);
        Ok(t.elapsed().as_secs_f64())
    }

    pub fn stop_daemon(&mut self) {
        if self.daemon.is_some() || self.world.daemon_answers() {
            crate::say!("Stopping the daemon");
        }
        self.world.stop_daemon();
        if let Some(mut d) = self.daemon.take() {
            let _ = d.kill();
            let _ = d.wait();
        }
    }

    /// Starts the TUI; its frame log on. With the daemon not running, the TUI starts it
    /// (a cold start), and the daemon gets the same variables through it.
    pub fn start_tui(&mut self) -> Result<()> {
        let mut extra = self.daemon_vars();
        extra.push(("TASKTRAIL_FRAME_LOG".into(), self.frames.display().to_string()));
        crate::say!("Opening the board in a hidden terminal of its own ({}x{})", crate::term::COLS, crate::term::ROWS);
        let tui = Tui::start(&self.world, &extra)?;
        self.sampler.tui_pid.store(tui.pid().unwrap_or(0), Ordering::Relaxed);
        self.tui = Some(tui);
        Ok(())
    }

    /// Waits for the board (a card id and the To do column on screen); seconds from the
    /// TUI's start.
    pub fn wait_board(&mut self, timeout: Duration) -> Result<f64> {
        let tui = self.tui.as_mut().ok_or_else(|| anyhow::anyhow!("no TUI"))?;
        tui.wait_for("To do", timeout)?;
        let secs = tui.wait_for("TT-", timeout)?.as_secs_f64();
        crate::say!("The board is on screen ({:.0} ms after start)", secs * 1000.0);
        Ok(secs)
    }

    pub fn quit_tui(&mut self) {
        if let Some(t) = self.tui.take() {
            t.quit();
        }
        self.sampler.tui_pid.store(0, Ordering::Relaxed);
    }

    pub fn key(&mut self, label: &str, bytes: &[u8]) -> Result<Option<f64>> {
        let at = self.at();
        let Some(tui) = self.tui.as_mut() else { return Ok(None) };
        let k = tui.key(label, bytes, Duration::from_millis(600))?;
        let ms = k.ms;
        self.keys.push((at, k));
        Ok(ms)
    }

    /// Ends the run: the TUI, the daemon, the sampler; the CSVs are written.
    pub fn finish(&mut self) -> Result<()> {
        crate::say!("Closing the board and the daemon; writing the samples and logs");
        self.quit_tui();
        self.stop_daemon();
        self.sampler.stop();
        self.sampler.data.lock().unwrap().write_csv(&self.out.join("samples.csv"))?;
        let mut s = String::from("t,key,ms,bytes\n");
        for (t, k) in &self.keys {
            s.push_str(&format!("{t:.2},{},{},{}\n", k.key.replace(',', "comma"), k.ms.map(|m| format!("{m:.2}")).unwrap_or_default(), k.bytes));
        }
        std::fs::write(self.out.join("keys.csv"), s)?;
        let _ = std::fs::copy(self.world.fake_log(), self.out.join("fake-agents.log"));
        Ok(())
    }

    /// The window from `from` to `to` (seconds of the run) in Unix milliseconds.
    fn window(&self, from: f64, to: f64) -> (u128, u128) {
        let ms = |s: f64| if s >= 1e12 { u128::MAX } else { self.t0_ms.saturating_add((s.max(0.0) * 1000.0) as u128) };
        (ms(from), ms(to))
    }

    /// Times in the daemon's log from `from` to `to` (seconds of the run).
    pub fn metric_lines(&self, kind: &str, from: f64, to: f64) -> Vec<MLine> {
        let (a, b) = self.window(from, to);
        read_metrics(&self.metrics).into_iter().filter(|l| l.kind == kind && l.ms >= a && l.ms <= b).collect()
    }

    pub fn frame_lines(&self, kind: &str, from: f64, to: f64) -> Vec<MLine> {
        let (a, b) = self.window(from, to);
        read_metrics(&self.frames).into_iter().filter(|l| l.kind == kind && l.ms >= a && l.ms <= b).collect()
    }

    /// The daemon's loop events over 50 ms between `from` and `to` (PLAN-34 34.3.3 item 5):
    /// how many, and a note with the five longest.
    pub fn slow_events(&self, from: f64, to: f64) -> (usize, Option<String>) {
        let mut slow: Vec<MLine> = self.metric_lines("event", from, to).into_iter().filter(|l| l.us > 50_000.0).collect();
        slow.sort_by(|a, b| b.us.total_cmp(&a.us));
        let note = (!slow.is_empty()).then(|| {
            let top: Vec<String> = slow.iter().take(5).map(|l| format!("{} {:.0} ms", l.fields.get("kind").cloned().unwrap_or_default(), l.us / 1000.0)).collect();
            format!("Loop events over 50 ms: {}; the longest: {}.", slow.len(), top.join(", "))
        });
        (slow.len(), note)
    }

    /// Git started on the daemon's event loop between `from` and `to` (PLAN-34 34.3.3 item
    /// 5): how many, and a note with where from, most often first.
    pub fn git_on_loop(&self, from: f64, to: f64) -> (usize, Option<String>) {
        let lines = self.metric_lines("git_on_loop", from, to);
        let mut by: HashMap<String, usize> = HashMap::new();
        for l in &lines {
            *by.entry(l.fields.get("from").or(l.fields.get("at")).cloned().unwrap_or_default()).or_default() += 1;
        }
        let mut by: Vec<(String, usize)> = by.into_iter().collect();
        by.sort_by(|a, b| b.1.cmp(&a.1));
        let note = (!lines.is_empty()).then(|| format!("Git started on the daemon's loop {} times: {}.", lines.len(), by.iter().take(5).map(|(w, n)| format!("{n}× {w}")).collect::<Vec<_>>().join("; ")));
        (lines.len(), note)
    }

    /// The daemon's full branch checks between `from` and `to`, optionally only those of one
    /// trigger (`refs`, `open`, `merge`, `fetch`).
    pub fn branch_checks(&self, from: f64, to: f64, why: Option<&str>) -> Vec<MLine> {
        self.metric_lines("branch_check", from, to).into_iter().filter(|l| why.is_none_or(|w| l.fields.get("why").map(String::as_str) == Some(w))).collect()
    }

    /// Key times (ms) through the terminal for keys typed between `from` and `to`.
    pub fn key_ms(&self, from: f64, to: f64, pred: impl Fn(&str) -> bool) -> Vec<f64> {
        self.keys.iter().filter(|(t, k)| *t >= from && *t <= to && pred(&k.key)).filter_map(|(_, k)| k.ms).collect()
    }
}

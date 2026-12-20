//! S6, the stress run (pick 3): find the ceiling instead of passing a mark. The limit at
//! 20, then 50, with up to 300 tasks, the `burst` profile, and 50 Planners at once (they
//! take no slot), while the user types on the board. It stops at the first of: a key over
//! 100 ms at p95 (the last 20 keys), free memory under 1 GB, an error in the daemon log,
//! or the time limit. The result: "smooth up to N agents".

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::rig::Rig;
use super::Opts;
use crate::report::{self, Check, Summary};
use crate::stats::pct;
use crate::watch::Watch;

pub fn s6(opts: &Opts) -> Result<Vec<PathBuf>> {
    let tasks = opts.tasks.max(300);
    let planners = 50usize;
    let (world, seeded) = opts.seeded("s6", opts.cards, tasks, 20)?;
    let dir = report::run_dir(&opts.results, "s6", opts.cards, &super::commit());
    let mut s = Summary {
        scenario: "s6".into(),
        title: format!("Stress: limit 20 then 50, {tasks} tasks, {planners} Planners, `burst` agents"),
        cards: opts.cards,
        commit: super::commit(),
        machine: report::Machine::read(opts.seed, super::settings_of(&world)),
        started: report::date_stamp(),
        repeats: 1,
        ..Default::default()
    };
    let started = Instant::now();
    let env = vec![
        ("FAKE_PROFILE".to_string(), "burst".to_string()),
        ("FAKE_SCALE".to_string(), opts.scale.to_string()),
        ("FAKE_RSS_MB".to_string(), opts.rss_mb.to_string()),
        ("FAKE_SEED".to_string(), opts.seed.to_string()),
    ];
    let mut rig = Rig::new(&world, &dir, env)?;
    let deadline = Instant::now() + Duration::from_secs(opts.time_limit);
    let mut smooth_up_to = 0usize;
    let mut stopped_by = String::from("the time limit");
    let mut approved = 0usize;
    'limits: for limit in [20u32, 50] {
        // The limit is a setting: written while the daemon is stopped.
        crate::say!("Stress at {limit} agents at once");
        rig.quit_tui();
        rig.stop_daemon();
        let store = tasktrail_core::store::Store::new(world.data());
        let mut g = store.global_settings();
        g.agents.max_workers = limit;
        store.save_global_settings(&g)?;
        rig.start_daemon()?;
        rig.start_tui()?;
        rig.wait_board(Duration::from_secs(120))?;
        let watch = Watch::connect(&world.repo(), Duration::from_secs(60))?;
        if limit == 20 {
            // 50 Planners on To do cards, at once.
            for n in 1..=planners {
                watch.start_agent(&format!("TT-{n}"), tasktrail_proto::AgentRole::Planner);
            }
        }
        let batch = if limit == 20 { tasks / 2 } else { tasks - approved };
        for c in seeded.plan_ready.iter().skip(approved).take(batch) {
            watch.approve(c);
        }
        approved += batch;
        let phase_end = (Instant::now() + Duration::from_secs(opts.time_limit / 2)).min(deadline);
        crate::say!("Approved {batch} tasks; typing on the board until it stops being smooth");
        let mut n = 0u64;
        let mut tick = crate::progress::Every::new(Duration::from_secs(30));
        tick.due();
        while Instant::now() < phase_end {
            n += 1;
            let k = if n % 9 == 0 { "k" } else { "j" };
            rig.key(&format!("board {k}"), k.as_bytes())?;
            std::thread::sleep(Duration::from_millis(150 + (n * 37) % 250));
            let running = watch.log.lock().unwrap().slots_running();
            let recent: Vec<f64> = rig.keys.iter().rev().take(20).filter_map(|(_, k)| k.ms).collect();
            let free = crate::sample::machine().free_mem as f64 / 1e9;
            let log = std::fs::read_to_string(world.data().join("daemon").join("daemon.log")).unwrap_or_default();
            let p95 = pct(&recent, 0.95).unwrap_or(0.0);
            if recent.len() >= 20 && p95 > 100.0 {
                stopped_by = format!("keys over 100 ms at p95 with {running} agents (limit {limit})");
                break 'limits;
            }
            if free < 1.0 {
                stopped_by = format!("free memory under 1 GB with {running} agents (limit {limit})");
                break 'limits;
            }
            if log.contains(" ERROR ") {
                stopped_by = format!("an error in the daemon log with {running} agents (limit {limit})");
                break 'limits;
            }
            smooth_up_to = smooth_up_to.max(running);
            if tick.due() {
                crate::say!("{} running, key p95 {p95:.1} ms, {free:.1} GB free; smooth so far up to {smooth_up_to}", crate::progress::n(running, "agent"));
            }
        }
        if Instant::now() >= deadline {
            break;
        }
    }
    crate::say!("Stopped by {stopped_by}");
    rig.finish()?;
    s.checks.push(Check::record("s6.smooth_up_to", "Smooth up to this many agents at once", Some(smooth_up_to as f64), "agents").higher_is_better().note(format!("stopped by {stopped_by}")));
    let keys: Vec<f64> = rig.keys.iter().filter_map(|(_, k)| k.ms).collect();
    s.checks.push(Check::record("s6.key_p95_ms", "Key → frame on the board over the run, p95", pct(&keys, 0.95), "ms"));
    let samples = rig.sampler.data.lock().unwrap();
    s.checks.push(Check::record("s6.daemon_mb", "Daemon memory (max)", samples.mem_mb("daemon", 0.0, f64::MAX).0, "MB"));
    s.checks.push(Check::record("s6.free_gb", "Free memory, lowest", samples.free_mem_min_gb(0.0, f64::MAX), "GB").higher_is_better());
    s.checks.push(Check::record("s6.daemon_cpu", "Daemon CPU (average)", samples.cpu_pct("daemon", 0.0, f64::MAX).0, "%"));
    drop(samples);
    s.secs = started.elapsed().as_secs_f64();
    report::write(&dir, &s)?;
    opts.done_with(&world);
    Ok(vec![dir])
}

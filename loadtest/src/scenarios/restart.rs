//! S5: a restart in the middle of S2 (10 running, 40 waiting). First a clean stop
//! (`tasktrail daemon stop`), then later the daemon killed outright (End task on Windows,
//! `kill -9` on Linux). After each: how long until the board is back, whether all 10
//! resumed and all 40 still wait, no card lost or doubled, no second worktree, and
//! whether the queue kept its order (pick 7: losing first-come order is a failure).

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Result;

use super::rig::Rig;
use super::Opts;
use crate::report::{self, Check, Summary};
use crate::watch::{Watch, WatchLog};

struct Before {
    running: Vec<String>,
    queue: Vec<String>,
}

fn state(log: &WatchLog, cards: &[String]) -> Before {
    let mut running: Vec<String> = log.sessions.values().filter(|s| s.running && (s.role == "worker" || s.role == "reviewer") && cards.contains(&s.card)).map(|s| s.card.clone()).collect();
    running.sort();
    running.dedup();
    let queue = log.queue_now().into_iter().filter(|(c, _)| cards.contains(c)).map(|(c, _)| c).collect();
    Before { running, queue }
}

/// Worktrees per card, from git.
fn worktrees_per_card(repo: &std::path::Path, cards: &[String]) -> HashMap<String, usize> {
    let out = Command::new("git").arg("-C").arg(repo).args(["worktree", "list", "--porcelain"]).stdin(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();
    let mut m = HashMap::new();
    for line in out.lines().filter(|l| l.starts_with("branch ")) {
        for c in cards {
            if line.ends_with(&format!("/{c}")) {
                *m.entry(c.clone()).or_insert(0) += 1;
            }
        }
    }
    m
}

/// After a restart: the checks of one way of stopping.
#[allow(clippy::too_many_arguments)]
fn after_restart(s: &mut Summary, rig: &mut Rig, how: &str, before: &Before, cards: &[String], limit: usize, restarted_at: Instant, board_secs: f64) -> Result<Watch> {
    let world = rig.world.clone();
    let watch = Watch::connect(&world.repo(), Duration::from_secs(60))?;
    s.checks.push(Check::under(&format!("s5.{how}.board_back_s"), &format!("{how}: board back on screen after the restart"), Some(board_secs), "s", 3.0));
    // Let it settle: the agents resume, the queue fills.
    let resumed = watch.until(Duration::from_secs(90), "the agents to resume", |l| state(l, cards).running.len() >= before.running.len().min(limit)).is_ok();
    std::thread::sleep(Duration::from_secs(5));
    let after = state(&watch.snapshot(), cards);
    let back_running = before.running.iter().filter(|c| after.running.contains(c)).count();
    s.checks.push(Check::yes_no(&format!("s5.{how}.resumed"), &format!("{how}: the running agents resumed"), resumed && back_running == before.running.len(), &format!("{back_running} of {} back; {:.0} s after the restart", before.running.len(), restarted_at.elapsed().as_secs_f64())));
    let still = before.queue.iter().filter(|c| after.queue.contains(c) || after.running.contains(c)).count();
    s.checks.push(Check::yes_no(&format!("s5.{how}.queued"), &format!("{how}: the waiting tasks still wait"), still == before.queue.len(), &format!("{still} of {}", before.queue.len())));
    // No card lost or doubled.
    let log = watch.snapshot();
    let mut seen: HashMap<&String, usize> = HashMap::new();
    for ids in log.board_cards.values() {
        for id in ids {
            if cards.contains(id) {
                *seen.entry(id).or_default() += 1;
            }
        }
    }
    let lost = cards.iter().filter(|c| !seen.contains_key(c)).count();
    let doubled = seen.values().filter(|n| **n > 1).count();
    s.checks.push(Check::yes_no(&format!("s5.{how}.cards"), &format!("{how}: no card lost or doubled"), lost == 0 && doubled == 0, &format!("{lost} lost, {doubled} doubled")));
    let wt = worktrees_per_card(&world.repo(), cards);
    let second = wt.values().filter(|n| **n > 1).count();
    s.checks.push(Check::yes_no(&format!("s5.{how}.worktrees"), &format!("{how}: no second worktree for any card"), second == 0, &format!("{} worktrees for {} cards", wt.values().sum::<usize>(), wt.len())));
    // The order of what waits (those still waiting, in the order they waited before).
    let kept: Vec<&String> = before.queue.iter().filter(|c| after.queue.contains(c)).collect();
    let now: Vec<&String> = after.queue.iter().filter(|c| before.queue.contains(c)).collect();
    s.checks.push(Check::yes_no(&format!("s5.{how}.order"), &format!("{how}: the queue kept its first-come order (pick 7)"), kept == now, &format!("{} compared", kept.len())));
    Ok(watch)
}

pub fn s5(opts: &Opts) -> Result<Vec<PathBuf>> {
    let tasks = opts.tasks.max(opts.limit as usize + 1);
    let (world, seeded) = opts.seeded("s5", opts.cards, tasks, opts.limit)?;
    let dir = report::run_dir(&opts.results, "s5", opts.cards, &super::commit());
    let mut s = Summary {
        scenario: "s5".into(),
        title: format!("A restart in the middle: {} running, {} waiting", opts.limit, tasks - opts.limit as usize),
        cards: opts.cards,
        commit: super::commit(),
        machine: report::Machine::read(opts.seed, super::settings_of(&world)),
        started: report::date_stamp(),
        repeats: 1,
        ..Default::default()
    };
    let started = Instant::now();
    // Agents long enough to be running at both stops.
    let env = vec![("FAKE_PROFILE".to_string(), "normal".to_string()), ("FAKE_SCALE".to_string(), opts.scale.to_string()), ("FAKE_SEED".to_string(), opts.seed.to_string())];
    let mut rig = Rig::new(&world, &dir, env)?;
    rig.start_daemon()?;
    rig.start_tui()?;
    rig.wait_board(Duration::from_secs(120))?;
    let watch = Watch::connect(&world.repo(), Duration::from_secs(60))?;
    let cards: Vec<String> = seeded.plan_ready.iter().take(tasks).cloned().collect();
    crate::say!("Approving {} ({} at a time), then restarting the daemon twice", crate::progress::n(cards.len(), "task"), crate::progress::n(opts.limit as usize, "agent"));
    for c in &cards {
        watch.approve(c);
    }
    let limit = opts.limit as usize;
    let waiting = tasks - limit;
    watch.until(Duration::from_secs(600), "all running and waiting", |l| {
        let st = state(l, &cards);
        st.running.len() >= limit && st.queue.len() >= waiting.saturating_sub(1)
    })?;
    std::thread::sleep(Duration::from_secs(5));

    let mut watch = Some(watch);
    for how in ["clean", "killed"] {
        let before = state(&watch.as_ref().unwrap().snapshot(), &cards);
        s.notes.push(format!("{how}: before the stop, {} running and {} waiting.", before.running.len(), before.queue.len()));
        crate::say!("Restart ({how}): {} running and {} waiting before it", before.running.len(), before.queue.len());
        drop(watch.take());
        rig.quit_tui();
        match how {
            "clean" => rig.stop_daemon(),
            _ => {
                crate::say!("Killing the daemon outright");
                if let Some(pid) = world.daemon_pid().filter(|&p| p > 1) {
                    // Only the daemon, as End task does; its agents go with their terminals.
                    if cfg!(windows) {
                        let _ = Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).status();
                    } else {
                        let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
                    }
                }
                if let Some(mut d) = rig.daemon.take() {
                    let _ = d.wait();
                }
                let end = Instant::now() + Duration::from_secs(10);
                while world.daemon_answers() && Instant::now() < end {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
        std::thread::sleep(Duration::from_secs(2));
        let restarted = Instant::now();
        rig.start_daemon()?;
        rig.start_tui()?;
        let board = rig.wait_board(Duration::from_secs(60))?;
        let w = after_restart(&mut s, &mut rig, how, &before, &cards, limit, restarted, board)?;
        crate::say!("Back after the {how} restart: {} running, {} waiting", state(&w.snapshot(), &cards).running.len(), state(&w.snapshot(), &cards).queue.len());
        // The killed restart comes once the queue has moved on a little.
        std::thread::sleep(Duration::from_secs(20));
        watch = Some(w);
    }
    drop(watch);
    rig.finish()?;
    let log = std::fs::read_to_string(world.data().join("daemon").join("daemon.log")).unwrap_or_default();
    let errors = log.lines().filter(|l| l.contains(" ERROR ")).count();
    s.checks.push(Check::record("s5.daemon_errors", "Errors in the daemon's log", Some(errors as f64), ""));
    s.secs = started.elapsed().as_secs_f64();
    report::write(&dir, &s)?;
    opts.done_with(&world);
    Ok(vec![dir])
}

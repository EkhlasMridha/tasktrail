//! S2 (50 tasks, 10 at once), S3 (100 tasks one at a time) and S4 (everything together):
//! the queue, with the board in use while it drains.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::rig::{read_fake, FLine, Rig};
use super::Opts;
use crate::report::{self, Check, Summary};
use crate::stats::{max, mean, median, pct};
use crate::term::{key_bytes, KeyTime, Tui};
use crate::watch::{Watch, WatchLog};

#[derive(Clone, Debug)]
pub struct QueueRun {
    pub scenario: &'static str,
    pub title: String,
    pub cards: usize,
    pub tasks: usize,
    /// Approved after the first `tasks`, waiting behind them (S4).
    pub extra: usize,
    pub limit: u32,
    pub profile: String,
    pub rss_mb: usize,
    pub fail_rate: f64,
    /// The user types on the board (and in a live agent window) while it runs.
    pub play: bool,
    /// S3: cards marked high halfway.
    pub high: usize,
    pub time_limit: u64,
}

/// What the user does while the queue drains: board keys at human speed, a filter now
/// and then, and a live agent window opened for a while, typed into, and left.
fn play(mut tui: Tui, stop: Arc<AtomicBool>, t0: Instant, agent_windows: bool) -> (Tui, Vec<(f64, KeyTime)>) {
    let mut keys = Vec::new();
    let mut n: u64 = 0;
    let mut next_window = Instant::now() + Duration::from_secs(45);
    let wait = Duration::from_millis(600);
    let mut push = |tui: &mut Tui, label: &str, bytes: &[u8]| {
        let at = t0.elapsed().as_secs_f64();
        if let Ok(k) = tui.key(label, bytes, wait) {
            keys.push((at, k));
        }
    };
    while !stop.load(Ordering::Relaxed) {
        n += 1;
        let k = match n % 40 {
            0 => "h",
            20 => "l",
            _ if n % 7 == 0 => "k",
            _ => "j",
        };
        push(&mut tui, &format!("board {k}"), k.as_bytes());
        if n % 120 == 0 {
            push(&mut tui, "board filter /", b"/");
            for c in "auth".chars() {
                push(&mut tui, "board filter letter", c.to_string().as_bytes());
            }
            push(&mut tui, "board filter end", &key_bytes("Esc"));
            push(&mut tui, "board filter clear", &key_bytes("Esc"));
        }
        if agent_windows && Instant::now() >= next_window {
            // The sessions list, the newest agent's live window, a minute of typing.
            push(&mut tui, "sessions a", b"a");
            push(&mut tui, "sessions G", b"G");
            push(&mut tui, "open agent window", &key_bytes("Enter"));
            let until = Instant::now() + Duration::from_secs(60);
            while Instant::now() < until && !stop.load(Ordering::Relaxed) {
                push(&mut tui, "agent window x", b"x");
                std::thread::sleep(Duration::from_millis(200));
                push(&mut tui, "agent window backspace", &key_bytes("Backspace"));
                std::thread::sleep(Duration::from_millis(200));
            }
            push(&mut tui, "leave agent window", &key_bytes("Ctrl+]"));
            push(&mut tui, "board from sessions", &key_bytes("Esc"));
            next_window = Instant::now() + Duration::from_secs(240);
        }
        std::thread::sleep(Duration::from_millis(150 + (n * 37) % 250));
    }
    (tui, keys)
}

fn cards_ready(log: &WatchLog, cards: &[String]) -> usize {
    log.count_on(cards, tasktrail_core::model::READY)
}

pub fn s2(opts: &Opts) -> Result<Vec<PathBuf>> {
    let mut dirs = Vec::new();
    let (scenario, extra_title) = if opts.commit_log {
        ("s2-commitlog", ", Commit & log on")
    } else if opts.deps {
        ("s2-deps", ", with node_modules")
    } else {
        ("s2", "")
    };
    let base = QueueRun {
        scenario,
        title: format!("{} tasks, {} at once{extra_title}", opts.tasks, opts.limit),
        cards: opts.cards,
        tasks: opts.tasks,
        extra: 0,
        limit: opts.limit,
        profile: opts.profile.clone(),
        rss_mb: opts.rss_mb,
        fail_rate: 0.0,
        play: opts.play,
        high: 0,
        time_limit: opts.time_limit,
    };
    dirs.extend(repeat(opts, &base)?);
    if opts.fail_rate > 0.0 {
        let failing = QueueRun { scenario: "s2-fail", title: format!("{} with {:.0}% crashes, hangs and usage limits each", base.title, opts.fail_rate * 100.0), fail_rate: opts.fail_rate, ..base };
        dirs.extend(repeat(opts, &failing)?);
    }
    Ok(dirs)
}

pub fn s3(opts: &Opts) -> Result<Vec<PathBuf>> {
    let base = QueueRun {
        scenario: "s3",
        title: format!("{} tasks, one at a time", opts.tasks),
        cards: opts.cards,
        tasks: opts.tasks,
        extra: 0,
        limit: 1,
        profile: opts.profile.clone(),
        rss_mb: 0,
        fail_rate: 0.0,
        play: false,
        high: 0,
        time_limit: opts.time_limit,
    };
    // `s3-high` runs only the second pass.
    let mut dirs = if opts.scenario == "s3-high" { Vec::new() } else { repeat(opts, &base)? };
    if opts.high > 0 || opts.scenario == "s3-high" {
        let high = opts.high.max(20);
        let high = QueueRun { scenario: "s3-high", title: format!("{} tasks one at a time, {} marked high halfway", opts.tasks, high), high, ..base };
        dirs.extend(repeat(opts, &high)?);
    }
    Ok(dirs)
}

pub fn s4(opts: &Opts) -> Result<Vec<PathBuf>> {
    let run = QueueRun {
        scenario: "s4",
        title: format!("Everything together: {} cards, {} tasks at {} at once and {} more queued, the board in use", opts.cards, opts.tasks, opts.limit, opts.extra),
        cards: opts.cards,
        tasks: opts.tasks,
        extra: opts.extra,
        limit: opts.limit,
        profile: opts.profile.clone(),
        rss_mb: opts.rss_mb,
        fail_rate: 0.0,
        play: true,
        high: 0,
        time_limit: opts.time_limit,
    };
    repeat(opts, &run)
}

fn repeat(opts: &Opts, q: &QueueRun) -> Result<Vec<PathBuf>> {
    let mut runs = Vec::new();
    let mut dir = PathBuf::new();
    let n = opts.repeat.max(1);
    for i in 1..=n {
        crate::say!("{} run {i} of {n}: {}", q.scenario.to_uppercase(), q.title);
        let (s, d) = queue_once(opts, q)?;
        if !dir.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        dir = d;
        runs.push(s);
    }
    let s = super::combine(runs);
    report::write(&dir, &s)?;
    Ok(vec![dir])
}

/// Slot hand-overs: for each slot agent that started while others waited, the time since
/// the slot it took was freed (seconds).
fn handovers(log: &WatchLog) -> Vec<f64> {
    let slot = |r: &str| r == "worker" || r == "reviewer";
    let frees: Vec<f64> = log.sessions.values().filter(|s| slot(&s.role)).filter_map(|s| s.ended).collect();
    let mut starts: Vec<(f64, String, String)> = log.sessions.values().filter(|s| slot(&s.role)).map(|s| (s.started, s.card.clone(), s.role.clone())).collect();
    starts.sort_by(|a, b| a.0.total_cmp(&b.0));
    let queued_before = |t: f64, card: &str, role: &str| log.entered_queue.iter().any(|(at, c, r)| *at <= t && c == card && r == role);
    let mut out = Vec::new();
    for (t, card, role) in starts {
        if !queued_before(t, &card, &role) {
            continue;
        }
        // The latest slot freed at or before this start.
        if let Some(f) = frees.iter().copied().filter(|f| *f <= t).fold(None, |m: Option<f64>, f| Some(m.map_or(f, |m| m.max(f)))) {
            out.push(t - f);
        }
    }
    out
}

fn turns(fake: &[FLine]) -> HashMap<String, (String, String, u128, Option<u128>)> {
    let mut m: HashMap<String, (String, String, u128, Option<u128>)> = HashMap::new();
    for l in fake {
        match l.event.as_str() {
            "start" => {
                m.entry(l.session.clone()).or_insert((l.role.clone(), l.card.clone(), l.ms, None));
            }
            "turn-end" => {
                if let Some(e) = m.get_mut(&l.session) {
                    e.3.get_or_insert(l.ms);
                }
            }
            _ => {}
        }
    }
    m
}

fn queue_once(opts: &Opts, q: &QueueRun) -> Result<(Summary, PathBuf)> {
    let total_tasks = q.tasks + q.extra;
    let (world, seeded) = opts.seeded(q.scenario, q.cards, total_tasks, q.limit)?;
    let dir = report::run_dir(&opts.results, q.scenario, q.cards, &super::commit());
    let mut s = Summary {
        scenario: q.scenario.into(),
        title: q.title.clone(),
        cards: q.cards,
        commit: super::commit(),
        machine: report::Machine::read(opts.seed, super::settings_of(&world)),
        started: report::date_stamp(),
        repeats: 1,
        ..Default::default()
    };
    let started = Instant::now();
    let mut env = vec![
        ("FAKE_PROFILE".to_string(), q.profile.clone()),
        ("FAKE_RSS_MB".to_string(), q.rss_mb.to_string()),
        ("FAKE_FAIL_RATE".to_string(), q.fail_rate.to_string()),
        ("FAKE_SEED".to_string(), opts.seed.to_string()),
        ("FAKE_SCALE".to_string(), opts.scale.to_string()),
        // The usage limit's reset comes quickly in the test.
        ("TASKTRAIL_LIMIT_GRACE".to_string(), "1".to_string()),
    ];
    if opts.commit_log {
        env.push(("TASKTRAIL_COMMIT_WAIT_SECS".to_string(), "60".to_string()));
        env.push(("FAKE_LEAVE_UNCOMMITTED".to_string(), "1".to_string()));
    }
    let mut rig = Rig::new(&world, &dir, env)?;
    if opts.commit_log {
        let store = tasktrail_core::store::Store::new(world.data());
        let mut meta = store.load_meta(&seeded.project)?;
        meta.settings.commit.auto = true;
        meta.settings.commit.log_action = Some("/commit-log".into());
        store.save_meta(&meta)?;
    }
    let data_before = crate::du(&world.data()).0;
    rig.start_daemon()?;
    rig.start_tui()?;
    rig.wait_board(Duration::from_secs(120))?;
    let watch = Watch::connect(&world.repo(), Duration::from_secs(120))?;
    // Line the watch's clock up with the rig's.
    let offset = rig.at() - watch.at();
    std::thread::sleep(Duration::from_secs(2));
    let before = rig.sampler.data.lock().unwrap().last("daemon", rig.at()).cloned();

    let cards: Vec<String> = seeded.plan_ready.iter().take(total_tasks).cloned().collect();
    let stop = Arc::new(AtomicBool::new(false));
    let player = if q.play {
        let tui = rig.tui.take().expect("the TUI");
        let (st, t0) = (stop.clone(), rig.t0);
        Some(std::thread::spawn(move || play(tui, st, t0, true)))
    } else {
        None
    };

    // The burst of approvals.
    crate::say!(
        "Approving {} at once ({} at a time{}){}",
        crate::progress::n(cards.len(), "task"),
        crate::progress::n(q.limit as usize, "agent"),
        if q.fail_rate > 0.0 { format!(", {:.0}% crashes, hangs and usage limits each", q.fail_rate * 100.0) } else { String::new() },
        if q.play { "; typing on the board while they run" } else { "" }
    );
    let a0 = rig.at();
    for c in &cards {
        watch.approve(c);
    }
    let a1 = rig.at();

    // Until every task is in Ready to merge (or nothing moves for long, or the time limit).
    let deadline = Instant::now() + Duration::from_secs(q.time_limit);
    let mut milestones: HashMap<usize, (f64, Option<super::rig::Row>)> = HashMap::new();
    let mut high_set: Vec<String> = Vec::new();
    let mut high_at = None;
    let mut queue_filled = false;
    let mut last_change = (Instant::now(), 0usize, 0usize);
    let mut timed_out = false;
    let mut stuck = false;
    let mut tick = crate::progress::Every::new(Duration::from_secs(30));
    let mut said_done = usize::MAX;
    loop {
        let (done, running, queued, log) = {
            let l = watch.log.lock().unwrap();
            (cards_ready(&l, &cards), l.slots_running(), l.queue_now().len(), l.clone())
        };
        let t = rig.at();
        for m in [10usize, 50, 100, total_tasks] {
            if done >= m && !milestones.contains_key(&m) {
                let row = rig.sampler.data.lock().unwrap().last("daemon", t).cloned();
                milestones.insert(m, (t, row));
            }
        }
        // S3: halfway through the Workers, the last `high` cards still waiting are marked
        // high. Halfway by Workers, not by tasks ready: Reviewers queue behind every waiting
        // Worker, so with one slot no task is ready until the last Worker has started.
        let waiting: Vec<String> = log.queue_now().into_iter().filter(|(_, r)| r == "worker").map(|(c, _)| c).collect();
        queue_filled |= waiting.len() > q.tasks / 2;
        if q.high > 0 && high_at.is_none() && queue_filled && waiting.len() <= q.tasks / 2 {
            high_set = waiting.iter().rev().take(q.high).cloned().collect();
            for c in &high_set {
                watch.set_priority(c, true);
            }
            high_at = Some(watch.at());
            crate::say!("Marked {} waiting cards high", high_set.len());
            s.notes.push(format!("With {} Workers still waiting ({done} tasks ready), {} of them were marked high: {}.", waiting.len(), high_set.len(), high_set.join(", ")));
        }
        // A line when a task is ready (at most every 5 s), and every 30 s regardless.
        let changed = done != said_done && tick.since() >= Duration::from_secs(5);
        if changed || tick.due() {
            crate::say!("{done} of {total_tasks} tasks ready to merge, {} running, {queued} waiting", crate::progress::n(running, "agent"));
            said_done = done;
            tick.restart();
        }
        if done >= total_tasks {
            crate::say!("All {total_tasks} tasks are ready to merge");
            break;
        }
        if (done, running + queued) != (last_change.1, last_change.2) {
            last_change = (Instant::now(), done, running + queued);
        }
        // With failures on purpose, some tasks never finish: stop once nothing has moved
        // for 3 minutes and nothing waits.
        if q.fail_rate > 0.0 && queued == 0 && last_change.0.elapsed() > Duration::from_secs(180) {
            stuck = true;
            crate::say!("Stopping: {done} of {total_tasks} ready, nothing waiting and nothing moved for 3 minutes (failures on purpose)");
            break;
        }
        // Without failures on purpose too: nothing running, nothing waiting, nothing moved
        // for 5 minutes means the rest waits for the user. Stop and say which.
        if queued == 0 && running == 0 && last_change.0.elapsed() > Duration::from_secs(300) {
            stuck = true;
            let waiting: Vec<String> = cards.iter().filter(|c| log.cards.get(*c).is_some_and(|l| l.home != tasktrail_core::model::READY)).map(|c| format!("{c} ({})", log.cards.get(c).and_then(|l| l.waits.clone()).unwrap_or_else(|| "no note".into()))).collect();
            s.notes.push(format!("Stopped early: nothing ran or waited for 5 minutes, and these tasks wait for the user: {}", waiting.join("; ")));
            crate::say!("Stopping early: nothing ran or waited for 5 minutes; {} tasks wait for the user (listed in the report)", waiting.len());
            break;
        }
        if Instant::now() > deadline {
            timed_out = true;
            crate::say!("Stopping: the time limit ({}) passed with {done} of {total_tasks} ready", crate::progress::clock(Duration::from_secs(q.time_limit)));
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let end = rig.at();
    stop.store(true, Ordering::Relaxed);
    if let Some(p) = player {
        if let Ok((tui, keys)) = p.join() {
            rig.tui = Some(tui);
            rig.keys.extend(keys);
        }
    }
    let after = rig.sampler.data.lock().unwrap().last("daemon", rig.at()).cloned();
    let log = watch.snapshot();
    drop(watch);
    // A few seconds for the last writes, then everything stops.
    std::thread::sleep(Duration::from_secs(3));
    let data_after = crate::du(&world.data()).0;
    let worktrees = crate::du(&world.worktrees()).0 + crate::du(&world.repo().join(".git").join("worktrees")).0;
    rig.finish()?;
    s.timed_out = timed_out;

    // tasks.csv: one row per task.
    let fake = read_fake(&rig.out.join("fake-agents.log"));
    let turns = turns(&fake);
    let mut csv = String::from("card,approved,worktree,worker_started,review_at,reviewer_started,ready_at,worker_runs,reviewer_runs\n");
    let (mut worktree_secs, mut work_runs_twice) = (Vec::new(), Vec::new());
    for c in &cards {
        let cl = log.cards.get(c).cloned().unwrap_or_default();
        let sess: Vec<_> = log.sessions.values().filter(|x| &x.card == c).collect();
        let ws: Vec<_> = sess.iter().filter(|x| x.role == "worker").collect();
        let rs: Vec<_> = sess.iter().filter(|x| x.role == "reviewer").collect();
        let on = |b: &str| cl.boards.iter().find(|(_, x)| x == b).map(|(t, _)| t + offset);
        let f = |v: Option<f64>| v.map(|v| format!("{v:.2}")).unwrap_or_default();
        if let (Some(a), Some(w)) = (cl.approved, cl.worktree) {
            worktree_secs.push(w - a);
        }
        if ws.len() > 1 {
            work_runs_twice.push(c.clone());
        }
        csv.push_str(&format!(
            "{c},{},{},{},{},{},{},{},{}\n",
            f(cl.approved.map(|t| t + offset)),
            f(cl.worktree.map(|t| t + offset)),
            f(ws.first().map(|x| x.started + offset)),
            f(on(tasktrail_core::model::REVIEW)),
            f(rs.first().map(|x| x.started + offset)),
            f(on(tasktrail_core::model::READY)),
            ws.len(),
            rs.len()
        ));
    }
    std::fs::write(rig.out.join("tasks.csv"), csv)?;
    let mut sc = String::from("session,card,role,started,ended,statuses\n");
    for (id, x) in &log.sessions {
        let st: Vec<String> = x.statuses.iter().map(|(t, l)| format!("{:.2}:{l}", t + offset)).collect();
        sc.push_str(&format!("{id},{},{},{:.2},{},{}\n", x.card, x.role, x.started + offset, x.ended.map(|e| format!("{:.2}", e + offset)).unwrap_or_default(), st.join(" ")));
    }
    std::fs::write(rig.out.join("sessions.csv"), sc)?;

    let done = cards_ready(&log, &cards);
    let ok_cards: Vec<&String> = cards.iter().collect();
    s.checks.push(Check::yes_no(&format!("{}.all_ready", q.scenario), &format!("All {total_tasks} tasks reach Ready to merge"), done == total_tasks, &format!("{done} of {total_tasks}{}", if timed_out { ", timed out" } else if stuck { ", the rest stuck after failures" } else { "" })));
    s.checks.push(Check::yes_no(&format!("{}.no_double_start", q.scenario), "No task started twice", work_runs_twice.is_empty() || q.fail_rate > 0.0, &work_runs_twice.join(" ")));

    // Slots kept full while tasks waited.
    let ticks = rig.metric_lines("tick", a0, end);
    let busy: Vec<f64> = ticks.iter().filter(|l| l.fields.get("queued").and_then(|v| v.parse::<u32>().ok()).unwrap_or(0) > 0).filter_map(|l| l.fields.get("slots_used")?.parse().ok()).collect();
    let limit = q.limit as f64;
    s.checks.push(Check::at_least(&format!("{}.slots_full", q.scenario), &format!("Slots in use while tasks wait (average, of {})", q.limit), mean(&busy), "", limit - 0.5 * (limit / 10.0).max(0.1)).note(format!("{} seconds with tasks waiting", busy.len())));
    let hand = handovers(&log);
    s.checks.push(Check::under(&format!("{}.handover_p95_s", q.scenario), "Hand-over: a slot frees → the next agent starts, p95", pct(&hand, 0.95), "s", 2.0).note(format!("{} hand-overs, median {:.2} s", hand.len(), median(&hand).unwrap_or(0.0))));
    s.checks.push(Check::under(&format!("{}.worktree_p95_s", q.scenario), "Approval → worktree made, p95 (includes waiting behind the burst)", pct(&worktree_secs, 0.95), "s", 5.0).note(format!("median {:.2} s, {} made", median(&worktree_secs).unwrap_or(0.0), worktree_secs.len())));

    // Total against the ideal.
    let agent_secs: f64 = turns.values().filter(|(r, c, ..)| (r == "worker" || r == "reviewer") && cards.contains(c)).filter_map(|(_, _, a, b)| b.map(|b| (b - a) as f64 / 1000.0)).sum();
    let checks_secs = 5.0 * total_tasks as f64;
    let worktree_mean = mean(&worktree_secs).unwrap_or(0.0);
    let ideal = (agent_secs + checks_secs) / limit + worktree_mean.min(30.0);
    let first_ready = log.cards.values().filter_map(|c| c.boards.iter().find(|(_, b)| b == tasktrail_core::model::READY).map(|(t, _)| *t)).fold(0.0, f64::max);
    let total = (first_ready + offset) - a0;
    s.checks.push(Check::under(&format!("{}.total_vs_ideal", q.scenario), "Total time ÷ the ideal (agent time and checks ÷ slots)", (done == total_tasks && ideal > 0.0).then(|| total / ideal), "×", 1.10).note(format!("{:.0} s against an ideal of {:.0} s", total, ideal)));
    s.checks.push(Check::record(&format!("{}.total_s", q.scenario), "Total time, first approval → last task ready", Some(total), "s"));
    s.checks.push(Check::record(&format!("{}.approve_burst_s", q.scenario), &format!("Sending the {total_tasks} approvals"), Some(a1 - a0), "s"));

    // Order (one slot, equal priorities: first come; the high cards next).
    if q.limit == 1 {
        let mut entered: Vec<String> = Vec::new();
        for (_, c, r) in &log.entered_queue {
            if r == "worker" && !entered.contains(c) && cards.contains(c) {
                entered.push(c.clone());
            }
        }
        let mut started: Vec<(f64, String)> = log.sessions.values().filter(|x| x.role == "worker" && cards.contains(&x.card)).map(|x| (x.started, x.card.clone())).collect();
        started.sort_by(|a, b| a.0.total_cmp(&b.0));
        let started: Vec<String> = started.into_iter().map(|(_, c)| c).collect();
        let normal = |v: &[String]| v.iter().filter(|c| !high_set.contains(c)).cloned().collect::<Vec<_>>();
        // The first card starts at once, without waiting: it never enters the queue.
        let started_waited: Vec<String> = normal(&started).into_iter().filter(|c| entered.contains(c)).collect();
        let in_order = started_waited == normal(&entered);
        s.checks.push(Check::yes_no(&format!("{}.first_come", q.scenario), "Equal priority: Workers start in the order they queued", in_order, &format!("{} compared", started_waited.len())));
        if let Some(t) = high_at {
            let mut after_sorted: Vec<(f64, String)> = log.sessions.values().filter(|x| x.role == "worker" && x.started > t).map(|x| (x.started, x.card.clone())).collect();
            after_sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
            let next: HashSet<String> = after_sorted.iter().take(high_set.len()).map(|(_, c)| c.clone()).collect();
            let want: HashSet<String> = high_set.iter().cloned().collect();
            s.checks.push(Check::yes_no(&format!("{}.high_next", q.scenario), "Cards marked high start next", !want.is_empty() && next == want, &format!("{} of {} high cards in the next {} starts", next.intersection(&want).count(), want.len(), want.len())));
        }
    }

    // Leaks over the long queue: task 10 → the last.
    if let (Some((_, Some(r10))), Some((_, Some(rn)))) = (milestones.get(&10), milestones.get(&total_tasks).or(milestones.get(&100))) {
        let n = (total_tasks as f64 - 10.0).max(1.0);
        s.checks.push(Check::under(&format!("{}.mem_per_task_mb", q.scenario), "Daemon memory growth per finished task (task 10 → last)", Some((rn.rss as f64 - r10.rss as f64) / 1_048_576.0 / n), "MB", 0.2));
        s.checks.push(Check::under(&format!("{}.handles_per_task", q.scenario), "Daemon handles growth per finished task", Some((rn.handles as f64 - r10.handles as f64) / n), "", 1.0));
        s.checks.push(Check::record(&format!("{}.threads_growth", q.scenario), "Daemon threads, task 10 → last", Some(rn.threads as f64 - r10.threads as f64), ""));
    }
    if let (Some(b), Some(a)) = (&before, &after) {
        let pctd = (a.handles as f64 - b.handles as f64) / (b.handles as f64).max(1.0) * 100.0;
        s.checks.push(Check::under(&format!("{}.handles_back", q.scenario), "Daemon handles after the queue drains, change from the start", Some(pctd.abs()), "%", 5.0).note(format!("{} → {}", b.handles, a.handles)));
    }

    // Disk.
    s.checks.push(Check::record(&format!("{}.data_growth_kb_per_task", q.scenario), "Data folder growth per task", Some((data_after as f64 - data_before as f64) / 1024.0 / total_tasks as f64), "KB"));
    s.checks.push(Check::record(&format!("{}.worktrees_mb", q.scenario), "Worktrees on disk at the end", Some(worktrees as f64 / 1_048_576.0), "MB"));
    let log_bytes: u64 = cards.iter().map(|c| crate::du(&tasktrail_core::store::Store::new(world.data()).sessions_dir(&seeded.project, c)).0).sum();
    let agent_hours = agent_secs / 3600.0;
    s.checks.push(Check::under(&format!("{}.log_mb_per_agent_hour", q.scenario), "Session logs per agent hour", (agent_hours > 0.0).then(|| log_bytes as f64 / 1_048_576.0 / agent_hours), "MB", 5.0));

    // Hooks.
    let hooks: Vec<f64> = fake.iter().filter(|l| l.event == "hook").filter_map(|l| l.detail.get("ms")?.parse().ok()).collect();
    s.checks.push(Check::under(&format!("{}.hook_p95_ms", q.scenario), "Hook: `tasktrail hook` start → done, p95", pct(&hooks, 0.95), "ms", 100.0).note(format!("{} hooks", hooks.len())));

    // What the user feels while it runs.
    let board_keys = rig.key_ms(a0, end, |k| k.starts_with("board"));
    let window_keys = rig.key_ms(a0, end, |k| k.starts_with("agent window"));
    let burst_keys = rig.key_ms(a0, a0 + worktree_secs.iter().copied().fold(0.0, f64::max).max(5.0), |k| k.starts_with("board"));
    if q.play {
        s.checks.push(Check::under(&format!("{}.board_key_p95_ms", q.scenario), "Key → frame on the board while agents run, p95", pct(&board_keys, 0.95), "ms", 16.0).note(format!("{} keys", board_keys.len())));
        s.checks.push(Check::under(&format!("{}.board_key_max_ms", q.scenario), "Key → frame on the board while agents run, max", max(&board_keys), "ms", 50.0));
        s.checks.push(Check::under(&format!("{}.window_key_p95_ms", q.scenario), "Key → frame in a live agent window, p95", pct(&window_keys, 0.95), "ms", 16.0).note(format!("{} keys", window_keys.len())));
        s.checks.push(Check::under(&format!("{}.burst_key_p95_ms", q.scenario), "Board keys while the worktrees are made, p95", pct(&burst_keys, 0.95), "ms", 16.0));
        let handle: Vec<f64> = rig.frame_lines("key", a0, end).iter().map(|l| l.us / 1000.0).collect();
        let draw: Vec<f64> = rig.frame_lines("draw", a0, end).iter().map(|l| l.us / 1000.0).collect();
        s.checks.push(Check::record(&format!("{}.tui_key_handle_p95_ms", q.scenario), "In the TUI: handling a key, p95", pct(&handle, 0.95), "ms"));
        s.checks.push(Check::record(&format!("{}.tui_draw_p95_ms", q.scenario), "In the TUI: drawing a frame, p95", pct(&draw, 0.95), "ms"));
    }

    let samples = rig.sampler.data.lock().unwrap();
    s.checks.push(Check::under(&format!("{}.daemon_mb", q.scenario), &format!("Daemon memory, {} agents running (max)", q.limit), samples.mem_mb("daemon", a0, end).0, "MB", 80.0 + 5.0 * limit));
    let (dcpu, dmax) = samples.cpu_pct("daemon", a0, end);
    s.checks.push(Check::under(&format!("{}.daemon_cpu", q.scenario), "Daemon CPU while agents stream (average, % of one core)", dcpu, "%", 25.0));
    s.checks.push(Check::under(&format!("{}.daemon_cpu_max", q.scenario), "Daemon CPU, highest second (% of one core)", dmax, "%", 100.0));
    s.checks.push(Check::under(&format!("{}.tui_cpu", q.scenario), "TUI CPU, board open while agents stream (average)", samples.cpu_pct("tui", a0, end).0, "%", 15.0));
    s.checks.push(Check::under(&format!("{}.tui_mb", q.scenario), "TUI memory (max)", samples.mem_mb("tui", a0, end).0, "MB", 100.0));
    s.checks.push(Check::record(&format!("{}.agents_mb", q.scenario), "All agents' memory together (max)", samples.mem_mb("agent", a0, end).0, "MB"));
    s.checks.push(Check::at_least(&format!("{}.free_gb", q.scenario), "Free memory, lowest", samples.free_mem_min_gb(a0, end), "GB", 2.0).higher_is_better());
    s.checks.push(Check::record(&format!("{}.page_growth_mb", q.scenario), "Page file (swap) growth", samples.page_growth_mb(a0, end), "MB"));
    let agents: Vec<f64> = samples.machine.iter().filter(|m| m.t >= a0 && m.t <= end).map(|m| m.agents as f64).collect();
    let dmem: Vec<f64> = samples.of("daemon", a0, end).iter().map(|r| r.rss as f64 / 1_048_576.0).collect();
    drop(samples);
    let queue_len: Vec<f64> = ticks.iter().filter_map(|l| l.fields.get("queued")?.parse().ok()).collect();
    let keys_series: Vec<f64> = rig.keys.iter().filter(|(t, _)| *t >= a0).filter_map(|(_, k)| k.ms).collect();
    s.charts.insert("keys ms".into(), crate::stats::spark(&keys_series, 60));
    s.charts.insert("daemon MB".into(), crate::stats::spark(&dmem, 60));
    s.charts.insert("agents running".into(), crate::stats::spark(&agents, 60));
    s.charts.insert("queue length".into(), crate::stats::spark(&queue_len, 60));

    // PLAN-34 34.3.9: the new numbers.
    let (slow, note) = rig.slow_events(a0, end);
    s.checks.push(Check::record(&format!("{}.loop_over_50ms", q.scenario), "Daemon loop events over 50 ms", Some(slow as f64), ""));
    s.notes.extend(note);
    let (on_loop, note) = rig.git_on_loop(a0, end);
    s.checks.push(Check::record(&format!("{}.git_on_loop", q.scenario), "Git processes started on the daemon's loop", Some(on_loop as f64), ""));
    s.notes.extend(note);
    let refs = rig.branch_checks(a0, end, Some("refs"));
    let git: Vec<f64> = refs.iter().filter_map(|l| l.fields.get("git")?.parse().ok()).collect();
    let dests = refs.iter().filter_map(|l| l.fields.get("dests")?.parse::<f64>().ok()).fold(0.0, f64::max);
    s.checks.push(Check::at_most(&format!("{}.git_per_ref_change", q.scenario), "Git processes per settled ref change, p95", pct(&git, 0.95), "", 3.0 + dests).note(format!("{} ref changes, {dests:.0} destination(s)", refs.len())));
    let full: Vec<f64> = rig.branch_checks(a0, end, None).iter().map(|l| l.us / 1000.0).collect();
    s.checks.push(Check::under(&format!("{}.branch_check_max_ms", q.scenario), "Full branch check, start to end (longest)", max(&full), "ms", 1000.0).note(format!("{} checks", full.len())));
    let prepare: Vec<f64> = rig.metric_lines("agent_prepare", a0, end).iter().map(|l| l.us / 1000.0).collect();
    s.checks.push(Check::under(&format!("{}.prepare_p95_ms", q.scenario), "Preparing an agent (off the loop), p95", pct(&prepare, 0.95), "ms", 1000.0).note(format!("{} prepared", prepare.len())));
    let late = rig.metric_lines("late_verdict", a0, f64::MAX).len();
    s.checks.push(Check::record(&format!("{}.late_verdicts", q.scenario), "Late verdicts applied", Some(late as f64), ""));
    if q.fail_rate == 0.0 {
        // A task left waiting for the user with nothing in the run to explain it.
        let left: Vec<String> = cards.iter().filter(|c| log.cards.get(*c).is_some_and(|l| l.home != tasktrail_core::model::READY && l.waits.is_some())).cloned().collect();
        let check = if q.scenario == "s4" { Check::at_most } else { |k: &str, w: &str, v: Option<f64>, u: &str, _: f64| Check::record(k, w, v, u) };
        s.checks.push(check(&format!("{}.left_for_user", q.scenario), "Tasks left waiting for the user with no cause in the run", Some(left.len() as f64), "", 0.0).note(left.join(" ")));
    }
    if q.limit == 1 {
        // The first task ready to merge, against one task's time (a Worker, a Reviewer and
        // the checks): the review lane makes it about one task's time (PLAN-34 34.3.6).
        let first = log.cards.values().filter_map(|c| c.boards.iter().find(|(_, b)| b == tasktrail_core::model::READY).map(|(t, _)| *t + offset)).fold(f64::MAX, f64::min);
        let per_task: Vec<f64> = cards
            .iter()
            .filter_map(|c| {
                let secs = |role: &str| turns.values().filter(|(r, cc, ..)| r == role && cc == c).filter_map(|(_, _, a, b)| b.map(|b| (b - a) as f64 / 1000.0)).sum::<f64>();
                let t = secs("worker") + secs("reviewer");
                (t > 0.0).then_some(t + 5.0)
            })
            .collect();
        if let (true, Some(one)) = (first < f64::MAX, median(&per_task)) {
            s.checks.push(Check::under(&format!("{}.first_ready_ratio", q.scenario), "First task ready to merge ÷ one task's time", Some((first - a0) / one), "×", 2.0).note(format!("{:.0} s against one task's {:.0} s", first - a0, one)));
        }
    }
    if let (Some(b), Some(a)) = (&before, &after) {
        let change = (a.rss as f64 - b.rss as f64) / (b.rss as f64).max(1.0) * 100.0;
        let check = if matches!(q.scenario, "s3" | "s3-high" | "s4") { Check::under } else { |k: &str, w: &str, v: Option<f64>, u: &str, _: f64| Check::record(k, w, v, u) };
        s.checks.push(check(&format!("{}.mem_back", q.scenario), "Daemon memory after the queue drains, change from the start", Some(change.abs()), "%", 20.0).note(format!("{:.0} → {:.0} MB", b.rss as f64 / 1_048_576.0, a.rss as f64 / 1_048_576.0)));
    }

    let ev: Vec<f64> = rig.metric_lines("event", a0, end).iter().map(|l| l.us / 1000.0).collect();
    s.checks.push(Check::under(&format!("{}.loop_p99_ms", q.scenario), "Daemon event loop: one event, p99", pct(&ev, 0.99), "ms", 20.0));
    s.checks.push(Check::under(&format!("{}.loop_max_ms", q.scenario), "Daemon event loop: one event, max", max(&ev), "ms", 100.0));
    if let Some(w) = rig.metric_lines("event", a0, end).into_iter().max_by(|a, b| a.us.total_cmp(&b.us)) {
        s.notes.push(format!("Longest event on the daemon's loop: {} ({:.1} ms).", w.fields.get("kind").cloned().unwrap_or_default(), w.us / 1000.0));
    }
    let cw: Vec<f64> = rig.metric_lines("card_write", a0, end).iter().map(|l| l.us / 1000.0).collect();
    let bw: Vec<f64> = rig.metric_lines("boards_write", a0, end).iter().map(|l| l.us / 1000.0).collect();
    s.checks.push(Check::under(&format!("{}.card_write_p95_ms", q.scenario), "`card.json` write, p95", pct(&cw, 0.95), "ms", 5.0).note(format!("{} writes", cw.len())));
    s.checks.push(Check::under(&format!("{}.boards_write_p95_ms", q.scenario), "`boards.json` write, p95", pct(&bw, 0.95), "ms", 20.0).note(format!("{} writes", bw.len())));

    // Failures on purpose.
    if q.fail_rate > 0.0 {
        let planned: Vec<&FLine> = fake.iter().filter(|l| l.event == "plans-failure").collect();
        let count = |w: &str| planned.iter().filter(|l| l.raw == w).count();
        s.notes.push(format!("Failures played: {} crashes, {} hangs, {} usage limits.", count("Crash"), count("Hang"), count("Limit")));
        // A crash frees its slot: the next agent starts within 2 s of the exit.
        let crashes: Vec<f64> = fake.iter().filter(|l| l.event == "exit" && l.raw.contains("how=crash")).map(|l| (l.ms as f64 - rig.t0_ms as f64) / 1000.0).collect();
        let starts: Vec<f64> = log.sessions.values().filter(|x| x.role == "worker" || x.role == "reviewer").map(|x| x.started + offset).collect();
        let freed: Vec<f64> = crashes.iter().filter_map(|t| starts.iter().filter(|s| **s >= *t).fold(None, |m: Option<f64>, s| Some(m.map_or(*s, |m| m.min(*s)))).map(|s| s - t)).collect();
        s.checks.push(Check::under(&format!("{}.crash_frees_slot_s", q.scenario), "A crashed agent frees its slot: next start, worst", max(&freed), "s", 2.0).note(format!("{} crashes", crashes.len())));
        let hung: HashSet<&str> = planned.iter().filter(|l| l.raw == "Hang").map(|l| l.session.as_str()).collect();
        let mut hung_cards: Vec<&String> = fake.iter().filter(|l| hung.contains(l.session.as_str())).map(|l| &l.card).collect();
        hung_cards.sort();
        hung_cards.dedup();
        let stalled = hung_cards.iter().filter(|c| log.cards.get(**c).is_some_and(|cl| cl.statuses.iter().any(|(_, _, st)| st == "stalled"))).count();
        s.checks.push(Check::record(&format!("{}.hung_shown_stalled", q.scenario), "Hung agents shown as stalled", Some(stalled as f64), &format!("of {}", hung_cards.len())));
        let limited = log.limits.iter().map(|(_, n)| *n).max().unwrap_or(0);
        s.checks.push(Check::record(&format!("{}.limited_seen", q.scenario), "Agents held at the usage limit (most at once)", Some(limited as f64), ""));
        let _ = ok_cards;
    }
    if let Some((t, msg)) = log.errors.first() {
        s.notes.push(format!("The daemon sent {} error(s) to the harness; the first at {:.0} s: {msg}", log.errors.len(), t + offset));
    }
    s.notes.push(format!("Fake agent profile `{}`, ballast {} MB, failures {:.0}% each; checks: a 5-second script; Commit & log {}.", q.profile, q.rss_mb, q.fail_rate * 100.0, if opts.commit_log { "on" } else { "off" }));
    s.secs = started.elapsed().as_secs_f64();
    opts.done_with(&world);
    Ok((s, dir))
}

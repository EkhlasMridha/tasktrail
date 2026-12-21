//! S0, the baseline, and S1, the board at 10, 1,000, 2,500, 5,000 and 10,000 cards.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;

use super::rig::Rig;
use super::Opts;
use crate::report::{self, Check, Summary};
use crate::stats::{max, median, pct};
use crate::term::key_bytes;

fn summary(opts: &Opts, scenario: &str, title: &str, cards: usize, world: &crate::world::World) -> Summary {
    Summary {
        scenario: scenario.into(),
        title: title.into(),
        cards,
        commit: super::commit(),
        machine: report::Machine::read(opts.seed, super::settings_of(world)),
        started: report::date_stamp(),
        repeats: 1,
        ..Default::default()
    }
}

/// S0: 10 cards, nothing running. `tasktrail bench`, then the board open and idle.
pub fn s0(opts: &Opts) -> Result<Vec<PathBuf>> {
    let mut runs = Vec::new();
    let mut dir = PathBuf::new();
    let n = opts.repeat.max(1);
    for i in 1..=n {
        crate::say!("S0 run {i} of {n}: baseline, 10 cards");
        let (world, _) = opts.seeded("s0", 10, 3, 10)?;
        dir = report::run_dir(&opts.results, "s0", 10, &super::commit());
        let mut s = summary(opts, "s0", "Baseline: 10 cards, nothing running", 10, &world);
        let started = Instant::now();
        // `tasktrail bench` waits for a `>` prompt (cmd's on Windows); sh's, as root, is `#`.
        let mut rig = Rig::new(&world, &dir, vec![("PS1".to_string(), "> ".to_string())])?;
        rig.start_daemon()?;
        crate::say!("Running `tasktrail bench`");
        let bench = world.command("tasktrail").arg("bench").current_dir(world.repo()).output();
        let bench = bench.map(|o| format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))).unwrap_or_default();
        std::fs::write(dir.join("bench.txt"), &bench)?;
        let num = |line: &str, label: &str| -> Option<f64> {
            let l = bench.lines().find(|l| l.contains(line))?;
            let at = l.find(label)? + label.len();
            l[at..].trim_start().split(|c: char| !c.is_ascii_digit() && c != '.').next()?.parse().ok()
        };
        s.checks.push(Check::under("s0.bench_key_p95_ms", "Key → screen through the daemon (bench), p95", num("key → screen", "p95"), "ms", 16.0));
        rig.start_tui()?;
        let board = rig.wait_board(Duration::from_secs(30))?;
        s.checks.push(Check::under("s0.board_warm_ms", "Start → board, daemon running (10 cards)", Some(board * 1000.0), "ms", 100.0));
        let from = rig.at();
        crate::progress::wait(Duration::from_secs(opts.idle_secs.min(120)), "Board open and idle");
        let to = rig.at();
        rig.finish()?;
        let samples = rig.sampler.data.lock().unwrap();
        s.checks.push(Check::under("s0.daemon_idle_mb", "Daemon memory, idle, board open", samples.mem_mb("daemon", from, to).0, "MB", 15.0));
        s.checks.push(Check::under("s0.tui_mb", "TUI memory, 10 cards", samples.mem_mb("tui", from, to).0, "MB", 30.0));
        s.checks.push(Check::under("s0.daemon_idle_cpu", "Daemon CPU, idle (% of one core)", samples.cpu_pct("daemon", from, to).0, "%", 0.5));
        s.checks.push(Check::record("s0.tui_idle_cpu", "TUI CPU, idle (% of one core)", samples.cpu_pct("tui", from, to).0, "%"));
        s.notes.push(format!("tasktrail bench:\n```\n{}```", bench));
        s.secs = started.elapsed().as_secs_f64();
        drop(samples);
        runs.push(s);
        opts.done_with(&world);
    }
    let s = super::combine(runs);
    report::write(&dir, &s)?;
    Ok(vec![dir])
}

/// One S1 run at one board size.
fn s1_once(opts: &Opts, cards: usize) -> Result<(Summary, PathBuf)> {
    let (world, seeded) = opts.seeded("s1", cards, 1, 10)?;
    let dir = report::run_dir(&opts.results, "s1", cards, &super::commit());
    let mut s = summary(opts, "s1", &format!("The board at {cards} cards"), cards, &world);
    s.notes.push(format!("Seeded {} cards in {:.1} s: {:?}", seeded.cards, seeded.secs, seeded.per_board));
    let started = Instant::now();
    // A Worker that streams later uses the `normal` profile (it outlives the idle wait).
    let env = vec![("FAKE_PROFILE".to_string(), "normal".to_string()), ("FAKE_SCALE".to_string(), format!("{}", opts.scale))];
    let mut rig = Rig::new(&world, &dir, env)?;
    let small = cards <= 10;

    // Cold: the TUI starts the daemon.
    rig.start_tui()?;
    let cold = rig.wait_board(Duration::from_secs(120))? * 1000.0;
    rig.quit_tui();
    std::thread::sleep(Duration::from_millis(500));
    // Warm: the daemon is running and has the project.
    rig.start_tui()?;
    let warm = rig.wait_board(Duration::from_secs(60))? * 1000.0;
    if let Some(t) = rig.tui.as_mut() {
        t.settle(Duration::from_millis(200), Duration::from_secs(5));
    }
    s.checks.push(Check::under("s1.board_cold_ms", "Start → board, daemon not running", Some(cold), "ms", if small { 300.0 } else { 2000.0 }).note(if small || cards == 10_000 { "" } else { "10,000-card mark" }));
    s.checks.push(Check::under("s1.board_warm_ms", "Start → board, daemon running", Some(warm), "ms", if small { 100.0 } else { 500.0 }).note(if small || cards == 10_000 { "" } else { "10,000-card mark" }));

    crate::say!("Cold start {:.0} ms, warm start {:.0} ms", cold, warm);

    // The scripted session.
    crate::say!("Typing on the board: {} j/k presses, h/l, a filter, opening cards, reordering", opts.keys);
    let k0 = rig.at();
    let pause = |n: usize| std::thread::sleep(Duration::from_millis(150 + (n as u64 * 37) % 250));
    for i in 0..opts.keys {
        let k = if i % 10 == 9 { "k" } else { "j" };
        rig.key(&format!("move {k}"), k.as_bytes())?;
        pause(i);
    }
    for i in 0..10 {
        rig.key("board l", b"l")?;
        pause(i);
    }
    for i in 0..10 {
        rig.key("board h", b"h")?;
        pause(i);
    }
    let f0 = rig.at();
    rig.key("filter /", b"/")?;
    for (i, c) in "invoice".chars().enumerate() {
        rig.key("filter letter", c.to_string().as_bytes())?;
        pause(i);
    }
    for i in 0..7 {
        rig.key("filter letter", &key_bytes("Backspace"))?;
        pause(i);
    }
    let f1 = rig.at();
    rig.key("filter end", &key_bytes("Esc"))?;
    rig.key("filter clear", &key_bytes("Esc"))?;
    for i in 0..5 {
        rig.key("open card", &key_bytes("Enter"))?;
        pause(i);
        rig.key("close card", &key_bytes("Esc"))?;
        pause(i);
    }
    for i in 0..5 {
        rig.key("reorder J", b"J")?;
        pause(i);
        rig.key("reorder K", b"K")?;
        pause(i);
    }
    for i in 0..3 {
        rig.key("priority !", b"!")?;
        pause(i);
    }
    let k1 = rig.at();
    let all = rig.key_ms(k0, k1, |_| true);
    crate::say!("Typed {} keys: p95 {} ms", all.len(), pct(&all, 0.95).map(report::fmt).unwrap_or_else(|| "-".into()));
    let moves = rig.key_ms(k0, k1, |k| k.starts_with("move") || k.starts_with("board"));
    let letters = rig.key_ms(f0, f1, |k| k == "filter letter");
    s.checks.push(Check::under("s1.key_p95_ms", "Key → frame on the board, p95 (all keys)", pct(&all, 0.95), "ms", 16.0));
    s.checks.push(Check::under("s1.key_max_ms", "Key → frame on the board, max", max(&all), "ms", 50.0));
    s.checks.push(Check::under("s1.move_p95_ms", "Moving the selection (j, k, h, l), p95", pct(&moves, 0.95), "ms", 16.0));
    s.checks.push(Check::under("s1.filter_p95_ms", "Typing a filter, per letter, p95", pct(&letters, 0.95), "ms", 16.0));
    let handle: Vec<f64> = rig.frame_lines("key", k0, k1).iter().map(|l| l.us / 1000.0).collect();
    let cols: Vec<f64> = rig.frame_lines("columns", k0, k1).iter().map(|l| l.us / 1000.0).collect();
    let draw: Vec<f64> = rig.frame_lines("draw", k0, k1).iter().map(|l| l.us / 1000.0).collect();
    s.checks.push(Check::record("s1.tui_key_handle_p95_ms", "In the TUI: handling a key, p95", pct(&handle, 0.95), "ms"));
    s.checks.push(Check::record("s1.tui_columns_p95_ms", "In the TUI: building the board view once, p95", pct(&cols, 0.95), "ms"));
    s.checks.push(Check::record("s1.tui_draw_p95_ms", "In the TUI: drawing a frame, p95", pct(&draw, 0.95), "ms"));
    let per_key = if handle.is_empty() { None } else { Some(rig.frame_lines("columns", k0, k1).len() as f64 / handle.len() as f64) };
    s.checks.push(Check::at_most("s1.columns_per_key", "Board views built per key press", per_key, "×", 1.0));
    // PLAN-34 34.3.9: a key that only moves the selection builds nothing.
    let moves_handled = rig.frame_lines("key", k0, f0).len();
    let per_move = (moves_handled > 0).then(|| rig.frame_lines("columns", k0, f0).len() as f64 / moves_handled as f64);
    s.checks.push(Check::at_most("s1.columns_per_cursor_key", "Board views built per cursor key (j, k, h, l)", per_move, "×", 0.0));
    // Tiles built per frame: only what fits, plus 2 per column.
    let tiles = rig.frame_lines("tiles", k0, k1);
    let field = |l: &super::rig::MLine, k: &str| l.fields.get(k).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    let over = tiles.iter().filter(|l| field(l, "built") > field(l, "shown") + 2.0 * field(l, "columns")).count();
    let most = tiles.iter().map(|l| field(l, "built")).fold(0.0, f64::max);
    s.checks.push(Check::at_most("s1.tiles_over_screen", "Frames that built more tiles than fit (plus 2 per column)", (!tiles.is_empty()).then_some(over as f64), "", 0.0).note(format!("{} frames, at most {most:.0} tiles built in one", tiles.len())));

    // PLAN-37 37.2: picking cards with m and moving them together, from the column the
    // keys above end on (To do on the seeded board): 20 picked one by one, then the rest of
    // the column (a) to the next one, each as one MoveCards. To do → Planning asks about
    // the Planners: m only moves them; Esc ends a move mode the question didn't need. The
    // longest loop event (s1.ci_loop_max_ms) covers the batches.
    crate::say!("Picking cards with m: 20 one by one, then a whole column");
    let b0 = rig.at();
    rig.key("pick m", b"m")?;
    for i in 0..19 {
        rig.key("pick j", b"j")?;
        rig.key("pick space", b" ")?;
        pause(i);
    }
    for (way, all) in [("20", false), ("column", true)] {
        if all {
            rig.key("pick column", b"h")?;
            rig.key("pick m", b"m")?;
            rig.key("pick all", b"a")?;
        }
        rig.key("pick target", &key_bytes("Right"))?;
        rig.key(&format!("pick enter {way}"), &key_bytes("Enter"))?;
        std::thread::sleep(Duration::from_millis(500));
        rig.key("pick only move", b"m")?;
        rig.key("pick end", &key_bytes("Esc"))?;
        std::thread::sleep(Duration::from_secs(3));
    }
    let b1 = rig.at();
    let picks = rig.key_ms(b0, b1, |k| matches!(k, "pick j" | "pick space" | "pick all" | "pick target"));
    s.checks.push(Check::record("s1.pick_key_p95_ms", "Picking cards to move (j, Space, a, ←→), p95", pct(&picks, 0.95), "ms"));
    let enters = rig.key_ms(b0, b1, |k| k.starts_with("pick enter") || k == "pick only move");
    s.checks.push(Check::record("s1.batch_move_max_ms", "Moving the picked cards (Enter, or m at the question), longest key → frame", max(&enters), "ms"));

    // `tasktrail -f` for 20 ids, and cards added through the CLI.
    crate::say!("`tasktrail -f` for 20 cards, then {} cards added through the CLI", opts.adds);
    let mut finds = Vec::new();
    for i in 0..20 {
        let id = format!("TT-{}", 1 + (i * 7919) % cards.max(1));
        let t = Instant::now();
        let _ = world.command("tasktrail").args(["-f", &id]).current_dir(world.repo()).output();
        finds.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    s.checks.push(Check::record("s1.find_median_ms", "`tasktrail -f <id>`, median of 20", median(&finds), "ms"));
    let mut adds = Vec::new();
    for i in 0..opts.adds {
        let t = Instant::now();
        let _ = world.tasktrail(&["task", "add", &format!("Load-test add {i}")]);
        adds.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    s.checks.push(Check::under("s1.add_p95_ms", &format!("One card added through the CLI ({} adds), p95", opts.adds), pct(&adds, 0.95), "ms", 200.0));
    // Each CLI call opens the project, and the daemon re-checks the cards' branches with
    // git: wait until it has no git left running, so the idle numbers are idle.
    crate::say!("Waiting for the daemon's git checks to finish");
    let settle = Instant::now();
    let mut quiet_since: Option<Instant> = None;
    let mut most_children = 0usize;
    while settle.elapsed() < Duration::from_secs(1200) {
        let kids = world.daemon_pid().map(|d| crate::sample::tree(d, &crate::sample::parents()).len().saturating_sub(1)).unwrap_or(0);
        most_children = most_children.max(kids);
        if kids == 0 {
            if quiet_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(5) {
                break;
            }
        } else {
            quiet_since = None;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let settled = settle.elapsed().as_secs_f64() - 5.0;
    s.checks.push(Check::record("s1.settle_after_adds_s", "After the adds: until the daemon's git checks are done", Some(settled.max(0.0)), "s").note(format!("up to {most_children} processes under the daemon at once")));

    // Idle with the board open.
    let i0 = rig.at();
    crate::progress::wait(Duration::from_secs(opts.idle_secs), "Board open and idle");
    let i1 = rig.at();

    // The same while one card's Worker streams output (the board open, not its window).
    let watch = crate::watch::Watch::connect(&world.repo(), Duration::from_secs(60))?;
    let card = seeded.plan_ready.first().cloned();
    let mut streamed = false;
    if let Some(card) = &card {
        crate::say!("Approving {card} so its Worker streams output");
        watch.approve(card);
        streamed = watch.until(Duration::from_secs(120), "the Worker to run", |l| l.slots_running() >= 1).is_ok();
    }
    if !streamed {
        crate::say!("The Worker didn't start within 2 minutes; going on without it");
    }
    let w0 = rig.at();
    crate::progress::wait(Duration::from_secs(opts.idle_secs), "Board open while one Worker streams");
    let w1 = rig.at();
    drop(watch);
    rig.finish()?;

    // The numbers.
    let samples = rig.sampler.data.lock().unwrap();
    s.checks.push(Check::under("s1.daemon_idle_mb", "Daemon memory, project open, idle", samples.mem_mb("daemon", i0, i1).0, "MB", if small { 15.0 } else { 80.0 }));
    s.checks.push(Check::under("s1.tui_mb", "TUI memory", samples.mem_mb("tui", k0, i1).0, "MB", if small { 30.0 } else { 100.0 }));
    s.checks.push(Check::under("s1.daemon_idle_cpu", &format!("Daemon CPU, idle {} s (% of one core)", opts.idle_secs), samples.cpu_pct("daemon", i0, i1).0, "%", 0.5));
    s.checks.push(Check::record("s1.tui_idle_cpu", "TUI CPU, idle (% of one core)", samples.cpu_pct("tui", i0, i1).0, "%"));
    s.checks.push(Check::record("s1.daemon_stream_cpu", "Daemon CPU while one Worker streams (% of one core)", samples.cpu_pct("daemon", w0, w1).0, "%").note(if streamed { "" } else { "the Worker didn't start" }));
    s.checks.push(Check::record("s1.tui_stream_cpu", "TUI CPU while one Worker streams, board open", samples.cpu_pct("tui", w0, w1).0, "%"));
    let charts = [("daemon MB", samples.of("daemon", 0.0, f64::MAX).iter().map(|r| r.rss as f64 / 1_048_576.0).collect::<Vec<_>>()), ("tui MB", samples.of("tui", 0.0, f64::MAX).iter().map(|r| r.rss as f64 / 1_048_576.0).collect())];
    drop(samples);
    for (name, v) in charts {
        s.charts.insert(name.into(), crate::stats::spark(&v, 60));
    }
    let key_series: Vec<f64> = rig.keys.iter().filter_map(|(_, k)| k.ms).collect();
    s.charts.insert("key ms".into(), crate::stats::spark(&key_series, 60));

    let ev: Vec<f64> = rig.metric_lines("event", 0.0, f64::MAX).iter().map(|l| l.us / 1000.0).collect();
    s.checks.push(Check::under("s1.loop_p99_ms", "Daemon event loop: one event, p99", pct(&ev, 0.99), "ms", 20.0));
    s.checks.push(Check::under("s1.loop_max_ms", "Daemon event loop: one event, max", max(&ev), "ms", 100.0));
    let (slow, note) = rig.slow_events(0.0, f64::MAX);
    s.checks.push(Check::record("s1.loop_over_50ms", "Daemon loop events over 50 ms", Some(slow as f64), ""));
    s.notes.extend(note);
    let (on_loop, note) = rig.git_on_loop(0.0, f64::MAX);
    s.checks.push(Check::record("s1.git_on_loop", "Git processes started on the daemon's loop", Some(on_loop as f64), ""));
    s.notes.extend(note);
    // PLAN-34 34.3.9: the full branch check, start to end, on the job itself.
    let checks: Vec<f64> = rig.branch_checks(0.0, f64::MAX, None).iter().map(|l| l.us / 1000.0).collect();
    s.checks.push(Check::under("s1.branch_check_max_ms", "Full branch check, start to end (longest)", max(&checks), "ms", 1000.0).note(format!("{} checks", checks.len())));
    // The CI job's Linux-only gates (PLAN-34 pick 10), against this machine, not the PC.
    s.checks.push(Check::under("s1.ci_key_p95_ms", "CI gate (Linux): key → frame p95", pct(&all, 0.95), "ms", 30.0));
    s.checks.push(Check::under("s1.ci_loop_max_ms", "CI gate (Linux): longest loop event", max(&ev), "ms", 250.0));
    let worst = rig.metric_lines("event", 0.0, f64::MAX).into_iter().max_by(|a, b| a.us.total_cmp(&b.us));
    if let Some(w) = worst {
        s.notes.push(format!("Longest event on the daemon's loop: {} ({:.1} ms).", w.fields.get("kind").cloned().unwrap_or_default(), w.us / 1000.0));
    }
    let cw: Vec<f64> = rig.metric_lines("card_write", 0.0, f64::MAX).iter().map(|l| l.us / 1000.0).collect();
    let bw: Vec<f64> = rig.metric_lines("boards_write", 0.0, f64::MAX).iter().map(|l| l.us / 1000.0).collect();
    s.checks.push(Check::under("s1.card_write_p95_ms", "`card.json` write, p95", pct(&cw, 0.95), "ms", 5.0));
    s.checks.push(Check::under("s1.boards_write_p95_ms", "`boards.json` write, p95", pct(&bw, 0.95), "ms", 20.0));
    let load: Vec<f64> = rig.metric_lines("project_load", 0.0, f64::MAX).iter().map(|l| l.us / 1000.0).collect();
    s.checks.push(Check::record("s1.project_load_ms", "Daemon reads the project from disk (first open)", load.first().copied(), "ms"));
    let opened = rig.metric_lines("project_opened", 0.0, f64::MAX);
    let bytes = opened.iter().filter_map(|l| l.fields.get("bytes")?.parse::<f64>().ok()).fold(0.0, f64::max);
    s.checks.push(Check::under("s1.board_json_mb", "Board sent on open: one JSON line", (bytes > 0.0).then_some(bytes / 1_048_576.0), "MB", 8.0));
    // As seeded: the 200 cards added later aren't the board being measured.
    let (data_bytes, data_files) = (seeded.data_bytes, seeded.data_files);
    s.checks.push(Check::under("s1.data_mb", "Data folder on disk", Some(data_bytes as f64 / 1_048_576.0), "MB", 200.0).note(format!("{data_files} files, {:.1} KB a card", data_bytes as f64 / 1024.0 / cards.max(1) as f64)));
    s.secs = started.elapsed().as_secs_f64();
    opts.done_with(&world);
    Ok((s, dir))
}

/// S1 at every size in `opts.sizes` (or `opts.cards` alone), then the growth curve.
pub fn s1(opts: &Opts) -> Result<Vec<PathBuf>> {
    let sizes = if opts.sizes.is_empty() { vec![opts.cards] } else { opts.sizes.clone() };
    let mut dirs = Vec::new();
    let mut by_size: Vec<(usize, Summary)> = Vec::new();
    for &n in &sizes {
        let mut runs = Vec::new();
        let mut dir = PathBuf::new();
        let runs_n = opts.repeat.max(1);
        for i in 1..=runs_n {
            crate::say!("S1 at {n} cards, run {i} of {runs_n}");
            let (s, d) = s1_once(opts, n)?;
            if !dir.as_os_str().is_empty() {
                let _ = std::fs::remove_dir_all(&dir);
            }
            dir = d;
            runs.push(s);
        }
        let s = super::combine(runs);
        report::write(&dir, &s)?;
        dirs.push(dir);
        by_size.push((n, s));
    }
    if by_size.len() > 1 {
        dirs.push(growth(&opts.results, &by_size)?);
    }
    Ok(dirs)
}

/// The growth curve from S1 runs at several sizes (`tasktrail-load growth` reads them
/// back from their folders); the folder it was written to.
pub fn growth(results: &std::path::Path, by_size: &[(usize, Summary)]) -> Result<PathBuf> {
    let mut by_size = by_size.to_vec();
    by_size.sort_by_key(|(n, _)| *n);
    let base = by_size.iter().find(|(n, _)| *n <= 10).or(by_size.first()).cloned();
    let (bn, b) = base.ok_or_else(|| anyhow::anyhow!("no S1 runs"))?;
    let get = |s: &Summary, key: &str| s.checks.iter().find(|c| c.key == key).and_then(|c| c.value);
    let mut g = Summary { scenario: "s1-growth".into(), title: "The board's growth with its size".into(), cards: by_size.last().map(|(n, _)| *n).unwrap_or(0), ..b.clone() };
    g.checks.clear();
    g.charts.clear();
    g.notes = vec![format!("Each size against the {bn}-card board. PLAN-33 33.3.5: 10,000 cards no more than 2× the 10-card time for any key.")];
    for (n, s) in &by_size {
        for (key, what) in [("s1.key_p95_ms", "key p95"), ("s1.board_warm_ms", "board warm"), ("s1.board_cold_ms", "board cold"), ("s1.tui_columns_p95_ms", "board view build"), ("s1.add_p95_ms", "CLI add p95"), ("s1.tui_mb", "TUI memory"), ("s1.daemon_idle_mb", "daemon memory")] {
            g.checks.push(Check::record(&format!("growth.{n}.{key}"), &format!("{n} cards: {what}"), get(s, key), if key.ends_with("mb") { "MB" } else { "ms" }));
        }
    }
    if let (Some((_, top)), Some(b10)) = (by_size.last(), get(&b, "s1.key_p95_ms")) {
        let ratio = get(top, "s1.key_p95_ms").map(|v| v / b10.max(0.001));
        g.checks.push(Check::under("growth.key_ratio", "Largest board's key p95 ÷ the small board's", ratio, "×", 2.0));
    }
    let dir = report::run_dir(results, "s1-growth", g.cards, &super::commit());
    report::write(&dir, &g)?;
    Ok(dir)
}

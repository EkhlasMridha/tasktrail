//! `tasktrail bench`: measures build step 1 against the performance targets
//! (PLAN.md, section 2 and section 7). Uses a `cmd.exe` session, so no Claude usage.

use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use tasktrail_client::conn::{self, Connected};
use tasktrail_client::term::TermView;
use tasktrail_proto::{self as proto, ClientKind, ClientMsg, DaemonMsg, DaemonStatus, SessionId};

const COLS: u16 = 120;
const ROWS: u16 = 40;
const KEY_SAMPLES: usize = 40;

pub fn run(lines: u32) -> Result<()> {
    let rt = crate::runtime()?;
    rt.block_on(bench(lines))
}

async fn bench(lines: u32) -> Result<()> {
    let t = Instant::now();
    let mut c = conn::connect(ClientKind::Ui, "bench", true).await?;
    wait_for(&mut c, Duration::from_secs(5), |m| matches!(m, DaemonMsg::Welcome { .. })).await?;
    let connect = t.elapsed();
    println!(
        "connect to daemon{}: {}",
        if c.started_daemon { " (cold start)" } else { " (already running)" },
        ms(connect)
    );

    let before = status(&mut c).await?;

    let shell = if cfg!(windows) { "cmd.exe" } else { "sh" };
    let cmd = if cfg!(windows) {
        vec![shell.to_string(), "/q".into(), "/k".into(), "prompt $G".into()]
    } else {
        vec![shell.to_string()]
    };
    c.link.send(ClientMsg::StartSession { cmd: Some(cmd), cwd: None, title: "bench".into(), cols: COLS, rows: ROWS, project: None });
    let session = match wait_for(&mut c, Duration::from_secs(10), |m| {
        matches!(m, DaemonMsg::SessionStarted { .. } | DaemonMsg::Error { .. })
    })
    .await?
    {
        DaemonMsg::SessionStarted { info } => info.id,
        DaemonMsg::Error { message } => bail!("starting the session failed: {message}"),
        _ => unreachable!(),
    };

    let mut view = TermView::default();
    c.link.send(ClientMsg::Attach { session: session.clone() });
    wait_screen(&mut c, &session, &mut view, Duration::from_secs(10), |v| v.text().contains('>')).await?;

    // Key → screen: the time from sending a key to receiving the changed row, through
    // the daemon, ConPTY and the shell's echo. The TUI's own drawing adds well under 1 ms.
    let mut samples = Vec::with_capacity(KEY_SAMPLES * 2);
    for i in 0..KEY_SAMPLES {
        let ch = (b'a' + (i % 26) as u8) as char;
        for data in [ch.to_string(), "\x7f".to_string()] {
            // Keys come at least ~30 ms apart even when typing fast; sending the next one
            // the instant the echo arrives would measure output-burst merging instead.
            tokio::time::sleep(Duration::from_millis(30)).await;
            let t = Instant::now();
            c.link.send(ClientMsg::TermInput { session: session.clone(), data });
            wait_rows(&mut c, &session, &mut view, Duration::from_secs(5)).await?;
            samples.push(t.elapsed());
        }
    }
    samples.sort();
    let pct = |p: f64| samples[((samples.len() - 1) as f64 * p) as usize];
    println!(
        "key → screen update ({} keys): median {}, p95 {}, max {}   (target < 16 ms)",
        samples.len(),
        ms(pct(0.5)),
        ms(pct(0.95)),
        ms(*samples.last().unwrap())
    );

    // Fill the scrollback, then measure memory and reattaching.
    let t = Instant::now();
    let fill = if cfg!(windows) {
        format!("for /L %i in (1,1,{lines}) do @echo line %i: the quick brown fox jumps over the lazy dog 0123456789\r")
    } else {
        format!("for i in $(seq 1 {lines}); do echo \"line $i: the quick brown fox jumps over the lazy dog\"; done\n")
    };
    c.link.send(ClientMsg::TermInput { session: session.clone(), data: fill });
    let done = format!("line {lines}:");
    wait_screen(&mut c, &session, &mut view, Duration::from_secs(120), |v| v.text().contains(&done)).await?;
    println!("printed {lines} lines in {}", ms(t.elapsed()));

    let after = status(&mut c).await?;
    let per_session = after.memory_bytes.saturating_sub(before.memory_bytes);
    println!(
        "daemon memory: {} before the session, {} with it   (targets: idle < 15 MB)",
        mb(before.memory_bytes),
        mb(after.memory_bytes)
    );
    println!("one session with {lines} lines of output: +{}   (target < 5 MB)", mb(per_session));

    c.link.send(ClientMsg::Detach { session: session.clone() });
    let t = Instant::now();
    c.link.send(ClientMsg::Attach { session: session.clone() });
    let grid = wait_for(&mut c, Duration::from_secs(5), |m| matches!(m, DaemonMsg::TermGrid { .. })).await?;
    let reattach = t.elapsed();
    println!(
        "reattach (full {COLS}x{ROWS} screen, {} bytes): {}   (target < 50 ms)",
        proto::encode(&grid).len(),
        ms(reattach)
    );

    c.link.send(ClientMsg::KillSession { session: session.clone() });
    wait_for(&mut c, Duration::from_secs(10), |m| {
        matches!(m, DaemonMsg::SessionChanged { info } if info.id == session && !info.status.is_running())
    })
    .await
    .ok();
    println!("session stopped; the daemon exits by itself once nothing runs and no window is open");
    Ok(())
}

async fn status(c: &mut Connected) -> Result<DaemonStatus> {
    c.link.send(ClientMsg::Status);
    match wait_for(c, Duration::from_secs(5), |m| matches!(m, DaemonMsg::Status(_))).await? {
        DaemonMsg::Status(s) => Ok(s),
        _ => unreachable!(),
    }
}

/// Waits for the first message matching `pred`. `SessionChanged` for exits is only
/// visible to UI clients, so tools match on what they receive.
async fn wait_for(
    c: &mut Connected,
    timeout: Duration,
    pred: impl Fn(&DaemonMsg) -> bool,
) -> Result<DaemonMsg> {
    tokio::time::timeout(timeout, async {
        while let Some(m) = c.inbox.recv().await {
            if pred(&m) {
                return Ok(m);
            }
        }
        bail!("connection closed")
    })
    .await
    .context("timed out")?
}

async fn wait_rows(c: &mut Connected, session: &SessionId, view: &mut TermView, timeout: Duration) -> Result<()> {
    let m = wait_for(c, timeout, |m| {
        matches!(m, DaemonMsg::TermRows { session: s, .. } | DaemonMsg::TermGrid { session: s, .. } if s == session)
    })
    .await?;
    apply(view, m);
    Ok(())
}

async fn wait_screen(
    c: &mut Connected,
    session: &SessionId,
    view: &mut TermView,
    timeout: Duration,
    done: impl Fn(&TermView) -> bool,
) -> Result<()> {
    let deadline = Instant::now() + timeout;
    while !done(view) {
        let left = deadline.checked_duration_since(Instant::now()).context("timed out waiting for the screen")?;
        wait_rows(c, session, view, left).await?;
    }
    Ok(())
}

fn apply(view: &mut TermView, m: DaemonMsg) {
    match m {
        DaemonMsg::TermGrid { cols, rows, lines, cursor, .. } => view.set_full(cols, rows, lines, cursor),
        DaemonMsg::TermRows { rows, cursor, .. } => view.apply_rows(rows, cursor),
        _ => {}
    }
}

fn ms(d: Duration) -> String {
    format!("{:.1} ms", d.as_secs_f64() * 1000.0)
}

fn mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1_048_576.0)
}

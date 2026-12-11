//! Small one-shot commands: `hook`, `daemon status`, `daemon stop`.

use std::io::Read;
use std::time::Duration;

use anyhow::{Context, Result};
use tasktrail_client::conn::{self, Connected};
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg};

const TOOL_TIMEOUT: Duration = Duration::from_secs(3);

/// Forwards a Claude Code hook event to the daemon. Never fails loudly: a hook that errors
/// would show up in the user's Claude session, so problems are only reported on stderr
/// and the exit code stays 0.
pub fn hook() -> Result<()> {
    let Ok(session) = std::env::var("TASKTRAIL_SESSION") else {
        return Ok(()); // Not one of TaskTrail's sessions.
    };
    let mut raw = String::new();
    let _ = std::io::stdin().take(4 * 1024 * 1024).read_to_string(&mut raw);
    let payload: serde_json::Value = serde_json::from_str(&raw).unwrap_or(serde_json::Value::Null);
    let event = payload["hook_event_name"].as_str().unwrap_or("Unknown").to_string();

    let rt = crate::runtime()?;
    let result = rt.block_on(async {
        tokio::time::timeout(TOOL_TIMEOUT, async {
            let mut c = conn::connect(ClientKind::Tool, "hook", false).await?;
            c.link.send(ClientMsg::HookEvent { session, event, payload });
            round_trip(&mut c).await
        })
        .await
        .context("the daemon did not answer")?
    });
    if let Err(e) = result {
        eprintln!("tasktrail hook: {e:#}");
    }
    Ok(())
}

pub fn daemon_status() -> Result<()> {
    let rt = crate::runtime()?;
    rt.block_on(async {
        let mut c = match conn::connect(ClientKind::Tool, "status", false).await {
            Ok(c) => c,
            Err(_) => {
                println!("The TaskTrail daemon is not running.");
                return Ok(());
            }
        };
        c.link.send(ClientMsg::Status);
        let status = tokio::time::timeout(TOOL_TIMEOUT, async {
            while let Some(msg) = c.inbox.recv().await {
                if let DaemonMsg::Status(s) = msg {
                    return Some(s);
                }
            }
            None
        })
        .await
        .ok()
        .flatten()
        .context("the daemon did not answer")?;
        println!("TaskTrail daemon: running (pid {})", status.pid);
        println!("  up for:           {} s", status.uptime_secs);
        println!("  open windows:     {}", status.ui_clients);
        println!("  running sessions: {}", status.sessions);
        println!("  memory:           {:.1} MB", status.memory_bytes as f64 / 1_048_576.0);
        Ok(())
    })
}

pub fn daemon_stop() -> Result<()> {
    let rt = crate::runtime()?;
    rt.block_on(async {
        let mut c = match conn::connect(ClientKind::Tool, "stop", false).await {
            Ok(c) => c,
            Err(_) => {
                println!("The TaskTrail daemon is not running.");
                return Ok(());
            }
        };
        c.link.send(ClientMsg::Shutdown);
        // The daemon closes the connection when it exits.
        let _ = tokio::time::timeout(TOOL_TIMEOUT, async { while c.inbox.recv().await.is_some() {} }).await;
        println!("TaskTrail daemon stopped.");
        Ok(())
    })
}

/// Waits until the daemon has handled everything sent so far.
pub async fn round_trip(c: &mut Connected) -> Result<()> {
    let id = 0x5eed;
    c.link.send(ClientMsg::Ping { id });
    while let Some(msg) = c.inbox.recv().await {
        if matches!(msg, DaemonMsg::Pong { id: got } if got == id) {
            return Ok(());
        }
    }
    anyhow::bail!("connection closed")
}

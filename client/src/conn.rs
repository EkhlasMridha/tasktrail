//! Connection to the daemon: starts it when needed, then moves messages both ways.

use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use interprocess::local_socket::tokio::{prelude::*, Stream};
use interprocess::local_socket::GenericNamespaced;
use tasktrail_proto::{self as proto, ClientKind, ClientMsg, DaemonMsg};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// How long to wait for a freshly started daemon to answer.
const START_TIMEOUT: Duration = Duration::from_secs(5);

/// Sends messages to the daemon. Cheap to clone.
#[derive(Clone)]
pub struct Link {
    out: mpsc::UnboundedSender<ClientMsg>,
}

impl Link {
    /// Queues a message; it is written in the background. Returns false once the
    /// connection is gone.
    pub fn send(&self, msg: ClientMsg) -> bool {
        self.out.send(msg).is_ok()
    }
}

pub struct Connected {
    pub link: Link,
    pub inbox: mpsc::Receiver<DaemonMsg>,
    /// True when this call started the daemon.
    pub started_daemon: bool,
}

/// Connects to the daemon, starting it first when `start` is set and none is running.
/// Must run inside a Tokio runtime: the reader and writer are spawned on it.
pub async fn connect(kind: ClientKind, name: &str, start: bool) -> Result<Connected> {
    let (stream, started_daemon) = match try_connect().await {
        Ok(s) => (s, false),
        Err(_) if start => {
            spawn_daemon()?;
            (wait_for_daemon().await?, true)
        }
        Err(e) => return Err(e).context("the TaskTrail daemon is not running"),
    };

    let (out, mut out_rx) = mpsc::unbounded_channel::<ClientMsg>();
    let (in_tx, inbox) = mpsc::channel::<DaemonMsg>(4096);
    let stream = std::sync::Arc::new(stream);

    let write_stream = stream.clone();
    tokio::spawn(async move {
        let mut w = &*write_stream;
        let mut buf = Vec::with_capacity(4096);
        while let Some(first) = out_rx.recv().await {
            buf.clear();
            buf.extend_from_slice(&proto::encode(&first));
            while let Ok(more) = out_rx.try_recv() {
                buf.extend_from_slice(&proto::encode(&more));
            }
            if w.write_all(&buf).await.is_err() {
                break;
            }
        }
    });

    tokio::spawn(async move {
        let mut reader = BufReader::new(&*stream);
        let mut line = String::new();
        loop {
            line.clear();
            let read = tokio::select! {
                read = reader.read_line(&mut line) => read,
                // Nobody reads the inbox any more: close the connection, so the daemon
                // sees this client leave (otherwise it would wait for the process to end).
                _ = in_tx.closed() => break,
            };
            match read {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if let Ok(msg) = proto::decode::<DaemonMsg>(&line) {
                        if in_tx.send(msg).await.is_err() {
                            break;
                        }
                    }
                }
            }
        }
    });

    let link = Link { out };
    link.send(ClientMsg::Hello {
        kind,
        name: name.to_string(),
        version: proto::PROTOCOL_VERSION,
        session: std::env::var("TASKTRAIL_SESSION").ok().filter(|s| !s.is_empty() && kind == ClientKind::Tool),
        agent: kind == ClientKind::Tool && std::env::var("TASKTRAIL_ROLE").is_ok_and(|r| !r.is_empty()),
    });
    Ok(Connected { link, inbox, started_daemon })
}

async fn try_connect() -> Result<Stream> {
    let name = tasktrail_core::paths::pipe_name().to_ns_name::<GenericNamespaced>()?;
    Ok(Stream::connect(name).await?)
}

async fn wait_for_daemon() -> Result<Stream> {
    let deadline = Instant::now() + START_TIMEOUT;
    let mut delay = Duration::from_millis(5);
    loop {
        match try_connect().await {
            Ok(s) => return Ok(s),
            Err(e) if Instant::now() >= deadline => {
                return Err(e).context("the daemon was started but does not answer")
            }
            Err(_) => {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_millis(100));
            }
        }
    }
}

/// Starts `tasktraild` next to this executable, detached: no console window, and not
/// tied to this terminal, so closing the window leaves it (and its agents) running.
fn spawn_daemon() -> Result<()> {
    let exe = tasktrail_core::paths::sibling_exe("tasktraild");
    if !exe.exists() {
        bail!("{} not found", exe.display());
    }
    let mut cmd = std::process::Command::new(&exe);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Started by an agent's command, it isn't that agent's: nor is what it starts.
    for name in ["TASKTRAIL_SESSION", "TASKTRAIL_ROLE", "TASKTRAIL_CARD", "TASKTRAIL_PROJECT"] {
        cmd.env_remove(name);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        let base = DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;
        // Leave the terminal's job object if allowed, so the daemon outlives it.
        cmd.creation_flags(base | CREATE_BREAKAWAY_FROM_JOB);
        if cmd.spawn().is_ok() {
            return Ok(());
        }
        cmd.creation_flags(base);
    }
    cmd.spawn().with_context(|| format!("starting {}", exe.display()))?;
    Ok(())
}

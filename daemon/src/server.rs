//! The daemon's local socket: accepts front ends, hooks and tools, and moves JSON lines
//! between them and the event loop.

use std::sync::Arc;

use anyhow::{Context, Result};
use interprocess::local_socket::tokio::{prelude::*, Listener, Stream};
use interprocess::local_socket::{GenericNamespaced, ListenerOptions};
use tasktrail_proto::{self as proto, ClientMsg};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::state::{ClientId, Event};

/// Messages waiting to go to one client. A client that falls this far behind is dropped.
const OUTBOX: usize = 4096;

/// Starts listening, or returns `None` when another daemon already serves the pipe.
pub async fn listen() -> Result<Option<Listener>> {
    let name = tasktrail_core::paths::pipe_name();
    let ns = name.clone().to_ns_name::<GenericNamespaced>()?;
    if Stream::connect(ns.clone()).await.is_ok() {
        return Ok(None);
    }
    let options = ListenerOptions::new().name(ns);
    #[cfg(windows)]
    let options = {
        use interprocess::os::windows::local_socket::ListenerOptionsExt;
        use interprocess::os::windows::security_descriptor::SecurityDescriptor;
        // Only this user (the pipe's owner) and SYSTEM. The default would let every
        // account on the machine connect and read agent output.
        let sddl = widestring::U16CString::from_str("D:P(A;;GA;;;OW)(A;;GA;;;SY)")
            .expect("constant SDDL has no NUL");
        options.security_descriptor(SecurityDescriptor::deserialize(&sddl)?)
    };
    match options.create_tokio() {
        Ok(listener) => Ok(Some(listener)),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => Ok(None),
        Err(e) => Err(e).with_context(|| format!("listening on {name}")),
    }
}

/// The event loop's two ways in (PLAN-34 34.3.5 item 4): `control` carries what an agent
/// waits on (connections, hooks, `tasktrail agent`) and the keys typed into a live window, and is
/// always read first; `events` carries the rest, terminal output included.
#[derive(Clone)]
pub struct Lanes {
    pub events: mpsc::Sender<Event>,
    pub control: mpsc::Sender<Event>,
}

pub async fn accept_loop(listener: Listener, lanes: Lanes) {
    let mut next: ClientId = 1;
    loop {
        match listener.accept().await {
            Ok(conn) => {
                let id = next;
                next += 1;
                tokio::spawn(serve(conn, id, lanes.clone()));
            }
            Err(e) => warn!("accepting a connection failed: {e}"),
        }
    }
}

async fn serve(conn: Stream, client: ClientId, lanes: Lanes) {
    // `&Stream` reads and writes, so one shared stream serves both directions.
    let conn = Arc::new(conn);
    let (outbox, mut rx) = mpsc::channel::<Arc<[u8]>>(OUTBOX);
    let received = outbox.clone();
    // A connection comes in on the control lane, so its first message never waits behind
    // a thousand screen updates to be known.
    if lanes.control.send(Event::Connected { client, outbox }).await.is_err() {
        return;
    }

    let send_conn = conn.clone();
    let writer = tokio::spawn(async move {
        let mut send = &*send_conn;
        let mut buf = Vec::with_capacity(64 * 1024);
        while let Some(first) = rx.recv().await {
            // Write everything already queued in one go: fewer pipe writes.
            buf.clear();
            buf.extend_from_slice(&first);
            while buf.len() < 256 * 1024 {
                match rx.try_recv() {
                    Ok(more) => buf.extend_from_slice(&more),
                    Err(_) => break,
                }
            }
            if send.write_all(&buf).await.is_err() {
                break;
            }
        }
    });

    let mut reader = BufReader::new(&*conn);
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) if line.len() > proto::MAX_LINE => {
                warn!(client, "message too long, disconnecting");
                break;
            }
            Ok(_) => match proto::decode::<ClientMsg>(&line) {
                Ok(msg) => {
                    // Keys too: Ctrl+C must not wait behind the output it is to stop.
                    let control = matches!(msg, ClientMsg::Hello { .. } | ClientMsg::HookEvent { .. } | ClientMsg::AgentEvent { .. } | ClientMsg::TermInput { .. });
                    // "Got it" at once: the answer follows once the loop has handled it.
                    if matches!(msg, ClientMsg::AgentEvent { .. }) {
                        let _ = received.send(proto::encode(&tasktrail_proto::DaemonMsg::Received).into()).await;
                    }
                    let lane = if control { &lanes.control } else { &lanes.events };
                    if lane.send(Event::Message { client, msg }).await.is_err() {
                        break;
                    }
                }
                Err(e) => debug!(client, "bad message: {e}"),
            },
        }
    }
    // After its messages: the control lane is read first, so they are handled before this.
    let _ = lanes.events.send(Event::Disconnected { client }).await;
    writer.abort();
}

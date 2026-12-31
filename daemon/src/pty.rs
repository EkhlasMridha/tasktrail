//! Runs a program in a pseudo-terminal (ConPTY on Windows) and feeds its output to the
//! daemon's event loop. Reading, writing and waiting each get a small thread, because the
//! pty handles are blocking.

use std::io::{Read, Write};

use anyhow::{Context, Result};
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use tasktrail_proto::SessionId;
use tokio::sync::mpsc;

use crate::state::Event;

pub struct Pty {
    pub master: Box<dyn MasterPty + Send>,
    pub input: std::sync::mpsc::Sender<Vec<u8>>,
    pub killer: Box<dyn ChildKiller + Send + Sync>,
    pub pid: Option<u32>,
}

impl Pty {
    /// Stops the program and everything it started (a CLI's tool shells and servers keep
    /// running otherwise, and on Windows they hold the worktree folder). Off the event loop:
    /// `taskkill /T` takes a moment.
    pub fn stop(&mut self) {
        let mut killer = self.killer.clone_killer();
        let pid = self.pid;
        let _ = std::thread::Builder::new().name("pty-stop".into()).spawn(move || {
            if let Some(pid) = pid {
                tasktrail_setup::dev::kill_tree(pid);
            }
            let _ = killer.kill();
        });
    }
}

pub fn spawn(
    cmd: CommandBuilder,
    rows: u16,
    cols: u16,
    session: SessionId,
    events: mpsc::Sender<Event>,
) -> Result<Pty> {
    let pair = native_pty_system()
        .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
        .context("opening a pseudo-terminal")?;
    let mut child = pair.slave.spawn_command(cmd).context("starting the program")?;
    drop(pair.slave);
    let pid = child.process_id();
    let killer = child.clone_killer();
    let mut reader = pair.master.try_clone_reader()?;
    let mut writer = pair.master.take_writer()?;

    let out_events = events.clone();
    let out_session = session.clone();
    std::thread::Builder::new().name(format!("pty-read-{session}")).spawn(move || {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let event =
                        Event::PtyOutput { session: out_session.clone(), bytes: buf[..n].to_vec() };
                    // A bounded channel: a flood of output waits here instead of
                    // piling up in memory.
                    if out_events.blocking_send(event).is_err() {
                        break;
                    }
                }
            }
        }
    })?;

    let wait_session = session.clone();
    std::thread::Builder::new().name(format!("pty-wait-{session}")).spawn(move || {
        let code = child.wait().map(|s| s.exit_code()).unwrap_or(1);
        let _ = events.blocking_send(Event::PtyExited { session: wait_session, code });
    })?;

    let (input, input_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::Builder::new().name(format!("pty-write-{session}")).spawn(move || {
        while let Ok(mut bytes) = input_rx.recv() {
            // A paste comes as many keys: what already waits goes in one write.
            while let Some(more) = (bytes.len() < 4096).then(|| input_rx.try_recv().ok()).flatten() {
                bytes.extend(more);
            }
            if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                break;
            }
        }
    })?;

    Ok(Pty { master: pair.master, input, killer, pid })
}

//! The harness's own connection to the world's daemon: it drives the queue (approvals,
//! priorities) and writes down when each task was approved, got its worktree, started,
//! queued, moved and finished, for `tasks.csv` and the queue's pass marks.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use tasktrail_client::conn::{self, Link};
use tasktrail_proto::{AgentRole, ClientKind, ClientMsg, DaemonMsg, Priority, WorkChoice};

#[derive(Clone, Debug, Default)]
pub struct CardLog {
    pub approved: Option<f64>,
    pub worktree: Option<f64>,
    /// (when, board) each time its board changed.
    pub boards: Vec<(f64, String)>,
    pub home: String,
    /// (when, role, status label) each time an agent's status on the card changed.
    pub statuses: Vec<(f64, String, String)>,
    pub waits: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct SessLog {
    pub card: String,
    pub role: String,
    pub started: f64,
    pub ended: Option<f64>,
    pub statuses: Vec<(f64, String)>,
    pub running: bool,
}

#[derive(Clone, Debug, Default)]
pub struct WatchLog {
    /// Unix milliseconds at t = 0, to line up with the other logs.
    pub t0_ms: u128,
    pub cards: HashMap<String, CardLog>,
    pub sessions: BTreeMap<String, SessLog>,
    /// Each queue the daemon broadcast: (when, [(card, role)] in order).
    pub queues: Vec<(f64, Vec<(String, String)>)>,
    /// (when, card, role) the first time it showed in the queue (per stay).
    pub entered_queue: Vec<(f64, String, String)>,
    pub errors: Vec<(f64, String)>,
    pub opened: Option<f64>,
    pub limits: Vec<(f64, usize)>,
    pub board_cards: HashMap<String, Vec<String>>,
}

impl WatchLog {
    pub fn queue_now(&self) -> Vec<(String, String)> {
        self.queues.last().map(|(_, q)| q.clone()).unwrap_or_default()
    }

    /// Slot-taking agents running now (Workers, Reviewers, the user's own).
    pub fn slots_running(&self) -> usize {
        self.sessions.values().filter(|s| s.running && (s.role == "worker" || s.role == "reviewer")).count()
    }

    /// Cards (of `cards`) whose board is now `board`.
    pub fn count_on(&self, cards: &[String], board: &str) -> usize {
        cards.iter().filter(|c| self.cards.get(*c).is_some_and(|l| l.home == board)).count()
    }
}

pub struct Watch {
    pub link: Link,
    pub log: Arc<Mutex<WatchLog>>,
    pub project: String,
    pub t0: Instant,
    _rt: std::thread::JoinHandle<()>,
}

fn status_label(s: &tasktrail_proto::AgentStatus) -> String {
    let d = format!("{s:?}");
    d.split(|c: char| !c.is_alphanumeric()).next().unwrap_or_default().to_lowercase()
}

impl Watch {
    /// Connects (as a window, so it gets the board's changes) and opens the fixture's
    /// project. Waits for the board.
    pub fn connect(repo: &std::path::Path, timeout: Duration) -> Result<Watch> {
        let log = Arc::new(Mutex::new(WatchLog { t0_ms: crate::now_ms(), ..Default::default() }));
        let t0 = Instant::now();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(Link, String)>>();
        let l2 = log.clone();
        let path = repo.display().to_string();
        let handle = std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = ready_tx.send(Err(e.into()));
                    return;
                }
            };
            rt.block_on(async move {
                let deadline = Instant::now() + timeout;
                let mut c = loop {
                    match conn::connect(ClientKind::Ui, "tasktrail-load", false).await {
                        Ok(c) => break c,
                        Err(_) if Instant::now() < deadline => tokio::time::sleep(Duration::from_millis(50)).await,
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    }
                };
                c.link.send(ClientMsg::OpenProject { path });
                let mut sent = false;
                let mut ready = Some(ready_tx);
                let mut link = Some(c.link.clone());
                while let Some(m) = c.inbox.recv().await {
                    let at = t0.elapsed().as_secs_f64();
                    let mut log = l2.lock().unwrap();
                    match m {
                        DaemonMsg::ProjectOpened { project } => {
                            log.opened.get_or_insert(at);
                            for b in &project.boards {
                                log.board_cards.insert(b.id.clone(), b.card_ids.clone());
                            }
                            for card in &project.cards {
                                let e = log.cards.entry(card.id.clone()).or_default();
                                e.home = card.home_board.clone();
                                e.waits = card.waits.clone();
                            }
                            if !sent {
                                sent = true;
                                if let (Some(tx), Some(l)) = (ready.take(), link.take()) {
                                    let _ = tx.send(Ok((l, project.meta.id.clone())));
                                }
                            }
                        }
                        DaemonMsg::NoProject { reason, .. } => {
                            if let Some(tx) = ready.take() {
                                let _ = tx.send(Err(anyhow::anyhow!("no project: {reason}")));
                            }
                        }
                        DaemonMsg::BoardsChanged { boards, .. } => {
                            for b in &boards {
                                log.board_cards.insert(b.id.clone(), b.card_ids.clone());
                            }
                        }
                        DaemonMsg::CardChanged { card, .. } => {
                            let e = log.cards.entry(card.id.clone()).or_default();
                            if e.home != card.home_board {
                                e.boards.push((at, card.home_board.clone()));
                                e.home = card.home_board.clone();
                            }
                            e.waits = card.waits.clone();
                            for a in &card.agents {
                                let label = status_label(&a.status);
                                let role = a.role.key().to_string();
                                if e.statuses.iter().rev().find(|(_, r, _)| *r == role).map(|(_, _, s)| s.as_str()) != Some(label.as_str()) {
                                    e.statuses.push((at, role, label));
                                }
                            }
                        }
                        DaemonMsg::WorkDone { card, .. } => {
                            log.cards.entry(card).or_default().worktree.get_or_insert(at);
                        }
                        DaemonMsg::SessionStarted { info } | DaemonMsg::SessionChanged { info } => {
                            let role = info.role.map(|r| r.key().to_string()).unwrap_or_default();
                            let label = status_label(&info.status);
                            let running = info.status.is_running();
                            let s = log.sessions.entry(info.id.clone()).or_insert_with(|| SessLog { card: info.card.clone().unwrap_or_default(), role, started: at, ..Default::default() });
                            if s.statuses.last().map(|(_, l)| l) != Some(&label) {
                                s.statuses.push((at, label));
                            }
                            if s.running && !running {
                                s.ended.get_or_insert(at);
                            }
                            s.running = running;
                        }
                        DaemonMsg::SessionGone { session } => {
                            if let Some(s) = log.sessions.get_mut(&session) {
                                s.running = false;
                                s.ended.get_or_insert(at);
                            }
                        }
                        DaemonMsg::Queue { list } => {
                            let q: Vec<(String, String)> = list.iter().map(|w| (w.card.clone(), w.role.key().to_string())).collect();
                            let before = log.queue_now();
                            for item in &q {
                                if !before.contains(item) {
                                    log.entered_queue.push((at, item.0.clone(), item.1.clone()));
                                }
                            }
                            log.queues.push((at, q));
                        }
                        DaemonMsg::Limits { list } => {
                            let n = list.iter().map(|l| l.agents.len()).sum();
                            log.limits.push((at, n));
                        }
                        DaemonMsg::Error { message } => log.errors.push((at, message)),
                        _ => {}
                    }
                }
            });
        });
        let (link, project) = ready_rx.recv_timeout(timeout).context("the board didn't open for the harness")??;
        Ok(Watch { link, log, project, t0, _rt: handle })
    }

    pub fn at(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
    }

    /// Approves a plan-ready card the way `W` does: a new branch from main, the worktree
    /// made, and its Worker started (or queued).
    pub fn approve(&self, card: &str) {
        self.log.lock().unwrap().cards.entry(card.to_string()).or_default().approved = Some(self.at());
        let choice = WorkChoice::New { source: "main".into(), branch: format!("load/{card}"), prefix: "load".into() };
        self.link.send(ClientMsg::StartWork { project: self.project.clone(), card: card.to_string(), choice });
    }

    pub fn set_priority(&self, card: &str, high: bool) {
        let priority = if high { Priority::High } else { Priority::Normal };
        self.link.send(ClientMsg::SetCardPriority { project: self.project.clone(), card: card.to_string(), priority });
    }

    pub fn start_agent(&self, card: &str, role: AgentRole) {
        self.link.send(ClientMsg::StartAgent { project: self.project.clone(), card: card.to_string(), role, cols: 120, rows: 40 });
    }

    /// Waits until `pred` holds for the log; how long it took.
    pub fn until(&self, timeout: Duration, what: &str, pred: impl Fn(&WatchLog) -> bool) -> Result<f64> {
        let start = Instant::now();
        let mut tick = crate::progress::Every::new(Duration::from_secs(30));
        tick.due();
        loop {
            if pred(&self.log.lock().unwrap()) {
                return Ok(start.elapsed().as_secs_f64());
            }
            if tick.due() {
                let (running, queued) = {
                    let l = self.log.lock().unwrap();
                    (l.slots_running(), l.queue_now().len())
                };
                crate::say!("Still waiting for {what} ({}): {} running, {queued} waiting", crate::progress::clock(start.elapsed()), crate::progress::n(running, "agent"));
            }
            if start.elapsed() > timeout {
                bail!("timed out after {:.0} s waiting for {what}", timeout.as_secs_f64());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn snapshot(&self) -> WatchLog {
        self.log.lock().unwrap().clone()
    }
}

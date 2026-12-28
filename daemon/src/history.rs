//! What every agent did on a card (PLAN.md, 23.5): each run of an agent CLI is kept on
//! the card with its output, and the card keeps the hashes of its own commits.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use tasktrail_core::model::{now, AgentRecord, AgentRole, AgentStatus, CardMeta, CommitRecord, CommitRun, RunStart, SessionRecord};
use tasktrail_core::transcript::RunUsage;
use tasktrail_core::usage;
use tasktrail_proto::{CardId, DaemonMsg, ProjectId, SessionId};
use tracing::{info, warn};

use crate::projects::timeline;
use crate::state::{ClientId, Daemon, Event};

/// A session's raw output stops being kept past this size.
const RAW_LIMIT: u64 = 64 * 1024 * 1024;
/// The text of a log keeps at most this many screen rows (plus as many scrolled off).
const LOG_ROWS: usize = 4000;
/// The width an old session is read at when its own width is unknown.
const DEFAULT_COLS: u16 = 120;

/// A run whose tokens were read: an agent's, by its number, or Commit & log's, by when it
/// started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunRef {
    Agent(u32),
    Commit(u64),
}

/// Reads a run's tokens from its transcript. Not on the event loop.
fn read_usage(card: &CardMeta, run: RunRef) -> Option<RunUsage> {
    match run {
        RunRef::Agent(n) => usage::read_session(card, card.session(n)?),
        RunRef::Commit(at) => usage::read_commit_run(card.commit_log.iter().find(|r| r.started_at == at)?),
    }
}

/// A session's terminal output as it came, kept to read it back as text later.
pub(crate) struct RawLog {
    file: Option<std::io::BufWriter<std::fs::File>>,
    written: u64,
}

impl RawLog {
    pub(crate) fn open(path: &Path) -> Result<RawLog> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = std::fs::OpenOptions::new().create(true).append(true).open(path).with_context(|| format!("opening {}", path.display()))?;
        Ok(RawLog { file: Some(std::io::BufWriter::new(file)), written: 0 })
    }

    pub(crate) fn write(&mut self, bytes: &[u8]) {
        let Some(f) = &mut self.file else { return };
        if self.written + bytes.len() as u64 > RAW_LIMIT {
            let _ = f.write_all(b"\r\n\r\n[TaskTrail kept no more of this session's output: it is over 64 MB]\r\n");
            let _ = f.flush();
            self.file = None;
            return;
        }
        if f.write_all(bytes).is_err() {
            self.file = None;
            return;
        }
        self.written += bytes.len() as u64;
    }

    pub(crate) fn flush(&mut self) {
        if let Some(f) = &mut self.file {
            let _ = f.flush();
        }
    }
}

/// Raw terminal output as the text it showed, at the terminal's width: played on a tall
/// screen, so what an agent printed stays, and what it redrew shows once.
pub(crate) fn render(raw: &[u8], cols: u16) -> String {
    let cols = cols.clamp(20, 500);
    let lines = raw.iter().filter(|b| **b == b'\n').count();
    let rows = (lines + 2).clamp(24, LOG_ROWS);
    let mut parser = vt100::Parser::new(rows as u16, cols, rows);
    parser.process(raw);
    let mut out: Vec<String> = Vec::new();
    // What scrolled off the tall screen: its scrollback holds at most `rows` of it, so
    // the view can always be moved that far up.
    parser.set_scrollback(usize::MAX);
    let back = parser.screen().scrollback();
    if back > 0 {
        if back >= rows {
            out.push("[… earlier output not kept]".into());
        }
        out.extend(parser.screen().rows(0, cols).take(back));
        parser.set_scrollback(0);
    }
    out.extend(parser.screen().rows(0, cols));
    let mut text: Vec<String> = out.into_iter().map(|l| l.trim_end().to_string()).collect();
    while text.last().is_some_and(|l| l.is_empty()) {
        text.pop();
    }
    let mut s = text.join("\n");
    s.push('\n');
    s
}

/// Reads a session's raw output and writes its text next to it.
fn write_log(raw: &Path, log: &Path, cols: u16) -> Result<String> {
    let bytes = std::fs::read(raw).with_context(|| format!("reading {}", raw.display()))?;
    let text = render(&bytes, cols);
    tasktrail_core::store::write_atomic(log, text.as_bytes())?;
    Ok(text)
}

/// Writes an ended session's text log, then deletes its raw output, which nothing reads
/// once the log is there (PLAN-30, 30.16). When the log can't be written, the raw stays.
/// A raw that can't be deleted now (open elsewhere) goes in the next start's sweep.
fn finish_log(raw: &Path, log: &Path, cols: u16) -> Result<String> {
    let text = write_log(raw, log, cols)?;
    if let Err(e) = std::fs::remove_file(raw) {
        warn!(raw = %raw.display(), "raw output kept for now: {e}");
    }
    Ok(text)
}

/// The raw outputs of the ended runs `ended` that have their log: safe to delete.
fn ended_raws(dir: &Path, ended: &[u32]) -> Vec<PathBuf> {
    ended
        .iter()
        .map(|n| (dir.join(format!("{n}.raw")), dir.join(format!("{n}.log"))))
        .filter(|(raw, log)| raw.exists() && log.exists())
        .map(|(raw, _)| raw)
        .collect()
}

/// How an agent's run starts, for its record.
pub(crate) struct Began {
    pub(crate) start: RunStart,
    pub(crate) start_reason: Option<String>,
    pub(crate) instructions: Option<String>,
    /// The board it was given the card on.
    pub(crate) guest: Option<String>,
    pub(crate) capabilities: Option<tasktrail_core::capabilities::Capabilities>,
}

impl Daemon {
    /// Changes a card and, when `f` says it changed, saves it and tells the windows.
    pub(crate) fn edit_card(&mut self, project: &str, card: &str, f: impl FnOnce(&mut CardMeta) -> bool) -> Option<CardMeta> {
        let store = self.store.clone();
        let c = self.projects.get_mut(project)?.state.cards.get_mut(card)?;
        if !f(c) {
            return None;
        }
        let meta = c.clone();
        if let Err(e) = store.save_card(project, &meta) {
            warn!(card, "not saved: {e:#}");
        }
        self.notify(project, &[DaemonMsg::CardChanged { project: project.into(), card: meta.clone() }]);
        Some(meta)
    }

    /// A new agent run on the card: its record, and where its output goes. Returns its
    /// number.
    pub(crate) fn begin_run(&mut self, project: &str, card: &str, session: &SessionId, record: &AgentRecord, began: Began) -> u32 {
        let Began { start, start_reason, instructions, guest, capabilities } = began;
        let mut n = 0;
        self.edit_card(project, card, |c| {
            n = c.next_session();
            let round = Some(c.review_rounds + 1);
            c.sessions.push(SessionRecord {
                n,
                guest,
                role: record.role,
                provider: record.provider,
                model: record.model.clone(),
                session_id: record.session_id.clone(),
                started_at: record.started_at,
                ended_at: None,
                outcome: None,
                last: None,
                resumed: start != RunStart::Fresh,
                blocked: 0,
                moves: Vec::new(),
                transcript: None,
                usage: None,
                stats: None,
                start: Some(start),
                start_reason,
                capabilities,
                round,
                instructions,
            });
            true
        });
        let path = self.store.sessions_dir(project, card).join(format!("{n}.raw"));
        match RawLog::open(&path) {
            Ok(raw) => {
                if let Some(s) = self.sessions.get_mut(session) {
                    s.raw = Some(raw);
                }
            }
            Err(e) => warn!(card, "the session's output won't be kept: {e:#}"),
        }
        n
    }

    /// An agent's CLI ended: its run on the card ends with how it went, and its output is
    /// written as text.
    pub(crate) fn end_run(&mut self, session: &SessionId) {
        let _timed = tasktrail_core::metrics::timer("end_run");
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        let stopped_by_us = self.stopped_agents.contains(session);
        let Some(s) = self.sessions.get_mut(session) else { return };
        let cols = s.cols();
        if let Some(mut raw) = s.raw.take() {
            raw.flush();
        }
        let outcome = match &s.info.status {
            AgentStatus::Exited { .. } if stopped_by_us => AgentStatus::Done,
            AgentStatus::Exited { code: 0 } => AgentStatus::Done,
            AgentStatus::Exited { .. } => AgentStatus::Failed,
            other => other.clone(),
        };
        let last = s.info.last_event.clone();
        let agent_id = s.info.agent_session_id.clone();
        let ended = self.edit_card(&link.project, &link.card, |c| {
            let Some(r) = c.session_mut(link.run) else { return false };
            if r.ended_at.is_some() {
                return false;
            }
            r.ended_at = Some(now());
            r.outcome = Some(outcome.clone());
            r.last = last;
            if r.session_id.is_empty() {
                r.session_id = agent_id.unwrap_or_default();
            }
            true
        });
        if let Some(meta) = ended {
            let dir = self.store.sessions_dir(&link.project, &link.card);
            let (raw, log) = (dir.join(format!("{}.raw", link.run)), dir.join(format!("{}.log", link.run)));
            let events = self.events.clone();
            let (project, card, n) = (link.project.clone(), link.card.clone(), link.run);
            tokio::task::spawn_blocking(move || {
                if let Err(e) = finish_log(&raw, &log, cols) {
                    warn!(log = %log.display(), "session log not written: {e:#}");
                }
                if let Some(usage) = read_usage(&meta, RunRef::Agent(n)) {
                    let _ = events.blocking_send(Event::SessionUsage { project, card, run: RunRef::Agent(n), usage, ended: true });
                }
            });
        }
        // The context file, once more with how the run ended (PLAN-30.md, 30.15a).
        self.write_context(session);
        self.contexts.remove(session);
    }

    /// What a run spent so far, once its transcript was read: kept on its record and, when
    /// the run ended, written on the card's timeline (PLAN-30.md, 30.10).
    pub(crate) fn on_session_usage(&mut self, project: &str, card: &str, run: RunRef, read: RunUsage, ended: bool) {
        let mut who = None;
        self.edit_card(project, card, |c| {
            let (usage, stats) = match run {
                RunRef::Agent(n) => {
                    let Some(r) = c.session_mut(n) else { return false };
                    who = Some(format!("{} session {n}", r.role.name()));
                    (&mut r.usage, &mut r.stats)
                }
                RunRef::Commit(at) => {
                    let Some(r) = c.commit_log.iter_mut().find(|r| r.started_at == at) else { return false };
                    who = Some(usage::COMMIT_LOG.to_string());
                    (&mut r.usage, &mut r.stats)
                }
            };
            // A turn's figures can come after the run's own, which has more calls.
            if stats.is_some_and(|s| s.calls > read.stats.calls) {
                return false;
            }
            let changed = *usage != Some(read.tokens) || *stats != Some(read.stats);
            (*usage, *stats) = (Some(read.tokens), Some(read.stats));
            changed
        });
        if let (Some(who), true) = (who, ended) {
            timeline(&self.store, project, card, now(), "tokens", &format!("{who}: {}", read.tokens.text()));
        }
    }

    /// A turn ended: the running agent's tokens so far, so a run cut short has them too.
    pub(crate) fn read_turn_usage(&mut self, session: &SessionId) {
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        let Some(meta) = self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card)).cloned() else { return };
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let run = RunRef::Agent(link.run);
            if let Some(usage) = read_usage(&meta, run) {
                let _ = events.blocking_send(Event::SessionUsage { project: link.project, card: link.card, run, usage, ended: false });
            }
        });
    }

    /// A Commit & log run by Claude's skill started: its record.
    pub(crate) fn begin_commit_run(&mut self, project: &str, card: &str, model: &str) {
        self.edit_card(project, card, |c| {
            let round = Some(c.review_rounds + 1);
            c.commit_log.push(CommitRun { model: model.to_string(), started_at: now(), ended_at: None, transcript: None, round, usage: None, stats: None });
            true
        });
    }

    /// The card whose Commit & log this session is.
    fn commit_card(&self, session: &SessionId) -> Option<(ProjectId, CardId)> {
        let key = self.commit_runs.iter().find(|(_, id)| *id == session).map(|(k, _)| k)?;
        key.split_once('/').map(|(p, c)| (p.to_string(), c.to_string()))
    }

    /// A Commit & log session ended: its tokens are read. (One run by a command has no
    /// open record.)
    pub(crate) fn end_commit_run(&mut self, session: &SessionId) {
        let Some((project, card)) = self.commit_card(session) else { return };
        let mut at = None;
        let ended = self.edit_card(&project, &card, |c| {
            let Some(r) = c.commit_log.last_mut().filter(|r| r.ended_at.is_none()) else { return false };
            r.ended_at = Some(now());
            at = Some(r.started_at);
            true
        });
        let (Some(meta), Some(at)) = (ended, at) else { return };
        let events = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let run = RunRef::Commit(at);
            if let Some(usage) = read_usage(&meta, run) {
                let _ = events.blocking_send(Event::SessionUsage { project, card, run, usage, ended: true });
            }
        });
    }

    /// Ended runs with no figures yet (from before they were kept, or cut short): read
    /// from their transcripts while the CLI still has them. Nothing goes on the timeline.
    fn read_missing_usage(&mut self, project: &str, cut_short: &[(CardId, u32)]) {
        let Some(p) = self.projects.get(project) else { return };
        let missing: Vec<(CardMeta, Vec<RunRef>)> = p
            .state
            .cards
            .values()
            .filter_map(|c| {
                let cut = |n: u32| cut_short.iter().any(|(card, m)| *card == c.id && *m == n);
                let agents = c.sessions.iter().filter(|r| !r.running() && (r.stats.is_none() || cut(r.n))).map(|r| RunRef::Agent(r.n));
                let commits = c.commit_log.iter().filter(|r| r.ended_at.is_some() && r.stats.is_none()).map(|r| RunRef::Commit(r.started_at));
                let runs: Vec<RunRef> = agents.chain(commits).collect();
                (!runs.is_empty()).then(|| (c.clone(), runs))
            })
            .collect();
        if missing.is_empty() {
            return;
        }
        let events = self.events.clone();
        let project = project.to_string();
        tokio::task::spawn_blocking(move || {
            for (meta, runs) in missing {
                for run in runs {
                    if let Some(usage) = read_usage(&meta, run) {
                        let _ = events.blocking_send(Event::SessionUsage { project: project.clone(), card: meta.id.clone(), run, usage, ended: false });
                    }
                }
            }
        });
    }

    /// Flushes the output kept for running agents (the watchdog's tick, and on exit).
    pub(crate) fn flush_raw_logs(&mut self) {
        for s in self.sessions.values_mut() {
            if let Some(raw) = &mut s.raw {
                raw.flush();
            }
        }
    }

    /// The rules stopped one of the agent's steps.
    pub(crate) fn count_block(&mut self, session: &SessionId) {
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        self.edit_card(&link.project, &link.card, |c| match c.session_mut(link.run) {
            Some(r) => {
                r.blocked += 1;
                true
            }
            None => false,
        });
    }

    /// The CLI told where its own transcript is.
    pub(crate) fn note_transcript(&mut self, session: &SessionId, path: &str) {
        let Some(link) = self.agent_links.get(session).cloned() else {
            if let Some((project, card)) = self.commit_card(session) {
                self.edit_card(&project, &card, |c| match c.commit_log.last_mut().filter(|r| r.ended_at.is_none()) {
                    Some(r) if r.transcript.as_deref() != Some(path) => {
                        r.transcript = Some(path.to_string());
                        true
                    }
                    _ => false,
                });
            }
            return;
        };
        self.edit_card(&link.project, &link.card, |c| match c.session_mut(link.run) {
            Some(r) if r.transcript.as_deref() != Some(path) => {
                r.transcript = Some(path.to_string());
                true
            }
            _ => false,
        });
    }

    /// Codex told its session id after the run started.
    pub(crate) fn note_run_session_id(&mut self, session: &SessionId, id: &str) {
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        self.edit_card(&link.project, &link.card, |c| match c.session_mut(link.run) {
            Some(r) if r.session_id != id => {
                r.session_id = id.to_string();
                true
            }
            _ => false,
        });
    }

    /// Runs left open when the daemon last stopped: they ended then, interrupted. Their
    /// output is written as text from what was kept.
    pub(crate) fn close_interrupted_runs(&mut self, project: &str) {
        let live: Vec<(CardId, u32)> = self
            .agent_links
            .iter()
            .filter(|(id, l)| l.project == project && self.sessions.get(*id).is_some_and(|s| s.pty.is_some()))
            .map(|(_, l)| (l.card.clone(), l.run))
            .collect();
        let Some(p) = self.projects.get(project) else { return };
        let open: Vec<(CardId, u32)> = p
            .state
            .cards
            .values()
            .flat_map(|c| c.sessions.iter().filter(|r| r.running()).map(|r| (c.id.clone(), r.n)))
            .filter(|k| !live.contains(k))
            .collect();
        let commits_open: Vec<CardId> = p.state.cards.values().filter(|c| c.commit_log.iter().any(|r| r.ended_at.is_none())).map(|c| c.id.clone()).collect();
        for card in commits_open {
            let key = format!("{project}/{card}");
            if self.commit_runs.get(&key).is_some_and(|id| self.sessions.get(id).is_some_and(|s| s.pty.is_some())) {
                continue;
            }
            self.edit_card(project, &card, |c| {
                for r in c.commit_log.iter_mut().filter(|r| r.ended_at.is_none()) {
                    r.ended_at = Some(now());
                }
                true
            });
        }
        for (card, n) in open.clone() {
            let dir = self.store.sessions_dir(project, &card);
            let raw = dir.join(format!("{n}.raw"));
            let at = std::fs::metadata(&raw)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or_else(now);
            self.edit_card(project, &card, |c| match c.session_mut(n) {
                Some(r) => {
                    r.ended_at = Some(at);
                    r.outcome = Some(AgentStatus::Interrupted);
                    true
                }
                None => false,
            });
            let log = dir.join(format!("{n}.log"));
            if raw.exists() && !log.exists() {
                tokio::task::spawn_blocking(move || {
                    let _ = finish_log(&raw, &log, DEFAULT_COLS);
                });
            }
        }
        self.read_missing_usage(project, &open);
        // The raws an earlier start couldn't delete: ended runs that have their log.
        let ended: Vec<(PathBuf, Vec<u32>)> = self.projects.get(project).map_or_else(Vec::new, |p| {
            p.state.cards.values().map(|c| (self.store.sessions_dir(project, &c.id), c.sessions.iter().filter(|r| !r.running()).map(|r| r.n).collect())).collect()
        });
        tokio::task::spawn_blocking(move || {
            for (dir, ns) in ended {
                for raw in ended_raws(&dir, &ns) {
                    let _ = std::fs::remove_file(raw);
                }
            }
        });
    }

    /// One session's output as text: from the running terminal's kept output, else from
    /// its log. Read off the event loop.
    pub(crate) fn send_session_log(&mut self, client: ClientId, project: &str, card: &str, n: u32) -> Result<()> {
        let c = self.projects.get(project).and_then(|p| p.state.cards.get(card)).with_context(|| format!("no card {card}"))?;
        if n == 0 {
            // Session 0 is the card's shell log: what TaskTrail itself ran (git, merges, worktrees).
            let path = self.store.shell_log(project, card);
            let events = self.events.clone();
            let (project, card) = (project.to_string(), card.to_string());
            tokio::task::spawn_blocking(move || {
                let text = match std::fs::read_to_string(&path) {
                    Ok(t) => Ok(t),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok("Nothing yet: TaskTrail hasn't run a command for this card.".to_string()),
                    Err(e) => Err(format!("reading {}: {e}", path.display())),
                };
                let _ = events.blocking_send(Event::Send { client, msg: Box::new(DaemonMsg::SessionLog { project, card, n: 0, text }) });
            });
            return Ok(());
        }
        if c.session(n).is_none() {
            bail!("{card} has no agent session {n}");
        }
        let live = self
            .agent_links
            .iter()
            .find(|(id, l)| l.project == project && l.card == card && l.run == n && self.sessions.get(*id).is_some_and(|s| s.pty.is_some()))
            .map(|(id, _)| id.clone());
        let mut cols = DEFAULT_COLS;
        if let Some(s) = live.as_ref().and_then(|id| self.sessions.get_mut(id)) {
            cols = s.cols();
            if let Some(raw) = &mut s.raw {
                raw.flush();
            }
        }
        let dir = self.store.sessions_dir(project, card);
        let (raw, log) = (dir.join(format!("{n}.raw")), dir.join(format!("{n}.log")));
        let running = live.is_some();
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        tokio::task::spawn_blocking(move || {
            let text = read_log(&raw, &log, cols, running).map_err(|e| format!("{e:#}"));
            let msg = DaemonMsg::SessionLog { project, card, n, text };
            let _ = events.blocking_send(Event::Send { client, msg: Box::new(msg) });
        });
        Ok(())
    }

    /// Goes back to one of the card's earlier sessions: the card's agent for that role
    /// becomes that CLI, model and session, then starts (resumed) as usual.
    pub(crate) fn resume_run(&mut self, project: &str, card: &str, n: u32) -> Result<AgentRole> {
        let c = self.projects.get(project).and_then(|p| p.state.cards.get(card)).with_context(|| format!("no card {card}"))?;
        let r = c.session(n).cloned().with_context(|| format!("{card} has no agent session {n}"))?;
        if r.session_id.is_empty() {
            bail!("session {n} can't be resumed: its CLI never told its session id");
        }
        if !crate::agents::resumable(c, r.provider, &r.session_id) {
            bail!("session {n} can't be resumed: it never got its prompt, so its CLI saved no conversation");
        }
        let current = c.agent(r.role).cloned();
        if let Some(id) = self.agent_session(card, r.role) {
            let same = self.agent_links.get(&id).and_then(|l| c.session(l.run)).is_some_and(|run| run.session_id == r.session_id);
            if !same {
                bail!("the {} is running another session on {card}: stop it first (c, then Ctrl+C)", r.role.name());
            }
            return Ok(r.role);
        }
        if current.as_ref().is_some_and(|a| a.provider == r.provider && a.model == r.model && a.session_id == r.session_id) {
            return Ok(r.role);
        }
        info!(project, card, n, role = r.role.name(), "going back to an earlier agent session");
        let record = AgentRecord {
            role: r.role,
            provider: r.provider,
            model: r.model.clone(),
            session_id: r.session_id.clone(),
            status: AgentStatus::Interrupted,
            started_at: r.started_at,
        };
        let default_provider = self.store.global_settings().provider;
        self.edit_card(project, card, |c| {
            if r.provider == default_provider {
                c.providers.remove(&r.role);
            } else {
                c.providers.insert(r.role, r.provider);
            }
            if r.model.is_empty() {
                c.models.remove(&r.role);
            } else {
                c.models.insert(r.role, r.model.clone());
            }
            c.agents.retain(|a| a.role != r.role);
            c.agents.push(record);
            c.agents.sort_by_key(|a| a.role);
            true
        });
        timeline(&self.store, project, card, now(), "agent", &format!("{} goes back to session {n} ({})", r.role.name(), crate::agents::describe(r.provider, &r.model)));
        Ok(r.role)
    }

    /// Reads the card's own commits on its branch, off the event loop; they are kept on
    /// the card (PLAN.md, 23.5).
    pub(crate) fn refresh_commits(&mut self, project: &str, card: &str) {
        let Some(p) = self.projects.get(project) else { return };
        let Some(c) = p.state.cards.get(card) else { return };
        let Some(ws) = c.workspace.clone() else { return };
        // On a branch other cards work on too, only commits tagged for this card are its.
        let shared = p.state.cards.values().any(|o| o.id != c.id && o.workspace.as_ref().is_some_and(|w| w.branch == ws.branch));
        let dir = if Path::new(&ws.worktree).exists() { PathBuf::from(&ws.worktree) } else { PathBuf::from(&p.state.meta.repo_path) };
        let owners = tasktrail_core::commit_code::Owners::of(c, p.state.cards.values());
        let fork = ws.fork_point.as_ref().map(|f| f.commit.clone());
        let events = self.events.clone();
        let (project, card) = (project.to_string(), card.to_string());
        tokio::task::spawn_blocking(move || {
            let found = tasktrail_setup::merge::card_commits(&dir, &ws.branch, &owners, fork.as_deref(), !shared).map_err(|e| format!("{e:#}"));
            let _ = events.blocking_send(Event::CardCommits { project, card, found });
        });
    }

    /// The card's commits as found on its branch: new ones are kept, ones no longer on
    /// it are marked, never dropped. A branch that can't be read changes nothing.
    pub(crate) fn on_card_commits(&mut self, project: ProjectId, card: CardId, found: Result<Vec<CommitRecord>, String>) {
        let found = match found {
            Ok(f) => f,
            Err(e) => {
                warn!(project, card, "the card's commits weren't read: {e}");
                return;
            }
        };
        let before = self.projects.get(&project).and_then(|p| p.state.cards.get(&card)).map(|c| c.commits.len()).unwrap_or(0);
        if let Some(meta) = self.edit_card(&project, &card, |c| c.take_commits(&found)) {
            let added = meta.commits.len().saturating_sub(before);
            if added > 0 {
                let text = match added {
                    1 => format!("commit {} kept on the card", short(&meta.commits[meta.commits.len() - 1].hash)),
                    n => format!("{n} commits kept on the card"),
                };
                timeline(&self.store, &project, &card, now(), "commits", &text);
            }
            self.look_at_review(&project, &card);
        }
    }

    /// The commits of the card a session belongs to (an agent's, or Commit & log's).
    pub(crate) fn refresh_commits_of(&mut self, session: &SessionId) {
        let _timed = tasktrail_core::metrics::timer("refresh_commits_of");
        let Some(info) = self.sessions.get(session).map(|s| s.info.clone()) else { return };
        if let (Some(project), Some(card)) = (info.project, info.card) {
            self.refresh_commits(&project, &card);
        }
    }
}

fn read_log(raw: &Path, log: &Path, cols: u16, running: bool) -> Result<String> {
    if !running {
        if let Ok(text) = std::fs::read_to_string(log) {
            return Ok(text);
        }
    }
    if raw.exists() {
        return if running { Ok(render(&std::fs::read(raw)?, cols)) } else { finish_log(raw, log, cols) };
    }
    bail!("no output was kept for this session")
}

fn short(hash: &str) -> &str {
    &hash[..hash.len().min(10)]
}

#[cfg(test)]
mod tests {
    use super::render;

    #[test]
    fn an_ended_sessions_raw_goes_once_its_log_is_written() {
        let dir = std::env::temp_dir().join(format!("tt-raw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (raw, log) = (dir.join("1.raw"), dir.join("1.log"));
        std::fs::write(&raw, b"hello\r\n\x1b[1mworld\x1b[0m\r\n").unwrap();
        // The live view renders the raw, which stays.
        let live = super::read_log(&raw, &log, 80, true).unwrap();
        assert!(raw.exists() && !log.exists());
        // It ends: the log is written, the raw is gone, and the view shows the same text.
        let ended = super::finish_log(&raw, &log, 80).unwrap();
        assert!(!raw.exists() && log.exists());
        assert_eq!(super::read_log(&raw, &log, 80, false).unwrap(), ended);
        assert_eq!(ended, live, "the same text before and after the delete");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_log_that_cant_be_written_keeps_the_raw() {
        let dir = std::env::temp_dir().join(format!("tt-raw-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let raw = dir.join("2.raw");
        std::fs::write(&raw, b"output\n").unwrap();
        // The log's place is a folder: it can't be written.
        let log = dir.join("2.log");
        std::fs::create_dir_all(log.join("x")).unwrap();
        assert!(super::finish_log(&raw, &log, 80).is_err());
        assert!(raw.exists(), "the raw stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_sweep_takes_only_ended_runs_with_a_log() {
        let dir = std::env::temp_dir().join(format!("tt-raw-sweep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["1.raw", "1.log", "2.raw", "3.raw", "3.log"] {
            std::fs::write(dir.join(f), "x").unwrap();
        }
        // 1 ended with its log, 2 ended without one, 3 is still running.
        assert_eq!(super::ended_raws(&dir, &[1, 2]), vec![dir.join("1.raw")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_claude_sessions_tokens_come_from_its_transcript() {
        use tasktrail_core::model::{AgentRole, CardMeta, Provider, SessionRecord};
        use tasktrail_core::project::ProjectState;
        use tasktrail_core::usage::read_session;
        let dir = std::env::temp_dir().join(format!("tt-usage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("abc.jsonl");
        let line = |id: &str, out: u64| {
            serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:00:00Z", "message": {"id": id,
                "usage": {"input_tokens": 5, "output_tokens": out, "cache_read_input_tokens": 100, "cache_creation_input_tokens": 20}}})
            .to_string()
        };
        std::fs::write(&path, [line("a", 1), line("a", 4), line("b", 6)].join("\n")).unwrap();
        let mut r = SessionRecord {
            n: 1,
            guest: None,
            role: AgentRole::Worker,
            provider: Provider::Claude,
            model: String::new(),
            session_id: "abc".into(),
            started_at: 0,
            ended_at: Some(1),
            outcome: None,
            last: None,
            resumed: false,
            blocked: 0,
            moves: vec![],
            transcript: Some(path.display().to_string()),
            usage: None,
            stats: None,
            start: None,
            round: None,
            instructions: None,
            start_reason: None,
            capabilities: None,
        };
        // Dates in the transcript are after 0 and before the run's end.
        r.ended_at = Some(u64::MAX);
        let mut card = ProjectState::new(serde_json::from_value(serde_json::json!({"id": "p", "name": "p", "repo_path": "/r", "created_at": 0})).unwrap()).create_card_with_id("TT-1", "t", 1, None).unwrap();
        let read = |c: &CardMeta, r: &SessionRecord| read_session(c, r).map(|u| u.tokens);
        let u = read(&card, &r).expect("usage read");
        assert_eq!((u.input, u.output, u.cache_read, u.cache_write), (10, 10, 200, 40));
        // Its hooks told no transcript: the conversation's earlier run has it.
        card.sessions.push(r.clone());
        r.n = 2;
        r.transcript = None;
        assert_eq!(read(&card, &r), Some(u));
        // No run has it: nothing shown.
        card.sessions.clear();
        assert_eq!(read(&card, &r), None);
        // Codex and opencode: not read yet.
        r.transcript = Some(path.display().to_string());
        r.provider = Provider::Codex;
        assert_eq!(read(&card, &r), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn printed_lines_stay_and_redrawn_lines_show_once() {
        let mut raw = Vec::new();
        for i in 0..100 {
            raw.extend_from_slice(format!("line {i}\r\n").as_bytes());
        }
        // A spinner redrawn in place, as agent CLIs do.
        for f in ["|", "/", "-", "\\"] {
            raw.extend_from_slice(format!("\r\x1b[2Kworking {f}").as_bytes());
        }
        raw.extend_from_slice(b"\r\x1b[2Kdone\r\n");
        let text = render(&raw, 80);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.first(), Some(&"line 0"));
        assert_eq!(lines[99], "line 99");
        assert_eq!(lines[100], "done");
        assert_eq!(lines.len(), 101);
        assert!(!text.contains("working"));
    }

    #[test]
    fn very_long_output_keeps_its_end() {
        let mut raw = Vec::new();
        for i in 0..20_000 {
            raw.extend_from_slice(format!("row {i}\r\n").as_bytes());
        }
        let text = render(&raw, 40);
        assert!(text.starts_with("[… earlier output not kept]"));
        assert!(text.trim_end().ends_with("row 19999"));
    }
}

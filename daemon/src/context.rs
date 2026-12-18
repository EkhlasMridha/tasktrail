//! Each agent session's context, kept in the data folder (PLAN-30.md, 30.15a): at every
//! turn's end and once more when the run ends, `sessions/<n>.context.md` is written from the
//! CLI's own transcript, read on from where it last stopped. It keeps what was asked, the
//! messages (the user's, the agent's text replies, TaskTrail's as one line each) and the
//! result, and leaves out every tool call and result, the thinking and the CLI's own text.
//! When the transcript can't be read, no file is written and the `.log` stays the record.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tasktrail_core::model::{utc_time, AgentRole, CardMeta, Provider, SessionRecord};
use tasktrail_core::transcript::{self, Conversation, Format, Speaker};
use tasktrail_proto::SessionId;
use tracing::warn;

use crate::state::Daemon;

/// A TaskTrail message shows as its first line, cut here.
const TYPED_LINE: usize = 160;
/// An agent reply longer than this is cut, with a note.
const REPLY_LIMIT: usize = 4000;
/// How long `opencode export` may take.
const EXPORT_LIMIT: Duration = Duration::from_secs(30);

/// What the daemon keeps on a running session for its context file.
#[derive(Debug, Default)]
pub(crate) struct RunContext {
    /// TaskTrail gave it a prompt at the start (not a plain resume).
    prompted: bool,
    /// The files that prompt named.
    asked: Vec<String>,
    /// What TaskTrail typed in: the start prompt first (when there was one), then each
    /// later message (findings, a failed check, a new review round).
    typed: Vec<String>,
    /// How far the transcript was read, and what it gave.
    read: Reader,
}

#[derive(Debug, Default)]
struct Reader {
    /// The `.jsonl` read so far; `None` until one is found.
    path: Option<PathBuf>,
    offset: u64,
    conv: Conversation,
    /// The transcript was read at least once.
    readable: bool,
}

/// A session's facts for its file, taken from its card on the event loop.
#[derive(Debug, Clone)]
pub(crate) struct Facts {
    pub(crate) code: String,
    pub(crate) title: String,
    pub(crate) project: String,
    pub(crate) branch: Option<String>,
    pub(crate) worktree: Option<String>,
    pub(crate) record: SessionRecord,
    /// The earlier run whose conversation this one goes on with.
    pub(crate) carries_on: Option<(u32, AgentRole)>,
    /// The card's instruction, and its template's name and text: the user's own words.
    pub(crate) instruction: Option<String>,
    pub(crate) template: Option<(String, String)>,
    /// The card's commits made while it ran: short hash and subject.
    pub(crate) commits: Vec<(String, String)>,
    pub(crate) card_dir: PathBuf,
    pub(crate) sessions_dir: PathBuf,
}

impl Facts {
    /// From the card, for its run `n`.
    pub(crate) fn of(meta: &CardMeta, n: u32, project: &str, template: Option<(String, String)>, card_dir: PathBuf, sessions_dir: PathBuf) -> Option<Facts> {
        let record = meta.session(n)?.clone();
        let carries_on = (!record.session_id.is_empty())
            .then(|| meta.sessions.iter().filter(|s| s.n < n && s.session_id == record.session_id).max_by_key(|s| s.n).map(|s| (s.n, s.role)))
            .flatten();
        let end = record.ended_at.unwrap_or(u64::MAX);
        let commits = meta.live_commits().filter(|c| c.at >= record.started_at && c.at <= end).map(|c| (c.hash.chars().take(7).collect(), c.subject.clone())).collect();
        Some(Facts {
            code: meta.code().to_string(),
            title: meta.title.clone(),
            project: project.to_string(),
            branch: meta.workspace.as_ref().map(|w| w.branch.clone()),
            worktree: meta.workspace.as_ref().map(|w| w.worktree.clone()),
            record,
            carries_on,
            instruction: meta.instruction.clone().filter(|i| !i.trim().is_empty()),
            template: template.filter(|(_, t)| !t.trim().is_empty()),
            commits,
            card_dir,
            sessions_dir,
        })
    }
}

/// The files a prompt named: the paths in it under the card's folder.
pub(crate) fn asked_files(prompt: &str, card_dir: &Path) -> Vec<String> {
    let dir = slash(card_dir);
    let mut out: Vec<String> = Vec::new();
    for word in prompt.split(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | '(' | ')' | '<' | '>' | '[' | ']')) {
        let w = word.replace('\\', "/");
        let w = w.trim_end_matches(['.', ',', ':', ';']);
        let Some(rest) = w.strip_prefix(&dir) else { continue };
        let name = rest.trim_start_matches('/');
        if name.is_empty() || !name.rsplit('/').next().is_some_and(|f| f.contains('.')) {
            continue;
        }
        if !out.iter().any(|o| o == w) {
            out.push(w.to_string());
        }
    }
    out
}

impl RunContext {
    /// A new run: what TaskTrail gave it at the start.
    pub(crate) fn new(prompt: Option<&str>, card_dir: &Path) -> RunContext {
        RunContext {
            prompted: prompt.is_some(),
            asked: prompt.map(|p| asked_files(p, card_dir)).unwrap_or_default(),
            typed: prompt.map(|p| vec![p.to_string()]).unwrap_or_default(),
            read: Reader::default(),
        }
    }

    /// TaskTrail typed a message into the session.
    pub(crate) fn typed(&mut self, text: &str) {
        self.typed.push(text.to_string());
    }

    /// Reads what is new in the session's transcript. False when it can't be read.
    fn update(&mut self, record: &SessionRecord) -> bool {
        match record.provider {
            Provider::Opencode => match opencode_export(&record.session_id, record.started_at) {
                Some(conv) => {
                    self.read.conv = conv;
                    self.read.readable = true;
                }
                None => return self.read.readable,
            },
            Provider::Claude | Provider::Codex => {
                let format = if record.provider == Provider::Claude { Format::Claude } else { Format::Codex };
                let Some(path) = transcript_path(record) else { return self.read.readable };
                if self.read.path.as_ref() != Some(&path) {
                    self.read = Reader { path: Some(path.clone()), ..Reader::default() };
                }
                match read_from(&path, self.read.offset) {
                    Some((text, used)) => {
                        for line in text.lines() {
                            transcript::read_line(format, line, record.started_at, &mut self.read.conv);
                        }
                        self.read.offset += used;
                        self.read.readable = true;
                    }
                    None => return self.read.readable,
                }
            }
        }
        true
    }
}

/// The complete lines of a file from `offset` on, and how many bytes they are.
fn read_from(path: &Path, offset: u64) -> Option<(String, u64)> {
    let mut f = std::fs::File::open(path).ok()?;
    f.seek(SeekFrom::Start(offset)).ok()?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes).ok()?;
    // A line still being written waits for the next read.
    let used = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    bytes.truncate(used);
    Some((String::from_utf8_lossy(&bytes).into_owned(), used as u64))
}

/// Where a Claude or Codex session's transcript is: the path its hook gave, else found by
/// its session id.
fn transcript_path(record: &SessionRecord) -> Option<PathBuf> {
    if let Some(t) = record.transcript.as_ref().map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(t);
    }
    if record.session_id.is_empty() {
        return None;
    }
    match record.provider {
        Provider::Claude => {
            let file = format!("{}.jsonl", record.session_id);
            std::fs::read_dir(crate::providers::claude_home().join("projects")).ok()?.flatten().map(|d| d.path().join(&file)).find(|p| p.is_file())
        }
        Provider::Codex => find_rollout(&codex_home().join("sessions"), &record.session_id, 4),
        Provider::Opencode => None,
    }
}

/// Codex's folder: `CODEX_HOME`, else `~/.codex`.
fn codex_home() -> PathBuf {
    match std::env::var_os("CODEX_HOME") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => {
            let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_default();
            PathBuf::from(home).join(".codex")
        }
    }
}

/// `rollout-…-<id>.jsonl` under Codex's sessions folder (by year, month and day).
fn find_rollout(dir: &Path, id: &str, depth: u32) -> Option<PathBuf> {
    let suffix = format!("{id}.jsonl");
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth > 0 {
                if let Some(found) = find_rollout(&path, id, depth - 1) {
                    return Some(found);
                }
            }
        } else if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("rollout-") && n.ends_with(&suffix)) {
            return Some(path);
        }
    }
    None
}

/// The session's conversation from `opencode export <session>`, where the installed
/// opencode has that command.
fn opencode_export(session: &str, since: u64) -> Option<Conversation> {
    if session.is_empty() {
        return None;
    }
    let argv = tasktrail_core::agent_cli::argv(Provider::Opencode);
    let mut cmd = tasktrail_core::proc::command(&argv[0]);
    cmd.args(&argv[1..]).arg("export").arg(session);
    let mut child = cmd.stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null()).spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let start = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < EXPORT_LIMIT => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let text = reader.join().ok()?;
    if !status.success() {
        return None;
    }
    transcript::opencode_conversation(&text, since)
}

/// Writes the session's context file from what is new in its transcript. Nothing is
/// written while the transcript can't be read.
pub(crate) fn write(facts: &Facts, run: &Mutex<RunContext>) {
    let Ok(mut run) = run.lock() else { return };
    if !run.update(&facts.record) {
        return;
    }
    let note = crate::restart::read_state(&facts.card_dir, facts.record.role);
    let text = render(facts, &run, note.as_deref());
    let path = tasktrail_core::context::file(&facts.sessions_dir, facts.record.n);
    if let Err(e) = tasktrail_core::store::write_atomic(&path, text.as_bytes()) {
        warn!(file = %path.display(), "session context not written: {e:#}");
    }
}

/// The file's text.
fn render(f: &Facts, run: &RunContext, note: Option<&str>) -> String {
    let r = &f.record;
    let role = r.role.name();
    let mut out = format!("# {} · {role} · session {}\n", f.code, r.n);
    let branch = f.branch.as_ref().map(|b| format!(" · branch {b}")).unwrap_or_default();
    out.push_str(&format!("Task: {} \"{}\" · project {}{branch}\n", f.code, f.title.replace('"', "'"), f.project));
    let model = if r.model.is_empty() { String::new() } else { format!(" {}", r.model) };
    let when = match r.ended_at {
        Some(end) => {
            let (s, e) = (utc_time(r.started_at), utc_time(end));
            let e = if s[..10] == e[..10] { e[11..].to_string() } else { e };
            format!("{s}–{e} UTC · {}", r.outcome_text())
        }
        None => format!("{} UTC · running", utc_time(r.started_at)),
    };
    let moves = if r.moves.is_empty() { String::new() } else { format!(" · moved to {}", r.moves.join(", ")) };
    out.push_str(&format!("Agent: {}{model} · {when}{moves}\n", r.provider.name()));
    if let Some((n, by)) = f.carries_on {
        out.push_str(&format!("Carries on: session {n} ({})\n", by.name()));
    }
    let record = match (&run.read.path, r.provider) {
        (Some(p), _) => slash(p),
        (None, Provider::Opencode) => format!("`opencode export {}`", r.session_id),
        (None, _) => "(not found)".to_string(),
    };
    out.push_str(&format!("Full record: {record}\n"));

    out.push_str("\n## Asked\n");
    if run.prompted {
        let files = if run.asked.is_empty() { String::new() } else { format!(" (the files it named: {})", run.asked.join(", ")) };
        out.push_str(&format!("TaskTrail's {role} prompt{files}.\n"));
        if let Some(i) = &f.instruction {
            out.push_str(&format!("The task's instruction (your own words, as set on the card):\n{}\n", quote(i)));
        }
        if let Some((name, text)) = &f.template {
            out.push_str(&format!("The prompt's template \"{name}\" (your own words):\n{}\n", quote(text)));
        }
    } else {
        match f.carries_on {
            Some((n, _)) => out.push_str(&format!("No new prompt: it went on with session {n}'s conversation.\n")),
            None => out.push_str("No new prompt: it went on with its earlier conversation.\n"),
        }
    }

    out.push_str("\n## Conversation\n");
    let lines: Vec<String> = run
        .read
        .conv
        .said
        .iter()
        .filter_map(|s| {
            let at = s.at.map(|t| format!(", {}", &utc_time(t)[11..])).unwrap_or_default();
            match s.who {
                Speaker::User => match typed_by_us(&s.text, &run.typed) {
                    // The start prompt is in Asked.
                    Some(0) if run.prompted => None,
                    Some(_) => Some(format!("**TaskTrail{at}:** {}", first_line(&s.text))),
                    None => Some(format!("**You{at}:** {}", s.text)),
                },
                Speaker::Agent => Some(format!("**{role}{at}:** {}", cut(&s.text))),
            }
        })
        .collect();
    if lines.is_empty() {
        out.push_str("(nothing said yet)\n");
    } else {
        out.push_str(&lines.join("\n\n"));
        out.push('\n');
    }

    out.push_str("\n## Result\n");
    let files: Vec<String> = run.read.conv.files.iter().map(|p| relative(p, f.worktree.as_deref())).collect();
    out.push_str(&format!("Files changed: {}\n", if files.is_empty() { "none".to_string() } else { files.join(", ") }));
    if !f.commits.is_empty() {
        let c: Vec<String> = f.commits.iter().map(|(h, s)| format!("{h} {s}")).collect();
        out.push_str(&format!("Commits: {}\n", c.join("; ")));
    }
    if let Some(n) = note {
        out.push_str(&format!("Last progress note: {}\n", one_line(n, 300)));
    }
    out
}

/// Which of TaskTrail's typed messages this is, by its start. The cmd.exe launch's "read
/// that file" line is the start prompt.
fn typed_by_us(text: &str, typed: &[String]) -> Option<usize> {
    if text.contains("Your full instructions are in ") && text.contains("prompt.md") {
        return Some(0);
    }
    let t = start_of(text);
    typed.iter().position(|k| {
        let k = start_of(k);
        !k.is_empty() && (k == t || (t.chars().count() >= 20 && k.starts_with(&t)))
    })
}

fn start_of(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect()
}

fn first_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let more = text.trim().lines().count() > 1;
    let mut s: String = line.chars().take(TYPED_LINE).collect();
    if more || line.chars().count() > TYPED_LINE {
        s.push_str(" …");
    }
    s
}

fn cut(text: &str) -> String {
    if text.chars().count() <= REPLY_LIMIT {
        return text.to_string();
    }
    let s: String = text.chars().take(REPLY_LIMIT).collect();
    format!("{s} … (cut: the rest is in the full record)")
}

fn one_line(text: &str, limit: usize) -> String {
    let s = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= limit {
        s
    } else {
        format!("{} …", s.chars().take(limit).collect::<String>())
    }
}

fn quote(text: &str) -> String {
    text.trim().lines().map(|l| format!("> {l}").trim_end().to_string()).collect::<Vec<_>>().join("\n")
}

/// A changed file's name in the worktree, else as it was given.
fn relative(path: &str, worktree: Option<&str>) -> String {
    let Some(w) = worktree.map(|w| w.replace('\\', "/")) else { return path.to_string() };
    let w = w.trim_end_matches('/');
    let lower = path.to_lowercase();
    if lower.starts_with(&format!("{}/", w.to_lowercase())) {
        return path[w.len() + 1..].to_string();
    }
    path.to_string()
}

fn slash(p: &Path) -> String {
    p.display().to_string().replace('\\', "/")
}

impl Daemon {
    /// An agent run started: what TaskTrail gave it, for its context file.
    pub(crate) fn context_started(&mut self, session: &SessionId, card_dir: &Path, prompt: Option<&str>) {
        self.contexts.insert(session.clone(), Arc::new(Mutex::new(RunContext::new(prompt, card_dir))));
    }

    /// TaskTrail typed a message into an agent's session.
    pub(crate) fn note_typed(&mut self, session: &SessionId, text: &str) {
        if let Some(run) = self.contexts.get(session) {
            if let Ok(mut r) = run.lock() {
                r.typed(text);
            }
        }
    }

    /// Writes the session's context file, off the event loop (at a turn's end and when
    /// the run ends).
    pub(crate) fn write_context(&mut self, session: &SessionId) {
        let Some(run) = self.contexts.get(session).cloned() else { return };
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        let Some(p) = self.projects.get(&link.project) else { return };
        let Some(meta) = p.state.cards.get(&link.card) else { return };
        let template = {
            let global = self.store.global_settings();
            let name = meta.template.clone().or_else(|| global.default_template(meta.kind()).map(str::to_string));
            name.and_then(|n| global.template(&n).map(|t| (t.name.clone(), t.text.clone())))
        };
        let facts = Facts::of(meta, link.run, &p.state.meta.name, template, self.store.card_dir(&link.project, &link.card), self.store.sessions_dir(&link.project, &link.card));
        let Some(facts) = facts else { return };
        tokio::task::spawn_blocking(move || write(&facts, &run));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_core::model::{AgentStatus, CommitRecord};

    fn transcript() -> String {
        let j = |v: serde_json::Value| v.to_string();
        [
            // The Planner's part of the conversation, before this run.
            j(serde_json::json!({"type": "user", "timestamp": "2026-12-18T09:00:00Z", "message": {"role": "user", "content": "the Planner's prompt"}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T09:10:00Z", "message": {"id": "p1", "role": "assistant", "content": [{"type": "text", "text": "The plan is written."}]}})),
            // This run.
            j(serde_json::json!({"type": "user", "timestamp": "2026-12-18T10:02:00Z", "message": {"role": "user", "content": "WORKER PROMPT: read C:/data/cards/TK-84/brief.md and do it"}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:02:05Z", "message": {"id": "a1", "role": "assistant", "content": [{"type": "thinking", "thinking": "SECRET"}, {"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "C:/data/cards/TK-84/brief.md"}}]}})),
            j(serde_json::json!({"type": "user", "timestamp": "2026-12-18T10:02:06Z", "toolUseResult": {}, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "THE BRIEF ITSELF"}]}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:03:00Z", "message": {"id": "a2", "role": "assistant", "content": [{"type": "tool_use", "id": "t2", "name": "Edit", "input": {"file_path": "C:/work/TK-84/src/footer.tsx"}}]}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:03:30Z", "message": {"id": "a3", "role": "assistant", "content": [{"type": "tool_use", "id": "t3", "name": "Bash", "input": {"command": "tasktrail agent done"}}]}})),
            j(serde_json::json!({"type": "user", "timestamp": "2026-12-18T10:05:00Z", "message": {"role": "user", "content": "use the shared formatter, not a new one"}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:06:00Z", "message": {"id": "a4", "role": "assistant", "content": [{"type": "text", "text": "Using `formatMoney` from utils."}]}})),
            j(serde_json::json!({"type": "user", "timestamp": "2026-12-18T10:31:00Z", "message": {"role": "user", "content": "The checks failed (attempt 1 of 2).\nRead checks-failure.md first."}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:38:00Z", "message": {"id": "a5", "role": "assistant", "content": [{"type": "text", "text": "Fixed the rounding."}]}})),
        ]
        .join("\n")
            + "\n"
    }

    fn record(n: u32, role: AgentRole, started: &str, path: &Path) -> SessionRecord {
        SessionRecord {
            n,
            role,
            provider: Provider::Claude,
            model: "opus".into(),
            session_id: "abc".into(),
            started_at: transcript::parse_time(started).unwrap(),
            ended_at: transcript::parse_time("2026-12-18T10:40:00Z"),
            outcome: Some(AgentStatus::Done),
            last: None,
            resumed: false,
            blocked: 0,
            moves: vec!["Review".into()],
            transcript: Some(path.display().to_string()),
            usage: None,
        }
    }

    fn facts(record: SessionRecord, root: &Path) -> Facts {
        Facts {
            code: "TK-84".into(),
            title: "Totals in the footer".into(),
            project: "shop".into(),
            branch: Some("feature/TK-84".into()),
            worktree: Some("C:/work/TK-84".into()),
            carries_on: Some((1, AgentRole::Planner)),
            record,
            instruction: Some("keep the old totals API".into()),
            template: None,
            commits: vec![("3f2a9c1".into(), "#TK-84: totals in the footer".into())],
            card_dir: root.join("card"),
            sessions_dir: root.join("sessions"),
        }
    }

    fn root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("tt-ctx-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sessions")).unwrap();
        std::fs::create_dir_all(root.join("card")).unwrap();
        root
    }

    #[test]
    fn a_claude_transcript_gives_a_context_without_its_tool_calls() {
        let root = root("claude");
        let path = root.join("abc.jsonl");
        std::fs::write(&path, transcript()).unwrap();
        std::fs::write(root.join("card/worker.state.md"), "totals done, tests pass,\nnothing left").unwrap();
        let card_dir = Path::new("C:/data/cards/TK-84");
        let run = Mutex::new(RunContext::new(Some("WORKER PROMPT: read C:/data/cards/TK-84/brief.md and do it"), card_dir));
        run.lock().unwrap().typed("The checks failed (attempt 1 of 2).\nRead checks-failure.md first.");
        let f = facts(record(2, AgentRole::Worker, "2026-12-18T10:00:00Z", &path), &root);
        write(&f, &run);
        let text = std::fs::read_to_string(root.join("sessions/2.context.md")).unwrap();
        for gone in ["SECRET", "THE BRIEF ITSELF", "tool_use", "tasktrail agent", "Read", "WORKER PROMPT", "the Planner's prompt", "The plan is written"] {
            assert!(!text.contains(gone), "{gone} is left out: {text}");
        }
        for kept in [
            "# TK-84 · Worker · session 2",
            "Task: TK-84 \"Totals in the footer\" · project shop · branch feature/TK-84",
            "Agent: Claude opus · 2026-12-18 10:00–10:40 UTC · done · moved to Review",
            "Carries on: session 1 (Planner)",
            "TaskTrail's Worker prompt (the files it named: C:/data/cards/TK-84/brief.md).",
            "> keep the old totals API",
            "**You, 10:05:** use the shared formatter, not a new one",
            "**Worker, 10:06:** Using `formatMoney` from utils.",
            "**TaskTrail, 10:31:** The checks failed (attempt 1 of 2). …",
            "**Worker, 10:38:** Fixed the rounding.",
            "Files changed: src/footer.tsx",
            "Commits: 3f2a9c1 #TK-84: totals in the footer",
            "Last progress note: totals done, tests pass, nothing left",
        ] {
            assert!(text.contains(kept), "{kept} is kept: {text}");
        }
        assert!(text.contains(&format!("Full record: {}", slash(&path))), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn each_run_keeps_only_its_own_entries_and_reads_on_where_it_stopped() {
        let root = root("runs");
        let path = root.join("abc.jsonl");
        // The first half of the transcript is there at the first turn's end.
        let all = transcript();
        let cut = all.find("use the shared formatter").map(|i| all[..i].rfind('\n').unwrap() + 1).unwrap();
        std::fs::write(&path, &all[..cut]).unwrap();
        // The Planner's run: only its own entries.
        let planner = Mutex::new(RunContext::new(Some("the Planner's prompt"), &root));
        let mut f = facts(record(1, AgentRole::Planner, "2026-12-18T08:59:00Z", &path), &root);
        f.carries_on = None;
        f.record.ended_at = transcript::parse_time("2026-12-18T09:20:00Z");
        write(&f, &planner);
        let p = std::fs::read_to_string(root.join("sessions/1.context.md")).unwrap();
        assert!(p.contains("**Planner, 09:10:** The plan is written."), "{p}");
        // The Worker carrying on the Planner's conversation: only from its own start.
        let worker = Mutex::new(RunContext::new(Some("WORKER PROMPT: read C:/data/cards/TK-84/brief.md and do it"), &root));
        let f = facts(record(2, AgentRole::Worker, "2026-12-18T10:00:00Z", &path), &root);
        write(&f, &worker);
        let w = std::fs::read_to_string(root.join("sessions/2.context.md")).unwrap();
        assert!(!w.contains("The plan is written") && w.contains("(nothing said yet)"), "{w}");
        // The rest arrives: read on from where it stopped, nothing twice.
        std::fs::write(&path, &all).unwrap();
        write(&f, &worker);
        let w = std::fs::read_to_string(root.join("sessions/2.context.md")).unwrap();
        assert_eq!(w.matches("use the shared formatter").count(), 1, "{w}");
        assert!(w.contains("Fixed the rounding"), "{w}");
        // A resumed run with no new prompt says what it went on with.
        let resumed = Mutex::new(RunContext::new(None, &root));
        let mut f = facts(record(3, AgentRole::Worker, "2026-12-18T10:30:00Z", &path), &root);
        f.carries_on = Some((2, AgentRole::Worker));
        write(&f, &resumed);
        let r = std::fs::read_to_string(root.join("sessions/3.context.md")).unwrap();
        assert!(r.contains("No new prompt: it went on with session 2's conversation."), "{r}");
        assert!(!r.contains("use the shared formatter") && r.contains("Fixed the rounding"), "{r}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_transcript_that_cant_be_read_leaves_the_log_as_the_record() {
        let root = root("missing");
        let run = Mutex::new(RunContext::new(Some("go"), &root));
        let mut r = record(1, AgentRole::Worker, "2026-12-18T10:00:00Z", &root.join("gone.jsonl"));
        r.session_id = String::new();
        write(&facts(r, &root), &run);
        assert!(!root.join("sessions/1.context.md").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_facts_come_from_the_card() {
        let root = root("facts");
        let path = root.join("abc.jsonl");
        let mut card = tasktrail_core::project::ProjectState::new(tasktrail_core::model::ProjectMeta {
            id: "p".into(),
            name: "shop".into(),
            repo_path: "/r".into(),
            origin: None,
            created_at: 0,
            settings: Default::default(),
            last_prefix: None,
            last_source: None,
            last_env: None,
        })
        .create_card_with_id("TK-84", "Totals", 1, None)
        .unwrap();
        card.sessions = vec![record(1, AgentRole::Planner, "2026-12-18T09:00:00Z", &path), record(2, AgentRole::Worker, "2026-12-18T10:00:00Z", &path)];
        card.sessions[0].ended_at = transcript::parse_time("2026-12-18T09:20:00Z");
        let at = transcript::parse_time("2026-12-18T10:20:00Z").unwrap();
        card.commits = vec![
            CommitRecord { hash: "0123456789".into(), subject: "planner's".into(), at: at - 3600, gone: false },
            CommitRecord { hash: "abcdef1234".into(), subject: "worker's".into(), at, gone: false },
        ];
        let f = Facts::of(&card, 2, "shop", None, root.clone(), root.clone()).unwrap();
        assert_eq!(f.carries_on, Some((1, AgentRole::Planner)));
        assert_eq!(f.commits, vec![("abcdef1".to_string(), "worker's".to_string())]);
        assert_eq!(Facts::of(&card, 1, "shop", None, root.clone(), root.clone()).unwrap().carries_on, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_files_a_prompt_named() {
        let p = "Read `C:/data/cards/TK-1/brief.md`, then write C:\\data\\cards\\TK-1\\plan.md. The folder C:/data/cards/TK-1 and C:/other/x.md stay.";
        assert_eq!(asked_files(p, Path::new("C:/data/cards/TK-1")), ["C:/data/cards/TK-1/brief.md", "C:/data/cards/TK-1/plan.md"]);
    }
}

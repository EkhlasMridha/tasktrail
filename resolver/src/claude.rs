//! "Resolve with Claude" (copied from prdigger's `agent.rs`): one `claude -p` call in the
//! merge worktree with read-only tools, whose JSON answer becomes choices the user can
//! still change.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::conflict::Choice;

/// Read-only tools: Claude may read the code and the history, never change anything.
const TOOLS: [&str; 7] = ["Read", "Grep", "Glob", "Bash(git diff *)", "Bash(git log *)", "Bash(git show *)", "Bash(git blame *)"];

pub const FIX_SCHEMA: &str = r#"{"type":"object","properties":{"reply":{"type":"string","description":"Short message to the user about this turn"},"resolutions":{"type":"array","items":{"type":"object","properties":{"path":{"type":"string","description":"The conflicted file's path, as listed"},"conflict":{"type":"integer","description":"The conflict's number in that file, from 1, as listed"},"resolution":{"type":"string","enum":["left","right","left_then_right","right_then_left","custom"]},"text":{"type":"string","description":"For custom only: the exact lines that replace the whole conflict block, without conflict markers"},"reason":{"type":"string","description":"One sentence: why this resolution"}},"required":["path","conflict","resolution","reason"]}}},"required":["reply","resolutions"]}"#;

/// A run in progress: lets the user stop it.
#[derive(Default, Debug)]
pub struct Control {
    pid: AtomicU32,
    cancel: AtomicBool,
}

impl Control {
    /// Marks the run stopped and returns the process to kill (with its children), if any.
    pub fn stop(&self) -> Option<u32> {
        self.cancel.store(true, Ordering::SeqCst);
        Some(self.pid.load(Ordering::SeqCst)).filter(|p| *p != 0)
    }

    pub fn stopped(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// Claude's resolution for one conflict.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fix {
    pub path: String,
    /// Index among the file's conflicts, from 0.
    pub conflict: usize,
    pub choice: Choice,
    /// The lines for a custom resolution.
    pub lines: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FixOutcome {
    pub session: String,
    pub reply: String,
    pub fixes: Vec<Fix>,
    pub cost: f64,
}

/// Everything a conflict run needs.
#[derive(Clone, Debug)]
pub struct FixJob {
    /// The merge worktree.
    pub dir: PathBuf,
    pub card: String,
    pub title: String,
    pub task: String,
    pub into: String,
    /// The conflicts and their current choices (`Session::describe`).
    pub conflicts: String,
    pub instruction: Option<String>,
    /// The session to continue, if Claude already worked on these conflicts.
    pub session: Option<String>,
    pub model: Option<String>,
}

/// The first message about the conflicts.
pub fn fix_prompt(job: &FixJob) -> String {
    let ask = match job.instruction.as_deref().map(str::trim).filter(|i| !i.is_empty()) {
        Some(i) => format!("The user's instructions:\n{i}"),
        None => "Resolve every conflict.".to_string(),
    };
    format!(
        "Help resolve the merge conflicts of task {card}: \"{title}\". The task branch `{task}` is being merged \
         into `{into}`, and the working directory is that merge in progress: the conflicted files contain \
         conflict markers. LEFT is `{into}` (the `<<<<<<<` part, HEAD); RIGHT is the task branch `{task}` \
         (MERGE_HEAD; CHERRY_PICK_HEAD when only the task's own commits are being picked). Read the files, the code around them and the history (`git log --oneline -n 20 HEAD`, \
         `git log --oneline -n 20 MERGE_HEAD`, `git diff`, `git show`) to understand what each side meant to do. \
         Do not change any files: return your resolutions instead.\n\n\
         For each conflict give one resolution: left, right, left_then_right, right_then_left, or custom with the \
         exact lines that replace the whole block in text (no conflict markers, the file's own indentation). Use \
         custom when both sides' changes have to be combined. Conflicts are numbered from 1 in each file, as \
         listed below; give the path exactly as listed. A whole-file conflict (deleted or binary) takes only left \
         or right. Give a one-sentence reason for each, and a short message to the user in reply.\n\n\
         {ask}\n\nThe conflicts:\n{list}",
        card = job.card,
        title = job.title,
        task = job.task,
        into = job.into,
        list = job.conflicts,
    )
}

/// A follow-up message to the conflict session.
pub fn fix_follow_up(job: &FixJob) -> String {
    let i = job.instruction.as_deref().map(str::trim).filter(|i| !i.is_empty()).unwrap_or("Look at the conflicts again and resolve any that are still open.");
    format!(
        "{i}\n\nThe conflicts now, with the user's current choices (they may have changed some):\n{}\n\n\
         Return resolutions only for the conflicts you want to set or change, and answer me in reply.",
        job.conflicts
    )
}

/// What one `claude -p` call returned: its session, cost and structured answer.
#[derive(Debug)]
pub struct Reply {
    pub session: String,
    pub cost: f64,
    /// The JSON answer (the schema's object), or Null when Claude gave none.
    pub data: serde_json::Value,
    /// Claude's plain-text result.
    pub text: String,
}

/// Run Claude in `dir` with read-only tools. `claude` is the program to start (the
/// caller's choice, e.g. a fake in tests). Blocks until it finishes or is stopped.
pub fn call(mut c: Command, dir: &Path, prompt: &str, session: Option<&str>, model: Option<&str>, ctl: &Control) -> Result<Reply> {
    c.current_dir(dir)
        .args(["-p", "--output-format", "json", "--permission-mode", "dontAsk", "--json-schema", FIX_SCHEMA])
        .arg("--allowedTools")
        .args(TOOLS);
    if let Some(m) = model.map(str::trim).filter(|m| !m.is_empty()) {
        c.args(["--model", m]);
    }
    if let Some(s) = session {
        c.args(["--resume", s]);
    }
    // Started from inside a Claude Code terminal, it would think it is nested.
    c.env_remove("CLAUDECODE").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = c.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow!("Claude Code is not installed (the `claude` command was not found)")
        } else {
            anyhow!("could not start claude: {e}")
        }
    })?;
    ctl.pid.store(child.id(), Ordering::SeqCst);
    // The prompt goes in on stdin: no quoting trouble and no command-line length limit.
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(prompt.as_bytes());
    }
    let mut err = child.stderr.take();
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_string(&mut s);
        }
        s
    });
    let mut out = String::new();
    if let Some(mut o) = child.stdout.take() {
        let _ = o.read_to_string(&mut out);
    }
    let status = child.wait()?;
    ctl.pid.store(0, Ordering::SeqCst);
    let stderr = err_reader.join().unwrap_or_default();
    if ctl.stopped() {
        bail!("Stopped");
    }
    match envelope(&out) {
        Ok(r) => Ok(r),
        Err(_) if out.trim().is_empty() => {
            let why = stderr.trim();
            bail!("claude exited ({status}){}", if why.is_empty() { String::new() } else { format!(": {}", last_lines(why, 3)) })
        }
        Err(e) => Err(e),
    }
}

fn last_lines(s: &str, n: usize) -> String {
    let v: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    v[v.len().saturating_sub(n)..].join(" · ")
}

/// Read `claude -p --output-format json` output.
pub fn envelope(out: &str) -> Result<Reply> {
    // Anything printed before the JSON (warnings) is skipped.
    let start = out.find('{').ok_or_else(|| anyhow!("claude gave no result"))?;
    let v: serde_json::Value = serde_json::from_str(out[start..].trim()).context("could not read claude's output")?;
    let session = v.get("session_id").and_then(|s| s.as_str()).unwrap_or_default().to_string();
    let cost = v.get("total_cost_usd").and_then(|c| c.as_f64()).unwrap_or(0.0);
    let result = v.get("result").and_then(|r| r.as_str()).unwrap_or_default().to_string();
    if v.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false) {
        let why = if result.is_empty() { v.get("subtype").and_then(|s| s.as_str()).unwrap_or("error").to_string() } else { result };
        bail!("Claude: {why}");
    }
    let data = match v.get("structured_output").filter(|s| s.is_object()) {
        Some(s) => s.clone(),
        None => serde_json::from_str::<serde_json::Value>(&result).ok().filter(|d| d.is_object()).unwrap_or_default(),
    };
    Ok(Reply { session, cost, data, text: result })
}

#[derive(Deserialize)]
struct RawFixes {
    #[serde(default)]
    reply: String,
    #[serde(default)]
    resolutions: Vec<RawFix>,
}

#[derive(Deserialize)]
struct RawFix {
    #[serde(default)]
    path: String,
    #[serde(default)]
    conflict: i64,
    #[serde(default)]
    resolution: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    reason: String,
}

/// Read Claude's resolutions, dropping any that make no sense.
pub fn parse_fixes(r: Reply) -> Result<FixOutcome> {
    if !r.data.is_object() {
        let text: String = r.text.chars().take(300).collect();
        bail!("Claude did not return resolutions: {text}");
    }
    let raw: RawFixes = serde_json::from_value(r.data)?;
    let fixes = raw
        .resolutions
        .into_iter()
        .filter_map(|f| {
            let choice = match f.resolution.trim().to_lowercase().as_str() {
                "left" => Choice::Left,
                "right" => Choice::Right,
                "left_then_right" => Choice::LeftThenRight,
                "right_then_left" => Choice::RightThenLeft,
                "custom" => Choice::Edited,
                _ => return None,
            };
            let mut lines: Vec<String> = f.text.split('\n').map(|l| l.trim_end_matches('\r').to_string()).collect();
            if lines.last().is_some_and(|l| l.is_empty()) {
                lines.pop();
            }
            let markers = lines.iter().any(|l| ["<<<<<<<", "=======", ">>>>>>>"].iter().any(|m| l.starts_with(m)));
            if f.conflict < 1 || (choice == Choice::Edited && markers) {
                return None;
            }
            let path = f.path.trim().replace('\\', "/").trim_start_matches("./").trim_start_matches('/').to_string();
            Some(Fix { path, conflict: f.conflict as usize - 1, choice, lines: if choice == Choice::Edited { lines } else { Vec::new() }, reason: f.reason.trim().to_string() })
        })
        .collect();
    Ok(FixOutcome { session: r.session, reply: raw.reply.trim().to_string(), fixes, cost: r.cost })
}

/// Whether an error says the session to resume is gone (Claude Code cleaned it up).
fn lost_session(e: &anyhow::Error, ctl: &Control) -> bool {
    !ctl.stopped() && format!("{e:#}").to_lowercase().contains("session")
}

/// Ask Claude to resolve the conflicts (blocking). `claude` makes a fresh command each
/// time it is called (a lost session is retried once as a new one).
pub fn fix_conflicts(job: FixJob, claude: impl Fn() -> Command, ctl: &Control) -> Result<FixOutcome> {
    let model = job.model.as_deref();
    let prompt = if job.session.is_some() { fix_follow_up(&job) } else { fix_prompt(&job) };
    let reply = match call(claude(), &job.dir, &prompt, job.session.as_deref(), model, ctl) {
        Err(e) if job.session.is_some() && lost_session(&e, ctl) => call(claude(), &job.dir, &fix_prompt(&job), None, model, ctl)?,
        r => r?,
    };
    parse_fixes(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_claudes_resolutions() {
        let out = r#"warning first
{"type":"result","is_error":false,"session_id":"s1","total_cost_usd":0.02,"result":"done","structured_output":{"reply":"Two fixed.","resolutions":[
 {"path":"./src\\a.ts","conflict":1,"resolution":"left_then_right","reason":"both needed"},
 {"path":"b.ts","conflict":2,"resolution":"custom","text":"x\r\ny\n","reason":"combined"},
 {"path":"b.ts","conflict":0,"resolution":"left","reason":"bad number"},
 {"path":"b.ts","conflict":3,"resolution":"custom","text":"<<<<<<< HEAD","reason":"markers"},
 {"path":"c.ts","conflict":1,"resolution":"maybe","reason":"unknown"}]}}"#;
        let o = parse_fixes(envelope(out).unwrap()).unwrap();
        assert_eq!((o.session.as_str(), o.reply.as_str(), o.cost), ("s1", "Two fixed.", 0.02));
        assert_eq!(o.fixes.len(), 2);
        assert_eq!((o.fixes[0].path.as_str(), o.fixes[0].conflict, o.fixes[0].choice), ("src/a.ts", 0, Choice::LeftThenRight));
        assert_eq!((o.fixes[1].conflict, &o.fixes[1].lines[..]), (1, &["x".to_string(), "y".into()][..]));
        assert!(envelope(r#"{"is_error":true,"result":"no credit"}"#).unwrap_err().to_string().contains("no credit"));
    }

    #[test]
    fn prompts_name_both_branches() {
        let job = FixJob {
            dir: PathBuf::new(),
            card: "TT-1".into(),
            title: "Totals".into(),
            task: "feature/x".into(),
            into: "main".into(),
            conflicts: "\n## a.txt\n".into(),
            instruction: Some("keep main's names".into()),
            session: None,
            model: None,
        };
        let p = fix_prompt(&job);
        assert!(p.contains("`feature/x` is being merged into `main`") && p.contains("keep main's names") && p.contains("## a.txt"), "{p}");
        assert!(fix_follow_up(&job).starts_with("keep main's names"));
    }
}

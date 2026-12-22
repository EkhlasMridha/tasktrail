//! Reading an agent CLI's own transcript (PLAN-30.md, 30.10 and 30.15a): the tokens a
//! session spent, and the parts of its conversation worth keeping. Only Claude's `.jsonl`
//! is read for tokens; Codex and opencode show nothing until their formats are known. The
//! conversation is read from Claude's and Codex's `.jsonl` and from `opencode export`.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The tokens one session spent, from its transcript's `usage` fields.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
}

impl TokenUsage {
    pub fn is_empty(&self) -> bool {
        *self == TokenUsage::default()
    }

    /// "41k in · 3k out · 1.2M cached": what came in at full price (new input and cache
    /// writes), what went out, and what was read from the cache.
    pub fn text(&self) -> String {
        format!("{} in · {} out · {} cached", short(self.input + self.cache_write), short(self.output), short(self.cache_read))
    }

    /// What the model read for one call.
    fn context(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }

    pub fn add(&mut self, o: &TokenUsage) {
        self.input += o.input;
        self.output += o.output;
        self.cache_read += o.cache_read;
        self.cache_write += o.cache_write;
    }
}

/// 950, 41k, 1.2M.
pub fn short(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{}k", (n + 500) / 1000),
        _ => {
            let tenths = (n + 50_000) / 100_000;
            if tenths % 10 == 0 {
                format!("{}M", tenths / 10)
            } else {
                format!("{}.{}M", tenths / 10, tenths % 10)
            }
        }
    }
}

/// Unix seconds from an RFC 3339 time as the CLIs write it (`2026-12-18T10:02:03.123Z`,
/// or with an offset). `None` when it isn't one.
pub fn parse_time(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    // Days since 1970 from a civil date (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let mut secs = days * 86_400 + h * 3600 + mi * 60 + se;
    // The offset, after any fraction.
    let rest = &s[19..];
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign) = rest.chars().next().filter(|c| *c == '+' || *c == '-') {
        let off = &rest[1..];
        let (oh, om) = (off.get(0..2)?.parse::<i64>().ok()?, off.get(3..5).and_then(|m| m.parse::<i64>().ok()).unwrap_or(0));
        let o = oh * 3600 + om * 60;
        secs += if sign == '+' { -o } else { o };
    }
    u64::try_from(secs).ok()
}

/// One line of a Claude transcript, as far as TaskTrail reads it.
#[derive(Debug, Deserialize)]
struct ClaudeLine {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    subtype: String,
    #[serde(default)]
    timestamp: String,
    #[serde(default, rename = "isSidechain")]
    is_sidechain: bool,
    #[serde(default)]
    message: Option<ClaudeMessage>,
}

#[derive(Debug, Deserialize)]
struct ClaudeMessage {
    #[serde(default)]
    id: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    content: serde_json::Value,
    #[serde(default)]
    usage: Option<ClaudeUsage>,
}

#[derive(Debug, Deserialize)]
struct ClaudeUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
}

/// One run's model calls, as far as its transcript tells: how large its context was, and
/// what it did. The context of a call is everything the model read for it: new input, cache
/// reads and cache writes together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunStats {
    /// Model calls, subagents' too.
    #[serde(default)]
    pub calls: u64,
    #[serde(default)]
    pub tool_calls: u64,
    /// The main conversation's context at the run's first call, its largest and its last.
    #[serde(default)]
    pub first_context: u64,
    #[serde(default)]
    pub peak_context: u64,
    #[serde(default)]
    pub last_context: u64,
    /// Times the conversation was compacted.
    #[serde(default)]
    pub compactions: u64,
}

/// What one run spent: its tokens (its subagents' too) and its calls.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunUsage {
    pub tokens: TokenUsage,
    pub stats: RunStats,
}

/// What a Claude run spent, from its `.jsonl` and its subagents': every assistant
/// message's `usage`, counted once per message (Claude Code writes one line per content
/// block, all with the same message id), between `since` and `until` (a resumed session
/// shares its transcript with the other runs). `None` when the file can't be read or holds
/// no usage.
pub fn claude_run(path: &Path, since: u64, until: Option<u64>) -> Option<RunUsage> {
    let mut calls = Calls::default();
    calls.read(&std::fs::read_to_string(path).ok()?, since, until, false);
    for sub in subagent_files(path) {
        if let Ok(text) = std::fs::read_to_string(sub) {
            calls.read(&text, since, until, true);
        }
    }
    Some(calls.total()).filter(|u| !u.tokens.is_empty())
}

/// The transcripts of a session's subagents: `<session>/subagents/**/*.jsonl` next to its
/// own (Claude Code also keeps compaction's own calls there, as `calls.jsonl.record`).
fn subagent_files(path: &Path) -> Vec<std::path::PathBuf> {
    let mut dirs = vec![path.with_extension("").join("subagents")];
    let mut files = vec![];
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => dirs.push(e.path()),
                Ok(t) if t.is_file() && e.file_name().to_string_lossy().contains(".jsonl") => files.push(e.path()),
                _ => {}
            }
        }
    }
    files.sort();
    files
}

/// The model calls and tool calls found so far, once each.
#[derive(Default)]
struct Calls {
    order: Vec<String>,
    by_id: std::collections::HashMap<String, TokenUsage>,
    /// The main conversation's calls, in order.
    main: Vec<String>,
    tools: std::collections::HashSet<String>,
    compactions: u64,
}

impl Calls {
    fn read(&mut self, text: &str, since: u64, until: Option<u64>, subagent: bool) {
        for line in text.lines() {
            let Ok(l) = serde_json::from_str::<ClaudeLine>(line) else { continue };
            if parse_time(&l.timestamp).is_some_and(|t| t < since || until.is_some_and(|u| t > u)) {
                continue;
            }
            if l.kind == "system" && l.subtype == "compact_boundary" && !subagent {
                self.compactions += 1;
            }
            if l.kind != "assistant" {
                continue;
            }
            let Some(m) = l.message else { continue };
            // The CLI's own messages (an error, a limit): no model was called.
            if m.model == "<synthetic>" {
                continue;
            }
            for block in m.content.as_array().into_iter().flatten().filter(|b| b["type"] == "tool_use") {
                let id = block["id"].as_str().map(str::to_string).unwrap_or_else(|| format!("tool-{}", self.tools.len()));
                self.tools.insert(id);
            }
            let Some(u) = m.usage else { continue };
            let usage = TokenUsage { input: u.input_tokens, output: u.output_tokens, cache_read: u.cache_read_input_tokens, cache_write: u.cache_creation_input_tokens };
            let id = if m.id.is_empty() { format!("line-{}", self.order.len()) } else { m.id };
            // The last line of a message has its final output count.
            if self.by_id.insert(id.clone(), usage).is_none() {
                self.order.push(id.clone());
                if !subagent && !l.is_sidechain {
                    self.main.push(id);
                }
            }
        }
    }

    fn total(&self) -> RunUsage {
        let mut tokens = TokenUsage::default();
        for id in &self.order {
            tokens.add(&self.by_id[id]);
        }
        let context: Vec<u64> = self.main.iter().map(|id| self.by_id[id].context()).collect();
        RunUsage {
            tokens,
            stats: RunStats {
                calls: self.order.len() as u64,
                tool_calls: self.tools.len() as u64,
                first_context: context.first().copied().unwrap_or(0),
                peak_context: context.iter().copied().max().unwrap_or(0),
                last_context: context.last().copied().unwrap_or(0),
                compactions: self.compactions,
            },
        }
    }
}

// --- the conversation (PLAN-30.md, 30.15a) ---------------------------------------------

/// Who said something in a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    /// A message that went in to the agent: the user's, or one TaskTrail typed in.
    User,
    /// The agent's own text reply.
    Agent,
}

/// One message of a session's conversation, without its tool calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Said {
    /// When, in Unix seconds, when the transcript says.
    pub at: Option<u64>,
    pub who: Speaker,
    pub text: String,
}

/// What a transcript holds worth keeping: the messages, and the files the agent's edit
/// tools changed (names only, decision 8).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conversation {
    pub said: Vec<Said>,
    pub files: Vec<String>,
}

impl Conversation {
    fn say(&mut self, at: Option<u64>, who: Speaker, text: &str) {
        let text = text.trim();
        if !text.is_empty() {
            self.said.push(Said { at, who, text: text.to_string() });
        }
    }

    fn file(&mut self, path: &str) {
        let path = path.trim().replace('\\', "/");
        if !path.is_empty() && !self.files.contains(&path) {
            self.files.push(path);
        }
    }
}

/// The transcript formats read for a session's context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Claude Code's `.jsonl`.
    Claude,
    /// Codex's rollout `.jsonl`.
    Codex,
}

/// Reads one line of a `.jsonl` transcript into `conv`, leaving out everything from before
/// `since` (the run's start: a resumed run shares the file with the earlier ones).
pub fn read_line(format: Format, line: &str, since: u64, conv: &mut Conversation) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { return };
    match format {
        Format::Claude => claude_line(&v, since, conv),
        Format::Codex => codex_line(&v, since, conv),
    }
}

/// A whole `.jsonl` transcript's conversation, from `since` on.
pub fn conversation(format: Format, text: &str, since: u64) -> Conversation {
    let mut conv = Conversation::default();
    for line in text.lines() {
        read_line(format, line, since, &mut conv);
    }
    conv
}

/// `None` when the entry is from before the run started.
fn when(v: &serde_json::Value, since: u64) -> Option<Option<u64>> {
    let at = v["timestamp"].as_str().and_then(parse_time);
    match at {
        Some(t) if t < since => None,
        _ => Some(at),
    }
}

/// The tools that change files, and where their input names the file.
const EDIT_TOOLS: &[(&str, &str)] = &[("Edit", "file_path"), ("MultiEdit", "file_path"), ("Write", "file_path"), ("NotebookEdit", "notebook_path")];

fn claude_line(v: &serde_json::Value, since: u64, conv: &mut Conversation) {
    let kind = v["type"].as_str().unwrap_or("");
    if !matches!(kind, "user" | "assistant") {
        return;
    }
    // A subagent's own conversation, the CLI's own notes, and tool results.
    if v["isSidechain"].as_bool() == Some(true) || v["isMeta"].as_bool() == Some(true) || !v["toolUseResult"].is_null() {
        return;
    }
    let Some(at) = when(v, since) else { return };
    let content = &v["message"]["content"];
    if kind == "user" {
        let text = match content {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Array(blocks) => blocks.iter().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n"),
            _ => return,
        };
        if let Some(text) = user_text(&text) {
            conv.say(at, Speaker::User, &text);
        }
        return;
    }
    let Some(blocks) = content.as_array() else { return };
    for b in blocks {
        match b["type"].as_str().unwrap_or("") {
            "text" => conv.say(at, Speaker::Agent, b["text"].as_str().unwrap_or("")),
            "tool_use" => {
                let name = b["name"].as_str().unwrap_or("");
                if let Some((_, field)) = EDIT_TOOLS.iter().find(|(t, _)| *t == name) {
                    if let Some(path) = b["input"][*field].as_str() {
                        conv.file(path);
                    }
                }
            }
            _ => {}
        }
    }
}

/// A user message as the user or TaskTrail wrote it, without the text the CLI adds
/// (system reminders, slash-command records, interruptions). `None` when nothing is left.
fn user_text(text: &str) -> Option<String> {
    let mut s = text.to_string();
    while let Some(start) = s.find("<system-reminder>") {
        match s[start..].find("</system-reminder>") {
            Some(end) => s.replace_range(start..start + end + "</system-reminder>".len(), ""),
            None => s.truncate(start),
        }
    }
    let t = s.trim();
    const CLI_OWN: &[&str] = &[
        "<command-name>",
        "<command-message>",
        "<command-args>",
        "<local-command-stdout>",
        "<local-command-stderr>",
        "<local-command-caveat>",
        "Caveat: ",
        "[Request interrupted by user",
        "<environment_context>",
        "<user_instructions>",
        "<turn_aborted>",
        "# AGENTS.md instructions",
    ];
    if t.is_empty() || CLI_OWN.iter().any(|p| t.starts_with(p)) {
        return None;
    }
    Some(t.to_string())
}

fn codex_line(v: &serde_json::Value, since: u64, conv: &mut Conversation) {
    // Newer rollouts wrap each item: {"timestamp", "type": "response_item", "payload": {…}}.
    let item = if v["type"] == "response_item" { &v["payload"] } else { v };
    let Some(at) = when(v, since) else { return };
    match item["type"].as_str().unwrap_or("") {
        "message" => {
            let who = match item["role"].as_str().unwrap_or("") {
                "user" => Speaker::User,
                "assistant" => Speaker::Agent,
                _ => return,
            };
            let text: Vec<&str> = item["content"]
                .as_array()
                .map(|blocks| blocks.iter().filter(|b| matches!(b["type"].as_str(), Some("input_text" | "output_text" | "text"))).filter_map(|b| b["text"].as_str()).collect())
                .unwrap_or_default();
            let text = text.join("\n");
            match who {
                Speaker::User => {
                    if let Some(t) = user_text(&text) {
                        conv.say(at, who, &t);
                    }
                }
                Speaker::Agent => conv.say(at, who, &text),
            }
        }
        // `apply_patch`, as a function call (its arguments hold the patch) or a custom one.
        "function_call" | "custom_tool_call" if item["name"] == "apply_patch" => {
            let patch = match item["input"].as_str() {
                Some(p) => p.to_string(),
                None => {
                    let args = item["arguments"].as_str().unwrap_or("");
                    serde_json::from_str::<serde_json::Value>(args).ok().and_then(|a| a["input"].as_str().map(str::to_string)).unwrap_or_else(|| args.to_string())
                }
            };
            for line in patch.lines() {
                for head in ["*** Add File: ", "*** Update File: ", "*** Delete File: ", "*** Move to: "] {
                    if let Some(path) = line.strip_prefix(head) {
                        conv.file(path);
                    }
                }
            }
        }
        _ => {}
    }
}

/// The conversation in what `opencode export <session>` prints (one JSON document with
/// the session's messages and their parts), from `since` on. `None` when it isn't that.
/// The format is to be checked on the user's machine (PLAN-30.md, 30.15a).
pub fn opencode_conversation(json: &str, since: u64) -> Option<Conversation> {
    // Some versions print a line or two before the document.
    let start = json.find('{')?;
    let v: serde_json::Value = serde_json::from_str(&json[start..]).ok()?;
    let messages = v["messages"].as_array()?;
    let mut conv = Conversation::default();
    for m in messages {
        let info = &m["info"];
        let at = info["time"]["created"].as_u64().map(|ms| if ms > 100_000_000_000 { ms / 1000 } else { ms });
        if at.is_some_and(|t| t < since) {
            continue;
        }
        let who = match info["role"].as_str().unwrap_or("") {
            "user" => Speaker::User,
            "assistant" => Speaker::Agent,
            _ => continue,
        };
        let Some(parts) = m["parts"].as_array() else { continue };
        for p in parts {
            match p["type"].as_str().unwrap_or("") {
                "text" if p["synthetic"].as_bool() != Some(true) => {
                    let text = p["text"].as_str().unwrap_or("");
                    match who {
                        Speaker::User => {
                            if let Some(t) = user_text(text) {
                                conv.say(at, who, &t);
                            }
                        }
                        Speaker::Agent => conv.say(at, who, text),
                    }
                }
                "tool" if matches!(p["tool"].as_str(), Some("edit" | "write" | "multiedit" | "patch")) => {
                    if let Some(path) = p["state"]["input"]["filePath"].as_str() {
                        conv.file(path);
                    }
                }
                _ => {}
            }
        }
    }
    Some(conv)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(id: &str, at: &str, input: u64, output: u64, read: u64, write: u64) -> String {
        serde_json::json!({
            "type": "assistant", "timestamp": at,
            "message": {"id": id, "role": "assistant", "content": [{"type": "text", "text": "hi"}],
                "usage": {"input_tokens": input, "output_tokens": output, "cache_read_input_tokens": read, "cache_creation_input_tokens": write}}
        })
        .to_string()
    }

    #[test]
    fn usage_adds_up_once_per_message() {
        let text = [
            serde_json::json!({"type": "user", "timestamp": "2026-12-18T10:00:00Z", "message": {"role": "user", "content": "go"}}).to_string(),
            line("m1", "2026-12-18T10:00:01Z", 10, 1, 1000, 500),
            // The same message again, a second content block with its final count.
            line("m1", "2026-12-18T10:00:02Z", 10, 7, 1000, 500),
            line("m2", "2026-12-18T10:00:03.250Z", 3, 20, 2000, 0),
            "not json".to_string(),
        ]
        .join("\n");
        let of = |text: &str, since, until| {
            let mut c = Calls::default();
            c.read(text, since, until, false);
            c.total()
        };
        let u = of(&text, 0, None);
        assert_eq!(u.tokens, TokenUsage { input: 13, output: 27, cache_read: 3000, cache_write: 500 });
        // The context is one call's, never the running total.
        assert_eq!(u.stats, RunStats { calls: 2, tool_calls: 0, first_context: 1510, peak_context: 2003, last_context: 2003, compactions: 0 });
        // From a later start, only the later message counts.
        let since = parse_time("2026-12-18T10:00:03Z").unwrap();
        assert_eq!(of(&text, since, None).tokens, TokenUsage { input: 3, output: 20, cache_read: 2000, cache_write: 0 });
        // Up to the run's end, a later run of the same conversation doesn't.
        assert_eq!(of(&text, 0, Some(since - 1)).tokens, TokenUsage { input: 10, output: 7, cache_read: 1000, cache_write: 500 });
    }

    #[test]
    fn a_run_counts_tools_compactions_and_subagents() {
        let dir = std::env::temp_dir().join(format!("tt-run-usage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let subs = dir.join("s1").join("subagents").join("deep");
        std::fs::create_dir_all(&subs).unwrap();
        let tool = |id: &str, tool: &str, read: u64| {
            serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:00:00Z", "message": {"id": id, "model": "opus",
                "content": [{"type": "tool_use", "id": tool, "name": "Read"}],
                "usage": {"input_tokens": 1, "output_tokens": 2, "cache_read_input_tokens": read, "cache_creation_input_tokens": 0}}})
            .to_string()
        };
        let main = [
            tool("m1", "t1", 90),
            tool("m1", "t2", 90),
            serde_json::json!({"type": "system", "subtype": "compact_boundary", "timestamp": "2026-12-18T10:00:00Z"}).to_string(),
            tool("m2", "t3", 20),
            serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:00:00Z", "message": {"id": "e", "model": "<synthetic>",
                "content": [{"type": "text", "text": "limit"}], "usage": {"input_tokens": 0, "output_tokens": 0}}})
            .to_string(),
        ];
        let path = dir.join("s1.jsonl");
        std::fs::write(&path, main.join("\n")).unwrap();
        std::fs::write(subs.join("agent-1.jsonl"), tool("x1", "t9", 5000)).unwrap();
        std::fs::write(subs.join("notes.txt"), tool("x2", "t10", 7)).unwrap();
        let u = claude_run(&path, 0, None).unwrap();
        assert_eq!(u.tokens, TokenUsage { input: 3, output: 6, cache_read: 5110, cache_write: 0 });
        // The subagent's calls count; its context isn't the conversation's.
        assert_eq!(u.stats, RunStats { calls: 3, tool_calls: 4, first_context: 91, peak_context: 91, last_context: 21, compactions: 1 });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_transcript_has_no_usage() {
        assert_eq!(claude_run(Path::new("/nowhere/at/all.jsonl"), 0, None), None);
    }

    #[test]
    fn numbers_read_short() {
        let u = TokenUsage { input: 40_600, output: 2_900, cache_read: 1_234_567, cache_write: 400 };
        assert_eq!(u.text(), "41k in · 3k out · 1.2M cached");
        assert_eq!(short(950), "950");
        assert_eq!(short(2_000_000), "2M");
    }

    #[test]
    fn times_parse_as_the_clis_write_them() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-12-18T10:02:03.123Z"), parse_time("2026-12-18T10:02:03Z"));
        assert_eq!(parse_time("2026-12-18T12:02:03+02:00"), parse_time("2026-12-18T10:02:03Z"));
        let t = parse_time("2025-12-14T08:13:20Z").unwrap();
        assert_eq!(crate::model::utc_time(t), "2025-12-14 08:13");
        assert_eq!(parse_time("yesterday"), None);
    }

    fn j(v: serde_json::Value) -> String {
        v.to_string()
    }

    /// A Claude transcript with tool calls, their results, thinking and the CLI's own text.
    pub(crate) fn claude_sample() -> String {
        [
            j(serde_json::json!({"type": "user", "timestamp": "2026-12-18T09:00:00Z", "message": {"role": "user", "content": "an earlier run's prompt"}})),
            j(serde_json::json!({"type": "user", "timestamp": "2026-12-18T10:02:00Z", "message": {"role": "user", "content": "TaskTrail's Worker prompt: read C:/data/cards/TK-1/brief.md"}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:02:05Z", "message": {"id": "a1", "role": "assistant", "content": [{"type": "thinking", "thinking": "secret musing"}]}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:02:06Z", "message": {"id": "a1", "role": "assistant", "content": [{"type": "text", "text": "Reading the brief."}]}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:02:07Z", "message": {"id": "a1", "role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "C:/data/cards/TK-1/brief.md"}}]}})),
            j(serde_json::json!({"type": "user", "timestamp": "2026-12-18T10:02:08Z", "toolUseResult": {"file": "x"}, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "THE WHOLE BRIEF"}]}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:03:00Z", "message": {"id": "a2", "role": "assistant", "content": [{"type": "tool_use", "id": "t2", "name": "Edit", "input": {"file_path": "C:\\work\\TK-1\\src\\footer.tsx", "old_string": "a", "new_string": "b"}}]}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:03:01Z", "message": {"id": "a3", "role": "assistant", "content": [{"type": "tool_use", "id": "t3", "name": "Bash", "input": {"command": "tasktrail agent state \"half done\""}}]}})),
            j(serde_json::json!({"type": "user", "timestamp": "2026-12-18T10:05:00Z", "message": {"role": "user", "content": "use the shared formatter, not a new one<system-reminder>a reminder</system-reminder>"}})),
            j(serde_json::json!({"type": "user", "timestamp": "2026-12-18T10:05:01Z", "isMeta": true, "message": {"role": "user", "content": "<local-command-caveat>Caveat</local-command-caveat>"}})),
            j(serde_json::json!({"type": "user", "timestamp": "2026-12-18T10:05:02Z", "message": {"role": "user", "content": "<command-name>/clear</command-name>"}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:05:30Z", "isSidechain": true, "message": {"id": "s1", "role": "assistant", "content": [{"type": "text", "text": "a subagent talking"}]}})),
            j(serde_json::json!({"type": "assistant", "timestamp": "2026-12-18T10:06:00Z", "message": {"id": "a4", "role": "assistant", "content": [{"type": "text", "text": "Using formatMoney from utils."}, {"type": "tool_use", "id": "t4", "name": "Write", "input": {"file_path": "C:/work/TK-1/src/utils/money.ts", "content": "…"}}]}})),
            j(serde_json::json!({"type": "system", "timestamp": "2026-12-18T10:06:01Z", "content": "a hook ran"})),
        ]
        .join("\n")
    }

    #[test]
    fn a_claude_conversation_keeps_the_messages_and_drops_the_tool_calls() {
        let since = parse_time("2026-12-18T10:00:00Z").unwrap();
        let c = conversation(Format::Claude, &claude_sample(), since);
        let texts: Vec<(Speaker, &str)> = c.said.iter().map(|s| (s.who, s.text.as_str())).collect();
        assert_eq!(
            texts,
            vec![
                (Speaker::User, "TaskTrail's Worker prompt: read C:/data/cards/TK-1/brief.md"),
                (Speaker::Agent, "Reading the brief."),
                (Speaker::User, "use the shared formatter, not a new one"),
                (Speaker::Agent, "Using formatMoney from utils."),
            ]
        );
        assert_eq!(c.files, vec!["C:/work/TK-1/src/footer.tsx", "C:/work/TK-1/src/utils/money.ts"]);
        assert_eq!(c.said[1].at, parse_time("2026-12-18T10:02:06Z"));
        // From the start of the file, the earlier run's prompt is there too.
        assert_eq!(conversation(Format::Claude, &claude_sample(), 0).said.len(), 5);
    }

    #[test]
    fn a_codex_rollout_keeps_its_messages_and_the_patched_files() {
        let text = [
            j(serde_json::json!({"timestamp": "2026-12-18T10:00:00Z", "type": "session_meta", "payload": {"id": "x"}})),
            j(serde_json::json!({"timestamp": "2026-12-18T10:00:01Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "<environment_context>cwd</environment_context>"}]}})),
            j(serde_json::json!({"timestamp": "2026-12-18T10:00:02Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "do the task"}]}})),
            j(serde_json::json!({"timestamp": "2026-12-18T10:00:03Z", "type": "response_item", "payload": {"type": "reasoning", "summary": [{"type": "summary_text", "text": "thinking"}]}})),
            j(serde_json::json!({"timestamp": "2026-12-18T10:00:04Z", "type": "response_item", "payload": {"type": "function_call", "name": "shell", "arguments": "{\"command\":[\"ls\"]}"}})),
            j(serde_json::json!({"timestamp": "2026-12-18T10:00:05Z", "type": "response_item", "payload": {"type": "function_call_output", "output": "LOTS"}})),
            j(serde_json::json!({"timestamp": "2026-12-18T10:00:06Z", "type": "response_item", "payload": {"type": "custom_tool_call", "name": "apply_patch", "input": "*** Begin Patch\n*** Update File: src/a.rs\n@@\n-x\n+y\n*** Add File: src/b.rs\n+z\n*** End Patch"}})),
            j(serde_json::json!({"timestamp": "2026-12-18T10:00:07Z", "type": "event_msg", "payload": {"type": "agent_message", "message": "Done."}})),
            j(serde_json::json!({"timestamp": "2026-12-18T10:00:07Z", "type": "response_item", "payload": {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]}})),
        ]
        .join("\n");
        let c = conversation(Format::Codex, &text, 0);
        let texts: Vec<(Speaker, &str)> = c.said.iter().map(|s| (s.who, s.text.as_str())).collect();
        assert_eq!(texts, vec![(Speaker::User, "do the task"), (Speaker::Agent, "Done.")]);
        assert_eq!(c.files, vec!["src/a.rs", "src/b.rs"]);
    }

    #[test]
    fn an_opencode_export_keeps_its_text_parts() {
        let json = j(serde_json::json!({"info": {"id": "ses_1"}, "messages": [
            {"info": {"role": "user", "time": {"created": 1_765_700_000_000u64}}, "parts": [{"type": "text", "text": "fix it"}, {"type": "text", "synthetic": true, "text": "added by opencode"}]},
            {"info": {"role": "assistant", "time": {"created": 1_765_700_010_000u64}}, "parts": [{"type": "reasoning", "text": "hm"}, {"type": "tool", "tool": "edit", "state": {"input": {"filePath": "/w/src/a.ts"}, "output": "big"}}, {"type": "text", "text": "Fixed."}]},
        ]}));
        let c = opencode_conversation(&format!("Exporting session…\n{json}"), 0).unwrap();
        assert_eq!(c.said.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["fix it", "Fixed."]);
        assert_eq!(c.said[1].at, Some(1_765_700_010));
        assert_eq!(c.files, vec!["/w/src/a.ts"]);
        assert!(opencode_conversation("no such session", 0).is_none());
        assert_eq!(opencode_conversation(&json, 1_765_700_005).unwrap().said.len(), 1);
    }

}

//! VivaOS through its bridge, without an AI run (PLAN-30.md, 30.1b). The vivaos MCP server
//! is a local bridge program that Claude Code starts and talks to over stdio; TaskTrail
//! starts the same command (from the vivaos entry in Claude Code's config) and talks to it
//! itself: `initialize`, then `tools/call` for `vivaos_get_item`, `vivaos_list_items`,
//! `vivaos_create_story`, `vivaos_update_item`, `vivaos_log_work` and
//! `vivaos_update_worklog`. One copy is kept
//! running for all of TaskTrail's calls, and started again once when it went away.
//!
//! The tools' arguments are taken from their own schemas (`tools/list`) and their answers
//! read leniently, because their exact shapes are to be checked on the user's machine. So
//! whatever goes wrong with the bridge itself (no entry, not a stdio server, it doesn't
//! start, an unknown tool or answer) gives `Direct::Unavailable`, and the call goes the way
//! it went before: a slim Claude run (30.1a). Only VivaOS's own answer that it can't be
//! reached (the browser side isn't connected) is the call's error, as it was.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};

/// How long one bridge answer may take (a VivaOS round trip through the browser).
const ANSWER_LIMIT: Duration = Duration::from_secs(60);
/// How long the bridge may take to start and answer `initialize`.
const START_LIMIT: Duration = Duration::from_secs(20);
const PROTOCOL: &str = "2025-06-18";
/// How long (ms) a newly started bridge waits for the browser extension to connect to it.
const EXTENSION_WAIT_MS: &str = "15000";

/// How a direct call went.
#[derive(Debug)]
pub enum Direct<T> {
    Done(T),
    /// VivaOS answered with an error the user has to see (as today's `ON_ERROR` answer).
    VivaOs(String),
    /// The bridge can't be used for this call: it goes through Claude instead.
    Unavailable(String),
}

impl<T> Direct<T> {
    /// A failed outcome as another kind's (`Done` can't be carried over: it becomes
    /// `Unavailable`).
    pub fn map_into<U>(self) -> Direct<U> {
        match self {
            Direct::Done(_) => Direct::Unavailable("unexpected answer".into()),
            Direct::VivaOs(e) => Direct::VivaOs(e),
            Direct::Unavailable(e) => Direct::Unavailable(e),
        }
    }
}

/// One JSON-RPC conversation over a line-based stream.
pub struct Client {
    to: Box<dyn Write + Send>,
    lines: mpsc::Receiver<String>,
    next: u64,
}

impl Client {
    /// Over `to` and the lines read from the server (each one JSON message).
    pub fn new(to: Box<dyn Write + Send>, lines: mpsc::Receiver<String>) -> Client {
        Client { to, lines, next: 1 }
    }

    /// Reads `from` line by line on a thread of its own.
    pub fn reading(from: impl std::io::Read + Send + 'static) -> mpsc::Receiver<String> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(from).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        rx
    }

    fn send(&mut self, msg: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(msg)?;
        line.push(b'\n');
        self.to.write_all(&line)?;
        self.to.flush()?;
        Ok(())
    }

    /// A request and its answer's `result` (an `error` answer is an error).
    pub fn request(&mut self, method: &str, params: Value, limit: Duration) -> Result<Value> {
        let id = self.next;
        self.next += 1;
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))?;
        let deadline = std::time::Instant::now() + limit;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let line = self.lines.recv_timeout(left).map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => anyhow!("the VivaOS bridge didn't answer {method} in {}s", limit.as_secs()),
                mpsc::RecvTimeoutError::Disconnected => anyhow!("the VivaOS bridge closed"),
            })?;
            // Anything that isn't JSON (a log line) and messages for others are skipped.
            let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else { continue };
            if msg["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(err) = msg.get("error").filter(|e| !e.is_null()) {
                bail!("{}", err["message"].as_str().unwrap_or("the bridge refused the call"));
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    pub fn notify(&mut self, method: &str) -> Result<()> {
        self.send(&json!({ "jsonrpc": "2.0", "method": method }))
    }

    /// `initialize`, then the tools it has, by name, with their input schemas.
    pub fn start(&mut self) -> Result<HashMap<String, Value>> {
        let init = json!({ "protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": { "name": "tasktrail", "version": env!("CARGO_PKG_VERSION") } });
        self.request("initialize", init, START_LIMIT)?;
        self.notify("notifications/initialized")?;
        let list = self.request("tools/list", json!({}), START_LIMIT)?;
        Ok(list["tools"].as_array().map(|t| t.iter().filter_map(|t| Some((t["name"].as_str()?.to_string(), t["inputSchema"].clone()))).collect()).unwrap_or_default())
    }

    /// `tools/call`: its text as JSON when it is JSON (else as a string), or VivaOS's error.
    pub fn call(&mut self, name: &str, args: Value) -> Result<std::result::Result<Value, String>> {
        let r = self.request("tools/call", json!({ "name": name, "arguments": args }), ANSWER_LIMIT)?;
        let text: Vec<&str> = r["content"].as_array().map(|c| c.iter().filter_map(|b| b["text"].as_str()).collect()).unwrap_or_default();
        let text = text.join("\n");
        if r["isError"].as_bool() == Some(true) {
            return Ok(Err(if text.trim().is_empty() { "the tool failed".into() } else { text.trim().to_string() }));
        }
        if let Some(s) = r.get("structuredContent").filter(|s| !s.is_null()) {
            return Ok(Ok(s.clone()));
        }
        Ok(Ok(serde_json::from_str(text.trim()).unwrap_or(Value::String(text))))
    }
}

/// The bridge program, running, with its tools.
pub struct Bridge {
    child: Option<Child>,
    client: Client,
    tools: HashMap<String, Value>,
}

impl Drop for Bridge {
    fn drop(&mut self) {
        if let Some(c) = self.child.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

impl Bridge {
    /// Over an existing conversation (tests).
    pub fn over(mut client: Client) -> Result<Bridge> {
        let tools = client.start()?;
        Ok(Bridge { child: None, client, tools })
    }

    /// Starts the command of the vivaos entry (`{"command", "args", "env"}`), a stdio server.
    fn spawn(entry: &Value, dir: &Path) -> Result<Bridge> {
        if entry["type"].as_str().is_some_and(|t| t != "stdio") || entry.get("url").is_some() {
            bail!("the vivaos server isn't a local program (it is {})", entry["type"].as_str().unwrap_or("a URL"));
        }
        let program = entry["command"].as_str().filter(|c| !c.trim().is_empty()).ok_or_else(|| anyhow!("the vivaos entry has no command"))?;
        let args: Vec<&str> = entry["args"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let command = |through_cmd: bool| {
            let mut cmd = if through_cmd {
                // `npx`, `node` and the like are `.cmd` files on Windows, which only cmd.exe starts.
                let mut c = Command::new("cmd.exe");
                c.args(["/d", "/c", program]);
                c
            } else {
                Command::new(program)
            };
            cmd.args(&args);
            // A copy that starts as the hub waits this long for the browser extension to
            // find it; the bridge's own 5s default is shorter than the extension's reconnect,
            // so the first call after a start failed with "not connected". The entry's env wins.
            cmd.env("VIVAOS_EXTENSION_WAIT_MS", EXTENSION_WAIT_MS);
            if let Some(env) = entry["env"].as_object() {
                for (k, v) in env {
                    if let Some(v) = v.as_str() {
                        cmd.env(k, v);
                    }
                }
            }
            cmd.current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
            }
            cmd
        };
        let started = match command(false).spawn() {
            Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::NotFound => command(true).spawn(),
            other => other,
        };
        let mut child = started.map_err(|e| anyhow!("starting the vivaos bridge ({program}): {e}"))?;
        let stdin = child.stdin.take().ok_or_else(|| anyhow!("no stdin"))?;
        let stdout = child.stdout.take().ok_or_else(|| anyhow!("no stdout"))?;
        let mut client = Client::new(Box::new(stdin), Client::reading(stdout));
        let tools = client.start()?;
        Ok(Bridge { child: Some(child), client, tools })
    }

    fn alive(&mut self) -> bool {
        self.child.as_mut().is_none_or(|c| matches!(c.try_wait(), Ok(None)))
    }

    /// Calls `tool` with arguments made from its schema by `args`.
    pub fn call(&mut self, tool: &str, args: impl FnOnce(&Schema) -> Result<Value>) -> Direct<Value> {
        let Some(schema) = self.tools.get(tool).cloned() else { return Direct::Unavailable(format!("the bridge has no {tool}")) };
        let args = match args(&Schema(schema)) {
            Ok(a) => a,
            Err(e) => return Direct::Unavailable(format!("{tool}'s arguments: {e:#}")),
        };
        match self.client.call(tool, args) {
            Ok(Ok(v)) => Direct::Done(v),
            Ok(Err(text)) if unreachable(&text) => Direct::VivaOs(text),
            // VivaOS doesn't know it: an answer, not a failure.
            Ok(Err(text)) if not_found(&text) => Direct::Done(Value::Null),
            Ok(Err(text)) => Direct::Unavailable(format!("{tool}: {text}")),
            Err(e) => Direct::Unavailable(format!("{tool}: {e:#}")),
        }
    }
}

/// VivaOS's own "can't be reached" answers, which a Claude run would only repeat.
fn unreachable(text: &str) -> bool {
    let t = text.to_lowercase();
    ["not connected", "extension", "signed out", "sign in", "log in", "unreachable", "can't reach", "cannot reach", "no browser", "not logged"].iter().any(|w| t.contains(w))
}

/// VivaOS's "no such card" answers.
fn not_found(text: &str) -> bool {
    let t = text.to_lowercase();
    t.contains("not found") || t.contains("no item") || t.contains("does not exist") || t.contains("doesn't exist") || t.contains("no such")
}

/// A tool's input schema, to name its arguments.
pub struct Schema(pub Value);

impl Schema {
    fn props(&self) -> Option<&Map<String, Value>> {
        self.0["properties"].as_object()
    }

    /// The first of `names` the tool takes.
    pub fn name(&self, names: &[&str]) -> Option<String> {
        let props = self.props()?;
        names.iter().find(|n| props.contains_key(**n)).map(|n| n.to_string()).or_else(|| {
            // Any case, `_` or not: `itemCode` for `item_code`.
            let plain = |s: &str| s.to_lowercase().replace('_', "");
            props.keys().find(|k| names.iter().any(|n| plain(k) == plain(n))).cloned()
        })
    }

    /// `names`' argument, required: an error names what is missing.
    pub fn need(&self, names: &[&str]) -> Result<String> {
        self.name(names).ok_or_else(|| anyhow!("it takes none of {}", names.join(", ")))
    }

    /// The values an argument's schema lists (an enum, or the enum of an array's items).
    pub fn choices(&self, arg: &str) -> Vec<String> {
        let p = &self.0["properties"][arg];
        let list = p["enum"].as_array().or_else(|| p["items"]["enum"].as_array());
        list.map(|l| l.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
    }

    /// Whether the argument is an array.
    pub fn is_list(&self, arg: &str) -> bool {
        self.0["properties"][arg]["type"].as_str() == Some("array")
    }
}

/// The bridge entry finder, set once by the daemon (it knows Claude Code's config).
static FINDER: OnceLock<fn(&Path) -> Option<Value>> = OnceLock::new();
/// The bridges running, by their command line: one copy for all of TaskTrail's calls.
static BRIDGES: OnceLock<Mutex<HashMap<String, Bridge>>> = OnceLock::new();

/// Off: every call goes through Claude (the `integrations.vivaos_bridge` setting).
static ENABLED: AtomicBool = AtomicBool::new(true);

/// Lets the direct calls find the vivaos entry for a folder. Without it (or without an
/// entry), every call goes through Claude.
pub fn set_finder(f: fn(&Path) -> Option<Value>) {
    let _ = FINDER.set(f);
}

/// Turns the direct calls on or off; off also stops the bridges running.
pub fn set_enabled(on: bool) {
    if !ENABLED.swap(on, Ordering::SeqCst) || on {
        return;
    }
    if let Some(Ok(mut map)) = BRIDGES.get().map(Mutex::lock) {
        map.clear();
    }
}

/// Runs `f` with the bridge for `dir`, started (or started again, once) as needed. `None`:
/// the bridge can't be used, so the caller goes through Claude.
pub(crate) fn direct<T>(dir: &Path, f: impl Fn(&mut Bridge) -> Direct<T>) -> Option<Result<T>> {
    if !ENABLED.load(Ordering::SeqCst) {
        return None;
    }
    let entry = FINDER.get().and_then(|find| find(dir))?;
    let key = entry.to_string();
    let bridges = BRIDGES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = bridges.lock().ok()?;
    for attempt in 0..2 {
        if !map.get_mut(&key).is_some_and(Bridge::alive) {
            map.remove(&key);
            match Bridge::spawn(&entry, dir) {
                Ok(b) => {
                    map.insert(key.clone(), b);
                }
                Err(e) => {
                    tracing::warn!("the VivaOS bridge can't be used ({e:#}): going through Claude");
                    return None;
                }
            }
        }
        let bridge = map.get_mut(&key)?;
        match f(bridge) {
            Direct::Done(v) => return Some(Ok(v)),
            Direct::VivaOs(e) => return Some(Err(anyhow!("VivaOS: {e}"))),
            // A bridge that went away mid-call is started again, once.
            Direct::Unavailable(why) if attempt == 0 && !bridge.alive() => {
                tracing::warn!("the VivaOS bridge stopped ({why}): starting it again");
                map.remove(&key);
            }
            Direct::Unavailable(why) => {
                tracing::warn!("the VivaOS bridge couldn't do it ({why}): going through Claude");
                return None;
            }
        }
    }
    None
}

// --- reading the answers ----------------------------------------------------------------

/// The first of `keys` in `v` as text (strings, numbers, and `{name}` objects).
pub fn text_of(v: &Value, keys: &[&str]) -> String {
    for k in keys {
        match &v[*k] {
            Value::String(s) if !s.trim().is_empty() => return s.trim().to_string(),
            Value::Number(n) => return n.to_string(),
            Value::Object(o) => {
                for inner in ["name", "title", "label", "value"] {
                    if let Some(s) = o.get(inner).and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
                        return s.trim().to_string();
                    }
                }
            }
            _ => {}
        }
    }
    String::new()
}

/// The item in an answer: the answer itself, or what it wraps (`item`, `data`, `result`).
pub fn item_of(v: &Value) -> &Value {
    for k in ["item", "data", "result", "story", "task"] {
        if v[k].is_object() {
            return &v[k];
        }
    }
    v
}

/// The list in an answer: the answer itself, or what it wraps.
pub fn list_of(v: &Value) -> Vec<Value> {
    if let Some(a) = v.as_array() {
        return a.clone();
    }
    for k in ["items", "data", "results", "stories", "tasks"] {
        if let Some(a) = v[k].as_array() {
            return a.clone();
        }
        if let Some(a) = v[k]["items"].as_array() {
            return a.clone();
        }
    }
    Vec::new()
}

/// A card's story: its description, then its comments in order, each with its author and
/// date, as they are (decision 3: the Planner judges them).
pub fn story_of(item: &Value) -> String {
    let mut story = text_of(item, &["description", "body", "content", "story", "details"]);
    let comments = ["comments", "latestComments", "latest_comments", "activity"].iter().find_map(|k| item[*k].as_array()).cloned().unwrap_or_default();
    let lines: Vec<String> = comments
        .iter()
        .filter_map(|c| {
            let body = match c {
                Value::String(s) => s.trim().to_string(),
                _ => text_of(c, &["body", "text", "content", "comment", "message"]),
            };
            if body.is_empty() {
                return None;
            }
            let who = text_of(c, &["author", "user", "by", "createdBy", "created_by"]);
            let when = text_of(c, &["createdAt", "created_at", "date", "at", "time"]);
            let head = [who, when].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(", ");
            Some(if head.is_empty() { format!("- {body}") } else { format!("**{head}:** {body}") })
        })
        .collect();
    if !lines.is_empty() {
        story = format!("{}\n\n## Comments\n\n{}", story.trim(), lines.join("\n\n")).trim().to_string();
    }
    story
}

/// `task` or `issue`, from the item's type.
pub fn kind_of(item: &Value) -> String {
    let t = text_of(item, &["kind", "type", "itemType", "item_type", "issueType"]).to_lowercase();
    if ["bug", "issue", "defect", "incident"].iter().any(|w| t.contains(w)) {
        "issue".into()
    } else {
        "task".into()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fake bridge on a thread: answers `initialize` and `tools/list`, then each call
    /// with `answer(name, arguments)`; every call it got is kept.
    pub(crate) fn fake(tools: Value, answer: impl Fn(&str, &Value) -> Value + Send + 'static) -> (Bridge, std::sync::Arc<Mutex<Vec<(String, Value)>>>) {
        let (to_server, server_in) = mpsc::channel::<Vec<u8>>();
        let (server_out, from_server) = mpsc::channel::<String>();
        let calls = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            while let Ok(bytes) = server_in.recv() {
                buf.extend(bytes);
                while let Some(i) = buf.iter().position(|b| *b == b'\n') {
                    let line: Vec<u8> = buf.drain(..=i).collect();
                    let msg: Value = serde_json::from_slice(&line).unwrap();
                    let Some(id) = msg["id"].as_u64() else { continue };
                    let result = match msg["method"].as_str().unwrap() {
                        "initialize" => json!({ "protocolVersion": PROTOCOL, "capabilities": { "tools": {} }, "serverInfo": { "name": "fake-vivaos" } }),
                        "tools/list" => json!({ "tools": tools }),
                        "tools/call" => {
                            let (name, args) = (msg["params"]["name"].as_str().unwrap().to_string(), msg["params"]["arguments"].clone());
                            seen.lock().unwrap().push((name.clone(), args.clone()));
                            answer(&name, &args)
                        }
                        _ => json!({}),
                    };
                    // A log line first, as some servers print: it is skipped.
                    let _ = server_out.send("starting…".into());
                    let _ = server_out.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string());
                }
            }
        });
        struct ChanWriter(mpsc::Sender<Vec<u8>>);
        impl Write for ChanWriter {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0.send(b.to_vec()).map_err(|_| std::io::Error::other("closed"))?;
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let bridge = Bridge::over(Client::new(Box::new(ChanWriter(to_server)), from_server)).unwrap();
        (bridge, calls)
    }

    /// A tool's text answer.
    pub(crate) fn text(v: Value) -> Value {
        json!({ "content": [{ "type": "text", "text": v.to_string() }] })
    }

    #[test]
    fn a_bridge_call_names_its_arguments_from_the_schema() {
        let tools = json!([{ "name": "vivaos_get_item", "inputSchema": { "type": "object", "properties": { "itemCode": { "type": "string" } } } }]);
        let (mut b, calls) = fake(tools, |_, _| text(json!({ "code": "TK-0084", "title": "Totals" })));
        let got = b.call("vivaos_get_item", |s| Ok(json!({ s.need(&["code", "item_code"])?: "TK-0084" })));
        assert!(matches!(&got, Direct::Done(v) if v["title"] == "Totals"), "{got:?}");
        assert_eq!(calls.lock().unwrap()[0], ("vivaos_get_item".to_string(), json!({ "itemCode": "TK-0084" })));
        assert!(matches!(b.call("vivaos_log_work", |_| Ok(json!({}))), Direct::Unavailable(_)), "a tool the bridge lacks goes through Claude");
    }

    #[test]
    fn vivaos_out_of_reach_is_the_calls_error_and_other_failures_go_through_claude() {
        let tools = json!([{ "name": "vivaos_get_item", "inputSchema": { "type": "object", "properties": { "code": {} } } }]);
        let (mut b, _) = fake(tools, |_, args| {
            let msg = if args["code"] == "TK-0001" { "The VivaOS extension is not connected: open VivaOS in your browser" } else { "unexpected input" };
            json!({ "isError": true, "content": [{ "type": "text", "text": msg }] })
        });
        assert!(matches!(b.call("vivaos_get_item", |_| Ok(json!({ "code": "TK-0001" }))), Direct::VivaOs(e) if e.contains("not connected")));
        assert!(matches!(b.call("vivaos_get_item", |_| Ok(json!({ "code": "TK-0002" }))), Direct::Unavailable(_)));
    }

    #[test]
    fn a_story_is_its_description_then_every_comment_as_written() {
        let item = json!({ "description": "Show the totals.", "comments": [
            { "author": { "name": "Dana" }, "createdAt": "2026-12-17", "body": "Keep the old API." },
            { "author": "Sam", "body": "Round half up." },
            "a plain note"
        ]});
        assert_eq!(story_of(&item), "Show the totals.\n\n## Comments\n\n**Dana, 2026-12-17:** Keep the old API.\n\n**Sam:** Round half up.\n\n- a plain note");
        assert_eq!(story_of(&json!({ "body": "Only this." })), "Only this.");
        assert_eq!(kind_of(&json!({ "type": "Bug" })), "issue");
        assert_eq!(kind_of(&json!({ "type": { "name": "Story" } })), "task");
    }
}

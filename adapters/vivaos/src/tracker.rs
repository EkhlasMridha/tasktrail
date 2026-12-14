//! Fetching and creating VivaOS cards (PLAN.md, Steps 1 and 8): a headless Claude with
//! only the VivaOS MCP tools does it and answers in a fixed JSON shape.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A VivaOS card, as fetched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Fetched {
    pub code: String,
    pub title: String,
    #[serde(default)]
    pub story: String,
    /// `task` or `issue`.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub status: String,
}

/// A search result: only a card's header, so a search stays quick; the card itself is
/// fetched once the user picks one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Hit {
    pub code: String,
    pub title: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub status: String,
}

/// A local task becoming a VivaOS story.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NewStory {
    pub project: String,
    pub status: String,
    pub title: String,
    pub story: String,
}

const FETCH_SCHEMA: &str = r#"{"type":"object","properties":{"code":{"type":"string"},"title":{"type":"string"},"story":{"type":"string"},"kind":{"type":"string","enum":["task","issue"]},"project":{"type":"string"},"status":{"type":"string"},"error":{"type":"string"}},"required":["code","title","story","kind","project","status"]}"#;
const SEARCH_SCHEMA: &str = r#"{"type":"object","properties":{"items":{"type":"array","items":{"type":"object","properties":{"code":{"type":"string"},"title":{"type":"string"},"project":{"type":"string"},"status":{"type":"string"}},"required":["code","title","project","status"]}},"error":{"type":"string"}},"required":["items"]}"#;
/// Most search results shown.
pub const SEARCH_LIMIT: usize = 20;
const LOG_SCHEMA: &str = r#"{"type":"object","properties":{"logged":{"type":"boolean"},"error":{"type":"string"}},"required":["logged"]}"#;
const CREATE_SCHEMA: &str = r#"{"type":"object","properties":{"code":{"type":"string"},"error":{"type":"string"}},"required":["code"]}"#;

/// Reads a card from VivaOS.
pub fn fetch(claude: Command, dir: &Path, code: &str, project: Option<&str>, model: &str) -> Result<Fetched> {
    let code = code.trim().to_uppercase();
    if !crate::is_code(&code) {
        bail!("\"{code}\" is not a VivaOS code (like ST-0050)");
    }
    let wherein = project.filter(|p| !p.trim().is_empty()).map(|p| format!(" in the VivaOS project \"{p}\"")).unwrap_or_default();
    let prompt = format!(
        "Read the VivaOS card {code}{wherein} with vivaos_get_item (include its description and latest comments). \
         Change nothing in VivaOS. Answer with: code, title, story (the description as Markdown, followed by any \
         comment that adds requirements, each under a short heading), kind (task or issue), project (its VivaOS \
         project name) and status (its current status)."
    );
    let data = headless(claude, dir, &prompt, FETCH_SCHEMA, &["mcp__vivaos__vivaos_get_item"], model)?;
    let mut f: Fetched = serde_json::from_value(data).context("Claude's answer was not a card")?;
    f.code = f.code.trim().to_uppercase();
    if f.code != code {
        bail!("asked for {code} but got {}", f.code);
    }
    if f.title.trim().is_empty() {
        bail!("{code} came back without a title");
    }
    Ok(f)
}

/// Finds VivaOS cards by code or title words: their headers only.
pub fn search(claude: Command, dir: &Path, query: &str, model: &str) -> Result<Vec<Hit>> {
    let query = query.trim();
    if query.is_empty() {
        bail!("type a code or some words of the title to search");
    }
    let prompt = format!(
        "Find VivaOS cards whose code or title matches {query:?}. Use vivaos_list_items with project \"all\", \
         statuses [\"all\"], kind \"all\", search set to the text and limit {SEARCH_LIMIT}. If that finds nothing and the \
         text looks like a card code, look it up with vivaos_get_item (include [\"none\"]). Change nothing in VivaOS. \
         Answer with the cards found (at most {SEARCH_LIMIT}), each with only its code, title, project and status; \
         an empty list when none match."
    );
    let data = headless(claude, dir, &prompt, SEARCH_SCHEMA, &["mcp__vivaos__vivaos_list_items", "mcp__vivaos__vivaos_get_item"], model)?;
    let items = data.get("items").cloned().unwrap_or(Value::Array(vec![]));
    let mut hits: Vec<Hit> = serde_json::from_value(items).context("Claude's answer was not a list of cards")?;
    for h in &mut hits {
        h.code = h.code.trim().to_uppercase();
        h.title = h.title.trim().to_string();
    }
    hits.retain(|h| crate::is_code(&h.code) && !h.title.is_empty());
    let mut seen = std::collections::HashSet::new();
    hits.retain(|h| seen.insert(h.code.clone()));
    hits.truncate(SEARCH_LIMIT);
    Ok(hits)
}

/// Creates the story in VivaOS: its new code.
pub fn create(claude: Command, dir: &Path, story: &NewStory, model: &str) -> Result<String> {
    let prompt = format!(
        "Create a story in the VivaOS project \"{project}\" with vivaos_create_story, titled {title:?}, with this \
         description (Markdown):\n\n{body}\n\nThen move it to the status \"{status}\" with vivaos_update_item. \
         Change nothing else. Answer with the new card's code.",
        project = story.project,
        title = story.title,
        body = story.story,
        status = story.status,
    );
    let data = headless(claude, dir, &prompt, CREATE_SCHEMA, &["mcp__vivaos__vivaos_create_story", "mcp__vivaos__vivaos_update_item"], model)?;
    let code = data.get("code").and_then(|c| c.as_str()).unwrap_or_default().trim().to_uppercase();
    if !crate::is_code(&code) {
        bail!("Claude did not return a VivaOS code (got \"{code}\")");
    }
    Ok(code)
}

/// Logs `minutes` of work today on a VivaOS card, with `note` as its description.
pub fn log_work(claude: Command, dir: &Path, code: &str, minutes: u32, note: &str, model: &str) -> Result<()> {
    let code = code.trim().to_uppercase();
    if !crate::is_code(&code) {
        bail!("\"{code}\" is not a VivaOS code (like ST-0050)");
    }
    if minutes == 0 {
        bail!("nothing to log: the time is zero");
    }
    let prompt = format!(
        "Log {minutes} minutes of work for today on the VivaOS card {code} with vivaos_log_work, described as {note:?}. \
         Log it once and change nothing else. Answer with logged set to true when it was logged."
    );
    let data = headless(claude, dir, &prompt, LOG_SCHEMA, &["mcp__vivaos__vivaos_log_work"], model)?;
    if data.get("logged").and_then(Value::as_bool) != Some(true) {
        bail!("VivaOS didn't confirm the worklog on {code}");
    }
    Ok(())
}

/// Added to every prompt, so a failing VivaOS tool reaches the user instead of an empty or prose answer.
const ON_ERROR: &str = "\n\nIf a VivaOS tool fails (for example the extension is not connected or you are signed out), do not \
     retry or guess: answer with error set to the tool's message, and leave the other fields empty.";

/// One `claude -p` run with only `tools` allowed; the structured answer.
fn headless(mut c: Command, dir: &Path, prompt: &str, schema: &str, tools: &[&str], model: &str) -> Result<Value> {
    let prompt = format!("{prompt}{ON_ERROR}");
    c.current_dir(dir).args(["-p", "--output-format", "json", "--permission-mode", "dontAsk", "--json-schema", schema]).arg("--allowedTools").args(tools);
    if !model.trim().is_empty() {
        c.args(["--model", model.trim()]);
    }
    c.env_remove("CLAUDECODE").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = c.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            anyhow!("Claude Code is not installed (the `claude` command was not found)")
        } else {
            anyhow!("could not start claude: {e}")
        }
    })?;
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
        o.read_to_string(&mut out)?;
    }
    let status = child.wait()?;
    let err = err_reader.join().unwrap_or_default();
    if out.trim().is_empty() {
        let why = err.lines().filter(|l| !l.trim().is_empty()).take(5).collect::<Vec<_>>().join("; ");
        bail!("claude exited ({status}) with no answer{}", if why.is_empty() { String::new() } else { format!(": {why}") });
    }
    let data = answer(&out)?;
    match data.get("error").and_then(|e| e.as_str()).map(str::trim).filter(|e| !e.is_empty()) {
        Some(e) => bail!("VivaOS: {e}"),
        None => Ok(data),
    }
}

/// The structured answer in claude's JSON output.
fn answer(out: &str) -> Result<Value> {
    let start = out.find('{').ok_or_else(|| anyhow!("claude gave no result"))?;
    let v: Value = serde_json::from_str(out[start..].trim()).context("could not read claude's output")?;
    let result = v.get("result").and_then(|r| r.as_str()).unwrap_or_default().to_string();
    if v.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false) {
        bail!("Claude: {}", if result.is_empty() { "error" } else { &result });
    }
    match v.get("structured_output").filter(|s| s.is_object()) {
        Some(s) => Ok(s.clone()),
        None => serde_json::from_str::<Value>(&result).ok().filter(|d| d.is_object()).ok_or_else(|| {
            let text: String = result.chars().take(300).collect();
            anyhow!("Claude did not answer as a card list or card: {text}")
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(dir: &Path, json: &str) -> Command {
        let f = dir.join("claude.cmd");
        std::fs::write(&f, format!("@echo off\r\nmore >nul\r\necho {json}\r\n")).unwrap();
        let mut c = Command::new("cmd");
        c.args(["/d", "/c"]).arg(f);
        c
    }

    #[test]
    fn fetches_and_creates_through_claude() {
        let dir = std::env::temp_dir().join(format!("tt-tracker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let card = r#"{"type":"result","is_error":false,"result":"","structured_output":{"code":"st-0050","title":"GRN filter","story":"Filter GRNs","kind":"task","project":"Financfy","status":"To Do"}}"#;
        let f = fetch(fake(&dir, card), &dir, "ST-0050", None, "haiku").unwrap();
        assert_eq!((f.code.as_str(), f.title.as_str(), f.kind.as_str()), ("ST-0050", "GRN filter", "task"));
        assert!(fetch(fake(&dir, card), &dir, "ST-0051", None, "").unwrap_err().to_string().contains("asked for ST-0051"));
        assert!(fetch(fake(&dir, card), &dir, "nope", None, "").is_err());
        let found = r#"{"is_error":false,"result":"","structured_output":{"items":[{"code":"st-0050","title":"GRN filter","project":"Financfy","status":"To Do"},{"code":"ST-0050","title":"dup","project":"","status":""},{"code":"bad","title":"x","project":"","status":""}]}}"#;
        let hits = search(fake(&dir, found), &dir, "grn", "").unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!((hits[0].code.as_str(), hits[0].title.as_str()), ("ST-0050", "GRN filter"));
        assert!(search(fake(&dir, found), &dir, "  ", "").is_err());
        let made = r#"{"is_error":false,"result":"{\"code\":\"ST-0099\"}"}"#;
        let story = NewStory { project: "Financfy".into(), status: "To Do".into(), title: "t".into(), story: "s".into() };
        assert_eq!(create(fake(&dir, made), &dir, &story, "").unwrap(), "ST-0099");
        let failed = r#"{"is_error":true,"result":"VivaOS is signed out"}"#;
        assert!(create(fake(&dir, failed), &dir, &story, "").unwrap_err().to_string().contains("signed out"));
        let off = r#"{"is_error":false,"result":"","structured_output":{"items":[],"error":"The VivaOS extension is not connected."}}"#;
        assert!(search(fake(&dir, off), &dir, "TK-0084", "").unwrap_err().to_string().starts_with("VivaOS: The VivaOS extension is not connected"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

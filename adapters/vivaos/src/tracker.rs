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
    /// A code that was looked up (`lookup`) and VivaOS doesn't know (PLAN-29, 29.2).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub missing: bool,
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
const LOOKUP_SCHEMA: &str = r#"{"type":"object","properties":{"items":{"type":"array","items":{"type":"object","properties":{"code":{"type":"string"},"title":{"type":"string"},"project":{"type":"string"},"status":{"type":"string"},"found":{"type":"boolean"}},"required":["code","found"]}},"error":{"type":"string"}},"required":["items"]}"#;
const FETCH_MANY_SCHEMA: &str = r#"{"type":"object","properties":{"items":{"type":"array","items":{"type":"object","properties":{"code":{"type":"string"},"title":{"type":"string"},"story":{"type":"string"},"kind":{"type":"string","enum":["task","issue"]},"project":{"type":"string"},"status":{"type":"string"},"found":{"type":"boolean"}},"required":["code","found"]}},"error":{"type":"string"}},"required":["items"]}"#;
/// Most codes looked up or fetched in one go (PLAN-29, 29.2).
pub const LOOKUP_LIMIT: usize = 20;
/// Full stories fetched per Claude run, so one slow answer doesn't hold the whole batch.
pub const FETCH_RUN: usize = 5;
const LOG_SCHEMA: &str = r#"{"type":"object","properties":{"logged":{"type":"boolean"},"error":{"type":"string"}},"required":["logged"]}"#;
const STATUS_SCHEMA: &str = r#"{"type":"object","properties":{"moved":{"type":"boolean"},"status":{"type":"string"},"error":{"type":"string"}},"required":["moved"]}"#;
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

/// The codes in a typed list (`TK-0084, TK-0091 ST-0050`): uppercased, duplicates dropped,
/// at most `LOOKUP_LIMIT`. `None` when anything in it isn't a code: then it's a search.
pub fn code_list(text: &str) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for w in text.split(|c: char| c == ',' || c.is_whitespace()).filter(|w| !w.is_empty()) {
        let code = w.to_uppercase();
        if !crate::is_code(&code) {
            return None;
        }
        if !out.contains(&code) {
            out.push(code);
        }
    }
    out.truncate(LOOKUP_LIMIT);
    (!out.is_empty()).then_some(out)
}

/// Looks up the headers of several codes in one run (PLAN-29, 29.2): one `Hit` per code
/// asked, in that order; `missing` for the ones VivaOS doesn't know.
pub fn lookup(claude: Command, dir: &Path, codes: &[String], model: &str) -> Result<Vec<Hit>> {
    if codes.is_empty() {
        bail!("no VivaOS codes to look up");
    }
    let list = codes.join(", ");
    let prompt = format!(
        "Look up each of these VivaOS cards with vivaos_get_item (include [\"none\"]): {list}. Change nothing in VivaOS. \
         Answer with one item per code, in the same order: its code, title, project (its VivaOS project name) and \
         status, with found set to true; or, for a code VivaOS doesn't know, only the code with found set to false."
    );
    let data = headless(claude, dir, &prompt, LOOKUP_SCHEMA, &["mcp__vivaos__vivaos_get_item"], model)?;
    read_lookup(&data, codes)
}

/// `lookup`'s answer, checked: every code asked gets a row, nothing else does.
pub fn read_lookup(data: &Value, codes: &[String]) -> Result<Vec<Hit>> {
    let items = data.get("items").and_then(Value::as_array).context("Claude's answer was not a list of cards")?;
    Ok(codes
        .iter()
        .map(|code| {
            let item = items.iter().find(|i| i.get("code").and_then(Value::as_str).is_some_and(|c| c.trim().eq_ignore_ascii_case(code)));
            let text = |k: &str| item.and_then(|i| i.get(k)).and_then(Value::as_str).unwrap_or_default().trim().to_string();
            let found = item.and_then(|i| i.get("found")).and_then(Value::as_bool).unwrap_or(false) && !text("title").is_empty();
            Hit { code: code.clone(), title: text("title"), project: text("project"), status: text("status"), missing: !found }
        })
        .collect())
}

/// Reads several cards in full in one run (PLAN-29, 29.2), with `fetch`'s checks per card:
/// one result per code asked, in that order.
pub fn fetch_many(claude: Command, dir: &Path, codes: &[String], model: &str) -> Result<Vec<(String, Result<Fetched>)>> {
    if codes.is_empty() {
        bail!("no VivaOS codes to fetch");
    }
    let list = codes.join(", ");
    let prompt = format!(
        "Read each of these VivaOS cards with vivaos_get_item (include its description and latest comments): {list}. \
         Change nothing in VivaOS. Answer with one item per code, in the same order: code, title, story (the \
         description as Markdown, followed by any comment that adds requirements, each under a short heading), kind \
         (task or issue), project (its VivaOS project name) and status (its current status), with found set to true; \
         or, for a code VivaOS doesn't know, only the code with found set to false."
    );
    let data = headless(claude, dir, &prompt, FETCH_MANY_SCHEMA, &["mcp__vivaos__vivaos_get_item"], model)?;
    read_many(&data, codes)
}

/// `fetch_many`'s answer, checked card by card: the code asked for is the code returned,
/// and it has a title.
pub fn read_many(data: &Value, codes: &[String]) -> Result<Vec<(String, Result<Fetched>)>> {
    let items = data.get("items").and_then(Value::as_array).context("Claude's answer was not a list of cards")?;
    Ok(codes
        .iter()
        .map(|code| {
            let item = items.iter().find(|i| i.get("code").and_then(Value::as_str).is_some_and(|c| c.trim().eq_ignore_ascii_case(code)));
            let r = match item {
                None => Err(anyhow!("{code} wasn't in Claude's answer")),
                Some(i) if i.get("found").and_then(Value::as_bool) == Some(false) => Err(anyhow!("{code} is not in VivaOS")),
                Some(i) => serde_json::from_value::<Fetched>(i.clone()).context("Claude's answer was not a card").and_then(|mut f| {
                    f.code = f.code.trim().to_uppercase();
                    if f.title.trim().is_empty() {
                        bail!("{code} came back without a title");
                    }
                    Ok(f)
                }),
            };
            (code.clone(), r)
        })
        .collect())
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

/// Sets a card's status, whatever it is now (not only forward, unlike vivasync's merge
/// hook). `fallback` is set instead when the card's workflow has no `status`. The status
/// actually set.
pub fn set_status(claude: Command, dir: &Path, code: &str, project: &str, status: &str, fallback: Option<&str>, model: &str) -> Result<String> {
    let code = code.trim().to_uppercase();
    if !crate::is_code(&code) {
        bail!("\"{code}\" is not a VivaOS code (like ST-0050)");
    }
    let data = headless(claude, dir, &status_prompt(&code, project, status, fallback), STATUS_SCHEMA, &["mcp__vivaos__vivaos_update_item"], model)?;
    let set = data.get("status").and_then(Value::as_str).map(str::trim).unwrap_or_default();
    if data.get("moved").and_then(Value::as_bool) != Some(true) || set.is_empty() {
        bail!("VivaOS didn't confirm the status of {code}");
    }
    Ok(set.to_string())
}

fn status_prompt(code: &str, project: &str, status: &str, fallback: Option<&str>) -> String {
    let on = if project.trim().is_empty() { String::new() } else { format!(" (project \"{project}\")") };
    let fallback = fallback
        .filter(|f| !f.trim().is_empty() && !f.trim().eq_ignore_ascii_case(status.trim()))
        .map(|f| format!(" If that fails because the card's workflow has no \"{status}\" status, set \"{f}\" instead."))
        .unwrap_or_default();
    format!(
        "Set the status of the VivaOS card {code}{on} to \"{status}\" with vivaos_update_item, whatever its current \
         status is, even when it is already later in the workflow.{fallback} Change only the status: never touch the \
         description or any other field, and post no comment. Answer with moved set to true and status set to the \
         status that was set."
    )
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

    #[test]
    fn a_typed_list_of_codes_is_a_lookup() {
        assert_eq!(code_list("TK-0084, tk-0091,ST-0050 TK-0084"), Some(vec!["TK-0084".into(), "TK-0091".into(), "ST-0050".into()]));
        assert_eq!(code_list("TK-0084 grn filter"), None, "words make it a search");
        assert_eq!(code_list(" , "), None);
        let many: String = (100..130).map(|n| format!("TK-0{n},")).collect();
        assert_eq!(code_list(&many).unwrap().len(), LOOKUP_LIMIT);
    }

    #[test]
    fn a_lookup_has_a_row_per_code() {
        let codes: Vec<String> = ["TK-0084", "TK-0091", "ST-0050"].map(String::from).into();
        let data: Value = serde_json::from_str(r#"{"items":[{"code":"st-0050","title":"Stock","project":"Financfy","status":"To Do","found":true},{"code":"TK-0084","title":"Fix GRN filter","project":"Financfy","status":"In Progress","found":true},{"code":"XX-9999","title":"extra","found":true},{"code":"TK-0091","found":false}]}"#).unwrap();
        let hits = read_lookup(&data, &codes).unwrap();
        let got: Vec<(&str, &str, bool)> = hits.iter().map(|h| (h.code.as_str(), h.title.as_str(), h.missing)).collect();
        assert_eq!(got, [("TK-0084", "Fix GRN filter", false), ("TK-0091", "", true), ("ST-0050", "Stock", false)], "in the order asked; extras dropped");
    }

    #[test]
    fn a_batch_fetch_checks_each_card() {
        let codes: Vec<String> = ["TK-0084", "TK-0091", "ST-0050", "ST-0051"].map(String::from).into();
        let data: Value = serde_json::from_str(r#"{"items":[{"code":"TK-0084","title":"Fix GRN filter","story":"s","kind":"task","project":"Financfy","status":"To Do","found":true},{"code":"TK-0091","found":false},{"code":"ST-0050","title":"","story":"","kind":"task","project":"","status":"","found":true}]}"#).unwrap();
        let r = read_many(&data, &codes).unwrap();
        assert_eq!(r.len(), 4);
        assert_eq!(r[0].1.as_ref().unwrap().title, "Fix GRN filter");
        assert!(r[1].1.as_ref().unwrap_err().to_string().contains("not in VivaOS"));
        assert!(r[2].1.as_ref().unwrap_err().to_string().contains("without a title"));
        assert!(r[3].1.as_ref().unwrap_err().to_string().contains("wasn't in Claude's answer"));
    }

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

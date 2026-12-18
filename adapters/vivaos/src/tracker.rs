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
    /// VivaOS's own numeric id: unique across projects, where codes repeat.
    #[serde(default, deserialize_with = "id_text")]
    pub id: String,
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
    /// VivaOS's own id for it: what fetching it asks for, so a code that repeats in
    /// another project brings this card and not that one.
    #[serde(default, deserialize_with = "id_text", skip_serializing_if = "String::is_empty")]
    pub id: String,
}

impl Hit {
    /// What fetching this card asks for.
    pub fn item(&self) -> ItemRef {
        ItemRef { code: self.code.clone(), project: self.project.clone(), id: self.id.clone() }
    }
}

/// One VivaOS card to fetch: its id when known (unique), else its code in its project (a
/// code can repeat across projects), else its code alone (VivaOS's first match).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ItemRef {
    pub code: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
}

impl ItemRef {
    pub fn code(code: &str) -> Self {
        ItemRef { code: code.trim().to_uppercase(), ..Default::default() }
    }

    /// How a prompt names it.
    fn said(&self) -> String {
        let mut t = self.code.clone();
        if !self.project.trim().is_empty() {
            t.push_str(&format!(" in the project \"{}\"", self.project.trim()));
        }
        if !self.id.trim().is_empty() {
            t.push_str(&format!(" (VivaOS id {}: look it up by that id)", self.id.trim()));
        }
        t
    }

    /// The fetched card is this one: the same id, else the same code (and project, when
    /// both say one).
    fn is(&self, f: &Fetched) -> bool {
        if !self.id.trim().is_empty() && !f.id.trim().is_empty() {
            return self.id.trim() == f.id.trim();
        }
        let same_project = self.project.trim().is_empty() || f.project.trim().is_empty() || self.project.trim().eq_ignore_ascii_case(f.project.trim());
        self.code.eq_ignore_ascii_case(f.code.trim()) && same_project
    }
}

/// VivaOS ids come as numbers or as text: kept as text.
fn id_text<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    })
}

/// A local task becoming a VivaOS story.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NewStory {
    pub project: String,
    pub status: String,
    pub title: String,
    pub story: String,
}

const FETCH_SCHEMA: &str = r#"{"type":"object","properties":{"id":{"type":"string"},"code":{"type":"string"},"title":{"type":"string"},"story":{"type":"string"},"kind":{"type":"string","enum":["task","issue"]},"project":{"type":"string"},"status":{"type":"string"},"error":{"type":"string"}},"required":["id","code","title","story","kind","project","status"]}"#;
const SEARCH_SCHEMA: &str = r#"{"type":"object","properties":{"items":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"code":{"type":"string"},"title":{"type":"string"},"project":{"type":"string"},"status":{"type":"string"}},"required":["id","code","title","project","status"]}},"error":{"type":"string"}},"required":["items"]}"#;
/// Most search results shown.
pub const SEARCH_LIMIT: usize = 20;
const LOOKUP_SCHEMA: &str = r#"{"type":"object","properties":{"items":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"code":{"type":"string"},"title":{"type":"string"},"project":{"type":"string"},"status":{"type":"string"},"found":{"type":"boolean"}},"required":["code","found"]}},"error":{"type":"string"}},"required":["items"]}"#;
const FETCH_MANY_SCHEMA: &str = r#"{"type":"object","properties":{"items":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"code":{"type":"string"},"title":{"type":"string"},"story":{"type":"string"},"kind":{"type":"string","enum":["task","issue"]},"project":{"type":"string"},"status":{"type":"string"},"found":{"type":"boolean"}},"required":["code","found"]}},"error":{"type":"string"}},"required":["items"]}"#;
/// Most codes looked up or fetched in one go (PLAN-29, 29.2).
pub const LOOKUP_LIMIT: usize = 20;
/// Full stories fetched per Claude run, so one slow answer doesn't hold the whole batch.
pub const FETCH_RUN: usize = 5;
const LOG_SCHEMA: &str = r#"{"type":"object","properties":{"logged":{"type":"boolean"},"error":{"type":"string"}},"required":["logged"]}"#;
const STATUS_SCHEMA: &str = r#"{"type":"object","properties":{"moved":{"type":"boolean"},"status":{"type":"string"},"error":{"type":"string"}},"required":["moved"]}"#;
const CREATE_SCHEMA: &str = r#"{"type":"object","properties":{"code":{"type":"string"},"error":{"type":"string"}},"required":["code"]}"#;

/// Where a search or lookup looks: one project, or every project.
fn wherein(project: Option<&str>) -> String {
    match project.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!("{p:?}"),
        None => "\"all\"".to_string(),
    }
}

/// Reads a card from VivaOS: the one `item` names (by its id when it has one).
pub fn fetch(claude: Command, dir: &Path, item: &ItemRef, model: &str) -> Result<Fetched> {
    let code = item.code.trim().to_uppercase();
    if !crate::is_code(&code) {
        bail!("\"{code}\" is not a VivaOS code (like ST-0050)");
    }
    let item = ItemRef { code: code.clone(), ..item.clone() };
    let prompt = format!(
        "Read the VivaOS card {} with vivaos_get_item (include its description and latest comments). \
         Change nothing in VivaOS. Answer with: id (its numeric VivaOS id), code, title, story (the description as \
         Markdown, followed by any comment that adds requirements, each under a short heading), kind (task or issue), \
         project (its VivaOS project name) and status (its current status).",
        item.said()
    );
    let data = headless(claude, dir, &prompt, FETCH_SCHEMA, &["mcp__vivaos__vivaos_get_item"], model)?;
    let mut f: Fetched = serde_json::from_value(data).context("Claude's answer was not a card")?;
    f.code = f.code.trim().to_uppercase();
    if f.code != code {
        bail!("asked for {code} but got {}", f.code);
    }
    if !item.is(&f) {
        bail!("asked for {} but got {} in {} (VivaOS id {})", item.said(), f.code, f.project, f.id);
    }
    if f.title.trim().is_empty() {
        bail!("{code} came back without a title");
    }
    Ok(f)
}

/// Finds VivaOS cards by code or title words, in `project` (else every project): their
/// headers only. The same code in two projects is two results.
pub fn search(claude: Command, dir: &Path, query: &str, project: Option<&str>, model: &str) -> Result<Vec<Hit>> {
    let query = query.trim();
    if query.is_empty() {
        bail!("type a code or some words of the title to search");
    }
    let only = project.map(str::trim).filter(|p| !p.is_empty()).map(|p| format!(" Only cards of the project {p:?}.")).unwrap_or_default();
    let prompt = format!(
        "Find VivaOS cards whose code or title matches {query:?}. Use vivaos_list_items with project {}, \
         statuses [\"all\"], kind \"all\", search set to the text and limit {SEARCH_LIMIT}. If that finds nothing and the \
         text looks like a card code, look it up with vivaos_get_item (include [\"none\"]{}). Change nothing in VivaOS.{only} \
         A code can be in more than one project: list each card found. Answer with the cards found (at most \
         {SEARCH_LIMIT}), each with only its id (its numeric VivaOS id), code, title, project and status; an empty list \
         when none match.",
        wherein(project),
        project.map(str::trim).filter(|p| !p.is_empty()).map(|p| format!(", project {p:?}")).unwrap_or_default()
    );
    let data = headless(claude, dir, &prompt, SEARCH_SCHEMA, &["mcp__vivaos__vivaos_list_items", "mcp__vivaos__vivaos_get_item"], model)?;
    let items = data.get("items").cloned().unwrap_or(Value::Array(vec![]));
    let hits: Vec<Hit> = serde_json::from_value(items).context("Claude's answer was not a list of cards")?;
    Ok(clean_hits(hits, project))
}

/// Codes uppercased, rows without a code or title dropped, each card once (by its id, else
/// its code in its project), and only `project`'s when one was asked.
fn clean_hits(mut hits: Vec<Hit>, project: Option<&str>) -> Vec<Hit> {
    for h in &mut hits {
        h.code = h.code.trim().to_uppercase();
        h.title = h.title.trim().to_string();
        h.project = h.project.trim().to_string();
    }
    hits.retain(|h| crate::is_code(&h.code) && !h.title.is_empty());
    if let Some(p) = project.map(str::trim).filter(|p| !p.is_empty()) {
        hits.retain(|h| h.project.is_empty() || h.project.eq_ignore_ascii_case(p));
    }
    let mut seen = std::collections::HashSet::new();
    hits.retain(|h| seen.insert(if h.id.is_empty() { format!("{}\u{0}{}", h.code, h.project.to_lowercase()) } else { h.id.clone() }));
    // A row that says neither its project nor its id can't be told from a card with the
    // same code: it is that card again.
    let known: Vec<String> = hits.iter().filter(|h| !h.id.is_empty() || !h.project.is_empty()).map(|h| h.code.clone()).collect();
    hits.retain(|h| !h.id.is_empty() || !h.project.is_empty() || !known.contains(&h.code));
    hits.truncate(SEARCH_LIMIT);
    hits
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

/// Looks up the headers of several codes in one run (PLAN-29, 29.2), in `project` (else
/// every project): a `Hit` per card found for each code asked, in that order (a code in
/// two projects gives two), and a `missing` one for a code VivaOS doesn't know.
pub fn lookup(claude: Command, dir: &Path, codes: &[String], project: Option<&str>, model: &str) -> Result<Vec<Hit>> {
    if codes.is_empty() {
        bail!("no VivaOS codes to look up");
    }
    let list = codes.join(", ");
    let prompt = match project.map(str::trim).filter(|p| !p.is_empty()) {
        Some(p) => format!(
            "Look up each of these VivaOS cards in the project {p:?} with vivaos_get_item (include [\"none\"], project {p:?}): {list}. \
             Change nothing in VivaOS. Answer with one item per code, in the same order: its id (its numeric VivaOS id), \
             code, title, project and status, with found set to true; or, for a code that isn't in {p:?}, only the code \
             with found set to false."
        ),
        None => format!(
            "Look up each of these VivaOS cards in every project: {list}. Use vivaos_list_items with project \"all\", \
             statuses [\"all\"], kind \"all\" and search set to the code, and vivaos_get_item (include [\"none\"]) for a \
             code that finds nothing. Change nothing in VivaOS. A code can be in more than one project: answer with an \
             item per card found, in the order of the codes, each with its id (its numeric VivaOS id), code, title, \
             project and status, with found set to true; for a code VivaOS doesn't know, only the code with found set to \
             false."
        ),
    };
    let tools: &[&str] = if project.is_some() { &["mcp__vivaos__vivaos_get_item"] } else { &["mcp__vivaos__vivaos_list_items", "mcp__vivaos__vivaos_get_item"] };
    let data = headless(claude, dir, &prompt, LOOKUP_SCHEMA, tools, model)?;
    read_lookup(&data, codes, project)
}

/// `lookup`'s answer, checked: every code asked gets its rows (each card found, once),
/// nothing else does.
pub fn read_lookup(data: &Value, codes: &[String], project: Option<&str>) -> Result<Vec<Hit>> {
    let items = data.get("items").and_then(Value::as_array).context("Claude's answer was not a list of cards")?;
    let mut out = Vec::new();
    for code in codes {
        let found: Vec<Hit> = items
            .iter()
            .filter(|i| i.get("code").and_then(Value::as_str).is_some_and(|c| c.trim().eq_ignore_ascii_case(code)))
            .filter(|i| i.get("found").and_then(Value::as_bool).unwrap_or(false))
            .filter_map(|i| serde_json::from_value::<Hit>(i.clone()).ok())
            .collect();
        let found = clean_hits(found, project);
        if found.is_empty() {
            out.push(Hit { code: code.clone(), missing: true, ..Default::default() });
        } else {
            out.extend(found);
        }
    }
    Ok(out)
}

/// Reads several cards in full in one run (PLAN-29, 29.2), with `fetch`'s checks per card:
/// one result per card asked, in that order.
pub fn fetch_many(claude: Command, dir: &Path, items: &[ItemRef], model: &str) -> Result<Vec<(ItemRef, Result<Fetched>)>> {
    if items.is_empty() {
        bail!("no VivaOS codes to fetch");
    }
    let list = items.iter().map(ItemRef::said).collect::<Vec<_>>().join("; ");
    let prompt = format!(
        "Read each of these VivaOS cards with vivaos_get_item (include its description and latest comments): {list}. \
         Change nothing in VivaOS. Answer with one item per card, in the same order: id (its numeric VivaOS id), code, \
         title, story (the description as Markdown, followed by any comment that adds requirements, each under a short \
         heading), kind (task or issue), project (its VivaOS project name) and status (its current status), with found \
         set to true; or, for a card VivaOS doesn't know, only the code with found set to false."
    );
    let data = headless(claude, dir, &prompt, FETCH_MANY_SCHEMA, &["mcp__vivaos__vivaos_get_item"], model)?;
    read_many(&data, items)
}

/// `fetch_many`'s answer, checked card by card: the card asked for is the card returned
/// (its id, else its code in its project), and it has a title.
pub fn read_many(data: &Value, asked: &[ItemRef]) -> Result<Vec<(ItemRef, Result<Fetched>)>> {
    let items = data.get("items").and_then(Value::as_array).context("Claude's answer was not a list of cards")?;
    let cards: Vec<(bool, Option<Fetched>, String)> = items
        .iter()
        .map(|i| {
            let found = i.get("found").and_then(Value::as_bool) != Some(false);
            let code = i.get("code").and_then(Value::as_str).unwrap_or_default().trim().to_uppercase();
            (found, serde_json::from_value::<Fetched>(i.clone()).ok(), code)
        })
        .collect();
    Ok(asked
        .iter()
        .map(|a| {
            let code = &a.code;
            let mine = cards.iter().find(|(found, f, c)| *found && f.as_ref().is_some_and(|f| a.is(&Fetched { code: c.clone(), ..f.clone() })));
            let missing = cards.iter().any(|(found, _, c)| !*found && c.eq_ignore_ascii_case(code));
            let r = match mine {
                Some((_, Some(f), c)) => {
                    let f = Fetched { code: c.clone(), ..f.clone() };
                    if f.title.trim().is_empty() {
                        Err(anyhow!("{code} came back without a title"))
                    } else {
                        Ok(f)
                    }
                }
                _ if missing => Err(anyhow!("{code} is not in VivaOS")),
                _ => Err(anyhow!("{code} wasn't in Claude's answer")),
            };
            (a.clone(), r)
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
        let hits = read_lookup(&data, &codes, None).unwrap();
        let got: Vec<(&str, &str, bool)> = hits.iter().map(|h| (h.code.as_str(), h.title.as_str(), h.missing)).collect();
        assert_eq!(got, [("TK-0084", "Fix GRN filter", false), ("TK-0091", "", true), ("ST-0050", "Stock", false)], "in the order asked; extras dropped");
    }

    #[test]
    fn a_code_in_two_projects_is_two_cards() {
        // Searching every project: both ST-0050s, each with its own id.
        let both = r#"[{"id":11,"code":"ST-0050","title":"Stock","project":"Financfy","status":"To Do"},{"id":"22","code":"st-0050","title":"Stock export","project":"Financfy Enterprise For Garments","status":"In progress"},{"id":"11","code":"ST-0050","title":"Stock","project":"Financfy","status":"To Do"}]"#;
        let hits = clean_hits(serde_json::from_str(both).unwrap(), None);
        let got: Vec<(&str, &str)> = hits.iter().map(|h| (h.id.as_str(), h.project.as_str())).collect();
        assert_eq!(got, [("11", "Financfy"), ("22", "Financfy Enterprise For Garments")], "the same card once, numbers as text");
        // One project chosen: only its card.
        let one = clean_hits(serde_json::from_str(both).unwrap(), Some("financfy enterprise for garments"));
        assert_eq!(one.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["22"]);
        // A lookup in every project: a row per card for that code.
        let data: Value = serde_json::from_str(&format!(r#"{{"items":{}}}"#, both.replace("\"status\":\"To Do\"", "\"status\":\"To Do\",\"found\":true").replace("\"status\":\"In progress\"", "\"status\":\"In progress\",\"found\":true"))).unwrap();
        let rows = read_lookup(&data, &["ST-0050".to_string()], None).unwrap();
        assert_eq!(rows.iter().map(|h| h.id.as_str()).collect::<Vec<_>>(), ["11", "22"]);
        // Fetching by id: the card that comes back is that one, not its namesake.
        let asked = [ItemRef { code: "ST-0050".into(), project: "Financfy Enterprise For Garments".into(), id: "22".into() }];
        let answer: Value = serde_json::from_str(r#"{"items":[{"id":11,"code":"ST-0050","title":"Stock","story":"","kind":"task","project":"Financfy","status":"","found":true},{"id":22,"code":"ST-0050","title":"Stock export","story":"s","kind":"task","project":"Financfy Enterprise For Garments","status":"","found":true}]}"#).unwrap();
        let r = read_many(&answer, &asked).unwrap();
        assert_eq!(r[0].1.as_ref().unwrap().title, "Stock export");
        let wrong: Value = serde_json::from_str(r#"{"items":[{"id":11,"code":"ST-0050","title":"Stock","story":"","kind":"task","project":"Financfy","status":"","found":true}]}"#).unwrap();
        assert!(read_many(&wrong, &asked).unwrap()[0].1.is_err(), "the namesake is not the card asked for");
    }

    #[test]
    fn a_batch_fetch_checks_each_card() {
        let codes: Vec<String> = ["TK-0084", "TK-0091", "ST-0050", "ST-0051"].map(String::from).into();
        let data: Value = serde_json::from_str(r#"{"items":[{"code":"TK-0084","title":"Fix GRN filter","story":"s","kind":"task","project":"Financfy","status":"To Do","found":true},{"code":"TK-0091","found":false},{"code":"ST-0050","title":"","story":"","kind":"task","project":"","status":"","found":true}]}"#).unwrap();
        let asked: Vec<ItemRef> = codes.iter().map(|c| ItemRef::code(c)).collect();
        let r = read_many(&data, &asked).unwrap();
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
        let f = fetch(fake(&dir, card), &dir, &ItemRef::code("ST-0050"), "haiku").unwrap();
        assert_eq!((f.code.as_str(), f.title.as_str(), f.kind.as_str()), ("ST-0050", "GRN filter", "task"));
        assert!(fetch(fake(&dir, card), &dir, &ItemRef::code("ST-0051"), "").unwrap_err().to_string().contains("asked for ST-0051"));
        assert!(fetch(fake(&dir, card), &dir, &ItemRef::code("nope"), "").is_err());
        let elsewhere = ItemRef { code: "ST-0050".into(), project: "Garments".into(), id: String::new() };
        assert!(fetch(fake(&dir, card), &dir, &elsewhere, "").unwrap_err().to_string().contains("but got ST-0050 in Financfy"), "another project's ST-0050");
        let found = r#"{"is_error":false,"result":"","structured_output":{"items":[{"code":"st-0050","title":"GRN filter","project":"Financfy","status":"To Do"},{"code":"ST-0050","title":"dup","project":"","status":""},{"code":"bad","title":"x","project":"","status":""}]}}"#;
        let hits = search(fake(&dir, found), &dir, "grn", None, "").unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!((hits[0].code.as_str(), hits[0].title.as_str()), ("ST-0050", "GRN filter"));
        assert!(search(fake(&dir, found), &dir, "  ", None, "").is_err());
        let made = r#"{"is_error":false,"result":"{\"code\":\"ST-0099\"}"}"#;
        let story = NewStory { project: "Financfy".into(), status: "To Do".into(), title: "t".into(), story: "s".into() };
        assert_eq!(create(fake(&dir, made), &dir, &story, "").unwrap(), "ST-0099");
        let failed = r#"{"is_error":true,"result":"VivaOS is signed out"}"#;
        assert!(create(fake(&dir, failed), &dir, &story, "").unwrap_err().to_string().contains("signed out"));
        let off = r#"{"is_error":false,"result":"","structured_output":{"items":[],"error":"The VivaOS extension is not connected."}}"#;
        assert!(search(fake(&dir, off), &dir, "TK-0084", None, "").unwrap_err().to_string().starts_with("VivaOS: The VivaOS extension is not connected"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

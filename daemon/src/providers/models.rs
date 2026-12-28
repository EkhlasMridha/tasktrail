//! Each agent CLI's models, read from the CLI itself so the list is exactly what the
//! provider offers this user (no names kept in TaskTrail):
//! - Claude Code: the `initialize` control request of its stream-json mode answers with the
//!   models its own `/model` picker shows (aliases such as `opus`, and full names);
//! - opencode: `opencode models` prints `provider/model` lines;
//! - Codex: its app server answers `model/list`.

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use tasktrail_core::model::Provider;

/// One model as the provider lists it: the name to pass to `--model`, and how the
/// provider describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Listed {
    pub name: String,
    pub label: String,
    /// The efforts it takes, lowest first; empty: none listed.
    pub efforts: Vec<String>,
}

const ANSWER_WITHIN: Duration = Duration::from_secs(40);

pub(crate) fn claude() -> Result<Vec<Listed>> {
    // No MCP servers: they don't change the models and would only slow the answer.
    let args = ["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--strict-mcp-config"];
    let ask = [json!({"type": "control_request", "request_id": "tasktrail-models", "request": {"subtype": "initialize"}})];
    let answer = converse(Provider::Claude, &args, &ask, |v| {
        v.get("type").and_then(Value::as_str) == Some("control_response") && v.pointer("/response/request_id").and_then(Value::as_str) == Some("tasktrail-models")
    })?;
    if answer.pointer("/response/subtype").and_then(Value::as_str) == Some("error") {
        bail!("claude: {}", answer.pointer("/response/error").and_then(Value::as_str).unwrap_or("initialize failed"));
    }
    let list = claude_list(&answer);
    if list.is_empty() {
        bail!("claude listed no models");
    }
    Ok(list)
}

/// The models in Claude Code's `initialize` answer, in its order.
pub(crate) fn claude_list(answer: &Value) -> Vec<Listed> {
    let Some(models) = answer.pointer("/response/response/models").and_then(Value::as_array) else { return vec![] };
    models
        .iter()
        .filter_map(|m| {
            let name = m.get("value").and_then(Value::as_str)?.trim().to_string();
            let text = |k: &str| m.get(k).and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
            let mut parts = vec![text("displayName")];
            let resolved = text("resolvedModel");
            if resolved != name && !text("description").contains(&resolved) {
                parts.push(resolved);
            }
            parts.push(text("description"));
            Some(Listed { label: join(parts), name, efforts: words(m.get("supportedEffortLevels")) }).filter(|l| !l.name.is_empty())
        })
        .collect()
}

pub(crate) fn opencode(out: &str) -> Vec<Listed> {
    out.lines().map(str::trim).filter(|l| l.contains('/') && !l.contains(' ')).map(|l| Listed { name: l.to_string(), label: String::new(), efforts: vec![] }).collect()
}

pub(crate) fn codex() -> Result<Vec<Listed>> {
    let ask = [
        json!({"method": "initialize", "id": 1, "params": {"clientInfo": {"name": "tasktrail", "title": "TaskTrail", "version": env!("CARGO_PKG_VERSION")}}}),
        json!({"method": "initialized"}),
        json!({"method": "model/list", "id": 2, "params": {}}),
    ];
    let answer = converse(Provider::Codex, &["app-server"], &ask, |v| v.get("id").and_then(Value::as_i64) == Some(2))?;
    if let Some(e) = answer.get("error") {
        bail!("codex model/list: {}", e.get("message").and_then(Value::as_str).unwrap_or("failed"));
    }
    let list = codex_list(&answer);
    if list.is_empty() {
        bail!("codex listed no models");
    }
    Ok(list)
}

/// The models in Codex's `model/list` answer, in its order.
pub(crate) fn codex_list(answer: &Value) -> Vec<Listed> {
    let Some(data) = answer.pointer("/result/data").or_else(|| answer.pointer("/result/models")).and_then(Value::as_array) else { return vec![] };
    data.iter()
        .filter_map(|m| {
            let text = |k: &str| m.get(k).and_then(Value::as_str).map(str::trim).unwrap_or_default().to_string();
            let name = Some(text("model")).filter(|n| !n.is_empty()).unwrap_or_else(|| text("id"));
            let mut parts = vec![text("displayName"), text("description")];
            if m.get("isDefault").and_then(Value::as_bool) == Some(true) {
                parts.push("Codex's default".into());
            }
            let efforts = words(m.get("supportedReasoningEfforts"));
            Some(Listed { label: join(parts.into_iter().filter(|p| *p != name).collect()), name, efforts }).filter(|l| !l.name.is_empty())
        })
        .collect()
}

/// A list of efforts: plain words (Claude Code), or `{"reasoningEffort": "high", ...}` (Codex).
/// Only what can be passed back to the CLI.
fn words(list: Option<&Value>) -> Vec<String> {
    let word = |v: &Value| v.as_str().or_else(|| v.get("reasoningEffort")?.as_str()).map(|e| e.trim().to_string());
    let list = list.and_then(Value::as_array).into_iter().flatten().filter_map(word);
    list.filter(|e| !e.is_empty() && tasktrail_core::capabilities::effort_problem(e).is_none()).collect()
}

fn join(parts: Vec<String>) -> String {
    parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// Starts the CLI with `args`, writes `ask` as JSON lines and returns the first line it
/// answers that `wanted` accepts; the CLI is then closed.
fn converse(provider: Provider, args: &[&str], ask: &[Value], wanted: impl Fn(&Value) -> bool) -> Result<Value> {
    let argv = tasktrail_core::agent_cli::argv(provider);
    let mut c = tasktrail_core::proc::command(&argv[0]);
    // Outside any project: its settings and hooks have no say in the list.
    c.args(&argv[1..]).args(args).current_dir(std::env::temp_dir()).env_remove("CLAUDECODE");
    c.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = c.spawn().map_err(|e| anyhow!("could not start {}: {e}", provider.key()))?;
    let mut stdin = child.stdin.take().context("no input")?;
    for line in ask {
        writeln!(stdin, "{line}").with_context(|| format!("writing to {}", provider.key()))?;
    }
    stdin.flush()?;
    let stdout = child.stdout.take().context("no output")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(std::result::Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let start = Instant::now();
    let found = loop {
        let left = ANSWER_WITHIN.saturating_sub(start.elapsed());
        match rx.recv_timeout(left) {
            Ok(line) => {
                if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
                    if wanted(&v) {
                        break Ok(v);
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => break Err(anyhow!("{} did not list its models in {}s", provider.key(), ANSWER_WITHIN.as_secs())),
            Err(mpsc::RecvTimeoutError::Disconnected) => break Err(anyhow!("{} stopped before listing its models", provider.key())),
        }
    };
    // Closing its input ends it; one that lingers is stopped.
    drop(stdin);
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if child.try_wait().ok().flatten().is_some() {
            return found;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_claude_codes_model_picker() {
        let answer = json!({"type": "control_response", "response": {"subtype": "success", "request_id": "tasktrail-models", "response": {"models": [
            {"value": "default", "resolvedModel": "claude-opus-5-5", "displayName": "Default (recommended)", "description": "Opus 5.5 · For complex work"},
            {"value": "opus", "resolvedModel": "claude-opus-5-5", "displayName": "Opus 5.5", "description": "For complex work", "supportedEffortLevels": ["low", "high", "max"]},
            {"value": "claude-opus-4-8", "resolvedModel": "claude-opus-4-8", "displayName": "Opus 4.8", "description": "Older"},
            {"displayName": "no value"}
        ]}}});
        let list = claude_list(&answer);
        let names: Vec<_> = list.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["default", "opus", "claude-opus-4-8"]);
        assert_eq!(list[0].label, "Default (recommended) · claude-opus-5-5 · Opus 5.5 · For complex work");
        assert_eq!(list[1].label, "Opus 5.5 · claude-opus-5-5 · For complex work");
        assert_eq!(list[2].label, "Opus 4.8 · Older", "the full name is the name already");
        assert_eq!((list[1].efforts.join(" ").as_str(), list[2].efforts.len()), ("low high max", 0));
    }

    /// Against the real CLIs (`cargo test -p tasktrail-daemon live_model_lists -- --ignored --nocapture`).
    #[test]
    #[ignore = "runs the installed claude and opencode"]
    fn live_model_lists() {
        let claude = claude().unwrap();
        println!("claude: {:?}", claude.iter().map(|l| format!("{} — {}", l.name, l.label)).collect::<Vec<_>>());
        assert!(claude.iter().any(|l| l.name == "opus" && l.efforts.iter().any(|e| e == "high")));
        if let Ok(out) = std::process::Command::new(tasktrail_core::agent_cli::argv(Provider::Opencode)[0].clone()).arg("models").output() {
            println!("opencode: {} models", opencode(&String::from_utf8_lossy(&out.stdout)).len());
        }
    }

    #[test]
    fn reads_codex_and_opencode_lists() {
        let answer = json!({"id": 2, "result": {"data": [
            {"id": "gpt-5.3-codex", "model": "gpt-5.3-codex", "displayName": "gpt-5.3-codex", "description": "Coding", "isDefault": true,
             "supportedReasoningEfforts": [{"reasoningEffort": "low", "description": "Fast"}, {"reasoningEffort": "xhigh", "description": ""}, {"reasoningEffort": "Not one"}]},
            {"id": "x", "model": "gpt-5.3", "displayName": "GPT 5.3", "description": ""}
        ], "nextCursor": null}});
        let list = codex_list(&answer);
        assert_eq!(list[0], Listed { name: "gpt-5.3-codex".into(), label: "Coding · Codex's default".into(), efforts: vec!["low".into(), "xhigh".into()] });
        assert_eq!(list[1], Listed { name: "gpt-5.3".into(), label: "GPT 5.3".into(), efforts: vec![] });
        let out = "opencode-go/kimi-k3\nopencode-go/glm-5.4\nsome log line\n";
        assert_eq!(opencode(out).iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["opencode-go/kimi-k3", "opencode-go/glm-5.4"]);
    }
}

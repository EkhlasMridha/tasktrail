//! A card's channel: what its agents hand to each other. The Planner sends its plan and the
//! Reviewer its review with `tasktrail agent …`; TaskTrail keeps the messages in the card's
//! `channel.jsonl` and puts them into the next agent's prompt, or prints them for
//! `tasktrail channel`. No agent writes or reads a file for it. Questions between agents
//! (`tasktrail agent ask`) and their answers are kept there too.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::findings::Ledger;
use crate::model::{utc_time, AgentRole};
use crate::store::Store;

pub const FILE: &str = "channel.jsonl";

/// What a message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    Plan,
    Review,
    Question,
    Answer,
    /// What one of the user's agents found or did; the last of each agent counts.
    Report,
}

impl Topic {
    /// What an agent hands over. The Worker's work is its commits.
    pub fn of(role: AgentRole) -> Option<Topic> {
        match role {
            AgentRole::Planner => Some(Topic::Plan),
            AgentRole::Reviewer => Some(Topic::Review),
            AgentRole::Custom(_) => Some(Topic::Report),
            AgentRole::Worker => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Topic::Plan => "plan",
            Topic::Review => "review",
            Topic::Question => "question",
            Topic::Answer => "answer",
            Topic::Report => "report",
        }
    }

    /// The part of the channel it is shown with (`--only`).
    fn part(self) -> &'static str {
        match self {
            Topic::Question | Topic::Answer => "questions",
            _ => self.label(),
        }
    }

    /// The file it was kept in before there was a channel. One that is newer than the last
    /// message was written by hand, and counts.
    fn file(self) -> Option<&'static str> {
        match self {
            Topic::Plan => Some("plan.md"),
            Topic::Review => Some("review.md"),
            Topic::Question | Topic::Answer | Topic::Report => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    /// Milliseconds since 1970.
    pub at: u64,
    /// The agent's name.
    pub from: String,
    pub topic: Topic,
    pub text: String,
}

fn millis(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// Adds a message to the channel of the card in `dir`.
pub fn post(dir: &Path, from: &str, topic: Topic, text: &str) -> Result<()> {
    let message = Message { at: millis(std::time::SystemTime::now()), from: from.into(), topic, text: text.into() };
    let path = dir.join(FILE);
    std::fs::create_dir_all(dir)?;
    // A line break first too: a line a crash cut off doesn't take this one with it.
    let line = format!("\n{}\n", serde_json::to_string(&message)?);
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&path).with_context(|| format!("opening {}", path.display()))?;
    f.write_all(line.as_bytes()).with_context(|| format!("writing {}", path.display()))
}

/// Every message, oldest first.
pub fn read(dir: &Path) -> Vec<Message> {
    // Bytes, not text: a cut-off line may end inside a letter.
    let bytes = std::fs::read(dir.join(FILE)).unwrap_or_default();
    bytes.split(|b| *b == b'\n').filter_map(|l| serde_json::from_slice(l).ok()).collect()
}

/// The last message on a topic: its text, and when it was sent (milliseconds).
pub fn latest(dir: &Path, topic: Topic) -> Option<(String, u64)> {
    let sent = read(dir).into_iter().rev().find(|m| m.topic == topic).map(|m| (m.text, m.at));
    let Some(file) = topic.file() else { return sent };
    let path = dir.join(file);
    let written = std::fs::metadata(&path).and_then(|m| m.modified()).ok().map(millis);
    match (sent, written) {
        (Some(sent), Some(at)) if at <= sent.1 => Some(sent),
        (sent, Some(at)) => std::fs::read_to_string(&path).ok().map(|t| (t, at)).or(sent),
        (sent, None) => sent,
    }
}

/// The last report of each of the user's agents, oldest first.
pub fn reports(dir: &Path) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    for m in read(dir).into_iter().filter(|m| m.topic == Topic::Report) {
        out.retain(|o| o.from != m.from);
        out.push(m);
    }
    out
}

/// The line that tells an agent whose reports there are, when others sent some.
pub fn reports_line(dir: &Path, exe: &str, me: AgentRole) -> Option<String> {
    let from: Vec<String> = reports(dir).into_iter().map(|m| m.from).filter(|f| f != me.name()).collect();
    (!from.is_empty()).then(|| format!("There is a report on this card from {}: read it with `{}` before you start.", from.join(" and "), show(exe, "report")))
}

/// How an agent gives a command its text, for a prompt.
pub fn on_stdin() -> &'static str {
    if cfg!(windows) {
        "put ` <<'TTEND'` after the command, the text on the lines below it, and a last line `TTEND` (PowerShell: `@'`, the text, then `'@ | <the command>`)"
    } else {
        "put ` <<'TTEND'` after the command, the text on the lines below it, and a last line `TTEND`"
    }
}

/// The command that shows one part of the channel.
pub fn show(exe: &str, part: &str) -> String {
    format!("{exe} channel --only {part}")
}

/// What `tasktrail channel` prints: the last plan and review and the open findings, one of
/// them (`only`), or every message (`all`). Questions and answers show when asked for.
pub fn print(store: &Store, project: &str, card: &str, only: Option<&str>, all: bool) -> Result<String> {
    let state = store.load(project).with_context(|| format!("reading project {project}"))?;
    let meta = state.cards.get(card).with_context(|| format!("no card {card} in project {project}"))?;
    let dir = store.card_dir(project, &meta.id);
    let wants = |part: &str| only.is_none_or(|o| o == part);
    let mut out = String::new();
    if all || only == Some("questions") {
        for m in read(&dir).iter().filter(|m| wants(m.topic.part())) {
            let _ = writeln!(out, "# {} UTC · {} · {}\n\n{}\n", utc_time(m.at / 1000), m.from, m.topic.label(), m.text.trim());
        }
    } else {
        for topic in [Topic::Plan, Topic::Review].into_iter().filter(|t| wants(t.label())) {
            if let Some((text, at)) = latest(&dir, topic).filter(|(t, _)| !t.trim().is_empty()) {
                // One part is only its text.
                if only.is_none() {
                    let _ = writeln!(out, "# The {}, {} UTC\n", topic.label(), utc_time(at / 1000));
                }
                let _ = writeln!(out, "{}\n", text.trim());
            }
        }
        if wants("report") {
            for m in reports(&dir) {
                let _ = writeln!(out, "# The {}'s report, {} UTC\n\n{}\n", m.from, utc_time(m.at / 1000), m.text.trim());
            }
        }
        if wants("findings") {
            if let Some(list) = Ledger::read(&dir, meta.review_rounds > 0)?.list(meta.code()) {
                let _ = writeln!(out, "{}", list.trim());
            }
        }
    }
    if out.trim().is_empty() {
        return Ok(format!("Nothing on {}'s channel{} yet.\n", meta.code(), only.map(|o| format!(" ({o})")).unwrap_or_default()));
    }
    Ok(format!("{}\n", out.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_message_counts_unless_a_file_was_written_by_hand_after_it() {
        let dir = std::env::temp_dir().join(format!("tt-channel-{}", uuid::Uuid::new_v4().simple()));
        assert_eq!(latest(&dir, Topic::Plan), None);
        std::fs::create_dir_all(&dir).unwrap();
        // A card from before the channel.
        std::fs::write(dir.join("plan.md"), "old").unwrap();
        assert_eq!(latest(&dir, Topic::Plan).unwrap().0, "old");
        std::thread::sleep(std::time::Duration::from_millis(30));
        post(&dir, "Planner", Topic::Plan, "1. \"A\"\n2. → B\n").unwrap();
        post(&dir, "Reviewer", Topic::Review, "Verdict: approve").unwrap();
        assert_eq!(latest(&dir, Topic::Plan).unwrap().0, "1. \"A\"\n2. → B\n");
        assert_eq!(latest(&dir, Topic::Review).unwrap().0, "Verdict: approve");
        // A line a crash cut off (here inside a letter) hides nothing.
        std::fs::OpenOptions::new().append(true).open(dir.join(FILE)).unwrap().write_all(b"{\"at\":1,\"from\":\"\xe2\x86").unwrap();
        post(&dir, "Planner", Topic::Plan, "second").unwrap();
        assert_eq!((read(&dir).len(), latest(&dir, Topic::Plan).unwrap().0.as_str()), (3, "second"));
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(dir.join("plan.md"), "by hand").unwrap();
        assert_eq!(latest(&dir, Topic::Plan).unwrap().0, "by hand");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

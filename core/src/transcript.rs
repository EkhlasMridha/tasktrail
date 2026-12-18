//! Reading an agent CLI's own transcript (PLAN-30.md, 30.10 and 30.15a): the tokens a
//! session spent, and the parts of its conversation worth keeping. Only Claude's `.jsonl`
//! is read for tokens; Codex and opencode show nothing until their formats are known.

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

    fn add(&mut self, o: &TokenUsage) {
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
    timestamp: String,
    #[serde(default)]
    message: Option<ClaudeMessage>,
}

#[derive(Debug, Deserialize)]
struct ClaudeMessage {
    #[serde(default)]
    id: String,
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

/// The tokens a Claude session spent, from its `.jsonl`: every assistant message's
/// `usage`, counted once per message (Claude Code writes one line per content block, all
/// with the same message id), from `since` on (a resumed session shares its transcript
/// with the earlier runs). `None` when the file can't be read or holds no usage.
pub fn claude_usage(path: &Path, since: u64) -> Option<TokenUsage> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(claude_usage_of(&text, since)).filter(|u| !u.is_empty())
}

fn claude_usage_of(text: &str, since: u64) -> TokenUsage {
    let mut order: Vec<String> = Vec::new();
    let mut by_id: std::collections::HashMap<String, TokenUsage> = std::collections::HashMap::new();
    for (i, line) in text.lines().enumerate() {
        let Ok(l) = serde_json::from_str::<ClaudeLine>(line) else { continue };
        if l.kind != "assistant" {
            continue;
        }
        if parse_time(&l.timestamp).is_some_and(|t| t < since) {
            continue;
        }
        let Some(m) = l.message else { continue };
        let Some(u) = m.usage else { continue };
        let usage = TokenUsage { input: u.input_tokens, output: u.output_tokens, cache_read: u.cache_read_input_tokens, cache_write: u.cache_creation_input_tokens };
        let id = if m.id.is_empty() { format!("line-{i}") } else { m.id };
        if !by_id.contains_key(&id) {
            order.push(id.clone());
        }
        // The last line of a message has its final output count.
        by_id.insert(id, usage);
    }
    let mut total = TokenUsage::default();
    for id in order {
        total.add(&by_id[&id]);
    }
    total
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
        let u = claude_usage_of(&text, 0);
        assert_eq!(u, TokenUsage { input: 13, output: 27, cache_read: 3000, cache_write: 500 });
        // From a later start, only the later message counts.
        let since = parse_time("2026-12-18T10:00:03Z").unwrap();
        assert_eq!(claude_usage_of(&text, since), TokenUsage { input: 3, output: 20, cache_read: 2000, cache_write: 0 });
    }

    #[test]
    fn a_missing_transcript_has_no_usage() {
        assert_eq!(claude_usage(Path::new("/nowhere/at/all.jsonl"), 0), None);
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
}

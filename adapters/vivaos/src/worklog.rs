//! One worklog per task (PLAN.md, 42): the user's entry on the VivaOS card is set to the
//! task's time, or made when there is none. Through the bridge when it can be used, else
//! two small Claude runs (read, then write); what to write is decided here either way.

use std::path::Path;
use std::process::Command;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::mcp::{item_of, text_of, Bridge, Direct};
use crate::tracker::{headless, item_args, ItemRef, LOG_SCHEMA};

/// A time entry on a card.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Entry {
    pub id: String,
    pub author: String,
    pub minutes: u32,
    /// `YYYY-MM-DD`.
    pub spent_on: String,
}

/// The task's time, to be on its card.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TaskLog {
    pub item: ItemRef,
    /// All of the task's time.
    pub minutes: u32,
    pub note: String,
    /// The day the task started: older entries are of earlier work on the card.
    pub since: String,
    /// The entry written last time and the minutes it got.
    pub ours: Option<(String, u32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    Added,
    /// The entry had this many minutes.
    Updated(u32),
    /// The card has the time (or more) already.
    Kept,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Logged {
    pub how: How,
    /// The entry written or kept, when its id is known.
    pub entry: Option<String>,
    /// What that entry has now.
    pub minutes: u32,
    /// The user's time on the card for this task, all entries.
    pub total: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Add,
    Set { entry: String, from: u32, to: u32, total: u32 },
    Keep { entry: String, minutes: u32, total: u32 },
}

/// What to do about the entries `me` has on the card. Their sum becomes the task's time.
/// Time the user typed (an entry TaskTrail didn't write, or one changed since) is raised,
/// never lowered.
fn step(log: &TaskLog, me: &str, entries: &[Entry]) -> Step {
    let is_ours = |e: &Entry| log.ours.as_ref().is_some_and(|(id, _)| *id == e.id);
    let own: Vec<&Entry> = entries.iter().filter(|e| is_ours(e) || (e.author.trim().eq_ignore_ascii_case(me.trim()) && e.spent_on.as_str() >= log.since.as_str())).collect();
    let newest = |e: &&&Entry| (e.spent_on.clone(), e.id.parse::<u64>().unwrap_or(0));
    let Some(target) = own.iter().find(|e| is_ours(e)).or_else(|| own.iter().max_by_key(newest)) else { return Step::Add };
    let total: u32 = own.iter().map(|e| e.minutes).sum();
    let others = total - target.minutes;
    let want = log.minutes.saturating_sub(others);
    // Hours come back rounded, so a minute more or less is the same time.
    let near = |a: u32, b: u32| a.abs_diff(b) <= 1;
    let untouched = log.ours.as_ref().is_some_and(|(id, m)| *id == target.id && near(*m, target.minutes));
    if near(want, target.minutes) || want == 0 || (want < target.minutes && !untouched) {
        return Step::Keep { entry: target.id.clone(), minutes: target.minutes, total };
    }
    Step::Set { entry: target.id.clone(), from: target.minutes, to: want, total: others + want }
}

/// "1h 35m", as VivaOS takes it.
pub(crate) fn time_spent(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

/// Puts the task's time on its card.
pub fn put(claude: impl Fn() -> Command, dir: &Path, log: &TaskLog, model: &str) -> Result<Logged> {
    if !crate::is_code(&log.item.code) {
        bail!("\"{}\" is not a VivaOS code (like ST-0050)", log.item.code);
    }
    if log.minutes == 0 {
        bail!("nothing to log: the time is zero");
    }
    if let Some(r) = crate::mcp::direct(dir, |b| direct_put(b, log)) {
        return r;
    }
    let (me, entries) = claude_read(claude(), dir, &log.item, model)?;
    let step = step(log, &me, &entries);
    match &step {
        Step::Add => crate::tracker::claude_log(claude(), dir, &log.item, log.minutes, &log.note, model)?,
        Step::Set { entry, to, .. } => {
            let prompt = format!(
                "Set the time of worklog entry {entry} on the VivaOS card {} to exactly \"{}\" with vivaos_update_worklog (time_spent). \
                 Change nothing else and log nothing new. Answer with logged set to true when it was changed.",
                log.item.said(),
                time_spent(*to)
            );
            let data = headless(claude(), dir, &prompt, LOG_SCHEMA, &["mcp__vivaos__vivaos_update_worklog"], model)?;
            if data["logged"].as_bool() != Some(true) {
                bail!("VivaOS didn't confirm the worklog on {}", log.item.code);
            }
        }
        Step::Keep { .. } => {}
    }
    Ok(outcome(log, step, None))
}

fn outcome(log: &TaskLog, step: Step, added: Option<String>) -> Logged {
    match step {
        Step::Add => Logged { how: How::Added, entry: added, minutes: log.minutes, total: log.minutes },
        Step::Set { entry, from, to, total } => Logged { how: How::Updated(from), entry: Some(entry), minutes: to, total },
        Step::Keep { entry, minutes, total } => Logged { how: How::Kept, entry: Some(entry), minutes, total },
    }
}

const READ_SCHEMA: &str = r#"{"type":"object","properties":{"me":{"type":"string"},"entries":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"author":{"type":"string"},"minutes":{"type":"integer"},"spent_on":{"type":"string"}},"required":["id","author","minutes","spent_on"]}},"error":{"type":"string"}},"required":["me","entries"]}"#;

fn claude_read(claude: Command, dir: &Path, item: &ItemRef, model: &str) -> Result<(String, Vec<Entry>)> {
    let prompt = format!(
        "Read the worklog of the VivaOS card {} with vivaos_get_item (include [\"worklogs\"]). Answer with every entry in entries: \
         its id, its author, its time in minutes and its spent_on date (YYYY-MM-DD). Put the signed-in user's name in me: \
         vivaos_list_items with assignee \"me\" and limit 1 answers it as assignee. Change nothing.",
        item.said()
    );
    let data = headless(claude, dir, &prompt, READ_SCHEMA, &["mcp__vivaos__vivaos_get_item", "mcp__vivaos__vivaos_list_items"], model)?;
    let me = text_of(&data, &["me"]);
    let Some(entries) = data["entries"].as_array().map(|l| l.iter().map(entry_of).collect::<Vec<_>>()) else {
        bail!("Claude's answer had no worklog entries list");
    };
    if me.is_empty() && !entries.is_empty() {
        bail!("Claude didn't say who is signed in to VivaOS");
    }
    Ok((me, entries))
}

// --- through the bridge -----------------------------------------------------------------

fn entry_of(v: &Value) -> Entry {
    let minutes = v["minutes"].as_f64().or_else(|| v["hours"].as_f64().or_else(|| v["hours"].as_str().and_then(|h| h.trim().parse().ok())).map(|h| h * 60.0));
    Entry {
        id: text_of(v, &["id", "entry", "entry_id"]),
        author: text_of(v, &["author", "user", "by"]),
        minutes: minutes.unwrap_or(0.0).round() as u32,
        spent_on: text_of(v, &["spent_on", "spentOn", "date"]).chars().take(10).collect(),
    }
}

fn direct_entries(b: &mut Bridge, item: &ItemRef) -> Direct<Vec<Entry>> {
    let got = b.call("vivaos_get_item", |s| {
        let mut args = item_args(s, item)?;
        args.insert(s.need(&["include"])?, json!(["worklogs"]));
        Ok(Value::Object(args))
    });
    match got {
        Direct::Done(Value::Null) => Direct::VivaOs(format!("{} is not in VivaOS", item.code)),
        Direct::Done(v) => {
            let card = item_of(&v);
            // Never another card's worklog.
            if !text_of(card, &["code"]).eq_ignore_ascii_case(&item.code) {
                return Direct::Unavailable("vivaos_get_item answered with another card".into());
            }
            match card["worklog"]["entries"].as_array() {
                Some(l) => Direct::Done(l.iter().map(entry_of).collect()),
                None => Direct::Unavailable("vivaos_get_item's answer had no worklog".into()),
            }
        }
        other => other.map_into(),
    }
}

/// The signed-in user's name, as entries show it.
fn direct_me(b: &mut Bridge, project: &str) -> Direct<String> {
    let got = b.call("vivaos_list_items", |s| {
        let mut args = serde_json::Map::new();
        args.insert(s.need(&["assignee"])?, json!("me"));
        if let Some(l) = s.name(&["limit"]) {
            args.insert(l, json!(1));
        }
        if let (Some(p), false) = (s.name(&["project"]), project.trim().is_empty()) {
            args.insert(p, json!(project.trim()));
        }
        Ok(Value::Object(args))
    });
    match got {
        Direct::Done(v) => match text_of(&v, &["assignee"]) {
            me if me.is_empty() || me.eq_ignore_ascii_case("me") => Direct::Unavailable("vivaos_list_items didn't say who is signed in".into()),
            me => Direct::Done(me),
        },
        other => other.map_into(),
    }
}

fn direct_put(b: &mut Bridge, log: &TaskLog) -> Direct<Logged> {
    let entries = match direct_entries(b, &log.item) {
        Direct::Done(e) => e,
        other => return other.map_into(),
    };
    let me = if entries.is_empty() {
        String::new()
    } else {
        match direct_me(b, &log.item.project) {
            Direct::Done(me) => me,
            other => return other.map_into(),
        }
    };
    let step = step(log, &me, &entries);
    let mut added = None;
    match &step {
        Step::Add => match crate::tracker::direct_log(b, &log.item, log.minutes, &log.note) {
            Direct::Done(v) => {
                added = Some(["entry", "worklog", "logged", "work_log"].iter().map(|k| text_of(&v[*k], &["id"])).find(|i| !i.is_empty()).unwrap_or_default()).filter(|i| !i.is_empty());
                if added.is_none() {
                    // The answer didn't name it: the entry that wasn't there before.
                    if let Direct::Done(now) = direct_entries(b, &log.item) {
                        let mut new = now.into_iter().filter(|e| !entries.iter().any(|o| o.id == e.id));
                        added = new.next().filter(|_| new.next().is_none()).map(|e| e.id);
                    }
                }
            }
            other => return other.map_into(),
        },
        Step::Set { entry, to, .. } => {
            let got = b.call("vivaos_update_worklog", |s| {
                let mut args = item_args(s, &log.item)?;
                args.insert(s.need(&["entry", "entry_id"])?, json!(entry));
                args.insert(s.need(&["time_spent"])?, json!(time_spent(*to)));
                Ok(Value::Object(args))
            });
            match got {
                Direct::Done(Value::Null) => return Direct::VivaOs(format!("the worklog entry {entry} on {} is gone", log.item.code)),
                Direct::Done(_) => {}
                other => return other.map_into(),
            }
        }
        Step::Keep { .. } => {}
    }
    Direct::Done(outcome(log, step, added))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::tests::{fake as bridge, text};

    fn entry(id: &str, author: &str, minutes: u32, spent_on: &str) -> Entry {
        Entry { id: id.into(), author: author.into(), minutes, spent_on: spent_on.into() }
    }

    fn task(minutes: u32) -> TaskLog {
        TaskLog {
            item: ItemRef { code: "ST-0076".into(), project: "Garments".into(), id: "11559".into() },
            minutes,
            note: "Fix quantities".into(),
            since: "2026-12-24".into(),
            ours: None,
        }
    }

    #[test]
    fn there_is_one_entry_and_typed_time_is_never_lowered() {
        let set = |entry: &str, from, to, total| Step::Set { entry: entry.into(), from, to, total };
        let keep = |entry: &str, minutes, total| Step::Keep { entry: entry.into(), minutes, total };
        assert_eq!(step(&task(50), "Dana", &[]), Step::Add);
        // Someone else's time, and time from before the task started, isn't this task's.
        assert_eq!(step(&task(50), "Dana", &[entry("1", "Sam", 30, "2026-12-24"), entry("2", "Dana", 300, "2026-11-02")]), Step::Add);
        // The user's own entry is edited, up only.
        assert_eq!(step(&task(50), "Dana", &[entry("3", "dana", 30, "2026-12-24")]), set("3", 30, 50, 50));
        assert_eq!(step(&task(50), "Dana", &[entry("3", "Dana", 120, "2026-12-24")]), keep("3", 120, 120));
        // Several: the newest takes what the others don't have.
        let two = [entry("9", "Dana", 20, "2026-12-24"), entry("10", "Dana", 10, "2026-12-24")];
        assert_eq!(step(&task(50), "Dana", &two), set("10", 10, 30, 50));
        // The one TaskTrail wrote goes down too, unless the user changed it since.
        let ours = TaskLog { ours: Some(("3".into(), 95)), ..task(50) };
        assert_eq!(step(&ours, "Dana", &[entry("3", "Dana", 95, "2026-12-24")]), set("3", 95, 50, 50));
        assert_eq!(step(&ours, "Dana", &[entry("3", "Dana", 120, "2026-12-24")]), keep("3", 120, 120));
        // Rounded hours are the same time.
        assert_eq!(step(&task(95), "Dana", &[entry("3", "Dana", 94, "2026-12-24")]), keep("3", 94, 94));
    }

    /// The tools as the bridge lists them, and answers in the shapes it gives.
    fn tools() -> Value {
        let tool = |name: &str, props: Value| json!({ "name": name, "inputSchema": { "type": "object", "properties": props } });
        json!([
            tool("vivaos_get_item", json!({ "code": {}, "id": {}, "project": {}, "include": { "type": "array" } })),
            tool("vivaos_list_items", json!({ "assignee": {}, "project": {}, "limit": {} })),
            tool("vivaos_log_work", json!({ "code": {}, "id": {}, "project": {}, "time_spent": {}, "description": {}, "spent_on": {} })),
            tool("vivaos_update_worklog", json!({ "code": {}, "id": {}, "project": {}, "entry": {}, "time_spent": {}, "description": {} })),
        ])
    }

    fn item(entries: Value) -> Value {
        text(json!({ "id": 11559, "code": "ST-0076", "project": "Garments", "worklog": { "logged_hours": 2, "entries": entries } }))
    }

    #[test]
    fn the_time_is_added_or_edited_through_the_bridge() {
        // Nothing there: an entry is made, and its id kept.
        let (mut b, calls) = bridge(tools(), |name, _| match name {
            "vivaos_get_item" => item(json!([])),
            _ => text(json!({ "entry": { "id": 3306, "hours": 1.58 } })),
        });
        let Direct::Done(done) = direct_put(&mut b, &task(95)) else { panic!() };
        assert_eq!(done, Logged { how: How::Added, entry: Some("3306".into()), minutes: 95, total: 95 });
        let of_card = json!({ "code": "ST-0076", "id": "11559", "project": "Garments" });
        let with = |more: Value| {
            let mut v = of_card.clone();
            v.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            v
        };
        {
            let calls = calls.lock().unwrap();
            assert_eq!(calls[0].1, with(json!({ "include": ["worklogs"] })));
            assert_eq!((calls[1].0.as_str(), &calls[1].1), ("vivaos_log_work", &with(json!({ "time_spent": "1h 35m", "description": "Fix quantities" }))));
        }

        // The user has one: it is edited, and nothing is added.
        let (mut b, calls) = bridge(tools(), |name, _| match name {
            "vivaos_get_item" => item(json!([{ "id": 7, "author": "Dana", "spent_on": "2026-12-24", "hours": 0.5, "time_spent": "30m" }])),
            "vivaos_list_items" => text(json!({ "assignee": "Dana", "items": [] })),
            _ => text(json!({ "changes": [] })),
        });
        let Direct::Done(done) = direct_put(&mut b, &task(95)) else { panic!() };
        assert_eq!(done, Logged { how: How::Updated(30), entry: Some("7".into()), minutes: 95, total: 95 });
        let calls = calls.lock().unwrap();
        assert_eq!(calls.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["vivaos_get_item", "vivaos_list_items", "vivaos_update_worklog"]);
        assert_eq!(calls[2].1, with(json!({ "entry": "7", "time_spent": "1h 35m" })));
    }

    #[test]
    fn out_of_reach_is_told_and_nothing_is_guessed() {
        let (mut b, _) = bridge(tools(), |_, _| json!({ "isError": true, "content": [{ "type": "text", "text": "The VivaOS extension is not connected" }] }));
        assert!(matches!(direct_put(&mut b, &task(50)), Direct::VivaOs(_)));
        let (mut b, calls) = bridge(tools(), |_, _| text(json!({ "code": "ST-0076", "title": "x" })));
        assert!(matches!(direct_put(&mut b, &task(50)), Direct::Unavailable(_)), "no worklog in the answer: nothing is written");
        assert_eq!(calls.lock().unwrap().len(), 1);
    }
}

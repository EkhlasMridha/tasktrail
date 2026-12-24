//! The task's time (PLAN-29, 29.8): when it started and ended, the time it waited on the
//! user or the Worker queue, its size and buffer, and what is left to log.
//!
//! Only `started_at`, `ended_at`, the waits and the size are stored on the card; the
//! span, buffer and totals are worked out here when shown.

use serde::{Deserialize, Serialize};

use crate::model::{AgentRole, AgentStatus, CardMeta, PLANNING, READY, REVIEW, TODO, WIP};

/// The agent's (or the user's) rating of the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TaskSize {
    S,
    #[default]
    M,
    L,
    Xl,
}

impl TaskSize {
    pub const ALL: [TaskSize; 4] = [TaskSize::S, TaskSize::M, TaskSize::L, TaskSize::Xl];

    pub fn parse(text: &str) -> Option<TaskSize> {
        match text.trim().to_ascii_lowercase().as_str() {
            "s" | "small" => Some(TaskSize::S),
            "m" | "medium" => Some(TaskSize::M),
            "l" | "large" => Some(TaskSize::L),
            "xl" => Some(TaskSize::Xl),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TaskSize::S => "S",
            TaskSize::M => "M",
            TaskSize::L => "L",
            TaskSize::Xl => "XL",
        }
    }

    /// One step bigger (XL stays XL).
    pub fn up(self) -> TaskSize {
        match self {
            TaskSize::S => TaskSize::M,
            TaskSize::M => TaskSize::L,
            TaskSize::L | TaskSize::Xl => TaskSize::Xl,
        }
    }

    /// The next size round, for `z` in the panel.
    pub fn next(self) -> TaskSize {
        match self {
            TaskSize::S => TaskSize::M,
            TaskSize::M => TaskSize::L,
            TaskSize::L => TaskSize::Xl,
            TaskSize::Xl => TaskSize::S,
        }
    }
}

/// One size's buffer: a share of the span, with a floor and a ceiling (minutes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferRule {
    pub share: u32,
    pub min: u32,
    pub max: u32,
}

/// The setting `worklog.buffer` (decision T3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BufferTable {
    pub s: BufferRule,
    pub m: BufferRule,
    pub l: BufferRule,
    pub xl: BufferRule,
}

impl Default for BufferTable {
    fn default() -> Self {
        BufferTable {
            s: BufferRule { share: 10, min: 5, max: 30 },
            m: BufferRule { share: 20, min: 10, max: 60 },
            l: BufferRule { share: 30, min: 15, max: 120 },
            xl: BufferRule { share: 40, min: 20, max: 180 },
        }
    }
}

impl BufferTable {
    pub fn rule(&self, size: TaskSize) -> BufferRule {
        match size {
            TaskSize::S => self.s,
            TaskSize::M => self.m,
            TaskSize::L => self.l,
            TaskSize::Xl => self.xl,
        }
    }

    /// The buffer for a span, in seconds.
    pub fn buffer_secs(&self, size: TaskSize, span: u64) -> u64 {
        let r = self.rule(size);
        (span * u64::from(r.share) / 100).clamp(u64::from(r.min) * 60, u64::from(r.max.max(r.min)) * 60)
    }
}

/// A time the card waited on the user or the queue; `to` is `None` while it waits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wait {
    pub from: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
    /// "you" or "the queue".
    pub why: String,
}

/// Who set the size: an agent role, or the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeSet {
    pub size: TaskSize,
    /// "Planner", "Worker", "Reviewer" or "you".
    pub by: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

/// The size an agent sets with `tasktrail agent size` (29.8): the Planner rates the task,
/// the Worker only a card nobody rated, the Reviewer may raise it one step and never
/// lowers it. `Err` says why not, for the agent.
pub fn agent_size(current: Option<&SizeSet>, role: &AgentRole, size: TaskSize, why: &str) -> Result<SizeSet, String> {
    let set = |by: &str| SizeSet { size, by: by.into(), why: why.trim().to_string() };
    match (role, current) {
        (AgentRole::Planner, _) => Ok(set("Planner")),
        (AgentRole::Worker, None) => Ok(set("Worker")),
        (AgentRole::Worker, Some(c)) => Err(format!("The task is sized already ({}, by the {}): leave it.", c.size.label(), c.by)),
        (AgentRole::Reviewer, None) => Ok(set("Reviewer")),
        (AgentRole::Reviewer, Some(c)) if size < c.size => Err(format!("The size is {}: the Reviewer may raise it one step, never lower it.", c.size.label())),
        (AgentRole::Reviewer, Some(c)) if size > c.size.up() => {
            Err(format!("The size is {}: the Reviewer may raise it one step only, to {}.", c.size.label(), c.size.up().label()))
        }
        (AgentRole::Reviewer, Some(c)) if size == c.size => Ok(c.clone()),
        (AgentRole::Reviewer, Some(_)) => Ok(set("Reviewer")),
        (AgentRole::Custom(_), _) => Err("Only the Planner, the Worker and the Reviewer size a task.".into()),
    }
}

/// The prompt's line about sizing, for the agents that size this card.
pub fn size_prompt(exe: &str, role: &AgentRole, current: Option<&SizeSet>) -> Option<String> {
    let cmd = format!("`{exe} agent size s|m|l|xl \"<why, in a few words>\"`");
    match (role, current) {
        (AgentRole::Planner, _) => Some(format!(
            "When the plan is written, rate the task's size with {cmd} before you say you are done (s: a small change in one place; m: a few files; l: a larger change across parts; xl: a big one). It sets the buffer of the logged time."
        )),
        (AgentRole::Worker, None) => Some(format!("Nobody sized this task yet: before you say you are done, rate it with {cmd}.")),
        (AgentRole::Reviewer, Some(c)) if c.size != TaskSize::Xl => Some(format!(
            "The task is sized {} (by the {}). If the work grew beyond that, you may raise it one step when you approve, with `{exe} agent size {} \"<why>\"`.",
            c.size.label(),
            c.by,
            c.size.up().label().to_lowercase()
        )),
        _ => None,
    }
}

/// Seconds of `waits` inside `[from, to]`, overlaps counted once; an open wait runs to `to`.
pub fn waits_secs(waits: &[Wait], from: u64, to: u64) -> u64 {
    let mut spans: Vec<(u64, u64)> = waits
        .iter()
        .map(|w| (w.from.max(from), w.to.unwrap_or(to).min(to)))
        .filter(|(a, b)| b > a)
        .collect();
    spans.sort();
    let mut total = 0;
    let mut cur: Option<(u64, u64)> = None;
    for (a, b) in spans {
        cur = match cur {
            Some((ca, cb)) if a <= cb => Some((ca, cb.max(b))),
            Some((ca, cb)) => {
                total += cb - ca;
                Some((a, b))
            }
            None => Some((a, b)),
        };
    }
    if let Some((a, b)) = cur {
        total += b - a;
    }
    total
}

/// Why the card waits now, if it does: on the user (a ready plan, `waits`, a send-back
/// brake) or on a free Worker slot.
pub fn wait_reason(card: &CardMeta) -> Option<&'static str> {
    if card.agents.iter().any(|a| matches!(a.status, AgentStatus::Limited { .. })) {
        // Waiting on the CLI's usage limit isn't worked time (PLAN-30.md, decision 20).
        Some("the usage limit")
    } else if card.waits.is_some() || card.brake {
        Some("you")
    } else if card.agents.iter().any(|a| a.status == AgentStatus::Queued) {
        Some("the queue")
    } else {
        None
    }
}

/// When the task started: the stored start, else (an older card) its first Planner run,
/// else its first agent run. An agent the user gave the card on a board without one (To
/// do) doesn't start it.
pub fn start_of(card: &CardMeta) -> Option<u64> {
    card.started_at.or_else(|| {
        let first = |role: Option<AgentRole>| card.sessions.iter().filter(|s| s.guest.is_none() && role.is_none_or(|r| s.role == r)).map(|s| s.started_at).min();
        first(Some(AgentRole::Planner)).or_else(|| first(None))
    })
}

/// What changed when the card's time was brought up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tracked {
    pub changed: bool,
    pub started: bool,
    /// It arrived at Ready to merge.
    pub ended: bool,
}

/// The boards a card is worked on or reviewed at: an agent's column too.
fn before_ready(board: &str) -> bool {
    [TODO, PLANNING, WIP, REVIEW].contains(&board) || board.starts_with("agent:")
}

/// Brings the card's start, end and waits up to date with what it is now (the daemon calls
/// it whenever a card changes).
pub fn track(card: &mut CardMeta, now: u64) -> Tracked {
    let mut t = Tracked::default();
    if card.started_at.is_none() {
        // Worked on by hand, with no agent yet: from when it came to Work in Progress.
        if let Some(at) = start_of(card).or_else(|| (card.home_board == WIP).then_some(now)) {
            card.started_at = Some(at);
            t.changed = true;
            t.started = true;
        }
    }
    if card.home_board == READY && card.ended_at.is_none() && card.started_at.is_some() {
        card.ended_at = Some(now);
        t.changed = true;
        t.ended = true;
    } else if let Some(ended) = card.ended_at.filter(|_| before_ready(&card.home_board)) {
        // Sent back: it ends again on its next arrival (T1). The time it lay at Ready to
        // merge was a wait on the user.
        card.ended_at = None;
        let lay = Wait { from: ended, to: Some(now), why: "you".into() };
        let at = card.waits_log.len() - usize::from(card.waits_log.last().is_some_and(|w| w.to.is_none()));
        card.waits_log.insert(at, lay);
        t.changed = true;
    }
    let reason = wait_reason(card);
    let open = card.waits_log.last().filter(|w| w.to.is_none()).map(|w| w.why.clone());
    if open.as_deref() != reason {
        if let Some(w) = card.waits_log.last_mut().filter(|w| w.to.is_none()) {
            w.to = Some(now);
        }
        if let Some(why) = reason {
            card.waits_log.push(Wait { from: now, to: None, why: why.into() });
        }
        t.changed = true;
    }
    t
}

/// Everything the panel, the log form and `task time` show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskTime {
    pub started: u64,
    /// `None` while the task runs.
    pub ended: Option<u64>,
    pub clock: u64,
    pub waits: u64,
    /// Why it waited: "you", "the queue".
    pub waited_on: Vec<String>,
    pub span: u64,
    pub size: TaskSize,
    /// Who set the size ("Planner", "you"…), `None`: no size yet, M.
    pub size_by: Option<String>,
    pub size_why: String,
    pub buffer: u64,
    /// The buffer was typed by hand.
    pub buffer_typed: bool,
    /// Span + buffer, rounded up to 5 minutes.
    pub total: u64,
    pub logged: u64,
    pub to_log: u64,
}

impl TaskTime {
    /// `None` for a card that never started.
    pub fn of(card: &CardMeta, table: &BufferTable, now: u64) -> Option<TaskTime> {
        let started = start_of(card)?;
        let end = card.ended_at.unwrap_or(now).max(started);
        let clock = end - started;
        let waits = waits_secs(&card.waits_log, started, end);
        let span = clock.saturating_sub(waits);
        let size = card.size.as_ref().map(|s| s.size).unwrap_or_default();
        let (buffer, buffer_typed) = match card.buffer_override {
            Some(m) => (u64::from(m) * 60, true),
            None => (table.buffer_secs(size, span), false),
        };
        let total = round_up_5m(span + buffer);
        let mut waited_on: Vec<String> = Vec::new();
        for w in &card.waits_log {
            if !waited_on.contains(&w.why) {
                waited_on.push(w.why.clone());
            }
        }
        Some(TaskTime {
            started,
            ended: card.ended_at,
            clock,
            waits,
            waited_on,
            span,
            size,
            size_by: card.size.as_ref().map(|s| s.by.clone()),
            size_why: card.size.as_ref().map(|s| s.why.clone()).unwrap_or_default(),
            buffer,
            buffer_typed,
            total,
            logged: card.logged_secs,
            to_log: total.saturating_sub(card.logged_secs),
        })
    }

    /// The buffer's line: "+ 50 m  (20%, Planner)", "+ 30 m  (typed)".
    pub fn buffer_note(&self, table: &BufferTable) -> String {
        if self.buffer_typed {
            return "typed".into();
        }
        let by = self.size_by.clone().unwrap_or_else(|| "no size yet".into());
        format!("{}%, {by}", table.rule(self.size).share)
    }
}

/// "Tue 17 Dec 10:05" (UTC, like the app's other times).
pub fn short_time(secs: u64) -> String {
    let full = crate::model::utc_time(secs);
    let (date, clock) = full.split_once(' ').unwrap_or((&full, ""));
    let mut parts = date.split('-');
    let (_, mo, d) = (parts.next(), parts.next().and_then(|m| m.parse::<usize>().ok()).unwrap_or(1), parts.next().and_then(|d| d.parse::<u32>().ok()).unwrap_or(1));
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    let day = DAYS[((secs / 86_400) % 7) as usize];
    format!("{day} {d} {} {clock}", MONTHS[(mo.clamp(1, 12)) - 1])
}

/// The time panel's lines (29.8): label and value. `notes` go at the end (a clone's
/// "not logged", a shared branch).
pub fn panel_lines(card: &CardMeta, table: &BufferTable, now: u64, notes: &[String]) -> Vec<(&'static str, String)> {
    let mut out: Vec<(&'static str, String)> = Vec::new();
    let agents = ("Agents", format!("{} working", span_text(card.worked_secs)));
    let Some(t) = TaskTime::of(card, table, now) else {
        out.push(("Started", "not yet".into()));
        out.push(agents);
        out.extend(notes.iter().map(|n| ("", n.clone())));
        return out;
    };
    let first = card.sessions.iter().filter(|s| card.started_at.is_none_or(|at| s.started_at >= at)).min_by_key(|s| s.started_at).map(|s| s.role.name().to_string());
    out.push(("Started", format!("{}  {}", short_time(t.started), first.unwrap_or_default()).trim_end().to_string()));
    out.push(("Ended", t.ended.map(|e| format!("{}  Ready to merge", short_time(e))).unwrap_or_else(|| "—".into())));
    out.push(("Clock", format!("{}  {}", span_text(t.clock), if t.ended.is_some() { "planning → Ready to merge" } else { "so far" })));
    if t.waits > 0 {
        out.push(("Waits", format!("− {}  {}", span_text(t.waits), t.waited_on.join(", "))));
    }
    out.push(("Span", format!("{}  counted", span_text(t.span))));
    let size = match &card.size {
        Some(s) if s.why.is_empty() => format!("{} · by {}", s.size.label(), s.by),
        Some(s) => format!("{} · {}", s.size.label(), s.why),
        None => "M · not sized yet".into(),
    };
    out.push(("Size", size));
    // Who sized it is on the Size line, so the panel's 30 columns keep the share only.
    let note = if t.buffer_typed { "typed".to_string() } else { format!("{}%", table.rule(t.size).share) };
    out.push(("Buffer", format!("+ {}  ({note})", span_text(t.buffer))));
    out.push(("Total", span_text(t.total)));
    out.push(("Logged", span_text(t.logged)));
    out.push(("To log", span_text(t.to_log)));
    out.push(agents);
    if let Some(e) = editor_line(card, now) {
        out.push(("Editor", e));
    }
    out.extend(notes.iter().map(|n| ("", n.clone())));
    out
}

/// The editor's focused time on the panel (PLAN-29, 29.7 C): "VS Code · 12 m focused"
/// while a window is open, "12 m focused" once it closed. Nothing before any window.
pub fn editor_line(card: &CardMeta, now: u64) -> Option<String> {
    match &card.editor {
        Some(e) => Some(format!("{} · {} focused", e.editor, span_text(e.focused_secs(card.editor_secs, now)))),
        None if card.editor_secs > 0 => Some(format!("{} focused", span_text(card.editor_secs))),
        None => None,
    }
}

/// Where its worktree is open now: "open in VS Code since Dec 17 12:30".
pub fn editor_note(card: &CardMeta) -> Option<String> {
    card.editor.as_ref().map(|e| format!("open in {} since {}", e.editor, short_time(e.since)))
}

/// The panel's notes about other cards: a clone's time isn't logged (its original logs
/// the tracker task), and cards that share the branch.
pub fn time_notes(card: &CardMeta, cards: &std::collections::HashMap<String, CardMeta>) -> Vec<String> {
    let mut out = Vec::new();
    if card.cloned_from.is_some() {
        // The original: follow `cloned_from` to the card that has none.
        let mut at = card;
        let mut seen = 0;
        while let Some(from) = at.cloned_from.as_deref().and_then(|f| cards.get(f)) {
            at = from;
            seen += 1;
            if seen > cards.len() {
                break;
            }
        }
        if at.id != card.id {
            out.push(format!("not logged: {} is logged from {}", at.code(), at.id));
        } else {
            out.push("not logged: a clone's time isn't logged".into());
        }
    }
    if let Some(branch) = card.workspace.as_ref().map(|w| &w.branch) {
        let mut others: Vec<&str> = cards.values().filter(|c| c.id != card.id && c.workspace.as_ref().is_some_and(|w| &w.branch == branch)).map(|c| c.code()).collect();
        others.sort();
        if !others.is_empty() {
            out.push(format!("shares its branch with {}", others.join(", ")));
        }
    }
    out
}

/// Rounded up to whole 5 minutes.
pub fn round_up_5m(secs: u64) -> u64 {
    secs.div_ceil(300) * 300
}

/// "2 d 5 h", "4 h 10 m", "50 m", "0 m".
pub fn span_text(secs: u64) -> String {
    let m = secs / 60;
    let (d, h, m) = (m / 1440, (m / 60) % 24, m % 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m:02} m")
    } else {
        format!("{m} m")
    }
}

/// `--time` for the Commit & log skill: "4h00m".
pub fn flag_text(secs: u64) -> String {
    let m = secs.div_ceil(60);
    format!("{}h{:02}m", m / 60, m % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentRecord, Provider, SessionRecord};

    fn wait(from: u64, to: Option<u64>) -> Wait {
        Wait { from, to, why: "you".into() }
    }

    #[test]
    fn overlapping_waits_count_once() {
        let w = vec![wait(10, Some(20)), wait(15, Some(30)), wait(40, Some(50)), wait(45, Some(48))];
        assert_eq!(waits_secs(&w, 0, 100), 30);
        // Clipped to the span; an open wait runs to its end.
        assert_eq!(waits_secs(&w, 18, 45), 12 + 5);
        assert_eq!(waits_secs(&[wait(90, None)], 0, 100), 10);
        assert_eq!(waits_secs(&[], 0, 100), 0);
    }

    #[test]
    fn the_buffer_has_floors_and_ceilings() {
        let t = BufferTable::default();
        let h = 3600;
        assert_eq!(t.buffer_secs(TaskSize::M, 250 * 60), 50 * 60, "20% of 4 h 10 m");
        assert_eq!(t.buffer_secs(TaskSize::S, 10 * 60), 5 * 60, "S floor");
        assert_eq!(t.buffer_secs(TaskSize::S, 10 * h), 30 * 60, "S ceiling");
        assert_eq!(t.buffer_secs(TaskSize::M, 60), 10 * 60);
        assert_eq!(t.buffer_secs(TaskSize::L, 100 * h), 2 * h);
        assert_eq!(t.buffer_secs(TaskSize::Xl, 0), 20 * 60);
        assert_eq!(t.buffer_secs(TaskSize::Xl, 100 * h), 3 * h);
        assert_eq!(t.buffer_secs(TaskSize::L, 2 * h), 36 * 60, "30%");
    }

    fn card() -> CardMeta {
        CardMeta { id: "TT-1".into(), home_board: "planning".into(), ..Default::default() }
    }

    fn session(role: AgentRole, at: u64) -> SessionRecord {
        serde_json::from_value(serde_json::json!({ "n": 1, "role": role, "started_at": at })).unwrap()
    }

    #[test]
    fn the_start_is_set_once_and_the_end_clears_on_a_move_back() {
        let mut c = card();
        assert_eq!(track(&mut c, 5), Tracked::default());
        c.sessions.push(session(AgentRole::Worker, 50));
        c.sessions.push(session(AgentRole::Planner, 100));
        let t = track(&mut c, 110);
        assert!(t.started && t.changed);
        assert_eq!(c.started_at, Some(100), "the Planner's first run");
        c.sessions.push(session(AgentRole::Planner, 500));
        track(&mut c, 510);
        assert_eq!(c.started_at, Some(100), "a re-plan doesn't move it");
        c.home_board = READY.into();
        assert!(track(&mut c, 1000).ended);
        assert_eq!(c.ended_at, Some(1000));
        assert!(!track(&mut c, 1100).ended, "ends once per arrival");
        c.home_board = WIP.into();
        track(&mut c, 1200);
        assert_eq!(c.ended_at, None);
        c.home_board = READY.into();
        assert!(track(&mut c, 1300).ended);
        assert_eq!(c.ended_at, Some(1300));
        // Back to Review only: one more round counts too, the time at Ready to merge doesn't.
        for (board, at) in [(crate::model::REVIEW, 5300), (READY, 5400)] {
            c.home_board = board.into();
            track(&mut c, at);
        }
        assert_eq!(c.ended_at, Some(5400));
        let t = TaskTime::of(&c, &BufferTable::default(), 9000).unwrap();
        assert_eq!((t.clock, t.waits, t.span), (5300, 4200, 1100));
    }

    #[test]
    fn a_task_done_by_hand_has_a_time_too() {
        let mut c = card();
        c.home_board = WIP.into();
        assert!(track(&mut c, 1000).started);
        c.home_board = READY.into();
        assert!(track(&mut c, 4600).ended);
        assert_eq!((c.started_at, c.ended_at), (Some(1000), Some(4600)));
    }

    #[test]
    fn waits_open_and_close_with_the_card() {
        let mut c = card();
        c.started_at = Some(0);
        c.waits = Some("plan ready: W approves it".into());
        track(&mut c, 100);
        assert_eq!(c.waits_log, vec![wait(100, None)]);
        track(&mut c, 150);
        assert_eq!(c.waits_log.len(), 1, "still the same wait");
        c.waits = None;
        c.agents.push(AgentRecord { role: AgentRole::Worker, provider: Provider::Claude, model: String::new(), session_id: String::new(), status: AgentStatus::Queued, started_at: 200 });
        track(&mut c, 200);
        assert_eq!(c.waits_log, vec![wait(100, Some(200)), Wait { from: 200, to: None, why: "the queue".into() }]);
        c.agents[0].status = AgentStatus::Working;
        track(&mut c, 260);
        assert_eq!(c.waits_log[1].to, Some(260));
        c.brake = true;
        track(&mut c, 300);
        assert_eq!(c.waits_log.len(), 3);
    }

    #[test]
    fn the_total_is_span_plus_buffer_less_logged() {
        let mut c = card();
        let h = 3600;
        c.started_at = Some(0);
        c.ended_at = Some(53 * h + 10 * 60);
        // Waited 2 d 1 h, so 4 h 10 m counted.
        c.waits_log = vec![Wait { from: 2 * h, to: Some(51 * h), why: "you".into() }];
        c.size = Some(SizeSet { size: TaskSize::M, by: "Planner".into(), why: "two files".into() });
        c.logged_secs = h;
        let t = TaskTime::of(&c, &BufferTable::default(), 99 * h).unwrap();
        assert_eq!((t.clock, t.waits, t.span), (53 * h + 600, 49 * h, 4 * h + 600));
        assert_eq!(t.buffer, 50 * 60);
        assert_eq!(t.total, 5 * h);
        assert_eq!(t.to_log, 4 * h);
        assert_eq!(t.buffer_note(&BufferTable::default()), "20%, Planner");
        assert_eq!((span_text(t.clock), span_text(t.span), span_text(t.total), span_text(t.buffer)), ("2 d 5 h".into(), "4 h 10 m".into(), "5 h 00 m".into(), "50 m".into()));
        assert_eq!(flag_text(t.to_log), "4h00m");
        c.buffer_override = Some(30);
        c.logged_secs = 9 * h;
        let t = TaskTime::of(&c, &BufferTable::default(), 0).unwrap();
        assert_eq!((t.buffer, t.to_log, t.buffer_typed), (30 * 60, 0, true));
        assert!(TaskTime::of(&card(), &BufferTable::default(), 0).is_none());
    }

    #[test]
    fn agents_size_by_their_rules() {
        let m = SizeSet { size: TaskSize::M, by: "Planner".into(), why: "x".into() };
        assert_eq!(agent_size(None, &AgentRole::Planner, TaskSize::L, " big ").unwrap(), SizeSet { size: TaskSize::L, by: "Planner".into(), why: "big".into() });
        assert_eq!(agent_size(Some(&m), &AgentRole::Planner, TaskSize::S, "").unwrap().size, TaskSize::S, "a re-plan rates again");
        assert_eq!(agent_size(None, &AgentRole::Worker, TaskSize::S, "").unwrap().by, "Worker");
        assert!(agent_size(Some(&m), &AgentRole::Worker, TaskSize::S, "").is_err());
        assert_eq!(agent_size(Some(&m), &AgentRole::Reviewer, TaskSize::L, "grew").unwrap().by, "Reviewer");
        assert!(agent_size(Some(&m), &AgentRole::Reviewer, TaskSize::Xl, "").is_err(), "one step only");
        assert!(agent_size(Some(&m), &AgentRole::Reviewer, TaskSize::S, "").is_err(), "never lower");
        assert_eq!(agent_size(Some(&m), &AgentRole::Reviewer, TaskSize::M, "").unwrap(), m);
        assert!(agent_size(None, &AgentRole::Custom("docs".into()), TaskSize::M, "").is_err());
        assert!(size_prompt("tasktrail", &AgentRole::Planner, Some(&m)).unwrap().contains("tasktrail agent size s|m|l|xl"));
        assert!(size_prompt("tasktrail", &AgentRole::Worker, Some(&m)).is_none());
        assert!(size_prompt("tasktrail", &AgentRole::Worker, None).is_some());
        assert!(size_prompt("tasktrail", &AgentRole::Reviewer, Some(&m)).unwrap().contains("agent size l"));
        assert!(size_prompt("tasktrail", &AgentRole::Reviewer, None).is_none());
    }

    #[test]
    fn the_panel_reads_as_the_plan_shows() {
        let h = 3600;
        // Tue 17 Dec 2024 10:05 UTC.
        let start = 1_734_429_900;
        assert_eq!(short_time(start), "Tue 17 Dec 10:05");
        let mut c = card();
        c.sessions.push(session(AgentRole::Planner, start));
        c.started_at = Some(start);
        c.size = Some(SizeSet { size: TaskSize::M, by: "Planner".into(), why: "two files, one new message".into() });
        let lines = panel_lines(&c, &BufferTable::default(), start + 4 * h + 600, &[]);
        let get = |l: &str| lines.iter().find(|(k, _)| *k == l).map(|(_, v)| v.clone()).unwrap_or_default();
        assert_eq!(get("Started"), "Tue 17 Dec 10:05  Planner");
        assert_eq!(get("Ended"), "—");
        assert_eq!(get("Span"), "4 h 10 m  counted");
        assert_eq!(get("Size"), "M · two files, one new message");
        assert_eq!(get("Buffer"), "+ 50 m  (20%)", "who sized it is on the Size line");
        assert_eq!(get("Total"), "5 h 00 m");
        assert!(lines.iter().all(|(k, _)| *k != "Waits"), "no waits, no line");
        let mut cards = std::collections::HashMap::new();
        let orig = CardMeta { id: "TT-1".into(), tracker: Some(crate::model::Tracker { adapter: "vivaos".into(), code: "TK-1".into(), project: "x".into(), kind: Default::default(), id: None, fetched_at: None }), ..Default::default() };
        let clone = CardMeta { id: "TT-2".into(), cloned_from: Some("TT-1".into()), ..Default::default() };
        let twice = CardMeta { id: "TT-3".into(), cloned_from: Some("TT-2".into()), ..Default::default() };
        for c in [&orig, &clone, &twice] {
            cards.insert(c.id.clone(), c.clone());
        }
        assert_eq!(time_notes(&twice, &cards), ["not logged: TK-1 is logged from TT-1"]);
        assert!(time_notes(&orig, &cards).is_empty());
        let none = panel_lines(&card(), &BufferTable::default(), 0, &["not logged: TK-1 is logged from TT-1".into()]);
        assert_eq!(none[0], ("Started", "not yet".to_string()));
        assert_eq!(none.last().unwrap().1, "not logged: TK-1 is logged from TT-1");
    }

    #[test]
    fn sizes_read_and_step() {
        assert_eq!(TaskSize::parse("XL"), Some(TaskSize::Xl));
        assert_eq!(TaskSize::parse("m"), Some(TaskSize::M));
        assert_eq!(TaskSize::parse("huge"), None);
        assert_eq!(TaskSize::Xl.up(), TaskSize::Xl);
        assert_eq!(TaskSize::S.up(), TaskSize::M);
        assert_eq!(TaskSize::Xl.next(), TaskSize::S);
    }

    #[test]
    fn the_panel_and_the_card_say_where_the_worktree_is_open() {
        let mut c = card();
        assert_eq!(editor_line(&c, 0), None);
        assert_eq!(editor_note(&c), None);
        c.editor = Some(crate::model::EditorOpen { editor: "VS Code".into(), since: 0, focused_since: Some(600), windows: 1 });
        c.editor_secs = 300;
        // 5 m counted, 10 m in the window that has the focus now.
        assert_eq!(editor_line(&c, 1_200).as_deref(), Some("VS Code · 15 m focused"));
        assert_eq!(editor_note(&c).as_deref(), Some("open in VS Code since Thu 1 Jan 00:00"));
        c.editor = None;
        assert_eq!(editor_line(&c, 1_200).as_deref(), Some("5 m focused"));
    }


    #[test]
    fn the_usage_limit_is_a_wait() {
        use crate::model::{AgentRecord, Provider};
        let mut c = CardMeta { id: "TT-1".into(), started_at: Some(0), ..Default::default() };
        c.agents.push(AgentRecord { role: AgentRole::Worker, provider: Provider::Claude, model: String::new(), session_id: String::new(), status: AgentStatus::Limited { provider: Provider::Claude, resets_at: None, resets: None }, started_at: 0 });
        assert_eq!(wait_reason(&c), Some("the usage limit"));
        track(&mut c, 100);
        c.agents[0].status = AgentStatus::Working;
        track(&mut c, 400);
        assert_eq!(c.waits_log.last().map(|w| (w.why.as_str(), w.from, w.to)), Some(("the usage limit", 100, Some(400))));
        assert_eq!(waits_secs(&c.waits_log, 0, 1000), 300, "left out of the task's time");
    }

}

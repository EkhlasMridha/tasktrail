//! Logging time on a card's tracker task (`U`): the time its agents worked and that isn't
//! logged yet is suggested; the user changes it (and the note) before it goes out.

use tasktrail_proto::CardId;

use crate::keys::{Key, KeyCode};
use crate::text::TextInput;

#[derive(Debug, Clone)]
pub struct LogForm {
    pub card: CardId,
    /// The tracker's code, as shown.
    pub code: String,
    /// The agents' unlogged time, in seconds (what was suggested).
    pub suggested: u64,
    pub duration: TextInput,
    pub note: TextInput,
    /// 0: the duration, 1: the note.
    pub field: usize,
    pub problem: Option<String>,
    /// From the task's time (PLAN-29, 29.8): "span 4 h 10 m + buffer 50 m − logged 1 h 00 m".
    pub sum: Option<String>,
}

pub enum LogResult {
    Stay,
    Cancel,
    Submit { minutes: u32, note: String },
}

pub use tasktrail_core::model::duration_text;

/// "1h 25m", "1h25m", "90m", "90", "1.5h", "2h" → minutes.
pub fn parse_duration(text: &str) -> Option<u32> {
    let t = text.trim().to_lowercase().replace(' ', "");
    if t.is_empty() {
        return None;
    }
    if let Ok(m) = t.parse::<u32>() {
        return Some(m);
    }
    let mut minutes = 0f64;
    let mut num = String::new();
    let mut any = false;
    for c in t.chars() {
        match c {
            '0'..='9' | '.' => num.push(c),
            'h' | 'm' => {
                let n: f64 = num.parse().ok()?;
                minutes += if c == 'h' { n * 60.0 } else { n };
                num.clear();
                any = true;
            }
            _ => return None,
        }
    }
    if !num.is_empty() || !any {
        return None;
    }
    Some(minutes.round() as u32)
}

/// What to suggest: the unlogged time rounded up to 5 minutes, at least 5.
pub fn suggest(secs: u64) -> String {
    let m = secs.div_ceil(60).div_ceil(5).max(1) * 5;
    duration_text(m * 60)
}

impl LogForm {
    pub fn new(card: CardId, code: String, unlogged_secs: u64, note: &str) -> Self {
        LogForm {
            card,
            code,
            suggested: unlogged_secs,
            duration: TextInput::new(&suggest(unlogged_secs)),
            note: TextInput::new(note),
            field: 0,
            problem: None,
            sum: None,
        }
    }

    /// Suggests what is left of the task's time (span + buffer − logged), with the sum.
    pub fn for_task(card: CardId, code: String, time: &tasktrail_core::tasktime::TaskTime, note: &str) -> Self {
        use tasktrail_core::tasktime::span_text;
        let mut f = LogForm::new(card, code, time.to_log, note);
        f.sum = Some(format!("span {} + buffer {} − logged {}", span_text(time.span), span_text(time.buffer), span_text(time.logged)));
        f
    }

    pub fn on_key(&mut self, key: &Key) -> LogResult {
        self.problem = None;
        match key.code {
            KeyCode::Esc => return LogResult::Cancel,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down => self.field = 1 - self.field,
            KeyCode::Enter => {
                let Some(minutes) = parse_duration(&self.duration.text()).filter(|m| (1..=24 * 60).contains(m)) else {
                    self.problem = Some("type a time like 1h 25m, 90m or 1.5h (up to 24h)".into());
                    self.field = 0;
                    return LogResult::Stay;
                };
                return LogResult::Submit { minutes, note: self.note.text().trim().to_string() };
            }
            _ => {
                let input = if self.field == 0 { &mut self.duration } else { &mut self.note };
                input.on_key(key);
            }
        }
        LogResult::Stay
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_parse_the_usual_ways() {
        assert_eq!(parse_duration("1h 25m"), Some(85));
        assert_eq!(parse_duration("1h25m"), Some(85));
        assert_eq!(parse_duration("90m"), Some(90));
        assert_eq!(parse_duration("90"), Some(90));
        assert_eq!(parse_duration("1.5h"), Some(90));
        assert_eq!(parse_duration("2H"), Some(120));
        assert_eq!(parse_duration(""), None);
        assert_eq!(parse_duration("1h 2"), None);
        assert_eq!(parse_duration("soon"), None);
    }

    #[test]
    fn the_suggestion_rounds_up_to_five_minutes() {
        assert_eq!(suggest(0), "5m");
        assert_eq!(suggest(61), "5m");
        assert_eq!(suggest(23 * 60), "25m");
        assert_eq!(suggest(85 * 60 + 10), "1h 30m");
    }

    #[test]
    fn the_task_time_is_suggested_with_its_sum() {
        let h = 3600;
        let card = tasktrail_core::model::CardMeta { id: "TK-1".into(), started_at: Some(0), ended_at: Some(4 * h + 600), logged_secs: h, ..Default::default() };
        let t = tasktrail_core::tasktime::TaskTime::of(&card, &Default::default(), 0).unwrap();
        let f = LogForm::for_task("TK-1".into(), "TK-1".into(), &t, "x");
        assert_eq!(f.duration.text(), "4h");
        assert_eq!(f.sum.as_deref(), Some("span 4 h 10 m + buffer 50 m − logged 1 h 00 m"));
    }

    #[test]
    fn enter_logs_what_was_typed() {
        let mut f = LogForm::new("TK-1".into(), "TK-1".into(), 23 * 60, "Worked on x");
        let LogResult::Submit { minutes, note } = f.on_key(&Key::plain(KeyCode::Enter)) else { panic!() };
        assert_eq!((minutes, note.as_str()), (25, "Worked on x"));
        let mut f = LogForm::new("TK-1".into(), "TK-1".into(), 0, "");
        for _ in 0..3 {
            f.on_key(&Key::plain(KeyCode::Backspace));
        }
        f.on_key(&Key::plain(KeyCode::Char('x')));
        assert!(matches!(f.on_key(&Key::plain(KeyCode::Enter)), LogResult::Stay));
        assert!(f.problem.is_some());
    }
}

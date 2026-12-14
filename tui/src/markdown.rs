//! Markdown to styled lines, for stories and plans: headings, lists, task boxes, quotes,
//! code blocks, tables, rules and inline bold, italic, code, strikethrough and links.
//! Line based on purpose: card text is short, and every source line stays one or more
//! shown lines, so nothing is lost when the Markdown is unusual.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use crate::ui::{ACCENT, DIM, FAINT};

const CODE: Color = Color::Indexed(180);
const CODE_BG: Color = Color::Indexed(236);
const LINK: Color = Color::Indexed(117);

/// The rendered lines, each starting with `indent`.
pub(crate) fn render(text: &str, indent: &str) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    let mut fence: Option<String> = None;
    let mut table: Vec<Vec<String>> = Vec::new();
    let mut blank = false;
    for raw in text.lines() {
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        if let Some(mark) = &fence {
            if trimmed.starts_with(mark.as_str()) {
                fence = None;
            } else {
                out.push(Line::from(vec![Span::raw(indent.to_string()), Span::styled(format!(" {line} "), Style::default().fg(CODE).bg(CODE_BG))]));
            }
            continue;
        }
        if is_table_row(trimmed) {
            table.push(cells(trimmed));
            continue;
        }
        if !table.is_empty() {
            out.extend(draw_table(&std::mem::take(&mut table), indent));
        }
        if trimmed.is_empty() {
            // Runs of blank lines show as one.
            if !blank && !out.is_empty() {
                out.push(Line::raw(""));
            }
            blank = true;
            continue;
        }
        blank = false;
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = Some(trimmed[..3].to_string());
            let lang = trimmed[3..].trim();
            if !lang.is_empty() {
                out.push(Line::from(vec![Span::raw(indent.to_string()), Span::styled(lang.to_string(), Style::default().fg(FAINT))]));
            }
            continue;
        }
        out.push(block_line(line, indent));
    }
    if !table.is_empty() {
        out.extend(draw_table(&table, indent));
    }
    while out.last().is_some_and(|l| l.width() == 0) {
        out.pop();
    }
    out
}

/// One line outside code blocks and tables.
fn block_line(line: &str, indent: &str) -> Line<'static> {
    let lead = line.len() - line.trim_start().len();
    let trimmed = line.trim_start();
    let pad = format!("{indent}{}", " ".repeat(lead));
    // Headings.
    let hashes = trimmed.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
        let text = trimmed[hashes..].trim().trim_end_matches('#').trim_end();
        let style = match hashes {
            1 => Style::default().fg(ACCENT).add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            2 => Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
            _ => Style::default().add_modifier(Modifier::BOLD),
        };
        let mut spans = vec![Span::raw(pad)];
        spans.extend(inline(text, style));
        return Line::from(spans);
    }
    // Rules.
    let rule: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if rule.len() >= 3 && (rule.chars().all(|c| c == '-') || rule.chars().all(|c| c == '*') || rule.chars().all(|c| c == '_')) {
        return Line::from(vec![Span::raw(pad), Span::styled("─".repeat(40), Style::default().fg(FAINT))]);
    }
    // Quotes.
    if let Some(rest) = trimmed.strip_prefix('>') {
        let mut spans = vec![Span::raw(pad), Span::styled("│ ", Style::default().fg(FAINT))];
        spans.extend(inline(rest.trim_start(), Style::default().fg(DIM).add_modifier(Modifier::ITALIC)));
        return Line::from(spans);
    }
    // Bullets, with task boxes.
    for b in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(b) {
            let (mark, rest, style) = if let Some(r) = rest.strip_prefix("[ ] ") {
                ("☐ ", r, Style::default())
            } else if let Some(r) = rest.strip_prefix("[x] ").or_else(|| rest.strip_prefix("[X] ")) {
                ("☑ ", r, Style::default().fg(DIM))
            } else {
                (if lead >= 2 { "◦ " } else { "• " }, rest, Style::default())
            };
            let mut spans = vec![Span::raw(pad), Span::styled(mark, Style::default().fg(ACCENT))];
            spans.extend(inline(rest, style));
            return Line::from(spans);
        }
    }
    // Numbered items.
    let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
    if digits > 0 && (trimmed[digits..].starts_with(". ") || trimmed[digits..].starts_with(") ")) {
        let mut spans = vec![Span::raw(pad), Span::styled(format!("{}. ", &trimmed[..digits]), Style::default().fg(ACCENT))];
        spans.extend(inline(&trimmed[digits + 2..], Style::default()));
        return Line::from(spans);
    }
    let mut spans = vec![Span::raw(pad)];
    spans.extend(inline(trimmed, Style::default()));
    Line::from(spans)
}

/// Inline marks: `code`, **bold**, *italic* / _italic_, ~~struck~~, [links](url) and
/// <autolinks>. Unclosed marks stay as typed.
fn inline(text: &str, base: Style) -> Vec<Span<'static>> {
    let chars: Vec<char> = text.chars().collect();
    let mut spans = Vec::new();
    let mut plain = String::new();
    let mut i = 0;
    let flush = |plain: &mut String, spans: &mut Vec<Span<'static>>| {
        if !plain.is_empty() {
            spans.push(Span::styled(std::mem::take(plain), base));
        }
    };
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() && chars[i + 1].is_ascii_punctuation() {
            plain.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '`' {
            if let Some(end) = find(&chars, i + 1, &['`']) {
                flush(&mut plain, &mut spans);
                spans.push(Span::styled(chars[i + 1..end].iter().collect::<String>(), base.fg(CODE).bg(CODE_BG)));
                i = end + 1;
                continue;
            }
        }
        if c == '[' {
            if let Some(close) = find(&chars, i + 1, &[']']) {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(end) = find(&chars, close + 2, &[')']) {
                        flush(&mut plain, &mut spans);
                        let label: String = chars[i + 1..close].iter().collect();
                        let url: String = chars[close + 2..end].iter().collect();
                        spans.extend(inline(&label, base.fg(LINK).add_modifier(Modifier::UNDERLINED)));
                        if !url.is_empty() && url != label {
                            spans.push(Span::styled(format!(" ({url})"), base.fg(FAINT)));
                        }
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        if c == '<' {
            if let Some(end) = find(&chars, i + 1, &['>']) {
                let inner: String = chars[i + 1..end].iter().collect();
                if inner.starts_with("http://") || inner.starts_with("https://") {
                    flush(&mut plain, &mut spans);
                    spans.push(Span::styled(inner, base.fg(LINK).add_modifier(Modifier::UNDERLINED)));
                    i = end + 1;
                    continue;
                }
            }
        }
        let mut paired = false;
        for (mark, modifier) in [("**", Modifier::BOLD), ("__", Modifier::BOLD), ("~~", Modifier::CROSSED_OUT)] {
            let m: Vec<char> = mark.chars().collect();
            if chars[i..].starts_with(&m) && chars.get(i + 2).is_some_and(|c| !c.is_whitespace()) {
                if let Some(end) = find_seq(&chars, i + 2, &m) {
                    flush(&mut plain, &mut spans);
                    let inner: String = chars[i + 2..end].iter().collect();
                    spans.extend(inline(&inner, base.add_modifier(modifier)));
                    i = end + 2;
                    paired = true;
                    break;
                }
            }
        }
        if paired {
            continue;
        }
        // An unpaired `**` stays as typed, both stars.
        if (c == '*' || c == '_' || c == '~') && chars.get(i + 1) == Some(&c) {
            plain.push(c);
            plain.push(c);
            i += 2;
            continue;
        }
        if (c == '*' || c == '_') && chars.get(i + 1).is_some_and(|n| !n.is_whitespace() && *n != c) {
            // `_` inside a word (snake_case) is not a mark.
            let word_before = i > 0 && chars[i - 1].is_alphanumeric();
            if !(c == '_' && word_before) {
                if let Some(end) = find(&chars, i + 1, &[c]).filter(|&e| !chars[e - 1].is_whitespace()) {
                    let word_after = chars.get(end + 1).is_some_and(|n| n.is_alphanumeric());
                    if !(c == '_' && word_after) {
                        flush(&mut plain, &mut spans);
                        let inner: String = chars[i + 1..end].iter().collect();
                        spans.extend(inline(&inner, base.add_modifier(Modifier::ITALIC)));
                        i = end + 1;
                        continue;
                    }
                }
            }
        }
        plain.push(c);
        i += 1;
    }
    flush(&mut plain, &mut spans);
    spans
}

fn find(chars: &[char], from: usize, any: &[char]) -> Option<usize> {
    (from..chars.len()).find(|&j| any.contains(&chars[j]))
}

fn find_seq(chars: &[char], from: usize, seq: &[char]) -> Option<usize> {
    (from..chars.len().saturating_sub(seq.len() - 1)).find(|&j| chars[j..].starts_with(seq))
}

fn is_table_row(line: &str) -> bool {
    line.starts_with('|') && line.len() > 1 && line.ends_with('|')
}

fn cells(line: &str) -> Vec<String> {
    line.trim_matches('|').split('|').map(|c| c.trim().to_string()).collect()
}

fn is_divider(row: &[String]) -> bool {
    row.iter().all(|c| !c.is_empty() && c.chars().all(|ch| matches!(ch, '-' | ':' | ' ')))
}

/// A table with its columns lined up; the row under the header becomes a rule.
fn draw_table(rows: &[Vec<String>], indent: &str) -> Vec<Line<'static>> {
    let n = rows.iter().map(Vec::len).max().unwrap_or(0);
    let shown = |c: &str| inline(c, Style::default()).iter().map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref())).sum::<usize>();
    let mut widths = vec![0; n];
    for r in rows.iter().filter(|r| !is_divider(r)) {
        for (k, c) in r.iter().enumerate() {
            widths[k] = widths[k].max(shown(c));
        }
    }
    let sep = Style::default().fg(FAINT);
    rows.iter()
        .enumerate()
        .map(|(row_i, r)| {
            if is_divider(r) {
                let rule = widths.iter().map(|w| "─".repeat(w + 2)).collect::<Vec<_>>().join("┼");
                return Line::from(vec![Span::raw(indent.to_string()), Span::styled(rule, sep)]);
            }
            let header = row_i == 0 && rows.get(1).is_some_and(|r| is_divider(r));
            let base = if header { Style::default().add_modifier(Modifier::BOLD) } else { Style::default() };
            let mut spans = vec![Span::raw(indent.to_string())];
            for (k, w) in widths.iter().enumerate() {
                if k > 0 {
                    spans.push(Span::styled("│", sep));
                }
                let c = r.get(k).map(String::as_str).unwrap_or("");
                spans.push(Span::raw(" "));
                spans.extend(inline(c, base));
                spans.push(Span::raw(" ".repeat(w - shown(c) + 1)));
            }
            Line::from(spans)
        })
        .collect()
}

/// Styling for the story editor: the text stays exactly as typed (so the cursor lines up),
/// only coloured by what it is.
pub(crate) fn source_line(line: &str, in_code: bool) -> Line<'static> {
    let t = line.trim_start();
    let style = if in_code || t.starts_with("```") || t.starts_with("~~~") {
        Style::default().fg(CODE)
    } else if t.starts_with('#') {
        Style::default().fg(ACCENT).add_modifier(Modifier::BOLD)
    } else if t.starts_with('>') {
        Style::default().fg(DIM).add_modifier(Modifier::ITALIC)
    } else if t.starts_with('|') {
        Style::default().fg(Color::Indexed(252))
    } else {
        Style::default()
    };
    Line::styled(format!(" {line}"), style)
}

/// Which lines of `lines` sit inside a fenced code block (the fences themselves excluded).
pub(crate) fn code_lines(lines: &[String]) -> Vec<bool> {
    let mut open = false;
    lines
        .iter()
        .map(|l| {
            let t = l.trim_start();
            if t.starts_with("```") || t.starts_with("~~~") {
                open = !open;
                false
            } else {
                open
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect()
    }

    #[test]
    fn blocks_render_without_their_marks() {
        let md = "# Title\n\nSome **bold** and *it* and `code` and [VivaOS](https://x.y).\n\n\n- one\n  - two\n- [ ] todo\n- [x] done\n1. first\n> quote\n---\n```rust\nlet a = 1;\n```\n| A | B |\n|---|---|\n| 1 | **22** |";
        let out = text(&render(md, " "));
        assert_eq!(out[0], " Title");
        assert_eq!(out[1], "");
        assert_eq!(out[2], " Some bold and it and code and VivaOS (https://x.y).");
        assert_eq!(out[3], "", "blank runs collapse");
        assert_eq!(&out[4..10], [" • one", "   ◦ two", " ☐ todo", " ☑ done", " 1. first", " │ quote"]);
        assert!(out[10].contains("────"));
        assert_eq!(out[11], " rust");
        assert_eq!(out[12], "  let a = 1; ");
        assert_eq!(out[13], "  A │ B  ");
        assert!(out[14].contains('┼'));
        assert_eq!(out[15], "  1 │ 22 ");
    }

    #[test]
    fn plain_text_and_odd_marks_stay() {
        let out = text(&render("snake_case_name and 2 * 3 * 4 and **open", ""));
        assert_eq!(out, ["snake_case_name and 2 * 3 * 4 and **open"]);
        let bold = render("**b**", "");
        assert!(bold[0].spans.iter().any(|s| s.content == "b" && s.style.add_modifier.contains(Modifier::BOLD)));
    }
}

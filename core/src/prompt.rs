//! The card's prompt: the user's own text, with `{{card.…}}` where the card's story,
//! template and the rest go (PLAN.md, section 58). One list of variables for the box's
//! suggestions and colours, the checks before saving, and the prompt an agent gets.

/// What a prompt can name.
#[derive(Debug, PartialEq, Eq)]
pub struct Var {
    pub name: &'static str,
    pub what: &'static str,
}

pub const STORY: &str = "card.story";
pub const TEMPLATE: &str = "card.template";
pub const PLAN: &str = "card.plan";
pub const TITLE: &str = "card.title";
pub const CODE: &str = "card.code";
pub const BRANCH: &str = "card.branch";

pub const VARS: &[Var] = &[
    Var { name: STORY, what: "the story's text" },
    Var { name: TEMPLATE, what: "the chosen template's text" },
    Var { name: PLAN, what: "the plan's text" },
    Var { name: TITLE, what: "the task's title" },
    Var { name: CODE, what: "the task's code" },
    Var { name: BRANCH, what: "the task's branch" },
];

/// The prompt of a card nobody wrote one for.
pub const DEFAULT: &str = "{{card.template}}\n\n{{card.story}}";

/// `words`, then the template and the story: what a card's instruction was before the
/// prompt was one text.
pub fn with_words(words: &str) -> String {
    match words.trim() {
        "" => DEFAULT.to_string(),
        words => format!("{words}\n\n{DEFAULT}"),
    }
}

/// The user's words of a prompt that ends as the default one does; else all of it.
pub fn own_words(text: &str) -> &str {
    let text = text.trim();
    match text.strip_suffix(DEFAULT) {
        Some(before) if before.is_empty() || before.ends_with('\n') => before.trim_end(),
        _ => text,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    Known(&'static str),
    /// `{{card.` and a name there is none of. It can't be saved.
    Wrong { guess: Option<&'static str> },
    /// `{{card.` without its `}}`. It can't be saved either.
    Open,
    /// Not ours, but close to one of ours: sent as it is, and the user is told.
    Near { guess: &'static str },
}

/// A `{{…}}` in a line, from character `start` to `end`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub start: usize,
    pub end: usize,
    pub kind: TokenKind,
}

/// The `{{…}}` in one line that are ours, or look it. Others (code) and `\{{` are text.
pub fn tokens(line: &str) -> Vec<Token> {
    let c: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 1 < c.len() {
        if c[i] != '{' || c[i + 1] != '{' {
            i += 1;
            continue;
        }
        if i > 0 && c[i - 1] == '\\' {
            i += 2;
            continue;
        }
        let stop = c[i + 2..].iter().position(|x| matches!(x, '{' | '}')).map_or(c.len(), |p| i + 2 + p);
        let inner: String = c[i + 2..stop].iter().collect();
        let name = inner.trim();
        if stop + 1 < c.len() && c[stop] == '}' && c[stop + 1] == '}' {
            if let Some(kind) = kind_of(name) {
                out.push(Token { start: i, end: stop + 2, kind });
            }
            i = stop + 2;
        } else if name.starts_with("card.") {
            let from = i + 2 + inner.chars().take_while(|x| x.is_whitespace()).count();
            let end = from + c[from..stop].iter().take_while(|x| !x.is_whitespace()).count();
            out.push(Token { start: i, end, kind: TokenKind::Open });
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

fn kind_of(name: &str) -> Option<TokenKind> {
    if let Some(v) = VARS.iter().find(|v| v.name == name) {
        return Some(TokenKind::Known(v.name));
    }
    let near = |most: usize| VARS.iter().map(|v| (distance(name, v.name), v.name)).filter(|(d, _)| *d <= most).min().map(|(_, n)| n);
    if name.starts_with("card.") {
        return Some(TokenKind::Wrong { guess: near(3) });
    }
    let short = [STORY, TEMPLATE].into_iter().find(|v| v.strip_prefix("card.") == Some(name));
    short.or_else(|| near(2)).map(|guess| TokenKind::Near { guess })
}

/// How many letters differ (Levenshtein).
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.chars().enumerate() {
        let mut before = row[0];
        row[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let here = (before + usize::from(x != *y)).min(row[j] + 1).min(row[j + 1] + 1);
            before = std::mem::replace(&mut row[j + 1], here);
        }
    }
    row[b.len()]
}

/// Whether the text names the variable.
pub fn uses(text: &str, name: &str) -> bool {
    text.lines().flat_map(tokens).any(|t| matches!(t.kind, TokenKind::Known(n) if n == name))
}

fn shown(line: &str, t: &Token) -> String {
    line.chars().skip(t.start).take(t.end - t.start).collect()
}

/// Why the text can't be saved, the first reason. `in_template`: it is a template's.
pub fn problem(text: &str, in_template: bool) -> Option<String> {
    for line in text.lines() {
        for t in tokens(line) {
            let it = shown(line, &t);
            match t.kind {
                TokenKind::Wrong { guess: Some(g) } => return Some(format!("there is no {it}: did you mean {{{{{g}}}}}? (\\{{{{ sends it as text)")),
                TokenKind::Wrong { guess: None } => return Some(format!("there is no {it}: type {{{{ to see what there is (\\{{{{ sends it as text)")),
                TokenKind::Open => return Some(format!("{it} has no }}}}")),
                TokenKind::Known(TEMPLATE) if in_template => return Some("a template can't hold {{card.template}}".into()),
                _ => {}
            }
        }
    }
    None
}

/// A `{{…}}` that is sent as it is, though it is close to one of ours: it, and ours.
pub fn near(text: &str) -> Option<(String, &'static str)> {
    text.lines().find_map(|line| {
        tokens(line).into_iter().find_map(|t| match t.kind {
            TokenKind::Near { guess } => Some((shown(line, &t), guess)),
            _ => None,
        })
    })
}

/// The text with its variables filled in, as the parts it falls into: a variable alone on
/// its line is a part of its own (or several, or none when it is empty), as is the text
/// between. `value` gets the name and whether it is alone. What it gives isn't looked at
/// again, so a story with `{{…}}` in it stays as it is.
pub fn fill(text: &str, value: &mut dyn FnMut(&'static str, bool) -> Vec<String>) -> Vec<String> {
    fn flush(run: &mut String, out: &mut Vec<String>) {
        let part = run.trim();
        if !part.is_empty() {
            out.push(part.to_string());
        }
        run.clear();
    }
    let (mut out, mut run) = (Vec::new(), String::new());
    for line in text.lines() {
        let chars: Vec<char> = line.chars().collect();
        let known: Vec<(usize, usize, &'static str)> = tokens(line)
            .into_iter()
            .filter_map(|t| match t.kind {
                TokenKind::Known(name) => Some((t.start, t.end, name)),
                _ => None,
            })
            .collect();
        if let [(start, end, name)] = known[..] {
            if chars[..start].iter().chain(&chars[end..]).all(|c| c.is_whitespace()) {
                flush(&mut run, &mut out);
                out.extend(value(name, true).into_iter().filter(|p| !p.trim().is_empty()));
                continue;
            }
        }
        let text = |a: usize, b: usize| chars[a..b].iter().collect::<String>().replace("\\{{", "{{");
        let mut at = 0;
        for (start, end, name) in known {
            run.push_str(&text(at, start));
            run.push_str(&value(name, false).join("\n\n"));
            at = end;
        }
        run.push_str(&text(at, chars.len()));
        run.push('\n');
    }
    flush(&mut run, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_ours_from_code_and_from_typos() {
        let kinds = |l: &str| tokens(l).into_iter().map(|t| t.kind).collect::<Vec<_>>();
        assert_eq!(kinds("a {{card.story}} {{ card.plan }}"), [TokenKind::Known(STORY), TokenKind::Known(PLAN)]);
        assert_eq!(kinds("{{card.stroy}}"), [TokenKind::Wrong { guess: Some(STORY) }]);
        assert_eq!(kinds("{{card.assignee}}"), [TokenKind::Wrong { guess: None }]);
        assert_eq!(kinds("{{crad.story}} {{story}}"), [TokenKind::Near { guess: STORY }, TokenKind::Near { guess: STORY }]);
        assert_eq!(kinds("{{ user.name }} {{ t('x') }} \\{{card.foo}} {{ {}"), []);
        assert_eq!(tokens("é {{card.st and"), [Token { start: 2, end: 11, kind: TokenKind::Open }]);
        assert_eq!(kinds("{{{card.story}}}"), [TokenKind::Known(STORY)]);
    }

    #[test]
    fn says_why_a_prompt_cant_be_saved() {
        assert_eq!(problem(DEFAULT, false), None);
        assert!(problem("x\n{{card.stroy}}", false).unwrap().contains("did you mean {{card.story}}?"));
        assert!(problem("{{card.story", false).unwrap().contains("has no }}"));
        assert!(problem("{{card.template}}", true).is_some() && problem("{{card.title}}", true).is_none());
        assert_eq!(near("see {{story}}"), Some(("{{story}}".into(), STORY)));
    }

    #[test]
    fn fills_in_any_order() {
        let mut value = |name: &'static str, alone: bool| match (name, alone) {
            (STORY, true) => vec!["## Story\n\nHas {{card.title}} in it.".to_string()],
            (STORY, false) => vec!["Has it.".to_string()],
            (TITLE, _) => vec!["Login".to_string()],
            _ => vec![],
        };
        let parts = fill("First {{card.title}}: \\{{card.x}} {{ vue }}\n\n{{card.story}}\n{{card.template}}\nLast.\n", &mut value);
        assert_eq!(parts, ["First Login: {{card.x}} {{ vue }}", "## Story\n\nHas {{card.title}} in it.", "Last."]);
        assert_eq!(fill("Do: {{card.story}}", &mut value), ["Do: Has it."]);
    }

    #[test]
    fn an_old_instruction_comes_before_the_template_and_story() {
        let text = with_words(" Keep the API. ");
        assert_eq!(text, "Keep the API.\n\n{{card.template}}\n\n{{card.story}}");
        assert_eq!(own_words(&text), "Keep the API.");
        assert_eq!((own_words(DEFAULT), own_words("{{card.story}}\nx")), ("", "{{card.story}}\nx"));
        assert_eq!(own_words("Do {{card.template}}\n\n{{card.story}}"), "Do {{card.template}}\n\n{{card.story}}");
    }
}

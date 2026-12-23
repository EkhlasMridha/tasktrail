//! Task branch names (PLAN.md, Step 4): built from and read with the project's branch
//! pattern, `{prefix}/{env}@{feature}` by default.
//!
//! - `{prefix}` is free text (`feature`, `fix`, `hotfix/x`); a trailing `/` is dropped.
//! - `{env}` picks the env file and the local domain; it never holds `/` or `@`.
//! - `{feature}` is the task's short name.

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BranchParts {
    pub prefix: String,
    pub env: Option<String>,
    pub feature: String,
}

/// Builds a branch name. Without an environment, `{env}` and the separator after it are
/// left out (`feature/login-page`).
pub fn build(pattern: &str, parts: &BranchParts) -> String {
    let prefix = parts.prefix.trim().trim_end_matches('/');
    let feature = parts.feature.trim();
    let pattern = match &parts.env {
        Some(_) => pattern.to_string(),
        None => drop_env(pattern),
    };
    let mut out = pattern
        .replace("{prefix}", prefix)
        .replace("{env}", parts.env.as_deref().unwrap_or(""))
        .replace("{feature}", feature);
    if prefix.is_empty() {
        out = out.trim_start_matches('/').to_string();
    }
    out
}

/// `{prefix}/{env}@{feature}` → `{prefix}/{feature}`.
fn drop_env(pattern: &str) -> String {
    match pattern.find("{env}") {
        Some(i) => {
            let after = &pattern[i + 5..];
            // Drop the separator that follows {env} (anything up to the next placeholder).
            let next = after.find('{').unwrap_or(after.len());
            format!("{}{}", &pattern[..i], &after[next..])
        }
        None => pattern.to_string(),
    }
}

/// Reads a branch name with the pattern. `None` when it doesn't follow it.
pub fn parse(pattern: &str, branch: &str) -> Option<BranchParts> {
    let tokens = tokenize(pattern);
    let mut parts = BranchParts::default();
    if matches(&tokens, branch, &mut parts) {
        Some(parts)
    } else {
        None
    }
}

/// The environment of a branch, if its name has one.
pub fn env_of(pattern: &str, branch: &str) -> Option<String> {
    parse(pattern, branch).and_then(|p| p.env)
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Lit(String),
    Prefix,
    Env,
    Feature,
}

fn tokenize(pattern: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut rest = pattern;
    while !rest.is_empty() {
        let next = ["{prefix}", "{env}", "{feature}"]
            .iter()
            .filter_map(|p| rest.find(p).map(|i| (i, *p)))
            .min_by_key(|(i, _)| *i);
        match next {
            Some((i, p)) => {
                if i > 0 {
                    out.push(Token::Lit(rest[..i].to_string()));
                }
                out.push(match p {
                    "{prefix}" => Token::Prefix,
                    "{env}" => Token::Env,
                    _ => Token::Feature,
                });
                rest = &rest[i + p.len()..];
            }
            None => {
                out.push(Token::Lit(rest.to_string()));
                rest = "";
            }
        }
    }
    out
}

/// Backtracking match; `{env}` can't hold `/` or `@`, nothing can be empty.
fn matches(tokens: &[Token], s: &str, parts: &mut BranchParts) -> bool {
    let Some((first, rest)) = tokens.split_first() else { return s.is_empty() };
    match first {
        Token::Lit(l) => s.strip_prefix(l.as_str()).is_some_and(|s| matches(rest, s, parts)),
        var => {
            // Try the longest piece first for the prefix (it may hold `/`), shortest for others.
            let ends: Vec<usize> = s.char_indices().map(|(i, c)| i + c.len_utf8()).collect();
            let order: Box<dyn Iterator<Item = &usize>> =
                if *var == Token::Prefix { Box::new(ends.iter().rev()) } else { Box::new(ends.iter()) };
            for &end in order {
                let piece = &s[..end];
                if *var == Token::Env && piece.contains(['/', '@']) {
                    break; // longer pieces only get worse
                }
                let mut trial = parts.clone();
                match var {
                    Token::Prefix => trial.prefix = piece.to_string(),
                    Token::Env => trial.env = Some(piece.to_string()),
                    _ => trial.feature = piece.to_string(),
                }
                if matches(rest, &s[end..], &mut trial) {
                    *parts = trial;
                    return true;
                }
            }
            false
        }
    }
}

/// A feature name from free text: lower case, words joined with `-`, only characters
/// branch names take everywhere.
pub fn feature_from(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_matches(['-', '.']).to_string();
    // Keep it short: whole words up to 40 characters.
    if out.len() <= 40 {
        return out;
    }
    let mut short = String::new();
    for word in out.split('-') {
        if short.len() + word.len() + 1 > 40 {
            break;
        }
        if !short.is_empty() {
            short.push('-');
        }
        short.push_str(word);
    }
    if short.is_empty() {
        out[..40].to_string()
    } else {
        short
    }
}

/// Why a name can't be a branch (the common cases of `git check-ref-format`).
pub fn branch_problem(name: &str) -> Option<String> {
    let bad = name.is_empty()
        || name.starts_with(['-', '/', '.'])
        || name.ends_with(['/', '.'])
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.contains("/.")
        || name.chars().any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c));
    bad.then(|| format!("'{name}' can't be a git branch name"))
}

/// The environments a repo offers: `{env}` in the env file pattern, from the files in the
/// primary checkout (`.env.local.stylent` → `stylent`).
pub fn environments(env_file_pattern: &str, file_names: &[String]) -> Vec<String> {
    let Some((before, after)) = env_file_pattern.split_once("{env}") else { return vec![] };
    let mut out: Vec<String> = file_names
        .iter()
        .filter_map(|f| f.strip_prefix(before)?.strip_suffix(after))
        .filter(|e| !e.is_empty() && !e.contains(['/', '\\', '@']) && !matches!(*e, "example" | "sample" | "template"))
        .map(String::from)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// The environments found from the env files, then the ones named in the settings: a named
/// one never becomes the default in place of a found one.
pub fn with_named(mut found: Vec<String>, named: &[String]) -> Vec<String> {
    for n in named {
        if !found.contains(n) {
            found.push(n.clone());
        }
    }
    found
}

/// A name that can be an environment: it goes into branch names, file names and domains.
pub fn is_env_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        && !name.starts_with(['.', '-'])
        && !name.ends_with('.')
        && !name.contains("..")
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "{prefix}/{env}@{feature}";

    #[test]
    fn builds_and_reads_branch_names() {
        let parts = BranchParts { prefix: "feature/".into(), env: Some("stylent".into()), feature: "grn-filter".into() };
        assert_eq!(build(P, &parts), "feature/stylent@grn-filter");
        assert_eq!(parse(P, "feature/stylent@grn-filter"), Some(BranchParts { prefix: "feature".into(), ..parts }));
        // The prefix may hold `/`; the environment is the text after the last `/`.
        let p = parse(P, "hotfix/x/dev@login-crash").unwrap();
        assert_eq!((p.prefix.as_str(), p.env.as_deref(), p.feature.as_str()), ("hotfix/x", Some("dev"), "login-crash"));
        assert_eq!(env_of(P, "financfy-dev"), None);
        assert_eq!(env_of(P, "feature/a@b@c").as_deref(), Some("a"));
        let none = BranchParts { prefix: "fix".into(), env: None, feature: "x".into() };
        assert_eq!(build(P, &none), "fix/x");
        assert_eq!(build("{env}-{feature}", &BranchParts { env: Some("qa".into()), feature: "y".into(), ..Default::default() }), "qa-y");
    }

    #[test]
    fn feature_names_and_checks() {
        assert_eq!(feature_from("Fix: Login page (v2)!"), "fix-login-page-v2");
        assert_eq!(feature_from("a very long title that keeps going and going on and on"), "a-very-long-title-that-keeps-going-and");
        assert!(branch_problem("feature/x y").is_some());
        assert!(branch_problem("feature/dev@ok-name").is_none());
        let files = [".env", ".env.local", ".env.local.dev", ".env.local.stylent", ".env.local.example"].map(String::from);
        assert_eq!(environments(".env.local.{env}", &files), ["dev", "stylent"]);
        let named = ["staging", "dev", "alpha", "staging"].map(String::from);
        assert_eq!(with_named(environments(".env.local.{env}", &files), &named), ["dev", "stylent", "staging", "alpha"]);
    }
}

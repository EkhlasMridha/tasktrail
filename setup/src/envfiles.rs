//! Env files in a task worktree (PLAN.md, Step 4, `builtin` provider): copied from the
//! primary checkout, then rewritten so URLs point at the task's ports and domain.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;

/// `*` matches any text (including none); everything else must match exactly.
pub fn glob(pattern: &str, text: &str) -> bool {
    fn go(p: &[u8], t: &[u8]) -> bool {
        match p.split_first() {
            None => t.is_empty(),
            Some((b'*', rest)) => (0..=t.len()).any(|i| go(rest, &t[i..])),
            Some((c, rest)) => t.first().is_some_and(|x| x.eq_ignore_ascii_case(c)) && go(rest, &t[1..]),
        }
    }
    go(pattern.as_bytes(), text.as_bytes())
}

/// Top-level files of `dir` whose names match one of the patterns.
pub fn matching_files(dir: &Path, patterns: &[String]) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else { return vec![] };
    let mut out: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter(|n| patterns.iter().any(|p| glob(p, n)))
        .collect();
    out.sort();
    out
}

/// Copies env files the worktree doesn't have yet; returns the names copied.
pub fn copy_missing(primary: &Path, worktree: &Path, patterns: &[String]) -> Result<Vec<String>> {
    let mut copied = Vec::new();
    for name in matching_files(primary, patterns) {
        let to = worktree.join(&name);
        if !to.exists() {
            std::fs::copy(primary.join(&name), &to)?;
            copied.push(name);
        }
    }
    Ok(copied)
}

/// What to change in env values.
#[derive(Debug, Clone, Default)]
pub struct Rewrite {
    /// Env key → the port its URL should use.
    pub ports: BTreeMap<String, u32>,
    /// Hosts that mean "this machine" (`localhost`, `*.fin*dev.com`).
    pub local_hosts: Vec<String>,
    /// Hosts matching a pattern with `*` move to this domain (keeping a subdomain).
    pub domain: Option<String>,
    /// A plain `PORT=` key gets this.
    pub port: Option<u32>,
    /// Env key → the host its local URL should have (the project's own URL keys get the
    /// project's subdomain on the environment's domain).
    pub hosts: BTreeMap<String, String>,
}

/// Rewrites env file text; returns the new text when something changed.
pub fn rewrite(text: &str, r: &Rewrite) -> Option<String> {
    let mut changed = false;
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        let (body, end) = match line.strip_suffix("\r\n") {
            Some(b) => (b, "\r\n"),
            None => match line.strip_suffix('\n') {
                Some(b) => (b, "\n"),
                None => (line, ""),
            },
        };
        let new = rewrite_line(body, r);
        if let Some(n) = &new {
            changed = true;
            out.push_str(n);
        } else {
            out.push_str(body);
        }
        out.push_str(end);
    }
    changed.then_some(out)
}

fn rewrite_line(line: &str, r: &Rewrite) -> Option<String> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') {
        return None;
    }
    let (lead, rest) = line.split_at(line.len() - trimmed.len());
    let (export, rest) = match rest.strip_prefix("export ") {
        Some(r) => ("export ", r),
        None => ("", rest),
    };
    let (key, value) = rest.split_once('=')?;
    let key_name = key.trim();
    let (quote, inner) = match value.trim() {
        v if v.len() >= 2 && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) => {
            (&v[..1], &v[1..v.len() - 1])
        }
        v => ("", v),
    };
    let mut new = inner.to_string();
    if key_name == "PORT" {
        if let Some(p) = r.port {
            if inner.parse::<u32>().is_ok() {
                new = p.to_string();
            }
        }
    } else {
        if let Some(domain) = &r.domain {
            if let Some(n) = set_domain(&new, &r.local_hosts, domain) {
                new = n;
            }
        }
        if let Some(host) = r.hosts.get(key_name) {
            if let Some(n) = set_host(&new, &r.local_hosts, host) {
                new = n;
            }
        }
        if let Some(port) = r.ports.get(key_name) {
            if let Some(n) = set_port(&new, &r.local_hosts, *port) {
                new = n;
            }
        }
    }
    (new != inner).then(|| format!("{lead}{export}{key}={quote}{new}{quote}"))
}

/// Splits `scheme://host[:port]rest`.
fn split_url(url: &str) -> Option<(&str, &str, Option<&str>, &str)> {
    let (scheme, after) = url.split_once("://")?;
    let end = after.find(['/', '?', '#']).unwrap_or(after.len());
    let (authority, rest) = after.split_at(end);
    if authority.contains('@') || authority.is_empty() {
        return None;
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
        _ => (authority, None),
    };
    Some((scheme, host, port, rest))
}

fn is_local(host: &str, local_hosts: &[String]) -> bool {
    local_hosts.iter().any(|p| host_matches(p, host).is_some())
}

/// Matches a host pattern; returns the subdomain a leading `*.` took (`""` if none).
fn host_matches<'a>(pattern: &str, host: &'a str) -> Option<&'a str> {
    if let Some(rest) = pattern.strip_prefix("*.") {
        if glob(rest, host) {
            return Some("");
        }
        // Subdomains: `a.b.<rest>`.
        let mut i = 0;
        while let Some(dot) = host[i..].find('.') {
            let cut = i + dot + 1;
            if glob(rest, &host[cut..]) {
                return Some(&host[..cut]);
            }
            i = cut;
        }
        return None;
    }
    glob(pattern, host).then_some("")
}

/// A local URL with another host, its port kept; `None` if the value isn't one.
pub fn set_host(url: &str, local_hosts: &[String], new_host: &str) -> Option<String> {
    let (scheme, host, port, rest) = split_url(url)?;
    if !is_local(host, local_hosts) {
        return None;
    }
    let port = port.map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{scheme}://{new_host}{port}{rest}"))
}

/// The subdomain the first of `keys` found in `files` (in that order, in `dir`) has on a
/// local wildcard host: `invoice` for `http://invoice.finstylentdev.com:3000` when
/// `*.fin*dev.com` is a local host.
pub fn subdomain_of(dir: &Path, files: &[String], keys: &[String], local_hosts: &[String]) -> Option<String> {
    for name in files {
        let Ok(text) = std::fs::read_to_string(dir.join(name)) else { continue };
        for key in keys {
            let value = text.lines().find_map(|l| {
                let l = l.trim_start();
                let l = l.strip_prefix("export ").unwrap_or(l);
                let (k, v) = l.split_once('=')?;
                (k.trim() == key).then(|| v.trim().trim_matches(|c| c == '"' || c == '\'').to_string())
            });
            let Some(value) = value else { continue };
            let Some((_, host, _, _)) = split_url(&value) else { continue };
            let sub = local_hosts.iter().filter(|p| p.contains('*')).find_map(|p| host_matches(p, host));
            if let Some(sub) = sub.map(|s| s.trim_end_matches('.')).filter(|s| !s.is_empty()) {
                return Some(sub.to_string());
            }
        }
    }
    None
}

/// A local URL with another port; `None` if the value isn't one.
pub fn set_port(url: &str, local_hosts: &[String], port: u32) -> Option<String> {
    let (scheme, host, _, rest) = split_url(url)?;
    if !is_local(host, local_hosts) {
        return None;
    }
    Some(format!("{scheme}://{host}:{port}{rest}"))
}

/// A URL on a wildcard local host (`*.fin*dev.com`) moved to `domain`.
pub fn set_domain(url: &str, local_hosts: &[String], domain: &str) -> Option<String> {
    let (scheme, host, port, rest) = split_url(url)?;
    let sub = local_hosts.iter().filter(|p| p.contains('*')).find_map(|p| host_matches(p, host))?;
    let port = port.map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{scheme}://{sub}{domain}{port}{rest}"))
}

/// What is wrong with env keys that should hold a local URL on a given port: a key no env
/// file in `dir` sets, or a value that is not a local URL on that port (after a rewrite,
/// that means it isn't a local URL at all, so it was left alone).
pub fn check_ports(dir: &Path, patterns: &[String], local_hosts: &[String], expected: &BTreeMap<String, u32>) -> Vec<String> {
    let mut seen: BTreeMap<String, bool> = expected.keys().map(|k| (k.clone(), false)).collect();
    let mut problems = Vec::new();
    for name in matching_files(dir, patterns) {
        let Ok(text) = std::fs::read_to_string(dir.join(&name)) else { continue };
        for line in text.lines() {
            let line = line.trim_start();
            if line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let Some((key, value)) = line.split_once('=') else { continue };
            let key = key.trim();
            let Some(port) = expected.get(key) else { continue };
            seen.insert(key.to_string(), true);
            let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
            let ok = split_url(value).is_some_and(|(_, host, p, _)| is_local(host, local_hosts) && p.and_then(|p| p.parse::<u32>().ok()) == Some(*port));
            if !ok {
                problems.push(format!("{key} in {name} is {value}, not a local URL on port {port}"));
            }
        }
    }
    for (key, found) in seen {
        if !found {
            problems.push(format!("{key} isn't set in any env file of {}", dir.display()));
        }
    }
    problems
}

/// Applies a rewrite to every env file in `dir` that matches the patterns; returns the
/// names changed.
pub fn rewrite_dir(dir: &Path, patterns: &[String], r: &Rewrite) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    for name in matching_files(dir, patterns) {
        let path = dir.join(&name);
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        if let Some(new) = rewrite(&text, r) {
            std::fs::write(&path, new)?;
            changed.push(name);
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hosts() -> Vec<String> {
        ["localhost", "127.0.0.1", "*.fin*dev.com"].map(String::from).to_vec()
    }

    #[test]
    fn urls_get_ports_and_domains() {
        let r = Rewrite {
            ports: [("BASE_URL".to_string(), 20221), ("API_URL".to_string(), 20222)].into(),
            local_hosts: hosts(),
            domain: Some("finstylentdev.com".into()),
            port: Some(20221),
            ..Default::default()
        };
        let text = "# comment BASE_URL=http://localhost:3000\r\nBASE_URL=\"http://localhost:3000/app\"\r\n\
                    export API_URL=http://127.0.0.1:4000\r\nAUTH_URL=http://tenant.financfydev.com:3000/login\r\n\
                    REMOTE=https://api.example.com\r\nPORT=3000\r\nAPI_URL_EXTRA=http://localhost:9";
        let out = rewrite(text, &r).unwrap();
        assert_eq!(
            out,
            "# comment BASE_URL=http://localhost:3000\r\nBASE_URL=\"http://localhost:20221/app\"\r\n\
             export API_URL=http://127.0.0.1:20222\r\nAUTH_URL=http://tenant.finstylentdev.com:3000/login\r\n\
             REMOTE=https://api.example.com\r\nPORT=20221\r\nAPI_URL_EXTRA=http://localhost:9"
        );
        assert_eq!(rewrite(&out, &r), None, "a second run changes nothing");
        assert_eq!(set_domain("http://financfydev.com", &hosts(), "finqadev.com").as_deref(), Some("http://finqadev.com"));
        assert!(glob(".env.local.*", ".env.local.dev") && glob(".env*", ".env") && !glob(".env.local.*", ".env"));
    }

    #[test]
    fn the_projects_own_urls_get_its_subdomain() {
        let r = Rewrite {
            local_hosts: hosts(),
            domain: Some("finstylentdev.com".into()),
            hosts: [("BASE_URL".to_string(), "invoice.finstylentdev.com".to_string())].into(),
            ports: [("BASE_URL".to_string(), 21970)].into(),
            ..Default::default()
        };
        let out = rewrite("BASE_URL=http://localhost:3000/a\nOTHER=http://pos.financfydev.com:3001\n", &r).unwrap();
        assert_eq!(out, "BASE_URL=http://invoice.finstylentdev.com:21970/a\nOTHER=http://pos.finstylentdev.com:3001\n");
        assert_eq!(rewrite(&out, &r), None);

        let dir = std::env::temp_dir().join(format!("tt-subdomain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".env.local"), "BASE_URL=\"http://invoice.financfydev.com:3000\"\n").unwrap();
        std::fs::write(dir.join(".env.local.stylent"), "BASE_URL=http://localhost:3000\n").unwrap();
        let files = [".env.local.stylent".to_string(), ".env.local".to_string()];
        assert_eq!(subdomain_of(&dir, &files, &["BASE_URL".into()], &hosts()).as_deref(), Some("invoice"), "localhost has none: the next file's");
        assert_eq!(subdomain_of(&dir, &files, &["NOPE".into()], &hosts()), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn linked_keys_are_checked_against_their_port() {
        let dir = std::env::temp_dir().join(format!("tt-envcheck-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".env.local"), "A=http://localhost:20001/x\nB=\"https://api.example.com\"\nC=http://localhost:9\n# D=http://localhost:20002\n").unwrap();
        let want: BTreeMap<String, u32> = [("A", 20001), ("B", 20002), ("C", 20003), ("D", 20004)].map(|(k, p)| (k.to_string(), p)).into();
        let problems = check_ports(&dir, &[".env*".into()], &hosts(), &want);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems.iter().any(|p| p.starts_with("B in .env.local is https://api.example.com")), "{problems:?}");
        assert!(problems.iter().any(|p| p.starts_with("C in .env.local") && p.contains("20003")), "{problems:?}");
        assert!(problems.iter().any(|p| p.starts_with("D isn't set")), "a commented key is not set: {problems:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

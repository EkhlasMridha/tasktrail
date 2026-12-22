//! Where a task's app runs, as every agent and window is told it (PLAN-29, 29.10). The
//! live checks (the hosts file, whether the port answers) are in `setup`'s
//! `dev::task_urls`; this is the data and how it is said.

use serde::{Deserialize, Serialize};

/// The task's own address and its linked projects'.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TaskUrls {
    /// The address to open: the subdomain when the hosts file has it, else localhost.
    pub url: String,
    /// The same on localhost.
    pub local: String,
    /// The subdomain, when the hosts file has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub port: u32,
    /// The dev server answers on the port now.
    pub running: bool,
    /// Something answers there that TaskTrail didn't start for this task.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub foreign: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub linked: Vec<LinkedUrl>,
}

/// A linked project's address for the same task.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LinkedUrl {
    pub project: String,
    pub url: String,
    pub local: String,
    pub port: u32,
    pub running: bool,
    /// The group's mother, which runs with this project: "open the app here".
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mother: bool,
}

impl TaskUrls {
    /// The mother's entry, when this project is a child that runs with it.
    pub fn mother(&self) -> Option<&LinkedUrl> {
        self.linked.iter().find(|l| l.mother)
    }

    /// The address to open the app at: the mother's for a child project, else its own.
    pub fn open_url(&self) -> &str {
        self.mother().map_or(&self.url, |m| &m.url)
    }

    /// The env every agent session gets: `TASKTRAIL_URL`, `TASKTRAIL_LOCAL_URL`,
    /// `TASKTRAIL_HOST`, `TASKTRAIL_PORT`, and `TASKTRAIL_URL_<PROJECT>` for each linked
    /// project. Not `PORT`: an agent's own server on it would clash with TaskTrail's.
    pub fn env(&self) -> Vec<(String, String)> {
        let mut env = vec![
            ("TASKTRAIL_URL".to_string(), self.url.clone()),
            ("TASKTRAIL_LOCAL_URL".to_string(), self.local.clone()),
            ("TASKTRAIL_PORT".to_string(), self.port.to_string()),
        ];
        if let Some(h) = &self.host {
            env.push(("TASKTRAIL_HOST".to_string(), h.clone()));
        }
        for l in &self.linked {
            env.push((format!("TASKTRAIL_URL_{}", env_name(&l.project)), l.url.clone()));
        }
        env
    }

    /// The address lines and whether they run, for people: `task show`, `dev url`.
    pub fn lines(&self) -> Vec<String> {
        let state = |r: bool| if r { "running" } else { "not running" };
        let mut out = vec![];
        if let Some(m) = self.mother() {
            out.push(format!("App: {} · {} (the {} project, which runs with this one)", m.url, state(m.running), m.project));
            out.push(format!("This project's server: {} · {}", self.url, state(self.running)));
        } else {
            out.push(format!("App: {} · {}", self.url, state(self.running)));
        }
        if self.local != self.url {
            out.push(format!("Also: {}", self.local));
        }
        for l in self.linked.iter().filter(|l| !l.mother) {
            out.push(format!("Linked: {} at {} · {}", l.project, l.url, state(l.running)));
        }
        out
    }

    /// `host:port` pairs an agent may fetch even with the web off: its own and its linked
    /// projects', by subdomain and by localhost.
    pub fn own_hosts(&self) -> Vec<String> {
        let mut out = vec![];
        let mut add = |port: u32, url: &str| {
            for h in [host_of(url), Some("localhost".to_string()), Some("127.0.0.1".to_string())].into_iter().flatten() {
                let pair = format!("{h}:{port}");
                if !out.contains(&pair) {
                    out.push(pair);
                }
            }
        };
        add(self.port, &self.url);
        for l in &self.linked {
            add(l.port, &l.url);
        }
        out
    }
}

/// The one line every agent's first prompt carries about the app. `urls`: `None` when the
/// task has no address, with `why`. `may_start`: the agent may run `tasktrail dev start`.
pub fn prompt_line(urls: Option<&TaskUrls>, why: &str, may_start: bool, exe: &str) -> String {
    let Some(u) = urls else {
        return format!("This task has no dev server address ({why}).");
    };
    let also = if u.local != u.url { format!(" (also {})", u.local) } else { String::new() };
    let mut line = match u.mother() {
        Some(m) => format!(
            "This task's app runs at {} ({} runs with this project); this project's own server is {}{also}.",
            m.url, m.project, u.url
        ),
        None => format!("This task's app runs at {}{also}.", u.url),
    };
    let linked: Vec<String> = u.linked.iter().filter(|l| !l.mother).map(|l| format!("{} at {}", l.project, l.url)).collect();
    if !linked.is_empty() {
        line.push_str(&format!(" Linked: {}.", linked.join(", ")));
    }
    let running = u.mother().map_or(u.running, |m| m.running);
    if running && u.foreign {
        line.push_str(" Something answers there, but TaskTrail didn't start it for this task: make sure it serves this worktree's code before you trust what you see.");
    } else if running {
        line.push_str(" The dev server is running now.");
    } else if may_start {
        line.push_str(&format!(" The dev server is not running now: ask the user to press r, or run `{exe} dev start`."));
    } else {
        line.push_str(" The dev server is not running now: ask the user to press r to start it.");
    }
    line.push_str(&format!(" If the address may have changed, run `{exe} dev url`."));
    line
}

/// A project's name as an env var part: capitals, other characters as `_`.
pub fn env_name(project: &str) -> String {
    project.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect()
}

/// `host` of `http://host:port/...`.
pub fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let hostport = rest.split(['/', '?', '#']).next()?;
    let host = match hostport.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => h,
        _ => hostport,
    };
    (!host.is_empty()).then(|| host.trim_start_matches('[').trim_end_matches(']').to_lowercase())
}

/// `host:port` of a URL (port 80/443 by scheme when it names none).
pub fn host_port(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let hostport = rest.split(['/', '?', '#']).next()?.rsplit('@').next()?;
    let host = host_of(url)?;
    let port = match hostport.rsplit_once(':') {
        Some((_, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => p.to_string(),
        _ if scheme.eq_ignore_ascii_case("https") => "443".into(),
        _ => "80".into(),
    };
    Some(format!("{host}:{port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls() -> TaskUrls {
        TaskUrls {
            url: "http://invoice.finstylentdev.com:20221".into(),
            local: "http://localhost:20221".into(),
            host: Some("invoice.finstylentdev.com".into()),
            port: 20221,
            running: false,
            foreign: false,
            linked: vec![LinkedUrl { project: "shop-api".into(), url: "http://localhost:20222".into(), local: "http://localhost:20222".into(), port: 20222, running: true, mother: false }],
        }
    }

    #[test]
    fn the_prompt_line_says_where_and_whether_it_runs() {
        let l = prompt_line(Some(&urls()), "", true, "tasktrail");
        assert_eq!(
            l,
            "This task's app runs at http://invoice.finstylentdev.com:20221 (also http://localhost:20221). Linked: shop-api at \
             http://localhost:20222. The dev server is not running now: ask the user to press r, or run `tasktrail dev start`. \
             If the address may have changed, run `tasktrail dev url`."
        );
        let foreign = prompt_line(Some(&TaskUrls { running: true, foreign: true, ..urls() }), "", true, "tasktrail");
        assert!(foreign.contains("TaskTrail didn't start it") && !foreign.contains("is running now"), "{foreign}");
        assert!(!prompt_line(Some(&urls()), "", false, "tasktrail").contains("dev start"), "the Planner may not start it");
        assert_eq!(prompt_line(None, "ports are off for this project", true, "t"), "This task has no dev server address (ports are off for this project).");
    }

    #[test]
    fn a_child_opens_at_its_mother() {
        let mut u = urls();
        u.linked[0].mother = true;
        assert_eq!(u.open_url(), "http://localhost:20222");
        let l = prompt_line(Some(&u), "", true, "tasktrail");
        assert!(l.starts_with("This task's app runs at http://localhost:20222 (shop-api runs with this project); this project's own server is http://invoice"), "{l}");
        assert!(l.contains("is running now") && !l.contains("Linked:"), "{l}");
        assert_eq!(u.lines()[0], "App: http://localhost:20222 · running (the shop-api project, which runs with this one)");
    }

    #[test]
    fn the_env_has_no_port_var() {
        let env = urls().env();
        let names: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["TASKTRAIL_URL", "TASKTRAIL_LOCAL_URL", "TASKTRAIL_PORT", "TASKTRAIL_HOST", "TASKTRAIL_URL_SHOP_API"]);
        assert!(!names.contains(&"PORT"));
    }

    #[test]
    fn own_hosts_and_url_parts() {
        let h = urls().own_hosts();
        assert!(h.contains(&"invoice.finstylentdev.com:20221".to_string()) && h.contains(&"127.0.0.1:20222".to_string()), "{h:?}");
        assert_eq!(host_port("http://Localhost:20221/api?x=1").as_deref(), Some("localhost:20221"));
        assert_eq!(host_port("https://example.com/a").as_deref(), Some("example.com:443"));
        assert_eq!(host_port("not a url"), None);
        assert_eq!(env_name("shop-api.v2"), "SHOP_API_V2");
    }
}

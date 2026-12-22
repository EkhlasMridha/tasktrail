//! Running a task's project (PLAN.md, Step 4, "How the project runs"): the dev command,
//! whether its port answers, stopping what listens on it, and opening it.

use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Result};
use tasktrail_core::model::Workspace;
use tasktrail_core::urls::{LinkedUrl, TaskUrls};
use tasktrail_core::proc;

use crate::workspace::Ctx;

/// The command that starts the dev server, with `{port}`, `{env}`, `{envfile}` filled in.
/// Picked from: a `when_file` entry whose file exists, the linked group's command for
/// this project (port appended), then the project's dev command.
pub fn command(ctx: &Ctx, ws: &Workspace) -> Result<String> {
    let s = &ctx.settings;
    let tree = Path::new(&ws.worktree);
    let primary = ctx.primary.display().to_string().replace('\\', "/");
    let group_cmd = ctx.groups.find(ctx.origin.as_deref(), &primary).and_then(|(g, p)| {
        let repo = ctx.groups.get(&g)?.repos.get(&p)?;
        repo.dev.as_ref().filter(|d| !d.trim().is_empty()).map(|d| format!("{} {{port}}", d.trim()))
    });
    let template = s
        .dev
        .when_file
        .iter()
        .find(|(file, _)| tree.join(file).exists())
        .map(|(_, c)| c.clone())
        .or(group_cmd)
        .or_else(|| s.dev.command.clone().filter(|c| !c.trim().is_empty()));
    let Some(template) = template else {
        bail!("no dev command: set one in the settings (s), for example \"npm run dev -- --port {{port}}\"");
    };
    let Some(port) = ws.port else { bail!("this task has no port (ports are off in the settings)") };
    Ok(template
        .replace("{port}", &port.to_string())
        .replace("{env}", ws.env.as_deref().unwrap_or(""))
        .replace("{envfile}", &env_file(ctx, ws)))
}

/// Variables the dev server gets from the environment's env file (`.env.local.stylent`),
/// as `wtk open` runs it through `with-env.js`: Next.js never overrides a variable that is
/// already set, so the file's values win over `.env.local` / `.env`. None when a
/// `when_file` command runs (such a launcher, like `scripts/dev.js`, loads the file
/// itself), when the branch has no environment, or when the worktree lacks its file.
pub fn env_vars(ctx: &Ctx, ws: &Workspace) -> Vec<(String, String)> {
    let s = &ctx.settings;
    let tree = Path::new(&ws.worktree);
    if s.dev.when_file.keys().any(|f| tree.join(f).exists()) {
        return vec![];
    }
    let Some(env) = &ws.env else { return vec![] };
    let name = s.env.file.replace("{env}", env);
    std::fs::read_to_string(tree.join(&name)).map(|t| parse_env(&t)).unwrap_or_default()
}

/// `KEY=value` lines as `with-env.js` reads them: `export ` allowed, quotes taken off
/// (`\n` in double quotes is a line break), a ` #` comment cut from an unquoted value.
pub fn parse_env(text: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let line = line.trim_start();
        let line = line.strip_prefix("export ").map(str::trim_start).unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)) {
            continue;
        }
        let value = value.trim();
        let quoted = value.len() >= 2 && ['"', '\'', '`'].iter().any(|q| value.starts_with(*q) && value.ends_with(*q));
        let value = if quoted {
            let inner = &value[1..value.len() - 1];
            if value.starts_with('"') { inner.replace("\\n", "\n") } else { inner.to_string() }
        } else {
            match value.find(|c: char| c.is_whitespace()).and_then(|i| value[i..].trim_start().starts_with('#').then_some(i)) {
                Some(i) => value[..i].to_string(),
                None => value.to_string(),
            }
        };
        out.retain(|(k, _)| k != key);
        out.push((key.to_string(), value));
    }
    out
}

/// The env file the task uses: the environment's, else the fallback.
pub fn env_file(ctx: &Ctx, ws: &Workspace) -> String {
    let s = &ctx.settings.env;
    match &ws.env {
        Some(env) => {
            let name = s.file.replace("{env}", env);
            if Path::new(&ws.worktree).join(&name).exists() {
                name
            } else {
                s.fallback.clone()
            }
        }
        None => s.fallback.clone(),
    }
}

/// Something answers on the port (IPv4 or IPv6 loopback).
pub fn is_listening(port: u32) -> bool {
    let Ok(port) = u16::try_from(port) else { return false };
    ["127.0.0.1", "[::1]"].iter().any(|h| {
        format!("{h}:{port}")
            .parse::<SocketAddr>()
            .is_ok_and(|a| TcpStream::connect_timeout(&a, Duration::from_millis(150)).is_ok())
    })
}

/// Processes listening on the port (`netstat -ano`).
pub fn pids_on_port(port: u32) -> Vec<u32> {
    let Ok(out) = proc::command("netstat").args(["-ano", "-p", "tcp"]).output() else { return vec![] };
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut v6 = proc::command("netstat").args(["-ano", "-p", "tcpv6"]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    v6.push_str(&text);
    parse_netstat(&v6, port)
}

fn parse_netstat(text: &str, port: u32) -> Vec<u32> {
    let suffix = format!(":{port}");
    let mut pids: Vec<u32> = text
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            // Proto, Local, Foreign, State, PID
            (f.len() >= 5 && f[3] == "LISTENING" && f[1].ends_with(&suffix)).then(|| f[4].parse().ok()).flatten()
        })
        .filter(|p| *p != 0)
        .collect();
    pids.sort();
    pids.dedup();
    pids
}

/// Stops a process and everything it started (Windows doesn't do that by itself).
pub fn kill_tree(pid: u32) {
    if cfg!(windows) {
        let _ = proc::command("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).output();
    } else {
        // `--` first: procps-ng 4.0 reads `kill -TERM -1234` as a signal to group -1,
        // which is every process the user may signal (found by the load test, PLAN-33).
        let _ = proc::command("kill").args(["-TERM", "--", &format!("-{pid}")]).output();
    }
}

/// Stops whatever listens on the port (`wtk stop`); returns how many were stopped.
pub fn stop_port(port: u32) -> usize {
    let pids = pids_on_port(port);
    for p in &pids {
        kill_tree(*p);
    }
    pids.len()
}

/// The domain is in the hosts file.
pub fn hosts_has(domain: &str) -> bool {
    let path = if cfg!(windows) {
        std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into()) + "\\System32\\drivers\\etc\\hosts"
    } else {
        "/etc/hosts".into()
    };
    std::fs::read_to_string(path).is_ok_and(|t| {
        t.lines()
            .map(|l| l.split('#').next().unwrap_or(""))
            .any(|l| l.split_whitespace().skip(1).any(|h| h.eq_ignore_ascii_case(domain)))
    })
}

/// The address to open in the browser: the workspace's host (the project's subdomain on
/// the environment's domain) when the hosts file has it, else localhost (a host the
/// machine can't resolve would only show an error page).
pub fn browse_url(ws: &Workspace) -> Option<String> {
    let port = ws.port?;
    match ws.host.as_deref().or(ws.domain.as_deref()) {
        Some(d) if hosts_has(d) => Some(format!("http://{d}:{port}")),
        _ => Some(format!("http://localhost:{port}")),
    }
}

/// Opens a URL in the default browser. `TASKTRAIL_NO_OPEN` turns it off (tests).
pub fn open_url(url: &str) -> Result<()> {
    if std::env::var_os("TASKTRAIL_NO_OPEN").is_some() {
        return Ok(());
    }
    let mut cmd = if cfg!(windows) {
        let mut c = proc::command("explorer.exe");
        c.arg(url);
        c
    } else {
        let mut c = proc::command("xdg-open");
        c.arg(url);
        c
    };
    // explorer.exe exits with 1 even when it worked.
    cmd.spawn()?;
    Ok(())
}

/// Opens a folder with the editor command (`code -n {path}`).
/// Blocking: waits for the command (a launcher such as `code` exits at once) so a failure,
/// such as the editor not being on PATH, can be told instead of nothing happening.
pub fn open_editor(template: &str, path: &str) -> Result<()> {
    if std::env::var_os("TASKTRAIL_NO_OPEN").is_some() {
        return Ok(());
    }
    let line = editor_line(template, path);
    // No pipes: the editor may inherit them and keep them open for as long as it runs.
    let mut child = proc::shell(&line).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn()?;
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(20) {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                let program = template.split_whitespace().next().unwrap_or(template);
                anyhow::bail!("`{line}` failed ({status}): is `{program}` installed and on PATH? The editor command is in Settings");
            }
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // Still running: an editor that stays in the foreground, which is fine.
    Ok(())
}

fn editor_line(template: &str, path: &str) -> String {
    template.replace("{path}", &format!("\"{path}\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_editor_is_an_error() {
        assert_eq!(editor_line("code -n {path}", "D:/a b"), "code -n \"D:/a b\"");
        if std::env::var_os("TASKTRAIL_NO_OPEN").is_none() {
            let e = open_editor("tasktrail-no-such-editor {path}", "C:/").unwrap_err().to_string();
            assert!(e.contains("is `tasktrail-no-such-editor` installed"), "{e}");
        }
    }

    #[test]
    fn env_lines_read_as_with_env_js() {
        let text = "# c\nexport A=1\nB = \"x\\ny\"\nC='q # not'\nD=plain # gone\nnot a line\nA=2\n";
        let v = parse_env(text);
        assert_eq!(v, [("B".into(), "x\ny".into()), ("C".into(), "q # not".into()), ("D".into(), "plain".into()), ("A".into(), "2".into())] as [(String, String); 4]);
    }

    #[test]
    fn netstat_listeners() {
        let text = "  Proto  Local Address          Foreign Address        State           PID\n\
                    \x20 TCP    0.0.0.0:20221          0.0.0.0:0              LISTENING       4242\n\
                    \x20 TCP    127.0.0.1:20221        127.0.0.1:50000        ESTABLISHED     4242\n\
                    \x20 TCP    [::]:20221             [::]:0                 LISTENING       4243\n\
                    \x20 TCP    0.0.0.0:202210         0.0.0.0:0              LISTENING       1\n";
        assert_eq!(parse_netstat(text, 20221), [4242, 4243]);
    }

    #[test]
    fn a_listener_is_seen() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port() as u32;
        assert!(is_listening(port));
        drop(l);
        assert!(!is_listening(port));
    }
}

/// Where the task's app runs, checked now: the subdomain when the hosts file has it,
/// whether each port answers, its linked projects, and the group's mother when this
/// project is a child that runs with it (PLAN-29, 29.10). `Err` says why it has none.
pub fn task_urls(ctx: &Ctx, card: &tasktrail_core::model::CardMeta) -> std::result::Result<TaskUrls, String> {
    let mother = crate::mother::of(ctx).map(|m| m.name);
    task_urls_with(card.workspace.as_ref(), &card.linked, mother.as_deref(), &hosts_has, &is_listening)
}

/// `task_urls` with the checks passed in (tests).
pub fn task_urls_with(
    ws: Option<&Workspace>,
    linked: &[tasktrail_core::model::Linked],
    mother: Option<&str>,
    has_host: &dyn Fn(&str) -> bool,
    listening: &dyn Fn(u32) -> bool,
) -> std::result::Result<TaskUrls, String> {
    let ws = ws.ok_or_else(|| "it isn't in Work in Progress yet".to_string())?;
    let port = ws.port.ok_or_else(|| "ports are off for this project".to_string())?;
    let at = |w: &Workspace, p: u32| {
        let host = w.host.as_deref().or(w.domain.as_deref()).filter(|d| has_host(d)).map(str::to_string);
        let local = format!("http://localhost:{p}");
        let url = host.as_ref().map_or_else(|| local.clone(), |h| format!("http://{h}:{p}"));
        (url, local, host)
    };
    let (url, local, host) = at(ws, port);
    let linked = linked
        .iter()
        .filter_map(|l| {
            let p = l.workspace.port?;
            let (url, local, _) = at(&l.workspace, p);
            Some(LinkedUrl { project: l.project.clone(), url, local, port: p, running: listening(p), mother: mother == Some(l.project.as_str()) })
        })
        .collect();
    Ok(TaskUrls { url, local, host, port, running: listening(port), foreign: false, linked })
}

#[cfg(test)]
mod url_tests {
    use super::*;
    use tasktrail_core::model::{Linked, WorkspaceOrigin};
    use tasktrail_core::settings::SetupProvider;

    fn ws(port: Option<u32>, host: Option<&str>) -> Workspace {
        Workspace {
            branch: "feature/x".into(),
            worktree: "/w".into(),
            origin: WorkspaceOrigin::Existing,
            fork_point: None,
            env: None,
            port,
            domain: None,
            host: host.map(str::to_string),
            host_unlisted: false,
            provider: SetupProvider::default(),
            installed: false,
            in_primary: false,
            created: false,
            missing: false,
            deps: None,
        }
    }

    #[test]
    fn the_subdomain_when_the_hosts_file_has_it() {
        let w = ws(Some(20221), Some("invoice.finstylentdev.com"));
        let u = task_urls_with(Some(&w), &[], None, &|h| h == "invoice.finstylentdev.com", &|_| true).unwrap();
        assert_eq!(u.url, "http://invoice.finstylentdev.com:20221");
        assert_eq!(u.local, "http://localhost:20221");
        assert_eq!(u.host.as_deref(), Some("invoice.finstylentdev.com"));
        assert!(u.running);
    }

    #[test]
    fn localhost_without_a_hosts_entry() {
        let w = ws(Some(20221), Some("invoice.finstylentdev.com"));
        let u = task_urls_with(Some(&w), &[], None, &|_| false, &|_| false).unwrap();
        assert_eq!(u.url, "http://localhost:20221");
        assert_eq!(u.host, None);
        assert!(!u.running);
    }

    #[test]
    fn no_address_with_ports_off_or_no_workspace() {
        let w = ws(None, None);
        assert_eq!(task_urls_with(Some(&w), &[], None, &|_| true, &|_| true).unwrap_err(), "ports are off for this project");
        assert!(task_urls_with(None, &[], None, &|_| true, &|_| true).is_err());
    }

    #[test]
    fn a_child_lists_its_mother() {
        let w = ws(Some(20231), None);
        let linked = vec![Linked { project: "financfy".into(), repo: "/m".into(), workspace: ws(Some(20230), Some("app.dev.test")), placements: vec![] }];
        let u = task_urls_with(Some(&w), &linked, Some("financfy"), &|_| true, &|p| p == 20230).unwrap();
        let m = u.mother().expect("the mother");
        assert_eq!((m.url.as_str(), m.running), ("http://app.dev.test:20230", true));
        assert_eq!(u.open_url(), "http://app.dev.test:20230");
        assert!(!u.running);
        let plain = task_urls_with(Some(&w), &linked, None, &|_| true, &|_| true).unwrap();
        assert!(plain.mother().is_none(), "a linked project that isn't the mother");
    }
}

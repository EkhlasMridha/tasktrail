//! `tasktrail config ...`: settings, profiles and linked groups from the shell (PLAN.md,
//! Steps 10 and 11). Every change goes through the daemon, which checks it and saves it.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use tasktrail_client::conn::{self, Connected};
use tasktrail_core::groups::{remote_name, GroupRepo, Groups};
use tasktrail_core::settings::PortDefaults;
use tasktrail_proto::{ClientKind, ClientMsg, DaemonMsg, GlobalSettings, ProfileInfo, ProjectSettings};

use crate::project::{open, wait};

struct Config {
    settings: GlobalSettings,
    groups: Groups,
    profiles: Vec<ProfileInfo>,
}

async fn get_config(c: &mut Connected) -> Result<Config> {
    c.link.send(ClientMsg::GetConfig);
    wait(c, |m| match m {
        DaemonMsg::Config { settings, groups, profiles } => Some(Config { settings, groups, profiles }),
        _ => None,
    })
    .await
}

async fn connect() -> Result<Connected> {
    conn::connect(ClientKind::Tool, "config", true).await
}

// --- show and set ----------------------------------------------------------------------

/// Prints this project's settings (when run in one) and the global settings.
pub fn show() -> Result<()> {
    crate::runtime()?.block_on(async {
        let mut c = connect().await?;
        let config = get_config(&mut c).await?;
        if let Ok((_c, view)) = open().await {
            let from = view.meta.profile.as_deref().unwrap_or("defaults");
            println!("# {} ({}), from {from}", view.meta.name, view.meta.id);
            println!("{}", serde_json::to_string_pretty(&view.meta.settings)?);
            println!();
        }
        println!("# all projects");
        println!("{}", serde_json::to_string_pretty(&config.settings)?);
        Ok(())
    })
}

/// `tasktrail config set dev.command "yarn dev -p {port}"` (add `--global` for global
/// settings). The value is read as JSON when it is valid JSON, else as text; `null` clears.
pub fn set(key: &str, value: &str, global: bool) -> Result<()> {
    let pointer = format!("/{}", key.trim_matches('.').replace('.', "/"));
    let new: Value = serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.into()));
    crate::runtime()?.block_on(async {
        if global {
            let mut c = connect().await?;
            let config = get_config(&mut c).await?;
            let mut v = serde_json::to_value(&config.settings)?;
            put(&mut v, &pointer, new, key)?;
            let settings: GlobalSettings = serde_json::from_value(v).with_context(|| format!("bad value for {key}"))?;
            check(settings.problems())?;
            c.link.send(ClientMsg::SetGlobalSettings { settings: Box::new(settings) });
            wait(&mut c, |m| matches!(m, DaemonMsg::Config { .. }).then_some(())).await?;
        } else {
            let (mut c, view) = open().await?;
            let mut v = serde_json::to_value(&view.meta.settings)?;
            put(&mut v, &pointer, new, key)?;
            let settings: ProjectSettings = serde_json::from_value(v).with_context(|| format!("bad value for {key}"))?;
            check(settings.problems())?;
            c.link.send(ClientMsg::SetProjectSettings { project: view.meta.id.clone(), settings: Box::new(settings) });
            wait(&mut c, |m| matches!(m, DaemonMsg::ProjectChanged { .. }).then_some(())).await?;
        }
        println!("{key} saved.");
        Ok(())
    })
}

fn put(v: &mut Value, pointer: &str, new: Value, key: &str) -> Result<()> {
    match v.pointer_mut(pointer) {
        Some(slot) => {
            *slot = new;
            Ok(())
        }
        None => bail!("there is no setting {key} (see `tasktrail config show`)"),
    }
}

fn check(problems: Vec<String>) -> Result<()> {
    if problems.is_empty() {
        Ok(())
    } else {
        bail!("not saved: {}", problems.join("; "))
    }
}

// --- profiles --------------------------------------------------------------------------

pub fn profile_list() -> Result<()> {
    crate::runtime()?.block_on(async {
        let mut c = connect().await?;
        for p in get_config(&mut c).await?.profiles {
            println!("{:<14} {}", p.name, p.description);
        }
        Ok(())
    })
}

pub fn profile_apply(name: &str) -> Result<()> {
    crate::runtime()?.block_on(async {
        let (mut c, view) = open().await?;
        c.link.send(ClientMsg::ApplyProfile { project: view.meta.id.clone(), profile: name.into() });
        wait(&mut c, |m| matches!(m, DaemonMsg::ProjectChanged { .. }).then_some(())).await?;
        println!("{} now uses the {name} profile's settings; its destination boards were added.", view.meta.name);
        Ok(())
    })
}

// --- linked groups ---------------------------------------------------------------------

pub fn group_list() -> Result<()> {
    crate::runtime()?.block_on(async {
        let mut c = connect().await?;
        let config = get_config(&mut c).await?;
        if config.groups.is_empty() {
            println!("No linked groups. Make one with `tasktrail config group add <group>`.");
        }
        for (name, g) in config.groups.iter() {
            let l = g.layout(config.settings.ports);
            println!(
                "{name}: mother {}, ports {}-{} ({} blocks of {})",
                if g.parent.is_empty() { "-" } else { &g.parent },
                l.base,
                l.end().saturating_sub(1),
                l.blocks,
                l.size
            );
            let slots = g.slots();
            for (p, r) in g.repos.iter() {
                let slot = slots.iter().find(|(n, _)| n == p).map_or(0, |(_, s)| *s);
                println!("  {p:<12} slot {slot:<3} {:<28} {}", r.remote, r.paths.join(", "));
                for (to, keys) in r.links.iter() {
                    println!("  {:<12} → {to}: {}", "", keys.join(", "));
                }
            }
        }
        Ok(())
    })
}

/// Reads the groups, changes them, and saves them through the daemon.
pub fn group_change(change: impl FnOnce(&mut Groups, PortDefaults) -> Result<Vec<String>>, done: &str) -> Result<()> {
    crate::runtime()?.block_on(async {
        let mut c = connect().await?;
        let config = get_config(&mut c).await?;
        let mut groups = config.groups;
        let warnings = change(&mut groups, config.settings.ports)?;
        check(groups.problems(config.settings.ports))?;
        c.link.send(ClientMsg::SetGroups { groups });
        wait(&mut c, |m| matches!(m, DaemonMsg::Config { .. }).then_some(())).await?;
        for w in warnings {
            println!("Note: {w}");
        }
        println!("{done}");
        Ok(())
    })
}

pub struct AddProject {
    pub group: String,
    pub project: String,
    pub path: Option<String>,
    pub remote: Option<String>,
    pub self_keys: Vec<String>,
    pub dev: Option<String>,
    pub slot: Option<u32>,
}

pub fn group_add_project(a: AddProject) -> Result<()> {
    // The checkout: given, or the repo this runs in. The remote: given, or its origin.
    let path = match a.path {
        Some(p) => p,
        None => crate::project::cwd()?,
    };
    let info = tasktrail_core::repo::discover(std::path::Path::new(&path)).ok();
    let primary = info.as_ref().map(|i| i.primary.display().to_string()).unwrap_or(path);
    let remote = a.remote.or_else(|| info.as_ref().and_then(|i| i.origin.as_deref()).map(remote_name)).unwrap_or_default();
    let repo = GroupRepo {
        slot: a.slot,
        remote,
        paths: vec![primary.replace('\\', "/")],
        self_keys: a.self_keys,
        dev: a.dev,
        links: Default::default(),
    };
    let (group, project) = (a.group, a.project);
    group_change(
        |g, d| g.add_project(&group, &project, repo, d),
        &format!("Added {project} to {group}."),
    )
}

/// Replaces TaskTrail's groups with vivasync's (`linkedRepos`).
pub fn group_import(force: bool) -> Result<()> {
    crate::runtime()?.block_on(async {
        let mut c = connect().await?;
        let config = get_config(&mut c).await?;
        let path = config.settings.vivasync_config_path().context("no vivasync config path")?;
        let imported = tasktrail_core::groups::import_vivasync(&path)?
            .with_context(|| format!("{} has no linked groups", path.display()))?;
        if !config.groups.is_empty() && !force {
            bail!("TaskTrail already has {} group(s); add --force to replace them with vivasync's", config.groups.len());
        }
        check(imported.problems(config.settings.ports))?;
        let n = imported.len();
        c.link.send(ClientMsg::SetGroups { groups: imported });
        wait(&mut c, |m| matches!(m, DaemonMsg::Config { .. }).then_some(())).await?;
        println!("Imported {n} group(s) from {}.", path.display());
        Ok(())
    })
}

pub fn keys(list: &str) -> Vec<String> {
    list.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

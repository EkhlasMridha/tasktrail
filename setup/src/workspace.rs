//! Setting a task's workspace up (PLAN.md, Step 2 "Choosing the branch", Step 4, Step 11).
//!
//! Every call here runs git or a setup provider and can take a while: the daemon calls
//! them off its event loop.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tasktrail_core::groups::Groups;
use tasktrail_core::model::{BranchEntry, BranchList, CardId, ForkPoint, Workspace, WorkspaceOrigin};
use tasktrail_core::naming;
use tasktrail_core::proc::{self, git};
use tasktrail_core::settings::{GlobalSettings, ProjectSettings, SetupProvider};

use crate::envfiles::{self, Rewrite};
use crate::git as g;
use crate::ports::{self, Registry};

/// Worktrunk's hooks may install packages: give them time.
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(600);

/// What a workspace operation needs to know about the project.
#[derive(Debug, Clone)]
pub struct Ctx {
    pub primary: PathBuf,
    pub origin: Option<String>,
    pub settings: ProjectSettings,
    pub global: GlobalSettings,
    pub groups: Groups,
    /// For shared dependencies (PLAN-31): the project id, the data folder and who works
    /// in the worktree. An empty id leaves dependencies to the install command.
    pub deps: crate::deps::DepsCtx,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// Option B: a new branch from a source branch.
    New { source: String, branch: String },
    /// Option A: an existing (local or remote-only) branch.
    Existing { branch: String, use_primary: bool },
}

/// Branches to choose from. `linked` maps branches to the cards already on them;
/// `destinations` are listed first as sources.
pub fn branch_list(ctx: &Ctx, linked: &HashMap<String, CardId>, destinations: &[String]) -> Result<BranchList> {
    let dir = &ctx.primary;
    let trees = g::worktrees(dir)?;
    let primary_branch = trees.first().and_then(|t| t.branch.clone());
    let local = g::local_branches(dir)?;
    let remote: Vec<String> = g::remote_branches(dir).unwrap_or_default().into_iter().filter(|r| !local.contains(r)).collect();
    let entry = |name: &String, remote_only: bool| {
        let tree = trees.iter().find(|t| t.branch.as_ref() == Some(name));
        BranchEntry {
            name: name.clone(),
            remote_only,
            worktree: tree.map(|t| t.path.clone()),
            in_primary: primary_branch.as_ref() == Some(name),
            card: linked.get(name).cloned(),
        }
    };
    let mut branches: Vec<BranchEntry> = local.iter().map(|b| entry(b, false)).collect();
    branches.extend(remote.iter().map(|b| entry(b, true)));

    // Destinations first, then what the user has checked out, then the rest.
    let mut sources: Vec<String> =
        destinations.iter().filter(|d| local.contains(d) || remote.contains(d)).cloned().collect();
    for b in primary_branch.iter().chain(local.iter()).chain(remote.iter()) {
        if !sources.contains(b) {
            sources.push(b.clone());
        }
    }
    Ok(BranchList { branches, environments: environments(ctx), sources, primary_branch, destinations: destinations.to_vec() })
}

/// The environments the primary checkout has env files for, and the ones the settings name.
pub fn environments(ctx: &Ctx) -> Vec<String> {
    let names: Vec<String> = std::fs::read_dir(&ctx.primary)
        .map(|d| d.flatten().filter_map(|e| e.file_name().to_str().map(String::from)).collect())
        .unwrap_or_default();
    naming::with_named(naming::environments(&ctx.settings.env.file, &names), &ctx.settings.env.names)
}

/// Makes (or finds) the task's worktree and sets it up. `progress` gets short notes.
pub fn start(
    ctx: &Ctx,
    choice: &Choice,
    destinations: &[String],
    progress: &mut dyn FnMut(&str),
) -> Result<(Workspace, Vec<String>)> {
    let dir = &ctx.primary;
    let provider = ctx.settings.setup.provider;
    let mut notes = Vec::new();
    let mut created = false;
    let (branch, origin, fork_point) = match choice {
        Choice::New { source, branch } => {
            if let Some(p) = naming::branch_problem(branch) {
                bail!(p);
            }
            if g::exists(dir, &format!("refs/heads/{branch}")) {
                bail!("{branch} already exists; pick it under \"existing branch\" instead");
            }
            progress(&format!("Updating {source}…"));
            notes.extend(g::update_source(dir, source));
            let base = g::resolve(dir, source).with_context(|| format!("there is no branch {source}"))?;
            let commit = g::commit_of(dir, &base)?;
            progress(&format!("Creating {branch} from {source}…"));
            create(ctx, branch, Some(&base))?;
            created = true;
            let fork = ForkPoint { branch: source.clone(), commit };
            (branch.clone(), WorkspaceOrigin::NewFromSource { source: source.clone() }, Some(fork))
        }
        Choice::Existing { branch, use_primary } => {
            let trees = g::worktrees(dir)?;
            let in_primary = trees.first().is_some_and(|t| t.branch.as_ref() == Some(branch));
            if in_primary && !use_primary {
                bail!("{branch} is checked out in your primary checkout; the agent would work in your own files");
            }
            if !trees.iter().any(|t| t.branch.as_ref() == Some(branch)) {
                if g::resolve(dir, branch).is_none() {
                    bail!("there is no branch {branch}");
                }
                progress(&format!("Making a worktree for {branch}…"));
                create(ctx, branch, None)?;
                created = true;
            }
            let fork = g::fork_point(dir, branch, destinations).map(|(b, c)| ForkPoint { branch: b, commit: c });
            (branch.clone(), WorkspaceOrigin::Existing, fork)
        }
    };
    let tree = g::worktree_of(dir, &branch)?
        .with_context(|| format!("the worktree for {branch} wasn't made (the setup provider gave no error)"))?;
    let in_primary = g::worktrees(dir)?.first().is_some_and(|t| t.path == tree.path);
    let mut ws = Workspace {
        branch,
        worktree: tree.path,
        origin,
        fork_point,
        env: None,
        port: None,
        domain: None,
        host: None,
        host_unlisted: false,
        provider,
        installed: provider == SetupProvider::Worktrunk,
        in_primary,
        created,
        missing: false,
        deps: None,
    };
    progress("Setting up env files and ports…");
    notes.extend(refresh(ctx, &mut ws)?);
    // Shared dependencies: the worktree gets its node_modules now, before the Worker
    // starts, so checks, lint and type checks always have it (PLAN-31, 31.3.4).
    if crate::deps::wanted(ctx, &ws) {
        if provider == SetupProvider::Worktrunk {
            notes.extend(worktrunk_deps(ctx, &mut ws, progress));
        } else {
            notes.extend(crate::deps::for_workspace(ctx, &mut ws, provider == SetupProvider::Script, false, progress));
        }
    }
    Ok((ws, notes))
}

/// Shared dependencies for a worktree Worktrunk made. Its `post-start` / `post-switch`
/// hooks run in the background after `wt switch` returns: with a `tasktrail deps ensure`
/// hook (or none that installs) the worktree is shared now, the worktree lock keeping the
/// two apart. A hook that installs by itself would race an install here, so the card only
/// says to change it, and its result is adopted when the dev server or checks start.
fn worktrunk_deps(ctx: &Ctx, ws: &mut Workspace, progress: &mut dyn FnMut(&str)) -> Vec<String> {
    use crate::deps::worktrunk::{background_hooks, Hooks};
    match background_hooks(&ctx.settings.setup.worktrunk, Path::new(&ws.worktree)) {
        Hooks::Ensure | Hooks::NoInstall => crate::deps::for_workspace(ctx, ws, true, false, progress),
        Hooks::PlainInstall(hook) => {
            let text = format!("Worktrunk's hook `{hook}` installs node_modules on its own, so this worktree doesn't share the stored copy: change the command to `tasktrail deps ensure .`");
            let mut state = ws.deps.clone().unwrap_or_default();
            // The inputs as they are now, so a git-activity refresh doesn't take this for
            // a lockfile change and adopt a node_modules the hook is still installing.
            state.inputs = crate::deps::quick_inputs(Path::new(&ws.worktree), &ctx.settings);
            state.note = Some(text.clone());
            state.line = text.clone();
            ws.deps = Some(state);
            vec![text]
        }
        Hooks::Unknown => vec![],
    }
}

/// Makes the worktree for `branch` (new from `base` when given), the provider's way.
fn create(ctx: &Ctx, branch: &str, base: Option<&str>) -> Result<()> {
    let dir = &ctx.primary;
    let s = &ctx.settings.setup;
    match s.provider {
        SetupProvider::Worktrunk => {
            let mut cmd = proc::command(&s.worktrunk);
            cmd.arg("-C").arg(dir).arg("switch");
            if let Some(base) = base {
                cmd.args(["--create", branch, "--base", base]);
            } else {
                cmd.arg(branch);
            }
            cmd.args(["--no-cd", "--yes"]);
            proc::run(cmd, PROVIDER_TIMEOUT).with_context(|| format!("{} switch {branch}", s.worktrunk))?;
        }
        SetupProvider::Script => {
            if let Some(base) = base {
                let _turn = crate::repo_lane::turn(dir);
                git(dir, &["branch", branch, base])?;
            }
            let path = worktree_path(ctx, branch);
            let env = naming::env_of(&ctx.settings.branch_pattern, branch).unwrap_or_default();
            let line = s
                .script
                .as_deref()
                .unwrap_or_default()
                .replace("{branch}", branch)
                .replace("{worktree}", &path.display().to_string())
                .replace("{primary}", &dir.display().to_string())
                .replace("{env}", &env);
            let mut cmd = proc::shell(&line);
            cmd.current_dir(dir);
            proc::run(cmd, PROVIDER_TIMEOUT).context("the setup script failed")?;
        }
        SetupProvider::Builtin | SetupProvider::None => {
            let path = worktree_path(ctx, branch);
            if path.exists() {
                bail!("{} already exists; move it away or pick another branch name", path.display());
            }
            let p = path.display().to_string();
            {
                // Git's own records, one at a time per repo; the files come after, in
                // parallel (PLAN-34 34.3.7, pick 8).
                let _turn = crate::repo_lane::turn(dir);
                match base {
                    Some(base) => git(dir, &["worktree", "add", "--quiet", "--no-checkout", "-b", branch, &p, base])?,
                    // A remote-only branch gets a local branch tracking it.
                    None => git(dir, &["worktree", "add", "--quiet", "--no-checkout", &p, branch])?,
                };
            }
            git(&path, &["reset", "--hard", "--quiet"])?;
        }
    }
    Ok(())
}

/// Where a new worktree goes: the project's template, `{branch}` made folder-safe.
pub fn worktree_path(ctx: &Ctx, branch: &str) -> PathBuf {
    let repo = ctx.primary.file_name().and_then(|n| n.to_str()).unwrap_or("repo");
    let safe: String = branch.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect();
    let raw = ctx
        .settings
        .setup
        .worktree_path
        .replace("{primary}", &ctx.primary.display().to_string())
        .replace("{repo}", repo)
        .replace("{branch}", &safe);
    normalize(Path::new(&raw))
}

/// `a/b/../c` → `a/c`, without touching the disk.
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Works out the environment, port and domain again and, with the builtin provider,
/// copies missing env files and rewrites them. Returns notes for the user.
pub fn refresh(ctx: &Ctx, ws: &mut Workspace) -> Result<Vec<String>> {
    let mut notes = Vec::new();
    let s = &ctx.settings;
    ws.env = naming::env_of(&s.branch_pattern, &ws.branch);
    if ws.env.is_none() && s.branch_pattern.contains("{env}") {
        notes.push(format!("{} has no environment in its name: it uses {}", ws.branch, s.env.fallback));
    }
    // An environment named in the settings may have no env file of its own.
    if let Some(env) = ws.env.as_ref().filter(|e| s.env.names.contains(e)) {
        let file = s.env.file.replace("{env}", env);
        if !ctx.primary.join(&file).exists() && !Path::new(&ws.worktree).join(&file).exists() {
            notes.push(format!("there is no {file}: {} uses {}", ws.branch, s.env.fallback));
        }
    }
    ws.domain = ws.env.as_ref().and_then(|env| {
        let pattern = s.domain.pattern.as_deref().filter(|p| !p.trim().is_empty())?;
        Some(s.domain.overrides.get(env).cloned().unwrap_or_else(|| pattern.replace("{env}", env)))
    });
    let worktree = PathBuf::from(&ws.worktree);
    let primary = ctx.primary.display().to_string().replace('\\', "/");
    let plan = ports::plan(&ctx.groups, ctx.global.ports, ctx.origin.as_deref(), &primary);
    let mut own_port = None;
    let mut block = None;
    if s.ports.enabled {
        let path = ctx.global.port_registry_path().context("no place for the port registry")?;
        let mut registry = Registry::load(&path)?;
        // Worktrunk's script saves the block itself; TaskTrail only saves for builtin.
        let save = ws.env.is_some() && ws.provider == SetupProvider::Builtin;
        let reserved = if save || registry.get(&ws.branch).is_none() { ports::reserved_ranges() } else { vec![] };
        let start = ports::block_for(&ws.branch, plan.layout, &mut registry, &reserved, save)?;
        block = Some(start);
        own_port = Some(start + plan.slot);
    }
    ws.port = own_port;

    // The project's own URL keys (from its linked group), and its host on the domain:
    // the subdomain from the settings, else the one those keys have in the env files.
    let self_keys: Vec<String> = plan
        .member
        .as_ref()
        .and_then(|(group, me)| ctx.groups.get(group)?.repos.get(me).map(|r| r.self_keys.clone()))
        .unwrap_or_default();
    let set_sub = s.subdomain().filter(|x| !x.is_empty());
    ws.host = ws.domain.as_ref().and_then(|domain| {
        let sub = set_sub.clone().or_else(|| {
            let mut files: Vec<String> = ws.env.iter().map(|e| s.env.file.replace("{env}", e)).collect();
            files.extend([s.env.fallback.clone(), ".env".to_string()]);
            let dir = if worktree.exists() { worktree.clone() } else { ctx.primary.clone() };
            envfiles::subdomain_of(&dir, &files, &self_keys, &s.local_hosts)
        })?;
        Some(format!("{sub}.{domain}"))
    });

    // Builtin copies the env files; with Worktrunk its hook did. Either way the ports and
    // domain are set again each time, as `wtk open` does.
    let rewrites = matches!(ws.provider, SetupProvider::Builtin | SetupProvider::Worktrunk);
    if rewrites && !ws.in_primary {
        if ws.provider == SetupProvider::Builtin {
            let copied = envfiles::copy_missing(&ctx.primary, &worktree, &s.env.copy)?;
            if !copied.is_empty() {
                notes.push(format!("copied {}", copied.join(", ")));
            }
        }
        let mut rewrite = Rewrite { local_hosts: s.local_hosts.clone(), domain: ws.domain.clone(), port: own_port, ..Default::default() };
        // A subdomain set in the settings goes into the project's own URLs.
        if let (Some(_), Some(host)) = (&set_sub, &ws.host) {
            for k in &self_keys {
                rewrite.hosts.insert(k.clone(), host.clone());
            }
        }
        if let (Some((group, me)), Some(b)) = (&plan.member, block) {
            let grp = ctx.groups.get(group).expect("member");
            let slots: BTreeMap<String, u32> = grp.slots().into_iter().collect();
            let port_of = |p: &str| slots.get(p).map(|s| b + *s);
            let me_repo = grp.repos.get(me).expect("member");
            for k in &me_repo.self_keys {
                rewrite.ports.insert(k.clone(), own_port.unwrap_or_default());
            }
            let is_mother = grp.parent == *me;
            for (to, keys) in me_repo.links.iter() {
                // The mother always points at the branch's block; a child only at projects
                // that have this branch checked out (PLAN.md, Step 4).
                let other_has_it = grp.repos.get(to).is_some_and(|r| has_branch(&r.paths, &ws.branch));
                if let (true, Some(port)) = (is_mother || other_has_it, port_of(to)) {
                    for k in keys {
                        rewrite.ports.insert(k.clone(), port);
                    }
                }
            }
            // A child also updates the mother's worktree of this branch, if there is one.
            if !is_mother {
                if let (Some(mother), Some(port)) = (grp.repos.get(&grp.parent), own_port) {
                    if let Some(keys) = mother.links.get(me) {
                        if let Some(tree) = branch_tree(&mother.paths, &ws.branch) {
                            let r = Rewrite {
                                ports: keys.iter().map(|k| (k.clone(), port)).collect(),
                                local_hosts: s.local_hosts.clone(),
                                ..Default::default()
                            };
                            if !envfiles::rewrite_dir(Path::new(&tree), &s.env.copy, &r)?.is_empty() {
                                notes.push(format!("{} now points at {me}'s port", grp.parent));
                            }
                        }
                    }
                }
            }
        }
        envfiles::rewrite_dir(&worktree, &s.env.copy, &rewrite)?;
    }
    ws.host_unlisted = false;
    if let Some(d) = ws.host.clone().or(ws.domain.clone()) {
        if !crate::dev::hosts_has(&d) {
            ws.host_unlisted = true;
            if s.domain.hosts_check {
                notes.push(format!("opens localhost until the hosts file has \"127.0.0.1 {d}\""));
            }
        }
    }
    Ok(notes)
}

/// The worktree of `branch` in another project, found through its primary checkouts.
fn branch_tree(paths: &[String], branch: &str) -> Option<String> {
    paths
        .iter()
        .filter(|p| Path::new(p).exists())
        .find_map(|p| g::worktree_of(Path::new(p), branch).ok().flatten())
        .map(|t| t.path)
}

fn has_branch(paths: &[String], branch: &str) -> bool {
    branch_tree(paths, branch).is_some()
}

//! A linked group's mother project runs with its children: running a child's dev server
//! starts the mother's first, on the same branch (so the same port block), and each
//! one's env files point at the other's port, as Worktrunk's `financfy-dev.sh` keeps them.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use tasktrail_core::model::Workspace;

use crate::envfiles::{self, Rewrite};
use crate::git as g;
use crate::workspace::{Choice, Ctx};

/// The mother of the group `ctx`'s repo is a child in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mother {
    /// The group's name for it (e.g. `financfy`).
    pub name: String,
    /// The group's name for the child (e.g. `inventory`).
    pub child: String,
    /// Its primary checkout on this machine; `None` when none of its paths is here.
    pub repo: Option<PathBuf>,
}

/// `None` when the repo isn't in a group, or is the mother itself.
pub fn of(ctx: &Ctx) -> Option<Mother> {
    let primary = ctx.primary.display().to_string().replace('\\', "/");
    let (group, me) = ctx.groups.find(ctx.origin.as_deref(), &primary)?;
    let grp = ctx.groups.get(&group)?;
    if grp.parent.is_empty() || grp.parent == me {
        return None;
    }
    let repo = grp.repos.get(&grp.parent)?.paths.iter().map(PathBuf::from).find(|p| p.exists());
    Some(Mother { name: grp.parent.clone(), child: me, repo })
}

/// The mother's worktree of `child`'s branch: found, else made from the child's source
/// branch. Its primary checkout may be on the branch: it runs there then.
pub fn workspace(mctx: &Ctx, child: &Workspace, destinations: &[String]) -> Result<(Workspace, Vec<String>)> {
    let repo = &mctx.primary;
    let has = |b: &str| g::exists(repo, &format!("refs/heads/{b}")) || g::exists(repo, &format!("refs/remotes/origin/{b}"));
    let choice = if has(&child.branch) {
        Choice::Existing { branch: child.branch.clone(), use_primary: true }
    } else {
        match child.fork_point.as_ref().map(|f| f.branch.clone()).filter(|s| has(s)) {
            Some(source) => Choice::New { source, branch: child.branch.clone() },
            None => bail!("it has neither {} nor the branch it came from", child.branch),
        }
    };
    crate::workspace::start(mctx, &choice, destinations, &mut |_| {})
}

/// Points the child's links to the mother at the mother's port, and the mother's links to
/// the child at the child's, in both worktrees' env files, whatever made them. Returns
/// notes for what changed.
pub fn sync_ports(cctx: &Ctx, cws: &Workspace, mctx: &Ctx, mws: &Workspace) -> Result<Vec<String>> {
    let Some(m) = of(cctx) else { return Ok(vec![]) };
    let (Some(cport), Some(mport)) = (cws.port, mws.port) else { return Ok(vec![]) };
    let primary = cctx.primary.display().to_string().replace('\\', "/");
    let Some(grp) = cctx.groups.find(cctx.origin.as_deref(), &primary).and_then(|(g, _)| cctx.groups.get(&g)) else {
        return Ok(vec![]);
    };
    let (Some(child), Some(mother)) = (grp.repos.get(&m.child), grp.repos.get(&m.name)) else { return Ok(vec![]) };
    let mut notes = Vec::new();
    let sides = [
        (cctx, cws, &child.self_keys, cport, child.links.get(&m.name), mport, &m.child, &m.name),
        (mctx, mws, &mother.self_keys, mport, mother.links.get(&m.child), cport, &m.name, &m.child),
    ];
    for (ctx, ws, own_keys, own, link_keys, other, me, to) in sides {
        // Its own PORT and domain follow its slot too, not only the links.
        let mut r = Rewrite { local_hosts: ctx.settings.local_hosts.clone(), port: Some(own), domain: ws.domain.clone(), ..Default::default() };
        for k in own_keys {
            r.ports.insert(k.clone(), own);
        }
        for k in link_keys.into_iter().flatten() {
            r.ports.insert(k.clone(), other);
        }
        if !envfiles::rewrite_dir(Path::new(&ws.worktree), &ctx.settings.env.copy, &r)?.is_empty() {
            notes.push(format!("{me} now points at {to}'s port {other}"));
        }
        // Whatever could not be pointed there is said, not left to be found later.
        for p in envfiles::check_ports(Path::new(&ws.worktree), &ctx.settings.env.copy, &ctx.settings.local_hosts, &r.ports) {
            notes.push(format!("{me}: {p}"));
        }
    }
    Ok(notes)
}

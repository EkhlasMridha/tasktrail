//! Agents that work on cards (PLAN.md, 45.5 and 45.6). An agent's `tasktrail task` says which
//! session it is (`Hello`), and its rules decide each message here: it goes through, it is
//! refused, or it waits on the card's list (`changes.json`) until the user applies it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use tasktrail_core::cardwork::{self, is_new, Answer, Group};
use tasktrail_core::model::{now, AgentRole, BoardKind, CardMeta};
use tasktrail_proto::{Change, ClientMsg, DaemonMsg};

use crate::projects::timeline;
use crate::state::{ClientId, Daemon};

/// Stands for the user's own client while a list is applied.
pub(crate) const APPLYING: ClientId = ClientId::MAX;
/// New cards one run may make or propose: past that it is a runaway, not a split.
const MAX_NEW: u32 = 20;

/// A card's list, as its folder keeps it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct Waiting {
    /// The agent run the count of new cards is for.
    run: u32,
    new_in_run: u32,
    /// The last change's number, and the last new card's.
    last: u32,
    last_new: u32,
    /// `new-1` → the card it became: a list can be applied in parts.
    made: BTreeMap<String, String>,
    list: Vec<Change>,
}

impl Waiting {
    fn path(dir: &Path) -> PathBuf {
        dir.join("changes.json")
    }

    fn read(dir: &Path) -> Waiting {
        std::fs::read(Waiting::path(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    fn write(&self, dir: &Path) -> Result<()> {
        let path = Waiting::path(dir);
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&temp, &path)?;
        Ok(())
    }

    fn new_card(&mut self, name: &str) -> Option<&mut Change> {
        self.list.iter_mut().find(|c| c.name.as_deref() == Some(name))
    }

    /// Takes the changes out that make no sense without the new card `name`.
    fn drop_new(&mut self, name: &str) {
        self.list.retain(|c| c.name.as_deref() != Some(name) && !uses(&c.msg).iter().any(|u| u == name));
    }
}

/// What a message of an agent's is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Asks {
    /// Nothing to decide: it looks, or it has checks of its own.
    Open,
    Does(Group),
}

/// Default: the user's alone, so a new message can't slip through.
fn asks(msg: &ClientMsg, own_card: &str, boards: &[tasktrail_core::model::Board]) -> Asks {
    use ClientMsg::*;
    let own = |c: &str| c == own_card;
    match msg {
        Hello { .. } | HookEvent { .. } | AgentEvent { .. } | Ping { .. } | Status | ListSessions | OpenProject { .. } | FindProject { .. } | CloseProject { .. } | ListProjects
        | GetJobs | ListArchive { .. } | GetCard { .. } | DeletePreview { .. } | GetConfig | GetRules { .. } | GetDepsStatus { .. } | GetBranches { .. } | ListBranches { .. }
        | GetDevUrl { .. } | GetSessionLog { .. } | ListProviders { .. } | FindCards { .. } | SearchCards { .. } | LookupCards { .. } | GetStatusRules { .. }
        | GetChanges { .. } | EditorOpened { .. } | EditorFocus { .. } => Asks::Open,
        Deleted { action: tasktrail_proto::DeletedAction::List, .. } => Asks::Open,
        RunDev { card, .. } | StopDev { card, .. } | RunChecks { card, .. } if own(card) => Asks::Open,
        CreateCard { .. } => Asks::Does(Group::Create),
        UpdateCard { .. } | SetCardTarget { .. } | SetCardPriority { .. } | SetCardSize { .. } | LinkCard { .. } => Asks::Does(Group::Edit),
        MoveCard { board, .. } if boards.iter().any(|b| b.id == *board && matches!(b.kind, BoardKind::Destination { .. })) => Asks::Does(Group::Merge),
        MoveCard { .. } => Asks::Does(Group::Move),
        MergeCard { .. } => Asks::Does(Group::Merge),
        StartAgent { .. } | GiveAgent { .. } | StartWork { .. } | PrepareWork { .. } | Replan { .. } | SwitchAgent { .. } | RunDev { .. } | StopDev { .. } | RunChecks { .. } => Asks::Does(Group::Run),
        ArchiveCards { .. } => Asks::Does(Group::Remove),
        DeleteCard { parts, .. } if !parts.force_worktree && !parts.force_branch => Asks::Does(Group::Remove),
        _ => Asks::Does(Group::Never),
    }
}

/// The card fields of a message, as JSON has them.
fn card_fields(v: &mut serde_json::Value, f: &mut impl FnMut(&mut String)) {
    let Some(o) = v.as_object_mut() else { return };
    for key in ["card", "parent", "needs", "cards", "with"] {
        match o.get_mut(key) {
            Some(serde_json::Value::String(s)) => f(s),
            Some(serde_json::Value::Array(a)) => {
                for x in a {
                    if let serde_json::Value::String(s) = x {
                        f(s);
                    }
                }
            }
            _ => {}
        }
    }
}

/// The new cards a message speaks of.
fn uses(msg: &ClientMsg) -> Vec<String> {
    let mut out = vec![];
    if let Ok(mut v) = serde_json::to_value(msg) {
        card_fields(&mut v, &mut |s| {
            if is_new(s) {
                out.push(s.clone());
            }
        });
    }
    out
}

/// The message with the new cards made so far by their own names; `Err`: one that isn't.
fn with_made(msg: &ClientMsg, made: &BTreeMap<String, String>) -> Result<ClientMsg> {
    let mut v = serde_json::to_value(msg)?;
    let mut missing = None;
    card_fields(&mut v, &mut |s| {
        if is_new(s) {
            match made.get(s.as_str()) {
                Some(id) => *s = id.clone(),
                None => missing = Some(s.clone()),
            }
        }
    });
    if let Some(m) = missing {
        bail!("it needs {m}, which isn't made");
    }
    Ok(serde_json::from_value(v)?)
}

/// The card a change is about.
fn target(msg: &ClientMsg) -> Option<String> {
    let v = serde_json::to_value(msg).ok()?;
    match v.get("card") {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        _ => v.get("cards")?.as_array()?.first()?.as_str().map(str::to_string),
    }
}

impl Daemon {
    /// The agent a client's messages come from: its session's card, project and role.
    fn agent_of(&self, client: ClientId) -> Option<(String, String, String, AgentRole, u32)> {
        let session = self.client_session(client)?;
        // Its link can outlive its run.
        self.sessions.get(&session).filter(|s| s.info.status.is_running())?;
        let link = self.agent_links.get(&session)?;
        Some((session, link.project.clone(), link.card.clone(), link.role, link.run))
    }

    /// A message of a client: `Some`: go on with it. An agent's is looked at first.
    pub(crate) fn agent_may(&mut self, client: ClientId, msg: ClientMsg) -> Option<ClientMsg> {
        let Some(session) = self.client_session(client) else { return Some(msg) };
        let Some((_, project, own, role, run)) = self.agent_of(client) else {
            // An agent whose run is over (something it left running), or no agent's session.
            let was_agent = self.client_is_agent(client) || self.sessions.get(&session).is_some_and(|s| s.info.role.is_some());
            if was_agent && !matches!(asks(&msg, "", &[]), Asks::Open) {
                self.send(client, &DaemonMsg::Error { message: "this agent's run is over: it changes nothing any more".into() });
                return None;
            }
            return Some(msg);
        };
        let boards = self.projects.get(&project).map(|p| p.state.boards.clone()).unwrap_or_default();
        let group = match asks(&msg, &own, &boards) {
            Asks::Open => {
                // One of its own new cards, as it will be.
                if let ClientMsg::GetCard { card, .. } = &msg {
                    if is_new(card) {
                        self.send_new_card(client, &project, &own, card);
                        return None;
                    }
                }
                return Some(msg);
            }
            Asks::Does(g) => g,
        };
        match self.agent_work(client, &session, &project, &own, role, run, msg, group) {
            Ok(go_on) => go_on,
            Err(e) => {
                self.send(client, &DaemonMsg::Error { message: format!("{e:#}") });
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn agent_work(&mut self, client: ClientId, session: &str, project: &str, own: &str, role: AgentRole, run: u32, msg: ClientMsg, group: Group) -> Result<Option<ClientMsg>> {
        let of = serde_json::to_value(&msg)?["project"].as_str().map(str::to_string);
        if of.is_some_and(|p| p != project) {
            bail!("agents only change cards of their own project");
        }
        let guard = tasktrail_core::rules::GuardSession::read(&tasktrail_core::paths::daemon_dir(), session)?.context("this session has no rules")?;
        let cards = guard.rules()?.cards;
        // Its own proposal is its own to change, or to take back.
        let new = target(&msg).filter(|c| is_new(c));
        if let Some(name) = &new {
            if let Some(text) = self.change_new(project, own, name, &msg)? {
                self.send(client, &DaemonMsg::Proposed { card: own.into(), name: new, text });
                self.count_waiting(project, own);
                return Ok(None);
            }
        }
        let mut answer = cards.answer(role, group);
        if answer == Answer::No {
            bail!("{}", cardwork::no(role, group));
        }
        // The column's restrictions hold too: the stricter answer counts.
        if let Some(column) = guard.column()? {
            let limit = column.setup.rules.as_deref().map_or(Answer::Yes, |r| cardwork::limit(&r.cards, group));
            if limit == Answer::No {
                bail!("{}", cardwork::no(role, group).replacen("The user's rules don't", &format!("The {} column's rules don't", column.name), 1));
            }
            answer = answer.min(limit);
        }
        if new.is_some() || !uses(&msg).is_empty() {
            answer = Answer::Ask;
        }
        if let Some(id) = target(&msg).filter(|c| !is_new(c)) {
            let state = &self.projects.get(project).context("the project is closed")?.state;
            let c = state.cards.get(&id).with_context(|| format!("no card {id}"))?;
            let mine = id == own || c.parent.as_deref() == Some(own);
            // Its own move would end it, and another agent's card isn't pulled from under it.
            let moves = matches!(group, Group::Move | Group::Merge | Group::Remove);
            let busy = moves && c.agent_roles().into_iter().any(|r| self.agent_session(&id, r).is_some());
            if !mine && cards.every_card != Some(true) || busy {
                answer = answer.min(Answer::Ask);
            }
        }
        let store = self.store.clone();
        let dir = store.card_dir(project, own);
        if group == Group::Create {
            let mut w = Waiting::read(&dir);
            if w.run != run {
                (w.run, w.new_in_run) = (run, 0);
            }
            if w.new_in_run >= MAX_NEW {
                bail!("{MAX_NEW} new cards in one run is the most: end your turn, and tell the user in your report what is left");
            }
            w.new_in_run += 1;
            w.write(&dir)?;
        }
        if answer == Answer::Ask {
            let (name, text) = self.propose(project, own, role, msg)?;
            // Before the card says it changed: a command on the card itself waits for that.
            self.send(client, &DaemonMsg::Proposed { card: own.into(), name, text });
            self.count_waiting(project, own);
            return Ok(None);
        }
        if let ClientMsg::CreateCard { title, story, request, id, .. } = &msg {
            if id.is_some() {
                bail!("a card you make gets its number from TaskTrail: leave --id out");
            }
            let at = self.projects.get(project).map_or(0, |p| p.state.cards.values().filter(|c| c.parent.as_deref() == Some(own) && c.home_board == p.state.boards[0].id).count());
            let made = self.make_part(project, own, role, title, story, at)?;
            if let Some(request) = request {
                self.send(client, &DaemonMsg::CardCreated { project: project.into(), request: request.clone(), card: made });
            }
            return Ok(None);
        }
        if let Some(id) = target(&msg) {
            let text = self.describe(project, &msg);
            timeline(&store, project, &id, now(), "agent", &format!("the {} (on {own}): {text}", role.name()));
        }
        self.agent_acts = true;
        Ok(Some(msg))
    }

    /// A new card that is a part of `parent`: it takes its target and priority, and starts
    /// nothing. `at`: its place on To do.
    fn make_part(&mut self, project: &str, parent: &str, role: AgentRole, title: &str, story: &str, at: usize) -> Result<String> {
        let from = self.projects.get(project).and_then(|p| p.state.cards.get(parent)).cloned().with_context(|| format!("no card {parent}"))?;
        let was = std::mem::replace(&mut self.agent_acts, true);
        let made = self.create_card(project, title, story, None);
        self.agent_acts = was;
        let id = made?;
        self.edit_card(project, &id, |c| {
            c.parent = Some(parent.to_string());
            c.target = from.target.clone();
            c.priority = from.priority;
            true
        });
        self.edit_card(project, parent, |c| {
            c.parts.push(id.clone());
            true
        });
        let store = self.store.clone();
        let p = self.project_mut(project)?;
        let board = p.state.cards.get(&id).map(|c| c.home_board.clone()).unwrap_or_default();
        p.state.move_card(&id, &board, Some(at), now())?;
        store.save_boards(&p.state)?;
        let boards = p.state.boards.clone();
        self.notify(project, &[DaemonMsg::BoardsChanged { project: project.into(), boards }]);
        timeline(&store, project, &id, now(), "agent", &format!("made by the {} from {}", role.name(), from.code()));
        timeline(&store, project, parent, now(), "agent", &format!("the {} made {id}: {title}", role.name()));
        Ok(id)
    }

    /// What a message does, in a few words.
    fn describe(&self, project: &str, msg: &ClientMsg) -> String {
        use ClientMsg::*;
        let p = self.projects.get(project);
        let code = |c: &str| p.and_then(|p| p.state.cards.get(c)).map_or(c.to_string(), |c| c.code().to_string());
        let board = |b: &str| p.and_then(|p| p.state.board(b)).map_or(b.to_string(), |b| b.name.clone());
        let list = |l: &[String]| l.iter().map(|c| code(c)).collect::<Vec<_>>().join(", ");
        match msg {
            CreateCard { title, .. } => format!("New card: {title}"),
            UpdateCard { card, title, story, .. } => match (title, story) {
                (Some(t), None) => format!("Rename {}: {t}", code(card)),
                (Some(t), Some(_)) => format!("Rename {} to \"{t}\", and change its story", code(card)),
                _ => format!("Change the story of {}", code(card)),
            },
            SetCardTarget { card, target, .. } => match target {
                Some(t) => format!("{} heads to {t}", code(card)),
                None => format!("{} heads to no branch", code(card)),
            },
            SetCardPriority { card, priority, .. } => format!("{}: {} priority", code(card), priority.label()),
            SetCardSize { card, size, .. } => format!("{}: size {}", code(card), size.map_or("none", |s| s.label())),
            LinkCard { card, parent, needs, .. } => {
                let mut says = vec![];
                if let Some(p) = parent {
                    says.push(if p.is_empty() { "is part of no card".to_string() } else { format!("is part of {}", code(p)) });
                }
                if let Some(n) = needs {
                    says.push(if n.is_empty() { "needs no other card".to_string() } else { format!("needs {} first", list(n)) });
                }
                format!("{} {}", code(card), says.join(" and "))
            }
            MoveCard { card, board: b, .. } => format!("Move {} to {}", code(card), board(b)),
            MergeCard { card, board: b, .. } => format!("Merge {} into {}", code(card), board(b)),
            StartAgent { card, role, .. } => format!("Start the {} on {}", role.name(), code(card)),
            GiveAgent { card, agent, .. } => format!("Give {} to the {agent}", code(card)),
            StartWork { card, .. } => format!("Approve {} and start its work", code(card)),
            PrepareWork { card, .. } | Replan { card, .. } => format!("Plan {}", code(card)),
            SwitchAgent { card, provider, .. } => format!("Switch the agent of {} to {}", code(card), provider.name()),
            RunChecks { card, .. } => format!("Run the checks of {}", code(card)),
            RunDev { card, .. } => format!("Start the dev server of {}", code(card)),
            StopDev { card, .. } => format!("Stop the dev server of {}", code(card)),
            ArchiveCards { cards, .. } => format!("Archive {}", list(cards)),
            DeleteCard { card, .. } => format!("Delete {}", code(card)),
            _ => "Something TaskTrail can't name".into(),
        }
    }

    /// Puts a change on the card's list; its new card's name, and what the agent is told.
    fn propose(&mut self, project: &str, own: &str, role: AgentRole, msg: ClientMsg) -> Result<(Option<String>, String)> {
        let dir = self.store.card_dir(project, own);
        let mut w = Waiting::read(&dir);
        for u in uses(&msg) {
            if w.new_card(&u).is_none() && !w.made.contains_key(&u) {
                bail!("there is no {u}: `tasktrail task changes` lists what you proposed");
            }
        }
        // What it changes, as it was: applied later, it must not undo the user's own change.
        let (mut base, mut msg) = (None, msg);
        match &mut msg {
            ClientMsg::UpdateCard { card, story: Some(_), .. } => base = Some(self.store.read_story(project, card)),
            ClientMsg::MoveCard { card, .. } => base = self.projects.get(project).and_then(|p| p.state.cards.get(card.as_str())).map(|c| c.home_board.clone()),
            ClientMsg::CreateCard { title, request, id, .. } => {
                if id.is_some() {
                    bail!("a card you make gets its number from TaskTrail: leave --id out");
                }
                if title.trim().is_empty() {
                    bail!("a task needs a title");
                }
                *request = None;
            }
            _ => {}
        }
        let text = self.describe(project, &msg);
        let name = matches!(msg, ClientMsg::CreateCard { .. }).then(|| {
            w.last_new += 1;
            format!("new-{}", w.last_new)
        });
        w.last += 1;
        w.list.push(Change { id: w.last, from: role.name().to_string(), name: name.clone(), text: text.clone(), msg, base, problem: None });
        w.write(&dir)?;
        let named = name.as_ref().map(|n| format!(" as {n}")).unwrap_or_default();
        Ok((name, format!("Proposed{named}: {text}. It waits for the user; go on with your work.")))
    }

    /// A change to a card that is only proposed: made in the proposal. `None`: it waits on
    /// its own (a priority, a link).
    fn change_new(&mut self, project: &str, own: &str, name: &str, msg: &ClientMsg) -> Result<Option<String>> {
        let mut w = Waiting::read(&self.store.card_dir(project, own));
        if w.made.contains_key(name) {
            bail!("{name} is made by now: it is {}", w.made[name]);
        }
        let change = w.new_card(name).with_context(|| format!("there is no {name}: `tasktrail task changes` lists what you proposed"))?;
        let said = match msg {
            ClientMsg::UpdateCard { title: t, story: s, .. } => {
                edit(change, t.as_deref(), s.as_deref())?;
                format!("{name} changed in your proposal")
            }
            ClientMsg::DeleteCard { .. } => {
                w.drop_new(name);
                format!("{name} is off your proposal")
            }
            _ => return Ok(None),
        };
        w.write(&self.store.card_dir(project, own))?;
        Ok(Some(said))
    }

    fn save_waiting(&mut self, project: &str, card: &str, w: &Waiting) -> Result<()> {
        w.write(&self.store.card_dir(project, card))?;
        self.count_waiting(project, card);
        Ok(())
    }

    /// The card says how many wait, for its tile.
    fn count_waiting(&mut self, project: &str, card: &str) {
        let n = Waiting::read(&self.store.card_dir(project, card)).list.len() as u32;
        self.edit_card(project, card, |c| std::mem::replace(&mut c.changes, n) != n);
    }

    fn send_new_card(&mut self, client: ClientId, project: &str, own: &str, name: &str) {
        let mut w = Waiting::read(&self.store.card_dir(project, own));
        let made = w.made.get(name).cloned();
        if let Some(ClientMsg::CreateCard { title, story, .. }) = w.new_card(name).map(|c| c.msg.clone()) {
            let card = CardMeta { id: name.into(), title, has_story: !story.trim().is_empty(), home_board: "todo".into(), parent: Some(own.into()), ..Default::default() };
            self.send(client, &DaemonMsg::CardDetail { project: project.into(), card, story, plan: None, timeline: vec![], reports: vec![] });
            return;
        }
        let message = match made {
            Some(id) => format!("{name} is made by now: it is {id}"),
            None => format!("there is no {name}: `tasktrail task changes` lists what you proposed"),
        };
        self.send(client, &DaemonMsg::Error { message });
    }

    // --- the user's side -----------------------------------------------------------------

    pub(crate) fn on_changes_message(&mut self, client: ClientId, msg: ClientMsg) -> Result<()> {
        let (project, card) = match msg {
            ClientMsg::GetChanges { project, card } => (project, card),
            ClientMsg::ApplyChanges { project, card, ids } => {
                self.apply_changes(client, &project, &card, &ids)?;
                (project, card)
            }
            ClientMsg::EditChange { project, card, id, title, story } => {
                let mut w = Waiting::read(&self.store.card_dir(&project, &card));
                let c = w.list.iter_mut().find(|c| c.id == id).context("it is off the list")?;
                edit(c, title.as_deref(), story.as_deref())?;
                c.text = self.describe(&project, &c.msg);
                self.save_waiting(&project, &card, &w)?;
                (project, card)
            }
            ClientMsg::DropChanges { project, card, ids } => {
                let n = self.drop_changes(&project, &card, &ids)?;
                timeline(&self.store.clone(), &project, &card, now(), "changes", &format!("{n} proposed change{} dropped", if n == 1 { "" } else { "s" }));
                (project, card)
            }
            ClientMsg::SendBackChanges { project, card, comment, cols, rows } => {
                return self.send_back_changes(client, &project, &card, &comment, cols, rows);
            }
            _ => return Ok(()),
        };
        let list = Waiting::read(&self.store.card_dir(&project, &card)).list;
        self.send(client, &DaemonMsg::Changes { project, card, list });
        Ok(())
    }

    /// Empty `ids`: all of them. How many went.
    fn drop_changes(&mut self, project: &str, card: &str, ids: &[u32]) -> Result<usize> {
        let mut w = Waiting::read(&self.store.card_dir(project, card));
        let had = w.list.len();
        if ids.is_empty() {
            w.list.clear();
        } else {
            let names: Vec<String> = w.list.iter().filter(|c| ids.contains(&c.id)).filter_map(|c| c.name.clone()).collect();
            w.list.retain(|c| !ids.contains(&c.id));
            names.iter().for_each(|n| w.drop_new(n));
        }
        self.save_waiting(project, card, &w)?;
        Ok(had - w.list.len())
    }

    /// Applies the changes in the order given. One that doesn't fit any more stays on the
    /// list and says why, with those that need it; the rest goes through.
    fn apply_changes(&mut self, client: ClientId, project: &str, card: &str, ids: &[u32]) -> Result<()> {
        let dir = self.store.card_dir(project, card);
        let mut w = Waiting::read(&dir);
        let (mut done, mut placed) = (0, 0);
        for id in ids {
            let Some(at) = w.list.iter().position(|c| c.id == *id) else { continue };
            let change = w.list[at].clone();
            match self.apply_one(project, card, &change, &w.made, placed) {
                Ok(made) => {
                    if let (Some(name), Some(id)) = (change.name, made) {
                        w.made.insert(name, id);
                        placed += 1;
                    }
                    w.list.remove(at);
                    done += 1;
                }
                Err(e) => w.list[at].problem = Some(format!("{e:#}")),
            }
            // Each is kept as it is done: applied once, whatever happens to the next one.
            w.write(&dir)?;
        }
        self.save_waiting(project, card, &w)?;
        let left = w.list.iter().filter(|c| ids.contains(&c.id)).count();
        let s = |n: usize| if n == 1 { "" } else { "s" };
        let text = match left {
            0 => format!("{done} change{} applied", s(done)),
            _ => format!("{done} change{} applied; {left} didn't fit and stay{} on the list, each with why", s(done), if left == 1 { "s" } else { "" }),
        };
        timeline(&self.store.clone(), project, card, now(), "changes", &text);
        self.send(client, &DaemonMsg::Notice { text });
        Ok(())
    }

    fn apply_one(&mut self, project: &str, card: &str, change: &Change, made: &BTreeMap<String, String>, placed: usize) -> Result<Option<String>> {
        let msg = with_made(&change.msg, made)?;
        let role = AgentRole::custom(&change.from);
        match (&msg, &change.base) {
            (ClientMsg::CreateCard { title, story, .. }, _) => return self.make_part(project, card, role, title, story, placed).map(Some),
            (ClientMsg::UpdateCard { card, story: Some(_), .. }, Some(base)) if self.store.read_story(project, card) != *base => {
                bail!("the story was changed since: look at it, and send this back or drop it");
            }
            (ClientMsg::MoveCard { card, .. }, Some(base)) => {
                let home = self.projects.get(project).and_then(|p| p.state.cards.get(card)).map(|c| c.home_board.clone());
                if home.as_ref().is_some_and(|h| h != base) {
                    bail!("the card was moved since, to {}", self.board_name(project, &home.unwrap_or_default()));
                }
            }
            _ => {}
        }
        let about = target(&msg);
        if let Some(id) = &about {
            if !self.projects.get(project).is_some_and(|p| p.state.cards.contains_key(id)) {
                bail!("{id} isn't on the board any more");
            }
        }
        let text = self.describe(project, &msg);
        self.apply_problem = None;
        let was = std::mem::replace(&mut self.agent_acts, true);
        self.applying = true;
        let _ = self.on_message(APPLYING, msg);
        self.applying = false;
        self.agent_acts = was;
        if let Some(problem) = self.apply_problem.take() {
            bail!("{problem}");
        }
        if let Some(id) = about.filter(|id| id != card) {
            timeline(&self.store.clone(), project, &id, now(), "agent", &format!("{text} (proposed by the {} on {card})", change.from));
        }
        Ok(None)
    }

    /// An answer to [`APPLYING`]: what went wrong, if it did.
    pub(crate) fn note_apply(&mut self, msg: &DaemonMsg) {
        let problem = match msg {
            DaemonMsg::Error { message } => message.clone(),
            DaemonMsg::MergeChoice { .. } => "its branch holds other work too: move the card yourself (m) and choose what the merge brings".into(),
            _ => return,
        };
        // It went on in the background (a merge, a worktree) and failed after the list was
        // done: said on the board.
        if !self.applying {
            return self.broadcast_ui(&DaemonMsg::Error { message: problem });
        }
        self.apply_problem.get_or_insert(problem);
    }

    /// The list goes back to the agent that made it, with the user's comment.
    fn send_back_changes(&mut self, client: ClientId, project: &str, card: &str, comment: &str, cols: u16, rows: u16) -> Result<()> {
        let w = Waiting::read(&self.store.card_dir(project, card));
        let from = w.list.last().map(|c| AgentRole::custom(&c.from)).context("there is nothing to send back")?;
        let c = self.projects.get(project).and_then(|p| p.state.cards.get(card)).cloned().with_context(|| format!("no card {card}"))?;
        let list = w.list.iter().map(|c| format!("- {}{}", c.name.as_ref().map(|n| format!("{n}: ")).unwrap_or_default(), c.text)).collect::<Vec<_>>().join("\n");
        let note = format!("The user sent back the changes you proposed: {}\n\nThis is what you proposed. It is off the list now: propose again what should stand.\n{list}", comment.trim());
        let running = self.agent_session(card, from).filter(|id| !self.stopped_agents.contains(id));
        if running.is_none() {
            // Refused where it can't run: then the list stays.
            if from.is_custom() && c.home_board != from.board() {
                self.give_card(project, card, from.name(), &note, false)?;
            } else {
                self.followups.insert((card.to_string(), from), note.clone());
            }
        }
        self.drop_changes(project, card, &[])?;
        timeline(&self.store.clone(), project, card, now(), "changes", &format!("sent back to the {}: {}", from.name(), comment.trim()));
        self.send(client, &DaemonMsg::Changes { project: project.into(), card: card.into(), list: vec![] });
        match running {
            Some(id) => self.queue_followup(&id, note),
            None => self.on_agent_message(client, ClientMsg::StartAgent { project: project.into(), card: card.into(), role: from, cols, rows }),
        }
        Ok(())
    }

    // --- links ---------------------------------------------------------------------------

    /// Makes a card a part of another (`""`: of none), and says what it needs first.
    pub(crate) fn link_card(&mut self, project: &str, card: &str, parent: Option<&str>, needs: Option<&[String]>) -> Result<()> {
        let cards = &self.projects.get(project).with_context(|| format!("no project {project}"))?.state.cards;
        let c = cards.get(card).with_context(|| format!("no card {card}"))?;
        for other in parent.iter().filter(|p| !p.is_empty()).copied().chain(needs.unwrap_or_default().iter().map(String::as_str)) {
            if !cards.contains_key(other) {
                bail!("no card {other}");
            }
            if other == card {
                bail!("{card} can't be linked to itself");
            }
        }
        let mut up = parent.filter(|p| !p.is_empty()).map(str::to_string);
        while let Some(p) = up {
            if p == card {
                bail!("that would make {card} a part of itself");
            }
            up = cards.get(&p).and_then(|c| c.parent.clone());
        }
        let mut next: Vec<String> = needs.unwrap_or_default().to_vec();
        let mut seen = std::collections::HashSet::new();
        while let Some(n) = next.pop() {
            if n == card {
                bail!("{card} would have to wait for itself");
            }
            if seen.insert(n.clone()) {
                next.extend(cards.get(&n).map(|c| c.needs.clone()).unwrap_or_default());
            }
        }
        let old = c.parent.clone();
        if let Some(p) = parent {
            let new = Some(p.to_string()).filter(|p| !p.is_empty());
            if old != new {
                if let Some(old) = old {
                    self.edit_card(project, &old, |c| {
                        c.parts.retain(|x| x != card);
                        true
                    });
                }
                if let Some(new) = &new {
                    self.edit_card(project, new, |c| {
                        c.parts.push(card.to_string());
                        true
                    });
                }
            }
            self.edit_card(project, card, |c| {
                c.parent = new;
                true
            });
            self.retag_worktree(project, card);
        }
        // Always one change of the card itself: it confirms the command.
        self.edit_card(project, card, |c| {
            if let Some(n) = needs {
                c.needs = n.to_vec();
            }
            true
        });
        timeline(&self.store.clone(), project, card, now(), "linked", "");
        Ok(())
    }

    /// A deleted card's links go with it.
    pub(crate) fn unlink_deleted(&mut self, project: &str, card: &str) {
        let Some(p) = self.projects.get(project) else { return };
        let ids: Vec<String> =
            p.state.cards.values().filter(|c| c.parent.as_deref() == Some(card) || c.parts.iter().chain(&c.needs).any(|x| x == card)).map(|c| c.id.clone()).collect();
        for id in ids {
            self.edit_card(project, &id, |c| {
                if c.parent.as_deref() == Some(card) {
                    c.parent = None;
                }
                c.parts.retain(|x| x != card);
                c.needs.retain(|x| x != card);
                true
            });
        }
    }
}

/// The user's (or the agent's own) new words for a proposed card or change.
fn edit(change: &mut Change, new_title: Option<&str>, new_story: Option<&str>) -> Result<()> {
    if new_title.is_some_and(|t| t.trim().is_empty()) {
        bail!("a task needs a title");
    }
    match &mut change.msg {
        ClientMsg::CreateCard { title, story, .. } => {
            if let Some(t) = new_title {
                *title = t.trim().to_string();
                change.text = format!("New card: {title}");
            }
            if let Some(s) = new_story {
                *story = s.to_string();
            }
        }
        ClientMsg::UpdateCard { title, story, .. } => {
            if let (Some(t), Some(title)) = (new_title, title.as_mut()) {
                *title = t.trim().to_string();
            }
            if let (Some(s), Some(story)) = (new_story, story.as_mut()) {
                *story = s.to_string();
            }
        }
        _ => bail!("only a card's title and story can be edited: drop this one, or send the list back"),
    }
    change.problem = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(card: &str, needs: &[&str]) -> ClientMsg {
        ClientMsg::LinkCard { project: "p".into(), card: card.into(), parent: None, needs: Some(needs.iter().map(|n| n.to_string()).collect()) }
    }

    #[test]
    fn new_cards_get_their_names_once_made() {
        assert!(is_new("new-1") && !is_new("new-") && !is_new("new-x") && !is_new("TT-1"));
        let msg = link("new-2", &["new-1", "TT-4"]);
        assert_eq!(uses(&msg), ["new-2", "new-1"]);
        let mut made = BTreeMap::from([("new-1".to_string(), "TT-20".to_string())]);
        assert!(with_made(&msg, &made).unwrap_err().to_string().contains("new-2"));
        made.insert("new-2".into(), "TT-21".into());
        assert_eq!(with_made(&msg, &made).unwrap(), link("TT-21", &["TT-20", "TT-4"]));
        // A title that looks like a name is left as it is.
        let titled = ClientMsg::CreateCard { project: "p".into(), title: "new-1".into(), story: "new-1".into(), request: None, id: None };
        assert_eq!(with_made(&titled, &made).unwrap(), titled);
    }

    #[test]
    fn what_isnt_known_is_the_users() {
        let boards = vec![];
        let of = |m: &ClientMsg| asks(m, "TT-1", &boards);
        assert_eq!(of(&ClientMsg::Shutdown), Asks::Does(Group::Never));
        assert_eq!(of(&ClientMsg::SetCardGate { project: "p".into(), card: "TT-1".into(), gate: None }), Asks::Does(Group::Never));
        assert_eq!(of(&ClientMsg::AddLogged { project: "p".into(), card: "TT-1".into(), minutes: 1 }), Asks::Does(Group::Never));
        assert_eq!(of(&ClientMsg::ApplyChanges { project: "p".into(), card: "TT-1".into(), ids: vec![1] }), Asks::Does(Group::Never));
        assert_eq!(of(&ClientMsg::RunChecks { project: "p".into(), card: "TT-1".into() }), Asks::Open);
        assert_eq!(of(&ClientMsg::RunChecks { project: "p".into(), card: "TT-2".into() }), Asks::Does(Group::Run));
        assert_eq!(of(&link("TT-1", &[])), Asks::Does(Group::Edit));
    }
}

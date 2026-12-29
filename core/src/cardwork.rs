//! Working on cards (PLAN.md, 45.5): what an agent may do to cards with `tasktrail task`.
//! One choice, `work`, says it for all of it; the fine settings change single groups. The
//! hook asks [`refused`] first; the daemon decides each message by [`Resolved::answer`].

use serde::{Deserialize, Serialize};

use crate::model::{AgentRole, Board, BoardId, CardId, CardMeta};

/// What a command does to cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Group {
    /// List, show, find, wait: always.
    Look,
    /// New cards.
    Create,
    /// Title, story, priority, size, target, links.
    Edit,
    /// To another column (not into a branch).
    Move,
    /// Agents, checks and dev servers on other cards.
    Run,
    /// Into a branch.
    Merge,
    /// Archive and delete.
    Remove,
    /// The user's alone: gates, accepting findings, logged time, imports, settings.
    Never,
}

impl Group {
    /// The groups with a setting, in the order they are shown.
    pub const SET: [Group; 6] = [Group::Create, Group::Edit, Group::Move, Group::Run, Group::Merge, Group::Remove];

    pub fn label(self) -> &'static str {
        match self {
            Group::Look => "Look at cards",
            Group::Create => "Make new cards",
            Group::Edit => "Change cards",
            Group::Move => "Move cards",
            Group::Run => "Start agents on cards",
            Group::Merge => "Merge cards",
            Group::Remove => "Archive or delete cards",
            Group::Never => "The user's alone",
        }
    }

    /// Never without asking the user.
    pub fn asks_at_most(self) -> bool {
        matches!(self, Group::Run | Group::Merge | Group::Remove)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Answer {
    #[default]
    No,
    /// It goes on the list the user approves.
    Ask,
    Yes,
}

impl Answer {
    pub fn label(self) -> &'static str {
        match self {
            Answer::No => "no",
            Answer::Ask => "proposes, I approve",
            Answer::Yes => "yes",
        }
    }
}

/// The one choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Work {
    Looks,
    Proposes,
    Does,
}

impl Work {
    pub const ALL: [Work; 3] = [Work::Looks, Work::Proposes, Work::Does];

    pub fn label(self) -> &'static str {
        match self {
            Work::Looks => "only looks",
            Work::Proposes => "proposes, I approve",
            Work::Does => "does it itself",
        }
    }

    /// Agents the user adds propose; TaskTrail's own only look.
    pub fn default_for(role: AgentRole) -> Work {
        if role.is_custom() { Work::Proposes } else { Work::Looks }
    }

    fn answer(self, group: Group) -> Answer {
        match (self, group) {
            (Work::Looks, _) | (Work::Proposes, Group::Run | Group::Merge | Group::Remove) => Answer::No,
            (Work::Proposes, _) => Answer::Ask,
            (Work::Does, g) if g.asks_at_most() => Answer::Ask,
            (Work::Does, _) => Answer::Yes,
        }
    }
}

/// The `[….cards]` part of an agent's rules. One left out follows `work`, and `work` left
/// out is the default (in a project's file: what all projects have).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CardWork {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<Work>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub create: Option<Answer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edit: Option<Answer>,
    #[serde(rename = "move", skip_serializing_if = "Option::is_none")]
    pub moves: Option<Answer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run: Option<Answer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge: Option<Answer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remove: Option<Answer>,
    /// "Yes" counts for every card; else only for its own card and that card's parts, and
    /// it proposes for the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub every_card: Option<bool>,
}

impl CardWork {
    /// No setting; a const, for the empty rules.
    pub const NONE: CardWork = CardWork { work: None, create: None, edit: None, moves: None, run: None, merge: None, remove: None, every_card: None };

    pub fn is_empty(&self) -> bool {
        *self == CardWork::NONE
    }

    /// The setting of one group; `None` for a group without one.
    pub fn group_mut(&mut self, group: Group) -> Option<&mut Option<Answer>> {
        Some(match group {
            Group::Create => &mut self.create,
            Group::Edit => &mut self.edit,
            Group::Move => &mut self.moves,
            Group::Run => &mut self.run,
            Group::Merge => &mut self.merge,
            Group::Remove => &mut self.remove,
            Group::Look | Group::Never => return None,
        })
    }

    fn group(&self, group: Group) -> Option<Answer> {
        match group {
            Group::Create => self.create,
            Group::Edit => self.edit,
            Group::Move => self.moves,
            Group::Run => self.run,
            Group::Merge => self.merge,
            Group::Remove => self.remove,
            Group::Look | Group::Never => None,
        }
    }

    /// Whether single groups are set on their own.
    pub fn is_fine(&self) -> bool {
        self.every_card.is_some() || Group::SET.iter().any(|g| self.group(*g).is_some())
    }

    /// This one, with `base`'s where it leaves one out. A `work` of its own starts anew.
    pub fn over(&self, base: &CardWork) -> CardWork {
        if self.work.is_some() {
            return self.clone();
        }
        CardWork {
            work: base.work,
            create: self.create.or(base.create),
            edit: self.edit.or(base.edit),
            moves: self.moves.or(base.moves),
            run: self.run.or(base.run),
            merge: self.merge.or(base.merge),
            remove: self.remove.or(base.remove),
            every_card: self.every_card.or(base.every_card),
        }
    }

    pub fn work_of(&self, role: AgentRole) -> Work {
        self.work.unwrap_or(Work::default_for(role))
    }

    pub fn answer(&self, role: AgentRole, group: Group) -> Answer {
        match group {
            Group::Look => Answer::Yes,
            Group::Never => Answer::No,
            g => {
                let a = self.group(g).unwrap_or_else(|| self.work_of(role).answer(g));
                if g.asks_at_most() { a.min(Answer::Ask) } else { a }
            }
        }
    }

    /// Whether it may do anything but look.
    pub fn works(&self, role: AgentRole) -> bool {
        Group::SET.iter().any(|g| self.answer(role, *g) != Answer::No)
    }

    /// What it may do, for a line under a form: "Proposes changes to cards; you approve."
    pub fn says(&self, role: AgentRole) -> &'static str {
        let any = |a| Group::SET.iter().any(|g| self.answer(role, *g) == a);
        match (any(Answer::Yes), any(Answer::Ask)) {
            (true, _) => "It may change cards itself.",
            (false, true) => "It may propose new cards and changes; you approve them.",
            _ => "It only looks at cards.",
        }
    }
}

/// What a `tasktrail task <args>` command does. `None`: there is no such command.
fn group_of(args: &[String]) -> Option<Group> {
    let mut words = args.iter();
    let sub = loop {
        match words.next()?.as_str() {
            "--project" => {
                words.next();
            }
            "-h" | "--help" | "-V" => return Some(Group::Look),
            w if w.starts_with('-') => {}
            w => break w,
        }
    };
    let has = |flag: &str| args.iter().any(|a| a == flag || a.starts_with(&format!("{flag}=")));
    if has("--help") || has("-h") {
        return Some(Group::Look);
    }
    Some(match sub {
        "list" | "ls" | "show" | "find" | "time" | "log" | "wait" | "changes" | "help" => Group::Look,
        "findings" if has("--accept") => Group::Never,
        "findings" => Group::Look,
        "add" => Group::Create,
        "edit" | "priority" | "target" | "link" => Group::Edit,
        "move" if has("--merge") => Group::Merge,
        "move" => Group::Move,
        "plan" | "approve" | "agent" | "switch" | "checks" | "dev" => Group::Run,
        "delete" if has("--force") => Group::Never,
        "delete" | "archive" => Group::Remove,
        "gate" | "logged" | "import" => Group::Never,
        _ => return None,
    })
}

/// Whether the table knows the command: a test asks it for every one there is.
pub fn is_known(sub: &str) -> bool {
    group_of(&[sub.to_string()]).is_some()
}

/// The name of a card that is only proposed yet: `new-1`.
pub fn is_new(card: &str) -> bool {
    card.strip_prefix("new-").is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

/// A column's limit on one group of actions (PLAN-47): what it leaves out is no limit.
pub fn limit(cards: &CardWork, group: Group) -> Answer {
    let set = cards.group(group).or_else(|| cards.work.filter(|_| Group::SET.contains(&group)).map(|w| w.answer(group)));
    set.unwrap_or(Answer::Yes)
}

/// The group a column turns off that `tasktrail task <args>` needs.
pub fn off_here(cards: &CardWork, args: &[String]) -> Option<Group> {
    let group = group_of(args)?;
    let sub = args.iter().find(|a| !a.starts_with('-')).map(String::as_str).unwrap_or_default();
    let off = match (group, sub) {
        (Group::Run, "checks" | "dev") => false,
        (_, "edit" | "delete") if args.iter().any(|a| is_new(a)) => false,
        (Group::Move, _) => limit(cards, Group::Move) == Answer::No && limit(cards, Group::Merge) == Answer::No,
        _ => limit(cards, group) == Answer::No,
    };
    off.then_some(group)
}

/// Why the hook stops `tasktrail task <args>` for this agent; `None`: the daemon decides.
pub fn refused(cards: &CardWork, role: AgentRole, args: &[String]) -> Option<String> {
    let Some(group) = group_of(args) else {
        // Only `tasktrail task`: it prints its help.
        return (!args.is_empty()).then(|| "TaskTrail has no such command: `tasktrail task --help` lists them.".to_string());
    };
    let sub = args.iter().find(|a| !a.starts_with('-')).map(String::as_str).unwrap_or_default();
    // Its own card's checks and dev server are its own business; and where a card is moved
    // to says whether that merges it. The daemon knows both.
    let may = match (group, sub) {
        (Group::Run, "checks" | "dev") => true,
        // Its own proposal, to change or take back.
        (_, "edit" | "delete") if args.iter().any(|a| is_new(a)) => true,
        (Group::Move, _) => cards.answer(role, Group::Move) != Answer::No || cards.answer(role, Group::Merge) != Answer::No,
        _ => cards.answer(role, group) != Answer::No,
    };
    (!may).then(|| no(role, group))
}

/// What an agent is told that may not.
pub fn no(role: AgentRole, group: Group) -> String {
    let what = match group {
        Group::Never => return "That is the user's alone: ask them, in your report or with `tasktrail agent stay`.".into(),
        Group::Look => "look at cards",
        Group::Create => "make cards",
        Group::Edit => "change cards",
        Group::Move => "move cards",
        Group::Run => "start agents, checks or dev servers on cards",
        Group::Merge => "merge cards",
        Group::Remove => "archive or delete cards",
    };
    format!("The user's rules don't let the {} {what}. Looking is allowed (`tasktrail task list`, `show`, `find`); say what you would do in what you send.", role.name())
}

/// The part of a prompt that says how to work on cards; `None` for one that only looks.
pub fn prompt_line(exe: &str, cards: &CardWork, role: AgentRole) -> Option<String> {
    if !cards.works(role) {
        return None;
    }
    let list = |a: Answer| Group::SET.iter().filter(|g| cards.answer(role, **g) == a).map(|g| g.label().to_lowercase()).collect::<Vec<_>>().join(", ");
    let mut out = format!(
        "You may work on TaskTrail's cards with `{exe} task` (`{exe} task --help` lists the commands: add, edit, link, move and more; `{exe} task list` and `show` to look). \
         A card you add becomes a part of this task; order parts with `{exe} task link <card> --needs <card>`."
    );
    let (asks, yes) = (list(Answer::Ask), list(Answer::Yes));
    if !asks.is_empty() {
        out.push_str(&format!(
            " These wait for the user's approval, and you go on without waiting: {asks}. A proposed card is `new-1`, `new-2`, …: use that name in your next commands, and `{exe} task changes` lists what waits."
        ));
    }
    if !yes.is_empty() {
        let which = if cards.every_card == Some(true) { "" } else { " (on this task and its parts; on other cards they wait for the user's approval)" };
        out.push_str(&format!(" These happen at once: {yes}{which}."));
    }
    Some(out)
}

/// What a card's links say on its tile: `2/5 parts done · needs TT-13`. `None`: nothing.
pub fn links_line(card: &CardMeta, done: impl Fn(&str) -> bool) -> Option<String> {
    let mut says = vec![];
    if !card.parts.is_empty() {
        says.push(format!("{}/{} parts done", card.parts.iter().filter(|p| done(p)).count(), card.parts.len()));
    }
    let open: Vec<&str> = card.needs.iter().map(String::as_str).filter(|n| !done(n)).collect();
    if !open.is_empty() {
        says.push(format!("needs {}", open.join(", ")));
    }
    (!says.is_empty()).then(|| says.join(" · "))
}

/// The parts that go along when the user moves `card` to `to` (PLAN.md, 47): on the way
/// forward those behind that column, on the way back those past it. A part that is further
/// in the direction of the move already stays, so approved work isn't pulled back.
pub fn parts_to_move<'a>(boards: &[Board], card: &CardMeta, to: &str, get: impl Fn(&str) -> Option<&'a CardMeta>) -> Vec<CardId> {
    let place = |id: &str| boards.iter().position(|b| b.id == id);
    let (Some(from), Some(target)) = (place(&card.home_board), place(to)) else { return vec![] };
    let goes = |c: &CardMeta| place(&c.home_board).is_some_and(|at| if target > from { at < target } else { target < from && at > target });
    card.parts.iter().filter(|id| get(id).is_some_and(goes)).cloned().collect()
}

/// The column all of a card's parts are on, when that is one column and the card isn't there:
/// it goes there too. Parts no longer on the board (archived) don't count.
pub fn parts_column<'a>(card: &CardMeta, get: impl Fn(&str) -> Option<&'a CardMeta>) -> Option<BoardId> {
    let mut at = card.parts.iter().filter_map(|id| get(id)).map(|c| &c.home_board);
    let first = at.next()?;
    (at.all(|b| b == first) && *first != card.home_board).then(|| first.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_groups_cards_move_the_way_its_parent_does() {
        use crate::model::{ProjectMeta, PLANNING, READY, REVIEW, TODO, WIP};
        use crate::project::ProjectState;
        let meta = ProjectMeta { id: "p".into(), name: "r".into(), repo_path: "/r".into(), origin: None, created_at: 0, settings: Default::default(), last_prefix: None, last_source: None, last_env: None, worktree_tags: Default::default() };
        let mut p = ProjectState::new(meta);
        let ids: Vec<CardId> = (0..4).map(|i| p.create_card(&format!("c{i}"), 0).unwrap().id).collect();
        let (top, parts) = (ids[0].clone(), ids[1..].to_vec());
        p.cards.get_mut(&top).unwrap().parts = parts.clone();
        for (id, at) in ids.iter().zip([PLANNING, TODO, REVIEW, READY]) {
            p.move_card(id, at, None, 0).unwrap();
        }
        let moved = |p: &ProjectState, to: &str| parts_to_move(&p.boards, &p.cards[&top], to, |id| p.cards.get(id));
        assert_eq!(moved(&p, WIP), parts[..1], "those further on stay");
        assert_eq!(moved(&p, READY), parts[..2]);
        assert_eq!(moved(&p, TODO), parts[1..], "back: those past it");
        assert!(moved(&p, PLANNING).is_empty() && moved(&p, "gone").is_empty());

        let column = |p: &ProjectState| parts_column(&p.cards[&top], |id| p.cards.get(id));
        assert_eq!(column(&p), None, "they are on three columns");
        for id in &parts {
            p.move_card(id, READY, None, 0).unwrap();
        }
        assert_eq!(column(&p).as_deref(), Some(READY));
        p.move_card(&top, READY, None, 0).unwrap();
        assert_eq!(column(&p), None, "it is there");
        for id in &parts {
            p.delete_card(id).unwrap();
        }
        assert_eq!(column(&p), None, "no part left on the board");
    }

    fn words(s: &str) -> Vec<String> {
        s.split(' ').map(str::to_string).collect()
    }

    #[test]
    fn the_one_choice_sets_every_group() {
        let mine = AgentRole::custom("Splitter");
        let row = |c: &CardWork, role| Group::SET.map(|g| c.answer(role, g));
        use Answer::*;
        assert_eq!(row(&CardWork::NONE, AgentRole::Worker), [No; 6]);
        assert_eq!(row(&CardWork::NONE, mine), [Ask, Ask, Ask, No, No, No]);
        let does = CardWork { work: Some(Work::Does), ..Default::default() };
        assert_eq!(row(&does, mine), [Yes, Yes, Yes, Ask, Ask, Ask]);
        // Never more than ask, whatever the file says.
        let all = CardWork { merge: Some(Yes), run: Some(Yes), remove: Some(Yes), ..does.clone() };
        assert_eq!(row(&all, mine), [Yes, Yes, Yes, Ask, Ask, Ask]);
        // A project's own choice starts anew; without one it only changes what it says.
        let looks = CardWork { work: Some(Work::Looks), ..Default::default() };
        assert_eq!(row(&looks.over(&all), mine), [No; 6]);
        let less = CardWork { create: Some(No), ..Default::default() };
        assert_eq!(row(&less.over(&does), mine), [No, Yes, Yes, Ask, Ask, Ask]);
    }

    #[test]
    fn the_hook_stops_what_is_surely_refused() {
        let (worker, mine) = (AgentRole::Worker, AgentRole::custom("Splitter"));
        let none = CardWork::NONE;
        let ok = |role, s: &str| refused(&none, role, &words(s)).is_none();
        for look in ["list", "show TT-1", "--json show TT-1", "--project x find TT-1", "findings TT-1", "edit --help", "checks TT-1", "dev TT-1 start", "delete new-1 --yes"] {
            assert!(ok(worker, look), "{look}");
        }
        for no in ["add x", "edit TT-1 --title x", "--project x delete TT-1 --yes", "agent TT-1 worker", "gate TT-1 warn", "findings TT-1 --accept F1", "frobnicate"] {
            assert!(!ok(worker, no), "{no}");
        }
        for asks in ["add x", "edit TT-1 --title x", "link TT-1 --needs TT-2", "move TT-1 review"] {
            assert!(ok(mine, asks), "{asks}");
        }
        for no in ["delete TT-1 --yes", "move TT-1 develop --merge whole", "logged TT-1 5", "import TK-1"] {
            assert!(!ok(mine, no), "{no}");
        }
    }
}

//! Ready-made agents (PLAN.md, 45): a name, a job and permissions each, nothing else. Giving
//! one to a card adds it to the user's rules, where it is like any other agent of theirs.

use crate::cardwork::{CardWork, Work};
use crate::permissions::Permissions;
use crate::rules::{CustomAgent, RoleRules, NO_COLUMN};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadyMade {
    pub name: &'static str,
    /// What it does, in a few words.
    pub hint: &'static str,
    pub job: &'static str,
    /// What it does to cards.
    pub work: Work,
}

pub const ALL: [ReadyMade; 6] = [
    ReadyMade {
        name: "Splitter",
        hint: "splits a task into smaller ones",
        job: "Split this task into smaller ones that can each be planned, built and merged alone, in the order they should be done. Read the code first, so that the parts follow how it is built. \
              Make a card for each part: a short title, and a story that says what is to be done and how one sees it is done, so that it reads without this task. \
              Link a part to the ones it really needs first, and to no others. Two to seven parts are usual; if the task is small enough already, make none and say so. \
              Leave this task's own story as it is. Send a report of a few lines: the parts, and what you left out.",
        work: Work::Proposes,
    },
    ReadyMade {
        name: "Story writer",
        hint: "writes the story: what, why, when done",
        job: "Write this task's story so that a developer who knows the code, but not the talk behind it, can start: what is wanted and why, what it must do, what it leaves out, and how one sees it is done. \
              Read the code it touches first. Keep every fact the story has now; where something isn't known, write it as an open question and don't make it up. Change the story of this card. Send the open questions as your report.",
        work: Work::Proposes,
    },
    ReadyMade {
        name: "Estimator",
        hint: "sets the size, and says why",
        job: "Say how big this task is: S (an hour or two), M (up to a day), L (a few days) or XL (more: it should be split). Read the code it touches to find out. \
              Set the card's size with `task edit <card> --size`, and send as your report what makes it that big and what could make it bigger.",
        work: Work::Proposes,
    },
    ReadyMade {
        name: "Board tidier",
        hint: "finds doubles, old cards and wrong priorities",
        job: "Look through the cards of To do and Planning, and at this card's story for what the user cares about now. Find cards that say the same thing twice, that the code shows are done already, that have a title nobody understands, or whose priority doesn't fit. \
              Change titles, priorities and links where it is clear. Don't move or change a card that an agent works on. Send as your report what you changed and which cards the user should delete, each with the reason.",
        work: Work::Proposes,
    },
    ReadyMade {
        name: "Researcher",
        hint: "finds out how, and reports",
        job: "Find out what is needed to do this task: where the code it touches is, how that works now, what could go wrong, and which ways there are to do it. \
              Say which way you would take and why. Send that as your report, with files and lines. Don't write a step-by-step plan: the Planner does that.",
        work: Work::Looks,
    },
    ReadyMade {
        name: "Helper",
        hint: "does what your note says",
        job: "Do what the user's note for this run asks, and nothing more. If there is no note, or it isn't clear, ask the user with `agent stay`. \
              Send what you found or did as your report.",
        work: Work::Proposes,
    },
];

pub fn find(name: &str) -> Option<&'static ReadyMade> {
    ALL.iter().find(|a| a.name.eq_ignore_ascii_case(name.trim()))
}

impl ReadyMade {
    /// The agent as it goes into the rules: with no column of its own.
    pub fn agent(&self) -> CustomAgent {
        CustomAgent {
            name: self.name.into(),
            after: NO_COLUMN.into(),
            rules: RoleRules { job: self.job.into(), permissions: Permissions::for_new_agent(), cards: CardWork { work: Some(self.work), ..Default::default() }, ..Default::default() },
            ..Default::default()
        }
    }
}

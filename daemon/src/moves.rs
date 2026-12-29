//! Agents move their cards (PLAN.md, 23.4): `tasktrail agent done | approve | stay | send-back`.
//!
//! TaskTrail checks an event against the board's moves (the agent's `moves` in the rules)
//! when it arrives and answers the agent at once; the move itself happens when the agent's
//! turn ends, so an agent is never stopped in the middle of its turn. A board's
//! `on_arrival` setting starts its agent when a card arrives there by TaskTrail's doing:
//! its branch was made, or an agent moved it.

use anyhow::{bail, Context, Result};
use tasktrail_core::findings;
use tasktrail_core::model::{now, AgentRole, BranchNeed, CardStage, Verdict, PLANNING, READY, WIP};
use tasktrail_core::naming::{self, BranchParts};
use tasktrail_core::rules::{self, Arrival, Moves, RulesRole};
use tasktrail_proto::{AgentAction, DaemonMsg, SessionId};
use tasktrail_setup::Choice;
use tracing::{info, warn};

use crate::agents::{AgentLink, Started};
use crate::projects::timeline;
use crate::state::{ClientId, Daemon, Event};
use crate::work::WorkEvent;

/// The terminal size of an agent started by TaskTrail; a window that opens it resizes it.
const AUTO_COLS: u16 = 120;
const AUTO_ROWS: u16 = 30;

impl Daemon {
    /// An agent's `tasktrail agent …`: checked now, answered with what will happen.
    pub(crate) fn on_agent_event(&mut self, client: ClientId, session: &SessionId, action: AgentAction, stamp: Option<u64>) {
        if let AgentAction::Ask { to, question } = &action {
            return self.on_ask(client, session, to, question);
        }
        if !self.ask_gate(client, session, &action, stamp) {
            self.answer_agent(client, session, action, stamp, None);
        }
    }

    /// `gate`: what git says about the worktree, for the requests that depend on it.
    pub(crate) fn answer_agent(&mut self, client: ClientId, session: &SessionId, action: AgentAction, stamp: Option<u64>, gate: Option<&crate::gate::GateFacts>) {
        let verdict = matches!(action, AgentAction::Done | AgentAction::Approve | AgentAction::SendBack { .. });
        let tested = matches!(action, AgentAction::Tested { .. });
        let (ok, text) = match self.accept_agent_event(session, action, gate) {
            Ok(text) => (true, text),
            Err(e) => (false, format!("{e:#}")),
        };
        self.send(client, &DaemonMsg::AgentAnswer { ok, text });
        if ok && tested {
            // The browser is free for the next Reviewer.
            self.browser_asked.remove(session);
            self.refresh_browser();
            self.pump_queue();
        }
        if ok && verdict {
            self.late_verdict(session, stamp);
        }
    }

    /// A verdict the agent gave before its turn ended but that arrived after (PLAN-34
    /// 34.3.5, pick 7): it counts as if it had come first, the "needs you" goes and the card
    /// moves on. If the user typed in the session meanwhile, it is only a note.
    fn late_verdict(&mut self, session: &SessionId, stamp: Option<u64>) {
        let Some(stamp) = stamp else { return };
        let Some(nv) = self.no_verdict.get(session).cloned() else { return };
        if nv.stop.is_none_or(|stop| stamp >= stop) {
            return;
        }
        self.no_verdict.remove(session);
        let Some(link) = self.agent_links.get(session).cloned() else { return };
        let who = link.role.name();
        let at = now();
        if nv.user_acted {
            self.set_pending(session, None);
            timeline(&self.store, &link.project, &link.card, at, "agent", &format!("the {who}'s verdict came after its turn ended, and you had answered it meanwhile: nothing moves"));
            self.notify(&link.project, &[DaemonMsg::Notice { text: format!("{}'s {who} gave its verdict late; you answered it meanwhile, so the card stays", link.card) }]);
            return;
        }
        info!(card = link.card, role = who, "a verdict came after the turn's end: it counts");
        tasktrail_core::metrics::line("late_verdict", 0, format_args!("card={} role={who}", link.card));
        timeline(&self.store, &link.project, &link.card, at, "agent", &format!("the {who}'s verdict came just after its turn ended: it counts"));
        self.set_waits(&link.project, &link.card, None);
        self.carry_out_event(session);
    }

    /// The moves the user allows a board's agent, from the rules files.
    pub(crate) fn moves_of(&self, project: &str, role: AgentRole) -> Moves {
        let role: RulesRole = role;
        let data = self.store.data_dir();
        let global = rules::read_global(data).unwrap_or_else(|e| {
            warn!("the agent rules don't read: {e:#}");
            rules::RulesFile::defaults()
        });
        let own = rules::read(&rules::project_path(data, project)).ok().flatten();
        rules::merge(&global, own.as_ref(), role).moves(role)
    }

    /// The agent that works on a board of the project.
    pub(crate) fn role_of_board(&self, project: &str, board: &str) -> Option<AgentRole> {
        self.projects.get(project).and_then(|p| p.state.board(board)).and_then(|b| b.agent())
    }

    /// What `role` is doing on this card: the job of the column it works on there, which is
    /// its own unless the column was given to it (or a re-plan is running).
    pub(crate) fn job_of(&self, project: &str, card: &str, role: AgentRole) -> AgentRole {
        if role == self.agent_for(project, AgentRole::Planner) && self.replans.contains(&(project.to_string(), card.to_string())) {
            return AgentRole::Planner;
        }
        let Some(p) = self.projects.get(project) else { return role };
        let Some(c) = p.state.cards.get(card) else { return role };
        p.state.board(&c.home_board).filter(|b| b.agent() == Some(role)).and_then(|b| b.job()).unwrap_or(role)
    }

    /// The job of an agent's run: a re-plan is the Planner's, whatever column the card is on.
    pub(crate) fn job_in(&self, link: &AgentLink) -> AgentRole {
        if link.replan { AgentRole::Planner } else { self.job_of(&link.project, &link.card, link.role) }
    }

    /// The job done on a board.
    pub(crate) fn job_at(&self, project: &str, board: &str) -> Option<AgentRole> {
        self.projects.get(project).and_then(|p| p.state.board(board)).and_then(|b| b.job())
    }

    /// The user gave this agent some column's job (PLAN-47).
    pub(crate) fn was_given_column(&self, project: &str, role: AgentRole) -> bool {
        self.projects.get(project).is_some_and(|p| p.state.boards.iter().any(|b| b.setup.agent.is_some() && b.agent() == Some(role)))
    }

    /// Who does a job in this project.
    pub(crate) fn agent_for(&self, project: &str, job: AgentRole) -> AgentRole {
        self.projects.get(project).map_or(job, |p| p.state.agent_for(job))
    }

    /// Where `done` (the Reviewer: `approve`) moves the agent's card: the next board of
    /// the project's flow, the user's agent boards included.
    pub(crate) fn next_board(&self, project: &str, role: AgentRole) -> String {
        self.projects.get(project).and_then(|p| p.state.next_in_flow(role.board())).unwrap_or_else(|| READY.to_string())
    }

    /// The user's agents for a project (PLAN.md, 23.7 phase 6), from the rules files.
    pub(crate) fn custom_agents(&self, project: &str) -> Vec<rules::CustomAgent> {
        let data = self.store.data_dir();
        let global = rules::read_global(data).unwrap_or_else(|e| {
            warn!("the agent rules don't read: {e:#}");
            rules::RulesFile::defaults()
        });
        let own = rules::read(&rules::project_path(data, project)).ok().flatten();
        rules::agents(&global, own.as_ref())
    }

    /// Gives each of the user's agents its board in the project, and turns the boards of
    /// agents that are gone into regular columns. Windows hear of a change.
    pub(crate) fn sync_agent_boards(&mut self, project: &str) {
        self.tidy_board_agents(project);
        let agents: Vec<(String, String, String)> =
            self.custom_agents(project).iter().filter(|a| a.has_column()).map(|a| (a.name.trim().to_string(), a.column().to_string(), a.after.trim().to_string())).collect();
        let store = self.store.clone();
        let Some(p) = self.projects.get_mut(project) else { return };
        if !p.state.sync_agent_boards(&agents) {
            return;
        }
        info!(project, agents = agents.len(), "the agent boards follow the rules");
        if let Err(e) = store.save_boards(&p.state) {
            warn!(project, "the agent boards not saved: {e:#}");
        }
        let mut msgs = vec![DaemonMsg::BoardsChanged { project: project.into(), boards: p.state.boards.clone() }];
        let on_agent_boards: Vec<String> = p.state.boards.iter().filter(|b| b.id.starts_with("agent:")).flat_map(|b| b.card_ids.clone()).collect();
        for id in on_agent_boards {
            if let Some(card) = p.state.cards.get(&id) {
                if let Err(e) = store.save_card(project, card) {
                    warn!(card = id, "not saved: {e:#}");
                }
                msgs.push(DaemonMsg::CardChanged { project: project.into(), card: card.clone() });
            }
        }
        self.notify(project, &msgs);
    }

    fn accept_agent_event(&mut self, session: &SessionId, action: AgentAction, gate: Option<&crate::gate::GateFacts>) -> Result<String> {
        let link = self
            .agent_links
            .get(session)
            .cloned()
            .context("TaskTrail doesn't know this session as a card's agent, so it can't move a card from here")?;
        let store = self.store.clone();
        let meta = self
            .projects
            .get(&link.project)
            .and_then(|p| p.state.cards.get(&link.card))
            .cloned()
            .with_context(|| format!("the card {} is gone", link.card))?;
        let boards: Vec<(String, String)> =
            self.projects.get(&link.project).map(|p| p.state.boards.iter().map(|b| (b.id.clone(), b.name.clone())).collect()).unwrap_or_default();
        let name = |id: &str| boards.iter().find(|(b, _)| b == id).map(|(_, n)| n.clone()).unwrap_or_else(|| id.to_string());
        // Who asks, and the job it does here: what it may ask follows the job.
        let agent = link.role;
        let role = self.job_in(&link);
        let code = meta.code().to_string();
        // A size goes on the card wherever it is (PLAN-29, 29.8).
        if let AgentAction::Size { size, why } = &action {
            return self.agent_set_size(&link.project, &link.card, agent, size, why);
        }
        // Its progress, wherever the card is.
        if let AgentAction::State { text } = &action {
            return self.agent_set_state(&link.project, &link.card, agent, text);
        }
        let own_board = role.board();
        let guest = meta.guest_here().filter(|g| g.role == agent).is_some();
        if !meta.works_here(agent) && !link.replan {
            bail!(
                "{code} is on {} now, not on {}: only the user moves it from there. End your turn and tell them.",
                name(&meta.home_board),
                name(own_board)
            );
        }
        if let AgentAction::Send { text, add } = &action {
            return self.agent_send(&link, text, *add);
        }
        let moves = self.moves_of(&link.project, role);
        let next_board = self.next_board(&link.project, role);
        let at = now();
        let who = agent.name();
        let team = "(`tasktrail team` shows what each agent may do.)";
        let answer = match &action {
            AgentAction::Size { .. } => unreachable!("sized above"),
            AgentAction::State { .. } => unreachable!("noted above"),
            AgentAction::Send { .. } => unreachable!("sent above"),
            AgentAction::Ask { .. } => unreachable!("asked in on_agent_event"),
            AgentAction::Done if role == AgentRole::Reviewer => {
                bail!(
                    "The Reviewer gives a verdict instead: `tasktrail agent approve --review -` if the work is right, or \
                     `tasktrail agent send-back --to wip --findings -` if it needs changes."
                );
            }
            AgentAction::Tested { .. } if role != AgentRole::Reviewer => {
                bail!("Only the Reviewer records its testing. When your work is finished, run `tasktrail agent done`.");
            }
            AgentAction::Tested { result, why } => return self.accept_tested(session, &link, &meta, *result, why, gate),
            AgentAction::Approve if role != AgentRole::Reviewer => {
                bail!("Only the Reviewer approves a card. When your work is finished, run `tasktrail agent done`.");
            }
            AgentAction::Approve => {
                let checks_first = self.accept_approval(&link, gate)?;
                if !moves.next {
                    if let Some(facts) = gate {
                        let text = self.review_text(&link);
                        self.keep_review(&link, "approve", &text, Some(facts), Vec::new());
                        self.set_approved(&link.project, &link.card, facts);
                    }
                    let why = format!("{who} approved it; the rules keep the card here for you");
                    timeline(&store, &link.project, &link.card, at, "agent", &format!("{who} approved it; its moves don't let it move the card on"));
                    self.set_waits(&link.project, &link.card, Some(why));
                    self.set_pending(session, Some(AgentAction::Stay { reason: String::new() }));
                    bail!(
                        "Not moved: the user's rules don't let the {who} move cards on from {}. The card stays there for the user; \
                         end your turn and tell them it is approved. {team}",
                        name(own_board)
                    );
                }
                timeline(&store, &link.project, &link.card, at, "agent", &format!("{who} approves it: the card moves on when its turn ends"));
                let first = if checks_first { "runs the project's checks on this code and, when they pass, " } else { "" };
                format!("Noted: when your turn ends, TaskTrail {first}moves {code} on to {}. End your turn now.", name(&next_board))
            }
            // It was given the card where it is: that doesn't move it.
            AgentAction::Done if guest => {
                timeline(&store, &link.project, &link.card, at, "agent", &format!("{who} is done"));
                format!("Noted: your work on {code} is finished when your turn ends; it stays on {}. End your turn now.", name(&meta.home_board))
            }
            AgentAction::SendBack { .. } if guest => {
                bail!("There is nothing to send back from {}: put what needs changing into your report (`tasktrail agent send`), then run `tasktrail agent done`.", name(&meta.home_board));
            }
            AgentAction::Done => {
                if !moves.next {
                    let why = format!("{who} is done; the rules keep the card here for you");
                    timeline(&store, &link.project, &link.card, at, "agent", &format!("{who} said it is done; its moves don't let it move the card on"));
                    self.set_waits(&link.project, &link.card, Some(why));
                    self.set_pending(session, Some(AgentAction::Stay { reason: String::new() }));
                    bail!(
                        "Not moved: the user's rules don't let the {who} move cards on from {}. The card stays there for the user; \
                         end your turn and tell them your work is finished. {team}",
                        name(own_board)
                    );
                }
                if role == AgentRole::Planner {
                    if store.read_plan(&link.project, &link.card).is_none_or(|p| p.trim().is_empty()) {
                        bail!("There is no plan yet: send it with `tasktrail agent send` first, then run done again.");
                    }
                }
                // The Planner's plan waits for the user to approve it, unless the project approves by itself.
                let waits_for_approval = role == AgentRole::Planner && !self.projects.get(&link.project).is_some_and(|p| p.state.meta.settings.auto_approve_plan);
                if link.replan {
                    timeline(&store, &link.project, &link.card, at, "agent", &format!("{who} is done: the plan is updated and the Worker is told"));
                    format!("Noted: when your turn ends, the new plan for {code} is saved and the Worker is told to read it. End your turn now.")
                } else if waits_for_approval {
                    timeline(&store, &link.project, &link.card, at, "agent", &format!("{who} is done: the plan waits for your approval"));
                    format!("Noted: when your turn ends, the plan for {code} waits for the user to approve it; then TaskTrail makes the branch and starts the Worker. End your turn now.")
                } else {
                    timeline(&store, &link.project, &link.card, at, "agent", &format!("{who} is done: the card moves on when its turn ends"));
                    format!("Noted: when your turn ends, TaskTrail moves {code} on to {}. End your turn now.", name(&next_board))
                }
            }
            AgentAction::Stay { reason } => {
                let reason = reason.trim();
                if reason.is_empty() {
                    bail!("Say why the user is needed: `tasktrail agent stay --reason \"…\"`.");
                }
                timeline(&store, &link.project, &link.card, at, "agent", &format!("{who} asks for you: {reason}"));
                self.set_waits(&link.project, &link.card, Some(format!("{who}: {reason}")));
                format!("Noted: {code} stays on {} and waits for the user. End your turn now and ask them.", name(if guest { &meta.home_board } else { own_board }))
            }
            AgentAction::SendBack { to, findings } => {
                let target = self.board_id(&link.project, to).with_context(|| format!("There is no board \"{to}\" in this project. {team}"))?;
                let allowed = moves.back.iter().any(|b| self.board_id(&link.project, b).as_deref() == Some(target.as_str()));
                if !allowed {
                    timeline(&store, &link.project, &link.card, at, "agent", &format!("{who} tried to send the card back to {}; its moves don't allow it", name(&target)));
                    bail!(
                        "Not moved: the user's rules don't let the {who} send cards back to {}. The card stays where it is; \
                         end your turn and tell the user what needs doing. {team}",
                        name(&target)
                    );
                }
                if let Some(why) = self.projects.get(&link.project).and_then(|p| p.state.board(&target)).and_then(|b| b.return_refusal(&meta)) {
                    bail!("Not moved: {why}. End your turn and tell the user.");
                }
                if findings.as_ref().is_some_and(|f| f.trim().is_empty()) {
                    bail!("The findings are empty: say what needs fixing.");
                }
                if role.is_custom() && findings.is_none() {
                    bail!("Say what needs fixing: run `tasktrail agent send-back --to {to} --findings -` with your findings as its input.");
                }
                if role == AgentRole::Reviewer || role.is_custom() {
                    if let (AgentRole::Reviewer, Some(text)) = (role, findings) {
                        tasktrail_core::channel::post(&store.card_dir(&link.project, &link.card), who, tasktrail_core::channel::Topic::Review, text)?;
                    }
                    let new = findings.clone().unwrap_or_else(|| self.review_text(&link));
                    if new.trim().is_empty() {
                        bail!("Say what needs fixing: run `tasktrail agent send-back --to wip --findings -` with your review as its input.");
                    }
                    let ledger = self.ledger(&link.project, &link.card);
                    let block = if role == AgentRole::Reviewer { tasktrail_core::review::parse(&new).ok().flatten() } else { None };
                    if let Some(block) = &block {
                        // Every open finding gets a word, so its id can be followed.
                        let missing = ledger.unanswered(block);
                        if !missing.is_empty() && self.gate_enforced(&link.project, &link.card) {
                            let open: Vec<String> = ledger.for_reviewer().map(|t| t.finding.id.clone()).collect();
                            bail!(
                                "Not sent back yet: {}. `{}` shows them. Put that right in your review, then run send-back again.\n\nThe block:\n\n{}",
                                tasktrail_core::review::unanswered_line(&missing),
                                tasktrail_core::channel::show("tasktrail", "findings"),
                                tasktrail_core::review::form(&open)
                            );
                        }
                        let mut after = ledger.clone();
                        let still = after.apply(block, meta.review_rounds + 1, None);
                        let stuck = after.stuck(&still);
                        if !stuck.is_empty() {
                            let why = format!("{} still open after {} tries to fix: it needs you", stuck.join(", "), findings::FIX_TRIES);
                            self.take_findings(&link, who, &new);
                            self.brake(Some(session), &link.project, &link.card, meta.review_rounds, &why);
                            self.set_pending(session, Some(AgentAction::Stay { reason: String::new() }));
                            bail!(
                                "Not sent back: the Worker has tried to fix {} {} times and it is still open. The card stays in {} for the user; \
                                 end your turn and tell them what is still wrong and what you would do about it.",
                                stuck.join(", "),
                                findings::FIX_TRIES,
                                name(own_board)
                            );
                        }
                    } else if meta.review_rounds > 0 {
                        // The same words as last round: the Worker didn't get anywhere with
                        // them, so the card waits for the user (PLAN-29, 29.9).
                        if ledger.repeats(who, &new) {
                            let why = format!("the {who} found the same problems twice: it needs you");
                            self.brake(Some(session), &link.project, &link.card, meta.review_rounds, &why);
                            self.set_pending(session, Some(AgentAction::Stay { reason: String::new() }));
                            bail!(
                                "Not sent back: these are the same problems as in the last round, so the Worker would only try the same \
                                 again. The card stays in {} for the user; end your turn and tell them what is still wrong.",
                                name(own_board)
                            );
                        }
                    }
                    // The rounds are capped: past them the card waits in Review for the user.
                    let setting = self.projects.get(&link.project).map(|p| p.state.meta.settings.review_rounds).unwrap_or(3);
                    let max = crate::sendback::round_cap(setting, &meta);
                    if meta.review_rounds >= max {
                        self.take_findings(&link, who, &new);
                        let why = format!("the {who} still finds problems after {max} round(s): it needs you");
                        timeline(&store, &link.project, &link.card, at, "agent", &format!("{who} would send it back again; {max} review round(s) are used up, so it waits for you"));
                        self.brake(Some(session), &link.project, &link.card, meta.review_rounds, &why);
                        self.set_pending(session, Some(AgentAction::Stay { reason: String::new() }));
                        bail!(
                            "Not sent back: the card has had {max} review round(s), the most the user allows. It stays in {} for the user; \
                             end your turn and tell them what is still wrong.",
                            name(own_board)
                        );
                    }
                }
                timeline(&store, &link.project, &link.card, at, "agent", &format!("{who} sends the card back to {} when its turn ends", name(&target)));
                format!("Noted: when your turn ends, TaskTrail sends {code} back to {}. End your turn now.", name(&target))
            }
        };
        info!(card = link.card, role = who, ?action, "agent event accepted");
        self.set_pending(session, Some(action));
        Ok(answer)
    }

    /// `tasktrail agent send`: the plan or the review, for the card's other agents. Only
    /// what the role hands over goes on the channel.
    fn agent_send(&mut self, link: &AgentLink, text: &str, add: bool) -> Result<String> {
        use tasktrail_core::channel::{self, Topic};
        let who = link.role.name();
        let Some(topic) = Topic::of(link.role) else {
            bail!("The {who} has nothing to send: the others see your commits. When your work is finished, run `tasktrail agent done`.");
        };
        if text.trim().is_empty() {
            bail!("Nothing was sent: give the {} as the command's input. {}.", topic.label(), channel::on_stdin());
        }
        let dir = self.store.card_dir(&link.project, &link.card);
        let text = if add {
            let sent = channel::read(&dir).into_iter().rev().find(|m| m.topic == topic).with_context(|| format!("There is no {} to add to: send the first part without --add.", topic.label()))?;
            format!("{}\n{text}", sent.text.trim_end_matches('\n'))
        } else {
            text.to_string()
        };
        channel::post(&dir, who, topic, &text)?;
        Ok(match topic {
            Topic::Report => {
                self.edit_card(&link.project, &link.card, |c| c.guest.as_mut().filter(|g| g.role == link.role).is_some_and(|g| !std::mem::replace(&mut g.report, true)));
                format!("Your report is on the card's channel ({} characters). When your work is finished, run `tasktrail agent done`.", text.chars().count())
            }
            Topic::Plan => format!("The plan is on the card's channel ({} characters). When it is complete and right, run `tasktrail agent done`.", text.chars().count()),
            _ => format!("The review is on the card's channel ({} characters). Now give your verdict: `tasktrail agent approve`, or `tasktrail agent send-back --to wip`.", text.chars().count()),
        })
    }

    /// What the agent asked for, until its turn ends; on the card too, for a restart.
    pub(crate) fn set_pending(&mut self, session: &SessionId, action: Option<AgentAction>) {
        let Some(l) = self.agent_links.get_mut(session) else { return };
        l.pending = action.clone();
        let l = l.clone();
        let verdict = action.map(|request| Verdict { role: l.role, request, replan: l.replan });
        self.edit_card(&l.project, &l.card, |c| {
            // Another agent's stays.
            if c.verdict == verdict || (verdict.is_none() && c.verdict.as_ref().is_some_and(|v| v.role != l.role)) {
                return false;
            }
            c.verdict = verdict;
            true
        });
    }

    /// A request the daemon stopped on, before its agent's turn ended: it is carried out
    /// now, as that turn is over.
    pub(crate) fn carry_out_after_restart(&mut self, project: &str, card: &str) {
        let Some(c) = self.projects.get(project).and_then(|p| p.state.cards.get(card)) else { return };
        let Some(v) = c.verdict.clone() else { return };
        let run = c.sessions.iter().rev().find(|s| s.role == v.role).map_or(0, |s| s.n);
        self.edit_card(project, card, |c| c.verdict.take().is_some());
        if matches!(v.request, AgentAction::Stay { .. }) {
            return;
        }
        info!(project, card, role = v.role.name(), "a verdict from before the restart is carried out");
        timeline(&self.store.clone(), project, card, now(), "agent", &format!("TaskTrail stopped before the {}'s verdict was carried out: it is now", v.role.name()));
        let link = AgentLink { project: project.into(), card: card.into(), role: v.role, run, pending: None, replan: v.replan };
        self.carry_out(&link, v.request);
    }

    /// The card waits for the user, and why (`None`: it no longer does).
    pub(crate) fn set_waits(&mut self, project: &str, card: &str, why: Option<String>) {
        self.edit_card(project, card, |c| {
            if c.waits == why {
                return false;
            }
            c.waits = why;
            c.updated_at = now();
            true
        });
    }

    /// A board's id from what an agent or the rules call it: its id, its name, or the kind
    /// of board (`work in progress`).
    pub(crate) fn board_id(&self, project: &str, what: &str) -> Option<String> {
        let p = self.projects.get(project)?;
        let w = what.trim();
        let plain = |s: &str| s.to_lowercase().replace(['-', '_'], " ");
        p.state
            .boards
            .iter()
            .find(|b| b.id.eq_ignore_ascii_case(w) || plain(&b.name) == plain(w))
            .map(|b| b.id.clone())
    }

    pub(crate) fn board_name(&self, project: &str, id: &str) -> String {
        self.projects.get(project).and_then(|p| p.state.board(id)).map(|b| b.name.clone()).unwrap_or_else(|| id.to_string())
    }

    /// The agent's turn ended (or it exited cleanly): what it asked for happens now.
    /// Returns whether the event decided where the card goes (`false`: the usual moves).
    pub(crate) fn carry_out_event(&mut self, session: &SessionId) -> bool {
        let Some(link) = self.agent_links.get(session).cloned() else { return false };
        let Some(action) = link.pending.clone() else { return false };
        self.set_pending(session, None);
        self.carry_out(&link, action)
    }

    /// Does what an agent asked for. Returns as `carry_out_event`.
    fn carry_out(&mut self, link: &AgentLink, action: AgentAction) -> bool {
        let card = self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card));
        if !card.is_some_and(|c| c.works_here(link.role)) && !link.replan {
            // The user moved it meanwhile: their move stands.
            return true;
        }
        if action == AgentAction::Done && card.and_then(|c| c.guest_here()).is_some_and(|g| g.role == link.role) {
            self.guest_done(link);
            return true;
        }
        let job = self.job_in(link);
        if action == AgentAction::Done && job.is_custom() {
            // It is satisfied: what it found before is dealt with.
            let by = link.role.name().to_string();
            self.edit_ledger(&link.project, &link.card, |l| l.close(&by, 0));
        }
        match action {
            AgentAction::Stay { .. } => true,
            AgentAction::Size { .. } | AgentAction::State { .. } | AgentAction::Send { .. } | AgentAction::Tested { .. } | AgentAction::Ask { .. } => false,
            // The code is compared once more, then the card moves on (gate.rs).
            AgentAction::Approve => {
                self.pass_gate(link, false);
                true
            }
            AgentAction::Done if job == AgentRole::Planner => {
                self.planner_done(link);
                true
            }
            // Past Review, only the reviewed code goes on to Ready to merge.
            AgentAction::Done if job.is_custom() && self.next_board(&link.project, job) == READY => {
                self.pass_gate(link, false);
                true
            }
            AgentAction::Done if job.is_custom() => {
                self.move_on(link);
                true
            }
            // The Worker is done: the checks run on Work in Progress, then the card moves on.
            AgentAction::Done => {
                self.worker_done(link);
                true
            }
            AgentAction::SendBack { to, findings } => {
                self.send_back(link, &to, findings, link.role.name());
                true
            }
        }
    }

    /// The Planner is done. The card waits on Planning as "plan ready" until the user
    /// approves the plan (`W`): that makes its branch and the Worker starts by itself. With
    /// the project's "approve plans automatically" on, it goes on at once instead: to Work
    /// in Progress, with a branch made from the default source.
    fn planner_done(&mut self, link: &AgentLink) {
        if link.replan {
            self.replan_done(link);
            return;
        }
        let store = self.store.clone();
        let Some(p) = self.projects.get(&link.project) else { return };
        let Some(meta) = p.state.cards.get(&link.card).cloned() else { return };
        let source = p.state.meta.settings.default_source.clone().filter(|s| !s.trim().is_empty());
        if !p.state.meta.settings.auto_approve_plan {
            timeline(&store, &link.project, &link.card, now(), "agent", "the plan is ready: waiting for your approval");
            let wait = format!("{}: W approves it and starts the Worker", tasktrail_core::model::PLAN_READY);
            self.set_waits(&link.project, &link.card, Some(wait));
            self.toast(crate::watch::Toast::Finished, &self.agent_session_of(link).unwrap_or_default(), "The plan is ready: look at it, then press W to approve it and start the work");
            return;
        }
        if meta.workspace.is_some() {
            if let Err(e) = self.move_card(&link.project, &link.card, WIP, None) {
                warn!(card = link.card, "not moved: {e:#}");
            }
            self.note_run_move(link, WIP);
            self.arrived(&link.project, &link.card, WIP);
            return;
        }
        match source {
            Some(source) => {
                timeline(&store, &link.project, &link.card, now(), "agent", &format!("the plan is ready: making its branch from {source}"));
                self.note_run_move(link, WIP);
                if let Err(e) = self.auto_workspace(&link.project, &link.card, Some(&source), false) {
                    self.workspace_failed(&link.project, &link.card, &format!("{e:#}"));
                }
            }
            None => {
                timeline(&store, &link.project, &link.card, now(), "agent", "the plan is ready; no default source branch is set, so the card waits for you to make its branch");
                self.set_waits(&link.project, &link.card, Some("plan ready: make its branch (W) and it goes on to Work in Progress".into()));
                self.toast(crate::watch::Toast::Finished, &self.agent_session_of(link).unwrap_or_default(), "The plan is ready: make its branch (W) to start the work");
            }
        }
    }

    /// The Planner updated the plan of a card whose work has begun: the card stays where it
    /// is, and the Worker is told to read the new plan (it starts by itself if its rules say
    /// so).
    fn replan_done(&mut self, link: &AgentLink) {
        let store = self.store.clone();
        let exe = crate::review::slashes(&tasktrail_core::paths::sibling_exe("tasktrail"));
        let show = tasktrail_core::channel::show(&exe, "plan");
        timeline(&store, &link.project, &link.card, now(), "agent", "the plan was updated: the Worker is told to read it");
        let text = format!("The user changed the plan. Run `{show}` to read it before you go on, and follow it where it differs from what you had.");
        self.toast(crate::watch::Toast::Finished, &self.agent_session_of(link).unwrap_or_default(), "The plan is updated: the Worker will read it");
        // Its job is done: it stops, so one agent works on the card at a time again.
        self.leave_board(&link.project, &link.card, link.role);
        self.arrived_with(&link.project, &link.card, WIP, Some(text));
    }

    pub(crate) fn agent_session_of(&self, link: &AgentLink) -> Option<SessionId> {
        self.agent_links.iter().find(|(_, l)| l.card == link.card && l.run == link.run).map(|(id, _)| id.clone())
    }

    /// The run that made a move keeps it (`SessionRecord::moves`).
    pub(crate) fn note_run_move(&mut self, link: &AgentLink, board: &str) {
        let name = self.board_name(&link.project, board);
        self.edit_card(&link.project, &link.card, |c| match c.session_mut(link.run) {
            Some(r) => {
                r.moves.push(name);
                true
            }
            None => false,
        });
    }

    /// `by`: who found something (the agent, or the checks on the approved code).
    pub(crate) fn send_back(&mut self, link: &AgentLink, to: &str, findings: Option<String>, by: &str) {
        let store = self.store.clone();
        let Some(target) = self.board_id(&link.project, to) else { return };
        // Read while the card is still on the column it is sent back from.
        let job = self.job_in(link);
        let name = self.board_name(&link.project, &target);
        if let Err(e) = self.move_card(&link.project, &link.card, &target, None) {
            warn!(card = link.card, "not sent back: {e:#}");
            timeline(&store, &link.project, &link.card, now(), "agent", &format!("couldn't send it back to {name}: {e:#}"));
            return;
        }
        self.note_run_move(link, &target);
        let reviews = job != AgentRole::Worker && job != AgentRole::Planner;
        let text = findings.clone().or_else(|| (job == AgentRole::Reviewer).then(|| self.review_text(link))).filter(|t| !t.trim().is_empty());
        if let Some(text) = text {
            self.take_findings(link, by, &text);
        }
        // The Reviewer's findings are the Worker's next prompt (PLAN.md, 23.1).
        let mut followup = None;
        if reviews && target == WIP {
            self.edit_ledger(&link.project, &link.card, |l| l.sent(by));
            let setting = self.projects.get(&link.project).map(|p| p.state.meta.settings.review_rounds).unwrap_or(3);
            // Where the work stood: a "done" from the same place changed nothing.
            let tree = self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card)).and_then(|c| c.workspace.as_ref()).map(|w| w.worktree.clone());
            let head = tree.and_then(|t| crate::sendback::worktree_state(std::path::Path::new(&t))).map(|(h, _)| h);
            let (mut round, mut max) = (0, setting);
            let mut code = link.card.clone();
            self.edit_card(&link.project, &link.card, |c| {
                c.review_rounds += 1;
                c.sent_back_head = head.clone();
                c.reviewed_head = head.clone();
                round = c.review_rounds;
                max = crate::sendback::round_cap(setting, c);
                code = c.code().to_string();
                true
            });
            let why = crate::sendback::why_sent(&self.ledger(&link.project, &link.card), by);
            let why = if why.is_empty() { String::new() } else { format!(": {why}") };
            timeline(&store, &link.project, &link.card, now(), "agent", &format!("sent back (round {round} of {max}) by the {by}{why}"));
            let exe = tasktrail_core::paths::sibling_exe("tasktrail").display().to_string().replace('\\', "/");
            followup = Some(crate::review::findings_prompt(link.role.name(), &code, round, max, &exe));
        } else {
            let with = if findings.is_some() { " with its findings" } else { "" };
            timeline(&store, &link.project, &link.card, now(), "agent", &format!("the {} sent it back to {name}{with}", link.role.name()));
        }
        // Back to an agent that looked before (the Reviewer): its next round.
        if target != WIP && self.job_at(&link.project, &target).is_some_and(|r| r == AgentRole::Reviewer || r.is_custom()) {
            self.start_review(&link.project, &link.card);
            return;
        }
        // A send-back starts the agent there, whatever `on_arrival` says (PLAN-29, 29.9).
        let start = self.role_of_board(&link.project, &target).is_some_and(|r| crate::sendback::starts_on_send_back(&self.moves_of(&link.project, r)));
        self.arrive(&link.project, &link.card, &target, followup, start);
    }

    /// The agent is done with the card (the Reviewer: approved it): it moves on to the
    /// next board, whose agent starts if that board says so; at Ready to merge it waits for
    /// the user. Returns whether it moved.
    pub(crate) fn move_on(&mut self, link: &AgentLink) -> bool {
        let store = self.store.clone();
        let job = self.job_in(link);
        let next = self.next_board(&link.project, job);
        let name = self.board_name(&link.project, &next);
        let who = link.role.name();
        let what = if job == AgentRole::Reviewer { "approved" } else { "is done" };
        // At Ready to merge the rounds start again (reset first, so the card arrives settled).
        // Not before: the user's agents after Review count against the same cap, so the
        // Worker and an agent can't send a card back and forth for ever.
        let rounds = self.projects.get(&link.project).and_then(|p| p.state.cards.get(&link.card)).map_or(0, |c| c.review_rounds);
        if next == READY {
            self.edit_card(&link.project, &link.card, |c| std::mem::take(&mut c.review_rounds) != 0);
        }
        if let Err(e) = self.move_card(&link.project, &link.card, &next, None) {
            if next == READY {
                self.edit_card(&link.project, &link.card, |c| {
                    c.review_rounds = rounds;
                    rounds != 0
                });
            }
            warn!(card = link.card, "not moved to {name}: {e:#}");
            timeline(&store, &link.project, &link.card, now(), "agent", &format!("the {who} {what}, but it couldn't move to {name}: {e:#}"));
            return false;
        }
        self.note_run_move(link, &next);
        if next == READY {
            self.reset_rounds(&link.project, &link.card);
            self.close_others(&link.project, &link.card);
            let text = if job == AgentRole::Reviewer { "the Reviewer approved it: ready to merge".to_string() } else { format!("the {who} is done: ready to merge") };
            timeline(&store, &link.project, &link.card, now(), "agent", &text);
            if let Some(id) = self.agent_session_of(link) {
                let mut toast = text.clone();
                toast[..1].make_ascii_uppercase();
                self.toast(crate::watch::Toast::Finished, &id, &toast);
            }
            return true;
        }
        timeline(&store, &link.project, &link.card, now(), "agent", &format!("the {who} {what}: on to {name}"));
        // The next agent looks at it, with the next round if it looked before.
        self.start_review(&link.project, &link.card);
        true
    }

    /// A card arrived on a board by TaskTrail's doing: its agent starts if the board's
    /// `on_arrival` says so (through the Worker queue, like `c`).
    pub(crate) fn arrived(&mut self, project: &str, card: &str, board: &str) {
        self.arrived_with(project, card, board, None);
    }

    /// As `arrived`, with something to tell the board's agent (the Reviewer's findings, a
    /// new review round): typed into it if it runs, else kept for its next start.
    pub(crate) fn arrived_with(&mut self, project: &str, card: &str, board: &str, followup: Option<String>) {
        let Some(role) = self.role_of_board(project, board) else { return };
        let start = self.moves_of(project, role).on_arrival == Arrival::Start;
        self.arrive(project, card, board, followup, start);
    }

    /// You moved a card onto an agent's board (drag, `m`, Shift+→): its agent starts as
    /// when TaskTrail moves it there, if the board's `on_arrival` says so. Planning asks
    /// first on the board (`y` starts the Planner), and an agent other than the Planner
    /// works in the card's worktree, so a card without one only moves.
    pub(crate) fn arrived_by_hand(&mut self, project: &str, card: &str, board: &str) {
        if self.role_of_board(project, board).is_none() || self.job_at(project, board) == Some(AgentRole::Planner) || self.agent_acts {
            return;
        }
        let has_ws = self.projects.get(project).and_then(|p| p.state.cards.get(card)).is_some_and(|c| c.workspace.is_some());
        if has_ws {
            self.arrived(project, card, board);
        }
    }

    /// As `arrived_with`; `start`: the board's agent starts by itself.
    pub(crate) fn arrive(&mut self, project: &str, card: &str, board: &str, followup: Option<String>, start: bool) {
        let Some(role) = self.role_on(project, card, board) else { return };
        if let Some(text) = &followup {
            self.keep_step(project, card, role, text);
        }
        let running = self.agent_session(card, role);
        // Stopped by the move that brought the card here, its agent the same on both columns:
        // it goes on once that run has ended, with this column's job.
        if let Some(id) = running.as_ref().filter(|id| self.stopped_agents.contains(*id) && self.was_given_column(project, role)) {
            if let Some(text) = followup {
                self.followups.insert((card.to_string(), role), text);
            }
            if start {
                self.switch_restarts.insert(id.clone(), (AUTO_COLS, AUTO_ROWS));
            }
            return;
        }
        if let Some(id) = running {
            if let Some(text) = followup {
                // Kept until the agent is idle, however long it stays busy (PLAN-29, 29.9).
                self.queue_followup(&id, text);
            }
            return;
        }
        let has_followup = followup.is_some();
        if let Some(text) = followup {
            self.followups.insert((card.to_string(), role), text);
        }
        if !start {
            if has_followup {
                self.set_waits(project, card, Some(format!("start the {} (c): TaskTrail has its next step ready", role.name())));
            }
            return;
        }
        info!(project, card, role = role.name(), "a card arrived: its agent starts by itself");
        match self.start_agent(project, card, role, AUTO_COLS, AUTO_ROWS, false) {
            Ok(Started::Session(id)) => {
                if let Some(info) = self.sessions.get(&id).map(|s| s.info.clone()) {
                    self.broadcast_ui(&DaemonMsg::SessionChanged { info });
                }
            }
            Ok(Started::Queued(_) | Started::Remaking { .. } | Started::Making | Started::Preparing) => {}
            Err(e) => {
                warn!(card, "the {} didn't start by itself: {e:#}", role.name());
                timeline(&self.store.clone(), project, card, now(), "agent", &format!("the {} didn't start by itself: {e:#}", role.name()));
                self.set_waits(project, card, Some(format!("the {} didn't start: {e:#}", role.name())));
            }
        }
    }

    /// A new card on Planning: the Planner starts if Planning's `on_arrival` says so and
    /// the card has a story to plan from.
    pub(crate) fn created(&mut self, project: &str, card: &str) {
        self.branch_on_arrival(project, card);
        let has_story = !self.store.read_story(project, card).trim().is_empty();
        if has_story && !self.agent_acts {
            self.arrived(project, card, PLANNING);
        }
    }

    /// A card that stays where it was made (a clone), now that it is ready: the board's
    /// agent starts as if the user had moved it there; Planning's as for a new card.
    pub(crate) fn clone_arrived(&mut self, project: &str, card: &str) {
        let Some(board) = self.projects.get(project).and_then(|p| p.state.cards.get(card)).map(|c| c.home_board.clone()) else { return };
        if board == PLANNING {
            self.created(project, card);
        } else {
            self.arrived_by_hand(project, card, &board);
        }
    }

    /// Whether the card's board makes its branch ("made here").
    pub(crate) fn makes_branch(&self, project: &str, card: &str) -> bool {
        self.projects.get(project).is_some_and(|p| {
            p.state.cards.get(card).and_then(|c| p.state.board(&c.home_board)).is_some_and(|b| b.branch_need() == BranchNeed::MadeHere)
        })
    }

    /// A card came to a board that makes the branch and has no agent to wait for it: it is
    /// made now, from the default source branch. Without one, the window asks.
    pub(crate) fn branch_on_arrival(&mut self, project: &str, card: &str) {
        if !self.makes_branch(project, card) {
            return;
        }
        let Some(p) = self.projects.get(project) else { return };
        let Some(c) = p.state.cards.get(card) else { return };
        let no_agent = self.role_of_board(project, &c.home_board).is_none();
        let has_source = p.state.meta.settings.default_source.as_deref().is_some_and(|s| !s.trim().is_empty());
        if !no_agent || c.workspace.is_some() || !c.parts.is_empty() || c.stage != CardStage::Planning {
            return;
        }
        if !has_source {
            self.set_waits(project, card, Some("its branch is made on this column, but no default source branch is set (Settings)".into()));
            return;
        }
        if let Err(e) = self.auto_workspace(project, card, None, true) {
            self.workspace_failed(project, card, &format!("{e:#}"));
        }
    }

    /// Makes a card's branch and worktree with the defaults, as quick start (`W`) does, from
    /// `source`: last time's prefix and environment, the card's code as the feature part.
    /// `None`: the default source branch, else last time's, else the checkout's branch.
    /// `stay`: the card stays on Planning (its Planner plans in the worktree), else it goes
    /// on to Work in Progress.
    pub(crate) fn auto_workspace(&mut self, project: &str, card: &str, source: Option<&str>, stay: bool) -> Result<()> {
        let key = format!("{project}/{card}");
        if !self.busy.insert(key.clone()) {
            bail!("its workspace is already being made");
        }
        let made = self.work_ctx(project);
        let (ctx, destinations, mut linked) = match made {
            Ok(m) => m,
            Err(e) => {
                self.busy.remove(&key);
                return Err(e);
            }
        };
        linked.retain(|_, c| c != card);
        let mut ctx = ctx;
        ctx.deps.holder = card.to_string();
        let p = self.project_mut(project)?;
        let meta = &p.state.meta;
        let code = p.state.cards.get(card).map(|c| c.code().to_string()).unwrap_or_else(|| card.to_string());
        let (prefix, env, pattern) = (meta.last_prefix.clone().unwrap_or_else(|| "feature".into()), meta.last_env.clone(), meta.settings.branch_pattern.clone());
        // Where it starts from, best first: the first of these that is a branch here.
        let wanted: Vec<String> = match source {
            Some(s) => vec![s.to_string()],
            None => [meta.settings.default_source.clone(), meta.last_source.clone()].into_iter().flatten().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        };
        let given = source.is_some();
        let events = self.events.clone();
        let exe = tasktrail_core::paths::sibling_exe("tasktrail");
        let worktree_card = self.worktree_card_job(project, card);
        let (project, card) = (project.to_string(), card.to_string());
        let shell = self.store.shell_log(&project, &card);
        tokio::task::spawn_blocking(move || {
            let _shell = tasktrail_core::proc::log_to(shell);
            let result = (|| -> Result<_> {
                let list = tasktrail_setup::branch_list(&ctx, &linked, &destinations)?;
                let source = pick_source(&list, &wanted, given)?;
                let branch = default_branch(&list, &source, &prefix, env.as_deref(), &code, &pattern)?;
                let choice = Choice::New { source: source.clone(), branch };
                let made = crate::work::make_workspace(&ctx, &choice, &destinations, &exe, worktree_card.as_ref(), &mut |_| {})?;
                Ok((made, source))
            })()
            .map_err(|e| format!("{e:#}"));
            let (result, source) = match result {
                Ok((made, source)) => (Ok(made), source),
                Err(e) => (Err(e), wanted.first().cloned().unwrap_or_default()),
            };
            let _ = events.blocking_send(Event::Work(WorkEvent::AutoStarted { project, card, prefix, source, stay, result }));
        });
        Ok(())
    }

    /// The default branch was made (or not): the card goes to Work in Progress, or with
    /// `stay` it stays on Planning and its Planner starts there.
    pub(crate) fn on_auto_workspace(&mut self, project: String, card: String, prefix: String, source: String, stay: bool, result: Result<(tasktrail_core::model::Workspace, Vec<String>), String>) {
        self.busy.remove(&format!("{project}/{card}"));
        if stay {
            return self.on_planning_workspace(&project, &card, prefix, source, result);
        }
        let still_planning = self.projects.get(&project).and_then(|p| p.state.cards.get(&card)).is_some_and(|c| c.stage == CardStage::Planning && c.workspace.is_none());
        match result {
            Ok((ws, notes)) if still_planning => {
                let branch = ws.branch.clone();
                if let Err(e) = self.adopt_workspace(&project, &card, ws, Some(prefix), Some(source), None, false) {
                    self.workspace_failed(&project, &card, &format!("{e:#}"));
                    return;
                }
                let more = if notes.is_empty() { String::new() } else { format!(" · {}", notes.join(" · ")) };
                self.broadcast_ui(&DaemonMsg::Notice { text: format!("{card}: the plan is ready; working on {branch}{more}") });
            }
            // The user made its branch meanwhile, or moved it: theirs stands.
            Ok((ws, _)) => warn!(card, branch = ws.branch, "a default branch was made but the card has moved on; left as it is"),
            Err(e) => self.workspace_failed(&project, &card, &e),
        }
    }

    /// The worktree made for planning (or not): the Planner waiting for it starts there.
    fn on_planning_workspace(&mut self, project: &str, card: &str, prefix: String, source: String, result: Result<(tasktrail_core::model::Workspace, Vec<String>), String>) {
        let free = self.projects.get(project).and_then(|p| p.state.cards.get(card)).is_some_and(|c| c.workspace.is_none());
        let made = match result {
            Ok((ws, notes)) if free => {
                let branch = ws.branch.clone();
                match self.adopt_workspace(project, card, ws, Some(prefix), Some(source.clone()), None, true) {
                    Ok(()) => {
                        let more = if notes.is_empty() { String::new() } else { format!(" · {}", notes.join(" · ")) };
                        let planner = self.after_remake.contains_key(&format!("{project}/{card}"));
                        let (noted, next) = if planner { (": the Planner plans there", "; the Planner starts there") } else { ("", "") };
                        timeline(&self.store.clone(), project, card, now(), "workspace", &format!("{branch} from {source}{noted}"));
                        self.broadcast_ui(&DaemonMsg::Notice { text: format!("{card}: worktree made on {branch} from {source}{next}{more}") });
                        Ok(())
                    }
                    Err(e) => Err(format!("{e:#}")),
                }
            }
            // The user made its branch meanwhile: theirs stands, and the Planner uses it.
            Ok((ws, _)) => {
                warn!(card, branch = ws.branch, "a worktree was made for planning but the card has one already; left as it is");
                Ok(())
            }
            Err(e) => Err(e),
        };
        if let Err(why) = &made {
            warn!(card, "the worktree for planning wasn't made: {why}");
            self.set_waits(project, card, Some(format!("its worktree wasn't made ({why}): W picks its branch, then c starts the Planner")));
        }
        self.started_after_remake(project, card, made.map_err(|why| format!("its worktree wasn't made: {why}")));
    }

    fn workspace_failed(&mut self, project: &str, card: &str, why: &str) {
        warn!(card, "the default branch wasn't made: {why}");
        timeline(&self.store.clone(), project, card, now(), "workspace", &format!("the branch wasn't made by itself: {why}"));
        self.set_waits(project, card, Some(format!("plan ready, but its branch wasn't made ({why}): make it with W")));
        self.broadcast_ui(&DaemonMsg::Notice { text: format!("{card}: the plan is ready, but its branch wasn't made: {why}") });
    }
}

/// Where a worktree made by itself starts: the first wanted branch that is here, else
/// (when none was given) the checkout's branch, else the first branch to start from.
pub(crate) fn pick_source(list: &tasktrail_core::model::BranchList, wanted: &[String], given: bool) -> Result<String> {
    if let Some(s) = wanted.iter().find(|s| list.sources.iter().any(|x| x == *s)) {
        return Ok(s.clone());
    }
    if given {
        let s = wanted.first().cloned().unwrap_or_default();
        bail!("the default source branch {s} isn't a branch here (Settings → Default source branch)");
    }
    list.primary_branch
        .clone()
        .filter(|p| list.sources.iter().any(|x| x == p))
        .or_else(|| list.sources.first().cloned())
        .context("no branch to start its worktree from")
}

/// The branch TaskTrail makes by itself, as quick start would name it.
pub(crate) fn default_branch(list: &tasktrail_core::model::BranchList, source: &str, prefix: &str, env: Option<&str>, code: &str, pattern: &str) -> Result<String> {
    if !list.sources.iter().any(|s| s == source) {
        bail!("the default source branch {source} isn't a branch here (Settings → Default source branch)");
    }
    // Last time's environment if it is still there, else the first, as the dialog picks.
    let env = env.filter(|e| list.environments.iter().any(|x| x == e)).map(str::to_string).or_else(|| list.environments.first().cloned());
    let name = naming::build(pattern, &BranchParts { prefix: prefix.to_string(), env, feature: naming::feature_from(code) });
    if let Some(p) = naming::branch_problem(&name) {
        bail!("{name}: {p}");
    }
    if list.branches.iter().any(|b| b.name == name) {
        bail!("{name} exists already");
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tasktrail_core::model::{BranchEntry, BranchList};

    fn branch(name: &str) -> BranchEntry {
        BranchEntry { name: name.into(), remote_only: false, worktree: None, in_primary: false, card: None }
    }

    fn list() -> BranchList {
        BranchList {
            branches: vec![branch("main"), branch("feature/dev@tt-2")],
            environments: vec!["dev".into(), "stylent".into()],
            sources: vec!["develop".into(), "main".into()],
            primary_branch: Some("main".into()),
            destinations: vec!["develop".into()],
        }
    }

    #[test]
    fn the_default_branch_is_named_as_quick_start_would() {
        let p = "{prefix}/{env}@{feature}";
        assert_eq!(default_branch(&list(), "develop", "feature", None, "TT-1", p).unwrap(), "feature/dev@tt-1");
        assert_eq!(default_branch(&list(), "main", "fix", Some("stylent"), "TK-0084", p).unwrap(), "fix/stylent@tk-0084");
        assert_eq!(default_branch(&list(), "main", "fix", Some("gone"), "TT-3", p).unwrap(), "fix/dev@tt-3", "an env no longer there: the first");
        assert!(default_branch(&list(), "release", "feature", None, "TT-1", p).unwrap_err().to_string().contains("isn't a branch here"));
        assert!(default_branch(&list(), "main", "feature", None, "TT-2", p).unwrap_err().to_string().contains("exists already"));
        let none = BranchList { environments: vec![], ..list() };
        assert_eq!(default_branch(&none, "main", "feature", None, "TT-1", p).unwrap(), "feature/tt-1");
    }
}

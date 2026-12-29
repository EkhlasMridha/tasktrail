# TaskTrail reference

The full manual. New here? Start with the [README](../README.md), which covers installing and your first task in a few minutes.

A terminal Kanban board for git repositories, with AI coding agents built in.

TaskTrail keeps each task as a card that moves from **To do** through **Planning**, **Work in Progress**, **Review** and **Ready to merge** to the branches it is merged into. Every task gets its own branch, worktree, ports and dev server. AI agents (Claude Code, opencode or Codex) plan and carry out the work in a live terminal inside the board. A background daemon keeps those agents running after you close the board.

---

## Contents

- [Features](#features)
- [Requirements](#requirements)
- [Installation](#installation)
- [Quick start](#quick-start)
- [Usage guide](#usage-guide)
  - [The board](#the-board)
  - [The task workflow](#the-task-workflow)
  - [Preparing a card's prompt](#preparing-a-cards-prompt)
  - [Running agents](#running-agents)
  - [What each agent starts with](#what-each-agent-starts-with)
  - [Agent rules](#agent-rules)
  - [Your instructions for each agent](#your-instructions-for-each-agent)
  - [Agent moves](#agent-moves)
  - [The Reviewer](#the-reviewer)
  - [Your own agents](#your-own-agents)
  - [Giving a card to an agent](#giving-a-card-to-an-agent)
  - [Work on cards](#work-on-cards)
  - [Agent sessions, commits and the team](#agent-sessions-commits-and-the-team)
  - [AI providers](#ai-providers)
  - [Branches, worktrees and dev servers](#branches-worktrees-and-dev-servers)
  - [Deleting a card](#deleting-a-card)
  - [Archiving finished cards](#archiving-finished-cards)
  - [Shared worktrees](#shared-worktrees)
  - [Shared dependencies](#shared-dependencies)
  - [Merging](#merging)
  - [Cloning a task for another branch](#cloning-a-task-for-another-branch)
  - [VivaOS integration](#vivaos-integration)
- [Keyboard reference](#keyboard-reference)
- [Command-line reference](#command-line-reference)
- [Configuration](#configuration)
- [Files and data](#files-and-data)
- [Troubleshooting](#troubleshooting)
- [Development](#development)

---

## Features

- **A Kanban board for each repository.** Columns for To do, Planning, Work in Progress, Review, Ready to merge, and one column for each destination branch (for example `dev`, `staging`, `production`).
- **One workspace per task.** A branch and a git worktree for each task, with its own env file, port block and dev server. Tasks never get in each other's way.
- **AI agents on the cards.** A *Planner* turns a story into a plan without changing code. A *Worker* then does the work in the task's worktree, and a *Reviewer* checks it against the plan and the story. Agents run in a real terminal you can watch and type into.
- **Your choice of AI provider.** Claude Code, opencode or Codex, set as a default and changeable for each card and role. Different tasks can use different providers at the same time.
- **Structured prompts.** Each card's prompt is built as `[your instruction][template][story]`, from reusable templates for stories and issues. Cards whose prompt is prepared show **● ready**.
- **One board for each agent.** Every agent works only on its own column: the Planner on Planning, the Worker on Work in Progress, the Reviewer on Review. When a card leaves a column, that column's agent stops.
- **Automatic Review.** When the Worker says it is done and the checks pass, its card moves to Review and the Reviewer reviews it. It sends the card back with its findings, or approves it to Ready to merge.
- **Any agent on any card.** **`@`** gives a card to one of your agents where the card is: split it, research it, write its story. The agent proposes changes to cards, and you apply them from one list.
- **Your own agent boards.** Add an agent of your own, such as a security check, with a board between the built-in ones and its own job, rules and moves.
- **Merging on the board.** Moving a card onto a branch column merges its branch there, locally. A built-in resolver handles conflicts, with optional help from Claude.
- **Sessions that outlive the window.** The `tasktraild` daemon owns every agent and dev server. Close the board, open it again, and everything is still running.
- **Optional VivaOS integration.** Load VivaOS cards onto the board, create stories from local tasks, and keep card status in step with merges.

## Requirements

| Requirement | Notes |
|---|---|
| Windows 10/11 or Linux | Windows uses ConPTY and named pipes; Linux uses PTYs and Unix sockets. Building on Linux needs a C linker (`build-essential`). |
| [Git](https://git-scm.com/) | Must be on `PATH` (`winget install Git.Git`). |
| A modern terminal | [Windows Terminal](https://aka.ms/terminal) is recommended. |
| At least one AI CLI | [Claude Code](https://docs.anthropic.com/en/docs/claude-code) (`npm i -g @anthropic-ai/claude-code`), [opencode](https://opencode.ai) or [Codex](https://github.com/openai/codex) (`npm i -g @openai/codex`). Each must be signed in. |
| [Rust](https://rustup.rs/) | Only to build from source (`winget install Rustlang.Rustup`). The installer sets up the toolchain it needs. |

## Installation

### Linux

```bash
git clone https://github.com/EkhlasMridha/tasktrail.git
cd tasktrail
./install.sh
```

`install.sh` builds in release mode, installs to `~/.local/share/tasktrail` (your `data/` lives there and is kept on updates), and symlinks `tasktrail` and `tasktraild` into `~/.local/bin`. Options: `major`, `minor` or `patch` (see [Version numbers](#version-numbers)), `--install-dir`, `--bin-dir`, `--from <folder>`, `--from-source`, `--uninstall`, `--delete-data`, `--yes`, `--print-version` (see `./install.sh --help`).

### Install from source on Windows (recommended)

```powershell
git clone https://github.com/EkhlasMridha/tasktrail.git
cd tasktrail
.\install.cmd
```

`install.cmd` runs `install.ps1` with the right execution policy. You can also double-click it in Explorer. The installer:

1. Builds TaskTrail in release mode with the stable Rust toolchain. The first build takes a few minutes.
2. Sets the version number (`major.minor.<commits since the last version bump>`, see [Version numbers](#version-numbers)) and stamps the build with its git commit and build time.
3. Stops a running TaskTrail daemon, then copies `tasktrail.exe` and `tasktraild.exe` to `%LOCALAPPDATA%\Programs\tasktrail`.
4. Adds that folder to your user `PATH` and registers `tasktrail://` links, which notifications use.

When it finishes, **open a new terminal** so the updated `PATH` takes effect, then check the installation:

```powershell
tasktrail --version
# tasktrail 0.1.21 (build 352a313, 2026-12-14 16:02)
```

The version is also shown in the TUI's header (`◆ TaskTrail v0.1.21`). `-v`, `-V` and `tasktrail version` print it too.

When the build is stamped `+ local changes`, it was built with uncommitted edits.

### Version numbers

`Cargo.toml` holds major.minor. The patch is the number of commits since the commit that last changed its `version =` line, so newer code gets a higher number, the same code always gets the same number, and a fresh clone numbers the same way. No tags are needed for it.

| Command | Version | What changes in the repo |
|---|---|---|
| `./install.sh` or `.\install.cmd` (or `patch`) | `0.1.0` + 7 commits → `0.1.7` | Nothing. |
| `./install.sh minor` or `.\install.cmd minor` | `0.1.7` → `0.2.0` | `Cargo.toml` and `Cargo.lock` get the new version in a commit of their own (`chore: version 0.2.0`), tagged `v0.2.0` here. |
| `./install.sh major` or `.\install.cmd major` | `1.4.2` → `2.0.0` | The same, tagged `v2.0.0`. |

`major` and `minor` never push: the installer says "Committed and tagged v0.2.0 here. Push it when you're ready." Other uncommitted changes stay as they are and stay out of that commit. They stop, changing nothing, when `Cargo.toml` or `Cargo.lock` has uncommitted changes, when a merge or rebase is in progress, when the tag already exists, in a shallow clone (run `git fetch --unshallow` first), and when the programs don't come from source (`--from`, prebuilt programs, or no `Cargo.toml`). A plain install in a shallow clone still builds, with a warning that the patch number may be low.

`--print-version` (`-PrintVersion` on Windows) works out the version, makes the bump if you asked for one, prints it and stops before building.

### Install prebuilt programs

If you have `tasktrail.exe` and `tasktraild.exe` (for example from a shared zip), put them next to `install.ps1` and run `.\install.cmd`. You can also point the installer at a folder that contains them:

```powershell
.\install.cmd -From C:\Downloads\tasktrail
```

### Installer options

| Option | Effect |
|---|---|
| `major`, `minor`, `patch` | The first argument: bump the version (see [Version numbers](#version-numbers)). `patch` is the same as none. |
| `-InstallDir <path>` | Install somewhere other than `%LOCALAPPDATA%\Programs\tasktrail`. |
| `-From <folder>` | Install the programs found in that folder. |
| `-FromSource` | Build from source even when prebuilt programs are present. |
| `-NoPath` | Leave your user `PATH` unchanged. |
| `-NoProtocol` | Don't register `tasktrail://` links. |
| `-Uninstall` | Run `tasktrail uninstall` (see below). |
| `-DeleteData` | With `-Uninstall`, also delete your projects, cards and settings without asking. |
| `-Yes` | Never ask. Data is kept unless `-DeleteData` is given. |
| `-PrintVersion` | Print the version (after a bump, if one was asked for) and stop before building. |

### Updating

Pull the latest changes and run the installer again:

```powershell
git pull
.\install.cmd
```

Your data is kept. The running daemon is stopped before the files are replaced, and a fresh one starts the next time you open TaskTrail. Agents that were running at that point show as *interrupted*. Starting one again resumes its earlier conversation.

### Uninstalling

```powershell
tasktrail uninstall
```

`.\install.cmd -Uninstall` runs the same command. It removes the programs, the `PATH` entry, the `tasktrail://` registration, TaskTrail's git hooks in your repos and its VS Code extension, then asks whether to delete all TaskTrail data too, and if so which task worktrees and branches to remove. `--dry-run` only lists what it would remove. See [Removing TaskTrail](../README.md#removing-tasktrail) for the options and exactly what goes and what stays.

## Command line for scripts and AI agents

`tasktrail task <command>` does what the board does, without a window. Run it in the project's folder, or give `--project <id|name|path>` (or set `TASKTRAIL_PROJECT`). `--json` prints JSON; errors go to stderr with exit code 1, and `wait` exits 2 on a timeout. A task is its id (`TT-4`) or number (`4`); a board is its name or id (`review`, `wip`, `develop`).

| Command | What it does |
|---|---|
| `task list [--board B]` | The tasks, board by board. Also `task ls`. |
| `task show <task>` | Board, story, plan, branch, agents, checks, merges and history. |
| `task add <title> [--story S \| --story-file F] [--plan] [--id N]` | A new task on To do; `--plan` also starts its Planner. `--story-file -` reads standard input. `--id` gives a task that isn't in VivaOS its own number (`45` is `TT-45`). |
| `task import <codes> [--vivaos-project NAME]` | Bring VivaOS cards onto To do by their codes (`TK-0084,TK-0091`), from that VivaOS project (left out: VivaOS's first match for each code). Each says imported, already on the board, or not found; exit 3 when some were not found. |
| `task find <tasks>` | Where tasks are across every project: project, board, branch and the branches they were merged into. `--project` keeps it to those projects. Exit 3 when some were not found, 2 for an unknown project. The same as `tasktrail -f`. |
| `task time <task>` | The task's time: start, end, span (waits taken out), size, buffer, total, logged and what is left to log. |
| `task logged <task> <minutes>` | Count time the tracker took as logged, so it isn't logged again. The Commit & log skill runs it. |
| `task edit <task> [--title T] [--story S \| --story-file F]` | Change the title or story. `--size S\|M\|L\|XL`, on its own, sets the size. |
| `task link <task> [--parent TASK\|none] [--needs A,B\|none]` | Make it a part of another task, and say which tasks have to be done first. Shown on the board; it holds no agent back. |
| `task changes <task> [--apply N,N\|all] [--drop N,N\|all]` | What an agent proposes on the task (see [Work on cards](#work-on-cards)): list it, apply it or drop it. Exit 1 when one didn't fit. |
| `task archive <tasks>` | Archive finished tasks of a branch column. |
| `task move <task> <board> [--index N] [--merge whole\|own] [--with TASK] [--yes]` | Move it. Into a branch column it merges locally (never pushed). `--yes` allows stopping a working agent; `--merge` answers "whole branch or own commits". A task with no branch can't go to Work in Progress or Review: approve it first. |
| `task plan <task> [--from B] [--branch N] [--prefix P] [--existing B]` | Make the branch and worktree if the task has none (it stays on Planning), then start the Planner there. The source is `--from`, else the project's default source branch, else last time's, else the checkout's branch. |
| `task approve <task> [--from B] [--branch N] [--prefix P] [--existing B]` | The Worker starts in the task's worktree. A task planned without one gets it now, from these options. |
| `task agent <task> <agent> [--note TEXT]` | Start or resume an agent: `planner`, `worker`, `reviewer`, or one of yours, which gets the note for this run (see [Giving a card to an agent](#giving-a-card-to-an-agent)). |
| `task switch <task> claude\|opencode\|codex [--role R \| --all] [--model M] [--now]` | Switch one of the task's agents (the running one, else its next one) to another CLI and carry its work over, as `O` does on the board; prints what it did. `--now` switches in the middle of a turn. |
| `task checks <task>` | Run the checks and wait; exit 1 if they fail. |
| `task dev <task> start\|stop` | The task's dev server. |
| `task priority <task> low\|normal\|high` | Worker queue priority. |
| `task gate <task> enforce\|warn\|project` | The task's own review gate; `project` goes back to the project's setting. Refused in an agent's session. |
| `task findings <task> [--accept F2]` | The findings of its reviews with their state; `--accept` takes an open one as it is. Accepting is refused in an agent's session. |
| `task target <task> <branch\|none>` | The branch it is heading to. |
| `task log <task> [N]` | An agent session's output (latest by default). |
| `task wait <task> [--until plan-ready\|idle\|waiting\|<board>] [--timeout S]` | Block until it is true. |
| `task delete <task> --yes [--worktree] [--branch] [--sessions] [--all] [--force] [--wait]` | Delete it, with what you name: its worktree folder, its branch (implies the folder), its session history; `--all` names every part, and with none named the project's defaults apply (`delete.*`). The card goes at once and the rest runs as a [background job](#deleting-a-card). A folder with uncommitted changes, or a branch with work that is only here, is kept and the output says why; `--force` deletes it after a backup (`tasktrail deleted`). `--wait` waits for the job and exits 1 if a step failed. `--json` lists what was kept per part. |

Merge conflicts are resolved in the app (open the card, `C`): the command reports them and exits 1.

**Finding a task anywhere.** `tasktrail -f TK-0084,TT-3` shows where each task is, in every project: its project, board, branch and the branches it was merged into. A bare number is a TaskTrail task: `-f 84` finds `TT-84`. `-p <project>` keeps the search to that project (repeat it, or separate names with commas). In a terminal it draws a table you can move through; **Enter** opens the card. `--json` prints `{searched, hits}` for scripts.

## Quick start

```powershell
cd C:\code\my-app          # any git repository
tasktrail init             # make it a TaskTrail project (once)
tasktrail                  # open the board
```

On the board:

1. Press **`n`** to create a task. Give it a title and a story. It lands on **To do**.
2. Press **`c`** and **Enter** to plan it. The card moves to **Planning** and the **Planner** writes a plan. (**`p`** is optional: it lets you add your own words or pick a template first.) A task with only a title can be planned too: the Planner reads the code, asks you what the title leaves open, and lists what it assumed.
3. Read the plan, talk to the Planner to change it, then press **`W`** to **approve** it. TaskTrail makes the task's branch and worktree, moves the card to **Work in Progress**, and the **Worker** starts by itself.
4. When the Worker says it is done and the checks pass, the card moves to **Review** and the **Reviewer** checks it. Approved cards move to **Ready to merge**. Move the card onto a destination branch column to merge it.

Press **`?`** at any time for the full list of keys. You only need six of them to get started:

| Key | What it does |
|---|---|
| `n` | New task |
| `c` | Run an agent on the task |
| `m` | Move the task to another column |
| `Enter` | Open the task |
| `s` | Settings |
| `?` / `q` | Help / quit |

The bar at the bottom of the screen always shows the keys that fit where you are, and keeps to the common ones. **`?`** lists the rest, starting with these basics. In **Settings**, rarely used options stay hidden until you press **`a`**.

## Usage guide

### The board

```
┏ 1. To do ━━━━━━━━━━┓╭ 2. Planning ─────────╮╭ 3. Work in Progress ─╮╭ 4. Review ───────────╮╭ develop ──────╮
┃▌ TT-0DE1F5 ● ready ┃│ TT-5C80E2  ⟳ Planner ││ TT-7A21C4  ⟳ Worker  ││ TT-3B9F02 ○ Worker   ││ TT-118AD0     │
┃▌ Login page        ┃│ Invoice export       ││ Profile settings     ││ Password reset       ││ Sign-up form  │
┃                    ┃│                      ││ S: develop           ││ S: develop           ││               │
┃                    ┃│                      ││ B: feature/profile   ││ B: feature/reset     ││               │
```

- **To do:** new tasks, made by hand or imported. Nothing runs here; it is your list of what is waiting.
- **Planning:** tasks being planned. Running the Planner on a To do task (**`c`**) moves it here first.
- **Work in Progress:** tasks that have a branch and worktree, with their Worker active.
- **Review:** tasks whose Worker is done and whose checks passed, with their Reviewer active.
- **Ready to merge:** tasks the Reviewer approved, waiting for you to merge them.
- **Your agents' boards:** one for each agent you added, after Work in Progress or after Review (see [Your own agents](#your-own-agents)).
- **Destination columns:** one for each branch that tasks are merged into (`b` adds one). They are ordered by stage (dev, staging, production).
- **Project line:** a card from VivaOS shows **`P:`** and its VivaOS project on a line of its own under the title, on every column, so cards from different projects can be told apart.
- **Branch lines:** a card with a worktree shows **`S:`**, the branch it was made from, and **`B:`**, its worktree's branch, on lines of their own under the title, also while an agent works. With no known source (an existing branch whose fork point wasn't found) only **`B:`** shows. On Work in Progress and Review a click on **`B:`** opens the worktree in your editor.
- **Regular columns:** your own columns, such as *QA* (`b`, then choose *regular*).

#### A column's settings

Press **`,`** on a column (not a branch column) to set it up. **↑↓** choose the row, **←→** change it, **Enter** saves.

| Setting | Values | Starts as |
|---|---|---|
| **Name** | any name no other column has. Cards, commands and agents are unaffected. An agent's column is named in **Agent rules**. | |
| **Branch** | **not needed**; **made here**: a task without a branch gets one, from the default source branch (without one, Planning opens the branch dialog, and a column with no agent says so on the task); **required**: a task moves in only once it has its branch | Planning: made here. Work in Progress, Review, Ready to merge and agents' columns: required. Others: not needed |
| **Come back** | **always**; **not once it has a branch**; **never once it has left** (counted from when this version first moved the task) | To do and Planning: not once it has a branch. Others: always |
| **Agent** (Planning, Work in Progress, Review) | the column's own, or one of your agents | the column's own |
| **Restrictions** (files, reading, secrets, commands, git, web, and what may be done to cards) | **no limit**, or a narrower choice | Planning and Review: write notes, commands read and test, git read, as their agents start. Others: none |

- **To make the branch earlier**, set To do to *made here* and Planning to *not needed*. The Planner then works in that worktree. With Planning at *not needed* and no earlier column making one, the Planner reads your checkout.
- A column that requires a branch comes after those that make it. Work in Progress, Review and agents' columns always require one, because their agents work in the worktree.
- **A task that comes back to Planning with its branch** keeps the branch and worktree, its plan is approved again, and the Worker is told to read the new plan.

**Another agent on a column.** The job stays with the column (plan on Planning, do the work on Work in Progress, review on Review); the agent brings its model, its own instructions, its rules and its conversation. Give the same agent two columns and each task keeps one conversation across them: when the task moves on, the agent is told its new job. The agent's own permissions apply, so one that does the work needs rules that let it write and commit. A column's moves stay those of its job (**Agent rules**). `default` gives the column back.

**A column's restrictions** hold for whichever agent is there, on top of the agent's own rules: the stricter of the two counts, and a column never allows more. They are only restrictions: instructions and `.md` files belong to agents. The screen has the choices; an access list and rules of your own go in a file for `tasktrail board set <column> --rules <file.toml>`, written as `[permissions]`, `[cards]`, `[access]` and `[[rules]]` are in `rules.toml`.

Each tile shows the task id, its title, the agent's status (`⟳ working`, `? waiting for you`, `○ idle`, `✓ done`), its VivaOS project when it has one, and, once it has a branch, the branch and the branch it was made from. The line right under the title says what is happening now, or what waits for you and the key for it. Colour is kept for state: green goes well, yellow waits, red failed, cyan is done; the details are grey.

### The task workflow

```
To do ──► Planning ──► Work in Progress ◄──► Review ──► Ready to merge ──► destination branches
  │          │                 ▲                  │
  new or     └─ prompt,        └─ findings, or ───┘
  imported      Planner           work starts again
```

**Each agent works only on its own board.** The Planner runs on Planning, the Worker on Work in Progress, the Reviewer on Review, and each of your own agents on its column. Ready to merge, regular columns and destination columns have no agent. When a card leaves a board, that board's agent stops. Its conversation is kept, so **`c`** resumes it once the card is back. If the agent is working at that moment, TaskTrail asks before moving the card. Starting an agent from another board (for example, the Worker on a card in Review) moves the card to that agent's board first. The Run agent panel says so before you start.

1. **Plan.** New and imported tasks wait on **To do**. Press **`c`** on one and it moves to Planning and runs the **Planner**. Moving a To do card onto Planning by hand (drag, **`m`**, **Shift+→**) asks first: **`y`** moves it and starts the Planner, **`m`** only moves it. Preparing the card's prompt (**`p`**) is optional. **The worktree comes first:** the Planner plans from the code as it is, so a card with no worktree gets its branch and worktree before the Planner starts, and the card stays on Planning. With a **Default source branch** set, TaskTrail makes it by itself (the tile says *making the worktree, then the Planner…*). Without one, **`c`** opens the branch dialog (see step 2 for its choices) and **Enter** makes the worktree, then starts the Planner there. When TaskTrail starts a Planner by itself (an arrival rule, **`Ctrl+P`**) and no default source is set, the worktree starts from the source you used last time, else from your checkout's branch. The Planner reads the code and writes a plan without changing anything. Talk to it to refine the plan. To plan several tasks in a row, press **`Ctrl+P`** on the board: it asks how many tasks from the top of To do to plan (up to 10), and each gets its own Planner. When more plans wait for your approval than the **Plans waiting before a warning** setting allows (3 by default), the Planning column title shows a yellow warning. Cards show **no story** when they have only a title, and **→ branch** when you set where they are heading with **`t`**. New tasks get short numbers (`TT-1`, `TT-2`, …) that are never used twice. **`m`** on a Ready to merge card starts on the column of the branch it is heading to.
2. **Approve the plan and start the work.** When the Planner is done, the card stays on Planning marked **plan ready** and waits for you. Press **`W`** to approve it: the card goes to Work in Progress and the Worker starts in the worktree the Planner used. The branch dialog has these choices (it opens before the plan, or here for a card planned without a worktree):
   - **New branch + worktree:** pick the branch to start from (your own checked-out branch is tagged *your checkout*) and press **Enter**. Under the list are the **Environment** (one per `.env.local.{env}` file in your main checkout, then the ones added under **Environments** in Settings → This project), the picked one marked `‹ pathao ›`) and the **Prefix**; both start as last time's. **Tab** and **Shift+Tab** go from section to section (▸ marks the one you are in), and the other keys act only there: **↑ / ↓** and typing in the branch list, **← / →** on the environment. A click works too. **Enter** creates the branch from any section. The part after `@` is the task number, so TK-0084 becomes `feature/dev@tk-0084`. TaskTrail creates the branch and a worktree; your checkout is left as it is.
   - **Existing branch:** pick a branch that already exists. The tabs at the top are a section too: **Shift+Tab** from the list, then **← / →**.

   The Planner stops and the **Worker** starts by itself on the plan, inside the worktree. The card shows each step: creating the worktree, then *starting* until the Worker shows its first sign of work, then working.

   **`W`** approves in one key: it makes the branch and worktree from the project's **Default source branch** (or, without one, the source you used last time), with your last prefix and environment. It asks only when it can't: the first time in a project, or when that branch name is taken. Turn on **Approve plans automatically** (**`s`**, then **`a`** for the advanced settings) to skip your look at the plan: with a default source branch set, the branch is made and the Worker starts as soon as the Planner is done.
3. **Review.** When the Worker says it is done (`tasktrail agent done`, as its prompt tells it), the project's checks run in the worktree while the card is still in Work in Progress (see [Checks](#checks)). When they pass, the card moves to **Review** and the Worker stops. If the worktree has changes, **Commit & log** runs by itself (see [Committing](#committing)). Then the **Reviewer** reviews the work (see [The Reviewer](#the-reviewer)). A Worker turn that ends without *done* (for example, a question for you) leaves the card in Work in Progress, marked as waiting for you. Starting the Worker on a card in Review brings the card back to **Work in Progress**. You can also move cards between these columns yourself: a card you move onto Work in Progress or Review starts that board's agent, as when TaskTrail moves it there (its `on_arrival` rule), when the card has its worktree. Moving a card that is **plan ready** onto Work in Progress approves its plan the same way as **`W`**.
4. **Ready to merge.** A card the Reviewer approved waits here.
5. **Merge.** Move the card onto a destination branch column to merge its branch there.

> **Note:** Once a task has its branch, it can't return to Planning. Move it to Review instead. A task that never got a branch can move anywhere.

**Changing the plan after the work has started.** Press **`c`** on the card, then **`p`** (plan again), once its Worker is stopped. The Planner runs in the worktree and sends a new plan without touching the code. The card stays on Work in Progress. When the Planner is done, the Worker is started again and told to read the new plan.

### Preparing a card's prompt

Every agent prompt is assembled in this order, with parts separated by `---`:

| Part | What it is |
|---|---|
| **1. Instruction** | Optional. Your own words for this card, read first. Example: *"Keep the public API. Ask before adding a dependency."* |
| **2. Template** | A reusable template, written for stories, for issues, or for both. |
| **3. Story** | The card's story, either written in TaskTrail or loaded from VivaOS. Long stories are passed as a file reference. |

TaskTrail's own instructions for the role come after these parts, for example where the Planner should write its plan.

Press **`p`** on a card to open the prompt panel:

- Type the **instruction**, then **Tab** to the **template** and choose one with **← →**. Only templates that fit the card's kind (story or issue) are offered, and the default for that kind is selected for you.
- **Ctrl+T** writes a new template, **Ctrl+E** edits the chosen one, **Ctrl+D** makes it the default for stories or issues, and **Delete** pressed twice removes it.
- **Ctrl+S** saves the prompt. **Ctrl+R** saves it and runs the agent.

A card is **● ready** once its prompt has been saved with a template and the card has a story. Clearing the story, or deleting the card's template, makes it not ready again. The card view (**Enter**) shows the prompt's instruction, template, story length and ready state.

### Running agents

| Role | Runs in | What it does |
|---|---|---|
| **Planner** | Planning | Turns the story into a plan and sends it to the card's channel. Its rules don't let it change code. |
| **Worker** | Work in Progress | Does the work in the task's worktree and commits it. |
| **Reviewer** | Review | Reviews the work against the plan and the story, runs the tests, and sends its review with a verdict. It doesn't change code. |

- **`c`** opens the card's agent if it is running. Otherwise it opens the **Run agent** panel, where you choose the provider, model and prompt. **Enter** or **Ctrl+R** starts the agent.
- Inside an agent's terminal, every key goes to the agent. Press **Ctrl+]** to go back.
- **`a`** lists the open project's sessions with their status. Sessions keep running when TaskTrail is closed.
- **`P`** switches this window to another project. The list shows each project's running and waiting sessions; **Enter** (or its number) opens it here. Agents in every project keep running, and their notifications still appear.
- The **Model** row of the Run agent panel (**`M`**, **`p`**, or **`c`** then **`n`**) changes the model of the card's agent. The choice also becomes that provider's default for the role.
- The **Effort** row below it sets how hard the model thinks, for this card's agent only: the settings stay as they are. It offers what the provider lists for the chosen model, and *default* follows the settings: the project's effort, else the one for all projects, else the CLI's own. It counts from the agent's next start, also when that resumes its conversation, and only on the provider it was chosen for. opencode takes no effort. **Ctrl+S** saves without starting the agent.
- Starting an agent that has run before **resumes its earlier conversation**, as long as the provider and model are the same.
- **The Worker carries on the Planner's conversation.** The Worker's first start resumes the Planner's conversation on the Worker's own model, with the Worker's prompt as the next message, so it knows how the plan was worked out. It isn't told to read its brief again, since the plan and the story are already in that conversation, unless the plan was changed by hand after the Planner wrote it. This needs the same provider for both. The card's timeline says *carries on the Planner's conversation*. **Settings → All projects → Worker's first start** (`agents.worker_start`) chooses:
  - `always` (the default): carry it on whenever the CLI still has it.
  - `never`: a conversation of the Worker's own, with the brief.
  - `adaptive`: carry it on only when both use the same model (another model can't use the Planner's cache), the plan wasn't changed by hand, and the Planner's last call read no more than `agents.continue_below` tokens. When that size isn't known (Codex, opencode), it is carried on.

  With `never` and `adaptive`, and when the Worker runs on another provider, the Planner is asked to end its plan with a **Handover** section: what was decided, which files matter, what was ruled out and how to test. The choice and its reason are on the timeline and in the session's record. It is made once, at the Worker's first start: after a review, the Worker always resumes its own session.
- **Progress and restarts.** TaskTrail keeps its own note of each agent's last 10 steps and its last to-do list, from the agent's hooks, in the card's folder (`worker.auto-state.md`). An agent can also record where it is when it finishes a large part of the work, with `tasktrail agent state "<done, doing, next>"`; TaskTrail keeps that note in the card's folder (`worker.state.md`) and on its timeline. When the daemon starts, it starts again every agent that was running when it stopped (a crash, `tasktrail daemon stop`, the PC shutting down), in its own conversation, opening their projects if needed. An agent that was in the middle of its work is told it was restarted, with its own last note and then TaskTrail's, and carries on. One that was waiting for you just waits again. An agent whose card has moved off its board since then stays stopped, and the timeline says why. What was under way is kept on the card: a request an agent had made (`done`, `approve`, `send-back`) is carried out, checks that were running run again, and findings or a review round not given yet are given. Turn the agents' restart off with **Settings → All projects → Resume agents after a restart** (`agents.resume_after_restart`).
- When an agent needs you (a question), its card shows **? waiting** and a Windows notification appears. Click it to open that session.
- **Honest statuses.** An agent shows **◌ starting** until its first hook event, not *working*. If it shows nothing within 90 seconds (for example, it never got its prompt), or a working agent shows nothing for 15 minutes, the card shows **⚠ no activity** and a notification appears. **`c`** opens the agent to see why.
- **The card's channel.** The agents of a card hand over through its channel, not through files they write and read. The Planner sends its plan with `tasktrail agent send`, and the Reviewer sends its review together with its verdict. TaskTrail puts the plan and the story into the first prompt of the Worker, the Reviewer and your own agents, and keeps the open findings for the Worker. Only these go on the channel: an agent with nothing to hand over (the Worker's work is its commits) can't send. `tasktrail channel` shows it, to you and to the agents.
- **Changing a plan by hand.** `tasktrail channel <card> --only plan > plan.md` gives you its text. Edit it and save it as `plan.md` in the card's folder: a file there that is newer than the last plan sent counts as the plan. Plans and reviews of older cards, which are such files, keep working.
- **The Worker's brief** is the plan with the original story below it, at the top of its prompt. A long one (over 8,000 characters) isn't repeated there: the Worker is told how to read it. For a VivaOS card, the Planner is told to read the card's screenshots, attachments and latest comments with its VivaOS tools. The other agents are told that the card's description and comments, as they were when it was imported, are already in the story, and to read the card again only if they need its screenshots or later comments.
- **Agents at once.** At most 3 agents run at the same time, across all projects: Planners, Workers, Reviewers and agents of your own together (**Settings → All projects → Agents at once**, `agents.max_workers`; `0` means no limit). Commit & log and the resolver don't count. Starting another one puts it in a queue on its card (**… Worker queued (2nd)**), and it starts by itself when a slot frees up. To make room, an agent that has been idle for a minute, isn't open in a window and has no checks or Commit & log running is closed (a Planner whose plan is ready, for example); its card says so, and **`c`** resumes it later. **`c`** on a queued card offers to take it out of the queue. When the daemon restarts, queued agents queue again (unless **Resume agents after a restart** is off; then **`c`** starts them).
- **Priority.** **`!`** cycles the card's priority: normal → high (**▲**) → low (**▼**). Waiting Workers start highest priority first, then in the order they were started. The card view shows the priority.
- **Notifications** come in three kinds, each of which can be turned off under **Settings → All projects**: *needs you*, *finished* (with the checks' result) and *problems* (an agent didn't start, went quiet or failed, or the checks failed). None appears for the session you're looking at.

#### Checks

Set **Settings → This project → Check command** (`checks.command`) to what should pass before you review, for example `npm run lint && npx tsc --noEmit`. When the Worker says it is done:

- The command runs in the task's worktree, and the card shows the result with the size of the change: **✓ 7f +210 −40**, or **✗ checks**. `{base}` in the command is replaced with where the task started.
- A failure goes back to the Worker as its next prompt, up to `checks.retries` times in a row (default 2). The prompt points first at a short report in the card's `checks-failure.md`: the command, its exit code, the error lines with a few lines around them, and the last 40 lines. The whole output stays in `checks.log`. After that, the card waits in Work in Progress with the failure on it.
- **Checked code isn't checked twice.** When the checks pass, the card keeps the command and a fingerprint of the code they ran on (every file and its content, so committing doesn't change it). While both are the same, the checks don't run again when the Worker finishes, and the Reviewer is told they already passed and not to run that command again. If the code changed while the checks ran, the pass isn't kept. Files git ignores aren't part of it: list the ones your checks depend on, such as your env file, in **Check inputs** (`checks.inputs`; only a hash of them is kept). Turn **Reuse passed checks** (`checks.reuse`) off if your checks depend on outside services.
- Without a check command, the card still shows the size of the change.
- If TaskTrail stops while the checks run, they run again when it starts.
- **`V`** runs the checks again by hand, always. The card view (**Enter**) shows the last lines of a failure.

#### Committing

With **Commit & log action** set to a Claude skill such as `/commit-log` (`commit.log_action`), the Worker doesn't commit. Its prompt tells it to leave that to TaskTrail. When a Worker turn passes the checks and the worktree has changes:

- TaskTrail runs `/commit-log <task id>` (for example `/commit-log TK-0084`) in its own Claude session in the worktree, on the **Commit & log model** (`commit.model`, default `sonnet`). The task id is passed in, so the commit is tagged `#TK-0084: …` even if the branch name doesn't say it.
- **A part of a VivaOS task follows that task.** A card without a VivaOS task of its own uses the code of the card it is a part of, or of the nearest one above that has a code: for TT-15, a part of TK-0104, it runs `/commit-log TK-0104`, says which VivaOS project that is in, and the commit, comment and log go there without a question. A part that is a VivaOS task itself keeps its own code.
- **`L`** (card view) runs the same session by hand.
- Turn **Commit & log after the Worker** (`commit.auto`) off to commit only by hand; the Worker then commits as it goes, as before.

### What each agent starts with

**Settings → All projects** and **Settings → This project** (press **`a`** for all settings) choose, for the Planner, the Worker and the Reviewer, what their CLI gets. The project's choice goes over the global one, and anything not chosen stays as the CLI is set up. Nothing is chosen at first.

| Choice | Claude Code | Codex | opencode |
|---|---|---|---|
| Browser | `--chrome`, `--no-chrome` | off only | off only |
| MCP servers: names (`playwright` is TaskTrail's own for the Reviewer), `none` or `all` | only those, from its own config | the others are off | the others' tools are hidden |
| Effort (a card can choose its own: **`M`**) | `--effort` | `model_reasoning_effort` | not supported |
| Skills off | `--disable-slash-commands` | not supported | skill loading is refused |

- **Off is always kept.** With the browser off, TaskTrail also refuses calls to browser tools, whichever CLI or MCP server they come from.
- **Counts for new sessions.** A session that is resumed keeps what it began with, since other tools would make the CLI read the whole conversation again. Only the effort is always the one chosen now: the card's, else the project's, else the one for all projects, else the CLI's own. For the same reason, the `adaptive` start only carries on the Planner's conversation when the Worker's choices are the same. With `always`, give both the same.
- **What can't be followed is said:** in the Run agent panel, and on the card's timeline when the agent starts (an older Claude Code without the flag, a server that isn't in its config).
- **MCP servers and secrets.** For Claude Code, the chosen servers' entries are copied to a file in the session's daemon folder, which is deleted when the session ends. claude.ai connectors can't be chosen by name: any choice but `all` leaves them out.

### Agent rules

Each agent has a **job** and **rules** that you write: **`s`** → **Agent rules**.

- **The job** is what the agent should do, in your words. It goes into the agent's first prompt.
- **The rules** say what the agent may do. They are never sent in a prompt. TaskTrail checks every tool call the agent makes (file edits, commands, git) and stops a call that breaks a rule. Only then is the agent told that rule's message.
- **No permission prompts.** The rules decide everything, so an agent never waits for you to allow a step. When Claude Code, Codex or opencode still asks (one of your own `ask` rules, a `.env` file, leaving Codex's sandbox), `tasktrail hook` answers: allowed when your rules allow it, refused with the reason when they don't. Your `ask` rules in those programs therefore don't stop TaskTrail's agents; their `deny` rules still do. A removal that could take a drive, your home folder or a whole checkout, or whose target isn't clear (`rm -rf $DIR`), is refused. With `agents.codex_sandbox` on, Codex can't leave its sandbox at all. Commit & log works without rules: its requests are allowed, except such a removal. A question an agent asks you still waits for you, and so do the prompts of a Claude session you start yourself.
- **Defaults.** The Planner may not write files (its plan goes to the card's channel), and may run only commands that read (`ls`, `rg`, `git log`, …). The Worker may write only inside its worktree (and the temp folder), and may not push, merge, rebase, reset `--hard`, clean or switch branches. The Reviewer may write only in the temp folder (its review goes to the card's channel), may run only commands that read or run tests and checks (`cargo test`, `npm test`, `pytest`, `go test`, …), and may use only read-only git.
- **Kinds of rule.** `write` and `read` (file paths, `**` for any folders), `shell` (commands, `*` for any text), `git` (the git command after git's own options, so `git -C x push -f` is `push -f`) and `tool` (tool names such as `WebFetch` or `mcp__*`). A rule has `deny` patterns, which are always stopped, and/or `only` patterns, outside which everything is stopped. Command lines are split at `&&`, `||`, `;` and `|`, and each part is checked. `> file` counts as a write.
- **What a command really does.** TaskTrail looks inside `env`, `command`, `time`, `xargs`, `find -exec` and the like, follows `cd` and the variables a line sets, and leaves out comments and the text of here-documents. The files that `cp`, `mv`, `rm`, `tee`, `sed -i`, `sort -o`, `Set-Content`, `Copy-Item` and similar commands change count as writes. Git by another name counts as what it does: an alias for `push`, `checkout main` (a switch) or `update-ref`. A git command that changes another repo, or your own checkout, counts as a write there. To take back a file, agents use `git checkout -- <file>`.
- **Always on.** Agents can't change TaskTrail's own files (the rules, the settings, the cards' records), run `tasktrail config set`, or write to the tracker: they can read it, and TaskTrail and Commit & log write there. To let a project's agent write to the tracker, add a rule named `tracker is read-only` with `off = true` for that agent. It counts from the agent's next start.
- **For all projects, or one.** **`g`** switches between the rules for all projects and this project's own. A project's rules add to the others. A project rule with the same name replaces the global rule, and `off = yes` turns it off.
- **Keys:** **`r`** next agent · **Enter** change the job or a row · **`n`** new rule written by hand (advanced) · **`d`** remove · **`i`** open the agent's instructions file · **`o`** open the shown `rules.toml` in your editor · **`t`** test a call, for example `git push` or `write src/main.rs` · **`a`** add a column agent or a card agent · **`x`** remove that agent.
- **Live.** Changed rules apply at a running agent's next step.
- **Safe when broken.** If the rules files don't read, agents don't start, and a running agent's calls are stopped until they are fixed. An agent whose calls run without the check (for example, Codex before you trust its hooks) is stopped.
- **No pushing.** TaskTrail also adds a `pre-push` git hook that refuses any push made from an agent's session. Your own pushes are not affected.
- **After each turn.** A script can do what no command shows. So TaskTrail compares git before and after a turn, and writes on the timeline when the worktree is on another branch, the task's branch changed on the remote, a branch nobody has checked out moved, or the code changed during the Reviewer's turn. With the review gate on `enforce`, an approval is refused while the worktree is on another branch or the code isn't what the Reviewer's turn began with. If you changed the code yourself during that turn, move the card on with **`m`**.
- **What this is not.** The rules check an agent's tool calls. They are not a sandbox of the operating system, and don't stop what a script does. `read` rules, such as the one for secret files, cover the agent's file tools, uploads to a page and, for what they `deny`, the files that commands name (`cat`, `grep`, `Get-Content`, `cp`, `source`, `< file`, …). A search through a whole folder (`grep -r`) or a script can still show one. Codex has a sandbox of its own that you can turn on (`agents.codex_sandbox`). Git's folder is read-only in it, so Codex agents can't commit: keep **Commit & log** on.
- **Older Claude Code.** Before 2.1.295, Claude Code runs a step when the check itself fails. The Run agent panel and the timeline say so.
- **Access: start from everything or from nothing.** Under **Access**, **←→** on **It may do** picks where the agent starts:
  - *everything, except what I limit*: no limits but the ones you add. It still can't push or change TaskTrail's own files, and your own advanced rules still count. The permissions don't count, so they aren't shown.
  - *by the permissions below*: as before. What you add under Access limits it further.
  - *nothing, except what I allow*: only what you list runs (see below).
- **One row for each file or folder.** **+ add a file or folder**, type its path, then **←→** picks what the agent may do with it: **no access** or **read only**, and beside *nothing, except what I allow* also **read and change** (it makes and deletes no files) or **read and write**. `src` is the folder with all in it, `.` the whole project; `*` and `**` work too. **Enter** edits the path, **d** removes the row. *No access* wins over any other row. Files that are read only or have no access keep that when you switch **It may do**.
- **Nothing, except what you allow.** Then only these run:
  - **Files and folders** you add. Besides **←→**, each has a checkbox for **read**, **change**, **create** and **delete** (keys **1** to **4**, or a click), for a mix the four choices don't have. Changing needs reading, so the two are ticked together.
  - **Commands** you add. `npm test` is only that; `npm test *` takes any arguments. Commands that only show files (`cat`, `head`, `ls`, `rg`, `grep`) run on the files it may read. Git only looks or commits.
  - **Other tools** you add, such as `mcp__github__*`. Secret files, git, the web and the browser keep their own switches.
  - Always allowed: reading the card's folder, and TaskTrail's own commands.
- **Blocking a command.** **+ block a command** counts whatever **It may do** says, and wins over everything allowed.
- **What the list can't see.** TaskTrail checks the command, not what the program then does: an allowed `npm test` could write elsewhere, and `git diff` can show files that aren't listed. So when the agent says it is done, TaskTrail compares what changed in the worktree since the agent's first step with the list, and refuses if anything else did. It doesn't look at files git ignores, at anything outside the worktree, or at a folder that several tasks share.
- **For one project.** A project's access list takes the place of the one for all projects (it starts as a copy); **`u`** goes back.
- An older TaskTrail doesn't read a rules file with an access list in it.
- The rules are kept in `data\rules.toml` (all projects) and `data\projects\<id>\rules.toml`. You can also edit them by hand (**`o`** opens the one you are looking at); the file explains the format. If a file was changed by hand while the screen was open, the screen's next change isn't saved: it shows the file as it is now, so nothing you wrote is lost. `tasktrail rules show` checks them.

### Your instructions for each agent

You can write each agent's steps yourself, in a Markdown file in the **`agents`** folder inside the data folder (for example `D:\tasktraildata\agents\`): `planner.md`, `worker.md`, `reviewer.md`, and `<name>.md` for an agent you added. The daemon makes the folder, with a `README.md` that explains it.

- **Open it.** **`s`** → **Agent rules**, choose the agent with **`r`**, then **`i`** (or **Enter** on the **Instructions file** row) opens its file in your editor; it is made empty if it isn't there. `tasktrail agents` prints the folder and which files are in use.
- **What it replaces.** A file with text in it is the agent's identity and its whole job. It opens the prompt under **Who you are**, ahead of the card's instruction and template, and TaskTrail's own "You are the Worker …" and job text, and the **Extra instructions** from Agent rules, are left out. Under **This task (from TaskTrail)**, TaskTrail still tells the agent what it must know to work in TaskTrail: which task it is and its place on the board ("On TaskTrail's board you are this card's Worker"), what the story and the plan are, where its own result goes, the branch, the commit rule, the Reviewer's changes and checks, the VivaOS card, and the commands it moves the card with. The rules' permissions still apply. An empty file, or none, keeps TaskTrail's own identity and job, word for word. So without a `reviewer.md` the Reviewer works from TaskTrail's default prompt: test the work against the story and the plan, then review the code.
- **Placeholders** are filled in for the task: `{code}`, `{title}`, `{story}`, `{plan}`, `{brief}`, `{review}`, `{branch}`, `{worktree}`, `{repo}`, `{card}` (the card's folder), `{temp}`, `{home}`. `{plan}` and `{review}` become the card's channel with the command that sends or shows it, so "write the plan to {plan}" and "read {plan}" both work.
- **After a compaction.** When Claude Code or Codex compacts a long conversation, TaskTrail tells the agent again who it is, how far the review is, how it finishes, and to read its first prompt again. That prompt is kept as `<agent>.prompt.md` in the card's folder. opencode has no hook for this.
- **When.** A change applies at the agent's next start. A running agent keeps the instructions it started with. One that resumes an earlier conversation is told with TaskTrail's next message to it (a review round, the findings): the changed parts are in `<agent>.instructions.md` in the card's folder. Conversations from before this was kept aren't told.

### Agent moves

Agents move cards between boards themselves, through TaskTrail, and your rules decide which moves are allowed.

- **The commands.** An agent runs `tasktrail agent done` when its work is finished (the Reviewer runs `tasktrail agent approve` instead), `tasktrail agent stay --reason "<why>"` when it needs you, or `tasktrail agent send-back --to <board> --findings <file>` to send the card back. Each agent is told about them in one line. TaskTrail checks the move against the rules at once, answers the agent, and carries the move out when the agent's turn ends.
- **Allowed moves.** Each agent has a **Moves** setting: `next` (may it move the card on to the next board), `back` (the boards it may send a card back to) and `on_arrival` (`start`: the agent starts by itself when a card arrives on its board, whether TaskTrail or you moved it there; `wait`: you start it). A refused move tells the agent why, and the card stays.
- **Defaults.** The Planner's finished plan waits for you to approve it (**`W`**), and then the Worker starts by itself. The Worker moves its card on to Review and starts by itself. The Reviewer starts by itself, moves an approved card on to Ready to merge, and may send a card back to Work in Progress.
- **From the plan to the work.** When the Planner is done, its plan must exist. The card then waits on Planning as **plan ready** until you approve it with **`W`**, which makes its branch (from the **Default source branch** when the project has one), moves the card to Work in Progress and starts the Worker. With **Approve plans automatically** on and a default source branch set, this happens as soon as the Planner is done.
- **Waiting cards.** A card that waits for you shows **⏸** and the reason on the board and in the card view. It clears when the agent runs again or the card moves.
- **Setting them.** In **Agent rules**, the **Moves** row (second row; third for your own agents) takes one line, for example `next = yes | back = wip | on arrival = start`. An empty line goes back to the default. In the rules files it is a `[worker.moves]` section with `next`, `back` and `on_arrival`. A project's section replaces the one for all projects.
- Moves you make yourself are never limited, and an agent doesn't start when you drag a card.

### The Reviewer

- **When it runs.** After the Worker's turn passes the checks (and after **Commit & log**, if a skill runs it), the Reviewer starts on the card in the worktree. A Reviewer that ran before on the card goes on in its own conversation, which starts with the next round (typed into its session if it is still open).
- **Waiting for Commit & log.** While a Commit & log run commits the Worker's changes, its tile says **committing** (with a spinner) instead of *Worker done*, and the card view has a **Committing** row. If the run asks you something, the tile says **commit needs you**: answer it in the session list (**`a`**). The card also says *the Reviewer starts once Commit & log has committed the Worker's changes*. If that run stops to ask you something, the card says so. The Reviewer never waits more than 5 minutes: after that it starts anyway, and the timeline says why. A daemon restart during the wait starts the Reviewer too.
- **Testing first, then the code.** Each round has two steps. The Reviewer starts with the plan, the story, the check results and the *names* of the changed files, and tests the work. It records the result with `tasktrail agent tested`:
  - `--result passed`: TaskTrail notes exactly which code was tested and answers with the diff to review.
  - `--result failed`: the code isn't reviewed this round; the findings go back to the Worker.
  - `--result blocked --why "<why>"`: the card waits in Review for you, with the reason.

  Until testing is recorded, `git diff`, `git show` and `git log -p` are stopped for the Reviewer (not in opencode, whose rules can't be lifted while it runs). It can still open the source files: TaskTrail holds the order of the steps, not what the model reads. Its job (**Agent rules**) can add your own review steps.
- **Its verdict.** Its review says `Verdict: approve` or `Verdict: changes needed`, what it checked, and at the end a `tasktrail-review` block with each acceptance criterion and finding. It gives the review with its verdict, in one command: `tasktrail agent approve --review -` or `tasktrail agent send-back --to wip --findings -` (`-` is standard input). `done` is refused for the Reviewer.
- **What an approval needs.** All of this, checked when the Reviewer asks and again when its turn ends; a refusal says what is missing:
  - testing passed in this round, on exactly the code that is there now;
  - a review from this round that approves, with every criterion passed (or not applicable, with the reason) and no blocking finding;
  - nothing left uncommitted (not asked for in your main checkout or a worktree that several cards share, where the changes may not be this card's);
  - the project's checks passed on this code. If they aren't known to, TaskTrail runs them before the card moves on; if they fail, the card goes back to the Worker.

  If the code changes between the approval and the move, the card stays and the Reviewer is told to test again, twice at most; then it waits for you.
- **Enforce or warn.** **Settings → This project → Review gate** (`review_gate`) is `enforce`. With `warn`, only the approving review of this round is required: the rest is noted on the timeline and the card moves on. A task can have its own choice: **`g`** in the card view, or `tasktrail task gate`. It wins over the project's setting, counts at once (also for a Reviewer that is running), and goes with a clone.
- **After the approval.** If one of your own agents works after Review and the code changed, the card goes back to Review instead of on to Ready to merge (this counts as a round). A card in Ready to merge says **changed since review** when its code is no longer what was approved (looked at when a commit lands or the card moves), and **not reviewed** when you moved it there past the Reviewer. You can always move cards by hand.
- **What is kept.** Each round is saved as `reviews/<n>.json` in the card's folder: the code, the criteria with their evidence, the findings and the verdict. Each piece of evidence has a source: `verified` (TaskTrail ran that check on this code and it passed), `observed` (TaskTrail saw the agent run it, not how it ended) or `reported` (only the agent says so).
- **Lock files and later rounds.** The diffs the Reviewer, your own agents and a clone's agents are given leave lock files out (`Cargo.lock`, `package-lock.json`, `yarn.lock`, `pnpm-lock.yaml` and the like); they are told which lock files changed. After a send-back, the next round names the range of the Worker's new commits since the last review.
- **Findings go back to the Worker.** The card returns to Work in Progress, and the Worker goes on in its own conversation with its open findings as its next prompt (typed into its session if it is still open; Enter is pressed again if the CLI doesn't take it at once). When it is done, the card goes to Review again and the Reviewer does the next round.
- **Findings have ids.** TaskTrail gives each finding an id (`F1`, `F2`, …) that is never used again on that card, and keeps them all in the card's `findings.json`. `tasktrail channel --only findings` lists only what is open. In a later round the Reviewer says of each open finding whether it is `fixed`, `open` or `not tested`; without that, neither its approval nor its send-back is taken (with the gate on `warn`, it is). A review without a readable `tasktrail-review` block still goes back, as one finding.
- **A finding that doesn't get fixed.** When a blocking finding is still open after the Worker had two tries at it, the card waits in Review for you: **`c`** on the Worker starts one more round. If you can live with it, `tasktrail task findings <task> --accept F2` takes it as it is, and a card that was waiting goes on with its Reviewer by itself.
- **Results that are kept.** A criterion that passed isn't tested again in the next round when the review named the files that make it work and none of them changed since. Failed ones, and ones a finding was about, are always tested again. In `reviews/<n>.json` a kept result says the round it is from (`carried_from`).
- **After a rebase.** When the last reviewed commit is no longer in the branch's history, no result is kept and the next round reviews the task's whole change.
- **Review rounds.** A card goes back at most 3 times (**Settings → This project → Review rounds**, `review_rounds`). After that, the Reviewer's send-back is refused, its findings are kept, and the card waits in Review for you (**⏸**). Send-backs from your own agents count too. The count starts again when the card reaches Ready to merge.
- **No verdict.** If the Reviewer ends its turn without approving or sending the card back, the card waits in Review for you.
- The card view shows the Reviewer's state, how many times the card was sent back and the ids of its open findings. `tasktrail team` lists the review and the findings.

#### Agents asking each other

An agent can ask another of the card's agents about its work, for example the Worker asks the Reviewer what a finding means. You decide who may ask whom, and nobody may until you turn it on: **Settings → Agent links**. The chosen agent (**`r`**, or a click on its name) is on the left and the others are on the right, with an arrow each way: a click or **Space** switches an arrow, and it counts at once. Your own agents are there too: any agent can be linked to any other, each way on its own. When you remove an agent, its links go with it.

- **What happens.** The agent runs `tasktrail agent ask reviewer "…"` and waits. A copy of the Reviewer's conversation answers, on the Reviewer's model, with no tools. The card doesn't move, no slot is used, and the Reviewer's own conversation stays as it was. For an agent that ran on opencode or Codex, Claude answers from its session notes (`tasktrail context`).
- **Limits.** An agent may ask 3 questions per session (**Questions per session**). It can ask only an agent that has worked on the card. A Worker that carries on the Planner's conversation can't ask the Planner, as it has that conversation itself.
- **Tokens.** Each question reads the other agent's whole conversation again. The timeline says how many tokens it took; they aren't in the card's token counts.
- **What was said.** `tasktrail channel --only questions` prints the questions and answers. When an answer takes longer than 100 seconds, the agent goes on and finds it there.

**The Reviewer's browser**

- **You choose the browser.** **Settings → All projects → Reviewer: test browser** (`capabilities.reviewer.test_browser`; a project can have its own):
  - `default`: Claude in Chrome. If that isn't there or isn't connected, Playwright.
  - `chrome`: only Claude in Chrome, your own browser with your logins. If it isn't there, the Reviewer records its testing as blocked.
  - `playwright`: only Playwright, in a window of its own. When the app needs a login, the Reviewer opens the login page and asks you to sign in there. Each Reviewer has a login of its own, which is gone when its session closes.

  It counts for new sessions, and calls to the other browser are refused. Codex and opencode have no Claude in Chrome, so their Reviewers always test with Playwright. TaskTrail gives the Reviewer Playwright itself (`@playwright/mcp`, through `npx`: needs Node.js 20 or newer, and the first start downloads it) when the project has a dev command or you chose it.
- **What Playwright's browser is.** It has none of your logins, no window (unless you chose `playwright`), and forgets everything when it closes. Its screenshots go to `tasktrail-browser` in the temp folder. Its tool that runs code on your machine is refused. A file that an agent uploads to a page, in either browser, counts as read, so the rules about secret files apply.
- **Without Playwright.** Turn the Reviewer's browser off, or choose its MCP servers without `playwright` in the list. If you set up a server named `playwright` in the CLI yourself, that one is used.
- **You choose who waits.** Tasks on one domain share the login in Chrome, so a Reviewer that signs in as someone else changes it for the others. **Settings → All projects → Reviewers testing in Chrome** (`agents.browser_turns`):
  - `together` (the default): all test at the same time.
  - `same_domain`: a Reviewer waits while another tests an app on the same domain. `invoice.example.com` and `inventory.example.com` count as one domain, and so do all tasks on `localhost`.
  - `one_by_one`: one Reviewer tests at a time.

  One that waits stays in the queue, and its card says whom it waits for. The turn ends when the Reviewer records its testing, or after it has waited 10 minutes for you. Reviewers that test in Playwright never wait.
- **Only the task's app.** The Reviewer's browser opens the task's own address, its linked projects' and the hosts in `dev.test_hosts` (a login page, say). Without a known address, it opens only this machine. `*` allows any site.
- **`curl`** to the task's own app runs too, but not with options that write files or send one.
- **Whose server answers.** When something TaskTrail didn't start for the task answers at its address, the agent is told to check that it is this task's code, and testing done there is noted on the timeline.
- **Limits.** These rules check the address of a tool call. Links, redirects and scripts on a page aren't covered, and TaskTrail can't see which backend the app talks to. Workers' browsers don't take turns.

### Your own agents

Besides the Planner, Worker and Reviewer, you can add agents of your own. There are two types:

| Type | Where it works |
|---|---|
| **Column agent** | It has a board of its own and works on each card that lands there. |
| **Card agent** | It has no board. You give it a card, or every card of a column that has no agent (see [Giving a card to an agent](#giving-a-card-to-an-agent)). |

Only a card agent can be given a card with **`@`**. The **Type** row in **Agent rules** changes an agent's type; a column agent that becomes a card agent leaves its board behind as a regular column.

#### Column agents

For example, a *Security* agent that looks at every approved card before it is ready to merge. The four built-in boards stay as they are.

- **Adding one:** **`s`** → **Agent rules**, then **`a`**, choose **Column agent**, and type its name. It gets a board named after it, after Review, and rules to start from: it may change nothing but the temp folder, run only commands that read or test, and use only read-only git. Write its **Job** (what it should check or do), and look over its rules and moves.
- **Where its board goes:** the **Its column** row renames it, or takes over one of your columns. The **Runs** row places it: `after = review` puts the board between Review and Ready to merge. `after = wip` puts it between Work in Progress and Review, so it looks at the Worker's turn before the Reviewer. Several agents in the same place come in the order they are listed.
- **How it runs:** like the Reviewer, in the card's worktree. It starts by itself when a card arrives on its board, and its prompt says where the work is and gives its job. When it is finished it runs `tasktrail agent done`, and the card moves on to the next board. If the Worker has to change something, it runs `tasktrail agent send-back --to wip --findings -` with its findings. The Worker gets the findings, and when the Worker is done the card goes through the boards again. Its send-backs count against the review rounds.
- **Its moves** work as for the other agents: by default `next = yes | back = wip | on arrival = start`.
- **For all projects, or one.** An agent in the rules for all projects has a board in every project. In a project's own rules (**`g`**), you can change its board's name and place, add rules, or remove it for that project only (**`x`** there turns it off with `off = true`).
- **Removing one:** **`x`**. Its board stays as a regular column, with its cards on it. An agent's board can't be removed with **`B`** while the agent exists.
- **In files:** each agent is an `[[agent]]` entry in `rules.toml`, with `name`, `column`, `after`, `job`, `[[agent.rule]]` and `[agent.moves]`. `after = "none"` makes it a card agent. The file explains the format. An agent without rules may do anything, so give it some.
- `tasktrail team` lists your agents with the others, and the card view shows their state.

### Giving a card to an agent

A card agent doesn't need a board. On any card whose column has no agent of its own (To do, Ready to merge, your own columns, branch columns), press **`@`**, choose the agent, type a note for this run if you like, and press **Enter**. The window says in words what the agent may do there.

- **Ready-made agents** are in the list from the start; giving one adds it to your Agent rules, where you can change it:

  | Agent | What it does |
  |---|---|
  | Splitter | Splits a task into smaller ones that can each be planned, built and merged alone |
  | Story writer | Writes the task's story: what, why, and when it is done |
  | Estimator | Sets the size, and says why |
  | Board tidier | Finds doubles, old cards and wrong priorities |
  | Researcher | Finds out how it could be done, and reports |
  | Helper | Does what your note says |

- **Your own:** **+ a new agent…** at the end of the list, or **`a`** → **Card agent** in Agent rules.
- **What it leaves:** a **report**, shown in the card view and named to the agents that come later, so what the Researcher finds on To do reaches the Planner. The card stays where it is; its tile says **report ready**.
- **Your code:** it reads the card's worktree if there is one, else the main checkout, and can't change either. Only on a column of your own, on a card with its own worktree, do its own permissions count.
- **Every card of a column:** set **For** to *every card that comes to …*. The column's title then names the agent. Cards already there are left alone, and so are cards an agent made or moved. **`@`** on the column's title changes it or takes it off.
- One agent works on a card at a time. Moving the card away stops it. **`c`** opens or resumes it. Its time isn't part of the task's logged time.
- Where the Planner, Worker, Reviewer or a column agent works, **`c`** starts that one, and **`@`** says so.

### Work on cards

Agents work on cards with the same `tasktrail task` commands you have. **`s`** → **Agent rules** → **What it does to cards** says how far that goes:

| | only looks | proposes, I approve | does it itself |
|---|---|---|---|
| New cards, changes, moves | no | you approve | at once, on its own card and that card's parts; you approve the rest |
| Starting agents, merging, archiving, deleting | no | no | you approve |

- Your own agents start with *proposes*; the Planner, Worker and Reviewer only look. **Enter** on the row opens each action on its own.
- Listing, showing and finding cards is always allowed. The review gate, accepting findings, forced deletes, logged time, imports and settings are always yours alone.
- This counts whatever **It may do** says, *everything* too.
- **The list.** What an agent proposes changes nothing yet. The card's tile says **5 changes to look at**; **Enter** or **`@`** opens the list, with the selected change in full and a changed story line by line:

  | Key | Action |
  |---|---|
  | `Enter` | Apply the ticked ones, from the top down |
  | `Space`, `a` | Tick one, all or none |
  | `e` | Edit the proposed title and story |
  | `Shift+↑ ↓` / `K J` | Change the order |
  | `d`, `D` | Drop the selected one, or all |
  | `r` | Send the list back to the agent with what should be different |
  | `Esc` | Leave it for later |

- A change that no longer fits (you edited the story since, or moved the card) stays on the list and says why, with those that need it. The rest goes through.
- **New cards** become **parts** of the card the agent works on. They take its target branch and priority, land at the top of To do in order, and start no agent. With VivaOS they are local cards. A run makes 20 at most.
- **Parts and needs** show on the tile (*2/5 parts done · needs TT-13*) and in the card view. They hold no agent back. A card on a branch column, or archived, counts as done.

### Cards with parts

A card can be split into parts (`tasktrail task link TT-16 --parent TK-0104`, or an agent's proposal). This group has nothing to do with a [shared worktree](#shared-worktrees): parts can each have a branch of their own, and cards that share a worktree need no common parent.

- **Seeing it:** a part's tile has a link under its title, **↳ TK-0104 Add print option…**, and the card it belongs to says **2/9 parts done**. Click either one, or press **`^`**: on a part it opens the card it belongs to, on a card with parts it lists them, also those in other columns or hidden by the filter. Both links are at the top of the task view too.
- **Moving the card moves its parts.** Moving on takes the parts that are behind the new column; moving back takes those past it. A part that is already further in that direction stays, so approved work isn't pulled back. Each part moves as if you moved it by hand: the agent of the column it leaves stops (you are asked first when one is working), and the new column's agent may start in a part that has its worktree. A part that can't go stays, and the message says why.
- **When all parts are in one column, the card goes there too,** however they got there. It starts no agent. It stays while one of its own agents is working, while it has an open merge, or, for a branch column, while its own branch isn't merged there; its timeline says so.
- **Without a branch of its own** the card still moves to Work in Progress and on. Moving it onto a branch column merges its parts, after one question, and the card follows when the last one is in. A part without a branch is named and stays.
- What an agent moves with `tasktrail task move` takes no parts along.

### Agent sessions, commits and the team

Everything an agent did stays on its card.

- **Every session is kept.** Each time an agent starts or resumes, the card records it: the agent, provider and model, when it started and ended, how it ended, how many steps the rules stopped, and the CLI's own transcript file. For a Claude session, the tokens it used (its subagents' too) are read from its transcript after each turn and when it ends, written on the card's timeline at the end (*Worker session 2: 41k in · 3k out · 1.2M cached*) and shown in `tasktrail team`. Ended sessions without them, such as older ones or those cut short by a restart, are read when the project opens, while Claude still has the transcript. Its terminal output is saved too.
- **Each session's context.** At the end of each of an agent's turns, and once more when its session ends, TaskTrail writes the session's context to `sessions\<n>.context.md` in the card's folder, read from the CLI's own transcript: a header (the task, the agent and model, when it ran, how it ended, the boards it moved the card to, the session it carries on, and where the full transcript is), **Asked** (one line naming the files TaskTrail's prompt pointed at, and your instruction and template as you set them), **Conversation** (your messages and the agent's text replies, and the messages TaskTrail typed in as one line each) and **Result** (the files its edit tools changed, its commits and its last progress note). Tool calls and their results, the agent's thinking and the CLI's own text are left out, so reading a past session costs a fraction of its transcript. A resumed session, and a Worker carrying on the Planner's conversation, keep only what came after their own start. Claude's and Codex's transcripts are read; opencode's comes from `opencode export`. When a transcript can't be read, no file is written and the session's `.log` stays its record.
- **`tasktrail usage [<card>] [--by role|model|round|strategy] [--json]`** adds up what the agents spent, on one card or the whole project: new input, cache writes, cache reads, output, model calls, tool calls, compactions, and the middle session's context at its first call and at its largest. `round` is the review round a session started in, and `strategy` is how it started: fresh, resumed, or on the Planner's conversation. Commit & log by Claude's skill has its own line. The card view has the totals under **Tokens**. Codex and opencode sessions, and sessions whose transcript is gone, are counted as *not known* and never as 0. `tasktrail usage --compare` puts the project's planned tasks that reached Ready to merge side by side by how their Worker first started and on which models: tokens, model calls, the agents' time and review rounds per task, as the middle task with the smallest and largest.
- **`tasktrail context [<card>] [--role <agent>] [--session <n>]`** prints the card's context files in order, all sessions or one agent's or one session's. A session without a context file shows as one line naming its log. When an agent starts a new conversation on a card where it ran before (not a resumed one), its prompt ends with a line naming this command for its own earlier sessions. A clone's agents are pointed at the original's context files.
- **Reading a finished card's sessions.** On Ready to merge, on a branch column, or once merged: press **`c`**, choose an agent and press **Enter** to read its last session. The card stays where it is and no agent starts. To work on it again, press **`n`**, or **`c`** on a session in the **`H`** list (it asks first): the card goes back to that agent's board.
- **`H`** in the card's agents (**`c`**) lists the card's sessions, newest first. **Enter** shows a session's output (**`r`** reloads a running one). **`c`** goes back to that session: the card's agent for that role takes the session's provider and model, and the session resumes.
- **The card's commits.** After each agent turn, and whenever you open the card, TaskTrail reads the card's own commits on its branch and keeps their hashes on the card: commits tagged `#<card id>:`, and untagged ones made after the task started when no other card shares the branch. Parts that commit with their parent's code on one branch are told apart by whose Commit & log (or agent) was running when the commit was made. A commit that is later amended or rebased away stays listed, marked as no longer on the branch. The card view shows them.
- **`tasktrail team`** is the agent directory. For an agent's card it prints each agent's board, job and rules, and what each did there: the plan, the sessions with their context files (else their logs), and the commits. Agents are told in one line that it exists, and run it when they need it. Nothing of it goes into prompts. The rules always let it, `tasktrail channel` and `tasktrail context` run.

### AI providers

TaskTrail runs agents through the CLI of your choice:

| Provider | Install | Model setting |
|---|---|---|
| **Claude Code** | `npm i -g @anthropic-ai/claude-code` | one of the models your Claude Code offers (as in its `/model` picker): aliases such as `opus` and full names |
| **opencode** | [opencode.ai](https://opencode.ai) | one of the models `opencode models` lists (`provider/model`); empty uses opencode's own default |
| **Codex** | `npm i -g @openai/codex` | one of the models Codex lists; empty uses Codex's own default |

- **The default provider** is set in **Settings → All projects → Agent provider** (`s`), along with each provider's Planner, Worker and Reviewer models.
- **Models are picked from the provider's own list.** **Enter** on a model setting (also the Fetcher, Resolver and Commit & log models) lists the models that provider offers you right now, each with the provider's description; TaskTrail keeps no list of its own. Type to narrow it, **Enter** uses the highlighted one, **Ctrl+R** asks the provider again. opencode and Codex settings also offer the provider's own default. A name the provider doesn't list can still be typed and used as it is. On a Claude or Codex model of the Planner, Worker or Reviewer, **← →** also choose the agent's **effort**, saved with **Enter** (one setting for both providers: `capabilities.<role>.effort`). **Enter** on an agent's **effort** setting lists *default* and the levels its model offers, such as low, medium, high, xhigh and max. The same list fills the Model row of the Run agent panel and the resolver's model choice (**`M`**).
- **A card's provider** is set in the Run agent panel's **Provider** row (**← →**). Each card and role can use a different provider, so one task can run on Claude while another runs on opencode. Changing a card's provider starts a new session; the earlier one stays in the card's timeline. Changing it while that agent runs asks whether to switch it now (below) or only from its next start.
- **Switching an agent to another CLI at any time** (**`O`** on any card, in any column; the Run agent panel; `tasktrail task switch`). A small picker lists the CLIs that run on this computer, each with its model for that agent: first the CLI it switched from last ("Back to Claude"), then the others, and "all agents of this card". The switch is for the card's running agent, else its next one. The agent's work carries over:
  - *Running and between turns* (idle, or waiting for you): its terminal closes and it starts on the new CLI at once.
  - *In the middle of a turn:* the card says "switches to opencode after this turn", and the switch happens when the turn ends. **`O`** again (the first choice is then "… now"), or `--now`, switches at once: what it wrote stays in the worktree, the hand-over says the turn was cut off, and no checks or Commit & log run for that turn.
  - *Waiting for a slot:* it keeps its place in the queue and starts on the new CLI. *Not running:* the switch is for its next start, on any board.
  - *The hand-over.* The new conversation gets the agent's usual first prompt, then "Carrying on from <CLI>": why the last one stopped, its progress notes (its own and TaskTrail's), its last session's context (newest part first), what is uncommitted in the worktree (`git status --short`, `git diff --stat`), the commits so far, and the Reviewer's open findings in a send-back round. The context file is written at the switch too, so the last turn is in it. The timeline says, for example, "Worker: switched from Claude to opencode (you)".
  - *Switching back* to the CLI it came from resumes that CLI's own conversation while its transcript is still there, and types in what happened meanwhile: the other CLI's sessions, the new commits and the progress note. With the transcript gone, it is a new conversation with the hand-over.
  - Commit & log, VivaOS and the resolver aren't card agents: Commit & log and the resolver stay on Claude, and VivaOS talks to its bridge (see VivaOS integration).
- **Usage limits.** When an agent's CLI hits its usage limit, the agent shows "Claude limit · resets in 2h 10m" (or "resets 3pm" as Claude said it, or just "Claude limit") instead of working, and one notification says so for every agent that hits the same limit. A banner above the board says how many agents are paused and that **`O`** switches them; the picker then offers opencode first, then Codex, and one choice switches every paused agent. TaskTrail learns of the limit from Claude Code's `StopFailure` hook (a `rate_limit` error; given to Claude Code 2.1.300 and later), else from the limit message at the bottom of the agent's screen, which is also how Codex's and opencode's limits are found (and opencode's error event, through TaskTrail's plugin).
  - A `Stop` after the limit isn't the end of the turn: no checks and no Commit & log run for it.
  - While a CLI is at its limit, starting an agent on it offers another CLI first ("Start on opencode instead", or "Start on Claude anyway"), and a Worker waiting for a slot stays in the queue until you switch it or the limit resets.
  - At the reset (when its time is known), the banner goes and "Claude is available again" is shown. An agent that waited is told "Your usage limit has reset: carry on where you stopped." a minute later, unless it carried on by itself (Claude Code's own automatic continue). An agent switched away is offered the way back on the same key (the first choice is "Back to Claude"), or goes back by itself between turns with `agents.back_after_reset`. Without a known reset time, the limit is over as soon as an agent on that CLI works again.
  - **Another Claude account.** Log out and in to another account while Claude is at its limit, and TaskTrail notices within 15 seconds: the limit is over, the paused agents are told to carry on, and the waiting ones start.
  - A Commit & log that would start while Claude is at its limit waits (the card's timeline says so) and runs at the reset; the changes stay in the worktree. VivaOS reads and writes go to the vivaos bridge directly (see VivaOS integration), so they don't wait; the ones that still go through Claude do.
  - The time an agent waits on a limit is a wait ("the usage limit"), left out of the task's logged time.
  - **Settings → All projects → At a usage limit** (`agents.at_limit`): ask, switch by itself, or wait.
- **Finished cards.** Starting an agent on a card on Ready to merge, on a destination branch's column, or merged into any branch (one of your own columns counts only once its card has merged): when the agent's own conversation is still in its CLI's folder, it resumes as usual and nothing is added. When it is gone, open in another agent of the card, or the agent never ran there (a Reviewer the first time), it starts a new conversation whose prompt gets "Earlier work on this card" from the card's context files: newest sessions first, whole while they fit in about 6k tokens, then their header and result, then one line each, and a pointer to `tasktrail context`. A session without a context file shows as one line naming its log. On a card that isn't finished, a new conversation where the agent ran before gets only the line naming `tasktrail context`.
- **Whether a conversation can be resumed.** Claude: its `.jsonl` in Claude Code's `projects` folder. Codex: the transcript its hook named, or its `rollout-…-<id>.jsonl` under `CODEX_HOME` (else `~/.codex`) `sessions`; a Codex session whose rollout is gone starts a new conversation instead of failing. opencode: taken at its word for now.
- **Installation status** is shown in the panel as ✓ or ✗ for each CLI. A provider that isn't installed can't be started, and the panel says how to install it.
- **Codex** asks you once to trust the hooks TaskTrail adds. Run `tasktrail codex-hooks`, type `/hooks` and trust them. TaskTrail doesn't skip that step. Without them, a Codex agent's rules can't be checked, so TaskTrail stops it.
- **Fetcher and resolver:** VivaOS calls go to the vivaos bridge directly when they can (see VivaOS integration); the rest of them, and resolving merge conflicts, use Claude. These side runs are kept small: they start without the repo's `CLAUDE.md` and project settings, without slash commands and with a one-line system prompt. The VivaOS calls also load only the vivaos MCP server (its entry from Claude Code's own config, the repo's `.mcp.json` or the user's) and no built-in tools; the resolver loads no MCP servers and keeps its read-only tools. Each of these flags is used only when the installed Claude Code lists it in `claude --help` (read once per daemon start); without the vivaos entry, the VivaOS calls keep their MCP servers and settings.

### The task's time

The card view shows a **Time** panel on the right (at the top on a narrow window): when the task started (its first Planner session), when it reached **Ready to merge**, the time on the clock with the waits for you and for the Worker queue taken out, the task's size and the buffer added for it, the total, what was logged and what is left to log. The Planner rates the size (`tasktrail agent size`); **`z`** sets it yourself and **`b`** types the buffer. **`U`** suggests what is left to log. At **Ready to merge** TaskTrail logs the total itself (see [the worklog](#the-worklog)). A log action of a project without VivaOS gets it as `--time` (or `--no-time`). `tasktrail task time <task>` prints the same.

### Branches, worktrees and dev servers

TaskTrail's built-in setup prepares each task's worktree:

- **Branch names** follow the project's `branch_pattern` (default `{prefix}/{env}@{feature}`, for example `feature/dev@login-page`).
- **Env files** are copied from your main checkout. The task's environment file (`.env.local.{env}`) is used, falling back to `.env.local`.
- **Ports:** each task gets its own port block, and localhost URLs in its env files are rewritten to use it. Two tasks can run their dev servers side by side.
- **Dev server:** **`r`** starts it and **`x`** stops it; the board stays in front while it starts. **`r`** on a running server, or **`l`** in the card view, shows its output, and **`o`** opens it in the browser.
- **Editor:** **`v`** opens the task's worktree in your editor. If the editor command fails (for example, it isn't on `PATH`), TaskTrail says so.
- **TaskTrail for VS Code:** an extension in `editors/vscode`. The installer builds it when Node and npm are installed and runs `tasktrail editor install` (VS Code, Cursor or VSCodium, from Settings → Editor). When a window opens a task's worktree, its status bar shows the card (**⎇ TT-12 · Work in Progress**; a click opens it in TaskTrail), the tile shows **⌨ VS Code**, the card's history says when it was opened and closed, and the Time panel counts how long the window had focus. Other folders are left alone.
- **Missing worktrees:** if a task's worktree folder is deleted, its card shows **⚠ worktree folder gone** (shorter on a narrow card, such as **⚠ folder gone · w**). **`w`** makes it again from the task's branch, keeping where the task started.
- **Linked groups:** apps that call each other in local development, such as a frontend and its API, can be grouped so their tasks point at each other's ports. **`A`** opens the same branch in the other projects of the group.

Instead of the built-in setup, you can use Worktrunk (`git-wt`), your own script, or a plain `git worktree` (see `setup.provider` under [Configuration](#configuration)).

### Deleting a card

**`d`** opens **Delete task** at once. The usual delete is **`d`**, **Enter**: with a merged branch and nothing uncommitted every box is ticked, and the card goes with everything it made.

- **Three boxes:** the **worktree folder** (with its `node_modules`), the **branch** (with its helper branches and port block), and the **session history** (TaskTrail's logs of the card's agent runs, and the agent CLIs' own files for those runs). The card's story, plan and timeline always go. Each row says what it holds and, a moment later, its size. Settings → This project → *Deleting a card: … ticked* sets which start ticked.
- **Warnings:** the daemon checks each part as the dialog opens (rows show *checking…* until then). A part that would lose work starts unticked, with one line saying what: *5 files changed or new, not committed*, *3 commits are only here (not in develop, not on origin)*, *2 commits not pushed to origin/feature/x*. Ticking it turns the button into **Delete, including …** in the warning colour; **Enter** deletes it, after a backup.
- **Greyed rows** can't go, with the reason: another card works in that folder, TaskTrail didn't make it, it is your primary checkout, or (for the branch) it is still checked out in the folder you left unticked.
- **Enter never waits:** pressed before a part's check is back, the job checks it itself and keeps it if it holds unsaved work, saying so on its line.
- **The button says what will go:** *Delete the card only*, *Delete the card and its folder*, *Delete the card and everything it made*.
- **Before anything goes:** its open merges are cancelled, and its agents, dev server and Commit & log stop. The dialog says so, and says when VS Code has the folder open (close it first on Windows).
- **`origin` is never touched:** the dialog says when `origin/<branch>` exists, and the job's notes give the command to delete it yourself.
- **Linked repos:** each box covers the card's folder or branch in every repo of its group; **→** lists them with their own warnings.
- **The agent CLIs' files:** with the session history ticked, the CLIs' own copies of the card's runs go too, matched by their exact session ids: Claude Code's transcript (`~/.claude/projects/*/<id>.jsonl`) and its entries named after the session in `session-env`, `todos`, `file-history`, `shell-snapshots` and `sessions`; Codex's rollout file; opencode's session through `opencode session delete` when the installed opencode has it. With the worktree folder, the trust entry TaskTrail added for it in `~/.claude.json` goes, unless you set something there (allowed tools, MCP servers). Codex is trusted per run, so its config has nothing to remove.
- **Unticked session history** is kept in `projects\<id>\kept\<card>-<date>\` (**`o`** on the finished job opens it; `tasktrail context <card> --kept` reads it). Nothing deletes it by itself.
- **Backups:** a branch with work only here, or uncommitted changes, deleted with a card is kept for `delete.backup_days` (30) days in hidden local refs (`refs/tasktrail/deleted/…`, never pushed). **`u`** on the finished job in the Background jobs window brings the branch back (as `<branch>-restored` if the name is taken; kept changes become a `git stash` entry). `tasktrail deleted list | restore <card> [--as <branch>] | forget <card>` does the same from the shell.
- **The shared `node_modules` store is safe:** a worktree's `node_modules` is a link to the stored copy (or, with `deps.layout = files`, a folder of hard links or clones of it). TaskTrail removes that link before it removes the worktree, its remover never follows a link (junction or symlink), and it never deletes anything in the store folder.

**Background jobs.** The card leaves the board at once; the slow part runs as a background job that survives a daemon restart and can be retried step by step. A worktree folder is moved aside (`<folder>.deleting-<job>`) before it is removed, so git and a new card can use the name at once, and a half-removed folder is never left where git expects a worktree. A folder something still holds (on Windows: an open file, a terminal's current folder) is retried for 30 seconds, then the job fails with the program that holds it, where it can be found (*in use by Code.exe (pid 4312)*). A **`w`** on a new card that would reuse a folder or branch name still being removed waits for the job. Board events ("remove the worktree" / "remove the branch" when a card moves) and **`D`** (clean up a finished task) run as background jobs too, with the same rules as before, so a slow or failed removal shows in the window and can be retried.

**The Background jobs window.** **`y`** on the board opens it (**`y`** or **Esc** goes back); `tasktrail jobs` opens the same screen on its own, so it can sit in a terminal window or tab of its own, and **`w`** there opens it in a new window. Clicking the job text in the top bar opens it too. While a job runs the top bar says so (*⟳ deleting TT-12 · y*); a failed one stays there in the warning colour until you retry or dismiss it, and raises a notification when *problems* notifications are on. A finished job leaves only a board notice (*TT-12 deleted (1.2 GB freed)*, or what was kept).

- **Rows:** failed jobs first, then running, then finished, newest first in each. Failed and running jobs show their steps, one line for each box you ticked, with a progress bar on the folder being removed; a finished job is one line that ends with what was freed and anything that was kept. **Enter** opens or closes a job's steps and notes (such as the command that deletes `origin/<branch>`).
- **Keys:** the footer shows only the keys that work on the selected job: **`r`** retry from the failed step, **`s`** skip it (what it would have removed stays), **`o`** open the folder in question, **`u`** restore the deleted branch, **`d`** dismiss the job, **`D`** dismiss every finished job, **`w`** new window. **↑↓** move, **`/`** filters. There is no cancel: a delete stopped halfway would leave a half-removed folder.
- **Every project's jobs** show, each with its project's name.
- `tasktrail jobs --json` prints the list once; `tasktrail jobs retry <id>` and `tasktrail jobs dismiss <id>` act from scripts.

### Archiving finished cards

Cards pile up on the branch columns. Archiving takes them off the board without deleting anything: **archived cards are not read when TaskTrail opens**, so the board stays quick.

**Archive** with **`Ctrl+A`** on a branch column, then choose how:

- **Bulk archive:** type a number, up to the cards that can be archived. That many go from the bottom of the column, after a confirmation that lists them.
- **Choose cards:** **`↑ ↓`** move, **Enter** (or **Space**) picks and unpicks, **`*`** picks all, **`a`** archives the picked ones, **Esc** cancels.

A card can't be archived while it is still being worked on (it only *appears* in the branch column), has an unfinished merge, or has an agent, dev server or background job running. While picking, those are marked **⊘**; in bulk they aren't counted. With a filter on, only the cards shown are counted. A card shown in several branch columns leaves all of them. A worktree the card still has stays (**`D`** before archiving cleans it up), and cleaning up or deleting another card keeps a branch an archived card shares.

**The archive** opens with **`Ctrl+O`** on a branch column: that branch's archived cards, newest first, a page at a time.

| Key | Action |
|---|---|
| `↑ ↓` / `k j` | Move |
| `← →` / `PgUp PgDn` | Previous / next page |
| `/` | Search by card number or title, over all pages (**Enter** keeps it, **Esc** clears it) |
| `Tab` | This branch / all branches |
| `Enter` / `Space` | Select or deselect (kept across pages and searches); `*` the whole page |
| `u` | Unarchive the selected cards, or the one under the cursor |
| `Esc` | Back to the board |

An unarchived card comes back to the top of its column with its story, plan, sessions and timeline. Its task number is never given to another task while it is away. Usage figures and size estimates count only cards on the board.

### Shared worktrees

Several cards can work on one branch in one worktree, for example a feature split into smaller tasks.

- **Sharing:** in the branch dialog (**`w`**), the **Share a card's worktree** tab lists the cards that already have a worktree. Pick one, and the new card uses its branch and folder. **Tab** moves between the dialog's tabs.
- **Joining when you move a card:** a card that got a worktree of its own for its Planner, and was never worked in there, can still join another card's worktree. Moving it from To do or Planning to Work in Progress asks **Keep its own worktree** (the first row, so Enter keeps it) or **Join TT-…**. Joining removes its unused worktree, and its branch when TaskTrail made it, then the card works on the other card's branch. It's refused, with the reason, when its own branch has commits, its worktree has uncommitted changes, something still runs there, another card works there, or it has linked repos.
- **One agent at a time:** only one Worker, Reviewer or agent of your own works in a shared worktree at a time, across all boards. The others wait in the same queue as the agent limit, by priority and then first come, first served. The waiting card's tile shows its turn and why, for example **⏸ 2nd in line for its worktree · waits for TT-12's Worker**. The turn moves up as the cards before it start. An agent that is still starting (reading git first) counts as working there.
- **Cards in your main checkout** take turns the same way: when several cards work in the main checkout (you picked the branch that is checked out there), their agents work there one at a time too. The hand-over below doesn't apply there, since your own edits live in that folder.
- **Together instead:** **Settings → This project → Agents at once in one worktree** (`worktree_agents`) sets how many of these agents work in one folder at once: `1` (the default) one by one, `2` or more that many, `0` all at once. Raising it starts the waiting ones at once. The agent limit still counts each of them.
- **A group shares its agents.** Cards with the same parent in one worktree go further, while they run one by one. Their Planners take turns too, and each agent has one conversation for the whole group: TT-13's Worker goes on in the conversation TT-12's Worker had, the Reviewer in the Reviewer's, and so on. It gets the new card's own prompt, which says that the earlier card is over. The timeline says *goes on in a conversation of its group*. A card that comes back (after a review, or with **`c`**) resumes the same conversation, and its agent is told which card it is on again. A card gets a conversation of its own when its agent runs on another provider or model than the group's, or when you let several agents work in the worktree at once. The Planners' conversation stays apart: in a group, the Worker doesn't carry it on, whatever **Worker's first start** says, and the plan ends with a **Handover** section instead. Cards that share a worktree without a common parent take turns, but keep conversations of their own.
- **Making room:** an agent that has been idle for a minute, with nobody looking at it, is closed so the next one can start. **`c`** resumes it later.
- **Hand-over:** one by one, after another card's agent, the next one starts by itself once the worktree has no uncommitted changes. The card those changes belong to never waits behind it: its agent goes on with them first. The tile says **waits on TT-12's uncommitted changes: page.tsx** until then. Caches that tools leave behind (`*.tsbuildinfo`, `.eslintcache`, `__pycache__` and the like) don't count. What is left when a card reaches Ready to merge is committed by Commit & log, if the project has one.
- **Own commits:** every commit is tagged with the card whose agent made it, so each card keeps its own commit list. Agents are told which cards share the branch and to work only on their own task. The Reviewer reviews only the card's own commits, not the whole branch.
- **Cleaning up:** **`D`** keeps the worktree and branch until the last card sharing them is done.
- **Seeing who shares:** each of these cards has a strip across the top of its tile, such as `:+ WT-01 · checkout · 3 cards`. The number, its glyphs (one per digit) and the colour stay with the folder, also after you reopen the project. **`=`**, or a click on the strip, lists every card in the folder, also ones in other columns or hidden by the filter; **Enter** or a double-click opens one. Cards in your main checkout, merged cards and archived cards aren't counted.

### Shared dependencies

Ten worktrees of a Node project normally hold ten copies of nearly the same `node_modules`. With shared dependencies on, TaskTrail keeps each distinct set of dependencies once per project, in the shared dependencies folder (the store), and worktrees don't keep a `node_modules` of their own. A worktree's `node_modules` is a link to the stored copy: a junction on Windows, a symbolic link elsewhere. Node, TypeScript, ESLint, Next.js, Vite and Jest find their packages through it as after a normal install, and the packages live only in the store.

- **Off by default.** Turn it on per project: `tasktrail config set deps.shared true`.
- **Layout (`deps.layout`):** `link` (the default) makes each worktree's `node_modules` a link to its stored copy, so the worktree holds no dependency files. `files` gives each worktree a real `node_modules` folder whose files are hard links to (or, on disks that support it, copy-on-write clones of) the stored copy, as before. Projects with npm or Yarn workspaces always get `files`: their stored copy keeps links to the workspace packages of the worktree it was stored from, so only a copy of the files can point them at another worktree. A worktree that already has a folder of shared files moves onto the link at its next dependency check.
- **One copy per set of dependencies.** A copy is named by a fingerprint of the lockfile, the install-related fields of `package.json` (not its version or scripts), `.npmrc` / `.yarnrc` / `.yarnrc.yml`, `patches/`, the package manager's major version, Node's module version, the system, and any `deps.key_files`. Branches with different dependencies get different copies.
- **When:** a new worktree gets its `node_modules` as soon as TaskTrail makes it, before the Worker starts, so checks, lint and type checks always have it (this replaces the `install` command's run before the first dev server). Starting the dev server and running the checks first make a quick check, and a commit, checkout or merge that changes the lockfile gets the matching copy, or a fresh install. While the worktree's dev server or checks run, nothing changes under them: the card shows **⚠ dependencies changed: restart the dev server to use them**, and the next start does it.
- **The card** shows where the worktree's `node_modules` came from, for example **deps: linked, yarn1-3f9c…, 3 worktrees** (a link to the stored copy), **deps: shared, …** (the `files` layout) or **deps: own install (Yarn PnP)**, and the timeline says when it was linked, shared or installed and how long it took.
- **Settings → This project → Share dependencies:** while one of its rows is selected, the screen shows the drive of the project's worktrees, the store folder and why it is used, how files are shared on that disk, the Node projects found and the real disk use. When the store would be on another drive, it says so and offers a folder on the right drive: **`f`** uses it for this project, **`F`** for every project on that drive.
- **The first install** for a fingerprint runs in the worktree itself (the project's `install` command, else `npm ci`, `yarn install --frozen-lockfile` or `yarn install --immutable`), so its own scripts run where they expect. The result is then stored, by sharing its files, in seconds and with no extra disk. With the `link` layout the worktree's installed folder then goes, and its `node_modules` becomes a link to the new copy. If the link can't be made, the installed folder stays and the card says why.
- **The next worktree** with the same fingerprint gets a link to the stored copy (with `files`, the stored files) in seconds instead of an install, then runs the project's `prepare` and `postinstall` scripts (husky, `prisma generate`) as an install would (`deps.after_link`).
- **Only the missing packages are installed.** Each project's store keeps a package catalogue, `packages.json`, listing every package its stored copies hold: name, version, the tarball or integrity that identifies it, and where it sits in which copy. When a worktree's lockfile matches no stored copy, TaskTrail compares the lockfile with the catalogue. It links the packages the store already has into the new `node_modules`, then runs the install, which keeps them as they are and installs only what is missing. The result is stored as a new copy, and the reused files take no extra disk. The card's timeline says, for example, **linked 1080 stored packages; the package manager installed 13 more**.
  - Only packages whose place is certain are linked. With npm (lockfile v2 or v3) the lockfile gives every package's place. With Yarn classic, a package with one version in `yarn.lock` always goes to the top `node_modules`, and Yarn places packages with several versions itself.
  - Packages with install scripts or a `binding.gyp` are always installed, since they build files in their own folder.
  - If the install over the linked packages fails, TaskTrail removes them and installs everything, as before. `--fresh` always installs everything.
  - Workspaces, Yarn 2+, pnpm and Bun install as before.
  - Cleanup takes deleted copies out of the catalogue. `tasktrail deps packages [--list]` shows it, and `tasktrail deps install --dry-run` shows what a worktree would link and what it would install.
- **What lives where:** with the `link` layout, everything under `node_modules` is the stored copy's: what a tool writes there (`node_modules/.cache`, a generated `.prisma` client, a `postinstall` result) is written into the copy and seen by every worktree linked to it. Put the files that generate such output (for example `prisma/schema.prisma`) in `deps.key_files`, so a different schema gets a different copy. With the `files` layout, the package managers' own state files (`node_modules/.package-lock.json`, `.yarn-integrity`, …) and `deps.copy_paths` (default `.prisma`) are copied per worktree, and tool caches (`node_modules/.cache`, `.vite`) are skipped, so each worktree starts its own.
- **Deleting a worktree removes only the worktree, once its link is gone.** TaskTrail removes the `node_modules` link first, every time. Explorer and `rm -rf` also remove only the link. **`git worktree remove --force` does not:** it deletes the files inside the junction's target, which would empty the stored copy for every worktree. Worktrees TaskTrail didn't remove need the link taken away first: `tasktrail deps unlink <worktree>`, or with Worktrunk a `pre-remove` hook, `pre-remove.unlink-deps = "tasktrail deps unlink ."`. With the `files` layout each worktree holds its own names for the files, so any way of deleting it is safe.
- **Deleting a stored copy** takes the packages away from the worktrees linked to it: their next dependency check (the dev server start, the checks, `tasktrail deps ensure`) finds the link broken, removes it and installs again. Cleanup never deletes a copy a worktree links to. With the `files` layout a worktree keeps its files.
- **Same drive only.** A copy is stored by sharing the files of the first install, and hard links and clones only work within one drive (one mounted disk on Linux and macOS). TaskTrail finds the drive of each project's worktrees and only accepts a store folder on it. A folder on another drive, or on a network drive, FAT or exFAT, is refused with the reason and a folder to pick instead, and sharing stays off for that project until you set one. TaskTrail never falls back to another folder by itself.
- **Where the store is:** the project's own folder (`deps.store`), else the folder set for its drive (`deps.drive_dirs`, global), else the global `deps.store_dir`, which by default is `deps` in TaskTrail's data folder. On Windows the data folder is usually on `C:`, so for repos on `D:` set one folder for that drive: `tasktrail config set --global deps.drive_dirs '{"D:":"D:\\.tasktrail-deps"}'`.
- **Changing dependencies:** an install in a linked worktree would write straight into the stored copy, and a hard-linked file that a package manager rewrites in place would change in every worktree on the same copy. So with the `link` layout, and where files are hard links (NTFS, ext4), TaskTrail's built-in **shared dependencies** rule stops agents' `npm install`, `npm i`, `npm ci`, `npm uninstall`, `npm update`, bare `yarn`, `yarn add`, `yarn remove`, `yarn upgrade` and `yarn install` in that worktree, and tells them to use **`tasktrail deps run -- <command>`** instead (for example `tasktrail deps run -- yarn add zod`). That removes the worktree's link (or moves its folder aside; the stored copy keeps its files), runs the command, stores the result as a new copy for other worktrees, and links the worktree to it. With the `files` layout where files are clones (every Mac, Btrfs, XFS, Dev Drive), each file is independent and agents install as usual.
- **Edited shared files:** each stored copy keeps the size and time of every file. With the `link` layout an edit through a worktree is an edit of the copy, seen at once by every worktree linked to it; new worktrees still link to it, and it stays where the links point (it's never moved aside while a worktree links to it). `tasktrail deps ensure --fresh` gives one worktree its own clean install instead of the link. With the `files` layout, a copy whose files changed after it was stored (an edit through a worktree) is no longer handed to new worktrees whole, and the cards on it say **a shared dependency file was edited**; `tasktrail deps ensure --fresh` reinstalls that worktree. Its untouched packages stay in the catalogue, so the next worktree with that lockfile links them and installs only the edited packages. That install is stored under the copy's name, the edited copy moves aside as `<copy>-edited-<time>`, and the worktrees on it get the new copy at their next dependency check.
- **Subfolders and workspaces:** TaskTrail finds every folder with a `package.json` and a lockfile, up to `deps.scan_depth` (3) folders deep (or the folders in `deps.paths`), so `web/` and `server/` each get their own `node_modules` link and copy. An npm or Yarn workspace is one copy that keeps every `node_modules` folder by its place (`node_modules`, `packages/ui/node_modules`, …), and its links to the workspace packages point into each worktree, so a workspace always uses the `files` layout.
- **A store inside the project:** `tasktrail config set deps.store "{primary}/.tasktrail-deps"` keeps the copies with the repo. TaskTrail adds `/.tasktrail-deps/` to git's `info/exclude`, so git never sees it. Tools started in your main checkout that scan its folders (Tailwind's content globs, some test runners) could pick the stored packages up there.
- **pnpm, Bun and Yarn Plug'n'Play** already share files through their own stores: TaskTrail just installs once.
- **Setup providers:** with the `script` provider, a `node_modules` the script installed is taken over (stored if its fingerprint is new, without installing again). With Worktrunk, change its `post-start.install` hook to `tasktrail deps ensure .`. TaskTrail reads the hooks (`wt hook show`) when it makes a worktree: with that hook, or none that installs, the worktree gets its shared `node_modules` at once, before the agent starts. A hook that runs `yarn install`, `npm ci` and the like installs in the background on its own, so the card says to change it, and TaskTrail takes over what it installed when the dev server or checks start.
- **Merge worktrees** get a `node_modules` link too (`merge.link_node_modules`), so git hooks such as husky's lint find their tools: to the stored copy the task's worktree links to (or the task worktree's own folder), else to your main checkout's `node_modules`. A merge whose hook failed gets the link again, if it's missing, before **C** commits it. When no link can be made, the card says so, with the hook's output. TaskTrail removes the link before it removes the merge worktree, so nothing deletes through it.
- **Cleanup:** a copy is in use while a worktree's `node_modules` came from it. A copy nothing uses is deleted `deps.keep_days` (7) days after it was last used, except the `deps.keep_unused` (2) most recently used, so the destination branch's dependencies stay ready; `deps.max_gb` deletes the oldest unused copies first when the store is bigger. An edited copy nothing uses is kept `deps.keep_days` days too, for its untouched packages, but never as one of the most recently used, and `deps.max_gb` deletes edited copies first. Cleanup runs when the daemon starts, daily, and after git activity (at most every ten minutes); `tasktrail deps gc [--dry-run]` runs it now.
- **Changing the store folder:** existing copies stay where they are, and every worktree keeps working. New copies go to the new folder, the old folder still hands out its copies until the new one has the same set, and cleanup empties it and then removes it. On the same drive, **`M`** on the folder's row in Settings → All projects (or `tasktrail deps move`) moves the copies at once, by renaming them, so they stay shared; the worktrees linked to a moved copy get their link moved with it.
- **Moving the data folder** leaves `deps` where it is. Projects that use the default folder and are on another drive than the new data folder get the old `deps` folder as their own folder, and keep sharing as before; the notice names them.
- `tasktrail deps status` shows the store folder, whether it passes the drive check, and the stored copies. `tasktrail deps ensure [path] [--fresh]` gives a worktree its `node_modules` (a Worktrunk install hook can run `tasktrail deps ensure .`). `tasktrail deps unlink [path]` removes a worktree's `node_modules` links before something else deletes it (a Worktrunk `pre-remove` hook can run `tasktrail deps unlink .`).

### Merging

- **Moving a card onto a destination column** merges the task's branch into that branch locally. TaskTrail never pushes.
- **Shared branches:** merging a card that shares its branch asks how:
  - **Whole branch** (the default) merges the branch, and every card sharing it moves to the same column.
  - **This task's commits only:** TaskTrail cherry-picks the card's own commits onto a helper branch and merges that. If the commits build on another card's commits (they come after them and change the same files), the dialog names that card.
  - **This task's commits and the cards it builds on:** picks those cards' commits too, and they move with it.
  - The same choice comes up for a branch with commits from outside TaskTrail.
- **Conflicts:** **`R`** opens the built-in resolver. This includes conflicts while TaskTrail cherry-picks a card's commits; once they're resolved, it picks the rest and merges. Keys **1-4** keep a side, **v** chooses individual lines, **e** edits, **c** asks Claude, and **s** commits. A conflict whose two sides differ only in trailing spaces or line endings is not a real one: the resolver picks LEFT for it when it opens (marked *only spaces differ*, and you can change it), and it isn't sent to Claude. When every conflict is like that, **c** starts no Claude run. Alternatively, **E** opens the merge in your editor, **C** commits it and **X** cancels it.
- **Reopening:** moving a merged card back to Work in Progress recreates its worktree from the task branch.
- **Checking where a task is:** **`F`** fetches, then checks which branches contain each task. In a destination column, **`f`** shows what that branch has that the next stage doesn't yet.
- **Cleaning up:** **`D`** on a finished card removes its worktrees, local branches and port block.

### Cloning a task for another branch

**`Y`** first asks which column the clone goes to (the cursor starts on Planning). A column that makes or requires a branch opens the branch dialog; on any other the clone is made without one. A branch column can't be chosen.

Some projects keep a version of the code per client or per release, so a change done on one branch can't simply be merged or cherry-picked into another. **`Y`** clones the task to have it done again there, with the same workflow.

- **Any card can be cloned**, also one already merged into a branch column.
- **`Y`** opens the branch dialog titled *Clone … onto Planning*. Pick the **source branch** the clone's worktree starts from (for example the other client's branch), or one that exists under **Existing branch**. The original's own branch can't be used.
- **The branch name** keeps the original's task number, so commits on it are tagged with the same task. While the original's branch still exists, the source branch is added to make the name unique: `feature/tt-1-client-b` (then `-2`, `-3`). **Tab** goes to the environment, prefix and feature to change it.
- **The clone** is a new card on **Planning**, right away with its worktree, and with the original's title, story, prompt, models and priority. The original's plan is its first draft. Its tile shows `⧉ TT-1`, and both timelines note the clone.
- **The same workflow follows:** **`c`** runs its Planner, **`W`** approves the plan and starts the Worker, then Review, Ready to merge and a branch column to merge it.
- **Its agents redo the change** to fit that branch: TaskTrail doesn't copy the original's commits. Each agent is told how the original was done: its branch and source, `git log` and `git diff` of its changes (or its tagged commits once its branch is gone), its plan and its agent sessions.

### VivaOS integration

Projects that use VivaOS can connect their board to it. Set `adapter` to `vivaos` in the project settings. Claude Code must be set up with access to VivaOS: TaskTrail uses the same vivaos MCP server.

- **Through the bridge, without an AI run.** TaskTrail starts the vivaos server's own command (its entry in Claude Code's config: the folder's, the repo's `.mcp.json`, else the user's) and calls its tools itself: `vivaos_list_items` to search, `vivaos_get_item` to load a card, `vivaos_create_story`, `vivaos_update_item` for the status (then its fallback) and `vivaos_log_work`. One copy runs for all of TaskTrail's calls, and is started again once if it stopped. A card's story is its description, then its comments in order, each with its author and date, as written. When VivaOS answers that it can't be reached (the browser side isn't connected), the card says so as before. Whatever the bridge itself can't do (no entry, a server that isn't a local program, a tool or answer it doesn't know) goes through a small Claude run instead, as before; the daemon's log says why. **Settings → All projects → VivaOS through its bridge** (`integrations.vivaos_bridge`, on by default) turns it off, so every call goes through Claude.

- **`i`** searches VivaOS by code or title, then loads the chosen card onto To do. The **Project** row at the top (**↑** from the search text, then **←→**, or click its arrows) chooses the VivaOS project to search in: **All projects**, or one of the projects vivasync lists. The dialog remembers the choice while the board is open, and changing it runs the search again there. A code can exist in more than one project, so each result shows its project.
- **Every task has an id of its own.** A card keeps its VivaOS task's id (VivaOS's numeric id, unique across projects), and that id decides whether the card is already on the board, not the code alone. Its TaskTrail id is its code (`ST-0050`), or, when another project's card with the same code is already there, the code with a number added (`ST-0050-2`). The code it shows, names its branch with and tags commits with stays the VivaOS code. Local tasks get their own `TT-` numbers, never given out twice.
- **`T`** turns a local task into a VivaOS story.
- **`S`** on a destination column sets the status cards move to when work lands on that branch.
- **The card's status follows the task**, whatever its status in VivaOS was before (even a later one):
  - When the card goes to **Work in Progress** (approved, moved by hand, sent back by the Reviewer or reopened), its VivaOS task goes to **In progress**, spelled as in the project's workflow.
  - When the task's merge into its **source branch** (the branch its own branch was made from) is **pushed**, or TaskTrail finds its commits on that branch on origin, it goes to **ready for test**: the status the `S` rule of that branch gives (for example *Test ready-Dev*, with its fallback), or else the status after *In progress* in the project's workflow. A merge that is only local moves nothing yet.
  - Only cards loaded from or made in VivaOS move; local tasks don't. The card's history says what was set, or why it wasn't, and the board shows a notice.
- **`U`** logs time on the card's VivaOS task. TaskTrail adds up the time the card's agents spent working and suggests what isn't logged yet, rounded up to 5 minutes. Change the time or the note, then **Enter** logs it. The card view shows the agent time and how much is logged.

#### The worklog

- **Each time a card reaches Ready to merge**, its VivaOS worklog is set to the task's total: moved by the Reviewer or by you, with or without a test or review recorded, and with nothing to commit. TaskTrail writes it itself; Commit & log isn't needed.
- **One entry per task.** With an entry of yours on the card since the task started, that entry is edited; else one is made. With several, the newest is changed so that they add up to the total. Other people's entries are never touched.
- **Your own figure is never lowered.** An entry you typed or changed is raised when the task took longer, and left as it is when it has as much or more.
- **Back to Review or Work in Progress:** the entry is updated when the card comes to Ready to merge again. The time it lay there isn't counted.
- **VivaOS out of reach** (for example, the browser extension isn't connected): the card's history says so, and TaskTrail tries again by itself after 5, 15 and 30 minutes, then every hour, also after a restart.
- Clones and local tasks aren't logged. A task done with no agent counts from when it came to Work in Progress.

## Keyboard reference

Press **`?`** in TaskTrail for this list. Card keys act on the selected card, and work the same way on the board and in the card view (**Enter**). Your mouse works too: click to select, double-click to open, drag cards between columns, and use the wheel to scroll.

#### Getting around

| Key | Action |
|---|---|
| `← →` / `h l` | Previous / next column |
| `↑ ↓` / `k j` | Previous / next card (`g` / `G`: first / last) |
| `Enter` | Open the card |
| `/` | Filter by title or id. `in:<branch>` / `-in:<branch>` filter by branch. `Esc` clears. |
| `a` | Agent sessions of the open project |
| `y` | Background jobs: deletes and cleanups, their progress and failures (see [Deleting a card](#deleting-a-card)) |
| `P` | Projects: switch this window to another project |
| `s` | Settings: this project, all projects, linked groups, agent rules |
| `?` | Help |
| `q` | Quit (agents keep running) |

#### Tasks

| Key | Action |
|---|---|
| `n` | New task |
| `e` | Edit the card's title and story |
| `=` | List the tasks that share this card's worktree |
| `^` | Open the task this one is a part of, or list a task's own parts |
| `m`, then `← →` and `Enter` | Move the card to another column (or `m` then `1`-`9`) |
| `m`, then `↑ ↓` and `Space` | On the board: pick more cards of the same column to move with it (**`a`** picks them all, **`Esc`** cancels). They move together and keep their order; cards that can't go (no branch for Work in Progress, a branch for Planning) stay and are named, and one question covers agents that stop, merges and Planners |
| `Shift+← →` / `H L` | Move the card to the previous / next column |
| `Shift+↑ ↓` / `K J` | Reorder the card within its column |
| `d` | Delete the card, with boxes for its worktree folder, its branch and its session history (see [Deleting a card](#deleting-a-card)). **Space** or **1**–**3** tick, **Enter** deletes, **Esc** cancels |
| `D` | Clean up a finished task: worktrees, local branches, port block |
| `Ctrl+A` (branch column) | Archive finished cards (see [Archiving finished cards](#archiving-finished-cards)) |
| `Ctrl+O` (branch column) | Show the branch's archived cards |
| `Y` | Clone the task onto Planning, to do it again on another branch (see [Cloning a task](#cloning-a-task-for-another-branch)) |

#### Agents

| Key | Action |
|---|---|
| `p` | Prepare the card's prompt |
| `c` | Open the card's agent, or the Run agent panel |
| `@` | Give the card to one of your agents, or a column's cards (see [Giving a card to an agent](#giving-a-card-to-an-agent)); on a card with proposed changes, look at them |
| `O` | Switch the card's agent to another CLI (Claude, opencode, Codex) and carry its work over; again while it waits for the turn's end: switch now |
| `M` | Change the model and the effort of the card's agent |
| `!` | Change the card's priority: normal → high → low (waiting Workers start by priority, then first come) |
| `V` | Run the project's checks in the worktree |
| `U` | Log time on the VivaOS task (the agents' unlogged time is suggested) |
| `L` (card view) | Commit & log: the project's log action, run in the Worker |
| `z` (card view) | The task's size: S → M → L → XL. A size you set is yours: agents leave it alone |
| `g` (card view) | The task's review gate: the project's → enforce → warn (see [The Reviewer](#the-reviewer)) |
| `b` (card view) | The task's buffer in minutes (empty: from the size, see `worklog.buffer`) |
| `c`, then `H` | The card's agent sessions: **Enter** shows one's output, **`c`** goes back to it |
| `Ctrl+]` | Leave an agent's terminal |

#### Selecting and copying text (card view)

| Key | Action |
|---|---|
| drag | Select text (double-click a word, triple-click a line; past the edge it scrolls) |
| right-click, `y`, `Enter`, `Ctrl+C` | Copy the selection |
| `s` | Select with the keys: arrows move, **Shift+arrows** or `v` select, `w` / `b` by word, `0` / `$` line start and end, **Home** / **End** first and last row |
| `Ctrl+A` | Select the story (or the plan, with the cursor in it) |
| `Y` | Copy the story's or the plan's Markdown |
| `Esc` | Stop selecting |

What you copy is what was drawn: no left margin, wrapped lines joined, tables as cells. Copies go to the system clipboard and, over SSH, to your terminal (OSC 52). **Copy on select** in Settings → All projects copies when you let go of the mouse.

#### Branch and dev server

| Key | Action |
|---|---|
| `w` | The card's branch and worktree; makes a missing worktree again |
| `W` | Approve the plan: new branch, worktree and Worker, from the default source branch or last time's choices |
| `v` | Open the card's worktree in the editor. With TaskTrail for VS Code installed, the card shows **⌨ VS Code** while it is open |
| `r` / `x` | Run / stop the task's dev server. Starting it leaves the board in front; on a running server `r` shows its output (Esc comes back) |
| `o` | Open the task's dev server in the browser |
| `l` (card view) | Show the dev server's output, also after it stopped |

The dev server's output window is read-only: nothing you type or click reaches the server. It scrolls and selects like a terminal. The wheel, **↑↓**, **PgUp** / **PgDn** and **Home** scroll through the last 500 lines that went off the screen, and the text stays still while new output comes in; **End** goes back to the newest. Drag to select (double-click a word, triple-click a line), then **`y`**, **Ctrl+C** or a right-click copies; **Ctrl+A** selects everything. **Esc** clears the selection, then goes to the newest output, then leaves the window.

The dev server opens at `http://<subdomain>.<environment's domain>:<port>`, for example `http://invoice.finstylentdev.com:21970` on a `feature/stylent@…` branch. Set the project's **Subdomain** in Settings → This project; left empty, it is read from the project's own URL in its env files. The environment comes from the branch name, as with `wtk open`: its env file (`.env.local.<env>`) is loaded into the dev server, and the env files' ports and domain are set again on each `r`. When the hosts file lacks the host, `localhost` opens instead.
| `A` | Also open the branch in the linked group's other projects |

#### Merging

| Key | Action |
|---|---|
| `R` | Resolve an open merge's conflicts |
| `E` / `C` / `X` | Open the merge in the editor / commit it / cancel it |
| `F` | Fetch, then check which branches each task is in |
| `f` (destination column) | What this branch has that the next stage doesn't yet |

#### Columns and project

| Key | Action |
|---|---|
| `b` / `+` | Add a column: a branch (moving cards there merges them) or a regular one |
| `B` | Remove the selected column (only columns you added, and only when empty). On an agent's column it removes the agent too (only for this project when all projects have it), so cards go straight on to the next board |
| Ctrl+U (in a text box) | Clear what is before the cursor: all of it, to type a new value |
| `z` | Minimize or restore the selected column |
| `N` | Rename the project |
| `F5` | Reload the project |

#### VivaOS

| Key | Action |
|---|---|
| `i` | Import: search VivaOS and load a card onto To do |
| `T` | Make the local task a VivaOS story |
| `S` (destination column) | The status cards move to when work lands on this branch |

#### Run agent panel

| Key | Action |
|---|---|
| `Tab` / `↑ ↓` | Next / previous field |
| `← →` | Choose the provider, model, effort or template |
| `Ctrl+S` | Save the prompt |
| `Ctrl+R` / `Enter` | Save and run the agent |
| `Ctrl+T` / `Ctrl+E` | New template / edit the chosen template |
| `Ctrl+D` | Make the chosen template the default for the card's kind |
| `Esc` | Cancel |

## Command-line reference

| Command | Description |
|---|---|
| `tasktrail` | Open the board for the current repository. |
| `tasktrail init` | Make the current repository a TaskTrail project. |
| `tasktrail rename <name>` | Rename the project. Only its displayed name changes. |
| `tasktrail board list` | List the board's columns. |
| `tasktrail board add <branch> [--stage dev\|staging\|production\|other]` | Add a destination branch column. The stage is guessed from the name when left out. |
| `tasktrail board remove <branch>` | Remove an empty destination column. |
| `tasktrail board agent <board> <agent\|none> [--start arrival\|hand]` | The agent that takes the cards of a board with none of its own. |
| `tasktrail board set <column> [--name …] [--agent <name>\|default] [--branch not-needed\|made-here\|required] [--return always\|until-branched\|never] [--rules <file>\|--default-rules]` | A column's settings. |
| `tasktrail config show` | Print the project's and the global settings. |
| `tasktrail config set <key> <value> [--global]` | Change a setting (see [Configuration](#configuration)). |
| `tasktrail config group …` | Manage linked groups: `list`, `add`, `remove`, `mother`, `add-project`, `remove-project`, `link`, `unlink`, `ports`. |
| `tasktrail rules show` | Check the agent rules files and show each agent's rules. |
| `tasktrail rules path` | Show where the agent rules files are. |
| `tasktrail rules test [--role planner\|worker\|reviewer] <call>` | Check whether an agent may make a call, for example `git push origin main` or `write src/a.rs`. |
| `tasktrail team [<card>] [--project <id>]` | The agent directory for a card: each agent's board, job and rules, its allowed moves, and its sessions, plan and commits there. In an agent's session, its own card is the default. |
| `tasktrail channel [<card>] [--only plan\|review\|findings\|questions\|report] [--all] [--project <id>]` | What the card's agents handed to each other: the plan, the last review and the open findings, or one of them. `--all` shows every plan and review that was sent. In an agent's session, the card is its own. |
| `tasktrail context [<card>] [--role <agent>] [--session <n>] [--project <id>] [--kept]` | The card's session context files in order: what each session was asked, said and changed, without its tool calls. In an agent's session, its own card is the default. `--kept`: a deleted card's kept session history. |
| `tasktrail jobs [--json]` / `jobs retry <id>` / `jobs dismiss <id>` | The Background jobs screen on its own (for a window of its own); `--json` prints the list once; retry a failed job, or take one off the list. |
| `tasktrail deleted list` / `restore <card> [--as <branch>]` / `forget <card>` | Backups of work a delete removed: a branch with commits only here and uncommitted changes, kept `delete.backup_days` days. `restore` makes the branch again (kept changes become a stash entry). Takes `--project <id>` and `--json`. |
| `tasktrail agent done` | In an agent's session: the work is finished, move the card on when the turn ends (if the rules allow it). |
| `tasktrail agent tested --result passed\|failed\|blocked [--why <why>]` | In the Reviewer's session: how testing went, before it reviews the code. |
| `tasktrail agent send [--add]` | The Planner hands over its plan, or the Reviewer its review, on the card's channel. The text is read from standard input; `--add` sends the next part of a long one. |
| `tasktrail agent approve [--review <file>]` | In the Reviewer's session: the work is approved, move the card on to Ready to merge when the turn ends (see [what an approval needs](#the-reviewer)). |
| `tasktrail agent ask <agent> <question>` | In an agent's session: ask another of the card's agents (`planner`, `worker`, `reviewer`, or one you added, by its name) about its work, where your settings allow it (see [agents asking each other](#agents-asking-each-other)). Waits for the answer and prints it; `-` reads the question from standard input. |
| `tasktrail agent stay --reason <why>` | In an agent's session: keep the card here and wait for you. |
| `tasktrail agent send-back --to <board> [--findings <file>]` | In an agent's session: send the card back to a board the rules allow, with findings (`-` reads them from standard input). |
| `tasktrail agent size <s\|m\|l\|xl> [why]` | In an agent's session: rate the task's size, for the buffer of its logged time. |
| `tasktrail agent state <text>` | In an agent's session: record where it is (done, doing, next), when a large part of the work is finished. TaskTrail gives it back to the agent, with its own note of the agent's last steps, if it starts it again after a restart. |
| `tasktrail agents` | Show the folder of your agents' instruction files and which ones are in use. |
| `tasktrail deps status [path]` | Shared dependencies: the store folder, whether it passes the drive check, the Node projects found and the stored copies. |
| `tasktrail deps gc [path] [--dry-run]` | Delete stored copies nothing uses (after `deps.keep_days`, keeping the `deps.keep_unused` most recent); `--dry-run` only says what would go. |
| `tasktrail deps move` | After the store folder changed: move the old folder's copies into the new one when it's the same drive. |
| `tasktrail deps run -- <command>` | In a shared worktree: change dependencies (`yarn add zod`) without touching files other worktrees share; the result is stored for them. |
| `tasktrail deps ensure [path] [--fresh]` | Give a worktree its `node_modules`: a link to a stored copy, or an install that is then stored. `--fresh` reinstalls, as the worktree's own folder. |
| `tasktrail deps unlink [path]` | Remove a worktree's `node_modules` links, never what they point at, before something else deletes the worktree (a Worktrunk `pre-remove` hook). |
| `tasktrail deps install [path] [--dry-run]` | Install a worktree's dependencies, taking every package the store has: a stored copy with the same lockfile is shared whole; otherwise the stored packages are linked in and only the missing ones installed. `--dry-run` shows the plan. |
| `tasktrail deps packages [path] [--list]` | The store's package catalogue (`packages.json`): the packages the stored copies hold, and which can be linked into a new install. |
| `tasktrail dev url [<card>] [--json]` / `tasktrail dev start [<card>]` | In an agent's session (or with a card and `--project <id>`): where the task's app runs and whether its dev server is running; start it (not for the Planner). |
| `tasktrail -f <tasks> [-p <project>] [--json]` | Find tasks across every project (see [Command line for scripts and AI agents](#command-line-for-scripts-and-ai-agents)). |
| `tasktrail editor install [--vsix <file>]` | Install TaskTrail for VS Code into the editor from Settings → Editor (VS Code, Cursor or VSCodium). |
| `tasktrail codex-hooks` | Open Codex once with TaskTrail's hooks, to trust them with `/hooks`. |
| `tasktrail open <link>` | Open TaskTrail on a `tasktrail://` link: a card (`tasktrail://card/<project>/<id>`), an agent session or `tasktrail://jobs`. Notification clicks run it. |
| `tasktrail daemon status` | Show the daemon, its memory use, and what it is running now across every project, one line each with its state: open agent sessions (Planner, Worker, Reviewer, your own agents), Commit & log runs, dev servers, queued Workers, check runs, workspaces being made, merges, Resolve with Claude runs and Reviewers waiting for Commit & log. Finished work is left out. |
| `tasktrail daemon stop` | Stop the daemon and every session it runs. |
| `tasktrail --version` | Show the version and build (also `-v`, `-V` or `tasktrail version`). |

Run `tasktrail <command> --help` for each command's options.

## Configuration

Settings can be changed in the app (**`s`**) or from the command line. There are two levels:

In the app, **`/`** on any settings tab (or a click on **Search settings**) finds a setting by its name, everyday words (`node_modules`, `worker limit`) or its command-line key (`dev.when_file`), rarely used ones included, and also opens Linked groups, Agent links, Agent rules and Board events. Enter shows the setting without changing it; Esc goes back. The settings are listed under headings, `a` shows the rarely used ones, and the panel under the list says what the selected setting applies to. In a narrow window the tabs become `‹ tab ›`, and in a wide one the details sit beside the list. Each list comes back on the setting you left it on, and searching for, say, `worker move card` opens Agent rules on the Worker.

**Changing one:** Enter opens the setting with what it applies to and its value now; nothing is written until you press Enter again, and Esc leaves it as it was. Space flips an on/off setting at once. The row shows `Saving…`, then `✓ Saved`, or `✗ Not saved` with the reason under the list, and Enter there tries again with what you typed. Only that one setting is sent: changes made in other windows to other settings stay, and if another window changed the same one meanwhile, yours is refused and says what it is now. A new data folder is asked about twice, and the panel says while it waits for a restart.

- **Project settings** apply to one repository.
- **Global settings** (`--global`) apply to all projects.

Print the current settings with:

```powershell
tasktrail config show
```

### Common project settings

| Key | Default | Description |
|---|---|---|
| `branch_pattern` | `{prefix}/{env}@{feature}` | How task branches are named. |
| `env.file` | `.env.local.{env}` | The env file for an environment. |
| `env.fallback` | `.env.local` | Used when a branch has no environment, or its file is missing. |
| `env.names` | `[]` | More environments to pick for a task, besides the ones with an env file, e.g. `["staging","qa"]` (**Environments** in Settings → This project). One without an env file uses `env.fallback`. |
| `env.copy` | `[".env*"]` | Files copied from your main checkout into each worktree. |
| `setup.provider` | `builtin` | Worktree setup: `builtin`, `worktrunk`, `script` or `none`. |
| `setup.worktree_path` | `{primary}/../{repo}.{branch}` | Where worktrees are created. |
| `dev.command` | — | The dev server command. `{port}` is replaced, e.g. `"yarn dev -p {port}"`. |
| `install` | — | Run once in a new worktree, before the dev server. Example: `"yarn install"`. |
| `commit.tag` | `#{id}: ` | Prefix added to commit messages in a task's branch. |
| `commit.log_action` | — | What **`L`** runs, and what runs after a Worker turn that passes the checks, e.g. a `/commit-log` skill. |
| `commit.auto` | `true` | Run the log action by itself after the Worker (the Worker then doesn't commit). |
| `commit.model` | `sonnet` | The Claude model a skill action runs on, in its own session. |
| `checks.command` | — | Runs in the worktree when the Worker finishes, e.g. `"npm run lint && npx tsc --noEmit"`. |
| `checks.retries` | `2` | How many times in a row a failure goes back to the Worker (`0`: never). |
| `checks.inputs` | `[]` | Files git ignores that the checks depend on, as paths in the worktree. A pass counts only while they are the same. |
| `checks.reuse` | `true` | Don't run the checks again on exactly the code they passed on. |
| `worktree_agents` | `1` | How many agents of the cards working in one folder (a shared worktree, or the main checkout) run there at once: `1` one by one, `0` all at once (see [Shared worktrees](#shared-worktrees)). |
| `review_rounds` | `3` | How many times the Reviewer may send a card back to the Worker before the card waits for you (`0`: never). |
| `dev.test_hosts` | empty | Hosts the Reviewer's browser may open besides the task's own app, e.g. `login.example.com`, `localhost:8080` or `*.example.com`. |
| `review_gate` | `enforce` | What happens when an approval misses something: `enforce` refuses it, `warn` lets it through and says so on the timeline. |
| `default_source` | — | The branch a card's branch is made from when the Planner finishes, so the Worker can start without you. |
| `deps.shared` | `false` | Share one stored copy of each set of dependencies between the worktrees (see [Shared dependencies](#shared-dependencies)). |
| `deps.store` | — | This project's store folder (`{primary}`, `{repo}` replaced). Must be on the drive of its worktrees. |
| `deps.layout` | `link` | What a worktree's `node_modules` is: `link`, a link to the stored copy, or `files`, a real folder of hard links or clones of it. Workspaces always get `files` (see [Shared dependencies](#shared-dependencies)). |
| `deps.method` | `auto` | How files are shared when a copy is stored, and in worktrees with the `files` layout: `auto` (clone, then hard link, then copy), `clone`, `hardlink` or `copy`. |
| `deps.paths` | `[]` | Folders (in the repo) that hold Node projects; empty: found by scanning `deps.scan_depth` (3) folders deep. |
| `deps.key_files` | `[]` | Files whose content changes what ends up in `node_modules`, e.g. `["prisma/schema.prisma"]`. |
| `deps.copy_paths` | `[".prisma"]` | Folders in `node_modules` copied per worktree instead of shared. |
| `deps.keep_days` / `deps.keep_unused` | `7` / `2` | Unused stored copies are deleted after this many days, except this many of the most recently used. |
| `deps.max_gb` | — | Delete the oldest unused copies first when the store is bigger than this. |
| `deps.after_link` | `lifecycle` | After a stored copy is put in a worktree: `lifecycle` (`prepare` and `postinstall`), `none`, or a command. |
| `delete.worktree` / `.branch` / `.sessions` | `true` | Which boxes of the delete dialog start ticked. A part with a warning still starts unticked. |
| `adapter` | `none` | `none` for local tasks only, or `vivaos`. |
| `worklog.buffer` | S 10% (5–30 m), M 20% (10–60 m), L 30% (15–120 m), XL 40% (20–180 m) | The buffer added to a task's time by its size: a share of the span, at least and at most so many minutes. Example: `{"m":{"share":25,"min":10,"max":60}}`. |

### Common global settings

| Key | Default | Description |
|---|---|---|
| `provider` | `claude` | The default agent provider: `claude`, `opencode` or `codex`. |
| `models.planner` / `models.worker` / `models.reviewer` | `opus` / `sonnet` / `sonnet` | Claude's models for each role. |
| `opencode.planner` / `.worker` / `.reviewer` | empty | opencode's models (`provider/model`). Empty uses its default. |
| `codex.planner` / `.worker` / `.reviewer` | empty | Codex's models. Empty uses its default. |
| `editor` | `code -n {path}` | The command that opens a worktree. `tasktrail editor install` puts TaskTrail for VS Code into it. |
| `copy_on_select` | `false` | Copy the task view's text when you let go of the mouse. |
| `ports.base` / `ports.span` | `20000` / `10000` | The port range shared out between tasks. |
| `notifications.needs_you` / `.finished` / `.problems` | `true` | Which Windows notifications to show. `.problems` includes a failed background job. |
| `delete.backup_days` | `30` | How long a backup of work a delete removed is kept; `0` keeps none. |
| `deps.store_dir` | `<data folder>/deps` | The shared dependencies folder for all projects. Refused while a project that would use it is on another drive. |
| `deps.drive_dirs` | `{}` | A store folder per drive, e.g. `{"D:":"D:\\.tasktrail-deps"}`, for the projects on that drive without a folder of their own. |
| `agents.codex_sandbox` | `false` | Codex agents also run in Codex's `workspace-write` sandbox. They can't commit in it. |
| `agents.browser_turns` | `together` | Reviewers testing in Claude in Chrome: `together`, `same_domain` (one waits while another tests on the same domain) or `one_by_one`. |
| `capabilities.reviewer.test_browser` | `default` | The browser the Reviewer tests in: `default` (Claude in Chrome, else Playwright), `chrome` or `playwright`; also per project. |
| `capabilities.<role>.browser` / `.skills` | `default` | `on` or `off` for `planner`, `worker` or `reviewer`; also per project. See [What each agent starts with](#what-each-agent-starts-with). |
| `capabilities.<role>.mcp` / `.effort` | empty | The MCP servers it gets (names, `none` or `all`), and the model's effort; also per project. |
| `agents.max_workers` | `3` | Planners, Workers, Reviewers and agents of your own that run at once, across all projects. More wait in a queue by card priority, then first come. `0` means no limit. |
| `agents.resume_after_restart` | `true` | Start the agents that were running when the daemon stopped again when it starts. |
| `agents.worker_start` | `always` | The Worker's first start: `always` carries on the Planner's conversation on the Worker's model (same provider only), `never` starts one of its own, `adaptive` decides per task. `agents.worker_continues_planner` is saved with it for older versions, and is read when this is missing. |
| `agents.continue_below` | `100000` | For `adaptive`: the largest Planner context, in tokens, that the Worker carries on. A provisional value. |
| `ask.links` | `[]` | Which agent may ask which, your own agents too, e.g. `["worker > reviewer", "Security > worker"]`. The on/off switches of older versions are turned into links. |
| `ask.per_run` | `3` | Questions an agent may ask in one session (one round of its work). `0` means no limit. |
| `agents.at_limit` | `ask` | What happens when an agent's CLI hits its usage limit: `ask` (the banner, and **`O`** switches it), `switch` (to another CLI by itself, and you're told) or `wait` (for the reset). |
| `agents.back_after_reset` | `false` | After the reset, agents switched away at a usage limit go back to their CLI by themselves, between turns. Off: TaskTrail offers it. |
| `agents.open_on_start` | `false` | Starting an agent with **`c`** or **`W`** opens its terminal in that window. Off: the board stays in front, and **Enter** or **`a`** opens the agent. |

Examples:

```powershell
tasktrail config set dev.command "yarn dev -p {port}"
tasktrail config set install "yarn install"
tasktrail config set provider opencode --global
tasktrail config set opencode.worker openai/gpt-5 --global
tasktrail config set agents.max_workers 2 --global
```

Values are text, or JSON for other types (`true`, `["a","b"]`, `null` to clear).

## Files and data

By default, all of TaskTrail's data is kept next to the programs, in `%LOCALAPPDATA%\Programs\tasktrail\data\`. To keep it somewhere else, for example on another drive, press **`s`**, open **All projects** and change **Data folder** to a full path such as `D:\tasktrail-data`. The current folder is shown there. The data is copied to the new folder when the daemon restarts (close every TaskTrail window, or run `tasktrail daemon stop`). The old folder is left as it was, so you can delete it yourself once the new one works. Agents then read plans and write their sessions in the new folder. Clear the field to go back to the default. The file that remembers your choice, `data-folder.json`, stays next to the programs.

The folder holds:

| Path | Contents |
|---|---|
| `config.json` | Global settings, prompt templates and the list of projects. |
| `rules.toml` | The agents' jobs and rules for all projects (each project can have its own in `projects\<id>\`). |
| `agents\` | Your instructions for each agent: `planner.md`, `worker.md`, `reviewer.md`, `<name>.md`. |
| `projects\<id>\` | Each project's columns, settings and cards. `.trash\` holds deleted cards' folders until their job removes them; `archive\` archived cards' folders and `index.json`; `kept\` the session history of deleted cards you chose to keep; `deleted.json` the backups of deleted branches. |
| `jobs.json` | The background jobs: finished ones for 7 days (the last 100), failed ones until you dismiss them. |
| `projects\<id>\cards\<card>\` | A card's details, `story.md`, `channel.jsonl` (the plans and reviews its agents sent), each agent's last progress notes (`worker.state.md`, its own, and `worker.auto-state.md`, TaskTrail's), the last check failure's short report (`checks-failure.md`) and timeline. `sessions\` holds each agent session's output as text (`<n>.log`) and its context without tool calls (`<n>.context.md`). While a session runs, its raw terminal output is kept in `<n>.raw`; once the session has ended and its `<n>.log` is written, the raw file is deleted (one that couldn't be deleted then goes at the next start). The CLI's own transcript keeps the whole conversation. |
| `daemon\` | The daemon's process id, session files and log (`daemon.log`; when it is over 5 MB as the daemon starts, it becomes `daemon.log.1`, replacing the older one). |

Updating TaskTrail keeps this folder. `tasktrail uninstall` asks before deleting it, and removes TaskTrail's git hooks from your repos. In your repositories, TaskTrail creates only the branches and worktrees for tasks, plus a `prepare-commit-msg` git hook that adds the task id to commit messages (see `commit.tag`) and a `pre-push` hook that stops agents from pushing. It doesn't add tracked files.

## Troubleshooting

| Problem | Solution |
|---|---|
| `tasktrail` is not recognized | Open a new terminal after installing, so the updated `PATH` takes effect. |
| *"protocol N not supported … restart the daemon"* | A daemon from an older version is still running. Run `tasktrail daemon stop`, then open TaskTrail again. |
| A provider shows ✗ in the Run agent panel | Its CLI isn't installed or didn't answer `--version`. Install it, check that it runs in a terminal, then open the panel again. |
| An agent fails to sign in | Sign in to that CLI once in a normal terminal (for example run `claude` or `opencode`). TaskTrail uses the same account. |
| Codex doesn't report its status, or is stopped right after it starts | Run `tasktrail codex-hooks` and trust TaskTrail's hooks with `/hooks`. |
| An agent won't start: *"the agent rules need fixing first"* | Fix the rule it names under **`s`** → **Agent rules**, or in the file `tasktrail rules path` shows. |
| An agent keeps being stopped by a rule | Its card's timeline lists each stopped call. Change the rule, or tell the agent another way to do the job. |
| A card won't go back to Planning | By default a task with its branch can't go back to Planning or To do. The column's **Come back** setting (`,`) changes that. |
| *"isn't a model name"* | Model names contain no spaces, for example `opus` or `openai/gpt-5`. Clear the Model field to use the default. |
| Bangla (or Hindi, Thai, Arabic…) letters look broken: vowel signs on dotted circles, letters not joined | The terminal draws these letters, not TaskTrail. Use an up-to-date [Windows Terminal](https://aka.ms/terminal) rather than the old console window (conhost), which can't join them at all, and leave its **Text measurement** setting on *Grapheme clusters*. Windows Terminal takes the letters from a font that has them (Nirmala UI comes with Windows). TaskTrail measures such text by letter and puts everything after it back in its own column, so borders and columns stay lined up even when the terminal draws a letter wider or narrower than expected. |
| The installer can't replace a file | Close TaskTrail and any running agents, then run the installer again. |
| Something else | Check the daemon's log in `data\daemon\`, and see `tasktrail daemon status`. |

## Development

TaskTrail is a Rust workspace:

| Crate | Purpose |
|---|---|
| `core` | Projects, boards, cards, settings and storage |
| `proto` | The protocol between the daemon and its front ends |
| `client` | Front-end logic shared by user interfaces (no terminal code) |
| `daemon` | `tasktraild`: sessions, agents, worktrees and merges; the only writer of data |
| `tui` | `tasktrail`: the terminal interface (Ratatui) and the command line |
| `setup` | Worktree setup: env files, ports and links |
| `resolver` | The merge conflict resolver |
| `adapters/vivaos` | The optional VivaOS integration |

Build and test:

```powershell
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets
```

The end-to-end tests in `tui/tests` start their own daemon, with separate data and fake agent CLIs, so they don't touch your installation. Run `cargo build --workspace` before them so the daemon binary they use is current.

To try a development build without installing it, run `target\debug\tasktrail.exe`. Development builds report Cargo.toml's version as `0.1.0 (dev build)`. Only the installer sets the version number from git.

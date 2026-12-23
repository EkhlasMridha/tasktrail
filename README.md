# TaskTrail

**A Kanban board in your terminal for git projects.** Each task gets its own branch, and an AI coding agent plans it, builds it and reviews it while you watch the board.

![The TaskTrail board](docs/images/board.png)

## What it does

- **See all your work at a glance.** Tasks are cards that move left to right: To do, Planning, Work in Progress, Review, Ready to merge, and then the branch they are merged into.
- **Every task works on its own.** Each task gets its own branch and its own folder (a git *worktree*), so tasks never get in each other's way. Each one can even run its own dev server on its own port.
- **AI agents do the steps.** A *Planner* writes a plan, a *Worker* writes the code, and a *Reviewer* checks it. You can use Claude Code, opencode or Codex, and you can watch and talk to the agent in a terminal inside the board.
- **You stay in control.** You approve every plan, and you decide when something is merged. TaskTrail never pushes anything.
- **It keeps going when you close it.** Agents run in a background service, so you can close the board and come back later.

## What you need

- Windows 10/11 or Linux
- [Git](https://git-scm.com/)
- One AI tool, installed and signed in: [Claude Code](https://docs.anthropic.com/en/docs/claude-code), [opencode](https://opencode.ai) or [Codex](https://github.com/openai/codex)
- A modern terminal ([Windows Terminal](https://aka.ms/terminal) is a good choice)

## Install

### Windows

Open PowerShell and run:

```powershell
git clone https://github.com/EkhlasMridha/tasktrail.git
cd tasktrail
.\install.cmd
```

The first install takes a few minutes, because TaskTrail is built on your computer. The installer sets up everything it needs for that. When it finishes, **open a new terminal** and check it:

```powershell
tasktrail --version
```

### Linux

```bash
git clone https://github.com/EkhlasMridha/tasktrail.git
cd tasktrail
./install.sh
```

Then open a new terminal and run `tasktrail --version`.

### Update or remove

- **Update:** run `git pull`, then the installer again. Your projects and settings are kept.
- **Version:** the installer numbers each build `major.minor.<commits since the last bump>`. Run it with `minor` or `major` (`.\install.cmd minor`, `./install.sh major`) to start a new version: it commits and tags the bump here and never pushes. See [Version numbers](docs/reference.md#version-numbers).
- **Remove:** run `tasktrail uninstall` (or `.\install.cmd -Uninstall`, `./install.sh --uninstall`, which run it). It lists what it found and asks before deleting your data. See [Removing TaskTrail](#removing-tasktrail).

## Your first task

This example uses a web shop. Use any git project you like.

**1. Set up the project (once).**

```powershell
cd C:\code\shop-app
tasktrail init
tasktrail
```

**2. Add a task.** Press **`n`**, type a title, and press **Enter**. The story (what to build and why) is optional, but the more you say, the better the plan.

![New task](docs/images/new-task.png)

**3. Plan it.** Press **`c`**. The Planner reads your code and writes a plan. Talk to it if you want something changed. When it is finished, the card says **plan ready**.

**4. Approve the plan.** Press **`W`**. The first time, TaskTrail asks which branch the work should start from. Pick one and press **Enter**. It then creates the task's branch and folder, and the Worker starts coding.

![Choosing where the task works](docs/images/branch.png)

**5. Watch it work.** The card shows what the agent is doing right now. Press **Enter** on a card to see its story, plan and status. Press **`c`** to open the agent's terminal, and **Ctrl+]** to go back to the board.

![A task in progress](docs/images/task.png)

**6. Review.** When the Worker is done and your checks pass, the card moves to **Review** and the Reviewer tests and reviews the work. For apps with a dev server, Reviewers take turns in your browser. If one finds problems, the task goes back to the Worker. If the Reviewer is happy, the card moves to **Ready to merge**.

**7. Merge.** Add a column for the branch you merge into (once), then move the card there:

```powershell
tasktrail board add develop
```

Press **`m`**, choose the `develop` column and press **Enter**. The task is merged into `develop` on your computer, and its folder is removed (the branch stays). Nothing is pushed.

## The columns

```
To do ──► Planning ──► Work in Progress ──► Review ──► Ready to merge ──► your branches
 you        Planner         Worker           Reviewer     you decide
```

| Column | What happens there |
|---|---|
| **To do** | Your list. Nothing runs here. |
| **Planning** | The Planner writes a plan. You approve it with **`W`**. |
| **Work in Progress** | The Worker writes the code in the task's own folder. |
| **Review** | The Reviewer checks the work, or sends it back. |
| **Ready to merge** | Approved work, waiting for you. |
| **A branch column** | Moving a card here merges it into that branch. |

You can always move a card yourself with **`m`**. Each agent works only on its own column, and it stops if you move the card away.

## Keys you need

Press **`?`** inside TaskTrail for the full list. The bar at the bottom always shows the keys that make sense where you are.

| Key | What it does |
|---|---|
| `n` | New task |
| `c` | Run the agent for this task (plan it, or open the running agent) |
| `W` | Approve the plan and start the work |
| `m` | Move the task to another column (then `Space` picks more cards of the same column to move with it) |
| `Enter` | Open the task |
| `Ctrl+]` | Leave an agent's terminal and go back |
| `/` | Filter tasks |
| `Ctrl+P` | Plan the next few To do tasks at once |
| `s` | Settings |
| `z` / `b` (in a task) | The task's size / its time buffer |
| `s` (in a task), or drag | Select text; `y` or right-click copies |
| `?` / `q` | Help / quit (agents keep running) |

The mouse works too: click to select, double-click to open, and drag cards between columns.

To find a task in any project, run `tasktrail -f TK-0084,TT-3`: it shows each one's project, board and branch. With [TaskTrail for VS Code](editors/vscode/README.md) installed (the installer adds it when Node is there), the editor's status bar shows the task of the worktree you have open.

## Commands

`tasktrail` on its own opens the board for the git project you are in. Everything else is a command after it. Run `tasktrail --help`, or `tasktrail <command> --help` (for example `tasktrail task move --help`), to see the same list in your terminal.

### The project and the board

| Command | What it does |
|---|---|
| `tasktrail` | Open the board for the current git project. |
| `tasktrail init` | Make the current git repository a TaskTrail project. |
| `tasktrail rename <name>` | Change the project's shown name (its id stays the same). |
| `tasktrail board list` | List the board's columns. |
| `tasktrail board add <branch> [--stage dev\|staging\|production\|other]` | Add a column for a branch you merge into. The stage sets the order of the columns; left out, it is guessed from the branch name. |
| `tasktrail board remove <branch>` | Remove a branch column. It must be empty. |
| `tasktrail -f <tasks> [-p <project>] [--json]` | Find tasks in every project: each one's project, column, branch and the branches it was merged into. Separate tasks with commas (`-f TK-0084,TT-3`); a bare number is a TaskTrail task (`-f 84` finds `TT-84`). `-p` keeps the search to some projects. In a terminal you get a table, and **Enter** opens the card. Exits 3 when a task isn't found, 2 for an unknown project. |
| `tasktrail open <link>` | Open TaskTrail on a `tasktrail://` link: a card (`tasktrail://card/<project>/<id>`), an agent session, or `tasktrail://jobs`. Notification clicks run this. |
| `tasktrail version` | Show the version and build (the same as `--version`, `-V` or `-v`). |

```powershell
tasktrail init
tasktrail board add develop
tasktrail board add main --stage production
tasktrail -f TK-0084,TT-3 -p shop-app
```

### Tasks (for scripts and AI agents)

`tasktrail task` does what the board does, with no window, so a script or an AI agent can add tasks, move them, approve plans and run checks. (`tasks` and `card` work in its place.)

- **Which project:** run it in the project's folder, or add `--project <id|name|path>`, or set `TASKTRAIL_PROJECT`.
- **Naming things:** a task is its id (`TT-4`) or just its number (`4`). A column is its name or id (`review`, `wip`) or, for a branch column, the branch (`develop`).
- **No questions:** if a step needs a decision, the command says what to add (`--yes`, `--merge whole`) and stops.
- **Output:** add `--json` for output a program can read. Errors go to stderr with exit code 1, and `wait` exits 2 on a timeout.

| Command | What it does |
|---|---|
| `task list [--board <board>]` | Every task, column by column, or only one column. Also `task ls`. |
| `task show <task>` | Everything about a task: column, story, plan, branch, agents, checks, merges and history. |
| `task add <title> [--story <text> \| --story-file <file>] [--plan] [--id <number>]` | Add a task to To do. `--story-file -` reads the story from standard input. `--plan` also starts its Planner. `--id` gives it your own number (`45` becomes `TT-45`). |
| `task import <codes> [--vivaos-project <name>]` | Bring VivaOS cards onto To do by their codes (`TK-0084,TK-0091`). Each one says imported, already on the board, or not found. Exits 3 when some were not found. |
| `task find <tasks>` | The same as `tasktrail -f`, always as text. `--project` keeps the search to those projects. |
| `task edit <task> [--title <text>] [--story <text> \| --story-file <file>]` | Change the title or the story. |
| `task plan <task> [--from <branch>] [--branch <name>] [--prefix <prefix>] [--existing <branch>]` | Start the Planner. A task with no branch gets its branch and folder first: from `--from`, else the project's default source branch, else the one used last time, else the checked-out branch. `--branch` names the new branch, `--prefix` changes its prefix (for example `fix`), `--existing` uses a branch that is already there (not with `--branch` or `--prefix`). |
| `task approve <task> [--from <branch>] [--branch <name>] [--prefix <prefix>] [--existing <branch>]` | Approve the plan: the task goes to Work in Progress and the Worker starts. A task planned without a branch gets one now, with the same options as `plan`. |
| `task agent <task> planner\|worker\|reviewer` | Start or resume one of the task's agents (like **`c`** on the board). |
| `task switch <task> claude\|opencode\|codex [--role <agent> \| --all] [--model <model>] [--now]` | Move one of the task's agents (the running one, else its next one) to another AI tool and carry its work over, like **`O`** on the board. `--all` switches every agent of the task. A running agent switches when its turn ends; `--now` switches at once. |
| `task move <task> <board> [--index <n>] [--merge whole\|own] [--with <task>] [--yes]` | Move a task to another column. Moving it into a branch column merges it into that branch on your computer (nothing is pushed). `--index` sets its place (0 is the top). `--merge` says whether to bring the whole branch or only the task's own commits, and `--with` adds other tasks' commits to `own`. `--yes` lets it stop an agent that is working. A task with no branch can't go to Work in Progress or Review: approve it first. |
| `task checks <task>` | Run the project's checks (tests, lint) in the task's folder and wait. Exits 1 if they fail. |
| `task dev <task> start\|stop` | Start or stop the task's dev server. |
| `task priority <task> low\|normal\|high` | How soon the task's Worker gets a free slot. |
| `task gate <task> enforce\|warn\|project` | How strictly the task's review is held; `project`: as the project's setting. |
| `task findings <task> [--accept F2]` | What the reviews found and what is still open; `--accept` takes a finding as it is. |
| `task target <task> <branch\|none>` | Set the branch the task is heading to, or clear it. |
| `task log <task> [<n>]` | Print an agent session's output: the latest, or session `n` as `task show` lists them. |
| `task wait <task> [--until <state>] [--timeout <seconds>]` | Wait until the task is `plan-ready`, `idle` (no agent working, the default), `waiting` (it needs you) or on a column (for example `review`). The timeout is 600 seconds unless you give one. |
| `task time <task>` | The task's time: start, end, span (waits taken out), size, buffer, total, logged and what is left to log. |
| `task logged <task> <minutes>` | Count minutes your time tracker already took, so they aren't logged again. The Commit & log skill runs it. |
| `task delete <task> --yes [--worktree] [--branch] [--sessions] [--all] [--force] [--wait]` | Delete a task, with the parts you name: its folder, its branch (which also removes the folder) and its session history. `--all` names every part; with none named, the project's delete settings apply. Work that would be lost (uncommitted changes, commits only here) is kept and the output says why, unless `--force`, which keeps a backup first (see `tasktrail deleted`). The rest runs as a background job; `--wait` waits for it and exits 1 if a step failed. |

A typical run, from adding a task to merging it:

```powershell
tasktrail task list                                  # every task, column by column
tasktrail task add "Export orders to CSV" --story "Add a Download button" --plan
tasktrail task wait 4 --until plan-ready             # wait for the Planner
tasktrail task show 4                                # read the plan
tasktrail task approve 4 --from develop              # branch + worktree, the Worker starts
tasktrail task wait 4 --until review                 # wait for the Worker
tasktrail task checks 4                              # run tests and lint
tasktrail task move 4 develop                        # merge into the develop column
```

Merge conflicts are solved in the app (open the card and press **`C`**). The command reports them and exits 1.

### Settings

| Command | What it does |
|---|---|
| `tasktrail config show` | Print this project's settings and the settings for all projects. |
| `tasktrail config set <key> <value> [--global]` | Change a setting. The key is the dotted name `config show` prints. The value is text, or JSON (`true`, `["a","b"]`, `null` to clear). `--global` changes the setting for all projects. |
| `tasktrail config group list` | List the linked groups: apps that call each other while you develop them. |
| `tasktrail config group add <group>` / `remove <group>` | Make or remove a group. |
| `tasktrail config group add-project <group> <project> [--path <folder>] [--remote <repo>] [--self-keys <KEY,KEY>] [--dev <command>] [--slot <n>]` | Put a project in a group: its checkout, its origin repo name, the env keys that hold its own URL, its dev command (the port is added) and its port slot. |
| `tasktrail config group remove-project <group> <project>` | Take a project out of a group. |
| `tasktrail config group mother <group> <project>` | Make a project the group's mother (it points at every other project's port). |
| `tasktrail config group link <group> <from> <to> <keys>` / `unlink <group> <from> <to>` | Set (or stop) the env keys in `from` that hold `to`'s URL. |
| `tasktrail config group ports <group> [--base <port>] [--blocks <n>] [--size <n>]` | Set the group's port layout. |
| `tasktrail config group import [--force]` | Copy the groups from vivasync's settings. |

```powershell
tasktrail config set dev.command "npm run dev -- --port {port}"
tasktrail config set deps.shared true --global
```

### Agents and their rules

| Command | What it does |
|---|---|
| `tasktrail agents` | Where your agents' instruction files are (`planner.md`, `worker.md`, …) and which ones are in use. |
| `tasktrail rules path` | Where the agent rules files are (for all projects, and for this project). |
| `tasktrail rules show` | Check the rules files and show each agent's rules. |
| `tasktrail rules test [--role <agent>] <call>` | Whether an agent may make a call, for example `git push origin main`, `write src/a.rs`, `read .env` or `tool WebFetch`. The role is `worker` unless you give one. |
| `tasktrail team [<task>] [--project <id>]` | The agents on a task: each one's column, job and rules, the moves it may make, and its sessions, plan and commits there. |
| `tasktrail channel [<task>] [--only plan\|review\|findings] [--all] [--project <id>]` | What the task's agents handed to each other: the plan, the last review and the open findings. |
| `tasktrail context [<task>] [--role <agent>] [--session <n>] [--project <id>] [--kept]` | What each of the task's agent sessions was asked, said and changed, in order, without its tool calls. `--kept` reads a deleted task's kept history. |
| `tasktrail usage [<task>] [--by role\|model\|round\|strategy] [--project <id>] [--json]` | The tokens the agents spent on a task, or on the whole project: new input, cache writes, cache reads and output, with model calls, context size and time. Claude only; other sessions show as not known. `--compare` sets finished tasks side by side by how their Worker first started. |
| `tasktrail codex-hooks` | Open Codex once with TaskTrail's hooks, so you can trust them with `/hooks`. Once is enough: after that, Codex agents on the board are checked against your rules. |

```powershell
tasktrail rules test --role worker git push origin main
tasktrail context 4 --role planner
```

### Run by the agents themselves

TaskTrail's agents run these inside their own session to tell TaskTrail what they did. In an agent's session, its own task is the default, so they need no task. You won't usually type them, but they are useful to know when you write your own agent instructions.

| Command | What it does |
|---|---|
| `tasktrail agent done` | The work is finished: the card moves on when the turn ends (if your rules allow it). |
| `tasktrail agent tested --result passed\|failed\|blocked` | The Reviewer tested the work, before it reviews the code. |
| `tasktrail agent send [--add]` | The Planner hands over its plan, or the Reviewer its review, on the card's channel. The text is read from standard input; `--add` sends the next part of a long one. |
| `tasktrail agent approve [--review <file>]` | The Reviewer approves the work: the card moves to Ready to merge when the turn ends. It needs a passed test phase on exactly this code. |
| `tasktrail agent stay --reason <why>` | The agent needs you: the card stays where it is and waits. |
| `tasktrail agent send-back --to <board> [--findings <file>]` | Send the card back to an earlier column your rules allow, with what needs doing (`-` reads it from standard input). |
| `tasktrail agent size s\|m\|l\|xl [<why>]` | Rate the task's size, for the buffer on its logged time. |
| `tasktrail agent state <text>` | Note where it is (done, doing, next). TaskTrail gives the note back if it has to start the agent again after a crash or restart. |
| `tasktrail dev url [<task>] [--project <id>] [--json]` | Where the task's app runs, and whether its dev server is running. |
| `tasktrail dev start [<task>] [--project <id>]` | Start the task's dev server, as **`r`** does on the board (not for the Planner). |

### Background jobs and deleted work

| Command | What it does |
|---|---|
| `tasktrail jobs` | Open the Background jobs screen (deletes and cleanups the service runs) in a window of its own. `--json` prints the list once instead. |
| `tasktrail jobs retry <id>` / `jobs dismiss <id>` | Run a failed job again, or take a job off the list. |
| `tasktrail deleted list` | Backups of work a delete removed: branches with commits only here, and uncommitted changes. They are kept 30 days (the `delete.backup_days` setting). |
| `tasktrail deleted restore <task> [--as <branch>]` | Make the branch again (as `<branch>-restored` if the name is taken). Kept changes come back as a stash entry. |
| `tasktrail deleted forget <task>` | Remove a backup now. |

`deleted` also takes `--project <id>` and `--json`.

### Shared dependencies

These are for projects that share one stored copy of their `node_modules` between task folders: each task folder's `node_modules` is a link to the stored copy in the shared dependencies folder (`deps.layout`, `link` by default). Turn it on with `tasktrail config set deps.shared true`.

| Command | What it does |
|---|---|
| `tasktrail deps status [<path>]` | The store folder, whether it passes the drive check, the Node projects found and the stored copies. |
| `tasktrail deps ensure [<path>] [--fresh]` | Give a task folder its `node_modules`: a link to a stored copy, or a fresh install that is then stored. `--fresh` installs again, as the folder's own. |
| `tasktrail deps unlink [<path>]` | Remove a task folder's `node_modules` links before something else deletes it. `git worktree remove --force` deletes through a junction, so a Worktrunk `pre-remove` hook should run `tasktrail deps unlink .`. |
| `tasktrail deps install [<path>] [--dry-run]` | Install a task folder's dependencies, taking every package the store already has and installing only the missing ones. `--dry-run` shows what it would link and install. |
| `tasktrail deps packages [<path>] [--list]` | The packages the stored copies hold (the store's `packages.json`). |
| `tasktrail deps run -- <command>` | Change dependencies in a shared folder (`tasktrail deps run -- yarn add zod`) without touching what other folders share. The result is stored for them. |
| `tasktrail deps gc [<path>] [--dry-run]` | Delete stored copies nothing uses (after `deps.keep_days`, keeping the `deps.keep_unused` most recent). `--dry-run` only says what would go. |
| `tasktrail deps move` | After you change the store folder: move the old copies into the new one, when it is on the same drive. |

### The background service and the editor

| Command | What it does |
|---|---|
| `tasktrail daemon status` | Whether the background service runs, its memory use, and what it is running now in every project: agent sessions, dev servers, queued Workers, checks, merges and more. |
| `tasktrail daemon stop` | Stop the background service and every agent session it runs. |
| `tasktrail editor install [--vsix <file>]` | Install [TaskTrail for VS Code](editors/vscode/README.md) into the editor chosen in Settings (VS Code, Cursor or VSCodium). `--vsix` installs another `.vsix` file. |

### Removing TaskTrail

| Command | What it does |
|---|---|
| `tasktrail uninstall` | Remove TaskTrail from this computer. It lists what it found, asks whether to remove all TaskTrail data too, and, if so, what to do with the task worktrees and branches it made. Nothing changes before your last answer. |
| `tasktrail uninstall --dry-run` | Only list what it would remove. |
| `tasktrail uninstall --yes [--delete-data] [--worktrees keep\|safe\|all]` | Ask nothing: the programs go and the data stays, unless you add `--delete-data`. `--worktrees` says what goes with the data (`keep` when you don't say). |

What goes in any case:

- the programs (`tasktrail`, `tasktraild` and the VS Code extension file) and their folder once it is empty;
- the folder on your PATH and the `tasktrail://` links (Windows), or the links in `~/.local/bin` and the desktop file (Linux);
- TaskTrail's git hooks in your repos (only hooks TaskTrail wrote: commit tagging and the agents' push stop);
- the TaskTrail extension in your editor.

The background service is stopped first, and agents that are working stop with it. Open TaskTrail windows close.

What goes when you say yes to the data:

- the data folder (also one you chose in Settings): projects, tasks, stories, plans, agent sessions and history, settings, logs, and merges in progress;
- the shared dependency stores, and `data-folder.json`;
- the task worktrees and branches TaskTrail made, as you choose: **safe** (the default) removes only those that lose nothing (no uncommitted changes, and the work is merged or pushed), **all** removes every one with its work and the backups of deleted work, **keep** leaves them. The ones that hold work are listed by name before you choose.

What always stays: your repos and your own work, worktrees and branches TaskTrail didn't make (a branch you picked loses only its worktree), `origin`, the port registry (Worktrunk uses it too), and the folders Claude Code and Codex were told to trust. Backups of deleted work stay unless you pick **all**: `git for-each-ref refs/tasktrail` lists them.

On Windows `tasktrail.exe` can't delete itself while it runs: a hidden PowerShell deletes it and the install folder once the command ends, and writes how it went to `%TEMP%\tasktrail-uninstall.log`. Open a new terminal afterwards. Agents can't run this command.

## Settings worth knowing

Press **`s`**. Settings are in tabs: **This project** and **All projects**. Rarely used ones are hidden until you press **`a`**.

| Setting | Why you might change it |
|---|---|
| **Default source branch** | The branch new tasks start from, so **`W`** needs no questions. |
| **Check command** | Runs before review, for example `npm test`. A failure goes back to the Worker. |
| **Dev command** | Starts the task's dev server (`r`), for example `npm run dev -- --port {port}`. |
| **Agent provider** | Claude Code, opencode or Codex, and which model each role uses. |
| **Approve plans automatically** | Skip your look at the plan (only if you trust the Planner). |
| **Data folder** | Where TaskTrail keeps its files. See below. |

### Keep the data on another drive

By default, TaskTrail keeps its data (tasks, plans, agent sessions) in a `data` folder next to the program. To move it, open **s → All projects → Data folder** and type a full path, for example `D:\tasktrail-data`. The data is copied when TaskTrail restarts (close every TaskTrail window, or run `tasktrail daemon stop`). The old folder is left as it was.

## If something goes wrong

| Problem | What to do |
|---|---|
| `tasktrail` is not recognized | Open a new terminal after installing. |
| "restart the daemon" message | Run `tasktrail daemon stop`, then open TaskTrail again. |
| An agent won't start or sign in | Open that AI tool once in a normal terminal and sign in. |
| A card won't go back to Planning | Once a task has its branch, it can only move between Work in Progress, Review, Ready to merge and the branch columns. |
| Anything else | Look at the log in the `data\daemon` folder and run `tasktrail daemon status`. |

## Learn more

- [Full reference](docs/reference.md): every key, setting and command, agent rules, shared worktrees, merging and VivaOS.
- Press **`?`** in TaskTrail for the key list.

## For developers

TaskTrail is written in Rust. To build and test it:

```powershell
cargo build --workspace
cargo test --workspace
```

The crates are `core`, `proto`, `client`, `daemon`, `tui`, `setup`, `resolver` and `adapters/vivaos`. The reference lists what each does.

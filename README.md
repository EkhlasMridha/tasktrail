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
- **Remove:** run `.\install.cmd -Uninstall` (Windows) or `./install.sh --uninstall` (Linux). It asks before deleting your data.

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

**6. Review.** When the Worker is done and your checks pass, the card moves to **Review** and the Reviewer looks at the work. If it finds problems, the task goes back to the Worker. If it is happy, the card moves to **Ready to merge**.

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
| `m` | Move the task to another column |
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

## Use it from scripts and AI agents

Everything on the board also works from the command line, with no window. An AI agent (or a script) can add tasks, move them, approve plans and run checks:

```powershell
tasktrail task list                                  # every task, board by board
tasktrail task add "Export orders to CSV" --story "Add a Download button" --plan
tasktrail task wait 4 --until plan-ready             # wait for the Planner
tasktrail task show 4                                # read the plan
tasktrail task approve 4 --from develop              # branch + worktree, the Worker starts
tasktrail task wait 4 --until review                 # wait for the Worker
tasktrail task checks 4                              # run tests and lint
tasktrail task move 4 develop                        # merge into the develop column
```

A task is its id (`TT-4`) or just its number (`4`). A board is its name or id (`review`, `wip`, `develop`). Nothing is ever asked: if a step needs a decision, the command says what to add (`--yes`, `--merge whole`) and stops. Add `--json` for output a program can read; errors go to stderr with exit code 1, and `wait` exits 2 on a timeout. Run `tasktrail --help` and `tasktrail task --help` for all commands.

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

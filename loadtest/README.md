# TaskTrail load test kit (PLAN-33)

This folder measures whether TaskTrail stays smooth at a size far beyond normal use:
a board of 10,000 cards, 10 agents at once, and queues of 50, 100 and 150 tasks. It
never spends tokens: a fake agent stands in for Claude. Nothing here ships in the
installer (`install.ps1` installs `tasktrail.exe` and `tasktraild.exe` only).

What is in it:

- `tasktrail-load` makes the mock board, runs a scenario, samples the processes every
  second, and writes a report with every pass mark marked PASS or FAIL.
- `tasktrail-fake-agent` plays Claude Code as TaskTrail sees it: it prints, fires the
  same hooks, edits and commits in the worktree, says `done` or `approve`, and can crash,
  hang or hit the usage limit on purpose. It can hold memory (300 MB by default in S2 and
  S4) so 10 of them weigh what 10 real Claude CLIs do.
- Two timing switches in TaskTrail itself, off unless their variable names a file:
  `TASKTRAIL_METRICS` in the daemon and `TASKTRAIL_FRAME_LOG` in the TUI.

Every run is isolated: its own data folder, pipe, Claude config folder and fixture git
repo, under `%LOCALAPPDATA%\TaskTrail-load` (Windows) or `~/.local/share/tasktrail-load`.
Your real boards, your running TaskTrail, your Claude settings and your repos are never
touched, and the run stops if something already answers on its pipe.

## The scenarios

| | What it does | Time on the PC |
|---|---|---|
| S0 | Baseline: 10 cards, `tasktrail bench`, the board idle | 10 min (3 runs) |
| S1 | The board at 10, 1,000, 2,500, 5,000 and 10,000 cards: cold and warm start, 200+ keys, a filter, opening cards, moving cards, adding 200 cards, idle, then idle while one Worker streams | about 25 min per size and run |
| S2 | 50 tasks approved at once, 10 at a time, on the 10,000-card board, while the kit types on the board and in a live agent window; then again with 5% crashes, hangs and usage limits | about 35 min per pass |
| S3 | 100 tasks one at a time: order, no task started twice, leaks from task 10 to task 100; then again with 20 cards marked high halfway | about 80 min per pass |
| S4 | Everything together: 50 tasks at 10 at once, 100 more waiting, the board in use the whole time | about 90 min |
| S5 | A restart in the middle of S2: a clean stop, then the daemon killed outright | about 15 min |
| S6 | Stress (optional): 20 then 50 at once, 300 tasks, 50 Planners, until it stops being smooth | up to 2 hours |

## Running it on your PC (Core i9, 16 GB)

You need Git, Rust (`rustup`, stable) and this repo, as for building TaskTrail.

1. **Get main and build** (PowerShell, in the repo folder):

   ```powershell
   git checkout main
   git pull
   cargo build --release --workspace
   ```

2. **Get the PC ready.** Plug the laptop in if it is one, set the power plan to Best
   performance, and close what you can (browsers, games, other builds). The kit notes in
   each report how busy the PC was before it started.

3. **Raise your own limit to 10** (pick 6; your real TaskTrail, not the test's): Settings →
   All projects → Workers at once → 10, or

   ```powershell
   tasktrail config set agents.max_workers 10 --global
   ```

   The shipped default stays at 3 for everyone else until S2 and S4 show what 10 agents
   do to 16 GB.

4. **Run everything overnight** with the script, which runs the scenarios one after another,
   shows each step in the window and writes the same lines to `run-pc-<date>.log` next to
   the results:

   ```powershell
   powershell -ExecutionPolicy Bypass -File loadtest\run-pc.ps1
   ```

   Or one at a time, for example:

   ```powershell
   target\release\tasktrail-load run s0
   target\release\tasktrail-load run s1 --idle-secs 120
   target\release\tasktrail-load run s1 --sizes 10000 --repeat 1
   target\release\tasktrail-load run s2 --repeat 1 --fail-rate 0.05
   target\release\tasktrail-load run s2 --repeat 1 --commit-log   # pick 5: Commit & log on
   target\release\tasktrail-load run s2 --repeat 1 --deps         # pick 4: node_modules (needs npm)
   target\release\tasktrail-load run s3 --repeat 1
   target\release\tasktrail-load run s4 --repeat 1
   target\release\tasktrail-load run s5 --repeat 1
   target\release\tasktrail-load run s6 --repeat 1        # optional, about 2 hours
   ```

   A run says what it is doing as it goes, one line per step with the time since it
   started: the world it makes, the board opening, the typing, each idle wait with the
   time left every minute, and the tasks every 30 seconds (`12 of 50 tasks ready to merge,
   10 agents running, 28 waiting`). At the end it prints the pass and fail counts, each
   FAIL, and where its `report.md` is. The board itself is never shown: the kit runs it in
   a hidden terminal of its own and types there, so your mouse and keyboard aren't used.
   Leave the PC alone while it runs.

   The progress lines go to stderr and the report paths to stdout, so
   `tasktrail-load run s0 2>$null` prints only the paths.

5. **Optional, Windows Defender**: the 10,000-card board is 30,000+ small files, which
   Defender scans when TaskTrail reads them. To see how much that costs, add
   `%LOCALAPPDATA%\TaskTrail-load` to Windows Security → Virus & threat protection →
   Exclusions, run `s1 --sizes 10000 --repeat 1` again, and remove the exclusion after.

6. **Send the results.** Everything is in `loadtest\results-local\` (one folder per run:
   `report.md`, `machine.json`, `summary.json` and the CSVs). Zip that folder and attach
   it in the tasktrail channel. I'll read the reports, keep the summaries in
   `loadtest\results\pc\` (pick 8) and compare them with the Linux runs. To keep them
   yourself instead:

   ```powershell
   target\release\tasktrail-load keep loadtest\results-local\<run folder> --to loadtest\results\pc
   ```

7. **Clean up.** Each run removes its own world when it ends (add `--keep` to look at one
   afterwards). A world left by a stopped run goes with
   `target\release\tasktrail-load clean <world folder>`; its folder is listed in the run's
   log.

## Reading a report

Each `report.md` lists every pass mark from PLAN-33 33.3.5 with the number, PASS or FAIL,
the spread over the repeats, and four small charts drawn as text. The marks are for your
PC; on any other machine the report says so and the numbers are only indicative.

`tasktrail-load compare <run> --against <earlier run>` puts two runs side by side and
flags every number more than 10% worse. The first PC run of each scenario becomes the
baseline that PLAN-34's fixes are judged against.

## The kit's own tests

```sh
cargo test -p tasktrail-loadtest                          # fast ones
cargo build --release --workspace
cargo test -p tasktrail-loadtest --release -- --ignored   # start TaskTrail (a few minutes)
```

## Linux and CI

The Linux job in `.github/workflows/loadtest.yml` runs S1 at 1,000 and 10,000 cards and
10 quick tasks one at a time on every push to main (pick 2), fails when the queue
breaks, and compares with the kept Linux results in `loadtest/results/linux/`. Linux
numbers are compared with earlier Linux runs only, never with the PC's marks.

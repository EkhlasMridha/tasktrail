# S2: 50 tasks, 10 at once

10000 cards · commit 4fd73be · 2026-12-20T0940 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 305 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**21 pass, 7 fail**, 14 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| All 50 tasks reach Ready to merge | yes | yes | PASS |  | 50 of 50 |
| No task started twice | yes | yes | PASS |  |  |
| Slots in use while tasks wait (average, of 10) | 9.99 | at least 9.50  | PASS |  | 233 seconds with tasks waiting |
| Hand-over: a slot frees → the next agent starts, p95 | 0.20 s | under 2.00 s | PASS |  | 83 hand-overs, median 0.13 s |
| Approval → worktree made, p95 (includes waiting behind the burst) | 3.32 s | under 5.00 s | PASS |  | median 2.83 s, 50 made |
| Total time ÷ the ideal (agent time and checks ÷ slots) | 1.13 × | under 1.10 × | FAIL |  | 296 s against an ideal of 262 s |
| Total time, first approval → last task ready | 296 s |  | recorded |  |  |
| Sending the 50 approvals | 0.00 s |  | recorded |  |  |
| Daemon memory growth per finished task (task 10 → last) | 0.74 MB | under 0.20 MB | FAIL |  |  |
| Daemon handles growth per finished task | -0.90 | under 1.00  | PASS |  |  |
| Daemon threads, task 10 → last | -33.0 |  | recorded |  |  |
| Daemon handles after the queue drains, change from the start | 0.00 % | under 5.00 % | PASS |  | 20 → 20 |
| Data folder growth per task | 111 KB |  | recorded |  |  |
| Worktrees on disk at the end | 7.95 MB |  | recorded |  |  |
| Session logs per agent hour | 5.82 MB | under 5.00 MB | FAIL |  |  |
| Hook: `tasktrail hook` start → done, p95 | 6.46 ms | under 100 ms | PASS |  | 599 hooks |
| Key → frame on the board while agents run, p95 | 22.1 ms | under 16.0 ms | FAIL |  | 860 keys |
| Key → frame on the board while agents run, max | 61.6 ms | under 50.0 ms | FAIL |  |  |
| Key → frame in a live agent window, p95 | 14.1 ms | under 16.0 ms | PASS |  | 276 keys |
| Board keys while the worktrees are made, p95 | 61.6 ms | under 16.0 ms | FAIL |  |  |
| In the TUI: handling a key, p95 | 0.16 ms |  | recorded |  |  |
| In the TUI: drawing a frame, p95 | 25.9 ms |  | recorded |  |  |
| Daemon memory, 10 agents running (max) | 141 MB | under 130 MB | FAIL |  |  |
| Daemon CPU while agents stream (average, % of one core) | 3.15 % | under 25.0 % | PASS |  |  |
| Daemon CPU, highest second (% of one core) | 38.0 % | under 100 % | PASS |  |  |
| TUI CPU, board open while agents stream (average) | 6.96 % | under 15.0 % | PASS |  |  |
| TUI memory (max) | 83.8 MB | under 100 MB | PASS |  |  |
| All agents' memory together (max) | 3028 MB |  | recorded |  |  |
| Free memory, lowest | 12.2 GB | at least 2.00 GB | PASS |  |  |
| Page file (swap) growth | 0.00 MB |  | recorded |  |  |
| Daemon loop events over 50 ms | 4.00 |  | recorded |  |  |
| Git processes started on the daemon's loop | 0.00 |  | recorded |  |  |
| Git processes per settled ref change, p95 | 2.00 | at most 4.00 | PASS |  | 59 ref changes, 1 destination(s) |
| Full branch check, start to end (longest) | 309 ms | under 1000 ms | PASS |  | 59 checks |
| Preparing an agent (off the loop), p95 | 219 ms | under 1000 ms | PASS |  | 50 prepared |
| Late verdicts applied | 0.00 |  | recorded |  |  |
| Tasks left waiting for the user with no cause in the run | 0.00 |  | recorded |  |  |
| Daemon memory after the queue drains, change from the start | 53.3 % |  | recorded |  | 93 → 142 MB |
| Daemon event loop: one event, p99 | 0.15 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 64.5 ms | under 100 ms | PASS |  |  |
| `card.json` write, p95 | 0.14 ms | under 5.00 ms | PASS |  | 1456 writes |
| `boards.json` write, p95 | 1.26 ms | under 20.0 ms | PASS |  | 150 writes |

## Over time

```
agents running         ██████████████████████████████████████████████████▇▇▆▅▄▃▃▂▂▂
daemon MB              ▆▆▆▆▆▆▆▆▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇██████████████████████████████
keys ms                █▃▂▃▃▃▇▄▃▃▄▃▃▃▃▂▃▃▆▃▅▃▂▆▅▄▃▅▄▂▃▃▄▃▇▃▄▃▅▄▅▆▄▄▂▃▂▅▇▄▄▄▄▄▄▄▁▃▂▃
queue length           ███████████▇▆▆▆▆▆▆▆▆▆▆▅▅▅▅▅▅▅▄▄▄▄▃▃▃▃▃▃▃▂▂▂▂▂▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁
```

## Notes

- Loop events over 50 ms: 4; the longest: Work 64 ms, Work 56 ms, Work 51 ms, Work 50 ms.
- Longest event on the daemon's loop: Work (64.5 ms).
- Fake agent profile `quick`, ballast 300 MB, failures 0% each; checks: a 5-second script; Commit & log off.

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 4fd73be. Before the run: CPU 0% busy, 16.2 GB of 16.9 GB free.

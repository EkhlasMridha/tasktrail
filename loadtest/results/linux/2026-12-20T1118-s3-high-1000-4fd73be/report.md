# S3-HIGH: 100 tasks one at a time, 20 marked high halfway

1000 cards · commit 4fd73be · 2026-12-20T1118 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 1967 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**24 pass, 4 fail**, 11 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| All 100 tasks reach Ready to merge | yes | yes | PASS |  | 100 of 100 |
| No task started twice | yes | yes | PASS |  |  |
| Slots in use while tasks wait (average, of 1) | 1.00 | at least 0.95  | PASS |  | 1936 seconds with tasks waiting |
| Hand-over: a slot frees → the next agent starts, p95 | 0.18 s | under 2.00 s | PASS |  | 198 hand-overs, median 0.13 s |
| Approval → worktree made, p95 (includes waiting behind the burst) | 5.66 s | under 5.00 s | FAIL |  | median 4.78 s, 100 made |
| Total time ÷ the ideal (agent time and checks ÷ slots) | 1.02 × | under 1.10 × | PASS |  | 1960 s against an ideal of 1914 s |
| Total time, first approval → last task ready | 1960 s |  | recorded |  |  |
| Sending the 100 approvals | 0.00 s |  | recorded |  |  |
| Equal priority: Workers start in the order they queued | yes | yes | PASS |  | 79 compared |
| Cards marked high start next | yes | yes | PASS |  | 20 of 20 high cards in the next 20 starts |
| Daemon memory growth per finished task (task 10 → last) | 0.31 MB | under 0.20 MB | FAIL |  |  |
| Daemon handles growth per finished task | -0.04 | under 1.00  | PASS |  |  |
| Daemon threads, task 10 → last | -2.00 |  | recorded |  |  |
| Daemon handles after the queue drains, change from the start | 0.00 % | under 5.00 % | PASS |  | 20 → 20 |
| Data folder growth per task | 47.6 KB |  | recorded |  |  |
| Worktrees on disk at the end | 15.9 MB |  | recorded |  |  |
| Session logs per agent hour | 5.18 MB | under 5.00 MB | FAIL |  |  |
| Hook: `tasktrail hook` start → done, p95 | 4.54 ms | under 100 ms | PASS |  | 1267 hooks |
| Daemon memory, 1 agents running (max) | 56.1 MB | under 85.0 MB | PASS |  |  |
| Daemon CPU while agents stream (average, % of one core) | 0.48 % | under 25.0 % | PASS |  |  |
| Daemon CPU, highest second (% of one core) | 23.0 % | under 100 % | PASS |  |  |
| TUI CPU, board open while agents stream (average) | 0.94 % | under 15.0 % | PASS |  |  |
| TUI memory (max) | 17.0 MB | under 100 MB | PASS |  |  |
| All agents' memory together (max) | 2.73 MB |  | recorded |  |  |
| Free memory, lowest | 16.1 GB | at least 2.00 GB | PASS |  |  |
| Page file (swap) growth | 0.00 MB |  | recorded |  |  |
| Daemon loop events over 50 ms | 0.00 |  | recorded |  |  |
| Git processes started on the daemon's loop | 0.00 |  | recorded |  |  |
| Git processes per settled ref change, p95 | 2.00 | at most 4.00 | PASS |  | 160 ref changes, 1 destination(s) |
| Full branch check, start to end (longest) | 155 ms | under 1000 ms | PASS |  | 161 checks |
| Preparing an agent (off the loop), p95 | 176 ms | under 1000 ms | PASS |  | 100 prepared |
| Late verdicts applied | 0.00 |  | recorded |  |  |
| Tasks left waiting for the user with no cause in the run | 0.00 |  | recorded |  |  |
| First task ready to merge ÷ one task's time | 1.20 × | under 2.00 × | PASS |  | 23 s against one task's 19 s |
| Daemon memory after the queue drains, change from the start | 207 % | under 20.0 % | FAIL |  | 18 → 56 MB |
| Daemon event loop: one event, p99 | 0.75 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 29.5 ms | under 100 ms | PASS |  |  |
| `card.json` write, p95 | 0.09 ms | under 5.00 ms | PASS |  | 3052 writes |
| `boards.json` write, p95 | 0.19 ms | under 20.0 ms | PASS |  | 300 writes |

## Over time

```
agents running         ████████████████████████████████████████████████████████████
daemon MB              ▄▄▄▄▄▄▅▅▅▅▅▅▅▅▅▅▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇██████████
keys ms                
queue length           █████▇▇▇▇▇▇▇▇▇▆▆▆▆▆▆▆▆▅▅▅▅▅▅▅▅▅▅▄▄▄▄▄▄▄▄▃▃▃▃▃▃▃▃▂▂▂▂▂▂▂▂▁▁▁▁
```

## Notes

- With 50 Workers still waiting (49 tasks ready), 20 of them were marked high: TT-662, TT-669, TT-663, TT-670, TT-668, TT-664, TT-678, TT-651, TT-658, TT-644, TT-639, TT-700, TT-688, TT-693, TT-680, TT-649, TT-614, TT-646, TT-674, TT-671.
- Longest event on the daemon's loop: Work (29.5 ms).
- Fake agent profile `quick`, ballast 0 MB, failures 0% each; checks: a 5-second script; Commit & log off.

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 4fd73be. Before the run: CPU 0% busy, 16.2 GB of 16.9 GB free.

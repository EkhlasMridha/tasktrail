# S3: 100 tasks, one at a time

1000 cards · commit 4fd73be · 2026-12-20T1046 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 1957 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**22 pass, 5 fail**, 11 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| All 100 tasks reach Ready to merge | yes | yes | PASS |  | 100 of 100 |
| No task started twice | yes | yes | PASS |  |  |
| Slots in use while tasks wait (average, of 1) | 1.00 | at least 0.95  | PASS |  | 1926 seconds with tasks waiting |
| Hand-over: a slot frees → the next agent starts, p95 | 0.19 s | under 2.00 s | PASS |  | 198 hand-overs, median 0.01 s |
| Approval → worktree made, p95 (includes waiting behind the burst) | 5.21 s | under 5.00 s | FAIL |  | median 4.45 s, 100 made |
| Total time ÷ the ideal (agent time and checks ÷ slots) | 1.03 × | under 1.10 × | PASS |  | 1949 s against an ideal of 1900 s |
| Total time, first approval → last task ready | 1949 s |  | recorded |  |  |
| Sending the 100 approvals | 0.00 s |  | recorded |  |  |
| Equal priority: Workers start in the order they queued | yes | yes | PASS |  | 99 compared |
| Daemon memory growth per finished task (task 10 → last) | 0.29 MB | under 0.20 MB | FAIL |  |  |
| Daemon handles growth per finished task | 0.00 | under 1.00  | PASS |  |  |
| Daemon threads, task 10 → last | 0.00 |  | recorded |  |  |
| Daemon handles after the queue drains, change from the start | 20.0 % | under 5.00 % | FAIL |  | 20 → 24 |
| Data folder growth per task | 47.2 KB |  | recorded |  |  |
| Worktrees on disk at the end | 15.9 MB |  | recorded |  |  |
| Session logs per agent hour | 5.17 MB | under 5.00 MB | FAIL |  |  |
| Hook: `tasktrail hook` start → done, p95 | 4.82 ms | under 100 ms | PASS |  | 1258 hooks |
| Daemon memory, 1 agents running (max) | 55.0 MB | under 85.0 MB | PASS |  |  |
| Daemon CPU while agents stream (average, % of one core) | 0.53 % | under 25.0 % | PASS |  |  |
| Daemon CPU, highest second (% of one core) | 25.0 % | under 100 % | PASS |  |  |
| TUI CPU, board open while agents stream (average) | 1.01 % | under 15.0 % | PASS |  |  |
| TUI memory (max) | 17.6 MB | under 100 MB | PASS |  |  |
| All agents' memory together (max) | 2.72 MB |  | recorded |  |  |
| Free memory, lowest | 16.2 GB | at least 2.00 GB | PASS |  |  |
| Page file (swap) growth | 0.00 MB |  | recorded |  |  |
| Daemon loop events over 50 ms | 0.00 |  | recorded |  |  |
| Git processes started on the daemon's loop | 0.00 |  | recorded |  |  |
| Git processes per settled ref change, p95 | 2.00 | at most 4.00 | PASS |  | 160 ref changes, 1 destination(s) |
| Full branch check, start to end (longest) | 209 ms | under 1000 ms | PASS |  | 162 checks |
| Preparing an agent (off the loop), p95 | 199 ms | under 1000 ms | PASS |  | 100 prepared |
| Late verdicts applied | 0.00 |  | recorded |  |  |
| Tasks left waiting for the user with no cause in the run | 0.00 |  | recorded |  |  |
| First task ready to merge ÷ one task's time | 1.20 × | under 2.00 × | PASS |  | 23 s against one task's 19 s |
| Daemon memory after the queue drains, change from the start | 200 % | under 20.0 % | FAIL |  | 18 → 55 MB |
| Daemon event loop: one event, p99 | 0.80 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 30.2 ms | under 100 ms | PASS |  |  |
| `card.json` write, p95 | 0.10 ms | under 5.00 ms | PASS |  | 3039 writes |
| `boards.json` write, p95 | 0.18 ms | under 20.0 ms | PASS |  | 300 writes |

## Over time

```
agents running         ████████████████████████████████████████████████████████████
daemon MB              ▄▄▄▄▄▅▅▅▅▅▅▅▅▅▅▅▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇██████████
keys ms                
queue length           █████▇▇▇▇▇▇▇▇▇▆▆▆▆▆▆▆▆▆▅▅▅▅▅▅▅▅▄▄▄▄▄▄▄▄▃▃▃▃▃▃▃▃▃▂▂▂▂▂▂▂▂▁▁▁▁
```

## Notes

- Longest event on the daemon's loop: StartWork (30.2 ms).
- Fake agent profile `quick`, ballast 0 MB, failures 0% each; checks: a 5-second script; Commit & log off.

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 4fd73be. Before the run: CPU 0% busy, 16.3 GB of 16.9 GB free.

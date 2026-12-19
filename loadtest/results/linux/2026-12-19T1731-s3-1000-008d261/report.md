# S3: 100 tasks, one at a time

1000 cards · commit 008d261 · 2026-12-19T1731 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 1995 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**16 pass, 6 fail**, 7 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| All 100 tasks reach Ready to merge | yes | yes | PASS |  | 100 of 100 |
| No task started twice | yes | yes | PASS |  |  |
| Slots in use while tasks wait (average, of 1) | 1.00 | at least 0.95  | PASS |  | 1982 seconds with tasks waiting |
| Hand-over: a slot frees → the next agent starts, p95 | 17.3 s | under 2.00 s | FAIL |  | 198 hand-overs, median 0.24 s |
| Approval → worktree made, p95 (includes waiting behind the burst) | 3.54 s | under 5.00 s | PASS |  | median 3.23 s, 100 made |
| Total time ÷ the ideal (agent time and checks ÷ slots) | 1.04 × | under 1.10 × | PASS |  | 1989 s against an ideal of 1915 s |
| Total time, first approval → last task ready | 1989 s |  | recorded |  |  |
| Sending the 100 approvals | 0.00 s |  | recorded |  |  |
| Equal priority: Workers start in the order they queued | yes | yes | PASS |  | 99 compared |
| Daemon memory growth per finished task (task 10 → last) | 0.40 MB | under 0.20 MB | FAIL |  |  |
| Daemon handles growth per finished task | 0.02 | under 1.00  | PASS |  |  |
| Daemon threads, task 10 → last | 0.00 |  | recorded |  |  |
| Daemon handles after the queue drains, change from the start | 18.2 % | under 5.00 % | FAIL |  | 22 → 26 |
| Data folder growth per task | 46.9 KB |  | recorded |  |  |
| Worktrees on disk at the end | 15.9 MB |  | recorded |  |  |
| Session logs per agent hour | 5.18 MB | under 5.00 MB | FAIL |  |  |
| Hook: `tasktrail hook` start → done, p95 | 8.54 ms | under 100 ms | PASS |  | 1226 hooks |
| Daemon memory, 1 agents running (max) | 150 MB | under 85.0 MB | FAIL |  |  |
| Daemon CPU while agents stream (average, % of one core) | 3.01 % | under 25.0 % | PASS |  |  |
| Daemon CPU, highest second (% of one core) | 21.1 % | under 100 % | PASS |  |  |
| TUI CPU, board open while agents stream (average) | 4.99 % | under 15.0 % | PASS |  |  |
| TUI memory (max) | 15.7 MB | under 100 MB | PASS |  |  |
| All agents' memory together (max) | 2.83 MB |  | recorded |  |  |
| Free memory, lowest | 15.0 GB | at least 2.00 GB | PASS |  |  |
| Page file (swap) growth | 0.00 MB |  | recorded |  |  |
| Daemon event loop: one event, p99 | 1.68 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 789 ms | under 100 ms | FAIL |  |  |
| `card.json` write, p95 | 2.10 ms | under 5.00 ms | PASS |  | 3197 writes |
| `boards.json` write, p95 | 2.76 ms | under 20.0 ms | PASS |  | 300 writes |

## Over time

```
agents running         ████████████████████████████████████████████████████████████
daemon MB              ▂▂▂▃▃▃▃▃▃▃▃▃▃▄▄▄▄▄▄▄▄▄▄▄▄▅▅▅▅▅▅▅▅▅▅▅▆▆▆▆▆▆▆▆▆▆▆▆▇▇▇▇▇▇▇▇████
keys ms                
queue length           ███████████████████████████████████████████████▇▇▆▆▅▅▄▄▃▃▂▂▁
```

## Notes

- Longest event on the daemon's loop: Work (789.1 ms).
- Fake agent profile `quick`, ballast 0 MB, failures 0% each; checks: a 5-second script; Commit & log off.

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 008d261. Before the run: CPU 4% busy, 15.8 GB of 16.9 GB free.

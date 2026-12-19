# S2: 50 tasks, 10 at once

10000 cards · commit 3ac0f7c · 2026-12-19T1611 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 385 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**12 pass, 13 fail**, 9 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| All 50 tasks reach Ready to merge | yes | yes | PASS |  | 50 of 50 |
| No task started twice | yes | yes | PASS |  |  |
| Slots in use while tasks wait (average, of 10) | 9.92 | at least 9.50  | PASS |  | 354 seconds with tasks waiting |
| Hand-over: a slot frees → the next agent starts, p95 | 14.8 s | under 2.00 s | FAIL |  | 89 hand-overs, median 3.34 s |
| Approval → worktree made, p95 (includes waiting behind the burst) | 2.95 s | under 5.00 s | PASS |  | median 2.66 s, 50 made |
| Total time ÷ the ideal (agent time and checks ÷ slots) | 1.24 × | under 1.10 × | FAIL |  | 373 s against an ideal of 301 s |
| Total time, first approval → last task ready | 373 s |  | recorded |  |  |
| Sending the 50 approvals | 0.00 s |  | recorded |  |  |
| Daemon memory growth per finished task (task 10 → last) | 0.91 MB | under 0.20 MB | FAIL |  |  |
| Daemon handles growth per finished task | -1.52 | under 1.00  | PASS |  |  |
| Daemon threads, task 10 → last | -24.0 |  | recorded |  |  |
| Daemon handles after the queue drains, change from the start | 383 % | under 5.00 % | FAIL |  | 24 → 116 |
| Data folder growth per task | 90.9 KB |  | recorded |  |  |
| Worktrees on disk at the end | 7.95 MB |  | recorded |  |  |
| Session logs per agent hour | 4.18 MB | under 5.00 MB | PASS |  |  |
| Hook: `tasktrail hook` start → done, p95 | 3007 ms | under 100 ms | FAIL |  | 620 hooks |
| Key → frame on the board while agents run, p95 | 262 ms | under 16.0 ms | FAIL |  | 712 keys |
| Key → frame on the board while agents run, max | 471 ms | under 50.0 ms | FAIL |  |  |
| Key → frame in a live agent window, p95 | 15.1 ms | under 16.0 ms | PASS |  | 401 keys |
| Board keys while the worktrees are made, p95 | 333 ms | under 16.0 ms | FAIL |  |  |
| In the TUI: handling a key, p95 | 131 ms |  | recorded |  |  |
| In the TUI: drawing a frame, p95 | 151 ms |  | recorded |  |  |
| Daemon memory, 10 agents running (max) | 758 MB | under 130 MB | FAIL |  |  |
| Daemon CPU while agents stream (average, % of one core) | 6.21 % | under 25.0 % | PASS |  |  |
| Daemon CPU, highest second (% of one core) | 31.0 % | under 100 % | PASS |  |  |
| TUI CPU, board open while agents stream (average) | 55.5 % | under 15.0 % | FAIL |  |  |
| TUI memory (max) | 82.4 MB | under 100 MB | PASS |  |  |
| All agents' memory together (max) | 3027 MB |  | recorded |  |  |
| Free memory, lowest | 12.0 GB | at least 2.00 GB | PASS |  |  |
| Page file (swap) growth | 0.00 MB |  | recorded |  |  |
| Daemon event loop: one event, p99 | 0.59 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 10539 ms | under 100 ms | FAIL |  |  |
| `card.json` write, p95 | 19.3 ms | under 5.00 ms | FAIL |  | 1470 writes |
| `boards.json` write, p95 | 35.9 ms | under 20.0 ms | FAIL |  | 150 writes |

## Over time

```
agents running         ██████████████████▇████████▇███▇██▇▇▇▇█▇▇▇█▇▇▇▇█▇▇█▇▇█▇▇▇▇▇▅
daemon MB              ▂▂▂▂▃▃▃▃▃▄▄▄▄▄▄▅▅▅▅▆▆▆▆▆▆▆▆▆▇▇▇▇▇▇▇▇▇▇██████████████████████
keys ms                ▆▄▄▄▅▅▂▁▁▁▁▁▂▁▂▁▁▁▁▁▃▅▅▅▅▅▅▄▄▅▄▅▅▅▇█▅▅▅▅▇▆▆▅▅▅▅▅▅▅▅▅▅▃▁▁▁▁▂▃
queue length           ██████████████████████████████████████▇▇▇▇▇▇▇▆▆▅▅▄▄▃▃▂▂▂▁▁▁▁
```

## Notes

- Longest event on the daemon's loop: PtyExited (10539.3 ms).
- Fake agent profile `quick`, ballast 300 MB, failures 0% each; checks: a 5-second script; Commit & log off.

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 3ac0f7c. Before the run: CPU 5% busy, 16.3 GB of 16.9 GB free.

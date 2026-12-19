# S4: Everything together: 10000 cards, 50 tasks at 10 at once and 100 more queued, the board in use

10000 cards · commit 3ac0f7c · 2026-12-19T1634 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 3386 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**10 pass, 15 fail**, 9 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| All 150 tasks reach Ready to merge | yes | yes | PASS |  | 150 of 150 |
| No task started twice | no | yes | FAIL |  | TT-6074 TT-6138 |
| Slots in use while tasks wait (average, of 10) | 9.71 | at least 9.50  | PASS |  | 2755 seconds with tasks waiting |
| Hand-over: a slot frees → the next agent starts, p95 | 45.4 s | under 2.00 s | FAIL |  | 289 hand-overs, median 12.52 s |
| Approval → worktree made, p95 (includes waiting behind the burst) | 7.40 s | under 5.00 s | FAIL |  | median 6.77 s, 150 made |
| Total time ÷ the ideal (agent time and checks ÷ slots) | 2.76 × | under 1.10 × | FAIL |  | 3331 s against an ideal of 1209 s |
| Total time, first approval → last task ready | 3331 s |  | recorded |  |  |
| Sending the 150 approvals | 0.00 s |  | recorded |  |  |
| Daemon memory growth per finished task (task 10 → last) | 2.00 MB | under 0.20 MB | FAIL |  |  |
| Daemon handles growth per finished task | 0.89 | under 1.00  | PASS |  |  |
| Daemon threads, task 10 → last | -19.0 |  | recorded |  |  |
| Daemon handles after the queue drains, change from the start | 962 % | under 5.00 % | FAIL |  | 24 → 255 |
| Data folder growth per task | 70.2 KB |  | recorded |  |  |
| Worktrees on disk at the end | 23.9 MB |  | recorded |  |  |
| Session logs per agent hour | 2.04 MB | under 5.00 MB | PASS |  |  |
| Hook: `tasktrail hook` start → done, p95 | 3008 ms | under 100 ms | FAIL |  | 1865 hooks |
| Key → frame on the board while agents run, p95 | 299 ms | under 16.0 ms | FAIL |  | 6400 keys |
| Key → frame on the board while agents run, max | 617 ms | under 50.0 ms | FAIL |  |  |
| Key → frame in a live agent window, p95 | 14.1 ms | under 16.0 ms | PASS |  | 3012 keys |
| Board keys while the worktrees are made, p95 | 323 ms | under 16.0 ms | FAIL |  |  |
| In the TUI: handling a key, p95 | 142 ms |  | recorded |  |  |
| In the TUI: drawing a frame, p95 | 154 ms |  | recorded |  |  |
| Daemon memory, 10 agents running (max) | 1669 MB | under 130 MB | FAIL |  |  |
| Daemon CPU while agents stream (average, % of one core) | 3.64 % | under 25.0 % | PASS |  |  |
| Daemon CPU, highest second (% of one core) | 72.2 % | under 100 % | PASS |  |  |
| TUI CPU, board open while agents stream (average) | 55.4 % | under 15.0 % | FAIL |  |  |
| TUI memory (max) | 84.3 MB | under 100 MB | PASS |  |  |
| All agents' memory together (max) | 3028 MB |  | recorded |  |  |
| Free memory, lowest | 9.26 GB | at least 2.00 GB | PASS |  |  |
| Page file (swap) growth | 0.00 MB |  | recorded |  |  |
| Daemon event loop: one event, p99 | 16.2 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 57026 ms | under 100 ms | FAIL |  |  |
| `card.json` write, p95 | 33.6 ms | under 5.00 ms | FAIL |  | 4492 writes |
| `boards.json` write, p95 | 40.6 ms | under 20.0 ms | FAIL |  | 450 writes |

## Over time

```
agents running         ████████████████▇████████▇█▇██████▇██▇██▇█████▇████▂▂▂▂▁▁▁▂▂▂
daemon MB              ▂▃▃▄▄▄▄▄▅▅▅▅▅▅▅▆▆▆▆▆▆▆▆▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇█████████
keys ms                ▅▁▄▄▅▄▄▁▄▄▄▄▃▄▄▆▅▅▃▅▅▅▄▅▂▅▄▆▅▂▅▄▅▆▅▃▅▄▅▅▂▄▄▆▆▅▃▆▅▇▄▂▆▇▆▆▂▇█▆
queue length           █████████████████████████████▇▇▇▇▇▆▆▆▅▅▅▅▄▄▄▃▃▃▂▂▁▁▁▁▁▁▁▁▁▁▁▁
```

## Notes

- Longest event on the daemon's loop: PtyExited (57025.8 ms).
- Fake agent profile `quick`, ballast 300 MB, failures 0% each; checks: a 5-second script; Commit & log off.

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 3ac0f7c. Before the run: CPU 2% busy, 16.3 GB of 16.9 GB free.

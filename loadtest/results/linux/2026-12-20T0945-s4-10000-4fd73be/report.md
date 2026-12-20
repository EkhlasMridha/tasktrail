# S4: Everything together: 10000 cards, 50 tasks at 10 at once and 100 more queued, the board in use

10000 cards · commit 4fd73be · 2026-12-20T0945 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 834 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**20 pass, 10 fail**, 12 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| All 150 tasks reach Ready to merge | yes | yes | PASS |  | 150 of 150 |
| No task started twice | yes | yes | PASS |  |  |
| Slots in use while tasks wait (average, of 10) | 10.00 | at least 9.50  | PASS |  | 763 seconds with tasks waiting |
| Hand-over: a slot frees → the next agent starts, p95 | 0.21 s | under 2.00 s | PASS |  | 282 hand-overs, median 0.09 s |
| Approval → worktree made, p95 (includes waiting behind the burst) | 7.51 s | under 5.00 s | FAIL |  | median 6.77 s, 150 made |
| Total time ÷ the ideal (agent time and checks ÷ slots) | 1.05 × | under 1.10 × | PASS |  | 824 s against an ideal of 783 s |
| Total time, first approval → last task ready | 824 s |  | recorded |  |  |
| Sending the 150 approvals | 0.00 s |  | recorded |  |  |
| Daemon memory growth per finished task (task 10 → last) | 0.50 MB | under 0.20 MB | FAIL |  |  |
| Daemon handles growth per finished task | -0.27 | under 1.00  | PASS |  |  |
| Daemon threads, task 10 → last | -33.0 |  | recorded |  |  |
| Daemon handles after the queue drains, change from the start | 20.0 % | under 5.00 % | FAIL |  | 20 → 24 |
| Data folder growth per task | 106 KB |  | recorded |  |  |
| Worktrees on disk at the end | 23.9 MB |  | recorded |  |  |
| Session logs per agent hour | 5.84 MB | under 5.00 MB | FAIL |  |  |
| Hook: `tasktrail hook` start → done, p95 | 7.29 ms | under 100 ms | PASS |  | 1825 hooks |
| Key → frame on the board while agents run, p95 | 23.9 ms | under 16.0 ms | FAIL |  | 2353 keys |
| Key → frame on the board while agents run, max | 61.3 ms | under 50.0 ms | FAIL |  |  |
| Key → frame in a live agent window, p95 | 13.9 ms | under 16.0 ms | PASS |  | 832 keys |
| Board keys while the worktrees are made, p95 | 41.3 ms | under 16.0 ms | FAIL |  |  |
| In the TUI: handling a key, p95 | 0.36 ms |  | recorded |  |  |
| In the TUI: drawing a frame, p95 | 26.5 ms |  | recorded |  |  |
| Daemon memory, 10 agents running (max) | 190 MB | under 130 MB | FAIL |  |  |
| Daemon CPU while agents stream (average, % of one core) | 3.47 % | under 25.0 % | PASS |  |  |
| Daemon CPU, highest second (% of one core) | 62.0 % | under 100 % | PASS |  |  |
| TUI CPU, board open while agents stream (average) | 7.40 % | under 15.0 % | PASS |  |  |
| TUI memory (max) | 86.0 MB | under 100 MB | PASS |  |  |
| All agents' memory together (max) | 3027 MB |  | recorded |  |  |
| Free memory, lowest | 12.2 GB | at least 2.00 GB | PASS |  |  |
| Page file (swap) growth | 0.00 MB |  | recorded |  |  |
| Daemon loop events over 50 ms | 5.00 |  | recorded |  |  |
| Git processes started on the daemon's loop | 0.00 |  | recorded |  |  |
| Git processes per settled ref change, p95 | 2.00 | at most 4.00 | PASS |  | 181 ref changes, 1 destination(s) |
| Full branch check, start to end (longest) | 410 ms | under 1000 ms | PASS |  | 181 checks |
| Preparing an agent (off the loop), p95 | 234 ms | under 1000 ms | PASS |  | 150 prepared |
| Late verdicts applied | 0.00 |  | recorded |  |  |
| Tasks left waiting for the user with no cause in the run | 0.00 | at most 0.00 | PASS |  |  |
| Daemon memory after the queue drains, change from the start | 104 % | under 20.0 % | FAIL |  | 93 → 189 MB |
| Daemon event loop: one event, p99 | 0.17 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 122 ms | under 100 ms | FAIL |  |  |
| `card.json` write, p95 | 0.12 ms | under 5.00 ms | PASS |  | 4487 writes |
| `boards.json` write, p95 | 1.39 ms | under 20.0 ms | PASS |  | 450 writes |

## Over time

```
agents running         █████████████████████████████████████████████████████████▇▃▂
daemon MB              ▅▅▅▅▅▅▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇█████████████
keys ms                █▄▅▅▄▃▃▃▅▅▆▅▄▄▅▃▄▅▄▇▃▇▄▆▄▃▄▃▃▃▅▄▅▅▅▄▅▅▄▆▅▅▄▅▅▃▅▅▅▃▄▃▆▆▆▇▆▄▅▄▁
queue length           ███████▇▇▇▇▇▇▇▆▆▆▆▆▆▆▆▅▅▅▅▅▅▅▅▄▄▄▄▄▄▄▃▃▃▃▃▃▃▃▂▂▂▂▂▂▂▁▁▁▁▁▁▁▁
```

## Notes

- Loop events over 50 ms: 5; the longest: Work 122 ms, Work 81 ms, PtyExited 72 ms, Work 66 ms, Work 55 ms.
- Longest event on the daemon's loop: Work (121.6 ms).
- Fake agent profile `quick`, ballast 300 MB, failures 0% each; checks: a 5-second script; Commit & log off.

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 4fd73be. Before the run: CPU 0% busy, 16.3 GB of 16.9 GB free.

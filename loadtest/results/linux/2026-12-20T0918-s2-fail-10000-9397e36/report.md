# S2-FAIL: 50 tasks, 10 at once with 5% crashes, hangs and usage limits each

10000 cards · commit 9397e36 · 2026-12-20T0918 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 824 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**16 pass, 10 fail**, 15 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| All 50 tasks reach Ready to merge | no | yes | FAIL |  | 42 of 50, the rest stuck after failures |
| No task started twice | yes | yes | PASS |  |  |
| Slots in use while tasks wait (average, of 10) | 5.79 | at least 9.50  | FAIL |  | 580 seconds with tasks waiting |
| Hand-over: a slot frees → the next agent starts, p95 | 108 s | under 2.00 s | FAIL |  | 80 hand-overs, median 0.15 s |
| Approval → worktree made, p95 (includes waiting behind the burst) | 2.43 s | under 5.00 s | PASS |  | median 2.07 s, 50 made |
| Total time ÷ the ideal (agent time and checks ÷ slots) | – | under 1.10 × | recorded |  | 635 s against an ideal of 264 s |
| Total time, first approval → last task ready | 635 s |  | recorded |  |  |
| Sending the 50 approvals | 0.00 s |  | recorded |  |  |
| Daemon handles after the queue drains, change from the start | 60.0 % | under 5.00 % | FAIL |  | 20 → 32 |
| Data folder growth per task | 104 KB |  | recorded |  |  |
| Worktrees on disk at the end | 7.95 MB |  | recorded |  |  |
| Session logs per agent hour | 5.29 MB | under 5.00 MB | FAIL |  |  |
| Hook: `tasktrail hook` start → done, p95 | 7.33 ms | under 100 ms | PASS |  | 579 hooks |
| Key → frame on the board while agents run, p95 | 16.2 ms | under 16.0 ms | FAIL |  | 2333 keys |
| Key → frame on the board while agents run, max | 89.7 ms | under 50.0 ms | FAIL |  |  |
| Key → frame in a live agent window, p95 | 14.0 ms | under 16.0 ms | PASS |  | 816 keys |
| Board keys while the worktrees are made, p95 | 89.7 ms | under 16.0 ms | FAIL |  |  |
| In the TUI: handling a key, p95 | 0.03 ms |  | recorded |  |  |
| In the TUI: drawing a frame, p95 | 20.4 ms |  | recorded |  |  |
| Daemon memory, 10 agents running (max) | 146 MB | under 130 MB | FAIL |  |  |
| Daemon CPU while agents stream (average, % of one core) | 1.05 % | under 25.0 % | PASS |  |  |
| Daemon CPU, highest second (% of one core) | 36.0 % | under 100 % | PASS |  |  |
| TUI CPU, board open while agents stream (average) | 3.73 % | under 15.0 % | PASS |  |  |
| TUI memory (max) | 87.6 MB | under 100 MB | PASS |  |  |
| All agents' memory together (max) | 3027 MB |  | recorded |  |  |
| Free memory, lowest | 12.3 GB | at least 2.00 GB | PASS |  |  |
| Page file (swap) growth | 0.00 MB |  | recorded |  |  |
| Daemon loop events over 50 ms | 3.00 |  | recorded |  |  |
| Git processes started on the daemon's loop | 0.00 |  | recorded |  |  |
| Git processes per settled ref change, p95 | 2.00 | at most 4.00 | PASS |  | 52 ref changes, 1 destination(s) |
| Full branch check, start to end (longest) | 300 ms | under 1000 ms | PASS |  | 52 checks |
| Preparing an agent (off the loop), p95 | 222 ms | under 1000 ms | PASS |  | 44 prepared |
| Late verdicts applied | 0.00 |  | recorded |  |  |
| Daemon memory after the queue drains, change from the start | 57.6 % |  | recorded |  | 93 → 146 MB |
| Daemon event loop: one event, p99 | 0.27 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 232 ms | under 100 ms | FAIL |  |  |
| `card.json` write, p95 | 0.13 ms | under 5.00 ms | PASS |  | 1708 writes |
| `boards.json` write, p95 | 1.16 ms | under 20.0 ms | PASS |  | 136 writes |
| A crashed agent frees its slot: next start, worst | 0.04 s | under 2.00 s | PASS |  | 4 crashes |
| Hung agents shown as stalled | 0.00 of 3 |  | recorded |  |  |
| Agents held at the usage limit (most at once) | 2.00 |  | recorded |  |  |

## Over time

```
agents running         ███▅▂▂▂▂▂▂██▂▂▂▂▂▂▂████▇▅▃▃▃▃▃▃█████████████▅▅▅▃▃▃▃▃▃▃▃▃▃▃▃▃
daemon MB              ▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▆▇▇▇▇▇▇▇▇▇▇▇▇▇▇█████████████████████████
keys ms                █▃▃▂▂▂▂▂▄▄▃▃▃▂▃▂▂▄▂▇▃▃▄▃▄▂▂▂▂▂▃▂▃▃▆▂▃▄▂▃▂▄▃▃▃▃▅▂▂▂▂▂▃▂▄▂▄▂▂▄
queue length           ▇▇▇████████▇▇▇▇▇▇▇▇▇▆▆▅▆▆▆▆▆▆▆▆▆▅▄▄▄▃▃▂▂▂▂▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁▁
```

## Notes

- Loop events over 50 ms: 3; the longest: LimitReset 232 ms, Work 64 ms, LimitReset 51 ms.
- Longest event on the daemon's loop: LimitReset (232.4 ms).
- Failures played: 4 crashes, 3 hangs, 4 usage limits.
- Fake agent profile `quick`, ballast 300 MB, failures 5% each; checks: a 5-second script; Commit & log off.

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 9397e36. Before the run: CPU 0% busy, 16.2 GB of 16.9 GB free.

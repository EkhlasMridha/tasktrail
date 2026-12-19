# S2-FAIL: 50 tasks, 10 at once with 5% crashes, hangs and usage limits each

10000 cards · commit 3ac0f7c · 2026-12-19T1618 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 888 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**9 pass, 14 fail**, 11 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| All 50 tasks reach Ready to merge | no | yes | FAIL |  | 46 of 50, the rest stuck after failures |
| No task started twice | yes | yes | PASS |  |  |
| Slots in use while tasks wait (average, of 10) | 6.45 | at least 9.50  | FAIL |  | 673 seconds with tasks waiting |
| Hand-over: a slot frees → the next agent starts, p95 | 111 s | under 2.00 s | FAIL |  | 88 hand-overs, median 4.91 s |
| Approval → worktree made, p95 (includes waiting behind the burst) | 2.83 s | under 5.00 s | PASS |  | median 2.64 s, 50 made |
| Total time ÷ the ideal (agent time and checks ÷ slots) | – | under 1.10 × | recorded |  | 694 s against an ideal of 285 s |
| Total time, first approval → last task ready | 694 s |  | recorded |  |  |
| Sending the 50 approvals | 0.00 s |  | recorded |  |  |
| Daemon handles after the queue drains, change from the start | 446 % | under 5.00 % | FAIL |  | 24 → 131 |
| Data folder growth per task | 93.5 KB |  | recorded |  |  |
| Worktrees on disk at the end | 7.95 MB |  | recorded |  |  |
| Session logs per agent hour | 4.63 MB | under 5.00 MB | PASS |  |  |
| Hook: `tasktrail hook` start → done, p95 | 3005 ms | under 100 ms | FAIL |  | 607 hooks |
| Key → frame on the board while agents run, p95 | 249 ms | under 16.0 ms | FAIL |  | 1720 keys |
| Key → frame on the board while agents run, max | 389 ms | under 50.0 ms | FAIL |  |  |
| Key → frame in a live agent window, p95 | 16.9 ms | under 16.0 ms | FAIL |  | 820 keys |
| Board keys while the worktrees are made, p95 | 218 ms | under 16.0 ms | FAIL |  |  |
| In the TUI: handling a key, p95 | 125 ms |  | recorded |  |  |
| In the TUI: drawing a frame, p95 | 147 ms |  | recorded |  |  |
| Daemon memory, 10 agents running (max) | 763 MB | under 130 MB | FAIL |  |  |
| Daemon CPU while agents stream (average, % of one core) | 5.41 % | under 25.0 % | PASS |  |  |
| Daemon CPU, highest second (% of one core) | 35.9 % | under 100 % | PASS |  |  |
| TUI CPU, board open while agents stream (average) | 54.0 % | under 15.0 % | FAIL |  |  |
| TUI memory (max) | 83.1 MB | under 100 MB | PASS |  |  |
| All agents' memory together (max) | 3027 MB |  | recorded |  |  |
| Free memory, lowest | 11.7 GB | at least 2.00 GB | PASS |  |  |
| Page file (swap) growth | 0.00 MB |  | recorded |  |  |
| Daemon event loop: one event, p99 | 0.38 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 16767 ms | under 100 ms | FAIL |  |  |
| `card.json` write, p95 | 15.8 ms | under 5.00 ms | FAIL |  | 1913 writes |
| `boards.json` write, p95 | 24.0 ms | under 20.0 ms | FAIL |  | 144 writes |
| A crashed agent frees its slot: next start, worst | 0.29 s | under 2.00 s | PASS |  | 1 crashes |
| Hung agents shown as stalled | 0.00 of 16 |  | recorded |  |  |
| Agents held at the usage limit (most at once) | 1.00 |  | recorded |  |  |

## Over time

```
agents running         ███▄▂▂▂▂▂██▇▆▄▂▂▂▂███████████████▆▃▃▃▃▃▃▄█████▇▇▂▂▂▂▂▂▂▂▂▂▂▂
daemon MB              ▂▂▃▃▃▃▃▃▃▃▃▄▄▄▄▄▄▄▄▄▅▅▆▆▆▆▇▇▇▇▇█████████████████████████████
keys ms                ██▆▁▁▁▁▁▃▅▆▆█▆█▆▅▅▇▇▆▆▇█▂▂▂▁▂▅▆▆▆▆▆▆▆▆▆▆▆▆▆▆▂▂▂▂▂▁▆▆▆▆▆▆▅▆▆▆▂
queue length           ▇▇▇███████▇▇███████▇▇▇▇▇▇▇▇▇▇▇▆▆▆▆▆▆▆▆▆▆▆▄▄▄▃▂▁▁▁▁▁▁▁▁▁▁▁▁▁▁
```

## Notes

- Longest event on the daemon's loop: LimitReset (16767.3 ms).
- Failures played: 1 crashes, 2 hangs, 2 usage limits.
- Fake agent profile `quick`, ballast 300 MB, failures 5% each; checks: a 5-second script; Commit & log off.

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 3ac0f7c. Before the run: CPU 2% busy, 16.3 GB of 16.9 GB free.

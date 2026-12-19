# S3-HIGH: 100 tasks one at a time, 20 marked high halfway

1000 cards · commit da7a5bf · 2026-12-19T1929 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 2267 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**14 pass, 6 fail**, 7 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| All 100 tasks reach Ready to merge | no | yes | FAIL |  | 99 of 100, the rest stuck after failures |
| No task started twice | yes | yes | PASS |  |  |
| Slots in use while tasks wait (average, of 1) | 1.00 | at least 0.95  | PASS |  | 1954 seconds with tasks waiting |
| Hand-over: a slot frees → the next agent starts, p95 | 17.3 s | under 2.00 s | FAIL |  | 196 hand-overs, median 0.26 s |
| Approval → worktree made, p95 (includes waiting behind the burst) | 3.71 s | under 5.00 s | PASS |  | median 3.43 s, 99 made |
| Total time ÷ the ideal (agent time and checks ÷ slots) | – | under 1.10 × | recorded |  | 1960 s against an ideal of 1888 s |
| Total time, first approval → last task ready | 1960 s |  | recorded |  |  |
| Sending the 100 approvals | 0.00 s |  | recorded |  |  |
| Equal priority: Workers start in the order they queued | yes | yes | PASS |  | 78 compared |
| Cards marked high start next | yes | yes | PASS |  | 20 of 20 high cards in the next 20 starts |
| Daemon handles after the queue drains, change from the start | 16.7 % | under 5.00 % | FAIL |  | 24 → 20 |
| Data folder growth per task | 46.4 KB |  | recorded |  |  |
| Worktrees on disk at the end | 15.9 MB |  | recorded |  |  |
| Session logs per agent hour | 5.17 MB | under 5.00 MB | FAIL |  |  |
| Hook: `tasktrail hook` start → done, p95 | 9.18 ms | under 100 ms | PASS |  | 1216 hooks |
| Daemon memory, 1 agents running (max) | 148 MB | under 85.0 MB | FAIL |  |  |
| Daemon CPU while agents stream (average, % of one core) | 2.61 % | under 25.0 % | PASS |  |  |
| Daemon CPU, highest second (% of one core) | 27.0 % | under 100 % | PASS |  |  |
| TUI CPU, board open while agents stream (average) | 6.09 % | under 15.0 % | PASS |  |  |
| TUI memory (max) | 15.8 MB | under 100 MB | PASS |  |  |
| All agents' memory together (max) | 2.76 MB |  | recorded |  |  |
| Free memory, lowest | 16.1 GB | at least 2.00 GB | PASS |  |  |
| Page file (swap) growth | 0.00 MB |  | recorded |  |  |
| Daemon event loop: one event, p99 | 1.84 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 450 ms | under 100 ms | FAIL |  |  |
| `card.json` write, p95 | 2.49 ms | under 5.00 ms | PASS |  | 3187 writes |
| `boards.json` write, p95 | 7.12 ms | under 20.0 ms | PASS |  | 297 writes |

## Over time

```
agents running         █████████████████████████████████████████████████████▁▁▁▁▁▁▁
daemon MB              ▂▃▃▃▃▃▃▃▃▃▃▄▄▄▄▄▄▄▄▄▄▅▅▅▅▅▅▅▅▅▅▆▆▆▆▆▆▆▆▆▇▇▇▇▇▇▇▇████████████
keys ms                
queue length           █████████████████████████████▇▇▇▇▇▇▇▇▇▇▇▇▇▇▆▅▅▄▄▃▃▂▂▁▁▁▁▁▁▁▁
```

## Notes

- With 50 Workers still waiting (0 tasks ready), 20 of them were marked high: TT-663, TT-678, TT-691, TT-690, TT-680, TT-646, TT-671, TT-677, TT-652, TT-683, TT-687, TT-681, TT-623, TT-658, TT-625, TT-639, TT-698, TT-667, TT-635, TT-689.
- Stopped early: nothing ran or waited for 5 minutes, and these tasks wait for the user: TT-674 (plan ready)
- Longest event on the daemon's loop: Checked (450.0 ms).
- The daemon sent 1 error(s) to the harness; the first at 6 s: git worktree list --porcelain: fatal: failed to read '.git/worktrees/repo.load-TT-636/locked': No such file or directory
- Fake agent profile `quick`, ballast 0 MB, failures 0% each; checks: a 5-second script; Commit & log off.

Machine: Intel(R) Xeon(R) Processor @ 2.10GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at da7a5bf. Before the run: CPU 0% busy, 16.5 GB of 16.9 GB free.

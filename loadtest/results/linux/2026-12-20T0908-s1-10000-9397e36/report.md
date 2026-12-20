# S1: The board at 10000 cards

10000 cards · commit 9397e36 · 2026-12-20T0908 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 323 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**19 pass, 3 fail**, 11 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| Start → board, daemon not running | 672 ms | under 2000 ms | PASS |  |  |
| Start → board, daemon running | 481 ms | under 500 ms | PASS |  |  |
| Key → frame on the board, p95 (all keys) | 21.6 ms | under 16.0 ms | FAIL |  |  |
| Key → frame on the board, max | 33.5 ms | under 50.0 ms | PASS |  |  |
| Moving the selection (j, k, h, l), p95 | 2.41 ms | under 16.0 ms | PASS |  |  |
| Typing a filter, per letter, p95 | 22.7 ms | under 16.0 ms | FAIL |  |  |
| In the TUI: handling a key, p95 | 0.74 ms |  | recorded |  |  |
| In the TUI: building the board view once, p95 | 16.7 ms |  | recorded |  |  |
| In the TUI: drawing a frame, p95 | 20.5 ms |  | recorded |  |  |
| Board views built per key press | 0.16 × | at most 1.00 × | PASS |  |  |
| Board views built per cursor key (j, k, h, l) | 0.00 × | at most 0.00 × | PASS |  |  |
| Frames that built more tiles than fit (plus 2 per column) | 0.00 | at most 0.00 | PASS |  | 264 frames, at most 58 tiles built in one |
| `tasktrail -f <id>`, median of 20 | 3.41 ms |  | recorded |  |  |
| One card added through the CLI (200 adds), p95 | 21.9 ms | under 200 ms | PASS |  |  |
| After the adds: until the daemon's git checks are done | 0.01 s |  | recorded |  | up to 0 processes under the daemon at once |
| Daemon memory, project open, idle | 87.6 MB | under 80.0 MB | FAIL |  |  |
| TUI memory | 86.6 MB | under 100 MB | PASS |  |  |
| Daemon CPU, idle 120 s (% of one core) | 0.02 % | under 0.50 % | PASS |  |  |
| TUI CPU, idle (% of one core) | 0.00 % |  | recorded |  |  |
| Daemon CPU while one Worker streams (% of one core) | 0.27 % |  | recorded |  |  |
| TUI CPU while one Worker streams, board open | 1.34 % |  | recorded |  |  |
| Daemon event loop: one event, p99 | 6.47 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 74.0 ms | under 100 ms | PASS |  |  |
| Daemon loop events over 50 ms | 3.00 |  | recorded |  |  |
| Git processes started on the daemon's loop | 0.00 |  | recorded |  |  |
| Full branch check, start to end (longest) | 241 ms | under 1000 ms | PASS |  | 2 checks |
| CI gate (Linux): key → frame p95 | 21.6 ms | under 30.0 ms | PASS |  |  |
| CI gate (Linux): longest loop event | 74.0 ms | under 250 ms | PASS |  |  |
| `card.json` write, p95 | 0.04 ms | under 5.00 ms | PASS |  |  |
| `boards.json` write, p95 | 0.61 ms | under 20.0 ms | PASS |  |  |
| Daemon reads the project from disk (first open) | 212 ms |  | recorded |  |  |
| Board sent on open: one JSON line | 5.97 MB | under 8.00 MB | PASS |  |  |
| Data folder on disk | 50.9 MB | under 200 MB | PASS |  | 38506 files, 5.2 KB a card |

## Over time

```
daemon MB              ▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇███████████████████████
key ms                 ▂▁▁▁▁▁▁▁▂▁▁▁▁▁▁▁▂▁▃▂▁▂▁▁▁▁▂▁▁▁▁▁▁▁▂▂▂▁▁▁▁▁▁▂▁▁▂▁▂▁▆▄▄▅█▆▆▆▆▆
tui MB                 ▇▇▇▇▇▇▇▇▇▇▇█████████████████████████████████████████████████
```

## Notes

- Seeded 10000 cards in 3.8 s: {"dest:dev": 1500, "planning": 1500, "ready": 500, "review": 500, "todo": 6000}
- Loop events over 50 ms: 3; the longest: ProjectFound 74 ms, Merge 65 ms, ProjectFound 57 ms.
- Longest event on the daemon's loop: ProjectFound (74.0 ms).

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 9397e36. Before the run: CPU 0% busy, 16.3 GB of 16.9 GB free.

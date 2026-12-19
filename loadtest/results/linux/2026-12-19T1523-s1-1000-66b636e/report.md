# S1: The board at 1000 cards

1000 cards · commit 66b636e · 2026-12-19T1523 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 404 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**10 pass, 6 fail**, 9 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| Start → board, daemon not running | 62.8 ms | under 2000 ms | PASS |  | 10,000-card mark |
| Start → board, daemon running | 57.0 ms | under 500 ms | PASS |  | 10,000-card mark |
| Key → frame on the board, p95 (all keys) | 9.96 ms | under 16.0 ms | PASS |  |  |
| Key → frame on the board, max | 12.6 ms | under 50.0 ms | PASS |  |  |
| Moving the selection (j, k, h, l), p95 | 9.96 ms | under 16.0 ms | PASS |  |  |
| Typing a filter, per letter, p95 | 12.6 ms | under 16.0 ms | PASS |  |  |
| In the TUI: handling a key, p95 | 3.98 ms |  | recorded |  |  |
| In the TUI: building the board view once, p95 | 1.67 ms |  | recorded |  |  |
| In the TUI: drawing a frame, p95 | 5.76 ms |  | recorded |  |  |
| Board views built per key press | 4.02 × |  | recorded |  |  |
| `tasktrail -f <id>`, median of 20 | 2.28 ms |  | recorded |  |  |
| One card added through the CLI (200 adds), p95 | 1078 ms | under 200 ms | FAIL |  |  |
| Daemon memory, project open, idle | 213 MB | under 80.0 MB | FAIL |  |  |
| TUI memory | 17.2 MB | under 100 MB | PASS |  |  |
| Daemon CPU, idle 120 s (% of one core) | 5.78 % | under 0.50 % | FAIL |  |  |
| TUI CPU, idle (% of one core) | 0.00 % |  | recorded |  |  |
| Daemon CPU while one Worker streams (% of one core) | 5.75 % |  | recorded |  |  |
| TUI CPU while one Worker streams, board open | 3.13 % |  | recorded |  |  |
| Daemon event loop: one event, p99 | 123 ms | under 20.0 ms | FAIL |  |  |
| Daemon event loop: one event, max | 715 ms | under 100 ms | FAIL |  |  |
| `card.json` write, p95 | 0.40 ms | under 5.00 ms | PASS |  |  |
| `boards.json` write, p95 | 79.8 ms | under 20.0 ms | FAIL |  |  |
| Daemon reads the project from disk (first open) | 14.8 ms |  | recorded |  |  |
| Board sent on open: one JSON line | 0.62 MB | under 8.00 MB | PASS |  |  |
| Data folder on disk | 5.54 MB | under 200 MB | PASS |  | 4468 files, 5.7 KB a card |

## Over time

```
daemon MB              ▂▂▂▂▂▂▂▂▂▂▂▃▄▅▅▆▆▆▇▇▇▇███████████████████████████████████████
key ms                 ▆▆▇▅▅▅▆▆▆▅▄▆▅▇▆▆▆▇▅▆▆▅▆▆▅▅▇▅▅▅▅▆▇▅▇▇▆▅▆▆▆▆▇▅▆▇█▅▅▅▄█▃▄█▄▄▆▆▆
tui MB                 █████████████████████████████████████████████████████████████
```

## Notes

- Seeded 1000 cards in 2.8 s: {"dest:dev": 150, "planning": 150, "ready": 50, "review": 50, "todo": 600}
- Longest event on the daemon's loop: Work (714.8 ms).

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 66b636e. Before the run: CPU 3% busy, 16.5 GB of 16.9 GB free.

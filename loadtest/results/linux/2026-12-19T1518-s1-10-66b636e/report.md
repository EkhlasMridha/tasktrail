# S1: The board at 10 cards

10 cards · commit 66b636e · 2026-12-19T1518 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 316 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**16 pass, 0 fail**, 9 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| Start → board, daemon not running | 31.2 ms | under 300 ms | PASS |  |  |
| Start → board, daemon running | 29.2 ms | under 100 ms | PASS |  |  |
| Key → frame on the board, p95 (all keys) | 1.38 ms | under 16.0 ms | PASS |  |  |
| Key → frame on the board, max | 10.5 ms | under 50.0 ms | PASS |  |  |
| Moving the selection (j, k, h, l), p95 | 1.31 ms | under 16.0 ms | PASS |  |  |
| Typing a filter, per letter, p95 | 9.74 ms | under 16.0 ms | PASS |  |  |
| In the TUI: handling a key, p95 | 0.10 ms |  | recorded |  |  |
| In the TUI: building the board view once, p95 | 0.03 ms |  | recorded |  |  |
| In the TUI: drawing a frame, p95 | 0.88 ms |  | recorded |  |  |
| Board views built per key press | 4.02 × |  | recorded |  |  |
| `tasktrail -f <id>`, median of 20 | 2.03 ms |  | recorded |  |  |
| One card added through the CLI (200 adds), p95 | 24.2 ms | under 200 ms | PASS |  |  |
| Daemon memory, project open, idle | 10.1 MB | under 15.0 MB | PASS |  |  |
| TUI memory | 10.4 MB | under 30.0 MB | PASS |  |  |
| Daemon CPU, idle 120 s (% of one core) | 0.02 % | under 0.50 % | PASS |  |  |
| TUI CPU, idle (% of one core) | 0.00 % |  | recorded |  |  |
| Daemon CPU while one Worker streams (% of one core) | 0.20 % |  | recorded |  |  |
| TUI CPU while one Worker streams, board open | 1.18 % |  | recorded |  |  |
| Daemon event loop: one event, p99 | 1.30 ms | under 20.0 ms | PASS |  |  |
| Daemon event loop: one event, max | 23.9 ms | under 100 ms | PASS |  |  |
| `card.json` write, p95 | 0.43 ms | under 5.00 ms | PASS |  |  |
| `boards.json` write, p95 | 1.81 ms | under 20.0 ms | PASS |  |  |
| Daemon reads the project from disk (first open) | 0.30 ms |  | recorded |  |  |
| Board sent on open: one JSON line | 0.03 MB | under 8.00 MB | PASS |  |  |
| Data folder on disk | 0.42 MB | under 200 MB | PASS |  | 649 files, 42.5 KB a card |

## Over time

```
daemon MB              ▆▆▆▆▆▆▆▆▆▆▆▆▆▆▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇▇████████████████████
key ms                 ▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▃▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▂▇▂▂█▂▂▂▂▂
tui MB                 ▇▇▇▇▇▇▇▇▇▇▇▇▇███████████████████████████████████████████████
```

## Notes

- Seeded 10 cards in 2.8 s: {"dest:dev": 1, "planning": 1, "ready": 0, "review": 0, "todo": 8}
- Longest event on the daemon's loop: Work (23.9 ms).

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 66b636e. Before the run: CPU 1% busy, 16.5 GB of 16.9 GB free.

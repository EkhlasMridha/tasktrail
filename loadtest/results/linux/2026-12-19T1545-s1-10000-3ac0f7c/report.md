# S1: The board at 10000 cards

10000 cards · commit 3ac0f7c · 2026-12-19T1545 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 1576 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**6 pass, 10 fail**, 10 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| Start → board, daemon not running | 523 ms | under 2000 ms | PASS |  |  |
| Start → board, daemon running | 527 ms | under 500 ms | FAIL |  |  |
| Key → frame on the board, p95 (all keys) | 261 ms | under 16.0 ms | FAIL |  |  |
| Key → frame on the board, max | 371 ms | under 50.0 ms | FAIL |  |  |
| Moving the selection (j, k, h, l), p95 | 239 ms | under 16.0 ms | FAIL |  |  |
| Typing a filter, per letter, p95 | 147 ms | under 16.0 ms | FAIL |  |  |
| In the TUI: handling a key, p95 | 123 ms |  | recorded |  |  |
| In the TUI: building the board view once, p95 | 59.2 ms |  | recorded |  |  |
| In the TUI: drawing a frame, p95 | 144 ms |  | recorded |  |  |
| Board views built per key press | 4.00 × |  | recorded |  |  |
| `tasktrail -f <id>`, median of 20 | 4.21 ms |  | recorded |  |  |
| One card added through the CLI (50 adds), p95 | 866 ms | under 200 ms | FAIL |  |  |
| After the adds: until the daemon's git checks are done | 1195 s |  | recorded |  | up to 165 processes under the daemon at once |
| Daemon memory, project open, idle | 662 MB | under 80.0 MB | FAIL |  |  |
| TUI memory | 75.6 MB | under 100 MB | PASS |  |  |
| Daemon CPU, idle 120 s (% of one core) | 6.06 % | under 0.50 % | FAIL |  |  |
| TUI CPU, idle (% of one core) | 0.00 % |  | recorded |  |  |
| Daemon CPU while one Worker streams (% of one core) | 5.87 % |  | recorded |  |  |
| TUI CPU while one Worker streams, board open | 22.4 % |  | recorded |  |  |
| Daemon event loop: one event, p99 | 28.6 ms | under 20.0 ms | FAIL |  |  |
| Daemon event loop: one event, max | 1486 ms | under 100 ms | FAIL |  |  |
| `card.json` write, p95 | 2.51 ms | under 5.00 ms | PASS |  |  |
| `boards.json` write, p95 | 16.9 ms | under 20.0 ms | PASS |  |  |
| Daemon reads the project from disk (first open) | 158 ms |  | recorded |  |  |
| Board sent on open: one JSON line | 5.90 MB | under 8.00 MB | PASS |  |  |
| Data folder on disk | 50.9 MB | under 200 MB | PASS |  | 38506 files, 5.2 KB a card |

## Over time

```
daemon MB              ▂▂▂▂▇███████████████████████████████████████████████████████
key ms                 ▄▄▄▄▄▄▄▄▄▄▄▄▅▅▆▇▅▆▅▄▅▇▄▄▅▆▄▆▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▆▄▄▄▄▅▅▅▃▂▃▄▃▄██▇
tui MB                 ████████████████████████████████████████████████████████████
```

## Notes

- Seeded 10000 cards in 3.5 s: {"dest:dev": 1500, "planning": 1500, "ready": 500, "review": 500, "todo": 6000}
- Longest event on the daemon's loop: Merge (1485.7 ms).

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 3ac0f7c. Before the run: CPU 5% busy, 16.4 GB of 16.9 GB free.

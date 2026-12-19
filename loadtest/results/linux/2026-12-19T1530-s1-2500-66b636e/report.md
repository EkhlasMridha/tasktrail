# S1: The board at 2500 cards

2500 cards · commit 66b636e · 2026-12-19T1530 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 414 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**7 pass, 9 fail**, 9 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| Start → board, daemon not running | 141 ms | under 2000 ms | PASS |  | 10,000-card mark |
| Start → board, daemon running | 131 ms | under 500 ms | PASS |  | 10,000-card mark |
| Key → frame on the board, p95 (all keys) | 28.1 ms | under 16.0 ms | FAIL |  |  |
| Key → frame on the board, max | 43.9 ms | under 50.0 ms | PASS |  |  |
| Moving the selection (j, k, h, l), p95 | 28.2 ms | under 16.0 ms | FAIL |  |  |
| Typing a filter, per letter, p95 | 21.5 ms | under 16.0 ms | FAIL |  |  |
| In the TUI: handling a key, p95 | 12.4 ms |  | recorded |  |  |
| In the TUI: building the board view once, p95 | 5.59 ms |  | recorded |  |  |
| In the TUI: drawing a frame, p95 | 17.4 ms |  | recorded |  |  |
| Board views built per key press | 4.03 × |  | recorded |  |  |
| `tasktrail -f <id>`, median of 20 | 2.42 ms |  | recorded |  |  |
| One card added through the CLI (200 adds), p95 | 922 ms | under 200 ms | FAIL |  |  |
| Daemon memory, project open, idle | 587 MB | under 80.0 MB | FAIL |  |  |
| TUI memory | 26.8 MB | under 100 MB | PASS |  |  |
| Daemon CPU, idle 120 s (% of one core) | 4.53 % | under 0.50 % | FAIL |  |  |
| TUI CPU, idle (% of one core) | 0.00 % |  | recorded |  |  |
| Daemon CPU while one Worker streams (% of one core) | 5.84 % |  | recorded |  |  |
| TUI CPU while one Worker streams, board open | 6.11 % |  | recorded |  |  |
| Daemon event loop: one event, p99 | 196 ms | under 20.0 ms | FAIL |  |  |
| Daemon event loop: one event, max | 683 ms | under 100 ms | FAIL |  |  |
| `card.json` write, p95 | 0.39 ms | under 5.00 ms | PASS |  |  |
| `boards.json` write, p95 | 49.7 ms | under 20.0 ms | FAIL |  |  |
| Daemon reads the project from disk (first open) | 38.1 ms |  | recorded |  |  |
| Board sent on open: one JSON line | 1.50 MB | under 8.00 MB | PASS |  |  |
| Data folder on disk | 13.3 MB | under 200 MB | PASS |  | 10273 files, 5.5 KB a card |

## Over time

```
daemon MB              ▁▁▁▁▁▁▁▁▁▁▁▃▄▄▅▅▅▆▆▆▇▇███████████████████████████████████████
key ms                 ▄▄▄▄▄▅▅▄▄▆▆▆▅▄▄▇▄▅▄▅▆▇▅▅▄▄▄▄▅▅▅▅▅▅▅▅▄▅▅▄▅▅▅▅▅▅▅▆▅▆▇▄▃▄▅▄▄▅▅█
tui MB                 ▇▇▇▇▇▇███████████████████████████████████████████████████████
```

## Notes

- Seeded 2500 cards in 2.8 s: {"dest:dev": 375, "planning": 375, "ready": 125, "review": 125, "todo": 1500}
- Longest event on the daemon's loop: ProjectFound (683.5 ms).

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 66b636e. Before the run: CPU 1% busy, 16.4 GB of 16.9 GB free.

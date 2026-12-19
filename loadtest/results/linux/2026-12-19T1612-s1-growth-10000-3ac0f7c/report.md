# S1-GROWTH: The board's growth with its size

10000 cards · commit 66b636e · 2026-12-19T1518 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 316 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**0 pass, 1 fail**, 35 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| 10 cards: key p95 | 1.38 ms |  | recorded |  |  |
| 10 cards: board warm | 29.2 ms |  | recorded |  |  |
| 10 cards: board cold | 31.2 ms |  | recorded |  |  |
| 10 cards: board view build | 0.03 ms |  | recorded |  |  |
| 10 cards: CLI add p95 | 24.2 ms |  | recorded |  |  |
| 10 cards: TUI memory | 10.4 MB |  | recorded |  |  |
| 10 cards: daemon memory | 10.1 MB |  | recorded |  |  |
| 1000 cards: key p95 | 9.96 ms |  | recorded |  |  |
| 1000 cards: board warm | 57.0 ms |  | recorded |  |  |
| 1000 cards: board cold | 62.8 ms |  | recorded |  |  |
| 1000 cards: board view build | 1.67 ms |  | recorded |  |  |
| 1000 cards: CLI add p95 | 1078 ms |  | recorded |  |  |
| 1000 cards: TUI memory | 17.2 MB |  | recorded |  |  |
| 1000 cards: daemon memory | 213 MB |  | recorded |  |  |
| 2500 cards: key p95 | 28.1 ms |  | recorded |  |  |
| 2500 cards: board warm | 131 ms |  | recorded |  |  |
| 2500 cards: board cold | 141 ms |  | recorded |  |  |
| 2500 cards: board view build | 5.59 ms |  | recorded |  |  |
| 2500 cards: CLI add p95 | 922 ms |  | recorded |  |  |
| 2500 cards: TUI memory | 26.8 MB |  | recorded |  |  |
| 2500 cards: daemon memory | 587 MB |  | recorded |  |  |
| 5000 cards: key p95 | 53.4 ms |  | recorded |  |  |
| 5000 cards: board warm | 262 ms |  | recorded |  |  |
| 5000 cards: board cold | 270 ms |  | recorded |  |  |
| 5000 cards: board view build | 11.1 ms |  | recorded |  |  |
| 5000 cards: CLI add p95 | 1307 ms |  | recorded |  |  |
| 5000 cards: TUI memory | 43.8 MB |  | recorded |  |  |
| 5000 cards: daemon memory | 1153 MB |  | recorded |  |  |
| 10000 cards: key p95 | 261 ms |  | recorded |  |  |
| 10000 cards: board warm | 527 ms |  | recorded |  |  |
| 10000 cards: board cold | 523 ms |  | recorded |  |  |
| 10000 cards: board view build | 59.2 ms |  | recorded |  |  |
| 10000 cards: CLI add p95 | 866 ms |  | recorded |  |  |
| 10000 cards: TUI memory | 75.6 MB |  | recorded |  |  |
| 10000 cards: daemon memory | 662 MB |  | recorded |  |  |
| Largest board's key p95 ÷ the small board's | 190 × | under 2.00 × | FAIL |  |  |

## Notes

- Each size against the 10-card board. PLAN-33 33.3.5: 10,000 cards no more than 2× the 10-card time for any key.

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 66b636e. Before the run: CPU 1% busy, 16.5 GB of 16.9 GB free.

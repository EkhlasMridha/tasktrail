# S0: Baseline: 10 cards, nothing running

10 cards · commit da7a5bf · 2026-12-19T1925 · linux 4 cores, 15.7 GB · release build · 3 run(s) · 369 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**5 pass, 0 fail**, 1 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| Key → screen through the daemon (bench), p95 | 1.30 ms | under 16.0 ms | PASS | 1.30–1.50 |  |
| Start → board, daemon running (10 cards) | 25.7 ms | under 100 ms | PASS | 24.2–30.9 |  |
| Daemon memory, idle, board open | 10.8 MB | under 15.0 MB | PASS | 10.8–11.1 |  |
| TUI memory, 10 cards | 9.20 MB | under 30.0 MB | PASS | 9.14–9.58 |  |
| Daemon CPU, idle (% of one core) | 0.03 % | under 0.50 % | PASS | 0.02–0.03 |  |
| TUI CPU, idle (% of one core) | 0.00 % |  | recorded | 0.00–0.00 |  |

## Notes

- tasktrail bench:
```
connect to daemon (already running): 0.3 ms
key → screen update (80 keys): median 1.0 ms, p95 1.3 ms, max 1.9 ms   (target < 16 ms)
printed 3000 lines in 18.7 ms
daemon memory: 0.0 MB before the session, 0.0 MB with it   (targets: idle < 15 MB)
one session with 3000 lines of output: +0.0 MB   (target < 5 MB)
reattach (full 120x40 screen, 2835 bytes): 0.3 ms   (target < 50 ms)
session stopped; the daemon exits by itself once nothing runs and no window is open
```

Machine: Intel(R) Xeon(R) Processor @ 2.10GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at da7a5bf. Before the run: CPU 0% busy, 16.5 GB of 16.9 GB free.

# S5: A restart in the middle: 10 running, 40 waiting

10000 cards · commit 3ac0f7c · 2026-12-19T1633 · linux 4 cores, 15.7 GB · release build · 1 run(s) · 83 s

> Not Shimul's PC: the pass marks are for the Core i9 / 16 GB Windows PC, so a PASS or FAIL here is indicative only. Compare Linux runs with earlier Linux runs (`tasktrail-load compare`).

**8 pass, 4 fail**, 1 recorded.

| What | Number | Pass mark | Result | Spread | Note |
|---|---|---|---|---|---|
| clean: board back on screen after the restart | 0.26 s | under 3.00 s | PASS |  |  |
| clean: the running agents resumed | no | yes | FAIL |  | 3 of 10 back; 15 s after the restart |
| clean: the waiting tasks still wait | yes | yes | PASS |  | 40 of 40 |
| clean: no card lost or doubled | yes | yes | PASS |  | 0 lost, 0 doubled |
| clean: no second worktree for any card | yes | yes | PASS |  | 50 worktrees for 50 cards |
| clean: the queue kept its first-come order (pick 7) | no | yes | FAIL |  | 33 compared |
| killed: board back on screen after the restart | 0.24 s | under 3.00 s | PASS |  |  |
| killed: the running agents resumed | no | yes | FAIL |  | 4 of 10 back; 15 s after the restart |
| killed: the waiting tasks still wait | yes | yes | PASS |  | 40 of 40 |
| killed: no card lost or doubled | yes | yes | PASS |  | 0 lost, 0 doubled |
| killed: no second worktree for any card | yes | yes | PASS |  | 50 worktrees for 50 cards |
| killed: the queue kept its first-come order (pick 7) | no | yes | FAIL |  | 34 compared |
| Errors in the daemon's log | 0.00 |  | recorded |  |  |

## Notes

- clean: before the stop, 10 running and 40 waiting.
- killed: before the stop, 10 running and 40 waiting.

Machine: Intel(R) Xeon(R) Processor @ 2.30GHz (6.18.44-fc-v3140), linux, TaskTrail 1.1.0 (dev build) at 3ac0f7c. Before the run: CPU 3% busy, 16.3 GB of 16.9 GB free.

# Host image archive budget

[State chart](archive-budget.svg)

A writer has verified a two-unit archive. The store holds three one-unit archives
in known recency order and has a three-unit budget. A second process can read
the oldest archive. A recorded run or retained graph can reference any active
old archive. TLC 1.7.4 explores 168 distinct states. With reader protection
disabled, `Safe` fails when the writer retires archive 1 during its import.

| Model actions | Runtime boundary in `provider/image_ensure.rs` |
| --- | --- |
| Read, FinishRead | The loader takes a shared receipt flock before dropping the cache lease and keeps it until import and the recency update finish. |
| Plan, Retire | With the cache lease and worker mutex held, `make_archive_room` acquires the graph inventory lease, checks graph references and reader locks, and orders eligible receipts by modification time and path. It checks that the entire incoming archive can fit before retiring any victim. |
| Unlink, Clear, Crash, Recover | Retirement renames the victim directory out of the active inventory. A process may exit with either, both or neither retired file present. The next cache lease holder removes the remaining known files. Usage comes from complete active entries. |
| Publish | Rename the verified staged directory into the cache under the same cache lease and worker mutex. |

The Rust tests exercise byte and slot limits, reference by image ID and digest,
an interrupted unlink and simultaneous imports in separate processes. The model
uses fixed recency ranks and permits process death before publication. It
abstracts acquiring the graph lease and verifying the complete reference scan.
It omits physical disk exhaustion, OS crash durability, registry transfer,
in-process staging reservations and guest behavior. No fairness is assumed.

# Reopening an enrolled volume on a later boot

The original enrollment belongs to boot 1. `Preserve` requires every new run
to use the current boot, keeps the original enrollment unchanged and forbids
success with missing or changed evidence. Success here means the retained
read passed. It does not grant a mount or prove application readiness.

| Model action | Source in `packages/runtime-core/src/provider/graph/native/` | What must hold |
| --- | --- | --- |
| `Select` | `persistent_data/engine.rs` selects the owner. `engine/witnessed.rs` checks `binding_for_guest`. `runtime.rs` checks `prior_data_retired`. | Same pool owner and disk, matching enrollment boot with a complete saved tool, exact volume identity, all prior consumers removed and no pending call. |
| `Reserve` | `runtime.rs` builds the preparing receipt. `journal.rs` validates its data references. | The new reference uses the current boot. |
| `Pin` | `persistent_data/enrollment/witnessed.rs` opens the existing slot, checks the file and acquires the retained read proof again. | The original bytes stay on disk. A missing enrollment receipt after selection refuses the read. |
| `Inspect`, `Verify`, `Close` | `verify_current` and `fresh` check the installed helper's observations and the locked record. | The live root and marker match. The lease, file identity and contents are still current. |
| `RetireAndBoot` | `journal.rs` requires every resource to be removed for a removed receipt. | The next attempt starts only after confirmed retirement. This abstracts an intervening successful run and clean stop. |

The finite instance has one volume, one original owner, two later boots,
one aggregate prior consumer and at most one persistent fault. `LoseEvidence`
allows history to change before pinning and a failed root, marker, lease or
record check before its final observation. The provider mutation lease
excludes other supported writers. An interrupted earlier operation appears
as a pending call, an unfinished consumer or missing proof. No fairness or
unbounded progress is assumed.

TLC 1.7.4 on Java 17, two workers, exhausts 100 states from 11 initial states.
The disk, pool, origin, consumer, pending, birth, root, witness, lease, record
and pin controls must reach a bad verified state. The stale and rewrite
controls change a boot identity. The reachability control must violate
`ReopenedTwice` on boot 3 with the original enrollment still on boot 1.

The Rust regressions
`reopening_witnessed_storage_requires_retired_original_on_the_same_disk`
and `later_boot_verifies_the_original_pinned_witness_without_rewriting_or_reseeding`
exercise saved journals, the locked owner and an injected transport.
The model cannot establish filesystem durability, exclude external disk
writers or whole-root clones, recover an interrupted live run, or prove real
VM or database continuity. Those require separate checks.

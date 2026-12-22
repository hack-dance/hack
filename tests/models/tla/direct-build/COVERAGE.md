# Starting a Direct VM from a Dockerfile

An image can survive the command that built it. Hack needs a verified
build receipt and a matching imported disk before it can reuse the image.
A stopped project can rebuild a missing disk. A running project cannot
replace its selection during restart.

## Source transitions

| Model step | Implementation |
| --- | --- |
| `Select` | `selectDirect` in `src/backends/native-direct-project.ts` checks the project's eligibility. `preflight` and `select` in `packages/runtime-core/src/provider/direct_project/mod.rs` distinguish a fresh negative answer from an error. A capability response alone cannot enroll a Dockerfile. |
| `Lookup`, `Choose` | `Builds::admit`, `Builds::current` and `Batch::resolve` in `provider/image_build/direct.rs` separate a new context over the Direct limit from a changed input. A live request must match its receipt. A cold request resolves bases and checks the projection in `direct_project/images.rs`. |
| `Boot`, `Solve` | `image_build/direct/worker.rs` checks the staged input, runs one foreground VM and waits for exit. `packages/hack-vm-agent/src/oci_build.rs` stops the worker and syncs its output before publishing completion. |
| `Inspect`, `Publish` | `completed` validates the export report. `import_build` checks the archive's manifest and config through `hack-image-store`, verifies the disk and defaults, and records the projection under its lock. Only then can `Batch::resolve` publish a build receipt. |
| `Interrupt`, `Restore` | If the command exits after import but before publishing a receipt, a retry can use an existing matching receipt for the restored disk. Otherwise it has to build again. A disk alone cannot supply a missing build receipt. |
| `Verify`, `Disk`, `Source` | `launch` checks a live execution identity, the full image plan and finally the selected inputs before saving launch intent and calling `stack::start`. The model combines execution and disk failures into one refusal before the final source check. |

## Checks and limits

`Preserve` requires an explicit negative answer for pool selection by a
fresh project. It excludes live builds and reuse of missing or stale
outputs. A new import requires confirmed exit and matching evidence. A
launch requires an intact selection, verified disks and unchanged inputs.

TLC 1.7.4 on Java 17 with two workers and a 512 MiB heap explores 584
distinct states for one project, one build, at most one interrupted
publication and one final change. Fifteen fault controls remove individual
checks. Four reachability controls show fresh fallback, live restart
without a worker, rebuilding after an interruption and reusing a restored
disk with a matching earlier receipt.

The model treats a completed receipt rename as atomic. It assumes the
project and build locks serialize their respective writes. It represents
a verification result as one outcome, so it cannot establish digest
correctness, archive parsing, device isolation, filesystem durability,
fair scheduling or behavior after a second crash.

The runtime regressions include
`only_fresh_builds_may_select_the_pool_for_the_direct_context_limit`,
`selected_source_must_stay_fresh_and_live_reuse_never_fetches_or_rebuilds`
and `cold_cache_repairs_only_missing_projections_and_preserves_surviving_proofs`.
The image store exercises missing and malformed cache entries and checks
both archive formats in `exported_image_pins_are_checked_before_store_mutation`.
Real Dockerfile solves and service launches require separate VM tests.

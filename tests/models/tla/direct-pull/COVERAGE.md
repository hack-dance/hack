# Refreshing a tag before a Direct VM starts

A successful host pull makes the verified image available to a later
offline reader while its archive remains valid. A tag names a selection.
It cannot establish that the archive is intact or a guest has the image.

| Step | What the code does |
| --- | --- |
| `Check`, `Fail` | [Host image acquisition](../../../../packages/runtime-core/src/provider/image_ensure.rs) calls `TagResolution::confirm` even without a guest. It verifies the selected digest, platform, configuration and archive before publishing the tag. An earlier failure preserves the original selection. |
| `Write`, `Retry` | [The tag store](../../../../packages/runtime-core/src/provider/image_tag_store.rs) holds the writer lock across verification. A new writer discards a private pending file before staging its own bytes. A retry may receive a different digest. |
| `ReplaceLock`, `Publish`, `Finish` | [The state writer](../../../../packages/runtime-core/src/provider/state.rs) syncs the pending file and rechecks ownership before renaming it. Readers can see the new name before the directory sync or the reply succeeds. |
| `Select`, `Replay` | An offline reader selects from `resolution.json` without taking the tag lock. It can wait for the archive cache and must verify the image it selected, even if the tag has since moved. Missing or invalid bytes give no hit. |

TLC checks one tag and platform, an absent or existing selection, one
forced refresh, one possible retry after an interrupted write and one
offline reader. `Preserve` holds in 542 distinct states. Nine controls
break publication, lock ownership, verification, retry or reader behavior.
Five more reach a first offline hit, the old selection after an interruption,
a successful retry, a visible update after a lost reply and a reader
that finishes with the old image after the tag changes.

The [registry regression](../../../../packages/runtime-core/src/provider/registry_image_test.rs)
`tagged_cache_pull_publishes_only_verified_archives_for_offline_use`
reopens the home, checks the request count during offline reads, corrupts
a refresh and interrupts both a first write and a replacement before rename.
It checks that a retry clears the pending file and publishes the new image.

The model assumes cooperative writers, a stable home and an atomic final
ownership check and rename. It treats archive verification as one result.
It omits lock wait times, competing writers, power loss, file corruption
after validation, other platforms and updates to other tags. It makes
no progress guarantee. [Guest presence](../native-image-presence/COVERAGE.md)
requires a separate check.

# Internal host aliases

[CliComposeAliases](CliComposeAliases.tla) checks one name from discovery
through a management command or a foreground Compose run. TLC explores
844 states to depth 5. The [registry](../../../../scripts/lib/tla-runtime-models.ts)
also checks sixteen negative controls for their specific invariant and witness.

| Contract | Implementation and evidence | Negative controls |
| --- | --- | --- |
| Only a verified, enabled primary contributes aliases. Setting a local value does not require a primary read. Invalid maps cannot be treated as absent. | [Worktree selection](../../../../packages/hack-cli/src/config/environment.rs), [file reads](../../../../packages/hack-cli/src/compose/aliases.rs) and [process tests](../../../../packages/hack-cli/tests/compose_run/aliases.rs) cover opt-outs, invalid local and primary files and redirected paths. | `negative`, `setread`, `local`, `primary` |
| A local entry wins over the project's static value, which wins over the primary. A local null hides both. A generated route can still supply that name. Listing and unsetting ignore static settings. | [Alias resolution](../../../../packages/hack-cli/src/compose/aliases.rs) and [rendering](../../../../packages/hack-cli/src/compose/run/internal/render.rs) apply the layers in order. The process tests compare origins, generated YAML and alias order. | `list`, `precedence`, `override`, `revive`, `route` |
| A missing alias cannot be removed. A successful unset writes a local null with a verified primary directory and deletes the local key otherwise. It never changes a primary file. | [Management commands](../../../../packages/hack-cli/src/compose/aliases/command.rs) reread the selection before publication. The linked checkout test changes the primary again after the removal. | `missing`, `parent`, `delete`, `hide` |
| An observed change or cancellation before the final effect stops the edit or dispatch. An owned request cannot transfer. | [The writer](../../../../packages/hack-cli/src/compose/run/generated.rs) checks inputs before rename. [Run](../../../../packages/hack-cli/src/compose/run.rs) rechecks effective mappings after the dependency probe. Tests reorder local entries and change the primary while the probe runs. | `changed`, `cancelled`, `replay` |

## Bounds and assumptions

One request, one checkout, at most one verified primary, one static
mapping and one matching Caddy route. The model treats discovery, map
validity, cancellation and detected changes as accurate observations.
The final edit represents the intended file contents, including an
unchanged file that needs no rewrite. Ownership starts before directory
creation or any external effect. A changed result does not imply rollback
of earlier work.

The model excludes file parsing, order among different keys, Git identity
checks, filesystem permissions, interruption inside a system call, changes
after the last check and durability after a crash. The [ingress model](../cli-compose-ingress/COVERAGE.md)
covers stack lookups. The [one-off model](../cli-compose-run/COVERAGE.md)
covers later dispatch and cancellation. The [stack tests](../../../../packages/hack-cli/tests/compose_run/ingress.rs)
also exercise a failed aliases-only run with internal DNS disabled.

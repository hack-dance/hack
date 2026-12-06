/**
 * Container, network and volume label namespaces that Hack writes to prove
 * which resources it owns. This list is the single source of truth for those
 * namespaces: every `io.hack*` label key that Hack's TypeScript or the Rust
 * runtime-core writes or verifies starts with one of them, and a test scans
 * both source trees to keep this list complete and free of stale entries.
 *
 * - `io.hack-local.`: native runtime graph ownership (`owner`, `graph`,
 *   `namespace`, `plan`, `kind`, `resource`, `job`, cache and probe labels),
 *   which the runtime-core provider writes and verifies before cleanup, and
 *   `spec`, the container specification digest, checked only when a container
 *   is created (containers made before it existed carry none).
 * - `io.hack.native-config.`: native-config Compose ownership (`version`,
 *   `instance`, `owner`, `generation`, `workload`, `storage`), which the
 *   native-config renderer writes and its generation inventory, route owner
 *   and storage witness verify.
 * - `io.hack.native-file.`: native-config VM file ownership (`owner`,
 *   `generation`, `token`, `role`).
 * - `io.hack.storage-witness.`: native-config storage witness carriers
 *   (`owner`, `generation`, `helper`, `carrier`).
 * - `io.hack.data-backup.`: `hack data export`/`import`. The root key marks
 *   the network-less helper containers (`export` or `import`); `source` on a
 *   volume that `hack data import` created names the backup it restores, so
 *   a rerun can recognize its own interrupted import.
 * - `io.hack.storage-copy.`: `hack config adopt --finish` copy helpers
 *   (`owner`, `target`). `owner` is the adopting project's owner token, read
 *   back before a leftover helper is removed; `target` names the volume the
 *   helper's fenced container name stands for.
 *
 * Engine labels in these namespaces are ownership evidence. Authored Compose
 * declarations are ignored metadata and never copied to Engine resources;
 * native generates and verifies its own labels independently. Runtime-core
 * mirrors this list
 * (`packages/runtime-core/src/project/compose/ownership_labels.rs`) that the
 * same test keeps identical. Add a namespace here, and to the mirror, before
 * writing a label in it.
 */
export const HACK_OWNERSHIP_LABEL_NAMESPACES = [
  "io.hack-local.",
  "io.hack.native-config.",
  "io.hack.native-file.",
  "io.hack.storage-witness.",
  "io.hack.data-backup.",
  "io.hack.storage-copy.",
] as const;

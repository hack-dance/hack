# Qualify a project on the native preview

> Contributor reference: this page documents internal project-qualification procedures for Hack contributors rather than general end-user CLI documentation.

Stable v4.3.1 `hack` uses Compose. Test the native backend on Apple Silicon
macOS through the separate `hack-next` channel.
The [release qualification plan](v5-release-readiness.md)
covers the intended stable default and its fallback. Use native only for
projects you have qualified. Keep running other projects on stable `hack` until
each project's actual workflow passes on native. Publishing a prerelease or passing hosted CI does not establish application
compatibility, lower resource use or whole-product readiness.

## No forced migration

The [version-pinned prerelease installer](candidate-install.md) provides `hack-next`
next to stable `hack`. It does not replace your stable `hack`, edit PATH, convert
projects, move volumes, enable DNS or trust, or start a VM. On the default native
backend, prerelease homes and stable state are separate; an explicit Compose test
uses your own Hack home. Do not alias `hack` to `hack-next` as a rollout step.

Current managers reuse the receipt-owned native and CLI homes on upgrade.
Older installations can have separate homes. Check the selected home and
verify data through the application on both versions. Selecting another
version does not migrate application data.
Returning to stable selects the existing stable environment, not a conversion of
native disks into Docker volumes. Verify retained data through the owning version
before calling a rollback successful.

Configuration migration is also separate from engine and data migration.
`config validate` checks authored input; `config plan` inspects binding completeness
without decrypting or starting workloads. `config import --dry-run` previews bounded
legacy mappings without writing a draft. `config adopt --dry-run` previews explicit
Compose adoption; actual adoption, recovery and rollback have their own ownership
and stopped-instance requirements. See the [command reference](../reference/cli.md#hack-config-import).
These commands do not establish that an arbitrary project can run natively.

## Expand one project at a time

1. Install an explicit published version in a separate prerelease root. Verify its
   source revision, checksums and signatures using the installer. Record version,
   source, host, selected home and project; keep secret values out of the receipt.
2. Use a disposable project with synthetic data first. Prepare its provider through
   the [native preview guide](native-candidate.md), with admitted storage and an explicitly
   approved source share and network policy. A refused guard is a result to inspect,
   not permission to change host security, erase evidence or raise resource limits.
   Test the backend the project will use. On Apple Silicon macOS, `hack-next` defaults to native.
   `HACK_RUNTIME_BACKEND=compose hack-next` runs the same prerelease on Compose with
   your own Hack home, so global routing, DNS and CA trust are checked too. See
   [Test both backends](candidate-install.md#test-both-backends), including why
   stable `hack` must not run against the same home at the same time. For a Compose
   run, use the order in
   [Stop stable hackd before a Compose run](candidate-install.md#stop-stable-hackd-before-a-compose-run):
   stable `hack global up`, then any stable `hack doctor` or `hack doctor --fix`,
   then `hack daemon stop`, then confirm `pgrep -fl "hack daemon start"` prints
   nothing; the guide gives the remedy when it lists a process. Keep the project's
   `.hack/.internal/` directory out of Git.
3. Exercise the project's supported command form: foreground start, readiness,
   status, finite logs, noninteractive exec, retaining stop and restart. Exercise
   one-off run only where admitted. For an authored project, check generated public
   runtime metadata and a saved-Ready status observation after the runtime stops.
4. Verify the application itself: browser sign-in, assets, data-backed pages and
   an application marker written before stop and read after restart. A health
   endpoint alone is insufficient. Test the explicit branch/worktree and environment
   selection the project uses.
5. Verify interrupted startup, refused ownership and recovery preserve data. Record
   what was tested and what remains untested. Qualify an actual backup/restore before
   moving valuable data; software selection alone is not data recovery.
6. Expand to a noncritical internal project, then routine work for that qualified
   project. Keep other projects on stable `hack` (Compose) until their own acceptance passes. Client
   repositories and shared host services require their separately scoped rollout.

## Check the app on each engine

Use the same project revision and a disposable local database for each run.
Record the installed version, the checkout and the engine that owns the live
services. On Native, distinguish a Direct VM from the shared pool. A requested
backend alone cannot establish which one served a request.

- Open the project's HTTPS route in a browser. Sign in with a local test
  account, save a unique test record and read it back after a reload. Match
  the request to the intended local API. If the project has a mobile client,
  repeat the read and an edit in its supported simulator. Confirm that the
  browser sees the edit. A cached page can still render with the API offline.
- Change a visible label in the disposable checkout. Confirm hot reload,
  restore the original text and confirm the change again. Record any manual
  refresh or restart you needed.
- In the selected worktree, check a nonsecret service setting with `env list`
  and `env explain KEY --service SERVICE --target compose`. Test the setting
  inside the service without printing it. Where supported, try a one-off
  `run` and an interactive `exec`.
  Cancel the foreground command once and check the prompt, echo and exit
  status. Confirm that it ran only once.
- Compare the cold start with a warm start. Read the test record again
  after restart and after a retaining stop and start. Confirm the previous
  version still works with its own data before calling rollback complete.

Keep account details, application logs and screenshots in the project's
private test records. Report unsupported features and skipped checks
separately from passes.

## Know the current boundaries

| Surface | Qualification rule |
| --- | --- |
| Apple Silicon macOS | Supported native preview host; provider and app acceptance remain separate |
| Authored native commands | Foreground `up`/`restart`, owner-mediated `down`, saved `ps`, finite logs, command exec and interactive service shells. A one-off run allows only the service’s read-only environment launcher mount. Source, persistent data and env-file mounts prevent it. See the [exact contract](../reference/native-authored-commands.md) |
| Compose-file native frontend | Has a separate [integration contract](native-candidate.md#frontend-integration-status); do not infer parity between frontends |
| Environment changes | Do not assume changing a target, profile or overlay updates an already admitted graph |
| Secrets | Keep keys and private artifacts out of public evidence. The [paired rotation protocol](../security/env-secret-rotation.md) is a proposal/model, not a production rotation command |
| Agent clients | Use the [capability matrix](../reference/agent-client-capabilities.md); discovery, hooks, MCP loading and UI behavior need distinct evidence for each client |
| Performance and retention | Measure matched workloads and retained disk over repeated cycles; do not infer savings from native execution or a single idle sample |
| Other platforms and retired surfaces | See the explicit [unsupported list](prereleases.md#unsupported-platforms-and-surfaces); these are not prerequisites for qualifying a project |

An unresolved required application failure keeps that project on Compose. Record a
value-free refusal and preserve its owned state for diagnosis. Use ordinary owned
stop commands; do not prune, reset receipts or copy an old prerelease's state into
a new version to make a test pass.

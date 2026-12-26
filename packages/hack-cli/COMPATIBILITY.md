# Rust CLI dispatch inventory

Use [the catalog](commands.jsonl) for syntax and [the dispatcher](src/main.rs)
for execution. The 25 group entries without a handler render help. The
194 callable entries below are grouped by the code that runs after parsing.
Every path appears once. The source column names files under
[the TypeScript commands directory](../../src/commands).

* **Rust** covers 26 entry points. A screen can still call another command.
* **Mixed** covers 120 entries with Rust handling for some inputs. The final
  column summarizes the implemented cases and important transfer conditions.
  See the [handler notes](README.md#dispatch-and-output) for narrower limits.
* **Excluded** covers 48 retained or unsupported entries outside the local
  product. Their current diagnostics and optional handlers transfer too.

| Owner | Command paths after `hack` | TypeScript source | Behavior |
| --- | --- | --- | --- |
| Rust | `version`, `help` | [help](../../src/commands/help.ts), [version](../../src/commands/version.ts) | Clap help and the selected build version. Help for groups uses the same catalog. |
| Rust | `tui` | [tui](../../src/commands/tui.ts) | Ratatui screen and event loop. Path selection can refresh a Compose registration. Named selections retain the registration ID. Classic Compose supports per-service actions after a fresh status check. Adopted Compose can start or restart one retained service after rechecking the generation. Saved and adopted Compose support project controls. A never-started Compose checkout can offer up. Native and adopted streams follow one selected service. With matching guest support, `i` opens a shell bound to the selected Direct VM container. Child commands follow the rows below. |
| Mixed | `up`, `down`, `restart` | [project](../../src/commands/project.ts) | [Startup, restart and shutdown](#startup-restart-and-shutdown) cover Direct VM, existing pool owners and Compose. Storage enrollment, file delivery and some recovery paths still transfer. |
| Mixed | `run`, `exec` | [project](../../src/commands/project.ts), [project-exec-native](../../src/commands/project-exec-native.ts) | [Exec and one-off runs](#exec-and-one-off-runs) cover managed values, interactive terminals, private delivery, detached commands and when a saved launch is required. |
| Mixed | `ps`, `logs` | [project](../../src/commands/project.ts) | [Service status and logs](#service-status-and-logs) cover worktrees, saved services, lifecycle events and live streams. Some log providers and recovery cases still transfer. |
| Mixed | `exec-sessions`, `native setup`, `native prepare-share`, `native recover`, `native temp-aliases`, `native disk-usage` | [native](../../src/commands/native.ts), [exec-sessions](../../src/commands/exec-sessions.ts) | Platform and bundle selection, installed setup, share preparation, recovery, retained sessions, disk use and alias cleanup. Setup handles online, offline and reuse paths, including separate terminal consent for downloads and checkout access. Custom installers, transports and unsupported checkout selections transfer before prompting. |
| Rust | `log-pipe` | [log-pipe](../../src/commands/log-pipe.ts) | Check the input format and output stream before reading stdin. Format each line once on the selected stream. |
| Mixed | `activity`, `daemon logs` | [activity](../../src/commands/activity.ts), [daemon](../../src/commands/daemon.ts) | Read recent actions and daemon logs, including older UTF-16LE logs. Historical activity formats, changing files and daemon tails that exceed the read window can transfer before output. |
| Mixed | `status`, `projects`, `autostart list` | [projects](../../src/commands/projects.ts), [autostart](../../src/commands/autostart.ts) | [Project status and listings](#project-status-and-listings) cover registered checkouts, branches, daemon observations and saved instances. Pool observations and some recovery cases still transfer. |
| Mixed | `autostart add`, `autostart remove`, `autostart pause`, `autostart resume`, `autostart run` | [autostart](../../src/commands/autostart.ts) | Machine and project marker updates, engine wait, per-boot claims, input and path checks, live service inspection, and unattended starts from local images. Ambiguous selectors and legacy repair can transfer. |
| Mixed | `project owner show`, `project target`, `project task list`, `project task inspect` | [project-target](../../src/commands/project-target.ts), [project-task](../../src/commands/project-task.ts) | Exact checkout and task pins. Mixed input families, dynamic configuration or unsupported recipes transfer. |
| Mixed | `service add` | [service](../../src/commands/service.ts) | Catalog preview and save against the same selected Compose file, revision and layer lock. Candidates use the activated registry and leave the caller’s registration unchanged. Checkout aliases use the physical file lock and repeat discovery before saving. Unresolved selections and overrides still transfer before taking the lock. |
| Mixed | `files ls`, `files cat`, `internal extra-hosts set`, `internal extra-hosts unset`, `internal extra-hosts list` | [files](../../src/commands/files.ts), [internal](../../src/commands/internal.ts) | Files respect project and candidate engine selection before reading a replica. Internal commands manage aliases. External inputs, lifecycle journals and uncertain launch records transfer. |
| Mixed | `config get`, `config set`, `config validate`, `config plan` | [config](../../src/commands/config.ts), [config-validate](../../src/commands/config-validate.ts), [config-plan](../../src/commands/config-plan.ts) | Typed global and project reads and writes, standard installation and project engine selection, Compose settings and prerequisites, native compilation. Authored plans reject provider fields outside the compiler metadata protocol, including hook targets. Unsafe paths, adoption in progress and some compiler overrides transfer. |
| Mixed | `config show` | [config-editor](../../src/commands/config-editor.ts) | Editor snapshots for Compose projects, worktrees and branch overrides with shared revisions and private fields masked. Unreadable layers, unresolved paths and uncommon YAML or routing shapes can transfer. |
| Mixed | `config apply` | [config-editor](../../src/commands/config-editor.ts) | Revision checks, masked source, service, route and layer edits, initial legacy contract and encrypted-file migration. Unusual document shapes, some linked key layouts and external providers can transfer before publication. |
| Mixed | `env list`, `env get`, `env explain`, `env overlay list` | [env](../../src/commands/env.ts) | Layer metadata, materialized names, precedence, file permission warnings, provider names, explicit terminal reveals and single-value reads with file or variable key overrides. List, explain and single-key lookups can read version 1 contracts in place. Invalid YAML diagnostics omit file contents. A single-key lookup keeps its generic error even for an invalid scope or launcher home. Explicit reads resolve one external reference. Cloud shims, custom formats and uncertain ownership can transfer. |
| Mixed | `secrets set`, `secrets get`, `secrets delete` | [secrets](../../src/commands/secrets.ts) | Deadline-bounded Security framework and libsecret calls, hidden input and explicit delete confirmation. Debug output identifies the failing stage without exposing provider output. Unresolved prompt settings can transfer before a provider call. |
| Rust | `env overlay`, `env backend` | [env](../../src/commands/env.ts) | Help panels for the two command groups. |
| Mixed | `env add`, `env set`, `env unset`, `env overlay add` | [env](../../src/commands/env.ts) | Create named overlays and edit canonical format-1 and format-2 layers. Single plain format-1 edits also accept an implicit environment, omitted empty scopes and equivalent YAML mappings when every field and scalar type survives normalization. Legacy global plaintext sets and keychain-disabled unsets support private canonical dotenv files without backend mirroring. Includes bounded stdin, hidden prompts, scope selection, unset confirmation, first keys, worktree adoption and external references. Overlay creation and add can migrate local version 1 contracts. Unsupported backends and noncanonical inputs may transfer before reading. A direct plaintext edit can still repair a standalone layer when the project fails validation. Reading the selected environment reports the invalid project. |
| Mixed | `env hydrate` | [env](../../src/commands/env.ts) | Import plaintext and encrypted batches from stdin, regular files, named pipes and process substitution. Read and validate the batch before a first-use migration. Validate keys, prior ciphertext and locks. Plain version 1 layouts can vary in key order, spacing and quoting if all fields and types survive. Identical batches preserve those bytes. Other special files and unsupported input layouts transfer before reading. |
| Mixed | `env protect`, `env materialize` | [env](../../src/commands/env.ts) | Inventory and protect named entries, including first key creation. Verify a legacy snapshot before replacing its original. Export selected Compose values and private input digests. Before replacing a legacy dotenv without a contract or receipt, compare it with the base global values. Ambiguous syntax and uncertain ownership can transfer. |
| Mixed | `env fix-perms`, `env apply`, `env backend status`, `env backend use` | [env](../../src/commands/env.ts) | Tighten file modes, report or select a backend, provision encrypted file keys and restart the selected checkout. Environment, host and secret commands select the candidate home before reading settings. Apply checks the checkout and migration state before re-executing the current CLI. It preserves the login selection for Hack. Unresolved selections can transfer. Restart follows its own backend rules. |
| Mixed | `env exec`, `env shell`, `host ps`, `host exec`, `host shell` | [env](../../src/commands/env.ts), [host-ps](../../src/commands/host-ps.ts) | Shells, supervised foreground execution and host receipts. Offer contract migration at a terminal and honor a decline. Resolve winning external entries once for the selected scope and target before launch. Read supervisor and tmux receipts for primary and linked checkouts. Only owned tmux sessions have group metrics. Legacy zellij journals and background terminal groups transfer. |
| Mixed | `session list`, `session start`, `session stop`, `session attach`, `session exec`, `session panes`, `session capture`, `session tail` | [session](../../src/commands/session.ts) | tmux list, panes, capture, tail, attach, stop, scoped Compose workspace start including up, and exec with private environment delivery. Winning external references are refused before key access. A later plaintext override permits delivery. First use can migrate a local plaintext contract in the registered checkout. Legacy secret storage, linked migrations and unsupported project configurations can transfer. |
| Mixed | `agent init`, `agent onboard` | [agent](../../src/commands/agent.ts) | Shared workspace discovery, inventory, printed prompts, interactive selection, explicit CLI and Cursor handoff. Unresolved project boundaries can transfer. |
| Rust | `agent prime`, `agent patterns` | [agent](../../src/commands/agent.ts) | Retired primer notice and static setup guide. |
| Mixed | `pull` | [project](../../src/commands/project.ts) | Pull Compose images with the requested environment and profiles. Eligible Direct VM projects, including authored image and Dockerfile projects with a matching runtime, refresh the host cache for the selected environment and profiles. Other authored projects reject the legacy command by path or name. With a matching builder, Direct also refreshes external bases of selected Dockerfile targets without a build or VM. A retained Direct pull checks the namespace and current active services independently of launch eligibility. It ignores managed values for removed services and preserves the saved selectors. Verified tags retain their platform and digest for offline startup. Pool images and unresolved first-use inputs can still transfer. A failed lookup never transfers. |
| Mixed | `branch add`, `branch list`, `branch remove`, `branch open` | [branch](../../src/commands/branch.ts) | Use the active registry, track linked Git checkouts separately, warn about unrelated names, edit local branches and open branch hosts. Unsupported settings and ambiguous projects transfer. |
| Mixed | `dev` | [dev](../../src/commands/dev.ts) | Standard runs stay on the host. Candidates resolve the project engine and activate the corresponding home before starting the validated runner with its inherited terminal. Login runs isolate Git configuration. Debug diagnostics for invalid declarations can transfer before launch. |
| Mixed | `open` | [project](../../src/commands/project.ts) | Direct VM project routes, authored Native endpoints, classic Compose route status, installed global Grafana and explicit HTTP(S) targets outside the project. On the Compose backend, authored projects distinguish missing starts, interrupted effects, invalid receipts and saved generations without ingress. Routed generations use only declared URLs whose ownership, sites, service labels and networks agree with the private publication. For container-only adoptions, the reader checks original ownership before reporting a missing route and preserves the rollback instructions for a changed candidate. Default ports use the running proxy identity, matching loopback publications and a bounded connection check. Adoptions with retained routing can still transfer. |
| Mixed | `init` | [project](../../src/commands/project.ts) | Automatic and interactive creation, workspace discovery, manual services and both formats and engines. Compose agent handoff. Interactive Compose updates require confirmation and recheck the project and individual files before writing. Unusual inputs can transfer before prompting. |
| Mixed | `global status`, `global logs`, `global ca`, `global cert` | [global](../../src/commands/global.ts) | Ordinary status on a running local stack, read-only JSON observations, live Compose logs, verified Caddy root export and mkcert. Candidate launches select the configured engine before switching homes. Global Native starts on the standard installation direct users to `hack native setup`. Backend startup, legacy integration settings and missing Mac tools can transfer. |
| Mixed | `global down`, `global logs-reset`, `global authorize` | [global](../../src/commands/global.ts) | Stop logging and Caddy under the shared proxy writer protocol. A terminal must confirm log volume removal against unchanged inputs and Docker identity. Non-Mac authorization reports unsupported. Privileged DNS, remote bridges, Mac authorization and starting an unavailable Docker backend transfer before mutation. |
| Mixed | `global up` | [global](../../src/commands/global.ts) | Local Linux and Mac Compose startup, proxy repair, service readiness, DNS and HTTPS checks, per-home logging including first enablement and generation updates. Mac recovery, login, customized missing assets, conflict repair, custom transports and remote bridges can transfer. |
| Mixed | `global install` | [global](../../src/commands/global.ts) | Install local Linux Compose homes and apply an explicit proxy address on reinstall when the existing file matches a Hack template. Show and confirm the Linux DNS plan on a terminal, or print pending steps in non-interactive mode. Check managed Mutagen and the global session mux before changing networks. Render shared proxy and logging files, ensure networks, check DNS, HTTPS and startup and record successful installation. Read-only Linux and macOS installation plans. Without Docker, check optional tools on both systems and ask before installing missing Homebrew packages. Migrating a restricted address when the setting is missing, custom files, backend activation and macOS proxy installation can transfer. |
| Mixed | `global trust` | [global](../../src/commands/global.ts) | Linux preview, verified CA refresh, system trust instructions and confirmed commands, NSS updates and host bundles. Native and slim modes refuse trust changes. macOS previews compare the export and running Caddy before checking System keychain trust. Actual macOS trust setup can transfer. |
| Mixed | `global dns preview`, `global dns activate`, `global dns deactivate` | [global](../../src/commands/global.ts) | Select the machine engine and suffix, handle usage and platform errors, check a scoped macOS preview and inspect the hack.local route and its shared HTTPS owner. Privileged activation, rollback, non-shared owners and live resolver verification can transfer. |
| Mixed | `usage` | [usage](../../src/commands/usage.ts) | Project, service, container and host process samples, JSON and watch. Ambiguous project registrations, nonstandard Compose layouts and unsupported host command stores can transfer before sampling. |
| Mixed | `projects prune` | [projects](../../src/commands/projects.ts) | Preview missing roots and worktrees. Recheck under the registry lock and verify orphan identities before asking Docker to remove containers. Standard releases handle automatic machine selection. A custom VM transport or unreadable engine settings can still transfer. |
| Mixed | `use` | [use](../../src/commands/use.ts) | Native refusal before changing a remote, checkout target selection, active-copy checks and observed source labels for literal Compose projects. Dynamic names and unsupported project layouts can transfer. Rust refreshes complete Git exclusion blocks. A save with unsupported exclusions transfers before locking or inspecting services. Git discovery for `use` ignores the caller’s repository overrides for both service inspection and exclusions. A transfer keeps that checkout selection. Cancellation and later failures never trigger a retry. |
| Rust | `resources remove` | [resources](../../src/commands/resources.ts) | Review tokens, receipts, checkout history and reference checks. Removal repeats the checks under the project lock. |
| Rust | `resources list` | [resources](../../src/commands/resources.ts) | Compose attachments, launch receipts, retained volumes and Native graph owners. Missing observations stay explicit. |
| Mixed | `commands read`, `commands show`, `commands cancel` | [commands](../../src/commands/commands.ts) | Version 1 journals shared by detached Compose and Direct VM commands. Scoped reads, bounded capture, recovery, retention and verified cancellation. Unresolved project and instance selectors transfer. |
| Mixed | `session` | [session](../../src/commands/session.ts) | Crossterm workspace picker, attached client confirmation and isolated copies. Unsupported mux configuration can transfer before prompting. |
| Mixed | `doctor` | [doctor](../../src/commands/doctor.ts) | [Doctor and Native preflight](#doctor-and-native-preflight) cover installation and project checks. Some repairs and machine checks still transfer. |
| Rust | `daemon` | [daemon](../../src/commands/daemon.ts) | Missing-subcommand usage. |
| Mixed | `daemon status`, `daemon metrics` | [daemon](../../src/commands/daemon.ts) | Read the local API, process, launchd with the system executable and systemd status. Interactive metrics read the local API when global settings disable startup. Interactive metrics reuse a live peer or start a fresh direct daemon in an isolated home. Requests stay with the process that passed the version check. Service-managed startup, stale state and unsupported socket layouts transfer before probing. |
| Mixed | `crash-capture` | [crash-capture](../../src/commands/crash-capture.ts) | Private diagnostic bundle and recovery checklist. Runs this CLI for child checks. Their individual transfer rules still apply. Candidate launches bind the receipt home before capture. Pending candidate selection can transfer before capture. |
| Mixed | `daemon stop`, `daemon clear` | [daemon](../../src/commands/daemon.ts) | Stop direct daemons and verified systemd and launchd jobs, clean untracked listeners and stale files. Other manager states and unsupported homes can transfer. |
| Mixed | `daemon start`, `daemon restart` | [daemon](../../src/commands/daemon.ts) | Direct, systemd and launchd starts, login replay, API verification, stale reconciliation and restart. Linux in-place updates verify the old executable and refuse a later owner. Customized jobs and unsupported homes can transfer. |
| Mixed | `daemon install`, `daemon uninstall` | [daemon](../../src/commands/daemon.ts) | Install and remove the current systemd unit, enable it, hand over a verified direct daemon and handle unavailable user managers. Manage a matching launch agent in the user GUI domain. Refuse service changes from candidates and disabled homes. Customized or stale service definitions and unverified ownership can transfer. |
| Mixed | `env migrate` | [env-migrate](../../src/commands/env-migrate.ts) | Preview, apply, resume and roll back dotenv files, version 1 contracts and direct Compose env_file repairs. Check service delivery and a full start before cleanup. File-backed imports retain the original store. Inherited inputs, keychain providers and store retirement can transfer. |
| Rust | `secrets retire-store` | [secrets](../../src/commands/secrets.ts) | Locked, reversible archive with provider, key file and worktree checks. The candidate launcher binds the selected CLI home before confirmation. |
| Mixed | `config import` | [config-import](../../src/commands/config-import.ts) | Read-only exact legacy pair, source locations, closed mappings, embedded compiler and late input checks. An explicit compiler adapter selects compatibility before acquisition. |
| Mixed | `config adopt` | [config-adopt](../../src/commands/config-adopt.ts) | Primary checkout previews, retained named storage and static services, private generation, explicit stop, publication, edited rollback and recovery. Other formats, linked checkouts and interrupted owner locks can transfer. Active generations support stop recovery and private candidate rechecks. |
| Mixed | `data cleanup` | [data](../../src/commands/data.ts) | Engine selection and Native refusal precede nonce validation. Compose receipt, engine proof, nonce and full-ID verification, confirmed removal and unresolved create tracking. Unresolved project or environment inputs transfer. |
| Mixed | `data export`, `data import` | [data](../../src/commands/data.ts) | Engine selection and Native refusal before backup access. Compose model, streaming archive verification, stopped volume checks, durable publication, import journal and retry. The pinned Docker helper runs the existing digest scripts. Unresolved project or environment inputs transfer before publication. |
| Rust | `setup tmux`, `setup cursor`, `setup claude`, `setup codex`, `setup agents`, `setup sync` | [setup](../../src/commands/setup.ts) | Explicit tmux keybinding and Codex skill install, check and removal. Retired automatic integrations return usage errors. |
| Rust | `mcp install`, `mcp print`, `setup mcp` | [mcp](../../src/commands/mcp.ts), [setup](../../src/commands/setup.ts) | Client selection, preview, install, inspection and removal for Cursor, Claude and Codex. Shared bundles use manifest and executable verification. |
| Rust | `the planet` | [the](../../src/commands/the.ts) | Play the embedded clips in a terminal with variant selection, looping, resize and interrupt handling. |
| Rust | `setup migrate` | [setup-migrate](../../src/commands/setup-migrate.ts) | Scope and client preview, verified replacement checks, backed-up skill removal and version 1 recovery. Cursor rules are preserved. Redirected paths and unsafe files stay in place. |
| Rust | `mcp serve` | [mcp](../../src/commands/mcp.ts) | Stdio server, tools and prompts. Tools invoke the selected CLI command once. Its own transfer conditions still apply. |
| Excluded | `x` | [x](../../src/commands/x.ts) | Unsupported dispatcher for retained control-plane extensions. Its existing handlers still transfer. See [extensions](../../docs/extensions.md). |
| Mixed | `update` | [update](../../src/commands/update.ts) | Check release metadata, verify a standalone update or repair, restore displaced assets and publish binaries under the update lock. Reconcile an existing daemon only after verifying the new executable. Candidate, renamed and Homebrew copies refuse self-replacement. Unknown release targets can transfer before the update check. |
| Rust | `upgrade snapshot`, `upgrade rollback` | [upgrade](../../src/commands/upgrade.ts) | Binary snapshots for registered checkouts, shared env migration manifests and serialized, resumable rollback with displaced copies. |
| Mixed | `upgrade check`, `upgrade review` | [upgrade](../../src/commands/upgrade.ts) | Registry, worktree, environment and machine reports, including Apple Silicon Native file checks. Dynamic profiles, protected layers or custom settings can transfer before probing. |
| Mixed | `upgrade apply` | [upgrade](../../src/commands/upgrade.ts) | Preview, snapshot, apply and resume agent, ignore file and key permission repairs. Uses the same preflight as check. |
| Excluded | `desktop`, `dispatch`, `dispatch run`, `dispatch status`, `dispatch logs`, `ssh`, `gateway enable`, `gateway setup`, `gateway disable`, `node`, `node init`, `node pair`, `node pair start`, `node pair request`, `node pair approve`, `node pair complete`, `node pair cancel`, `node pair walkthrough`, `node pair list`, `node pair fulfill`, `node ssh`, `node ssh setup`, `node add`, `node list`, `node status`, `node use`, `node remove`, `node workspace`, `node workspace list`, `node workspace resolve`, `node workspace remove`, `node workspace attach`, `node routes`, `node routes status`, `node routes repair`, `node provider`, `node provider railway`, `node provider railway bootstrap`, `node devcontainer`, `node devcontainer up`, `node devcontainer down`, `node devcontainer attach`, `remote`, `remote setup`, `remote status`, `remote monitor`, `remote qr` | [desktop](../../src/commands/desktop.ts), [dispatch](../../src/commands/dispatch.ts), [gateway](../../src/commands/gateway.ts), [node](../../src/commands/node.ts), [remote](../../src/commands/remote.ts), [ssh](../../src/commands/ssh.ts) | Retained desktop and unsupported remote entry points. Preserve their existing dispositions. |

## Choosing a runtime

The engine choice and the Native runtime choice are separate. A standard
Apple Silicon installation can select Native for an eligible project. A
fresh Native start then checks Direct VM support before allocating a pool.
The choices below also apply when a command comes from the dashboard.

| Project state | Expected behavior |
| --- | --- |
| Fresh Native project with compatible images or local builds | Start the guest services directly. A host Docker inventory for an existing Compose file can still be necessary. |
| Existing Direct VM owner, including a stopped VM with data | Resume the original instance or report the conflict. A failed boot, an uncertain reply or a cancelled command cannot become a pool retry. |
| Existing pool owner | Keep the original mapping, guest Docker data and disk. Moving its data needs a separate migration. |
| Explicit Compose, or automatic selection with confirmed Compose data and no other owner | Use the Compose backend. Its saved generation, mounts, claims and lifecycle hooks belong to that backend. |
| Conflicting owners or inconclusive inventory | Stop before starting a new runtime. |

For a local Compose build, Rust checks the resolved profiles and excludes
managed files and environment sources from the context. Only active builds
need the pinned isolated worker. Authored builds support a named project subdirectory with a matching
builder. Nonempty build arguments, other contexts and some file grants
still require another execution path. An explicit
negative check can return a fresh project to pool selection. Lost, malformed
or stale replies cannot. The [Direct VM guide](README.md#direct-vm-projects)
covers the request and the installed tests.

## Startup, restart and shutdown

### Direct VM projects

[Direct VM](README.md#direct-vm-projects) supports foreground and detached startup
for eligible images and local Compose builds, finite startup hooks, shared HTTPS,
repeated starts, restart and shutdown with retained data. Direct VM runs these
hooks under the project operation lock. Named host processes and persistent
startup steps use the supervisor or tmux. An in-place restart keeps those
processes running. Choosing Compose or Loki for log reads does not change how
these projects start.

After an interrupted pool start, `ps`, `status` and `down` can still reach the
pool recovery code if only a startup record, lease or diagnostic remains.
After `down --recover`, the next `up` or `restart` lets the pool archive its
completed recovery. An interrupted recovery can resume with `down --recover`
when the saved scope and any remaining run and lock still match. A Direct VM
mapping, retained VM data or a Direct VM operation lock blocks this handoff.

Finite shutdown hooks use the shared claim journal and the saved environment
selection. Singleton commands can adopt external listeners. Shared helpers use the
selected home and a conditional release after the VM and host session stop.

With a matching runtime, authored image projects share the Direct VM lifecycle and
preserve the selected profiles, overlay and storage. Linked worktrees support
verified primary-local inheritance. Valid tool and prerequisite declarations with
a satisfied minimum CLI version work in both formats. Rust accepts a default
overlay in the legacy format, browser, session and daemon preferences, a Compose
timeout, a valid `native.sourceLimitMiB`, local dashboard and usage settings,
explicit local ownership, an empty local directory list and disabled DNS, TLS or
OAuth settings.

For [local directories](README.md#local-directories-on-direct-vm), Direct VM
preserves the access mode of literal checkout binds. After admission, a start can
create the final directory under a verified parent. Pull leaves it untouched.

An image project with managed YAML can keep a migrated encrypted file store
pointer and declared local named volumes. Host files, driver options and external
volumes are excluded from this combination. A conflicting input blocks a Direct
launch or pull before home preparation, even under an inactive profile. An
automatic route branch that differs from the selected instance is refused.

### Authored projects on Direct VM

With a matching runtime, finite authored host hooks run under the branch lease.
Authored host processes use the same controller with an environment for each
command and a receipt for each attempt. Hooks and processes accept
compiler-resolved HTTP(S) host bindings. A matching runtime can publish one guest
route and preserve named storage alongside host processes.

With the source grant, a separate service can mount a read-only project directory.
With guest aliases, a selected HTTP or HTTPS service endpoint resolves inside the
VM. Host and route addresses for guests still need another path.

With the paired builder, authored workloads can use a named project subdirectory
as their Dockerfile context. A running instance reuses its verified build receipt.
Other contexts need a different owner.

An authored restart without a retained owner or run for the selected branch uses
first-start admission. A verified Direct VM mapping for another branch also allows
a no-op stop of an unused branch.

Use the Rust CLI for `exec`, `run` and `logs` on an authored Direct VM
project. The older TypeScript client expects a pool receipt for those
operations. Its Direct VM support for Compose-format projects uses a
different reader. If a command reports an uncertain outcome, check the
service before issuing another command.

Both engines reject a targeted restart on an authored project. With a saved Direct
VM run, a start for one service fails before pool setup. Fresh and pool-backed
requests keep their existing handlers.

### Autostart and existing pool owners

Manual Direct VM starts and stops update the matching autostart selection.
Compose-format projects can save it with `up --always`. Login skips Native
projects.

An authored checkout rejects new opt-ins and unattended startup. A matching manual
start or stop preserves the previous branch and boot record while resuming or
pausing that choice.

Existing pool projects retain their original owner. Authored pool boots validate
the admission sample age and hot-reload settings before restart. These controls go
only to the boot request.

### Classic Compose projects

For explicit Compose, a saved base and a branch with the same label cannot
stand in for each other. Lifecycle commands, service commands, logs and
the file browser check the [saved label](src/compose/launch.rs) before
dispatch. Status can still list the exact label.

Compose projects with images or local builds support installer registry preflight,
shared cache fingerprints, named volumes, shared network preflight, contract
migration, legacy literal cleanup, profiles, dependency waits, attached logs,
detached up and verified shutdown. Local Compose `up`, `down` and `restart`
support JSON progress and cancellation. For an attached `up`, Hack sends
Ctrl-C to the Docker client and waits for Compose to finish shutdown. A
second Ctrl-C reaches the same client. The command exits with status 130.

These commands and one-off runs accept explicit local ownership and apply
`localDirectories` on literal binds. Compose startup and one-off runs can create
the final directory under a verified checkout parent. Overlapping mounts,
combinations with separate dependency installers and shared owners still need the
compatibility path. Rust streams verified installer phases for locked dependency
caches without replaying the launch when a reader stops.

For local Compose startup, restart and one-off runs, Rust updates the
selected checkout’s Git exclusions even when a hook exports paths for a
different repository. Rust replaces an outdated block between the selected
project's markers and preserves user lines, sibling projects and the file
mode. If another Hack marker interrupts the block or the end marker is
missing, Hack keeps the damaged lines and looks for the next complete block
for that project. If none exists, it appends one. Older patterns can remain
active. Unsupported file types can still transfer before any project writes.

For automatic linked starts and restarts, Rust reports
the selected instance once and warns about other active instances in the
same checkout. JSON output stays on stdout. Explicit branch selection
suppresses both notices. The standard release checks the same selection
before dispatch when the project leaves its engine unset.

For Compose-format projects, service environments on either engine,
Direct VM hooks and host commands use the selected repository for shared
and primary checkout keys. A nested project can use the repository key
without inheriting a parent project's local layers. Both engines and host
commands use the selected checkout's Git index to distinguish a tracked
`local` overlay from a private override. Hack rechecks the key source
before launch. Detached or ambiguous worktrees, workspace sessions and
some environment edits can still need the compatibility resolver.

Startup resolves service references once, omits them from hooks and updates Caddy
OAuth aliases conditionally. Finite Compose project hooks run outside the writer
locks.

Whole-project remote choices support confirmation, selected prerequisite checks,
active service selection, binding overrides and observed shutdown. Scoped remote
starts and restarts are refused before dispatch. Scoped starts and restarts
support multiple services and run shared installers once. On a fixed Compose
project, starting, restarting or stopping selected services with another
overlay keeps the saved selection for the rest of the stack. Starting or
restarting those services drops their fingerprints until they are created
again under the saved overlay. The original Docker engine must still match.
Dynamic project names can transfer before a service change.

Terminal launches confirm missing DNS and one-shot interruptions. Accepting DNS
startup invokes the separate global command.

The tmux and supervisor runners can start, adopt, restart and stop persistent
project commands. Singletons can reuse a complete set of listening ports, refuse a
conflict, or launch when all ports are free. Shared helpers support cross-project
claims, external listeners, interrupted startup and verified last-client release.
During Compose startup, a waiting writer can stage its own lock receipt
without interrupting the current owner. Replacing the held lock still stops
the launch before the next Compose phase.

Lifecycle commands and tmux sessions use the host layer unless a service owns it.
For `session exec`, the pane sets its socket timeouts before connecting.
It accepts one complete private environment frame from the same user,
even when the sender has already closed. It rejects incomplete frames
and trailing bytes.

Compose `up --always` records the selected branch in a private registry.
Whole-project shutdown pauses that instance. Restart and service stops preserve
intent.

### Authored and adopted projects on Compose

On default and named project bridges, authored Compose projects with images or
local builds support foreground and detached startup, unchanged reuse, restart,
stop and recovery. Startup checks the selected environment, saved and proposed
generations, Docker ownership and readiness. Retained data, other resource owners
and some recovery cases still transfer.

An active adoption receipt selects Compose automatically. The command checks
the current engine setting, selected registration, receipt and project files
before starting retained containers. A missing file or a competing project
cannot redirect a command to a parent checkout. Detached start and restart
accept individual service names. A service stop remains a classic Compose
operation. Use `down --recover` to stop after an interrupted action.

The Compose backend validates the CLI version and tool prerequisites before a
start or run. Foreground startup follows logs. An interrupt requests a stop only
for the generation this command started.

Local builds verify cache ownership, recheck image IDs and pass explicit tags to
Compose. A failed build leaves its original pending action. Service sources can
bind the selected checkout or a relative path without creating missing
directories.

Changing or removing a live bridge policy requires a verified stop. Separate
networks can use the same alias. Unsupported TCP and HTTP readiness checks report
the same workload and field as `config validate` before contacting Docker.

Authored Compose starts record finite before hooks, bind the host environment,
handle human-action exits and recompile generated inputs before dispatch. A saved
uncertain hook blocks replay. After hooks recheck readiness. A saved binding
selects shutdown hooks. Recovery skips those hooks and retains any unresolved
intent.

The compiler resolves guest service URLs and external HTTP(S) bindings. Hooks can
receive external URLs. Invalid names, missing inputs and unsupported endpoint or
image command owners stop before engine dispatch. A change made by a before hook
is checked again without replay.

Authored Compose validates managed metadata before provider or key access. After
any before hooks, it checks the daemon before opening generation values and
publishing the proposed document. A standard release selects the authored engine
from its installation, project and saved state. Automatic Compose startup checks
the daemon and Compose version before dispatch.

Projects with open preferences and no HTTP routes use compiler-resolved hosts.
Generated public metadata carries OAuth aliases and the selected branch. Routed
startup verifies hostname claims, the engine, network and proxy, then waits for
the expected upstreams before releasing retired names. Recovery uses the original
generation and verifies absence before releasing claims.

A non-destructive stop and interrupted stop recovery retain volumes on the
original daemon. They can record a missing creation time for a verified volume
before the stop. A confirmed authored Compose data removal verifies missing and
vacant receipts and refuses pending hooks. File delivery, storage enrollment and
removal of recorded volumes still use the compatibility executable.

## Exec and one-off runs

### Direct VM commands

Direct VM supports bounded exec with managed values, including renamed sources in
authored projects. With a matching guest, interactive `exec` uses a PTY.
Foreground `run` gets an isolated writable layer with the service's approved
mounts. The selected project must be running. A saved Direct VM project never
sends the command to the pool.

Detached Direct VM commands require a legacy project with a saved run and an
explicit command. The worker binds the original run and reports an unconfirmed
guest exit after cancellation or loss of contact.

### Classic Compose commands

Rust supports foreground Compose, eligible authored services by path or
registration and detached legacy Compose commands with build context warnings.
Installer declarations check registry references against the selected service.
Shared cache installers use locked-v1 scripts or declared install commands.
Detached runs requiring an initializer refuse before dispatch. Dependency reuse
checks the running replica's exact volume names.

Rust reads managed plaintext, encrypted layers and version 1 Compose service
bindings. Project lifecycle processes stay with their existing owner. Compose run
resolves service references. Exec compares tagged reference fingerprints without
calling a provider. File material, changed overrides, custom transports and
unresolved targets transfer. Cancelling worktree discovery ends the
command before Docker or a second client can start.

### Authored and adopted Compose commands

Saved authored Compose exec checks a private generation with verified image or
build inputs, the current Docker daemon, the containers and each selected project
bridge. A routed service also requires the saved ingress ID and aliases. Pending
and stopped starts refuse exec. Adopted exec keeps stdin and the foreground
terminal. Adopted projects refuse detached exec, pull and one-off containers.
For an unreadable published config the plain Rust diagnostic omits the
TypeScript compiler stack. The structured error preserves its code and message.

Authored Compose runs on the default bridge support cold and saved generations,
images, local builds and source mounts. A custom bridge on the selected workload
blocks run before Docker. The selected inputs must match a saved generation. Only
a uniquely observed, exited one-off with the expected status may be removed by ID.

Authored Compose run refuses lifecycle hooks, file material and routes without a
ready saved instance before dispatch. The post-removal inventory, ownership check
and final receipt check preserve an uncertain run on failure. Ready routed
generations on the default bridge use a private one-off file after claim and live
proxy checks. A routed run prepares only its selected build.

Storage, file recovery and unbound legacy generations still use the compatibility
owner where supported. Service endpoint references and resolved external HTTP(S)
bindings use the same renderer as startup.

## Service status and logs

The [copy listing](README.md#compare-worktrees) matches recorded branch instances
to checkout paths using a single Compose inventory or bounded Native observations.
Direct VM reports service addresses, cached image tags, managed environment
changes, snapshots and live logs while history stays complete.

Rust supports named authored preflight checks, vacant Compose receipts,
interrupted before hooks and live authored observations. Verified Compose status
scopes remote labels to the checkout and branch. Snapshot and following logs
include lifecycle events. Authored Compose projects without a saved start report
the missing launch for the exact checkout and branch with available validation
diagnostics.

Engine-bound generations with images, builds, source mounts or service aliases on
default and named bridges support status, plain logs and JSON logs with a read
lease. Saved HTTP routes require matching labels and ingress endpoints. Wide
status lists all origins. Saved reads verify named volume ownership and retained
creation times. During a normal stop of the current generation, `ps` can
report the draining services with `pending: true` under the existing writer.
It pins the writer and receipt and never takes over the stop. If the stop
finishes during inspection, the original pending snapshot is still valid
only for that generation and its matching final receipt. This does not
permit concurrent exec, logs or recovery. Unfinished storage enrollment,
other external networks and recovery can transfer.

Native JSON follow errors use stderr. Status and logs omit external answers. Loki,
historical queries outside the supported window, unknown ownership and other
engines transfer. Adopted status and logs use verified original container IDs.

## Project status and listings

Native status for Direct VM and authored projects includes engine selection,
autostart, routes and pre-start states. Direct VM also includes resolved image
tags. Authored Direct VM listings distinguish saved branches from live services.
Compose-format listings recognize empty local directory lists, local ownership and
disabled OAuth.

Rust lists Compose projects offline or live. It handles direct registration,
project status, checked supervisor replies for lifecycle processes, branch copies
and metadata for Git, sessions, builds and environments. JSON listings verify the
local daemon's process, current checkout, markers and provider. Interactive
listings can start a direct daemon in a fresh isolated home. A cache miss falls
back to direct observation without launching a second client.

Compose status refreshes routes and environment evidence. Outside a checkout with
global Compose, unfiltered status checks registered Native Direct VM projects
individually and only shows routes verified against their current boot and HTTPS
listener.

Explicit Native observations and named automatic runtime checks read Direct VM
base and branch instances in the primary checkout. Unfiltered runtime listings
verify saved Direct VM base instances per checkout. Offline observation skips
runtime selection.

Authored projects report registered worktrees and saved names per checkout without
treating them as running services. Live Direct VM observations select the exact
saved authored instance, including verified Git worktrees. Compose listings use
each verified worktree's service definitions, validated tool declarations and
preferred URL.

Live observations select a saved Direct VM by checkout and normalized branch. A
worktree with automatic branch names disabled can have its own Compose base
runtime. A listing can refresh the current family without moving its primary.

Active text-mode recovery, service-managed daemon startup, stale daemon state,
worktree pruning, mixed engine overrides, ambiguous registrations, pool
observations and dynamic inputs can transfer.

## Doctor and Native preflight

Rust checks installations and local Compose settings, supports selected repairs
for ignore files, overrides and orphans, and audits Native disk use. Native
machine mode inspects setup, shared HTTPS ownership and trust, pool status and
capacity, the registry, user CLI and MCP installations, and global secret file
metadata without opening the current project.

Standard Native preflight bypasses Docker inventory and validates machine and
environment HTTPS settings without launching Caddy. It validates options, inspects
bundled setup without installing anything and reports static Compose blockers,
environment notices, skipped review and source consent separately. Each
unresolved reference in a simple Compose value produces its own notice.
If repeated service and key names would add more than 256 KiB to the
report, preflight transfers before inspecting the runtime. A selected
profile determines which required service files must exist. Host alias findings
resolve literal defaults without reading the shell or dotenv and summarize counts
and the well-known Docker name.

The linked runtime checks image services with literal and managed plaintext
environment entries, ports and named project volumes. It reviews private delivery
by service name and warns about restart policies for active services. It reports
privileged-mode refusals before giving a readiness verdict. For these services,
[Native preflight](README.md#native-preflight) can also ask an explicitly selected
runtime to inspect setup and review both plans.

Machine and ordinary Native checks cover setup, trust, pool observations, binary
selection and the registry. Authored projects add configuration validation, key
status and source size. Compose input on Native adds stored secret checks and
static backend, retained data, emulation, settings, process and builder reports.

On Linux, Rust also runs the full Compose audit outside a project while the
Hack home is unused, which is the first `doctor` before global setup. An existing
global config, registry, proxy, logging, daemon or managed tool transfers the
audit before its first probe. Tool path overrides, an unusable `HOME` or `PATH`
and login service inputs that Rust cannot read safely also transfer.

With a Direct VM bundle on Linux, Rust runs the ordinary audit of an explicitly
Native Compose-file project. It asks no runtime for setup, pool, builder or trust
state, and reports unreadable project files as an incomplete review. A named
runtime, candidate, release build, component override or `--fix` keeps its earlier
owner.

Captured source during preflight, advanced settings, custom transports, Compose
machine mode, the Compose audit of a configured home, migrations, repairs and
some project diagnostics can transfer.

## Cross-cutting transfers

[Clap parsing](src/cli.rs) and [usage diagnostics](src/cli/usage.rs)
handle missing arguments and invalid options before dispatch. Unrecognized
syntax and non-Unicode inputs can still transfer. [Project lookup](src/project/missing.rs) handles confirmed missing roots
and registrations after a decline. A handler can decline an
unrecognized option combination, unsafe or unsupported configuration,
unavailable installation or uncertain ownership before committing to an
operation. An invalid candidate selection also transfers
unless the command owns the validation error. Timing environment variables
and the optional CPU report descriptor do not select a handler.

`HACK_DEBUG` keeps the same handler and runtime. Rust prints a source
filename, line and column for closed and coded terminal errors. This replaces
the Bun stack in those diagnostics. The additional frame omits the error text
and command inputs. JSON and followed log errors keep their wire format.
Usage errors and commands that report their own decisions can omit the frame.
A signal during project discovery takes precedence over an unavailable
listing, including a cancelled Git worktree lookup or a daemon cache miss.
Direct interactive exec and run report a failed final check before sending
a launch. They emit a stale environment warning only after submission.
Automatic selection in a standard Apple Silicon release can transfer before
dispatch for adoption, saved generation validation, machine operations and
project views. Automatic selection accepts an explicit `hack-vmm` backend and refuses obsolete selectors and component overrides before the engine probe. Local tool and login declarations are validated during inventory without
running their commands. An unsaved name that requires interpolation stops
selection before invoking Docker. A saved launch can supply its recorded
name. [Automatic selection](README.md#standard-release-engine-selection) checks
for an exact pin when the shell overrides the name. An explicit environment
requires the current name. During discovery, a different copy cannot claim
the selected branch label. Conflicting claims and inconclusive Docker
inventory stop selection. See [engine selection](README.md#standard-release-engine-selection).
[The launcher](src/launcher.rs) replaces the process with the sibling
executable using the original arguments. After a request can have taken
effect, a failure or missing reply must never cause another dispatch.

[The local build](../cli/package.json) still compiles the Bun companion.
[Release staging](../../src/lib/release-staging.ts) and the older updater
also rely on the archive layout. Tests must exercise both layouts before
retiring it. The Rust screen uses Ratatui and Crossterm. The optional
`fzf` availability check in [doctor](../../src/commands/doctor.ts) and
external tools used for Docker, Git and tmux are separate from rendering.

An entry in this inventory describes who runs the command.
Compare output, stderr, exit status, files, signals and request counts in
isolated homes. Run the Rust executable with its companion absent to prove
that a successful case actually stayed in Rust.

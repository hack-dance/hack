# Lifecycle (startup hooks + host processes)

Many projects need host-side setup around `hack up` (auth, local proxies, tunnels). Lifecycle config lets you run short-lived commands and manage long-running host processes alongside the project runtime.

Lifecycle is configured in `.hack/hack.config.json` under `lifecycle`.

The [Rust supervisor contract](./lifecycle-supervisor.md) describes the experimental
`lifecycle.runner: "supervisor"` opt-in. Omission keeps the current mux runner.

With the Compose backend, the first Ctrl-C during foreground `hack up` asks
Compose to stop the project containers. Hack drains the logs and checks for
services still running after Compose exits. If the same launch still owns the
project, Hack stops the remaining containers by ID and checks again before
exiting with code 130. A targeted `hack up web` only stops `web`. A second Ctrl-C
requests a forced stop. If Hack cannot confirm shutdown, it warns you to check
`hack ps`. Lifecycle process cleanup runs after Compose settles.
On macOS, a long `TMPDIR` can prevent Docker from opening its Compose signal
socket. When the socket path exceeds 103 bytes, Hack sends the interrupt to
the isolated Docker process group. It leaves the project's environment intact.
Use `hack down` to stop a detached `hack up -d` instance.
Repeated interrupts during lifecycle cleanup wait for that cleanup to finish.
An interrupted foreground start reports cancellation rather than a Compose startup
failure. `hack up --json` uses detached startup.

For attached Compose, `lifecycle.up.after` runs only after `docker compose up`
returns successfully. Container readiness does not release that wait, so a
long-running foreground session does not run `up.after` while attached. Ctrl-C
returns 130 and skips it. Ctrl-C also does not dispatch `lifecycle.down.before`
or `down.after`; use explicit `hack down` or `hack restart` for those hooks.
The native backend has its own documented hook contract.

On tmux foreground cleanup, Hack captures the owned lifecycle process groups before
stopping their mux session. The recorded pane PID and UTC start time must match
before any descendants are captured, and captured member identities are checked
again before signalling. The wrapper forwards TERM to its main command group;
Hack sends TERM to separately grouped descendants that the wrapper does not signal.
It waits for the detached commands to disappear before
retiring the FIFO wrapper and its reader. Each phase allows 5 seconds for graceful
exit, escalates surviving groups once with SIGKILL, then gives confirmation a
2-second polling budget. Each `ps` call can itself take up to 2 seconds, including
a final call begun at the polling deadline: these budgets are not hard wall-clock
limits. A failed census is retried within the current observation budget. If no
read succeeds, cleanup stays unconfirmed; a successful live observation still
requires retirement or escalation. Probe EPERM means the group may still exist: on
macOS, even a zombie-only group can return it. Hack uses the process census to
distinguish live members from zombies. TERM or KILL denied with EPERM is benign
only when the following observation proves retirement; live members still cause
a refusal. Failed reads retry within the existing phase budget.
Explicit `hack down` uses the same command-before-wrapper order
after interrupting its owned lifecycle panes. On Docker Compose it stops every
service the instance started, profiled ones included, removes any container of
the instance Compose left behind, and fails with `E_DOWN_INCOMPLETE` (exit 1) if
an owned service container remains. In JSON, `error.detail.running` names services
that may still run and `error.detail.unremoved` names owned services whose containers
are created, exited or dead. Down also fails if a container of another checkout with the same
Compose project still runs (`error.detail.foreign`, never stopped from here), or if
the containers could not be listed (`error.detail.unknown`).

When the runtime confirms a service was still running after its grace period
and sent `SIGKILL`, `hack down` names it in a `kill timeout` warning.
`hack down --json` includes `killTimeouts: [{ service, waitMs }]` only for
confirmed timeouts. A timeout warning alone does not mean shutdown failed.

Docker Compose normally waits 10 seconds. Set `compose.downTimeoutSeconds` in
`.hack/hack.config.json` or use `hack down --timeout <seconds>` for one Compose
run. Direct VMM defaults to 3 seconds per service and reserves part of the
remaining shutdown budget for cleanup. It takes the measured wait from a
guest that supports stop reports. A slow cleanup, exit code 137, an immediate
forced stop or an older guest alone cannot produce a Direct timeout warning.
If the connected guest no longer matches the recorded identity, Hack refuses
to stop the replacement and retains the record for inspection.

To avoid waiting, handle `SIGTERM` or the configured stop signal. Use the
`exec` form or enable `init: true` so PID 1 forwards signals. To adjust the
service grace period, set `stop_grace_period` in Compose or `shutdown.grace`
in a native project file.

Commands that finish their TERM handler sooner do not wait out the grace period.
A second Ctrl-C skips the remaining command grace and requests the single SIGKILL;
identity/ownership checks and post-KILL confirmation still run. An in-flight
bounded `ps` or mux call finishes before that request can take effect.
The foreground guard counts Ctrl-Cs from before Compose starts: two interrupts
while Compose stops containers also skip the later lifecycle command grace.
The wrapper/reader phase keeps its five-second reap window even after a forced
command stop, so the wrapper can remove its private FIFO directory before exiting.

| Lifecycle shutdown case | With prompt process reads (excluding Compose and mux shutdown) |
| --- | --- |
| Command finishes a one-second TERM handler; wrapper reaps it | About 1 second, plus polling/scheduling |
| Command ignores TERM; wrapper reaps after KILL | About 5 seconds, plus KILL confirmation/polling |
| Command needs KILL; wrapper then also needs KILL | About 10 seconds, plus both KILL confirmations; confirmation polling budgets can add up to 4 seconds |
| Every process observation consumes its timeout | Up to 48 seconds across both group phases, as detailed below; capture and mux checks are additional |

The conservative 48-second group ceiling includes two initial-observation budgets
of 5 seconds (up to 7 seconds each with one final 2-second read), two grace budgets
(up to 7 seconds each), two confirmation budgets (up to 4 seconds each), and three
signal-identity batches (up to 4 seconds each with one failed-read retry). No census
success within an initial budget refuses cleanup without signalling. Capture adds
up to 4 seconds: two 1-second snapshots run alongside up to two 2-second identity
reads. The normal owned foreground mux-stop path uses a token read and a stop,
each bounded by `HACK_MUX_COMMAND_TIMEOUT_MS` (15 seconds by default); a failed stop
can add one bounded presence check. Thus the worst-case process/mux allowance is
97 seconds before optional identity refresh, rather than 14 seconds. A missing
launch birth adds up to two owner reads, one parallel pane-query batch and two
identity reads: at most another 49 seconds with default mux timeouts. These are
conservative allowances for successful observations near deadlines, not a timer
that every shutdown waits out. Filesystem I/O, OS scheduling, the instance-lock
wait and Compose's own service stop grace are separate. Explicit `down` also sends
an interrupt to each lifecycle window and waits 750 ms before this group path;
its per-window mux calls and subsequent shutdown work are additional.
An unreaped zombie has exited and runs no code: a group containing only zombies
counts as retired. A live member in the same group still requires shutdown;
failed process observations never count as absence.
Native launch cancellation still permits the owned cleanup to retry a missing
start time: its ownership and artifact checks remain active independently of the
canceled startup deadline. Failed native launches also use a cleanup freshness
check independent of canceled startup inputs: admission, hook ownership, private
directory identity, the saved owner record and the mux token are still checked.
Normal startup and ordinary stop retain their full input freshness checks.

For value-free retirement diagnostics, set `HACK_LIFECYCLE_RETIREMENT_TRACE=1`.
Stderr records fixed decision labels, PIDs/group IDs, counts and boolean outcomes.
It excludes paths, names, command/env values, ownership tokens and raw errors.
Leave it unset for normal operation.
`hack doctor --fix` also captures groups before mux teardown and waits for
commands before wrappers when repairing an ownership-proven orphan. An
unconfirmed retirement keeps that entry and is reported while repair continues
with other candidates. Repair refreshes pane identities from the owned mux, so
older records without start-time metadata can also be retired safely.
Signal delivery and FIFO EOF alone do not confirm group exit. If confirmation
fails, Hack reports it and retains the ownership record and dependent helpers;
it does not silently report completed cleanup.
If both snapshots fail, Hack still attempts the owned mux stop, but retains
descendant uncertainty. Other process-snapshot callers retain their existing
timeout policy. For a mux that is already absent, a matching saved group number
alone does not block cleanup: a matching command leader PID and UTC start time
keeps the record even after its wrapper exits. Matching wrapper identity plus
descendant lineage also keeps the record. Older records without that identity do not
grant signal authority or make an unrelated live group count as retained work.

Hack supports tmux only. If a project has lifecycle state saved by a zellij session
(from v4), `up`, `restart` and `down` refuse. Stop the project with the v4 CLI first; see
[the zellij stop procedure](versions/v5/upgrade.md#1-prepare-while-still-on-v4).

If the launch missed a pane start time, foreground cleanup re-reads the current
pane in the recorded window while checking the session's ownership token before
and after the query. It fills only a missing birth for that same current pane;
it never replaces a stored birth or borrows identity from a reused PID outside
the window. A failed pane query leaves the original missing birth intact: Hack
still attempts the token-checked mux stop, then retains unconfirmed descendant
state. A replaced owner still refuses the stop.

![Foreground lifecycle retirement](diagrams/compose-lifecycle-retirement.svg)

[Diagram source](diagrams/compose-lifecycle-retirement.mmd).

You can also use a shorthand `startup` array for common `hack up` startup flows.

For project-wide `up` and `restart`, Hack resolves hook environment and checks registry
credentials before running `lifecycle.up.before`. After successful preparation, it
renders internal host, branch, dependency-cache and runtime-metadata overrides for
Compose. Extra-host registrations made by a before hook therefore apply on that same
start; replacements and removals are reflected too. Explicit extra hosts also work
when internal DNS and TLS are disabled. This does not reload arbitrary project config
or replace the hook environment after a hook runs.

A failed before hook prevents the Compose up phase. Service-scoped operations retain
their existing behavior and do not run project-wide hooks. Hook code should use the
supported integration that owns its host registrations rather than hand-editing Hack's
generated internal files.

## Preflight hook errors and human-action exit code

When a Compose lifecycle hook fails (such as `lifecycle.up.before`, `lifecycle.up.after`,
`lifecycle.down.before`, or `lifecycle.down.after`), Hack captures the hook's trailing
stderr lines (up to 10 lines, ANSI stripped) and copies them verbatim — without
redaction — into both the human CLI error (`last stderr:`) and the `--json` error
envelope (`error.detail.stderrTail` and `error.detail.hint`). Because callers such as
agents or MCP clients may store or forward that envelope, do not print secrets or env
values on hook stderr.

If any lifecycle hook fails because a person must act — for example, renewing an expired
cloud or SSO session where automatic retries cannot help — the hook can exit with the
reserved code **`80`**:

- Hack maps exit code `80` to `E_LIFECYCLE_HUMAN_REQUIRED` instead of `E_LIFECYCLE_FAILED`
  and sets `error.detail.humanActionRequired: true` and `error.detail.retryable: false`.
- On Compose, the hook's actionable hint is carried in `error.detail.hint` (and in
  `error.message` / the CLI blocker). Hooks can emit an explicit
  `HACK_HINT: <command or instruction>` line on stderr; otherwise Hack derives the hint
  from the hook's last stderr lines.
- On the native engine, raw hook stderr is omitted from error envelopes to preserve the
  values-omitted contract. Only an explicit `HACK_HINT: <command or instruction>` line on
  stderr is surfaced in `error.detail.hint` (and the CLI blocker) when a hook exits `80`;
  if no `HACK_HINT:` line is emitted, `error.detail.hint` is absent.
- `hack up` and `hack restart` stop immediately at that hook without continuing to
  Compose or suggesting an automatic retry.

```sh
echo "SSO session expired." >&2
echo "HACK_HINT: Run 'aws sso login --profile dev', then re-run 'hack up'." >&2
exit 80
```

## Why `singleton` exists

Some lifecycle-managed helpers bind fixed local ports and are easy to start outside Hack:

- AWS SSM port-forwarding tunnels
- local API or database proxies
- search/dashboard tunnels

Without an ownership hint, `hack up` can only assume it should launch the configured command again. If a
matching helper is already running manually, or a previous reconnect loop already restored it, that can
create duplicate supervisors, partial port conflicts, or aggressive cleanup/restart churn.

`singleton` exists to make those fixed-port helpers explicit. It gives Hack a conservative rule:

- start the helper when none of its expected listeners exist
- adopt the existing helper when every expected port is already occupied and the config opts into reuse
- fail fast on partial occupancy instead of trying to replace part of a live tunnel stack

That keeps Hack local-first and predictable. It avoids turning "something equivalent is already running"
into "kill and recreate it", which is especially important for brittle port-forwarding workflows.

Adoption only checks that every configured port is occupied. It is not a health, identity, or readiness
check: an unrelated service that happens to hold the same ports is adopted too, and an adopted tunnel may
still be reconnecting. When the wrong listener would matter, pair `onConflict: "adopt"` with a
`lifecycle.up.before` hook that verifies the listener's identity (for example, a request to a known
endpoint) and fails when it does not match.

The [shared host helper lifecycle contract](./reference/shared-host-lifecycle.md) defines the
identity-verified alternative: adoption only after the listener names the expected helper and upstream,
exact PID-plus-start-time claims, serialized starters, and release that never signals a foreign
process. Projects use it through [`lifecycle.sharedHelpers`](#shared-helpers); `singleton` is unchanged.

## Config

```json
{
  "$schema": "https://schemas.hack/hack.config.schema.json",
  "lifecycle": {
    "up": {
      "before": [
        { "name": "aws sso login", "command": "aws sso login", "cwd": "." },
        {
          "name": "aws-ssm-proxy",
          "command": "bun run proxy",
          "cwd": "packages/infra",
          "persistent": true,
          "singleton": {
            "ports": [3306, 9200, 9201, 8443, 8444, 8445],
            "onConflict": "adopt"
          }
        }
      ],
      "after": []
    },
    "down": {
      "before": [],
      "after": []
    },
    "processes": [
      {
        "name": "aws-proxy",
        "command": "bun run dev:aws-proxy",
        "cwd": "."
      }
    ]
  }
}
```

## Startup shorthand

`startup` is a concise alias for startup hooks/processes:

- `persistent: false` (default) maps to `lifecycle.up.before`
- `persistent: true` maps to `lifecycle.processes`

```json
{
  "$schema": "https://schemas.hack/hack.config.schema.json",
  "startup": [
    {
      "name": "aws sso",
      "run": "aws sso login",
      "persistent": false
    },
    {
      "name": "aws-ssm-proxy",
      "run": "cd packages/infra && bun run proxy",
      "persistent": true,
      "singleton": {
        "ports": [3306, 9200, 9201, 8443, 8444, 8445],
        "onConflict": "adopt"
      }
    }
  ]
}
```

Each startup item can be:

- a string command (one-shot startup hook), or
- an object with:
- `run` (or `command`) required
- `name` optional
- `cwd` optional
- `persistent` optional boolean (default `false`)
- `singleton` optional object with `ports` and optional `onConflict`

`cwd` is always resolved from the repo root (not from `.hack/`).

A `persistent: true` startup entry with no `name` gets a generated name (`startup-1`, `startup-2`, ...
in config order). That generated name is what shows up as the window name and what you pass to
`hack logs <name>`, so naming persistent entries explicitly makes logs easier to find.

### Hooks

Hook lists live under:
- `lifecycle.up.before`
- `lifecycle.up.after`
- `lifecycle.down.before`
- `lifecycle.down.after`

Each entry can be either:
- a string (shell command), or
- an object:
- `name` (optional): label for logs
- `command` (required): shell command
- `cwd` (optional): working directory; relative paths are resolved from repo root
- `persistent` (optional): `true` means "start this as a managed lifecycle process"
- `singleton` (optional): local listener policy with:
- `ports` required array of local TCP listener ports
- `onConflict` optional `"adopt"` or `"fail"` (default `"fail"`)

Hooks run on the host as `sh -c <command>`. Failures stop the operation.
Commands inherit the CLI process environment (including PATH), plus resolved project env vars.
A hook's stdout goes to the terminal's stdout and its stderr to stderr. With Hack's own
`--json` (`up`, `restart`, `down`, with or without `--progress`), both go to stderr, so
stdout holds only the JSON result; see
[machine-readable output](reference/machine-readable-output.md#output-from-what-hack-runs).

`persistent` behavior:
- In `lifecycle.up.before`, `persistent: true` starts the command in the lifecycle mux session and immediately continues to the next hook.
- Ordering is preserved: each persistent hook is started in sequence before moving to later hooks.
- In other hook lists (`up.after`, `down.before`, `down.after`), `persistent` is ignored and the hook runs as a normal blocking command.

`singleton` behavior:
- Hack checks the configured local TCP listener ports before starting the lifecycle process.
- If none of the configured ports are in use, Hack starts the process normally.
- If all configured ports already have listeners and `onConflict` is `"adopt"`, Hack skips startup, records an adoption note, and leaves the external process alone on `hack down`.
- If only some configured ports are already occupied, Hack fails fast instead of launching a competing partial replacement.
- If all configured ports already have listeners and `onConflict` is omitted or `"fail"`, Hack stops with an explicit error so the operator can decide whether to stop or reuse the existing process.

Important boundaries:
- `singleton` is a listener-level guard, not a health, identity, or readiness check. Adopt only checks that every configured port is occupied; pair it with a `lifecycle.up.before` identity check when a foreign listener on the same port would cause harm.
- Adoption means "Hack observed the full expected local listener set and will not start another copy". It does not mean Hack now owns or can safely tear down that external process.
- `hack down` only stops processes Hack actually launched inside the lifecycle session. Adopted external listeners are intentionally left alone.
- A hook that starts its own background process (for example `sleep 3600 &` in `up.after`) is not managed: Hack waits for the hook command itself, not for what it leaves behind, and no `hack down` or recovery stops that process. Run a long-lived process as a `persistent` hook or under `lifecycle.processes` so Hack starts and stops it.
- On the native backend, when the VM pool stopped under a run (`runtime down --force`, a crash or a host reboot), the `hack down` that recovers the run runs no `down.before` or `down.after` hook: the run's services already stopped with the pool boot. This needs boot evidence (Hack started the pool or recovered its provider itself, or the runtime places the run in an earlier boot); without it the hooks run as before. A `down.after` that an earlier down left owed still runs once.

### Processes

Long-running processes live under `lifecycle.processes` and are objects with:
- `name` (required): stable identifier (used for window naming)
- `command` (required): shell command (run in a mux session shell)
- `cwd` (optional): working directory (defaults to repo root)
- `singleton` (optional): listener-ownership policy with `ports` and `onConflict`

Processes receive the resolved env contract (see `env.md`) as their environment.

### Shared helpers

`lifecycle.sharedHelpers` declares host helpers that several branches (or projects) share
through one fixed loopback port, under the
[shared host helper contract](./reference/shared-host-lifecycle.md). Unlike `singleton`, a
listener is adopted only after it proves its identity, and Hack stops a helper only when it
started it and the last branch using it is released.

```json
{
  "lifecycle": {
    "sharedHelpers": [
      {
        "name": "issuer-bridge",
        "command": ["bun", "run", "bridge"],
        "cwd": "tools/issuer-bridge",
        "port": 4100,
        "upstreamEnv": "ISSUER_UPSTREAM",
        "env": ["ISSUER_TOKEN"]
      }
    ]
  }
}
```

- `name` (required): helper kind. The helper must answer `GET http://127.0.0.1:<port><identityPath>`
  with JSON `{"helper": "<name>", "upstream": "<upstream>"}` (an optional `pid` must be its own).
- `command` (required): argv array, executed directly, never through a shell string.
- `port` (required): the loopback port. `name` and `port` must be unique in the list.
- `upstream` or `upstreamEnv` (exactly one): the upstream this instance needs, literally or
  from a variable in the resolved lifecycle env (then the CLI environment). Use
  `upstreamEnv` with an env overlay when branches need different upstreams.
- `identityPath` (default `/__hack/identity`), `cwd` (repo-root relative),
  `enabled` (default `true`), `readyTimeoutMs` (default 30000, at most 600000).
- `env`: variable names passed to the helper. It also gets `PATH`; nothing else from the
  CLI environment is inherited. A listed name that is not set fails `hack up`.

An invalid `sharedHelpers` entry is refused, not skipped: `hack up`, `hack down` and
`hack restart` fail with `E_LIFECYCLE_FAILED` before any hook, helper, lifecycle process or
Compose command runs. This is stricter than other config parse errors, which these commands
only warn about. Fix the entry and run the command again.

Behavior:
- `hack up` and `hack restart` ensure each helper after `lifecycle.up.before` hooks and before
  `lifecycle.processes`. Each instance (`<project>` or `<project>--<branch>`) is one holder.
  A healthy helper is reused; an identity-matching helper someone else started is adopted;
  otherwise Hack starts it and waits until its identity endpoint answers.
- A port held by anything else (another helper, the wrong upstream, a silent listener) fails
  `hack up` with `E_LIFECYCLE_FAILED` and a closed reason; that process is left running.
  Messages never include upstreams, argv or environment values.
- If `hack up` fails later, or receives SIGINT/SIGTERM at any point while helpers or
  lifecycle processes start, Hack releases only the holders that run added and stops a
  helper it had just started. Overlapping `hack up` runs of the same instance are ordered by
  an instance lock; an earlier run's rollback never releases a holder after a later run of
  that instance has started (the holder stays recorded until `hack down`). Holders of
  containers that may still be running are kept instead (see below).
- A disabled helper (`enabled: false`) needs none of its `env` or `upstreamEnv` values.
- A project with `sharedHelpers` and a lifecycle session (lifecycle processes or a
  persistent `up.before` hook) needs tmux for that session. tmux creates the
  session with its ownership token in one step, so an interrupted start cannot
  leave a session that `hack down` cannot reclaim. If no tmux is available when
  the start chooses the session, it fails before creating one and rolls back the
  helper holders it added.
- `hack down` releases the instance's holder. A helper still used by another branch keeps
  running; the last release stops a helper Hack started and never signals an adopted one.
  Down releases every helper the instance acquired, recorded at start, so removing or
  renaming an entry (or switching to a revision without it) does not strand its holder.
- A release that fails or cannot confirm the stop keeps the claim and fails `hack down` and
  `hack restart` with `E_LIFECYCLE_FAILED` (non-zero exit, the helper names in `detail`).
  Fix the claim and run `hack down` again.
- Holders are released only after the instance's containers and lifecycle session
  stopped. `hack restart` keeps the containers running, so it keeps their holders and
  reuses the helpers. Once a detached `hack up` or `hack restart` started the
  containers, a later failure (such as a failing `up.after` hook) stops the lifecycle
  processes but keeps the holders for `hack down`. If Compose fails or times out while
  starting containers (including a failed restart repair), the holders are kept unless
  `docker compose ps` confirms that no container of the instance may still run.
  SIGINT/SIGTERM once a container start has begun keeps the holders too (the start may
  still be starting services). If `docker compose down` fails, times out or is interrupted, the holders are
  kept (with a warning) and the command fails with Compose's error; run `hack down`
  again. A successful `docker compose down` is not enough on its own: it uses the current
  Compose file without `--remove-orphans`, so a container of a service the file no longer
  declares (an orphan) can keep running while Compose exits 0. Before releasing the
  holders, Hack therefore lists every container labelled with the instance's Compose
  project (`com.docker.compose.project=<project>`, orphans included). It releases them
  only when none is running, restarting, paused or in another state that may run
  (created, exited and dead containers do not count). If one may still run, or the
  listing fails or times out, the holders are kept, the warning names the containers (or
  the failed check), and the down fails with `E_LIFECYCLE_FAILED`. Stop the remaining
  containers (for example with `docker compose -p <project> down --remove-orphans`), then
  run `hack down` again to release the holders. If the session stop fails or cannot be confirmed (including when tmux cannot
  say whether the session exists), the session's processes may still use the helpers: `hack
  down`, `hack restart` and native retirement keep every holder, warn, and fail the same
  way. Run `hack down` again once the session can be stopped. Likewise, an up whose failed
  start kept its lifecycle session (its stop could not be confirmed) keeps the holders it
  added.
- A `hack down` that overlaps a `hack up` of the same instance (same branch):
  - `hack down` marks the instance as stopping once the down is committed: after its
    `lifecycle.down.before` hooks succeed (and, on the native path, after the ownership and
    finalization rechecks that follow them), right before Compose or graph shutdown. A down
    refused before that point supersedes nothing. Its release
    removes the instance's operation record. Both advance the instance's shutdown
    generation.
  - A down supersedes every `hack up` of the instance whose lifecycle preparation began
    before it, even after a later `hack up` succeeds. Preparation begins just before the
    `lifecycle.up.before` hooks run, so a down that completes while those hooks run also
    supersedes that up: it fails with `E_LIFECYCLE_FAILED` before starting any helper. The
    later up's helpers need not be the earlier up's (an entry may have been disabled or
    changed), so the earlier up never counts as current again.
  - **Prevented during preparation.** A `hack up` checks the instance right before its
    containers start (after detached image preparation, before an attached `up`, and at the
    end of native preparation). If a down marked or released it by then, that up fails with
    `E_LIFECYCLE_FAILED` and starts no container.
  - **Detected after launch, not prevented.** The check takes the instance lock only
    briefly, so a down can still complete between the check and container start, or while
    containers start. The up checks again after Compose returns: a detached up then fails
    with `E_LIFECYCLE_FAILED` (its containers may already run); an attached up only checks
    after Compose exits. In that case run `hack down` for the branch (`--branch <name>`) to
    stop the containers, then `hack up` again.
- Two overlapping `hack up` runs of the same instance, with no down in between:
  - The newer up does not supersede the earlier one: an earlier, slower up still starts,
    because the newer up holds the same helpers.
  - The up that created the lifecycle session stops it on failure (or SIGINT/SIGTERM) only
    if no other up adopted it since. Hack records each session adoption and creation under
    the shared helper instance lock, so this holds whichever up ensured its helpers first.
    An up that only adopted the session never stops it.
  - An up whose lifecycle session another up replaced while it was still starting (its
    entry was still pending) fails with an error saying so. It does not publish over the
    replacement, start processes or set environment in it, or stop it; the replacement
    stays owned and `hack down` can stop it.
  - These guarantees hold for tmux commands that finish within their time limit
    (15 s). Hack stops waiting for a command that does not, and treats its outcome
    as unknown, but a stalled tmux server can still apply it later. A late kill
    or window command from an earlier up can then stop or change a newer up's
    session of the same branch; `hack down` and `hack up` recover it. A late
    session creation leaves an empty session that the next `hack up` refuses;
    stop it with tmux.
  - A failed up releases only the helper holders it added, and only while it is the latest
    up of the instance to have its helpers ready and no `hack down` has started since
    (including one that was interrupted); otherwise the next `hack down` releases them.
  - The failed up's other failure handling is unchanged (for example, it still clears the
    instance's runtime-state entry), so check `hack ps --branch <name>` after such an
    overlap.
  - This applies to projects with `sharedHelpers`. If the shared helper instance lock stays
    busy for 10 s (for example, a third up is still waiting for a slow helper), ownership
    cannot be decided: the failed up keeps the lifecycle session and its helper holders,
    warns, and leaves them for `hack down` to stop.
- Claims live under `~/.hack/shared-helpers/<name>-<port>/` (or `$HACK_HOME`), shared by
  every project and branch that uses that helper name and port.
- Helpers are not part of the lifecycle mux session and do not appear in `hack logs`.

## Visibility

Lifecycle output appears in these views:

- `hack logs` includes lifecycle hook and process output alongside Compose logs.
- `hack logs <name> --follow` can wait for the first output of a persistent process. A request for that process alone reads the project log without starting Docker.
- `hack projects --details` includes a `Startup & lifecycle` section with hooks + persistent processes.
- Runtime inventories include persistent lifecycle processes as synthetic services.
- The macOS project detail view includes a `Startup & Lifecycle` section in the main project overview.

## Runtime behavior

For detached whole-project Compose startup, a failed start or unconfirmed stop needs
inspection rather than an assumption that the instance is absent.

```mermaid
---
title: Compose instance outcomes
---
stateDiagram-v2
  direction TB
  state "Needs inspection" as Inspect
  state "Startup accepted" as Ready
  [*] --> Absent
  Absent --> Starting: hack up
  Starting --> Ready: startup verified
  Starting --> Inspect: start failed
  Ready --> Stopping: hack down
  Stopping --> Absent: stop confirmed
  Stopping --> Inspect: stop not confirmed
  Inspect --> Stopping: retry hack down
  classDef ok stroke-width:1.6px
  classDef wait stroke-width:1.6px
  class Ready ok
  class Inspect wait
```

This is an outcome view, not a persisted state enum or an exhaustive map of
repeated commands. Failed startup can leave containers to inspect with `hack ps`;
an ownership error or unavailable cleanup check never proves absence. Restart's
preserved-runtime rules are described separately below. Accepted startup can
include running services and recognized one-shots that completed successfully.

### `hack up`

Detached whole-project startup resolves the environment before hooks, starts host
processes before the engine, and verifies service states after the after hooks.

```mermaid
---
title: Compose startup phases
---
stateDiagram-v2
  direction TB
  state "Detached startup" as Startup
  state "Startup accepted" as Ready
  state "Inspect failure" as Inspect
  [*] --> Startup
  state Startup {
    state "Resolve environment" as Env
    state "Before hooks" as Before
    state "Host processes" as Processes
    state "Compose up" as Engine
    state "After hooks" as After
    state "Verify service states" as Verify
    [*] --> Env
    Env --> Before: valid contract
    Before --> Processes: hooks succeed
    Processes --> Engine: processes prepared
    Engine --> After: command succeeds
    After --> Verify: hooks succeed
    Verify --> [*]: services acceptable
  }
  Startup --> Ready: all phases pass
  Startup --> Inspect: any phase fails
  classDef ok stroke-width:1.6px
  classDef fail stroke-width:1.6px
  class Ready ok
  class Inspect fail
```

Persistent before hooks start in list order without waiting for their process to
exit; the following process phase handles `lifecycle.processes`. On failure,
cleanup targets only what this operation owns and may refuse an uncertain stop;
the shared-helper retention and ownership rules above still apply. Service-scoped
commands skip these project-wide hooks, and native command limits are separate.

1. Resolve env contract (and optionally prompt for missing required env in interactive shells).
2. Run `lifecycle.up.before` hooks in order.
3. For `up.before` hooks with `persistent: true`, start each as a managed lifecycle process and continue immediately.
4. Start lifecycle processes (if any) inside the same dedicated lifecycle session.
5. Run `docker compose up` (or `up -d` when `--detach`).
6. Run `lifecycle.up.after` hooks.
7. Inspect the selected services and reject incomplete startup; recognized successful
   one-shots count as completed rather than failed.

Before starting persistent work, Hack reconciles the expected lifecycle session with
`.hack/.internal/lifecycle/state.json`:

- A session whose mux ownership token, saved definition hash, and live process windows all match is
  adopted without starting duplicate processes.
- A token-owned stale session is replaced. Pre-ownership tmux sessions are replaced only when saved
  state, checkout path, creation time, and window count provide deterministic legacy ownership proof.
- A same-name session without matching ownership proof is left untouched and `hack up` fails with an
  actionable collision error.

If the operation later fails in Compose or `up.after`, Hack removes only the lifecycle session created
by that operation. The same exact-token cleanup runs for supported `SIGINT` and `SIGTERM` paths, including
signals received while the mux session is still being initialized.

After an interrupted Compose launch, Hack retains its launch name and environment
selection while the stack still has containers or networks, including stopped
containers left by foreground Ctrl-C. Use `hack down` to remove the stack and clear
its saved launch.

### `hack down`

1. Run `lifecycle.down.before` hooks.
2. Run `docker compose down`.
3. Stop lifecycle processes by killing the lifecycle session.
4. Run `lifecycle.down.after` hooks.

If `lifecycle.down.before` fails, shutdown is aborted before Compose or lifecycle processes are
stopped. `hack restart` preserves the same guard semantics during its down phase.

If a concurrent foreground finalizer removes the same owned lifecycle session during shutdown,
Hack accepts a fresh, explicit absence check. Missing ownership metadata by itself, a changed token,
or an unavailable session check still refuses cleanup.

### `hack restart`

`hack restart` runs the down lifecycle hooks and stops owned host processes, but preserves the
current Compose runtime until preflight succeeds. It then force-recreates services and attempts a
repair start if recreation fails. This avoids destroying a healthy stack before env and registry
checks have passed. `hack restart <service...>` is service-scoped: it skips project-wide lifecycle
hooks, initializes declared shared dependency caches before replacing their selected consumers,
uses `--no-deps`, and verifies only the selected services. Failed cache initialization leaves the
existing consumers running.
From the primary checkout, it targets only the base Compose/lifecycle instance. A linked worktree uses
its isolated derived branch instance, and `--branch <name>` targets only that explicit branch.

### `--json`

`hack up`, `hack down`, and `hack restart` accept `--json`. A lifecycle hook failure surfaces as
`{ok: false, error: {code: 'E_LIFECYCLE_FAILED', message}}`; a `docker compose` failure surfaces as
`E_COMPOSE_FAILED`. If Compose exits successfully but one or more containers remain `created`, exit
non-zero, or enter another failed runtime state, Hack returns `E_STARTUP_INCOMPLETE`. Successful
one-shot services (`exited` with code 0) are reported under `services.completed` and do not fail startup.
Hack recognizes dependency installers, services with explicit `restart: "no"`, services labeled
`hack.service.one-shot=true`, and services
referenced by another service with Compose `condition: service_completed_successfully`. An unrelated
service that merely exits zero is still treated as incomplete startup.

![Compose startup observation](diagrams/compose-startup.svg)

[Diagram source](diagrams/compose-startup.mmd).

Detached startup re-reads transitional states within the remaining start budget.
It corroborates container IDs before accepting running or completed services, so
an old completed container cannot stand in for a replacement that has not started.
`created` with exit code 0 is pending, not successful completion. Image preparation
and lifecycle hooks do not consume the observation budget. Each inspection keeps
its normal 15-second timeout, and two initial reads are allowed even when Compose
used the whole start budget. Only retries for pending or changing observations
use the remaining budget. Inspection failures return the Docker/Compose error
without retrying it as a missing service.
Lifecycle failures are one of the primary consumers of the `--json` error envelope,
since hook and process startup are common failure points around `hack up`.

### Activity log

Every `hack up`, `hack down` and `hack restart`, on either backend, appends one
names-only record (time, project, branch, action, origin, backend, outcome,
error code, phase, failed services, duration) to `<hack home>/activity.jsonl`;
`hack activity --json` reads it newest first. `HACK_ORIGIN` (`cli`, `app`,
`autostart`, `agent`) names who asked, with coding-agent shell markers
auto-detected as `agent` when `HACK_ORIGIN` is unset. See the
[activity log reference](./reference/activity-log.md).

## Sessions backend

Lifecycle processes run in a tmux session, using the same selection rules as `hack session`. tmux is the only multiplexer; `zellij` is refused with a message that says to install tmux.

Config:
- Project: `.hack/hack.config.json` → `sessions.mux = auto|tmux|none` (`auto` detects tmux only)
- Env override: `HACK_SESSIONS_MUX=auto|tmux|none`

New mux sessions append `--lifecycle` to the exact Compose project name. A
branch instance named `<project>--<branch>` uses
`<project>--<branch>--lifecycle`. Hack can still reuse or stop verified sessions
recorded under the earlier name.

Lifecycle hooks and processes run on the host. They receive the selected overlay's `global` values
plus `host` overrides, with `host` taking precedence. Service-scoped values remain container-specific
unless a host command explicitly selects that scope with `hack host exec --scope <service>`.

Notes:
- If no mux backend is available, lifecycle process startup fails with an actionable error.
- Teardown is implemented by killing the lifecycle session; anything running inside that session will be stopped.
- Current lifecycle sessions carry the same random ownership token in mux metadata and persisted state.
  Cleanup requires an exact token match; deterministic names alone never authorize session teardown.
- Healthy-session adoption also matches a stable SHA-256 fingerprint of the effective overlay and
  sorted lifecycle environment. Environment names, keys, and values are never persisted; changing an
  overlay or value replaces the owned session so host helpers cannot retain stale configuration.
- For tmux-backed lifecycle sessions, Hack also persists the pane PID and the wrapped command's actual
  process-group metadata to `.hack/.internal/lifecycle/state.json`, with per-hook/process output logged to
  `.hack/.internal/lifecycle/*.log`. Those logs hold hook and process output verbatim and
  unredacted, so a value a hook prints is stored there: the directory is private (0700) and each
  log is private (0600), owned by you, and Hack never writes it through a symlink (a persistent
  process's shell appends with `>>`, so a same-user replacement during its session is followed
  until Hack's next record). An older log that group
  or others could read is moved aside to `<log>.before-private-<time>` (made private, with its
  history) and a new private log is started before the next record, so a reader that already had
  the old file open sees no new output; an older directory is tightened to 0700. If a
  hook's log cannot be written (a refused path, an I/O error), Hack writes nothing through it,
  reports that once and still runs the hook and the ones after it, showing their output; it is just
  not saved. A persistent process is not started while its log is unsafe, since its shell would
  follow a link. Private modes do not protect
  them from your own tools, agents or backups. A persistent process's output reaches its log
  through a FIFO (mode 0600) in a directory that `mktemp -d` creates privately; if it cannot be
  created, the process is not started. If tmux pane state disappears before teardown, `hack down` still uses that persisted metadata to clean up any live lifecycle process groups instead of leaving orphaned host processes behind.
- `hack doctor` reports stale lifecycle state, leaderless process groups, ownership collisions, and
  ownership-proven sessions with no running Compose instance. Recently updated sessions are treated
  as possible in-flight startups for five minutes and stay untouched. `hack doctor --fix` reaps only
  established orphans after rechecking runtime liveness and mux ownership; unverified same-name
  sessions stay untouched.
- Runtime hygiene also warns when regular Compose services are stuck in `Created`, including stacks
  left behind by an interrupted startup. This check is diagnostic only; inspect the explicit target
  with `hack ps --json` before deciding whether to retry or tear it down.

## Tips

- For long-running setup commands, use either `lifecycle.processes` or `lifecycle.up.before` with `persistent: true`.
- For local proxy/tunnel helpers that bind fixed ports, prefer `singleton.ports` with `onConflict: "adopt"` so `hack up` can reuse an already-running external tunnel instead of racing it. Adopt only checks that every configured port is occupied, not health, identity, or readiness; pair it with a `lifecycle.up.before` identity check.
- Keep non-persistent hooks short and deterministic.
- Store lifecycle secrets in `hack.env.*.yaml` as encrypted `secure:` values and prefer runtime injection over relying on `.hack/.env`.
- If a hook requires interactive auth (e.g. browser-based SSO), it will still work; it runs with `stdin: inherit`.
- Global `--no-interactive` (or `HACK_NO_INTERACTIVE=1`) affects only the env-prompt step in `hack up`
  (step 1 above): with prompting disallowed, missing required env is never prompted for — the run
  fails fast with an actionable error instead of blocking on a prompt, following the same
  `--no-interactive` convention used across the CLI (documented defaults or `E_INTERACTIVE_REQUIRED`).
  It does not change hook `stdin` behavior — a hook that itself blocks on interactive auth still
  blocks under `--no-interactive`.

## Experimental built-in runner

Set `lifecycle.runner` to `"supervisor"` to use the built-in Rust host-process
owner; the default remains `"mux"`. The supervisor executable must be available
beside Hack. The [supervisor contract](./lifecycle-supervisor.md) records delivery
and platform qualification. This opt-in does not provide a PTY: stdin is null,
stdout/stderr are pipes, and commands requiring a terminal must use a
noninteractive mode or an interactive workspace.

Supervisor lifecycle processes do not appear as tmux sessions. Watch their output
with `hack logs -f <name>`. Stop and restart use the recorded owner even after the
runner setting changes. Neither runner restarts a persistent command that exits or
crashes: it stays down, its exit is recorded, and status reports it as not live.
Run `hack restart` (or `hack up`) to start it again. Automatic restart with backoff
is not part of this opt-in. Unknown shutdown retains the ownership record and any
shared helper holders, and fails so `hack down` can be retried. Shared helper
commands themselves keep their existing ownership contract in this unit.

### Refused ownership state

For projects that have never published supervisor ownership, an empty or
unparsable legacy `.hack/.internal/lifecycle/state.json` is moved to a private
`state.json.legacy-<timestamp>-<id>` sibling, with one explanation, and treated as
empty. This recovers interrupted non-atomic writes from older mux versions.
After a project has used the supervisor, the durable `supervisor-state` marker
disables that fallback: losing ownership may hide running native commands. With
that marker present, a missing `state.json` is also refused rather than read as
"nothing running", so `hack down`, status and runner changes cannot skip native
retirement. Removing entries rewrites the file; Hack never deletes it.
Unsafe files (including symlinks, hard links and foreign ownership) and
semantically invalid records still refuse under both runners. State mutations
now serialize on `state.lock` and publish atomically with mode 0600.
Global project listings continue and mark the affected project's
lifecycle as `state_unreadable`; this is unknown, not stopped.

To recover, inspect that project's state file and the processes or sessions it
records. Confirm identity before stopping any leftover work; a PID alone may have
been reused. Preserve the file for diagnosis. Once the recorded work is confirmed
stopped, seek an ownership-state repair; do not hand-edit or discard ownership
records while commands may still run. A
symlink, foreign owner, or unreadable directory needs its owner to repair the path
before Hack can safely proceed. `hack doctor --fix` does not bypass these checks.

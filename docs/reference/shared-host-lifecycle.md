# Shared host helper lifecycle contract

A shared host helper is a long-lived local process that several branches or clients
use through one fixed loopback port: an issuer bridge, a local API proxy, a database
port-forward or an opt-in tunnel. This contract defines how Hack starts, adopts,
reuses and releases such a helper without killing a process it does not own.

Source: [`src/lib/shared-host-lifecycle.ts`](../../src/lib/shared-host-lifecycle.ts).
Fixtures: [`tests/shared-host-lifecycle.test.ts`](../../tests/shared-host-lifecycle.test.ts).

Status: projects use this contract through `lifecycle.sharedHelpers` in
`hack.config.json` (see [Lifecycle & startup](../lifecycle.md#shared-helpers)):
`hack up` and `hack restart` ensure each helper, and `hack down` releases it.
Project wiring: [`src/lib/project-shared-helpers.ts`](../../src/lib/project-shared-helpers.ts).
Other consumers (bounded external claims and opt-in tunnels) adopt it in their own
changes. The existing `lifecycle.singleton` port check is unchanged. It adopts any
listener on the configured ports; this contract adopts only a listener that proves
its identity.

## States

| Axis | Values | Meaning |
| --- | --- | --- |
| Ownership | `owned` | Hack started the helper and holds an exact process claim. |
| | `adopted` | Someone else started it; its identity endpoint matched. Hack never signals it. |
| | `disabled` | The helper is off. Hack takes no lock, writes no claim and starts no child. |
| Phase | `starting` | Owned child spawned and claimed; readiness not yet proven. |
| | `ready` | The identity endpoint answered for the expected helper and upstream. |
| | `failed` | One closed failure reason (below). Terminal for this call. |

A disabled public tunnel is the `disabled` case: it never spawns a child.

## Identity and readiness

The helper serves a JSON identity endpoint on `127.0.0.1:<port><identityPath>`:

```json
{ "helper": "issuer-bridge", "upstream": "https://issuer.branch-a.test", "pid": 4242 }
```

- `helper` must equal the expected helper kind. Otherwise the listener is foreign.
- `upstream` must equal the upstream this branch requires. Callers derive it per
  branch. A shared helper serving another upstream is refused, never retargeted.
- `pid` is optional. When present for an owned helper, it must equal the claimed PID.
  A different process answering for the port is foreign.

Readiness is this identity answer. A live process, an open port or a sleeping
placeholder is never readiness. Each probe has its own timeout and reads at most
4 KiB; a larger answer is not an identity.

## Persisted claim

The claim is `<stateDir>/<name>.claim.json`, owner-only (0600), at most 8 KiB,
replaced atomically, and parsed strictly (exact keys, version 1):

```json
{"version":1,"helper":"issuer-bridge","port":4100,"ownership":"owned","phase":"ready","pid":4242,"birth":"Mon Oct 19 10:00:00 2026","holders":["branch-a","branch-b"]}
{"version":1,"helper":"issuer-bridge","port":4100,"ownership":"adopted","holders":["branch-a"]}
```

The lock is `<stateDir>/<name>.lock`. Every branch or client that uses one helper
port must pass the same `stateDir` and `name`: the state directory belongs to the
helper, not to each caller. The claim and lock are the only coordination between
clients, and Hack cannot see a claim in another directory. A client with a
different `stateDir` or `name` takes a different lock and finds no claim. If the
running owned helper answers its identity check, that client adopts it as if
someone else had started it. The owner's last release then stops the helper while
the other client still holds it, and the two clients' starts are not serialized.
Derive both values from the helper and its port, never from the branch or
checkout.

- Ownership is the pair `pid` + `birth`. `birth` is the process start time from
  `ps lstart`, always read with `TZ=UTC0` and `LC_ALL=C`. `ps` prints `lstart` in
  local time, so without a fixed zone two clients with different `TZ` values, or a
  host whose zone changes, would see different births for the same live process.
- The claim is live only when the census shows that exact pair. A missing PID, or
  the same PID with a different birth time (PID reuse), makes the claim stale. A
  stale claim grants nothing. Hack discards it and never signals that PID.
- A zombie (a process that has exited but that its parent has not reaped yet,
  `ps` state `Z`) counts as exited. It runs no code and holds no listener, and its
  PID cannot be reused until it is reaped. So a stop that leaves the helper a zombie
  is `stopped`, and a claim whose helper is a zombie is stale. Otherwise a helper
  that crashed under a suspended starter would block every restart until that
  starter resumed.
- One exception: if a stale owned claim's PID still answers the identity endpoint
  as the expected helper, ownership is uncertain. Hack keeps the claim and fails
  with `claim-invalid`. It neither adopts the helper (which would drop the owned
  record and leak the helper on the last release) nor signals it.
- `holders` names the branches or clients that use the helper. Holders carry over
  when a stale owned helper is restarted.
- A malformed, oversized, unreadable, symlinked or group/world-accessible claim, or
  one for a different port, fails closed with `claim-invalid`. Hack does not start,
  adopt or stop anything until an operator inspects it.
- A census that did not observe the calling process (for example `ps` failed) fails
  closed with `census-unavailable`. An empty census never reads as "every claimed
  process is gone".
- Each census, including the one that re-checks births before a signal, may run
  for up to `SHARED_HOST_CENSUS_TIMEOUT_MS` (10 s) before `ps` is killed and the
  census counts as failed. `ps` usually answers in well under 100 ms, but a loaded
  host gives it little CPU: at a load average of 250-290 on an 18-core Mac, some
  censuses took longer than 2 s. The guard is a hang limit, not a latency target,
  so one census can overrun a start deadline or a stop wait by up to that much.

## Start (`ensureSharedHostHelper`)

1. `enabled: false` returns `disabled` immediately.
2. Take the helper's exclusive lock (`<stateDir>/<name>.lock`, the projects-registry
   lock protocol: hard-link publication, dead-owner reclamation by `ESRCH` only).
   Competing starters wait in turn (`lock-waiting`, then `lock-acquired`). One
   deadline bounds the lock wait, the port probe, the spawn and readiness.
3. A live owned claim is reused. The starter waits for readiness and adds its holder.
   It does not spawn a second helper.
   - A `ready` helper may serve other holders, so if readiness fails the starter
     leaves it running and returns the failure.
   - A `starting` claim seen under the lock has lost its starter, because a starter
     holds the lock until its helper is ready or stopped. If that helper still
     cannot become ready (`deadline`, `child-exited`, `foreign-listener`,
     `wrong-upstream`), the starter stops it through its birth-verified tree and
     removes the claim. `cancelled` and `census-unavailable` leave it recorded.
4. Otherwise, if the deadline has already passed, return `deadline`. Then probe the
   port:
   - identity matches: write an `adopted` claim and return `ready/adopted`;
   - wrong upstream: `wrong-upstream`; another helper, a non-identity answer or a
     listener that stays silent for the full probe timeout: `foreign-listener`.
     Either way the listener keeps running and no child is spawned;
   - a probe whose timeout was shortened by the deadline and then timed out proves
     nothing about the listener: `deadline`;
   - connection failed (refused, reset or unreachable): confirm with a loopback
     bind probe. An occupied port is `foreign-listener`; a free port is spawned.
     The refused-connection error code differs by platform, so the error itself
     never proves absence.
5. Spawn through an exec gate in a new session:
   `/bin/sh -c 'IFS= read -r hack_gate || exit 0; [ "$hack_gate" = open ] || exit 0; exec "$@" </dev/null'`.
   The gate blocks on stdin. Hack reads the gate's PID and birth time, writes the
   `starting` claim durably, checks for cancellation, then writes `open`. `exec`
   keeps the claimed PID and birth time. If the starter dies or cancels before
   `open`, the gate reads EOF and exits, so no spawned helper is ever left running
   without a claim.
6. Probe readiness with exponential backoff (`initialMs` doubling to `maxMs`).
   Every attempt first confirms that the claimed process is still live
   (`child-exited` otherwise). Cancellation (an `AbortSignal`) interrupts the probe
   and the backoff sleep.
7. On readiness, mark the claim `ready` and return `ready/owned`. Every `ready`
   result carries `holderAdded`: whether this call recorded the holder. It is
   decided under the lock, so a caller that rolls back a failed operation releases
   only the holder that operation added. On any failure of
   a freshly spawned child (`deadline`, `cancelled`, `child-exited`, foreign
   answer), stop its birth-verified process tree and remove its claim. If the stop
   cannot be confirmed, keep the claim so the process stays recorded.

The child receives only the environment the caller passes. Hack never inherits the
runner environment, and the argv is executed directly, not as a shell string.

The optional observer is awaited for each progress event. If it throws, Hack cleans
up and rethrows that error unchanged: a gate that has not opened is closed and its
claim removed, and a helper started by this call is stopped. A holder recorded
before the error stays recorded until it is released. Other errors raised while the
lock is held are reported as `claim-invalid` (a refused claim path) or
`state-unavailable`, never as `lock-unavailable`.

## Release (`releaseSharedHostHelper`)

Under the same lock, remove the holder:

| Remaining holders / claim | Result | Effect |
| --- | --- | --- |
| others remain | `retained` | Claim rewritten; helper untouched. A holder that was not recorded changes nothing. |
| none, adopted | `released-adopted` | Claim removed; the adopted process is never signalled. |
| none, owned, live | `stopped` | TERM, bounded grace, then KILL for the captured tree; each signal re-checks the birth time. Claim removed only after every member's exit was observed. |
| none, owned, stale | `stale-cleared` | Claim removed; nothing is signalled. |
| none, owned, stop unproven | `stop-unconfirmed` | Claim kept with no holders. |

A release that cannot take the lock within its timeout returns `lock-unavailable`
and changes nothing.

### What `stopped` means

`stopped` is a statement about observed exits, not about signals sent. Release
reports it only after a process census, taken after the signals, shows that every
member of the captured tree has exited. The wait is bounded and named:

1. TERM to the captured tree, then poll every 50 ms for up to `graceMs`
   (`SHARED_HOST_RELEASE_GRACE_MS`, 2000 ms, when omitted; a failed start uses
   1000 ms).
2. KILL to the members still running, then poll for up to
   `SHARED_HOST_KILL_CONFIRM_MS` (1000 ms).
3. If a member is still running when that wait ends, the result is
   `stop-unconfirmed` and the claim is kept, so the process stays recorded.

A member's exit is observed when its PID is gone from the census or is a zombie
(`ps` state `Z`: exited, not yet reaped). Zombie handling is the same on Linux and
macOS. On Linux an orphaned helper (its starter died) is reaped by init or a
subreaper, which can lag behind the stop by any amount. A process that has exited
holds no listener or open file, so waiting for the reaper would add nothing.

A PID that still runs never counts as exited, even when the census shows another
birth time for it. Linux `lstart` can drift with the wall clock (see "Not covered
here"), so that row may be the same helper. PID reuse inside one stop wait is not
plausible, so the only cost is an honest `stop-unconfirmed`. A census that fails
during the wait proves nothing either way. Polling continues until the deadline.

Everything that checks whether a claimed process is running uses one predicate,
`isSharedHostProcessRunning`: the exact PID and birth, not a zombie. The test
fixtures use the same predicate. A zombie-blind check could see a helper that
release had correctly reported `stopped` as still alive. That explains the
Linux-only fixture failure tracked as HACK-1336.

Hack never kills by port number, process name or pattern (`pkill`, `lsof -t | xargs
kill`). It only signals processes in the captured tree of a birth-verified claim.

## Lost parent

| Starter dies | Outcome |
| --- | --- |
| before the claim is written | The gate reads EOF and exits; no claim, no process. |
| after the claim, before `open` | The gate exits; the claim is stale and the next starter discards it. |
| after `open`, before readiness | The claim stays `starting`. The next starter reuses it if it becomes ready. If it never does, the next starter stops it and removes the claim, and a later start spawns a fresh helper. |
| after readiness | The helper is running and recorded. The next starter reuses it (`claim-reused`). The last holder's release stops it. |

A holder whose client died stays recorded until it is released. This keeps the
helper running (safe), rather than stopping it under another branch.

## Closed diagnostics

Every failure is one of these reasons with a fixed message. Messages never include
paths, argv, environment values, upstream URLs or response bodies.

`foreign-listener`, `wrong-upstream`, `claim-invalid`, `state-unavailable`,
`census-unavailable`, `lock-unavailable`, `port-probe-failed`, `spawn-failed`,
`child-exited`, `deadline`, `cancelled`.

Progress events are also closed: `lock-waiting`, `lock-acquired`, `claim-stale`,
`claim-reused`, `adopted`, `spawned`, `claimed`, `gate-opened`, `probe-retry`,
`ready`, `stopped-after-failure`.

## Fixture receipts

`bun test tests/shared-host-lifecycle.test.ts` runs portable local fixtures. Each
fixture is a Bun process on a loopback port with a private HOME. No Docker, real
HOME, keychain or privileged effect is involved. The file runs in one of the hosted
macOS `test shard i/8` jobs; it stays in the macOS pool on every run because
it is platform-sensitive. The required `test` check accepts success or
cancelled-only results, while failure or skipped shard results still fail unless
the pull request's change scope leaves the bun shards out (see
`scripts/ci-change-scope.ts`). It is also registered in the hosted Linux
`linux-process-lifetime` job. A Linux
pass is a receipt only once that hosted job has run it.

| Scenario | Asserted behavior |
| --- | --- |
| disabled helper | No lock, claim or child. |
| owned start | Claimed before the gate opens; the endpoint serves the branch upstream; the last release stops it. |
| healthy shared helper | Adopted; endpoint served; release never signals it. |
| wrong upstream | Refused, no spawn, no claim; the listener survives. The result contains no upstream value. |
| foreign listener | A silent TCP owner, a TCP owner that drops every connection, a different helper and an identity answer over 4 KiB are refused and survive. |
| concurrent starters | The first starter holds the lock while the second is shown waiting without acquiring it; then one spawn, both holders recorded, a sibling branch with another upstream refused, the first release retains and the last release stops. |
| different time zones | Clients with `TZ=UTC0` and `TZ=HST10` agree on the birth; the second reuses the owned helper, which stays owned and is stopped by the last release. |
| stale PID / reuse | A claim naming a live PID with a different birth time is cleared on release and discarded on start; that process survives. |
| stale PID still answering | A stale claim whose PID answers as the helper is kept (`claim-invalid`), not adopted; the process survives. |
| child restart | A crashed owned helper is replaced under a fresh claim; holders carry over. |
| child exits during start | `child-exited`; the claim is removed. |
| cancel before the gate | Abort after the claim: `cancelled`, the gate never opens, the gate exits, no claim, nothing served. |
| cancel during retry | Abort after three retries: `cancelled`, the owned placeholder is stopped, the claim is removed, and a bystander survives. |
| cancel during backoff | With a 60 s backoff, an abort returns within 15 s (stopping the owned child included). |
| placeholder is not readiness | A live non-listening child hits `deadline` within its bound and is stopped. |
| deadline spent in the lock wait | `deadline`, not `foreign-listener`; a healthy matching helper is not adopted and survives. |
| probe cut by the deadline | A silent listener gives `deadline` when the deadline shortened the probe, and `foreign-listener` after a full-length probe. |
| lost parent before gate | The starter is killed after claiming; the gate exits; the next starter sees `claim-stale`. |
| lost parent after gate, never ready | The next starter returns `deadline`, stops the abandoned helper and removes the claim; a later start spawns fresh. |
| lost parent after ready | The helper stays claimed; another client reuses it; the release by both holders stops it. |
| owned descendants | Release stops the helper and its grandchild; a bystander survives. |
| SIGTERM ignored | Release escalates to SIGKILL after the grace period: `stopped`. |
| slow census | The first `ps` of a release takes 2.5 s (longer than the 2 s process-tree default): release still returns `stopped`, not `census-unavailable`. |
| SIGTERM ignored briefly | A helper that keeps running for 600 ms after TERM, with a 10 s grace: release returns `stopped` only after the helper exits through its own TERM path. No KILL is sent, and the helper is no longer running when release returns. |
| exit observed by census | Simulated census: the helper keeps running for three polls after TERM and then shows as a zombie. Release waits for the fourth poll, sends no KILL, and reports `stopped`. |
| running PID with a new birth | Simulated census: after TERM the PID keeps running with another birth time (`lstart` drift). Release passes the member to the KILL step, waits the whole `SHARED_HOST_KILL_CONFIRM_MS`, then reports `stop-unconfirmed` and keeps the claim. The simulated signal boundary records the KILL request. In production the KILL step re-checks each birth time, so no signal reaches that PID. |
| census fails during the wait | Simulated census: the first three polls after TERM fail. Release keeps polling within the TERM grace, sends no KILL, and reports `stopped` when the fourth poll shows the helper gone. |
| exit late in the kill-confirm wait | Simulated census: the helper outlives a 100 ms TERM grace and leaves the census only 80% of the way into `SHARED_HOST_KILL_CONFIRM_MS` after KILL. Release keeps polling and reports `stopped`. |
| stop unconfirmed | With a simulated census and signal boundary (no real process can portably survive KILL), a tree that stays in the census gets TERM then KILL, gives `stop-unconfirmed` and keeps the claim with no holders. |
| unreaped zombie | A helper whose starter is frozen with `SIGSTOP` exits on TERM and stays an unreaped zombie; release reports `stopped` and removes the claim, and the fixture liveness check reads the zombie as not alive. |
| session and environment | The helper leads its own process group and does not see a runner-only variable. |
| impostor identity | A live `ready` claim whose port is answered by another PID fails `foreign-listener`; neither process is signalled. |
| invalid claim / no census | Malformed, other-port, group-readable and oversized claims, and an unavailable census, fail closed; nothing is spawned or signalled; the claim is kept. |
| release lock | A release while the lock is held times out with `lock-unavailable`; the claim and helper are unchanged. |
| observer error | The observer's error is rethrown; the waiting gate exits and no claim remains. |
| holder added | A repeat ensure by the same holder reports `holderAdded: false`; a new holder reports `true`. |

### Project and CLI receipts

`bun test tests/project-shared-helpers.test.ts` covers config parsing, the claim
directory and holder, the helper environment and the start/release wiring with real
fixture processes; it is registered in the same hosted Linux job.
`bun tests/e2e/run.ts --only=shared-host-helpers` drives the
same helper through the CLI on two branches of one project (`hack up`/`down
--branch`, fake Docker, isolated `HACK_HOME`):

| Phase | Asserted behavior |
| --- | --- |
| concurrent startup | Two `hack up --branch` runs in parallel: one owned helper, both holders recorded, the endpoint serves the upstream. |
| sibling with another upstream | `E_LIFECYCLE_FAILED` with `wrong-upstream` and no upstream value; the shared helper and its holders are unchanged. |
| first and last down | The first down retains the helper (still served); the last down stops it and removes the claim. |
| failed up | A Compose failure on branch A rolls back A's new holder only; branch B's holder and the helper stay. |
| child restart | A crashed owned helper is replaced under a fresh claim on the next up. |
| stale PID | A claim naming a live bystander PID with another birth is discarded; the bystander survives. |
| healthy shared helper | An identity-matching helper started elsewhere is adopted; down releases it and it keeps serving. |
| foreign port | A silent TCP owner fails `foreign-listener`, survives and leaves no claim. |
| shutdown during retry | SIGTERM to `hack up` while a never-ready helper is retried: the CLI exits 143 within 5 s, the owned child is stopped and the claim removed. |
| lost parent | SIGKILL to `hack up` leaves the helper recorded; the next up stops it at its deadline and a later up starts fresh. |
| down during a paused up | `hack up` is paused at Compose image preparation after its helpers are ready; `hack down` completes and stops the helper; the resumed up fails `E_LIFECYCLE_FAILED` and never runs `compose up -d`. |
| entry removed after start | After `hack up`, the `sharedHelpers` entry is removed from config; `hack down` still releases the recorded helper and stops it. |
| overlapping ups | A newer up adopts the session and helpers of an earlier up paused at image preparation. The earlier up then succeeds, fails in Compose, receives SIGTERM, or receives SIGTERM while the instance lock is held past its cleanup timeout; in every case the session, its ownership token and the helper survive. |
| down during up.before | An up waits in an `up.before` hook; a down completes; the up then fails `E_LIFECYCLE_FAILED`, starts no helper and runs no `compose up`. |
| disabled helper after down | An up is paused, a down completes, the helper is disabled, and a newer up succeeds; the earlier up still fails `E_LIFECYCLE_FAILED` and never runs `up -d`. |
| unreleased helper | With an unreadable claim, `hack down` exits non-zero with `E_LIFECYCLE_FAILED` naming the helper; the claim and helper are kept; after the claim is restored, down stops it. |

The pull request records the source mutations used as negative controls and which
test each one fails. Each test above that guards a single check was confirmed to
fail when that check is removed.

## Not covered here

- Public tunnel readiness against the intended external application route, with
  the trust that route needs. That probe is host- and provider-bound and belongs to
  the consumer (WU18-P06).
- Branch-specific URL derivation. Callers derive the expected upstream per branch;
  the helper endpoint this library returns is always `http://127.0.0.1:<port>`.
- PID reuse within one `lstart` second. Birth times have one-second resolution, the
  same assumption as the existing lifecycle process-tree helpers.
- Linux `lstart` drift. Linux `ps` computes `lstart` from the boot time, which can
  move when the wall clock is changed, so a live helper's birth can change. Start
  then fails closed if the helper reports its PID in the identity answer, but a
  release would read the claim as stale and clear it without stopping the helper.
  A drift during a stop is handled: it gives `stop-unconfirmed`, never `stopped`.
  macOS records the start time directly and is not affected.
- Model coverage. `tests/models/tla/shared-helper-instance` checks lifecycle-session
  ownership across overlapping ups and a down (see its README section); the claim
  protocol itself is covered by the fixtures above, not by a model. That model
  assumes a timed-out tmux command, whose client Hack killed, has no later effect.
  The code does not guarantee that: a stalled tmux server can still apply it, so a
  late kill or window command can reach a newer session of the same instance
  (recovered by `hack down` and `hack up`, not prevented). The README lists each
  case. A session-ID mutation fence for tmux would close it; it is tracked in
  HACK-1849 and is not in this slice.
- zellij lifecycle sessions. zellij is removed in v5; lifecycle sessions require
  tmux, which creates the session with its ownership token in one step.
- The daemon. It has no lifecycle surface today; shared helpers are started and
  released only by the CLI's `up`, `restart` and `down`.
- Migrating existing `lifecycle.singleton` configurations. `singleton` keeps its
  port-only adoption; moving a helper to `sharedHelpers` is an opt-in config change.
- Native (macOS VM) and container-runtime effects. These fixtures qualify the
  process and claim protocol only.

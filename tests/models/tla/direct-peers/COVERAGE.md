# Parallel worker connections

[DirectPeers.tla](DirectPeers.tla) models a worker connection during an
in-place restart. A worker takes the connection, checks the guest identity
and either sends one operation or drops the connection. A successful reply
lets a worker return the connection to the pool. An unknown outcome ends
that connection's use. A late disconnect can still fail the next request.

## Executable boundary

- The [scheduler](../../../../packages/hack-vmm/src/stack_runner.rs) creates
  a local `DagPeers` in `bootstrap_stack_session_until` or
  `restart_stack_session_until`. Only the latter shares the pool across stop
  and start. The pool goes away when the enclosing call returns.
- `DagPeers::take` removes one entry under the mutex. The worker discards
  expired entries and those that fail
  [`Session::is_idle`](../../../../packages/hack-vm-protocol/src/client.rs).
  The four-second window starts at checkout and includes host readiness
  work. An expired entry can be returned to the pool and then discarded.
- `run_dag_stop_keep_state` and `run_dag_start` compare both guest boot
  and agent incarnation with the primary session on every checkout. They
  call `recycle` only after a successful operation. The model treats a
  worker's start and readiness check as one operation.
- `dag_reuses_only_recent_idle_peers_across_restart_phases` uses a missing
  listener to distinguish successful reuse from opening a new connection.
  `dag_scheduler_fails_closed_on_peer_boot_or_incarnation_mismatch` includes
  a deliberately mismatched cached session. The
  [protocol tests](../../../../packages/hack-vm-protocol/tests/client.rs)
  exercise ownership, channel retirement, peer close and unsolicited bytes.

## Bounds and controls

TLC 1.7.4 on Temurin 17.0.20+8 explored 91 states at depth 11. Two workers
can compete for one session. The model permits at most one stop and one
start on it. `SeedForeign` injects a mismatched cached session to exercise
the second identity check. A real session has a fixed negotiated identity.

| Control | Deliberate change | Expected violation |
| --- | --- | --- |
| negative | Skip the cached identity check at start | Matching |
| old | Take an expired connection | Fresh |
| dirty | Take a connection that failed its idle check | Quiet |
| share | Let two workers take one connection | Exclusive |
| lost | Recycle after a lost reply | CompletedOnly |
| retry | Prepare to replay an operation with an unknown result | NoReplay |
| leak | Retain an idle connection after the command returns | Scoped |

Expiry and unread data are abstract observations. Identity verification
and dispatch are one transition. Time during checkout, other connections,
pool size, scheduling, wire framing, deadlines, crash persistence and
guest side effects lie outside this model. `NoReplay` concerns this session
only. The Rust caller must also avoid replaying a failed operation on a new
connection. A finite check establishes neither latency nor liveness.

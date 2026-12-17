# Direct scheduler choice

[DirectChain.tla](DirectChain.tla) checks the primary-session path in the
[stack scheduler](../../../../packages/hack-vmm/src/stack_runner.rs).
A strict chain can make progress on only one service at a time. The
scheduler keeps one connection when every consecutive pair of selected
services has a direct dependency. Removing an init service can break a chain.
A dependency through an omitted service does not count.

## Executable boundary

- `targets_form_chain` receives a validated topological order. The independent
  oracle enumerates all legal completed subsets and counts the next choices.
- `run_dag_stop_keep_state` stops dependents before dependencies.
  `restart_stack_session_until` records completed stops before starting again.
- `run_dag_start` uses `start_and_verify_one_service` before advancing.
  A failed stop or an interruption can leave partial state.
- `serial_targets_follow_the_selected_graph_in_topological_order` checks the
  predicate after selection. The test
  `parallel_wave_readiness_and_reverse_wave_stops_preserve_order_and_partial_failure`
  covers a missing peer socket and a failed stop after a successful one.
  `dag_scheduler_fails_closed_on_peer_boot_or_incarnation_mismatch` uses an
  independent sibling so workers must verify a second connection.

## Checked bounds

TLC 1.7.4 on Temurin 17.0.20+8 explored 9,805 states at depth 16. The model
enumerates all subsets of six forward edges on four ranks. Restart may omit
any services. A fresh start includes every endpoint of a declared edge.
`ExactChoice` checks the chosen path against the legal-prefix oracle.
`StopOrder`, `AllStoppedFirst`, `ParentsReady` and `Membership` constrain
the primary path.

| Control | Deliberate change | Expected violation |
| --- | --- | --- |
| negative | Open peers for every multi-service graph | ExactChoice |
| unfiltered | Classify the graph before skipping init services | ExactChoice |
| forward | Stop a dependency before its dependent | StopOrder |
| retry | Start after a failed stop | AllStoppedFirst |
| early | Start a dependent before readiness | ParentsReady |

Parallel dispatch is an abstract terminal step. The model omits worker
interleavings, handshake failures, journal writes, crash recovery, time and
guest effects. A readiness failure or interruption can abort the primary
path. The checks establish safety within the bounds and make no speed claim.

# Bridge batch (HACK-2442)

[BridgeBatch.tla](BridgeBatch.tla) models one foreground owner publishing a
batch of two bridges (route `r`, loopback port `p`) and a cleanup releasing
them, with one provider lease, container replacement and health loss at any
time, and owner and cleanup crashes between any two steps.

Charts (Pele, house theme): [start](../../../../docs/assets/diagrams/bridge-batch-start.light.svg),
[release](../../../../docs/assets/diagrams/bridge-batch-release.light.svg) and the
[request path](../../../../docs/assets/diagrams/bridge-batch-sequence.light.svg);
Mermaid sources sit next to them.

## Invariants (`Safe`)

| Invariant | In plain words |
| --- | --- |
| `IntentBeforeEffect` | No relay runs in the guest unless its slot's durable phase says it was started (`starting`, `running` or `stopping`). |
| `NoUnadmittedPublication` | A host listener is launched only after its own fence, in the same lease hold, observed a running relay whose container was the reserved, healthy incarnation. This is an admission property: the container can still change between that fence and the launch (the relay stays pinned to the fenced incarnation; forwarding and restart rebinding are `loopback-port-publication` and `service-restart-policy`). |
| `ListenerClosedBeforeRelayStop` | A relay is never stopped while its host listener still serves. |
| `ReleaseComplete` | A finished release leaves no relay and no live listener. |
| `ReadyComplete` | `ready` means every bridge of the batch is `running` and published. A ready owner can then shut down (Ctrl-C, `down`) or die, and cleanup releases the run. |

## Checked bounds

TLC 1.7.4, 2 workers, `MaxCrashes = 2` (owner and cleanup crashes share the
budget), two slots, one replacement and one health loss per container.
Positive: 14,674 distinct states, 46,907 generated, depth 35, no violation.

| Control | Guard removed or witness | Expected result |
| --- | --- | --- |
| `negative` | `EnforceIntent = FALSE`: relays start before `starting` is saved | `Safe` violated at `Relays` |
| `child-fence` | `EnforceChildFence = FALSE`: a child launches although its fence refused | `Safe` violated at `ChildLaunch` (container replaced after the batch) |
| `release-order` | `EnforceReleaseOrder = FALSE`: relays stop before listeners close | `Safe` violated at `CleanStop` (an orphan listener of a crashed owner) |
| `ready-reachable` | `NeverReady` | reached at `Await` |
| `release-reachable` | `NeverReleased` | reached at `CleanDrop` |
| `release-after-ready` | `NeverReleasedAfterReady` | reached at `CleanDrop` after a ready batch with both listeners published was shut down |
| `stale-stop-reachable` | `NeverStaleStop` | reached at `Fence3` (one slot stopped, the other running) |

Run by `bun run test:models` (`scripts/lib/tla-runtime-models.ts`, entry
`bridge-batch`).

## Source mapping and executable regressions

| Action | Source (`packages/runtime-core/src/provider/`) | Rust test walking it |
| --- | --- | --- |
| `Reserve` | `graph/bridges.rs` `reserve_publications` / `reserve_all` | `bridges::batch_tests::routes_and_ports_reserve_from_one_observation_in_one_update` |
| `OwnerAcquire`, `Fence1`, `Fence2`, `OwnerRefuse` | `start_bridges`, `start_selected` steps 1–3, `inspect_targets` | `target_restarted_before_relay_intent_refuses_with_nothing_recorded`, `health_lost_after_reservation_refuses_like_a_restart` |
| `Intent`, `Relays` | `start_selected` steps 4–5, `relay.rs` `start_all`, `relay-batch.sh`, `relay.sh` (`cached_binary` and `check_binary` verify SHA-256 content digest on both boot-local cache and staged `$root/relay` immediately before `fence_write launching` and relay fork; tampered cache is refused without overwriting) | `one_lease_starts_every_relay_with_one_guest_call_per_step` (asserts `starting` is on disk inside the relay call), `unconfirmed_relay_start_retains_every_launch_intent_for_cleanup`, `relay::tests::batch_wrapper_runs_each_slot_with_its_arguments_and_the_payload`, `relay::tests::cached_relay_same_metadata_tampered_bytes_refuses_before_fork` |
| `Fence3` | `start_selected` step 6 | `target_restarted_mid_batch_stops_only_its_relay_and_refuses` |
| `Spawn`, `Await`, `Shutdown` | `foreground/publishers.rs` `Publishers::start`, `await_published` | macOS only: type-checked; exercised by the native fixtures and the lead's VM runs |
| `ChildAcquire`, `ChildFence`, `ChildLaunch` | `bridges.rs` `connect_waiting`, `publish_bridge` (overlapped container target inspect and relay inspect under one provider lease hold, then `publication::launch`), and `publication_upstream_admitted` (called from macOS `foreground/publishers.rs` under the same exclusive provider lease right after `admit_ready_service` proved the guest relay, re-reading the host bridge store, live container target/`boot_id`, and upstream socket path/owner/port/hostnames without repeating the guest `relay::operate("inspect")` exec) | `health_lost_after_reservation_refuses_like_a_restart` (child fence), `bridges::tests::admitted_publication_revalidation_skips_second_relay_inspect_but_keeps_store_and_target_fences` |
| Before `CleanAcquire`, after `CleanDrop` | `graph/bridges/cleanup.rs` `capture_for_cleanup` and `verify_selected_helpers` join bounded read-only slot observations under the engine lease. Only complete live evidence on an unchanged registry may enter enrollment. An inspection hint discards the batch and requires the existing retirement checks and fresh capture. Errors refuse. | `live_snapshot_pins_each_helper_once_under_the_same_registry`, `live_snapshot_never_enrolls_a_partial_batch`, `live_snapshot_refuses_changed_assignments_serial_or_binding`, `cleanup_probe_distinguishes_retirement_from_uncertain_observation`, `cleanup_hint_is_distinct_from_guest_failure_and_pid_reuse`, `cleanup_observations_honor_the_fixture_thread_and_skip_earlier_boot_helpers`, `cleanup_verification_joins_siblings_and_reports_first_slot_error` |
| `CleanAcquire` … `CleanDrop` | `bridges.rs` `release_selected` (#1015; before it, `release_run` ran the same phases one slot at a time), `begin_release_run` / `finish_release_run` (in live-owner `cleanup_owned` with `parallel_immutable_removal`, Phase 1 retires host publications and persists durable `stopping` before `cleanup-intent`, then `graph/mod.rs` `run_bridge_and_stop_overlap` overlaps Phase 2 guest relay `stop`+`remove` with `shutdown::stop_owned`, joining both branches and preserving bridge-error precedence; fenced recovery callers keep serial `release_run`), `publication.rs` `release_reservations`; `CleanStop` and retirement continue to require exact expected digest (`check_binary`), matching the pre-exec SHA-256 check | `release_retires_each_phase_for_the_whole_run_in_order`, `refused_batch_stop_keeps_every_slot_and_the_next_release_resumes`, `split_release_retires_publications_and_persists_stopping_before_guest_teardown`, `split_release_drops_host_only_slots_without_deferred_guest_work`, `split_release_failed_phase2_guest_stop_retains_durable_stopping_and_recovers_on_retry`, `graph::wave7_perf_tests::bridge_and_stop_overlap_runs_concurrently_and_preserves_error_order_and_join` |
| `CleanCrash`, `OwnerCrash` | process death; the kernel releases the `flock` lease | the resume tests above |

## Assumptions and what is not covered

- A fence is one atomic read; the real fence is several engine GETs under the
  lease. The child's fence and its launch are separate steps, and nothing
  re-checks the target between them: the model admits a change there, and the
  property is stated as admission by the observation, not freshness at launch.
- The per-slot `stop_slot` used for a slot found stale after its relay started
  is one step; its own phases are covered by `relay-fence` and
  `relay-lifecycle-barrier`.
- Journal saves are atomic. Single-step pending-journal recovery of the
  publication journal is `publication-journal`; the release keeps one entry
  removal per save so that recovery still applies.
- Outside this model: partial effects inside one guest batch call (some relays
  started, the call refused), a crash between spawning two children, a crash
  inside `Fence3`'s host and guest stop of a stale slot, the macOS same-lease
  `publication_upstream_admitted` shortcut (not modeled separately from
  `ChildFence`), and concurrent interleaving between Phase 2 bridge teardown
  (`finish_release_run`) and container shutdown (`shutdown::stop_owned`) in
  `cleanup_owned`—including states where container shutdown completes and
  commits `shutdown.json` while bridge teardown fails or remains at durable
  `stopping` before a later fenced recovery retry. Those states are covered by
  the Rust regressions listed above rather than `BridgeBatch.tla`. The per-slot
  `relay-fence` and `relay-lifecycle-barrier` models cover a single slot's
  phases; their composition with the batch is not checked here.
- One guest boot. Earlier-boot relays (marked `stopped` without a guest call)
  are covered by Rust tests, not this model.
- No liveness: the model does not claim that a waiting child or a cleanup
  eventually runs. Real `flock` fairness, guest scheduling, publisher process
  identity, kqueue stop and filesystem durability remain implementation and
  Apple Silicon VM gates.

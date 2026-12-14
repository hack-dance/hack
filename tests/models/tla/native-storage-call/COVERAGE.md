# Interrupting a native storage check

[StorageCall.tla](StorageCall.tla) follows a single call under one exclusive
provider lease. A pending record blocks reuse until the caller can prove that
its work ended. The model separates stopping the current attempt from letting
a later attempt prove ownership again.

![When a storage check may release its pending record](../../../../docs/diagrams/native-storage-call.png)

[Diagram source](../../../../docs/diagrams/native-storage-call.mmd) ·
[Scalable diagram](../../../../docs/diagrams/native-storage-call.svg)

## Transitions

| Model | Implementation |
| --- | --- |
| `Pending` | `Intent::begin` creates the private record and retains its file and directory identities. The guest has accepted no command. `ExecFailure::BeforeStart` includes connection failure, payload refusal and a full job table that rejected every start. |
| `Dispatch` | `inspect_identity` or `invoke` sends a request. An error after a possible start, an invalid identity, malformed bytes or a reply for another operation leaves completion unconfirmed. |
| `Validate` | A helper inspection matches its saved identity, or `Request::decode_reply` accepts the reply for this operation. Reading a root or verifying a witness cannot seed it. |
| `Complete` | The normal path verifies the guest, receipt, lease and pending record after the operation. A seed also requires the post-call inspection. |
| `Fail` and `Settle` | `Call::check` and `Call::failed` can finish the record on cancellation, expiry or proven failure before admission, or after a confirmed read. It requires the same owner, boot, disk, saved receipt, lease and pending record. The caller still fails and drops the incomplete use, revoking the lease. |
| `Change` or `Crash` | Lost identity evidence prevents release. A crash before completion leaves the pending record without a live capability. |
| `Reopen` | A fresh lease must pass `reopen_with` and verify the saved tool again. It cannot clear another caller's record, replay a write or reuse the failed lease. |

The source is in
[the persistent data tool](../../../../packages/runtime-core/src/provider/graph/native/persistent_data/tool/lifecycle.rs),
[its pending record](../../../../packages/runtime-core/src/provider/graph/native/persistent_data/tool/intent.rs)
and [the witness codec](../../../../packages/runtime-core/src/provider/storage_root_witness.rs).
The [lifecycle tests](../../../../packages/runtime-core/src/provider/graph/native/persistent_data/tool/lifecycle/tests.rs)
interrupt all eight checks for reads and seeds. They also cover the root
reply, replacement of the receipt or pending file, changed ownership,
unknown transport and wrong-operation replies. The
[agent tests](../../../../packages/runtime-core/src/provider/agent_v2.rs)
distinguish a rejected payload from losing a reply after `Start`.
The installation of a new helper is a separate multi-step transaction.
Its incomplete upload never authorizes reuse.

## Checked bounds and limits

The positive run explores **45 distinct states** for two operation classes,
three possible failure points and a one-way loss of identity evidence.
`Safe` forbids releasing uncertain work. `NoFalseRetention` requires a
confirmed idle call with intact evidence to release its record on interruption.

| Configuration | Expected result |
| --- | --- |
| `negative.cfg` | `Safe` fails when a sent request without a confirmed reply is released. |
| `seed-negative.cfg` | `Safe` fails when a seed is released on its reply alone. |
| `stale-negative.cfg` | `Safe` fails if release ignores changed evidence. |
| `leak-negative.cfg` | `NoFalseRetention` fails when an unstarted call remains pending. |
| `read-reachable.cfg` | A fresh lease can reopen after a confirmed read. |
| `presend-reachable.cfg` | A fresh lease can reopen if a seed never started. |

Both reachability checks use deliberately false invariants and require the
expected final state. A sent seed remains protected throughout the post-call
inspection. The model groups the inspection and final checks into
`Complete` and treats failures in an outstanding inspection as unconfirmed.

The model assumes correct provider identity checks, exclusive access and
atomic durable record operations. It does not cover filesystem races within
an operation, partial writes, actual process scheduling, transport timeouts,
guest execution, reliable recovery after a crash or database contents.
An already pending call from another attempt stays protected.

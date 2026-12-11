# VM backend interface

The Rust `VmBackend` interface is private to the lifecycle controller in
`packages/runtime-core/src/provider/lifecycle/backend/mod.rs`. It separates admitted
VM effects from the controller's durable records and recovery decisions. The native
runtime uses Hack's `hack-vmm` engine (backed by patched `libkrun`, `libkrunfw`,
`hack-vm-agent`, and `hack-image-store`) as its sole VM backend. Its patched
`libkrun` socket proxy drains queued guest output before closing the stream,
preserving complete `exec` and `run` output tails. See
[`packages/runtime-core/provider-patches/README.md`](../../packages/runtime-core/provider-patches/README.md)
for the provider build recipe (`hack-vmm.json`) and `scripts/build-vmm-provider-archive.ts`.

| Operation | Required input | Meaning of success |
| --- | --- | --- |
| `create` | `MachineSpec`, consumed `FreshCreate` | Provider accepted the machine definition; disk adoption remains with lifecycle. |
| `start` | Consumed `StartPermit` | Provider command completed; process, disk, socket and guest observations remain necessary. |
| `stop` | Bound machine | Stop request completed; lifecycle must still prove process exit and check disk holders. |
| `delete_forced` | Bound machine after caller's teardown/recovery proof | Existing forced-delete command completed, without relaxing ownership checks. |
| `enable_translation` | Bound machine after caller's host/config checks | Existing translation update completed. |

Constructing `HackVmmCli` grants no create or start authority. Both trait methods consume
tokens with private constructors and no clone/copy capability. Ordinary pool creation
requires the fresh admission basis, while boot requires the existing final leased
recheck. The disposable verifier follows its existing admission probe, work-root lock,
pool lock and template activation; only that module can construct its admission proof
for a separate pair of tokens. Neither path introduces an extra probe or changes phases.

`pool_spec` translates the retained owner and profile into creation inputs, including
the engine volume/socket pair, translation, project shares, network and socket roles.
Its regression checks the entire provider argument vector through the real helper.
A signature regression checks token requirements on both the trait and implementation.

Errors retain the existing `CandidateError` codes, messages and diagnostic metadata.
Command execution keeps its closed environment, stdio behavior and 60-second bound.
Timeout is an uncertain outcome: inspect before admitting another start. Acknowledgment
does not prove that a process exists or has exited. Lifecycle retains leases, disk
ownership, phase publication, identity checks and recovery.

Native qualification requires macOS tests and real-VM scenarios; cross-compilation is
insufficient.

# `hack-vmm`

Hack-owned VMM crate for Hack v5.1 (`libkrun` FFI loader, typed VM configuration, live control-socket client, pure-Rust `newc` CPIO initramfs builder, elastic live memory return controller, and idle freeze/thaw power controller).

For real Linux x86_64 KVM setup, measured component boundaries and remaining CLI
integration gaps, see the [Linux development runbook](../../docs/native/linux-kvm.md).

## Architecture

| Module | Responsibility |
| --- | --- |
| `src/krun.rs` | `KrunApi` trait wrapping the core `libkrun` C ABI plus optional elastic/control/snapshot extensions (`krun_set_control_socket`, `krun_set_live_resize`, `krun_get_guest_ram`, `krun_set_snapshot`), `DlopenKrunApi` dynamic loader using `libc::dlopen`/`dlsym`/`dlclose`, ABI symbol inspector, and deterministic `MockKrunApi` for host unit tests. |
| `src/config.rs` | Typed `VmConfig`, `VmmBuilder`, strict boundary validation, `UmaskGuard` (`0o077`), `evaluate_boot_readiness` dry-run feature check, and `VmmLauncher::configure` with RAII context cleanup (`krun_free_ctx` on any error). |
| `src/host.rs` | The supported host table, guest CPU and image platform selection, KVM access, and the agent's ELF and reported architecture checks (`hack-vmm host-check`). |
| `src/control_client.rs` | Bounded, timeout-guarded `libkrun` control-socket client (`ControlTransport` trait, `UnixControlClient` / `ControlSocketClient` supporting newline-delimited JSON and HTTP-over-Unix, and deterministic `MockControlClient`) for `resize_memory_mib`, `resize_vcpus`, `query_memory_mib`, `pause`, `resume`, and `snapshot`. |
| `src/initramfs.rs` | Pure-Rust SVR4 `070701` `newc` CPIO initramfs builder (`InitramfsBuilder`, `build_agent_initramfs`), deterministic gzip compression (`.cpio.gz` with `mtime = 0`), atomic temp-file + `sync_all` + rename publication, FIPS 180-4 SHA-256 reporting, and strict archive verifier (`verify_newc_cpio`). |
| `src/memory_controller.rs` | Pure deterministic `MemoryController` state machine consuming `hack-vm-protocol` v2 `CAP_MEMORY` telemetry + host memory pressure (with macOS Mach `host_statistics64` / `vm_statistics64` sampler). |
| `src/power.rs` | Pure deterministic `PowerController` managing `Running -> Quiescing -> Frozen -> Thawing { sync_clock_ns } -> Running` with `CAP_POWER` `SyncClock` on wake. |
| `src/supervisor.rs` | End-to-end `VmmSupervisor` orchestrating all six `hack-vm-protocol` v2 capabilities (`CAP_BOOTSTRAP`, `CAP_SOCKETS`, `CAP_DAEMON`, `CAP_MEMORY`, `CAP_FS_NOTIFY`, `CAP_POWER`) over a live `Session` and automatically dispatching live `ControlTransport` resize/pause/resume/snapshot operations. |
| `src/main.rs` | `hack-vmm` CLI (`version`, `inspect-abi`, `validate-config`, `build-initramfs`, `boot [--dry-run]`). |

## Key Invariants

### 1. Safe `libkrun` FFI & Dynamic Loading
- Every string passed across the C ABI is validated NUL-free (`CString::new`) before calling into `libkrun`.
- String pointer arrays (`argv`, `envp`, `port_map`, `rlimits`) hold owned `CString` buffers and a trailing `NULL` pointer for the entire FFI call.
- `DlopenKrunApi` owns its `dlopen` handle in an RAII `DlHandle` guard (`dlclose` on drop) and validates all 13 required core `krun_*` symbols at load time. Optional elastic/control/snapshot symbols (`krun_set_control_socket`, `krun_set_live_resize`, `krun_get_guest_ram`, `krun_set_snapshot`) are resolved dynamically via `dlsym`, cleanly skipped when absent on older `libkrun` builds, and surfaced via `inspect_symbols(&self)`.
- `VmmLauncher::configure_context` validates `VmConfig` before allocating a context, and wraps the allocated `ctx_id` in an RAII `KrunContext` guard that frees `ctx_id` (and releases any duplicated console descriptors) automatically on drop if any subsequent configuration, console setup, or `krun_start_enter` call fails.

### 2. Bounded Live `libkrun` Control Socket
- `UnixControlClient` (`ControlSocketClient`) enforces socket path validation (`<= 103` bytes on macOS), checked monotonic wall-clock deadlines covering non-blocking `connect` plus writes and reads, and strict response byte caps (`64 KiB` default, `4 MiB` ceiling) across both `JsonLines` and `HttpOverUnix` framing.
- `VmmSupervisor` accepts an optional `ControlTransport` (via `with_control_transport` or per-call `*_with_control(..., Option<&dyn ControlTransport>, ...)`) and dispatches `resize_memory_mib` / `resize_vcpus` on `AdjustBalloon` / `ScaleVcpus` and `pause` / `resume` on `Frozen` / `Thawing` transitions alongside guest `CAP_MEMORY` / `CAP_POWER` RPCs.

### 3. Pure-Rust Deterministic `newc` CPIO Initramfs
- Zero external tools (`cpio`, `gzip`, `find`) are invoked.
- Packages a static Linux `hack-vm-agent` binary as `/init` (`0o100755`), essential root directories (`dev`, `proc`, `sys`, `run`, `mnt`, `storage`, `etc` with strict modes), optional `/storage/.hack-local-owner` (`0o100600`), and `TRAILER!!!` with 4-byte record alignment, archive-wide byte budgeting (`256 MiB` ceiling), and optional 512-byte CPIO block padding.
- Deterministic inode numbering (`1..`), `mtime = 0`, and deterministic gzip headers (`mtime = 0`, Unix OS byte `3`) yield identical SHA-256 digests across builds; archives are self-verified via `verify_newc_cpio` and published atomically via sibling temp-file + `sync_all` + `rename`.

### 4. Elastic Small-Start Config & Zero Pre-Boot Tree Walk
- Defaults: `initial_vcpus = 2`, `max_vcpus = 4`, `initial_memory_mib = 2048`, `max_memory_mib = 6144`, `share_umask = 0o077`, PID 1 `/sbin/hack-vm-agent`.
- Strict boundary validation rejects empty tags/paths/IDs, `initial_memory_mib > max_memory_mib`, `initial_vcpus > max_vcpus`, duplicate disk IDs / share tags / vsock ports, reserved vsock port `0`, and Unix socket paths (`vsock_ports` and `control_socket`) exceeding macOS's `103`-byte `sockaddr_un.sun_path` limit.
- `VmmLauncher::configure` never walks VirtioFS host directories before boot; shares are validated as strings and registered directly with `krun_add_virtiofs`.

### 5. Live Memory Return & 15-Second Quiet-Grace Debounce
- After `active_workloads` drops to `0` under `HostMemoryPressure::Normal`, `MemoryController` enforces a 15-second (`15_000 ms`) quiet-grace debounce so immediate warm restarts keep the guest's hot page cache intact. Returning `active_workloads > 0` before 15s cancels the grace window cleanly.
- Once quiet grace expires under `Normal` host pressure: emits page-cache-only `Reclaim { sync_first: false, drop_caches: 1, compact: true }` and inflates the virtio-balloon toward the `256 MiB` active idle floor.
- Under `Warn` or `Critical` host pressure: immediately bypasses quiet grace and escalates to `Reclaim { sync_first: true, drop_caches: 3, compact: true }` plus aggressive balloon inflation.
- Under active workload pressure (`psi_some_avg10_x100 >= 500`, `psi_full_avg10_x100 > 0`, or `available_kib` below watermark): immediately deflates the balloon in `512 MiB` steps up to `max_memory_mib` and scales online vCPUs up to `max_vcpus`.

### 6. Freeze / Thaw & Post-Thaw Clock Sync
- After continuous `0` active workloads for `idle_freeze_delay_ms` (default `60_000 ms`), `PowerController` transitions `Running -> Quiescing -> Frozen`.
- Incoming socket activity (`on_socket_activity`) while `Frozen` transitions immediately to `Thawing { sync_clock_ns }` and emits `ThawVcpus` followed by `SyncClock { host_unix_ns }` (`hack-vm-protocol` v2 `CAP_POWER`).

### 7. Per-boot guest agent

Runtime-managed `machine start` takes `--boot-agent PATH AGENT_SHA256 MACHINE_SHA256`.
The hashes cover the actual agent bytes and the exact audited `machine.json`.
The provider rechecks the record under the machine lock and stages the same
bytes it hashed while holding `vm.lock`. A digest failure leaves the previous
root filesystem in place. The worker uses the staged root filesystem, and
the agent selection is never written back to the machine. Standalone starts
without this option still use the saved specification.

`machine delete`, with or without `--force`, removes a machine only when its recorded
worker is known to be gone. If the worker cannot be identified, or a stop leaves it
unconfirmed, the record and files stay. `stop` and `delete` also keep them while a live
process holds the machine's `vm.lock` or `.agent.sock.lock`, even if the record is
missing or names an older worker. A forced delete can end the recorded worker before it
finds another holder. End that process, then run the command again. A standalone
`machine start` with a new `--data-dir` refuses in the same way while the previous
directory is in use. A managed start checks only the directory that it is given.

An external data directory can be missing after a clean stop, for example when a reboot
removes the alias to it. Its locks then cannot be checked, so `delete` goes on when no
record names a live or unidentified worker. A directory that cannot be inspected for
another reason, such as its permissions, still refuses.

macOS hides other users' processes, and one of them can have the old PID after a reboot.
There `machine stop` still clears such a record when neither lock is held. Run it before
`machine delete`.

## Verification

Direct `hack-vmm stack up` starts services in topological `depends_on` order.
After each service starts, its TCP forwards are enabled and its optional
`health_exec_argv` or `health_http_path` must pass before the next service starts.
A standalone string path keeps its original 2xx or 3xx status-line check.
Native Compose uses tagged paths to distinguish an inferred route
(`{"route": "/"}`, HTTP 200–499) from an explicit health check
(`{"health": "/health"}`, HTTP 200–299). For example, a healthy API can
return 404 at its root. Both Native probes require complete response headers
within 8192 bytes. They never follow redirects or wait for the body. An inferred
route can skip up to four interim responses within the same time and byte budget.
Private restarts bind the probe type and path. Stop a stack started with an older
probe definition before starting it with a different one.
A failed probe aborts startup before dependents start. Services without a probe
require only startup. Optional `health_timing` (`timeout_ms`, `interval_ms`,
`retries`, `start_period_ms`, `start_interval_ms`) honors Compose healthcheck
timings up to `600_000 ms` — waiting one initial interval (`5_000 ms` default
`start_interval` inside a positive `start_period_ms`, otherwise `interval_ms`)
before the first probe, using generation-bound cancellable `ContainerHealthProbe`
(`CAP_CONTAINER_HEALTH_TIMING`, zero stdout/stderr exposure) for timed exec
probes, failing fast after `retries` consecutive failures past `start_period_ms`,
and rejecting invalid or orphan timing settings before effects — while callers
omitting `health_timing` retain legacy fast-polling defaults.
Readiness waiting keeps the agent control session alive across its idle deadline.

When a service fails during a cold start, the runner stops dispatching
services. An already started service with a writable mount and a timed
exec probe can keep checking readiness for up to ten more seconds. A late
success cannot start a dependent. The runner then asks ready services to
stop in reverse dependency order over the original agent connection,
skipping completed initializers. These requests share a five-second budget.
Both steps use time left on the original deadline and preserve the first
failure. An interrupt, lost connection or expired budget can prevent a
clean stop. The runner never resets a volume or assumes initialization
finished. An in-place restart keeps its existing cancellation behavior.

For private service inputs, `hack-vmm stack up --manifest -` reads one
bounded JSON document from stdin. Its admission record keeps the dependency
order, stop signals, disk and mount bindings, and a digest of each public
command and health check. It omits service environments entirely. An in-place
restart requires `stack restart --manifest-stdin` with a fresh document.
The runner checks the same bindings before stopping a service. A changed
environment is allowed. File-based stacks keep their existing restart contract.

The direct stack port proxy uses nonblocking I/O. If the backend stops reading
a request, the proxy can still send its response to the client. After the
response ends, the proxy reads and discards any remaining request data until
client EOF or a one-second deadline. Closing a TCP socket with unread data
can reset the client. This grace period shares the existing connection limit
and scratch buffer. It does not delay proxy shutdown.

The `bench-stack` HTTP proxy accepts connections on a nonblocking listener.
Each accepted TCP connection uses blocking I/O with a five-second timeout so
the client can send its first request after the guest bridge connects.

Tests never spawn a real VM or hypervisor process:

```bash
cd packages/hack-vmm
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
cargo run --locked -- version --json
cargo run --locked -- inspect-abi --libkrun /path/to/libkrun.dylib
cargo run --locked -- build-initramfs --agent /path/to/hack-vm-agent --out /tmp/initramfs.cpio.gz --gzip --json
cargo run --locked -- boot --config /path/to/vm.json --libkrun /path/to/libkrun.dylib --dry-run --json
```

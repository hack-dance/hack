# Linux KVM development runtime

On Linux x86_64 and arm64, the development build can run a Direct VM with KVM.
`hack-vmm` starts the VM and `hack-vm-agent` runs EROFS-backed containers
inside it without `dockerd`. Published Linux previews still use Compose. They
do not include the Native runtime.

## Host and guest selection

libkrun runs the guest on the host's CPU and never emulates another one. The host
therefore selects the guest and the only image platform it can run:

| Host | Hypervisor | Guest images | Project commands | Evidence |
| --- | --- | --- | --- | --- |
| macOS arm64 | Hypervisor.framework | `linux/arm64` | Direct VM and shared pool | Existing qualification |
| Linux x86_64 | KVM | `linux/amd64` | Direct VM only | Live project cycles and component trials below. |
| Linux arm64 | KVM | `linux/arm64` | Direct VM only | Live project cycles with nested KVM on Apple Silicon. |
| macOS x86_64 | None | None | Refused | libkrun has no Hypervisor.framework backend for Intel Macs |

Every other host is refused. `packages/hack-vmm/src/host.rs` owns this table.
Run `hack-vmm host-check --json` to see the selection and whether this user can
open `/dev/kvm`. It exits 3 when no VM can start.

Four checks protect a start. The runtime and `hack-vmm` must select the same guest.
The cached image must record that platform. The staged agent's ELF header must
name that CPU. After boot, the agent must report the same architecture before any
service starts. Checks that need the hypervisor apply only to a new boot, so
`hack ps`, `hack logs`, `hack pull` and `hack down` still work after access is lost.

An Intel Mac needs a different VMM backend, not another entry in this table.
Virtualization.framework can boot an x86_64 Linux guest with virtio block, VirtioFS
and vsock devices, so the agent and image store can stay the same. That backend would
have to replace the `KrunApi` launch and control-socket operations.

## Run a project

Build libkrun, supply its firmware, then assemble a private bundle. Neither script
installs anything or starts a VM:

```sh
scripts/build-linux-libkrun.sh /absolute/new/libkrun
scripts/build-linux-direct-bundle.sh /absolute/new/bundle \
  --libkrun /absolute/new/libkrun/libkrun.so \
  --libkrunfw /absolute/path/to/libkrunfw.so.5.5.0
```

The first script builds the libkrun commit that the macOS provider recipe pins, with
Hack's patch and one later upstream fix, `39cd605e05e18541f23e153b339f5d184d0828f5`.
**That fix is required on x86_64.** The firmware splits guest memory into regions that
touch. Without the fix, libkrun drops a disk read that crosses such a boundary, and the
service that needs it waits forever. Before the fix, 5 of 30 boots stalled in one
baseline run.

The December 23 and 24 project cycles used guest Linux 6.18.60. Choose the
[smolvm v1.35.4](https://github.com/smol-machines/smolvm/releases/tag/v1.35.4)
archive for your CPU. Verify the archive and the firmware inside it with
`sha256sum` before passing the firmware to the bundle script.

| File | SHA-256 |
| --- | --- |
| `smolvm-1.35.4-linux-x86_64.tar.gz` | `1099f272c1dedba1b02ebe4bed0ee29912e977e6715eb1f85dbe74d99fe33c71` |
| x86_64 `lib/libkrunfw.so.5.5.0` | `5623a0dcfb2c3184bd047ccf07750b2844f892ff1a4c5e3fc88bb9224891cfba` |
| `smolvm-1.35.4-linux-arm64.tar.gz` | `25ffae4bbe65ae7aecef9b78b4075242e2ecc74d4af73af79bfde17f83fad984` |
| arm64 `lib/libkrunfw.so.5.5.0` | `d11cba2c8300ce986edeb026810c99babab06642581dcbd927d6ead09fc0e2e4` |

Use the `libkrun.so` built by the first script. The x86_64 archive's own
`libkrun.so` needs a virgl library missing from the archive. The bundle script
refuses that library.

Select Native for the project with `"runtime": {"engine": "native"}` in
`.hack/hack.config.json`. The default on Linux is still Compose. Use private homes so
that the trial cannot read or change your normal Hack state. For long Native
home paths, Hack places only the stack's Unix sockets and their locks in a
private directory under `/tmp`. Project state stays in `HACK_NATIVE_HOME`.
Run later commands in the same mount namespace. A service with a private
`/tmp` cannot reach sockets created outside that service.

```sh
export HACK_HOME=/var/tmp/hack-trial/home HACK_NATIVE_HOME=/var/tmp/hack-trial/native
export HACK_NATIVE_SHARED_SOURCE=1
/absolute/new/bundle/hack up --detach
/absolute/new/bundle/hack ps
/absolute/new/bundle/hack exec web -- uname -m
/absolute/new/bundle/hack down
```

In a linked Git worktree, pass the same `--branch <name>` to each command.
With automatic branches enabled, text commands such as `up`, `restart` and
`down` ask for a branch before contacting the runtime. The JSON form can
resolve the branch automatically from the linked checkout.

Run `hack doctor` in the project, with or without `--json`, to check this host and the
project's files. It starts no VM, runs no runtime or Docker command and opens no key or
stored secret:

| Check | What it reports on Linux |
| --- | --- |
| `native runtime setup` | An error when a bundle program is missing, the guest agent is built for another CPU, the Native home is unsafe, or this user cannot open `/dev/kvm` |
| `native start capacity` | Always a warning with the state `unknown`. It lists what doctor did not check, such as memory, disk, libkrun, keys, secrets and a running VM. |
| `compose backend features` | Features that a Direct VM on Linux refuses, with the service that uses each one. `hack up` checks the remaining service options. The review says when it is incomplete. |
| `native settings` | Where each setting comes from, and a missing project share grant |

The report also has the usual installation, MCP and registry checks, but it does not run
the program that an MCP client names. An error returns exit code 1. A report without
errors does not prove that the project will start. `hack doctor --native-preflight`
suggests a fix for each blocker that it finds, but it does not know every Linux limit.

This report needs a `docker-compose.yml` project that selects Native in the project, the
global config or `HACK_RUNTIME_BACKEND`. With `HACK_NATIVE_BINARY`, a runtime component
override, `--fix` or `--machine`, doctor keeps its earlier behavior and can need the
compatibility executable, which the development bundle does not include.

Linux has no shared pool, so a project that the Direct VM cannot run is refused with
`E_UNSUPPORTED_PLATFORM`. Hack does not start Compose instead. These features are
refused on Linux before anything is enrolled:

- `build:` services. The BuildKit archive, Dockerfile scan and base images are
  pinned to arm64.
- A service that declares a platform for another CPU. `hack up` and
  `hack doctor --native-preflight` name the service and the platform to use.
- Volumes and bind mounts. On macOS, VirtioFS stores guest ownership in an extended
  attribute. Linux passes host ownership through, and no trial has shown that a
  non-root service can use those files.
- Authored `hack.project.json` projects. Their host processes need macOS identity
  checks.
- Hack's HTTPS routes. Published ports on `127.0.0.1` do not need them.

### December 23, 2026 project cycles

Linux 7.3.6 x86_64, Intel i9-10850K, two vCPUs and 2 GiB of guest memory. The
project had a Redis service with a health check and a Bun service that used it, both
from `linux/amd64` registry images without shares. The guest had no dockerd.

| Check | Result |
| --- | --- |
| `up --detach`, HTTP response, `down` | 30 of 30 cycles, then 20 of 20 on a bundle rebuilt with both scripts. No process or socket was left behind. |
| `hack-vmm stack` boot and HTTP response | 200 of 200 boots, before the rebuild and with the same libkrun source |
| `up --detach` with cached images | 1.9 s in one run |
| `down` with the VM worker frozen by `SIGSTOP` | The worker was killed after its identity was verified. The command took 11 s and reported that the stop was not graceful. |
| `exec` as the image's unprivileged user, `logs`, in-place `restart` | Passed |

These runs do not cover arm64, shares, builds, HTTPS routes or other hosts.

### December 24, 2026 project cycles on arm64

An Ubuntu 24.04 arm64 VM on Apple Silicon exposed KVM to Hack. The
cross-compiled development bundle ran a Linux arm64 guest with two vCPUs
and 2 GiB of memory. A local registry served the test image.

All 20 cycles started a web service, fetched its response and stopped the VM.
Each cycle produced a distinct guest boot ID. In a separate check, the web
service and `hack exec` reported the same boot ID, different from the one in
the outer VM. In the main checkout, `hack restart` restarted the project in
place. In a linked Git worktree, `hack up --detach --json` selected the
worktree branch, `hack ps --branch topic` showed the service running and
`hack down --json` stopped it.

This trial used nested virtualization. It did not test a physical Linux arm64
host, native builds with the two scripts above or pulls from a public registry.

### After a killed command

`hack up`, `down` or `restart` can be killed with `SIGKILL` while it holds the project
lock. For a `hack.config.json` project, the next `up`, `down` or `restart` proves that the
owner is gone and releases the lock. `pull` does so too. The saved run and its data stay
as they were. Use the steps below to recover.

- A runtime request that the killed command started can still run and finish its own
  change to the VM. Until it ends, no later command takes over. Wait, then retry.
- After an interrupted start, `up` asks for `hack down` first. This can also happen when
  no VM was started yet.
- After an interrupted first start, `down` can ask for `hack up` instead.
- After an interrupted `down`, `up` and `restart` can refuse to proceed even if the VM
  has stopped. Run `hack down` again, then `hack up`.
- If a foreground `hack up` was killed, the first `hack down` can stop the VM and still
  report that it could not confirm this. Run `hack down` again.

The proof is a kernel lock that the command, its runtime requests and their VMM commands
share until the last one exits, with a mark on the lock directory that names that exact
directory. The marked directory appears and disappears in one step each, so a kill cannot
separate them. Hack keeps a lock that has no such proof:

- An older build or the TypeScript frontend took it. Their lock is an empty directory.
- The command could run lifecycle commands, host processes or shared helpers. They can
  outlive the command without its kernel lock.
- The host was restarted, or another machine shares the project directory.
- The file system lacks kernel locks, extended attributes, creation times or exclusive
  renames.
- The project uses `hack.project.json`.

Commands that change the VM then refuse. For a `hack.config.json` project they say that
the lock does not show whether its owner still runs. Let all other `hack` commands for the
project finish, then retry. If the lock remains, leave `.hack/.internal` as it is. This
version has no command that can release such a lock safely, and a VM can still be running.

Releasing the lock does not repair a saved run. If the kill landed while the first record
of the project was written, that record can stay unreadable and every command refuses it.

### Records from older development builds

Some development builds recorded a VM without the host boot. After a reboot, an unrelated
process can have the same PID and start time. Before it changes anything, this build
settles both the recorded VM worker and the recorded port proxy. Each must be in one of
these states:

- It is gone.
- It shows that it serves this stack. A worker has the stack's exact launch arguments and
  holds the lock beside its agent socket, and a guest that answers there is the recorded
  one. A proxy has its exact launch arguments and writes both output streams to the
  stack's `proxy.log`.

Otherwise `up`, `ps` and `down` refuse, keep the record and signal nothing. The message
names every recorded process that still runs. Check them with
`ps -o pid,lstart,args -p PID,PID`:

1. If one is this project's `hack-vmm`, end that process with `kill`, then run `hack down`
   again. The record still identifies the other process.
2. Only when none of them is this project's `hack-vmm`, move `stack-state.json` out of
   `<native home>/.hack-local/run/hack-vmm/stacks/d<first 16 characters of the owner>/`,
   then run `hack down` again. The message prints the full path.

Do not move the record while either process is in doubt. It is the only link to a proxy
that may still run.

A process that the record does not identify can also hold the stack's `.agent.sock.lock`.
The message says so. Find that process with
`lslocks --notruncate --output PID,COMMAND,PATH`. If it is this project's `hack-vmm`, end
it with `kill`, then run `hack down` again. Never move the record while the lock is held.

A guest that does not answer the first check is checked again on each connection that
would use it. `down` does this before it stops the proxy. If the guest never answers,
`down` sends it no request and stops only the two host processes that have shown their
role.

## Prerequisites and build

The commands and images below target Linux x86_64. For the arm64 bundle and
firmware, see [Run a project](#run-a-project).

Use the repository-pinned Rust, Zig and Bun versions. The host must provide a
writable `/dev/kvm`; the worker opens it read/write and requires KVM API version
12 before invoking libkrun. It never changes device permissions.

```sh
cargo build --release --manifest-path packages/hack-vm-agent/Cargo.toml \
  --target x86_64-unknown-linux-musl
cargo build --release --manifest-path packages/hack-vmm/Cargo.toml
cargo build --release --manifest-path packages/hack-image-store/Cargo.toml
```

Provide a Linux libkrun built with block-device and network support and the
**matching libkrunfw ABI**. The qualified build used smol-machines/libkrun commit
`cc8bb9001f0c055cb9d0157680f06cafa6984640` with `BLK=1 NET=1`, and
libkrunfw 5.6.2 (guest Linux 6.12.109). That fork loads `libkrunfw.so.5`;
an ABI-6 firmware is not a substitute and must not be renamed to ABI 5.
These are source development dependencies, not new release pins.

An explicit `--libkrun` path takes precedence over `HACK_LIBKRUN_PATH`, absolute
`LD_LIBRARY_PATH` directories and conventional installation directories. Discovery
does not interpret the ld.so cache or custom ld.so.conf. Set `LD_LIBRARY_PATH`
to the matching firmware's directory before launching; discovery of libkrun alone
does not guarantee its firmware dependencies can load.

Build an amd64 Alpine rootfs, ingest it with `hack-image-store ingest` using
`--block-size=4k`, then stage the agent using `hack-vmm stage-rootfs`. The stager
installs the agent at `/init`; configure `agent_launch.exec_path` as `/init` and
`agent_launch.argv` as `["--init"]`, not `/sbin/hack-vm-agent`. Use the VMM configuration schema and
`validate-config` before running. For OCI ingestion the default selector is
`linux/amd64` on x86_64 and `linux/arm64` on aarch64; an explicit selector overrides
it. Digest-pinned manifests still have their configuration architecture verified.
This is a behavior change for single-architecture images too: ingesting amd64 on
an arm64 Mac now needs explicit `--platform=linux/amd64`. A variant-qualified
selector must be confirmed by the image configuration; use `linux/arm64` for
configurations that omit an ARM variant.

Configure unique, task-owned Unix sockets for the control vsock port 5000 and HTTP
forward port 8080, and attach the 4 KiB EROFS image as `/dev/vda`. Start with two
vCPUs and 256 MiB. Run `run-container` for a one-container smoke test, then
`bench-stack` for HTTP, exec, freeze/thaw and two-container shutdown. Use `--help`
for the complete command options. Linux workers are bound to their launcher with
`PR_SET_PDEATHSIG`; the spawning thread must outlive the worker, including when
using the library API. Do not launch from a short-lived thread or an expiring
blocking-task pool thread. Normal shutdown still waits for and reaps the worker.

For example, after staging and ingestion, use absolute paths in this minimal
configuration (replace every placeholder and keep sockets inside your workspace):

```json
{
  "initial_vcpus": 2,
  "max_vcpus": 2,
  "initial_memory_mib": 256,
  "max_memory_mib": 256,
  "root_dir": "/absolute/workspace/staged-rootfs",
  "disable_implicit_init": true,
  "agent_launch": { "exec_path": "/init", "argv": ["--init"] },
  "disks": [
    { "id": "alpine", "path": "/absolute/workspace/alpine.4k.erofs", "read_only": true }
  ],
  "vsock_bridges": [
    { "port": 5000, "host_socket_path": "/absolute/workspace/control.sock" },
    { "port": 8080, "host_socket_path": "/absolute/workspace/http.sock" }
  ]
}
```

```sh
hack-vmm stage-rootfs --agent /absolute/path/to/hack-vm-agent \
  --out-dir /absolute/workspace/staged-rootfs --json
hack-image-store ingest --tar /absolute/workspace/alpine-amd64.tar \
  --store /absolute/workspace/image-store --block-size=4k --json
hack-vmm validate-config --config /absolute/workspace/vm.json
hack-vmm run-container --config /absolute/workspace/vm.json \
  --libkrun /absolute/path/to/libkrun.so.2.0.0 \
  --erofs-device /dev/vda --json -- /bin/sh -c 'uname -m; cat /etc/alpine-release'
```

Use the ingest result's `erofs_path` in `disks[0].path`, rather than assuming its
content-addressed filename. Acquire an amd64 rootfs tar from a trusted source;
when exporting a task-owned Docker container, remove that container after export.
The harness does not independently establish that the native EROFS image came
from the Docker `--image` digest: the operator must preserve that provenance.

## Reproducible comparison

The repository harness requires a prepared VMM configuration and locally cached,
digest-pinned amd64 Alpine image. Use a new output directory for each run:

```sh
LD_LIBRARY_PATH=/absolute/path/to/firmware-directory \
  bun scripts/bench-owned-vmm-linux.ts \
    --vmm /absolute/path/to/hack-vmm \
    --config /absolute/path/to/vm.json \
    --libkrun /absolute/path/to/libkrun.so.2.0.0 \
    --image alpine@sha256:bc21487101ae47172509130ee1092cc273a831968d64b617776d1f69c81e42ab \
    --out .tmp/owned-vmm-linux-bench --trials 5
```

The harness alternates Compose and KVM order and verifies HTTP status/body, exec,
native worker exit, exact Docker command preservation, graceful Docker exits and
Compose cleanup. It writes each native report and accumulated `samples.json`.
Docker must already be running; no system service, DNS or trust changes are made.

### December 4, 2026 observations

Base source `27da85820` plus the Linux development patch; Linux 7.2.15 x86_64,
Intel i9-10850K (20 logical CPUs), approximately 32 GiB RAM; Rust 1.97.1,
Zig 0.15.2, Bun 1.4.4 and Docker 29.9.2. Five trials per runtime; images/rootfs
were already cached. Numbers are medians, with min–max in parentheses:
The table uses the corrected five-trial cohort. Subsequent three-trial harness
verification is separate and is not combined with these samples.

| Measurement | Owned KVM runtime | Docker Compose |
| --- | --- | --- |
| VM spawn to agent ready | 113.23 ms (105.34–115.73) | Not applicable |
| VM-ready plus first-container RPC, summed intervals | 127.44 ms (124.99–146.88) | Not applicable |
| Two-service start to HTTP | 43.19 ms (36.42–47.84), VM already ready | 413.50 ms (393.75–1073.59), prewarmed engine |
| HTTP request | 0.90 ms (0.89–1.02), AF_VSOCK | 0.81 ms (0.78–0.84), published TCP |
| Exec | 10.77 ms (10.76–10.79), agent protocol | 69.69 ms (67.47–70.98), Compose client |
| Two-container stop | 11.08 ms (10.86–11.22), summed guest RPCs | 223.09 ms (195.81–617.95), Compose client |
| Memory observation | 85.66 MiB (85.20–86.18), VM worker RSS | 3.96 MiB (3.93–4.04), container process-tree RSS sum |

Native freeze/thaw medians were 1.286/0.101 ms. One-second idle CPU measurements
were median 0%, range 0–1% for the VM worker plus parent, and median/range 0% for
Docker container processes. Kernel tick resolution is 10 ms: this is **not proof
of zero CPU use**. Builds/tests were not run concurrently by this task during
the corrected cohort; unrelated shared-host activity was not controlled.

For context, the supplied M5 Max Wave 7 observations were 83–88 ms VM boot,
32.0 ms warm two-service start, 0.96 ms HTTP and 11.4 ms exec. This older x86_64
host did **not** beat those boot/start observations; its exec and HTTP observations
were slightly lower. Different CPUs, kernels and measurement cohorts prevent a
platform-efficiency conclusion. macOS physical footprint and Linux RSS are not
interchangeable memory measures.

These boundaries differ: native start excludes VM boot, native stop excludes VM
shutdown, and Compose includes client startup. The VM has 2 vCPUs/256 MiB; each
Docker service has 1 CPU/64 MiB. Docker's shared dockerd/containerd overhead is
excluded from RSS/CPU, shared pages may be counted twice, and Linux RSS is not
macOS physical footprint. Do not infer engine-level memory savings or a matched
end-to-end CLI speedup. Earlier trial data with Compose dollar interpolation is
invalid; the harness now preserves and verifies shell commands before accepting
results. Cross-host M5 numbers are context, not a controlled hardware comparison.

## Remaining integration work

- Runtime-core can observe Linux process birth, executable, UID, RSS, zombies and
  host memory telemetry. The shared pool's admission and its graph execution remain
  macOS-specific. Authoring fixture tests on Linux do not prove live project up.
  Linux birth uses monotonic start ticks plus a persisted boot UUID, never wall
  clock btime. Legacy Linux records without a boot UUID remain uncertain while
  their PID is alive. An executable replaced on disk is deliberately refused
  (`/proc/PID/exe` reports ` (deleted)`); this fails closed and may require the
  existing process to exit before recovery. A root-run executable census is not
  supported, because kernel threads do not expose an executable.
  Legacy recovery paths that compare process birth to an epoch-valued host boot
  timestamp do not accept Linux monotonic identities; those paths still need
  UUID-based host-boot integration.
  VM network-update `pid_start_time` and relay/dependency ancestor start
  selections likewise need explicit Linux monotonic/boot-UUID contracts before
  their macOS execution gates can open. Runtime-core and `hack-vmm` both stop a Linux
  process through a pidfd. For project stacks, `hack-vmm` records the
  host boot UUID beside the start time and treats a record from another boot as exited. It
  sends nothing when it cannot verify an identity. Runtime-core opens a pidfd, then
  revalidates the full retained identity before signalling that pinned target.
  Kernels or seccomp profiles without pidfd support fail with `stop_uncertain`;
  there is no fallback to a PID-only signal.
- Opening host-endpoint discovery or graph rebind requires
  a Linux original-parent/subreaper ownership contract, such as retained
  spawn-time supervisor identity. Procfs current-parent snapshots alone cannot
  distinguish original parents from adoption by a same-user subreaper.
  Foreground ownership still needs Linux ancestry/listener identity, peer
  credentials, event notifications and host boot identity implementations in
  place of libproc, getpeereid, kqueue and sysctl. Opening graph CLI cfg gates
  without those implementations is not a port.
- The shared pool's graph layer still speaks the existing engine API. The Direct
  project path does not use it. A Linux pool would need its own adapter and
  lifecycle integration, not removal of platform checks alone.
- The TypeScript project platform policy still assumes native arm64, and installed
  Linux selection, routing, DNS and HTTPS trust are not qualified by these trials.
- Hack has no pinned or published Linux libkrun and libkrunfw build. A release
  needs one for each architecture before it can include this path.
- The Linux PSI/meminfo sampler is observed by the live benchmark. This does not
  qualify an automatic pressure-driven resize loop. It samples host-wide signals,
  not a containing cgroup's memory.pressure/current/max; missing/malformed VMM
  signals retain the existing Normal fallback, while admission telemetry can
  report Unknown. Do not use it as cgroup OOM protection.

### Direct host containers

Do not run the PID-1 guest agent directly on the host. Its container implementation
performs privileged EROFS/OverlayFS mounts and cgroup operations, including
`cgroup.subtree_control`. A VM-less mode would require dedicated mount/user/PID
namespaces, delegated cgroups, explicit ownership, privilege boundaries and crash
cleanup. It may avoid VM overhead, but is not a safe shortcut to the missing
runtime-core adapter. KVM is the exercised isolation boundary here.

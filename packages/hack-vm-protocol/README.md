# Guest command protocol

The host runtime client uses this crate to communicate with the agent inside a
Linux VM. The agent uses the same codec to parse requests and report outcomes.
The private stream grants authority to run commands as the guest agent. Restrict
both ends of the socket bridge to their owner. All peer input is untrusted.

## Frame

A four-byte big-endian length counts the following payload. Its first two bytes
are family and opcode. Family 1 is a request, 2 is a response, and 3 is reserved
for negotiated server events. A peer may send multiple complete frames on a
stream. A flags byte and u32 channel follow the opcode. END (bit zero)
finishes this direction of the channel. Reject other flag bits. Channel zero
negotiates, then the host assigns increasing nonzero channels. Responses echo
their channel. Several exchanges share a connection; negotiated stream
extensions can interleave data frames before END. All fields
are positional and required, in the order below. Reject unknown codes, trailing
or repeated fields and truncated frames. Adding a field requires a new version.

The 65536-byte payload limit bounds each transport allocation and leaves room
for a 32768-byte chunk and metadata. The seven header bytes leave an aggregate
budget of 65529 bytes for all fields including their counts and lengths. Byte strings use raw bytes and two length
bytes. Text is a byte string containing UTF-8 with no NUL. Integers and counts
are big endian; counts and byte lengths are unsigned 16-bit. Flags occupy one
byte, zero or one. An exchange deadline also applies to peers sending partial
frames. Diagnostics must omit request and response contents.

Both versions in Hello are inclusive u16 values. Select the highest common
version. A peer supporting 1 and 2 uses 1 with a v1-only peer in either role.
A v2-only peer cannot communicate with a v1-only peer. The discovery envelope
stays stable across command versions. V1 and V2 are implemented; V2 gates
optional extensions behind the u64 capability bitmask negotiated in Hello and
Welcome.

## Capabilities (v2)

| Bit | Constant | Scope |
| --- | --- | --- |
| `1 << 0` | `CAP_BOOTSTRAP` | Mount, network, Rosetta and owner bootstrap configuration |
| `1 << 1` | `CAP_DAEMON` | Container runtime daemon lifecycle management |
| `1 << 2` | `CAP_SOCKETS` | Expose and mount Unix sockets across the guest boundary |
| `1 << 3` | `CAP_MEMORY` | Native memory telemetry (`MemoryStats`) and reclaim (`MemoryReclaim`) |
| `1 << 4` | `CAP_POWER` | Clean shutdown (`Shutdown`) and post-thaw clock sync (`SyncClock`) |
| `1 << 5` | `CAP_FS_NOTIFY` | Host filesystem event notifications to guest invalidation |

### Direct container stop reports

For a project stop, peers that negotiated `CAP_CONTAINER`,
`CAP_CONTAINER_STOP_SIGNAL` and `CAP_CONTAINER_STOP_REPORT` (bit 17)
can use request 47 (`ContainerStopReport`). It carries the container ID,
grace in milliseconds and configured signal. Response 40
(`ContainerStopReported`) carries the same ID, exit code, total stop time
in microseconds and an optional u64 `kill_timeout_ms`. The wait ends before
forced cleanup. It is present only when the guest sent the configured
signal, waited through positive grace, observed PID 1 still running
and escalated the stop.

Choose the existing stop request for older guests before sending. A lost
reply must never cause another stop. Existing stop opcodes and keep-state
restart replies retain their previous encoding.

## Requests

| Opcode | Message | Fields in wire order |
| --- | --- | --- |
| 1 | Hello | min, max supported versions, u64 capability offer (unknown bits ignored) |
| 2 | Facts | none |
| 3 | Start | handle, argv list, env pair list, absolute cwd, initial stdin bytes |
| 4 | Inspect | handle |
| 5 | Signal | handle, signal byte (1 interrupt, 2 terminate, 3 kill) |
| 6 | Output | handle, stream byte (1 stdout, 2 stderr), unsigned 64-bit byte offset |
| 7 | Release | handle, only after recording the terminal result |
| 8 | List | none; inventory of unreleased jobs on this private endpoint |
| 9 | MemoryStats | none (v2, requires `CAP_MEMORY`) |
| 10 | MemoryReclaim | `sync_first` flag, `drop_caches` byte (0–3), `compact` flag (v2, requires `CAP_MEMORY`) |
| 11 | Shutdown | `sync_first` flag (v2, requires `CAP_POWER`) |
| 12 | SyncClock | `host_unix_ns` u64 (v2, requires `CAP_POWER`) |
| 13 | ConfigureMount | `tag` (1–64 ASCII `[A-Za-z0-9._-]`), `guest_path` (absolute path, max 4096), `readonly` flag (v2, requires `CAP_BOOTSTRAP`) |
| 14 | ConfigureNetwork | `mtu` u16 (576–65535), `nameservers` list (0–8 valid IPv4/IPv6 strings, max 45 bytes each), `search_domains` list (0–8 RFC 1035 domain names, max 253 bytes each) (v2, requires `CAP_BOOTSTRAP`) |
| 15 | EnableRosetta | `binfmt_path` (absolute path, max 4096, no `:`, control chars, or `..`) (v2, requires `CAP_BOOTSTRAP`) |
| 16 | VerifyOwner | `expected_token` (1–128 bytes, no control chars or NUL) (v2, requires `CAP_BOOTSTRAP`) |
| 17 | DaemonStart | `kind` byte (1 dockerd, 2 containerd, 3 buildkitd), `socket_path` (absolute, max 4096), `data_root` (absolute, max 4096), `args` list (0–128 strings, max 4096 bytes each) (v2, requires `CAP_DAEMON`) |
| 18 | DaemonStatus | `kind` byte (1 dockerd, 2 containerd, 3 buildkitd) (v2, requires `CAP_DAEMON`) |
| 19 | DaemonQuiesce | `kind` byte (1 dockerd, 2 containerd, 3 buildkitd), `timeout_ms` u32 (v2, requires `CAP_DAEMON`) |
| 20 | ExposeUnixSocket | `guest_path` (absolute, max 4096), `vsock_port` u32 (`1..=u32::MAX-1`), `mode` u32 (`0o600..=0o770`, owner `rw`, zero world/special bits) (v2, requires `CAP_SOCKETS`) |
| 21 | MountUnixSocket | `guest_path` (absolute, max 4096), `vsock_port` u32 (`1..=u32::MAX-1`), `mode` u32 (`0o600..=0o770`, owner `rw`, zero world/special bits) (v2, requires `CAP_SOCKETS`) |
| 22 | RemoveSocket | `guest_path` (absolute, max 4096) (v2, requires `CAP_SOCKETS`) |
| 23 | InvalidatePaths | `mount_tag` (1–64 ASCII `[A-Za-z0-9._-]`), `paths` list (0–128 non-empty relative paths, max 4096 bytes each, no leading `/`, no `..` component, no NUL) (v2, requires `CAP_FS_NOTIFY`) |

A handle contains three text fields. The boot and agent-incarnation IDs each use
36 lowercase UUID characters with hyphens at positions 8, 13, 18 and 23
(zero-based). The execution ID uses 32 lowercase hex digits. Persist these
before starting a command. Argv has 1–128 strings of at most 4096 bytes and a
nonempty executable. Env has at most 128 pairs with unique, nonempty names
of at most 255 bytes, no equals sign, and values of at most 4096 bytes. Cwd
is at most 4096 bytes. Initial stdin uses the remaining space in the negotiated
frame, including its two-byte length. Older agents capped this field at 32768 bytes.

For v2 control-plane messages, every list count and string length is checked
against its codec bound before heap allocation, and every frame remains bounded
by `MAX_FRAME` (65536 bytes). Socket `mode` fields enforce
`(mode & 0o600) == 0o600 && (mode & !0o770) == 0` on both encode and decode,
preventing world-readable, world-writable, or special-bit Unix sockets on the
wire. `InvalidatePaths` rejects absolute paths, `..` traversal segments, and
NUL bytes on both encode and decode.

## Responses

| Opcode | Message | Fields in wire order and meaning |
| --- | --- | --- |
| 1 | Welcome | selected u16 version, u64 common capabilities, u32 max frame, u16 max jobs, u32 per-stream retention (1–65536 bytes), boot UUID, agent-incarnation UUID |
| 2 | Facts | architecture (64 bytes), kernel release (256), agent version (64), UTC Unix milliseconds (u64), boot UUID, agent-incarnation UUID |
| 3 | Absent | no current record at inspection time |
| 4 | Running | child owned, terminal outcome pending |
| 5 | SpawnFailed | reserved execution failed to spawn |
| 6 | Released | ID permanently retired; no live record |
| 7 | Exited | signed 32-bit normal exit code |
| 8 | Signaled | signed 32-bit terminating Linux signal |
| 9 | Output | absolute u64 start offset, up to 32768 raw bytes, EOF flag for this offset, truncation flag for this stream |
| 10 | Ack | request accepted |
| 11 | Unknown | uncertain outcome or wrong incarnation |
| 12 | Conflict | duplicate start, owner token mismatch, or incompatible state |
| 13 | Full | agent has reached its capacity |
| 14 | Invalid | invalid request, unnegotiated capability, or unsupported handshake |
| 15 | Handles | counted list of up to 16 unreleased handles, including completed jobs awaiting collection |
| 16 | MemoryStats | `total_kib`, `available_kib`, `free_kib`, `buffers_kib`, `cached_kib`, `reclaimable_kib` (u64 each), `psi_some_avg10_x100`, `psi_full_avg10_x100` (u32 each, 0–10000) |
| 17 | MemoryReclaimed | `reclaimed_kib` (u64), `available_after_kib` (u64) |
| 18 | ShuttingDown | graceful guest-agent shutdown accepted |
| 19 | ClockSynced | `guest_unix_ns` (u64) after clock synchronization |
| 20 | BootstrapOk | `detail` text (0–128 bytes) naming the completed bootstrap step (v2, `CAP_BOOTSTRAP`) |
| 21 | DaemonState | `state` byte (1 stopped, 2 starting, 3 running, 4 quiescing), `pid` u32 (0 when stopped) (v2, `CAP_DAEMON`) |
| 22 | SocketReady | `guest_path` (absolute, max 4096), `mode` u32 (`0o600..=0o770`, no world bits) (v2, `CAP_SOCKETS`) |
| 23 | Invalidated | `count` u32 of revalidated/invalidated guest paths (v2, `CAP_FS_NOTIFY`) |

A connection failure leaves the execution outcome uncertain. Reconnect, list
and inspect the original handle. A previous Start can arrive after a new client
observes Absent. Preserve terminal status across reconnects until the host
records it and releases it. An incarnation change fences old handles.
The host client returns `Error::StaleHandle` before sending a handle from a
different boot or incarnation. This consumes no channel. An `Unknown` reply
on a negotiated session is an observation received from the peer.

V1 supplies buffered commands with bounded offset reads. V2 completes the
zero-fork guest control plane gated on six negotiated capability bits while
preserving full V1 compatibility:
- `CAP_BOOTSTRAP`: virtiofs mounts, MTU and `/etc/resolv.conf`, Rosetta `binfmt_misc`, owner verification.
- `CAP_DAEMON`: shell-free `dockerd`/`containerd`/`buildkitd` lifecycle and quiesce.
- `CAP_SOCKETS`: vsock ↔ Unix socket bridging with atomic non-world-writable permissions.
- `CAP_MEMORY`: zero-fork `/proc/meminfo` & PSI telemetry and cache reclaim.
- `CAP_POWER`: clean shutdown and post-thaw `CLOCK_REALTIME` sync.
- `CAP_FS_NOTIFY`: targeted guest dentry revalidation for host filesystem changes.

Every v2 request is gated on both sides of the connection: `Session` refuses
unnegotiated capabilities locally with `Error::Invalid` without consuming a
channel, and the guest agent rejects unnegotiated requests with
`Response::Invalid`.

The Guest protocol CI workflow runs the locked Rust tests and the bounded
execution model registered under tests/models/tla/guest-execution. The lockfile and ignored
target directory belong to this standalone Cargo package.

The guest socket lives in an owner-only directory (0700), has mode 0600, and is
exposed to the host through a private Unix socket bridge. Ordinary containers
have separate mount namespaces and receive neither the socket nor its parent.
A privileged container, engine-control access, or a host-root bind mount can
defeat this boundary. Any caller that can reach the agent can execute as its UID.

A timeout never makes Absent final while a previous submission can still arrive.
Retry the same immutable command and handle within its incarnation; on Conflict
inspect the original. One host owns a durable, increasing u128 execution counter for each agent incarnation. Wire IDs are fixed-width lowercase hex, so lexical and numeric order agree. Persist the allocation before sending Start. Submit new IDs in admission order; finish reconciling a timed-out Start before submitting a later ID. After a confirmed Release never resend Start. The guest checks its live table first, then rejects IDs at or below its greatest admitted ID. A missing ID below this mark is permanently retired, including skipped numbers; Released does not establish that a skipped command ever ran. A full live table refuses new work before advancing the mark. Release drops the record and both pipes; the mark never decreases or wraps. Restoring a host without its durable counter requires recovery of that counter or a coordinated new incarnation, never guessing from List.
List includes every
unreleased job (maximum advertised in Welcome, at most 16). A terminal Signal
returns the cached status. A guest that pins the unreaped leader may signal its
owned process group until Release. It must never signal a recycled PID. Release discards all bytes
while the incarnation watermark fences the ID. Each pipe keeps its newest advertised retention
bytes and continues draining. A lagging reader resumes at start_offset plus the
returned byte count. A 1 GiB writer retains only that finite tail.

The optional runtime guest-agent-client feature exposes Session on an already
connected Unix stream. Negotiation has its own deadline; each subsequent call
gets one deadline for its complete write and read. Poll readiness and per-call
nonblocking I/O preserve the owner's socket settings. A failed exchange retires
the session. Reconnect to reconcile an uncertain effect.
The exchange requires a single writer per socket. On Apple platforms each send is bounded by the socket send low-water mark after poll reports writable, so a slow reader cannot hold a large write past the exchange deadline.

### Readiness on a connected host stream

After the runtime admits the endpoint, `Session::ready` runs Hello and Facts
on that stream under one timeout. Both the kernel boot UUID and the agent
incarnation in Facts must match Welcome before the client returns a session
for commands. A different guest identity or an unexpected reply fails the
probe. Endpoint admission and provider VM boot remain the caller’s responsibility.

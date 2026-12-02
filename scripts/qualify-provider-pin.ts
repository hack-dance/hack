#!/usr/bin/env bun
/**
 * Native provider pin qualification on an Apple Silicon Mac.
 *
 * Runs one bundle (its `hack-v5` and adjacent `hack-native`) against the SmolVM, Docker
 * engine and network-tool inputs its `provider-pins.json` names, inside one private root,
 * and checks in order:
 *
 *   1. archive: every pinned input's exact length matches `size_bytes`; the SmolVM
 *      archive SHA-256 matches the bundle's pin (and upstream's
 *      `checksums.sha256` when given), the archive's own `checksums.txt` matches its files,
 *      and `smolvm-bin` passes `codesign --verify --strict`.
 *   2. prepare: `runtime prepare`, `prepare-engine`, `prepare-network-tools` and `probe`
 *      in three homes. 2a: `prepared-base build`, `verify` (both disks and the overlay's
 *      upper-layer inventory) and `remove` in the second home, each its own check. 2b: a pool
 *      without internet access booted and stopped in the third (network tools included).
 *   3. templates: the first start expands both disk templates at their logical sizes; their
 *      content digests (the runtime's own definition) are printed and compared with the
 *      repository pins when this checkout pins the same archive.
 *   4. disk identity: both machine disks have exactly the profile size, the provider runs
 *      with `SMOLVM_DISK_TRIM=0`, and the identity and size survive writes and deletes.
 *   5. lifecycle: `hack up`, `restart`, `down`, then a lost foreground: the release's answer
 *      to `down --recover` is recorded, and its documented recovery (`down`, `restart
 *      --recover-frontend`, `down`) is followed when it refuses.
 *   6. network modes (second home, with the project pool stopped): approved hosts, extended
 *      hosts and internet, each read back from the provider's stored machine record and
 *      running configuration; the project pool's own network is recorded.
 *   7. `--mount-socket`: a host dependency listener relayed into a container through the
 *      pool's dependency sockets (framed relay), 64 KiB each way (no zero bytes: busybox
 *      `wget --post-file` stops at one), before and after restart.
 *   8. Rosetta (second home, project pool stopped): `runtime up --amd64-emulation`.
 *   9. web plus database: service DNS, and a database write that survives every step.
 *  10. measurements: prepare time, cold and warm `up` to ready, `restart`, `down`, VM plus
 *      helper physical footprint at idle after 0, 3 and 10 minutes (3 is past the 2-minute
 *      reclaim pulse), and idle CPU; then `--warm-runs` (default 5) warm `up -d` runs on the
 *      running pool, each split into phases from the executor's process lifetimes sampled
 *      every 50 ms: launcher until `graph retained-preflight`, the preflight, the gap, `runtime
 *      up`, and serve to ready. `--warm-only` runs steps 1-3 and these warm runs only, for a
 *      quick before/after comparison.
 *  10a. multi-service: add and remove a worker across retained stops and verify SQL.
 *  11. crash durability: commit a fresh PostgreSQL row on the named volume, kill the
 *      verified provider, recover, and read the original and fresh rows on a different boot.
 *
 * `--profile` (default `development`) selects the profile of the second and third homes'
 * pools; the project pool is the frontend's. The run grants its own fixture's project share
 * (`HACK_NATIVE_SHARED_SOURCE=1`) and keeps secrets off the keychain.
 *
 * Preview-first: without --run it prints the plan and changes nothing. It never uses
 * sudo, never reads or writes the real home (every child gets a HOME, XDG directories,
 * HACK_HOME and HACK_NATIVE_HOME inside the root), keeps Docker clients pointed at a dead
 * socket, and disables daemon autostart. The provider itself uses the short
 * `/private/tmp/hkl-*` alias the runtime creates for every pool.
 *
 * By default the first failed check prints one `FAIL <step>: <check>: <detail>` line, writes
 * evidence/failure.json and exits 1; nothing is stopped or removed, so the state can be
 * inspected, and the line names the command that stops each pool. With `--keep-going`
 * every failed check is recorded and the run continues (a failed step 1-3 still ends it).
 * After any failed step, including a recorded check failure, every pool of the run is asked
 * to stop and the run shows that no provider of its homes and no foreground it started is
 * still running before the next step
 * boots a pool; when it cannot, every later step is skipped and the evidence recorded. At
 * the end the run asks every pool to stop, lists each failure and exits 1. Exit 0 means
 * every selected check passed. Step 5 also records the lost-foreground recovery answers
 * in qualification.json. At the end it also checks that no provider of its homes
 * is still running (a run that leaves one fails and lists it). The only processes it
 * signals are its own children (a foreground still running after every pool was asked to
 * stop gets SIGTERM at cleanup) and, in step 11, the provider VM process of its own pool,
 * which it identifies by the pool receipt, executable path, user and start time before
 * sending SIGKILL.
 */
import { createHash } from "node:crypto";
import {
  closeSync,
  existsSync,
  fstatSync,
  lstatSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  readSync,
  realpathSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { basename, dirname, isAbsolute, join, resolve } from "node:path";
import { isRecord } from "../src/lib/guards.ts";

export const GIB = 1024 * 1024 * 1024;

/** Disk sizes the runtime declares per profile (`provider::Profile`). */
export const PROFILE_DISKS = {
  development: { storage: 32 * GIB, overlay: 10 * GIB },
  research: { storage: 4 * GIB, overlay: 4 * GIB },
} as const;

/** Logical sizes of the expanded SmolVM disk templates. */
export const TEMPLATE_LENGTHS = {
  "storage-template.ext4": 21_474_836_480,
  "overlay-template.ext4": 10_737_418_240,
} as const;

/**
 * Machine-record fields (SmolVM 1.35.4 `VmRecord`) that must stay inert. Kept equal to
 * `INERT_RECORD_FIELDS` in `packages/runtime-core/src/provider/config_audit.rs`; a test
 * compares the two lists.
 */
export const INERT_RECORD_FIELDS = [
  "pause_reason",
  "paused_checkpoint",
  "disks",
  "cache_disk",
  "disk_volumes",
  "block_private",
  "staged_mounts_detached_from",
  "udp_ports",
  "nested_virt",
  "egress_rules",
  "dns_options",
  "shm_size",
  "guest_subnet",
  "detached",
  "keep_identity",
  "stop_on_exit",
  "stop_signal",
  "stop_timeout_secs",
  "credential_policy",
  "external_interceptor_required",
  "mediated_egress_required",
  "credential_placeholders",
  "credentials_supplied_by_api",
  "packed_image_on_storage",
  "source_registry_ref",
  "image_origin",
  "image_origin_digest",
  "checkpoint_head",
  "host_uid_owner",
  "recorded_ownership",
  "allocated_ports",
  "listen_addresses",
  "oci_platform",
  "switch",
  "auto_ports",
  "forkable",
  "golden",
  "fork_env",
  "ephemeral",
  "runtime_managed",
  "cuda",
  "cuda_fork_pool_size",
  "cuda_vram_limit_mib",
  "cuda_preload_modules",
  "source_smolmachine",
  "fork_generation",
  "fork_lineage_pid_start_time",
  "fork_overlay_owner",
  "forkpoint_held",
  "health_interval_secs",
  "health_timeout_secs",
  "health_retries",
  "health_startup_grace_secs",
] as const;

/** Running-configuration resource fields that must stay inert (`INERT_RUNNING_RESOURCES`). */
export const INERT_RUNNING_RESOURCES = [
  "nested_virt",
  "disks",
  "cache_disk",
  "disk_volumes",
  "block_private",
  "egress_rules",
  "dns_options",
  "shm_size",
  "guest_subnet",
  "switch",
] as const;

/**
 * The runtime's inert rule: absent, null, false, or empty; `block_private`, `auto_ports` and
 * `credential_policy` only absent or null.
 */
export function inertField(field: string, value: unknown): boolean {
  if (
    field === "block_private" ||
    field === "auto_ports" ||
    field === "credential_policy"
  ) {
    return value === undefined || value === null;
  }
  if (value === undefined || value === null || value === false) {
    return true;
  }
  if (Array.isArray(value)) {
    return value.length === 0;
  }
  if (typeof value === "object") {
    return Object.keys(value).length === 0;
  }
  return false;
}

/** Fields of a stored record or running resources that are not inert, by the runtime's rule. */
export function activeFields(
  value: Record<string, unknown>,
  fields: readonly string[]
): string[] {
  return fields.filter((field) => !inertField(field, value[field]));
}

const DIGEST_DOMAIN = Buffer.from("hack.disk-template.content.v1\0");
const BLOCK = 4096;

function le64(value: number): Buffer {
  const buffer = Buffer.alloc(8);
  buffer.writeBigUInt64LE(BigInt(value));
  return buffer;
}

/**
 * `disk_template::content_digest` over a whole file: SHA-256 of the domain, block size and
 * logical length, then each non-zero 4 KiB block as its index and bytes. Holes and zero
 * blocks are elided, so the value does not depend on sparseness.
 */
export function contentDigest(path: string): {
  sha256: string;
  length: number;
} {
  const descriptor = openSync(path, "r");
  try {
    const length = fstatSync(descriptor).size;
    const hash = createHash("sha256");
    hash.update(DIGEST_DOMAIN);
    hash.update(le64(BLOCK));
    hash.update(le64(length));
    const chunk = Buffer.alloc(16 * 1024 * 1024);
    const zero = Buffer.alloc(BLOCK);
    let offset = 0;
    while (offset < length) {
      // Fill the chunk completely so block indices stay aligned across short reads.
      const wanted = Math.min(chunk.length, length - offset);
      let read = 0;
      while (read < wanted) {
        const got = readSync(
          descriptor,
          chunk,
          read,
          wanted - read,
          offset + read
        );
        if (got <= 0) {
          throw new Error(`short read at ${offset + read} in ${path}`);
        }
        read += got;
      }
      for (let start = 0; start < read; start += BLOCK) {
        const end = Math.min(start + BLOCK, read);
        const size = end - start;
        if (chunk.compare(zero, 0, size, start, end) !== 0) {
          hash.update(le64((offset + start) / BLOCK));
          hash.update(chunk.subarray(start, end));
        }
      }
      offset += read;
    }
    return { sha256: hash.digest("hex"), length };
  } finally {
    closeSync(descriptor);
  }
}

/** Pinned template digests from the runtime source, with the archive they were derived from. */
export function sourceTemplatePins(
  source: string
): { archive: string; templates: Record<string, string> } | null {
  const archive =
    /"([0-9a-f]{64})",\s*super::super::artifact::(?:UPSTREAM_)?ARCHIVE_SHA256/.exec(
      source
    )?.[1];
  const templates: Record<string, string> = {};
  for (const match of source.matchAll(
    /name:\s*"([a-z-]+-template\.ext4)",\s*logical_len:\s*[0-9_]+,\s*content_sha256:\s*"([0-9a-f]{64})"/g
  )) {
    templates[match[1] as string] = match[2] as string;
  }
  if (!archive || Object.keys(templates).length !== 2) {
    return null;
  }
  return { archive, templates };
}

/**
 * The provider's memory as the kernel accounts it (`proc_pid_rusage` `ri_phys_footprint`
 * and `ri_resident_size`), from `runtime status --json` `provider_memory`. This is the
 * figure native admission charges. `null` when the pool is not running or the field is
 * missing.
 */
export function kernelProviderMemory(status: Record<string, unknown>): {
  footprint: number;
  resident: number;
  treeFootprint: number | null;
} | null {
  const memory = status.provider_memory;
  if (typeof memory !== "object" || memory === null) {
    return null;
  }
  const { physical_footprint_bytes: footprint, resident_bytes: resident } =
    memory as Record<string, unknown>;
  if (!(Number.isSafeInteger(footprint) && Number.isSafeInteger(resident))) {
    return null;
  }
  return {
    footprint: footprint as number,
    resident: resident as number,
    treeFootprint: treeFootprint(status.provider_resources),
  };
}

/** The closed `code` of the native executor's JSON refusal on stderr, or `null`. */
export function executorErrorCode(stderr: string): string | null {
  try {
    const value: unknown = JSON.parse(
      stderr.trim().split(/\r?\n/).at(-1) ?? ""
    );
    const code =
      typeof value === "object" && value !== null
        ? (value as Record<string, unknown>).code
        : undefined;
    return typeof code === "string" && /^[a-z][a-z0-9_]{0,79}$/.test(code)
      ? code
      : null;
  } catch {
    return null;
  }
}

/** The kernel footprint summed over the provider's whole process tree, or `null`. */
function treeFootprint(resources: unknown): number | null {
  const processes =
    typeof resources === "object" && resources !== null
      ? (resources as Record<string, unknown>).processes
      : undefined;
  if (!Array.isArray(processes) || processes.length === 0) {
    return null;
  }
  let total = 0;
  for (const entry of processes) {
    const bytes =
      typeof entry === "object" && entry !== null
        ? (entry as Record<string, unknown>).physical_footprint_bytes
        : undefined;
    if (!Number.isSafeInteger(bytes)) {
      return null;
    }
    total += bytes as number;
  }
  return total;
}

/**
 * `footprint` reports physical footprint as `Footprint: <n> <unit>`; returns bytes. Its
 * header line undercounts a VM process against the kernel's `phys_footprint` (about 237
 * MiB against 800 to 1,000 MiB on one pool), so it is reported only beside
 * [`kernelProviderMemory`], never instead of it.
 */
export function parseFootprint(text: string): number | null {
  const match = /Footprint:\s*([0-9]+(?:\.[0-9]+)?)\s*(B|KB|MB|GB)\b/.exec(
    text
  );
  if (!match) {
    return null;
  }
  const scale = { B: 1, KB: 1024, MB: 1024 ** 2, GB: 1024 ** 3 }[
    match[2] as "B" | "KB" | "MB" | "GB"
  ];
  return Math.round(Number(match[1]) * scale);
}

/** `top -l 1 -pid <pid> -stats pid,mem`: the MEM column (physical footprint) in bytes. */
export function parseTopMemory(text: string, pid: number): number | null {
  for (const line of text.split("\n")) {
    const match = /^\s*(\d+)\s+([0-9]+(?:\.[0-9]+)?)([BKMG])\+?-?\s*$/.exec(
      line
    );
    if (match && Number(match[1]) === pid) {
      const scale = { B: 1, K: 1024, M: 1024 ** 2, G: 1024 ** 3 }[
        match[3] as "B" | "K" | "M" | "G"
      ];
      return Math.round(Number(match[2]) * scale);
    }
  }
  return null;
}

/** `ps -o time=` CPU time (`[[dd-]hh:]mm:ss[.cc]`) in seconds. */
export function parseCpuTime(text: string): number | null {
  const match = /^\s*(?:(\d+)-)?(?:(\d+):)?(\d+):(\d+(?:\.\d+)?)\s*$/.exec(
    text
  );
  if (!match) {
    return null;
  }
  const [, days, hours, minutes, seconds] = match;
  return (
    Number(days ?? 0) * 86_400 +
    Number(hours ?? 0) * 3600 +
    Number(minutes) * 60 +
    Number(seconds)
  );
}

/** One `ps -A -o pid=,ppid=,rss=,time=,command=` row. */
export interface ProcessRow {
  pid: number;
  ppid: number;
  rssKib: number;
  cpuSeconds: number;
  command: string;
}

export function parseProcessRows(text: string): ProcessRow[] {
  const rows: ProcessRow[] = [];
  for (const line of text.split("\n")) {
    const match = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\S+)\s+(.+)$/.exec(line);
    const cpu = match ? parseCpuTime(match[4] as string) : null;
    if (match && cpu !== null) {
      rows.push({
        pid: Number(match[1]),
        ppid: Number(match[2]),
        rssKib: Number(match[3]),
        cpuSeconds: cpu,
        command: match[5] as string,
      });
    }
  }
  return rows;
}

/** Provider processes of one candidate home: executables under its prepared provider tree. */
export function providerProcesses(
  rows: ProcessRow[],
  providers: string
): ProcessRow[] {
  const prefix = `${providers}/smolvm-`;
  return rows.filter((row) => row.command.startsWith(prefix));
}

/** One `ps` sample of this home's executor processes, at `at` seconds after the command began. */
export interface PhaseSample {
  at: number;
  commands: string[];
}

/** Per-phase timings of one warm `up -d`, from executor process lifetimes (sampled). */
export interface WarmPhases {
  launcher_to_preflight_s: number | null;
  retained_preflight_s: number | null;
  preflight_to_runtime_up_s: number | null;
  runtime_up_s: number | null;
  serve_to_ready_s: number | null;
  total_s: number;
  /** Median interval between samples: each boundary is accurate to about this much. */
  sample_period_s: number | null;
  /**
   * Phases seen in one sample only. Their value is the interval between the samples either
   * side of that one, the longest the process can have lived; every other phase value is
   * accurate to about one period at each end.
   */
  single_sample: string[];
}

/**
 * Split a warm `up -d` into phases from samples of the executor's process command lines:
 * the launcher until `graph retained-preflight` appears, that preflight, the gap until
 * `runtime up`, `runtime up` itself, and the rest (plan, serve, health and publish) until
 * the command exits at `total`. Each boundary is accurate to about one sampling period; a
 * process seen in a single sample is reported as the interval between its neighbouring
 * samples (its longest possible lifetime) and listed in `single_sample`.
 */
export function warmPhases(samples: PhaseSample[], total: number): WarmPhases {
  const seen = (pattern: RegExp) => {
    const times = samples
      .filter((sample) =>
        sample.commands.some((command) => pattern.test(command))
      )
      .map((sample) => sample.at);
    return times.length > 0
      ? { first: Math.min(...times), last: Math.max(...times) }
      : null;
  };
  const preflight = seen(/\sgraph retained-preflight(\s|$)/);
  const runtimeUp = seen(/\sruntime up(\s|$)/);
  const gaps = samples
    .slice(1)
    .map((sample, index) => sample.at - (samples[index] as PhaseSample).at)
    .sort((a, b) => a - b);
  const period =
    gaps.length > 0
      ? (gaps[Math.floor((gaps.length - 1) / 2)] as number)
      : null;
  const singleSample: string[] = [];
  const span = (from: number | undefined, to: number | undefined) =>
    from === undefined || to === undefined
      ? null
      : round(Math.max(0, to - from));
  const lifetime = (name: string, observed: typeof preflight) => {
    if (observed && observed.first === observed.last) {
      singleSample.push(name);
      const index = samples.findIndex((sample) => sample.at === observed.first);
      const before = samples[index - 1]?.at ?? 0;
      const after = samples[index + 1]?.at ?? total;
      return round(after - before);
    }
    return span(observed?.first, observed?.last);
  };
  return {
    launcher_to_preflight_s: span(0, preflight?.first),
    retained_preflight_s: lifetime("retained_preflight_s", preflight),
    preflight_to_runtime_up_s: span(preflight?.last, runtimeUp?.first),
    runtime_up_s: lifetime("runtime_up_s", runtimeUp),
    serve_to_ready_s: span(runtimeUp?.last, total),
    total_s: round(total),
    sample_period_s: period === null ? null : round(period),
    single_sample: singleSample,
  };
}

/**
 * Whether a `ps` command line is an executor process of this run: it runs `native` (or any
 * `hack-native` executable, however it was launched) with `--candidate-root home`, so other
 * homes' or the user's own Hack processes on the host are never counted.
 */
export function isExecutor(
  command: string,
  native: string,
  home: string
): boolean {
  const program = command.startsWith(`${native} `)
    ? native
    : (command.split(" ")[0] ?? "");
  return (
    (program === "hack-native" || program.endsWith("/hack-native")) &&
    command.includes(` --candidate-root ${home} `)
  );
}

export interface Options {
  hack: string;
  native: string;
  bundle: string;
  root: string;
  providerArchive: string;
  engineArchive: string;
  builderArchive: string;
  networkTools: string;
  webImage: string;
  dbImage: string;
  upstreamChecksums: string | null;
  approvedHosts: [string, string];
  amd64Image: string | null;
  idleMinutes: number[];
  skipIdle: boolean;
  warmRuns: number;
  warmOnly: boolean;
  keepGoing: boolean;
  profile: "development" | "research";
  caddy: string | null;
  /** The Caddy binary's SHA-256, which the CLI checks before it serves HTTPS. */
  caddySha256: string | null;
  httpsPort: number | null;
  run: boolean;
}

const DEVELOPMENT_DISK_BUDGETS = {
  fresh: ["new-pool-storage-overlay-host-reserve", 58 * GIB],
  running: ["verified-live-owned-pool-host-reserve", 16 * GIB],
  stopped: ["verified-stopped-owned-pool-host-reserve", 16 * GIB],
} as const;

type DevelopmentPool = keyof typeof DEVELOPMENT_DISK_BUDGETS;

/** Verify the public probe's budget independently of the runtime's constants. */
export function matchesDevelopmentDiskBudget(
  probe: Record<string, unknown>,
  pool: DevelopmentPool
): boolean {
  const [basis, minimum] = DEVELOPMENT_DISK_BUDGETS[pool];
  const free = probe.disk_free_bytes;
  return (
    probe.profile === "development" &&
    probe.host_supported === true &&
    probe.disk_budget_basis === basis &&
    probe.minimum_disk_free_bytes === minimum &&
    typeof free === "number" &&
    Number.isSafeInteger(free) &&
    free >= 0
  );
}

const USAGE = `Usage: bun scripts/qualify-provider-pin.ts --hack /abs/bundle/hack-v5 --home /abs/empty-private-root \\
  --provider-archive /abs/smolvm-<v>-darwin-arm64.tar.gz --engine-archive /abs/docker-<v>.tgz \\
  --builder-archive /abs/pinned-buildx --network-tools /abs/private-apk-dir --web-image busybox@sha256:... --db-image postgres@sha256:... \\
  [--upstream-checksums /abs/checksums.sha256] [--approved-host example.com --approved-host example.org] \\
  [--amd64-image repo@sha256:...] [--idle-minutes 0,3,10 | --skip-idle] \\
  [--warm-runs 5] [--warm-only] \\
  [--profile development|research] [--keep-going] \\
  [--caddy /abs/caddy --caddy-sha256 <hex> --https-port 8443] [--run]`;

function idleMinutes(text: string): number[] {
  const idle = text.split(",").map(Number);
  const valid =
    idle.length > 0 &&
    idle.every(
      (minute) => Number.isInteger(minute) && minute >= 0 && minute <= 60
    ) &&
    idle.every(
      (minute, index) => index === 0 || minute > (idle[index - 1] as number)
    );
  if (!valid) {
    throw new Error(
      "--idle-minutes must be increasing whole minutes from 0 to 60."
    );
  }
  return idle;
}

function wholeNumber(name: string, text: string, maximum: number): number {
  const value = Number(text);
  if (!(Number.isInteger(value) && value >= 0 && value <= maximum)) {
    throw new Error(`${name} must be a whole number from 0 to ${maximum}.`);
  }
  return value;
}

function profileOption(value: string): "development" | "research" {
  if (value !== "development" && value !== "research") {
    throw new Error("--profile must be development or research.");
  }
  return value;
}

const FLAGS = new Set(["--run", "--skip-idle", "--warm-only", "--keep-going"]);

/**
 * The optional native HTTPS selection. The CLI accepts it only as the binary, its SHA-256
 * and the port together, so a partial set is refused here before anything runs.
 */
function httpsOptions(
  caddy: string | null,
  caddySha256: string | null,
  portText: string | null
): Pick<Options, "caddy" | "caddySha256" | "httpsPort"> {
  const given = [caddy, caddySha256, portText].filter(
    (value) => value !== null
  );
  if (given.length !== 0 && given.length !== 3) {
    throw new Error("--caddy, --caddy-sha256 and --https-port go together.");
  }
  if (caddySha256 !== null && !/^[0-9a-f]{64}$/.test(caddySha256)) {
    throw new Error("--caddy-sha256 must be 64 lowercase hex characters.");
  }
  const httpsPort = portText === null ? null : Number(portText);
  if (
    httpsPort !== null &&
    !(Number.isInteger(httpsPort) && httpsPort >= 1024 && httpsPort <= 65_535)
  ) {
    throw new Error("--https-port must be an unprivileged port.");
  }
  return { caddy, caddySha256, httpsPort };
}

/**
 * Whether the selected Caddy binary is missing or its SHA-256 differs from
 * `--caddy-sha256`. Checked before a run does any work, so a wrong pin fails in seconds
 * rather than at the CLI's own check after preparation. `null` when HTTPS is not selected
 * or the binary matches.
 */
export function caddyProblem(
  options: Pick<Options, "caddy" | "caddySha256">
): string | null {
  if (options.caddy === null || options.caddySha256 === null) {
    return null;
  }
  if (!existsSync(options.caddy)) {
    return `Missing ${options.caddy}.`;
  }
  let actual: string;
  try {
    if (!statSync(options.caddy).isFile()) {
      return `${options.caddy} is not a regular file.`;
    }
    actual = createHash("sha256")
      .update(readFileSync(options.caddy))
      .digest("hex");
  } catch {
    return `Cannot read ${options.caddy}.`;
  }
  return actual === options.caddySha256
    ? null
    : `--caddy-sha256 does not match ${options.caddy} (its SHA-256 is ${actual}).`;
}

/** Parse and validate arguments; throws with a usage line on any problem. */
export function parseOptions(argv: string[]): Options {
  const values = new Map<string, string[]>();
  const flags = new Set<string>();
  for (let index = 0; index < argv.length; index++) {
    const name = argv[index] as string;
    if (FLAGS.has(name)) {
      flags.add(name);
      continue;
    }
    const value = argv[index + 1];
    if (
      !name.startsWith("--") ||
      value === undefined ||
      value.startsWith("--")
    ) {
      throw new Error(`Unexpected argument ${name}.\n${USAGE}`);
    }
    values.set(name, [...(values.get(name) ?? []), value]);
    index++;
  }
  const one = (name: string, required = true): string | null => {
    const list = values.get(name) ?? [];
    if (list.length > 1 || (required && list.length === 0)) {
      throw new Error(`${name} must be given exactly once.\n${USAGE}`);
    }
    return list[0] ?? null;
  };
  const absolute = (name: string, required = true): string | null => {
    const value = one(name, required);
    if (value !== null && !isAbsolute(value)) {
      throw new Error(`${name} must be an absolute path.`);
    }
    return value;
  };
  const pinned = (name: string, required = true): string | null => {
    const value = one(name, required);
    if (value !== null && !/@sha256:[0-9a-f]{64}$/.test(value)) {
      throw new Error(
        `${name} must be pinned by digest (repository@sha256:...).`
      );
    }
    return value;
  };
  const hack = absolute("--hack") as string;
  const hosts = values.get("--approved-host") ?? ["example.com", "example.org"];
  if (
    hosts.length !== 2 ||
    hosts.some((host) => !/^[a-z0-9.-]+\.[a-z]{2,}$/.test(host))
  ) {
    throw new Error(
      "--approved-host must be given twice (or not at all) as DNS names."
    );
  }
  const idle = idleMinutes(one("--idle-minutes", false) ?? "0,3,10");
  const warmRuns = wholeNumber(
    "--warm-runs",
    one("--warm-runs", false) ?? "5",
    20
  );
  const profile = profileOption(one("--profile", false) ?? "development");
  const { caddy, caddySha256, httpsPort } = httpsOptions(
    absolute("--caddy", false),
    one("--caddy-sha256", false),
    one("--https-port", false)
  );
  return {
    hack,
    bundle: dirname(hack),
    native: join(dirname(hack), "hack-native"),
    root: absolute("--home") as string,
    providerArchive: absolute("--provider-archive") as string,
    engineArchive: absolute("--engine-archive") as string,
    builderArchive: absolute("--builder-archive") as string,
    networkTools: absolute("--network-tools") as string,
    webImage: pinned("--web-image") as string,
    dbImage: pinned("--db-image") as string,
    upstreamChecksums: absolute("--upstream-checksums", false),
    approvedHosts: [hosts[0] as string, hosts[1] as string],
    amd64Image: pinned("--amd64-image", false),
    idleMinutes: flags.has("--skip-idle") ? [] : idle,
    skipIdle: flags.has("--skip-idle"),
    warmRuns,
    warmOnly: flags.has("--warm-only"),
    keepGoing: flags.has("--keep-going"),
    profile,
    caddy,
    caddySha256,
    httpsPort,
    run: flags.has("--run"),
  };
}

/** The fixture's routed hostname when the run selects native HTTPS. */
export const HTTPS_ROUTE_HOST = "web.provider-qual.hack.local";

/**
 * The fixture project. With `routeHost`, `web` gets the documented Caddy route labels on
 * its probe port, so a run with `--caddy` actually serves a route over native HTTPS.
 */
export function compose(
  webImage: string,
  dbImage: string,
  alias: string,
  routeHost: string | null = null,
  topology: "web-db" | "web-db-worker" = "web-db"
): string {
  const labels = routeHost
    ? `
    labels:
      caddy: ${routeHost}
      caddy.reverse_proxy: "{{upstreams 8080}}"
      caddy.tls: internal`
    : "";
  const worker =
    topology === "web-db-worker"
      ? `
  worker:
    image: ${webImage}
    command: ["sleep", "3600"]`
      : "";
  return `services:
  web:
    image: ${webImage}${labels}
    command: ["sh", "-c", "mkdir -p /srv && echo ready > /srv/index.txt && exec httpd -f -p 8080 -h /srv"]
    extra_hosts:
      - "${alias}:host-gateway"
    healthcheck:
      x-hack-http: {port: 8080, path: /index.txt, interval_ms: 1000, timeout_ms: 2000, retries: 60, start_period_ms: 1000}
  db:
    image: ${dbImage}
    environment:
      POSTGRES_PASSWORD: qualification
    volumes:
      - "db-data:/var/lib/postgresql/data"${worker}
volumes:
  db-data: {}
`;
}

/** Require engine-observed compute absence and retained data for an exact run. */
export function stoppedFixtureVolume(
  snapshot: Record<string, unknown>,
  run: string,
  services: readonly string[]
): string | null {
  const { receipt, observations } = snapshot;
  if (
    !isRecord(receipt) ||
    receipt.run !== run ||
    receipt.phase !== "stopped-data-retained" ||
    snapshot.journal_incomplete !== false ||
    !isRecord(receipt.resources) ||
    !isRecord(observations)
  ) {
    return null;
  }
  const volume = receipt.resources["volume:db-data"];
  const observedVolume = observations["volume:db-data"];
  if (
    !isRecord(volume) ||
    typeof volume.name !== "string" ||
    !volume.name ||
    !isRecord(observedVolume) ||
    observedVolume.state !== "present"
  ) {
    return null;
  }
  const compute = Object.keys(receipt.resources).filter(
    (key) => key.startsWith("container:") || key.startsWith("network:")
  );
  const containers = compute.filter((key) => key.startsWith("container:"));
  const expected = new Set(services.map((service) => `container:${service}`));
  return compute.length > containers.length &&
    containers.length === expected.size &&
    containers.every((key) => expected.has(key)) &&
    compute.every((key) => {
      const item = observations[key];
      return isRecord(item) && item.state === "absent";
    })
    ? volume.name
    : null;
}

/** Native Caddy's local root CA under a native home (`native-https/data`). */
export function nativeCaRoot(home: string): string {
  return join(home, "native-https/data/caddy/pki/authorities/local/root.crt");
}

/**
 * `curl` for one routed hostname on the native HTTPS port: resolved to loopback without
 * DNS, trusting only `ca`, so a pass proves the route, SNI and the home's own CA.
 */
export function httpsRouteRequest(
  ca: string,
  host: string,
  port: number
): string[] {
  return [
    "/usr/bin/curl",
    "--silent",
    "--show-error",
    "--fail",
    "--max-time",
    "15",
    "--cacert",
    ca,
    "--resolve",
    `${host}:${port}:127.0.0.1`,
    `https://${host}:${port}/index.txt`,
  ];
}

/** The host dependency listener: 64 KiB of fixed bytes out, the SHA-256 of what came in. */
export const DEPENDENCY_SERVER = `const body = new Uint8Array(65536).map((_, i) => i % 251);
const server = Bun.serve({
  hostname: "127.0.0.1",
  port: Number(process.argv[2]),
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/blob") return new Response(body);
    if (url.pathname === "/echo") {
      const bytes = new Uint8Array(await request.arrayBuffer());
      const digest = new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
      return new Response(digest + " " + bytes.length + "\\n");
    }
    return new Response("not found", { status: 404 });
  },
});
console.log(String(server.port));
`;

export const BLOB_SHA256 = createHash("sha256")
  .update(Uint8Array.from({ length: 65_536 }, (_, index) => index % 251))
  .digest("hex");

class Failure extends Error {}

/** Console progress from this foreground's own stderr, after startup has completed. */
export function foregroundReadyRun(stderr: string): string | null {
  return (
    /^SUCCESS: Project is ready \([^\r\n]*; run ([0-9a-f]{32})\)\. Use hack ps and hack logs from another terminal; press Ctrl-C to stop\.$/m.exec(
      stderr
    )?.[1] ?? null
  );
}

/**
 * Primary code in the foreground's terminal console error. Qualification fixes the
 * console logger and does not enable debug stacks; earlier output and runtime notes
 * may contain service text and cannot establish the command's failure code. The
 * CLI appends failed-service tails after their own heading; those are not errors
 * emitted by the frontend, even if a service printed an identical-looking line.
 */
export function terminalRuntimeErrorCode(stderr: string): string | null {
  const diagnostic =
    stderr.split(/\r?\nLast output of failed services \(/, 1)[0] ?? "";
  const line = diagnostic.trimEnd().split(/\r?\n/).at(-1) ?? "";
  return (
    /^ERROR: Native runtime request failed \(([a-z][a-z0-9_]{0,79})(?:: [a-z][a-z0-9_]{0,79})?\); [^\r\n]+$/.exec(
      line
    )?.[1] ?? null
  );
}

/** Startup progress is small; fail closed rather than reading an unbounded log. */
function startupOutput(path: string): string {
  if (!existsSync(path)) {
    return "";
  }
  const descriptor = openSync(path, "r");
  try {
    const length = fstatSync(descriptor).size;
    if (length > 1024 * 1024) {
      throw new Failure(
        "Startup diagnostic exceeds the observation limit; see evidence."
      );
    }
    const bytes = Buffer.alloc(length);
    const read = readSync(descriptor, bytes, 0, length, 0);
    return bytes.subarray(0, read).toString("utf8");
  } finally {
    closeSync(descriptor);
  }
}

interface Result {
  code: number;
  stdout: string;
  stderr: string;
  seconds: number;
}

const SYSTEM_PATH = "/usr/bin:/bin:/usr/sbin:/sbin";

/** A candidate home's provider `$HOME` (the runtime's `run/smolvm/home`). */
const PROVIDER_HOME = join(".hack-local", "run", "smolvm", "home");

/** Each wget invocation opens a fresh connection through the same relay. */
export const RELAY_CYCLES_SCRIPT = `set -eu
payload=$(mktemp)
trap 'rm -f "$payload"' EXIT
cycle=1
while [ "$cycle" -le 256 ]; do
  if ! wget -q -T 3 -O "$payload" http://dependency.qualification.test/blob; then
    echo "relay cycle $cycle: download failed" >&2
    exit 1
  fi
  sum=$(sha256sum "$payload")
  if [ "\${sum%% *}" != "${BLOB_SHA256}" ]; then
    echo "relay cycle $cycle: payload digest mismatch" >&2
    exit 1
  fi
  cycle=$((cycle + 1))
done
printf '%s\\n' "$((cycle - 1))"`;

export class Qualification {
  /** Read boundary for testing a stale diagnostic snapshot racing with child exit. */
  readStartupOutput = startupOutput;
  readonly evidence: string;
  readonly main: string;
  readonly aux: string;
  readonly isolated: string;
  readonly project: string;
  readonly env: Record<string, string>;
  readonly measurements: Record<string, unknown> = {};
  readonly passed: string[] = [];
  readonly failed: string[] = [];
  /** Whether the current step must pass for any later step to mean anything. */
  stepRequired = true;
  readonly recorded: Record<string, unknown> = {};
  step = "setup";
  pins: Record<string, Record<string, unknown>> = {};
  foreground: ReturnType<typeof Bun.spawn> | null = null;
  /** Foregrounds of this run that were replaced or abandoned while still running. */
  readonly strays: ReturnType<typeof Bun.spawn>[] = [];
  /** Set when a failed step's pools or foregrounds could not be shown stopped. */
  blocked: string | null = null;
  /** How long a foreground of this run gets to exit after it was asked to. */
  exitWaitMs = 120_000;
  dependencyServer: ReturnType<typeof Bun.spawn> | null = null;
  dependencyPort = 0;
  sequence = 0;

  readonly options: Options;

  constructor(options: Options) {
    this.options = options;
    const root = options.root;
    this.evidence = join(root, "evidence");
    this.main = join(root, "candidate");
    this.aux = join(root, "candidate-network");
    this.isolated = join(root, "candidate-isolated");
    this.project = join(root, "project");
    const user = join(root, "user-home");
    this.env = {
      PATH: SYSTEM_PATH,
      LANG: "C",
      LC_ALL: "C",
      HOME: user,
      XDG_CONFIG_HOME: join(user, ".config"),
      XDG_DATA_HOME: join(user, ".local/share"),
      XDG_STATE_HOME: join(user, ".local/state"),
      XDG_CACHE_HOME: join(user, ".cache"),
      TMPDIR: join(root, "tmp"),
      HACK_HOME: join(root, "cli-home"),
      HACK_NATIVE_HOME: this.main,
      HACK_RUNTIME_BACKEND: "native",
      HACK_NATIVE_PREPARED_BASE: "off",
      // The fixture project is this run's own: grant its share, and keep secrets off the
      // login keychain (the isolated HOME has none, and a prompt would stall the run).
      HACK_NATIVE_SHARED_SOURCE: "1",
      HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK: "1",
      HACK_NO_INTERACTIVE: "1",
      HACK_DAEMON_AUTOSTART_DISABLE: "1",
      HACK_LOGGER: "console",
      HACK_NATIVE_DEPENDENCIES: join(root, "fixtures", "dependencies.json"),
      DOCKER_HOST: `unix://${join(root, "no-docker.sock")}`,
    };
    if (options.caddy && options.caddySha256 && options.httpsPort) {
      this.env.HACK_NATIVE_CADDY_BINARY = options.caddy;
      this.env.HACK_NATIVE_CADDY_SHA256 = options.caddySha256;
      this.env.HACK_NATIVE_HTTPS_PORT = String(options.httpsPort);
    }
  }

  note(line: string): void {
    console.log(line);
  }

  check(name: string, ok: boolean, detail = ""): void {
    if (!ok) {
      const message = `${name}${detail ? `: ${detail}` : ""}`;
      if (!this.options.keepGoing || this.stepRequired) {
        throw new Failure(message);
      }
      this.failed.push(`${this.step}: ${message}`);
      this.note(`FAIL ${this.step}: ${message} (continuing: --keep-going)`);
      return;
    }
    this.passed.push(`${this.step}: ${name}`);
    this.note(`PASS ${this.step}: ${name}`);
  }

  measure(name: string, value: unknown): void {
    this.measurements[name] = value;
    this.note(`MEASURE ${name} = ${JSON.stringify(value)}`);
  }

  label(name: string): string {
    this.sequence++;
    return `${String(this.sequence).padStart(3, "0")}-${name}`;
  }

  /** Run one bounded command; keep its output as evidence. */
  exec(
    name: string,
    argv: string[],
    options: { timeout?: number; cwd?: string; allowFailure?: boolean } = {}
  ): Result {
    const label = this.label(name);
    const started = performance.now();
    const child = Bun.spawnSync(argv, {
      cwd: options.cwd ?? this.options.root,
      env: this.env,
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      timeout: (options.timeout ?? 180) * 1000,
    });
    const result: Result = {
      code: child.exitCode ?? -1,
      stdout: child.stdout.toString(),
      stderr: child.stderr.toString(),
      seconds: (performance.now() - started) / 1000,
    };
    writeFileSync(
      join(this.evidence, `${label}.json`),
      JSON.stringify({ argv, ...result }, null, 2)
    );
    if (result.code !== 0 && !options.allowFailure) {
      throw new Failure(
        `${name} exited ${result.code}: ${(result.stderr || result.stdout).trim().slice(-600)}`
      );
    }
    return result;
  }

  json(
    name: string,
    argv: string[],
    options: { timeout?: number; cwd?: string } = {}
  ): Record<string, unknown> {
    const result = this.exec(name, argv, options);
    const value: unknown = JSON.parse(result.stdout);
    if (typeof value !== "object" || value === null || Array.isArray(value)) {
      throw new Failure(`${name} did not print a JSON object`);
    }
    return value as Record<string, unknown>;
  }

  runtime(
    home: string,
    name: string,
    args: string[],
    timeout = 300
  ): Record<string, unknown> {
    return this.json(
      name,
      [this.options.native, "--candidate-root", home, ...args],
      { timeout }
    );
  }

  hack(
    name: string,
    args: string[],
    timeout = 180,
    allowFailure = false
  ): Result {
    return this.exec(name, [this.options.hack, ...args], {
      cwd: this.project,
      timeout,
      allowFailure,
    });
  }

  status(home: string): Record<string, unknown> {
    return this.runtime(
      home,
      "runtime-status",
      ["runtime", "status", "--json"],
      60
    );
  }

  owner(home: string): Record<string, unknown> {
    return JSON.parse(
      readFileSync(join(home, ".hack-local/run/smolvm/owner.json"), "utf8")
    );
  }

  /** The provider data directory of a home's pool, through its receipt's short HOME alias. */
  dataDirectory(home: string): string {
    const owner = this.owner(home);
    const machine = String(owner.machine);
    const hash = createHash("sha256")
      .update(machine)
      .digest("hex")
      .slice(0, 16);
    return join(String(owner.short_home), "Library/Caches/smolvm/vms", hash);
  }

  /**
   * The stored machine record through a read-only connection, as the runtime reads it. Not
   * `immutable`: the provider keeps the database in WAL mode, and an immutable open would
   * ignore committed changes still in the WAL. A read-only connection never checkpoints.
   */
  machineRecord(home: string): Record<string, unknown> {
    const database = join(
      home,
      PROVIDER_HOME,
      "Library/Application Support/smolvm/server/smolvm.db"
    );
    const result = this.exec("sqlite-record", [
      "/usr/bin/sqlite3",
      "-readonly",
      "-json",
      `file:${encodeURI(database)}?mode=ro`,
      "SELECT name, CAST(data AS TEXT) AS data FROM vms",
    ]);
    const rows = JSON.parse(result.stdout || "[]") as {
      name: string;
      data: string;
    }[];
    if (rows.length !== 1) {
      throw new Failure(
        `expected one stored machine record, found ${rows.length}`
      );
    }
    return JSON.parse((rows[0] as { data: string }).data);
  }

  runningConfig(home: string): Record<string, unknown> {
    return JSON.parse(
      readFileSync(join(this.dataDirectory(home), "agent.config.json"), "utf8")
    );
  }

  processes(home: string): ProcessRow[] {
    const listing = this.exec("ps", [
      "/bin/ps",
      "-A",
      "-ww",
      "-o",
      "pid=,ppid=,rss=,time=,command=",
    ]);
    return providerProcesses(
      parseProcessRows(listing.stdout),
      realpathSync(join(home, ".hack-local/providers"))
    );
  }

  // 1. Archive hash and signature.
  archive(): void {
    this.step = "1 archive";
    const pins = JSON.parse(
      readFileSync(join(this.options.bundle, "provider-pins.json"), "utf8")
    );
    this.pins = pins;
    for (const file of qualificationInputSizes(this.options, pins)) {
      this.check(
        `${file.name} length matches size_bytes`,
        file.actual === file.expected,
        `${file.actual} bytes; pin ${file.expected}`
      );
    }
    const smolvm = pins.smolvm as Record<string, string>;
    const actual = sha256File(this.options.providerArchive);
    this.note(`INFO pinned SmolVM ${smolvm.version} ${smolvm.archive_sha256}`);
    this.check(
      "archive SHA-256 matches the bundle pin",
      actual === smolvm.archive_sha256,
      actual
    );
    this.check(
      "engine archive SHA-256 matches the bundle pin",
      sha256File(this.options.engineArchive) ===
        (pins.docker as Record<string, string>).archive_sha256
    );
    this.check(
      "buildx SHA-256 matches the bundle pin",
      sha256File(this.options.builderArchive) ===
        (pins.buildx as Record<string, string>).archive_sha256
    );
    if (this.options.upstreamChecksums) {
      // Hack's build is checked against the upstream file it was made from; the build
      // script checks that the two differ only in the rebuilt library.
      const upstream = (pins.smolvm as Record<string, unknown>).upstream as
        | Record<string, string>
        | undefined;
      const name = String(upstream?.url ?? smolvm.url)
        .split("/")
        .pop();
      const line = readFileSync(this.options.upstreamChecksums, "utf8")
        .split("\n")
        .find((row) => row.trim().endsWith(` ${name}`));
      this.check(
        upstream
          ? "pinned upstream archive matches upstream checksums.sha256"
          : "archive matches upstream checksums.sha256",
        line?.split(/\s+/)[0] === (upstream?.archive_sha256 ?? actual),
        line ?? "missing"
      );
    }
    const extract = join(this.options.root, "extract");
    mkdirSync(extract, { mode: 0o700 });
    this.exec("extract", [
      "/usr/bin/tar",
      "-xzf",
      this.options.providerArchive,
      "-C",
      extract,
    ]);
    // Hack's build keeps the upstream directory name (`directory`); older pins did not
    // record one and used the version.
    const tree = join(
      extract,
      smolvm.directory ?? `smolvm-${smolvm.version}-darwin-arm64`
    );
    const listed = readFileSync(join(tree, "checksums.txt"), "utf8")
      .trim()
      .split("\n");
    const mismatched = listed.filter((row) => {
      const [hash, file] = row.split(/\s+/);
      return !file || sha256File(join(tree, file)) !== hash;
    });
    this.check(
      "archive checksums.txt matches its files",
      listed.length > 0 && mismatched.length === 0,
      mismatched.join("; ")
    );
    this.exec("codesign-verify", [
      "/usr/bin/codesign",
      "--verify",
      "--strict",
      "--verbose=2",
      join(tree, "smolvm-bin"),
    ]);
    const details = this.exec("codesign-details", [
      "/usr/bin/codesign",
      "-dv",
      "--verbose=2",
      join(tree, "smolvm-bin"),
    ]);
    const identity = (
      details.stderr.match(/^(Authority|TeamIdentifier|Identifier)=.*$/gm) ?? []
    ).join("; ");
    this.measure("smolvm_signature", identity);
    this.check("smolvm-bin passes codesign --verify --strict", true);
  }

  // 2. Prepare and probe both homes.
  prepare(): void {
    this.step = "2 prepare";
    for (const home of [this.main, this.aux, this.isolated]) {
      mkdirSync(home, { mode: 0o700 });
    }
    const started = performance.now();
    this.runtime(this.main, "prepare", [
      "runtime",
      "prepare",
      "--archive",
      this.options.providerArchive,
    ]);
    this.measure(
      "prepare_provider_seconds",
      round((performance.now() - started) / 1000)
    );
    this.runtime(this.main, "prepare-engine", [
      "runtime",
      "prepare-engine",
      "--archive",
      this.options.engineArchive,
    ]);
    this.runtime(this.main, "prepare-network-tools", [
      "runtime",
      "prepare-network-tools",
      "--directory",
      this.options.networkTools,
    ]);
    this.measure(
      "prepare_total_seconds",
      round((performance.now() - started) / 1000)
    );
    for (const [name, args] of [
      [
        "prepare",
        ["runtime", "prepare", "--archive", this.options.providerArchive],
      ],
      [
        "prepare-engine",
        ["runtime", "prepare-engine", "--archive", this.options.engineArchive],
      ],
      [
        "prepare-network-tools",
        [
          "runtime",
          "prepare-network-tools",
          "--directory",
          this.options.networkTools,
        ],
      ],
    ] as const) {
      this.runtime(this.aux, `aux-${name}`, [...args]);
      this.runtime(this.isolated, `isolated-${name}`, [...args]);
    }
    const probe = this.probeDevelopmentBudget("fresh");
    writeFileSync(
      join(this.evidence, "probe.json"),
      JSON.stringify(probe, null, 2)
    );
    const templates = join(this.main, PROVIDER_HOME, ".smolvm");
    this.check(
      "no expanded template exists before the first start",
      !Object.keys(TEMPLATE_LENGTHS).some((name) =>
        existsSync(join(templates, name))
      )
    );
  }

  probeDevelopmentBudget(pool: DevelopmentPool): Record<string, unknown> {
    const probe = this.runtime(
      this.main,
      `probe-development-${pool}`,
      ["runtime", "probe", "--profile", "development", "--json"],
      60
    );
    this.check(
      `development disk budget matches the ${pool} pool`,
      matchesDevelopmentDiskBudget(probe, pool),
      JSON.stringify({
        basis: probe.disk_budget_basis,
        minimum: probe.minimum_disk_free_bytes,
        free: probe.disk_free_bytes,
      })
    );
    return probe;
  }

  /**
   * 2a. A prepared base, before any other pool runs: `build` boots a verifier pool without
   * internet in the second home (installing the network tools), and `verify` boots it again
   * and checks both disks, including the overlay's upper-layer inventory against the pinned
   * guest's file set. Each command is its own check; the base is removed afterwards.
   */
  async preparedBase(): Promise<void> {
    try {
      this.preparedBaseCommands();
    } finally {
      // A verifier VM left running (a failed teardown, or a command killed at its timeout)
      // must not share the host with the next step's pool: wait, then block later steps.
      await this.settleProviders("2a prepared base");
    }
  }

  /**
   * Wait for every provider of the run to exit; when one does not, or the check fails,
   * record it and skip every later step.
   */
  async settleProviders(after: string): Promise<void> {
    const key = `providers_after_${after.replace(/\W+/g, "_")}`;
    try {
      const left = await this.lingeringProviders();
      if (left.length > 0) {
        this.record(key, left);
        this.blocked = `step ${after} left provider processes running: ${left.join(", ")}`;
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.record(key, { check_failed: message });
      this.blocked = `the provider check after step ${after} failed: ${message}`;
    }
  }

  preparedBaseCommands(): void {
    const store = this.store();
    mkdirSync(store, { mode: 0o700 });
    const native = (name: string, args: string[]) =>
      this.exec(
        name,
        [
          this.options.native,
          "--candidate-root",
          this.aux,
          "runtime",
          "prepared-base",
          ...args,
          "--store",
          store,
          "--json",
        ],
        { timeout: 900, allowFailure: true }
      );
    const detail = (result: Result) =>
      (result.stderr || result.stdout).trim().slice(-600);
    let started = performance.now();
    const built = native("prepared-base-build", [
      "build",
      "--profile",
      this.options.profile,
    ]);
    const base = String(
      (readJson(built.stdout)?.receipt as Record<string, unknown> | undefined)
        ?.base_id ?? ""
    );
    this.check(
      "prepared-base build succeeds",
      built.code === 0 && base.length > 0,
      detail(built)
    );
    if (built.code !== 0 || base.length === 0) {
      return;
    }
    this.measure(
      "prepared_base_build_seconds",
      round((performance.now() - started) / 1000)
    );
    started = performance.now();
    const verified = native("prepared-base-verify", [
      "verify",
      "--base-id",
      base,
    ]);
    this.check(
      "prepared-base verify accepts the base's disks and upper-layer inventory",
      verified.code === 0,
      detail(verified)
    );
    if (verified.code === 0) {
      this.measure(
        "prepared_base_verify_seconds",
        round((performance.now() - started) / 1000)
      );
    }
    const removed = native("prepared-base-remove", [
      "remove",
      "--base-id",
      base,
    ]);
    this.check(
      "prepared-base remove succeeds",
      removed.code === 0,
      detail(removed)
    );
  }

  /**
   * A pool without internet access boots, network tools included, then stops. A guest step
   * that needs the network (apk-tools 3 refreshing its index) times out here, not on a pool
   * with internet; this is the check that failed on the first SmolVM 1.34.1 run.
   */
  isolatedBoot(): void {
    const started = performance.now();
    const result = this.exec(
      "isolated-up",
      [
        this.options.native,
        "--candidate-root",
        this.isolated,
        "runtime",
        "up",
        "--profile",
        this.options.profile,
        "--json",
      ],
      { timeout: 600, allowFailure: true }
    );
    this.check(
      "a pool without internet access boots",
      result.code === 0,
      (result.stderr || result.stdout).trim().slice(-400)
    );
    if (result.code !== 0) {
      return;
    }
    this.measure(
      "isolated_cold_boot_seconds",
      round((performance.now() - started) / 1000)
    );
    const status = this.status(this.isolated);
    this.check(
      "the pool without internet runs with no network",
      status.process_alive === true &&
        JSON.stringify(this.machineRecord(this.isolated).network) === "false",
      JSON.stringify(status.network)
    );
    this.runtime(
      this.isolated,
      "isolated-down",
      ["runtime", "down", "--json"],
      300
    );
  }

  writeProject(): void {
    const fixtures = join(this.options.root, "fixtures");
    mkdirSync(fixtures, { mode: 0o700 });
    mkdirSync(join(this.project, ".hack"), { recursive: true, mode: 0o700 });
    const alias = "dependency.qualification.test";
    writeFileSync(
      join(this.project, ".hack/hack.config.json"),
      JSON.stringify({
        name: "provider-qual",
        dev_host: "provider-qual.hack.local",
      })
    );
    writeFileSync(
      join(this.project, ".hack/docker-compose.yml"),
      compose(
        this.options.webImage,
        this.options.dbImage,
        alias,
        this.options.caddy ? HTTPS_ROUTE_HOST : null
      )
    );
    writeFileSync(
      join(this.project, "README.md"),
      "Provider pin qualification fixture.\n"
    );
    const git = (...args: string[]) =>
      this.exec(
        "git",
        [
          "/usr/bin/git",
          "-c",
          "init.templateDir=",
          "-c",
          "core.hooksPath=/dev/null",
          "-c",
          "commit.gpgsign=false",
          "-c",
          "user.name=Qualification",
          "-c",
          "user.email=qualification@example.invalid",
          ...args,
        ],
        { cwd: this.project }
      );
    git("init", "--quiet", "--initial-branch=main");
    git("add", ".");
    git("commit", "--quiet", "-m", "fixture");
    // The runtime refuses a share that other users can write.
    this.exec("chmod-project", ["/bin/chmod", "700", this.project]);
    const server = join(fixtures, "dependency-server.ts");
    writeFileSync(server, DEPENDENCY_SERVER);
    // The listener is this run's own child; its PID is the dependency selection's authority.
    this.dependencyServer = Bun.spawn([process.execPath, server, "0"], {
      env: { PATH: SYSTEM_PATH, HOME: this.env.HOME as string },
      stdout: "pipe",
      stderr: "inherit",
    });
  }

  async startDependencyServer(): Promise<void> {
    const server = this.dependencyServer;
    if (!(server && server.stdout instanceof ReadableStream)) {
      throw new Failure("dependency listener did not start");
    }
    const reader = server.stdout.getReader();
    const { value } = await reader.read();
    reader.releaseLock();
    this.dependencyPort = Number(new TextDecoder().decode(value).trim());
    this.check(
      "host dependency listener is up",
      Number.isInteger(this.dependencyPort) && this.dependencyPort > 0
    );
    writeFileSync(
      this.env.HACK_NATIVE_DEPENDENCIES as string,
      JSON.stringify({
        version: 1,
        dependencies: [
          {
            service: "web",
            binding: "qualification",
            guest_port: 80,
            aliases: ["dependency.qualification.test"],
            host_pid: server.pid,
            host_port: this.dependencyPort,
          },
        ],
      }),
      { mode: 0o600 }
    );
  }

  /** Wait for this foreground's ready line before any provider-lock-taking observation. */
  async upForeground(
    name: string,
    command: "up" | "restart",
    previousContainer: string | null = null,
    extra: string[] = []
  ): Promise<{ seconds: number; ps: Record<string, unknown> }> {
    const label = this.label(name);
    const started = performance.now();
    const out = Bun.file(join(this.evidence, `${label}.stdout`));
    const err = Bun.file(join(this.evidence, `${label}.stderr`));
    const previous = this.foreground;
    this.foreground = Bun.spawn(
      [this.options.hack, command, ...extra, "--path", this.project],
      {
        cwd: this.project,
        env: this.env,
        stdin: "ignore",
        stdout: out,
        stderr: err,
      }
    );
    // Keep the old child reachable before any readiness observation can fail. If spawn
    // itself throws, this.foreground still holds the previous child.
    if (previous) {
      this.strays.push(previous);
    }
    const deadline = started + 900_000;
    while (performance.now() < deadline) {
      const stderrPath = join(this.evidence, `${label}.stderr`);
      const stderr = this.readStartupOutput(stderrPath);
      if (
        this.foreground.exitCode !== null ||
        this.foreground.signalCode !== null
      ) {
        // The child may write its diagnostic after the live snapshot above. Observe
        // completion, then classify the final output rather than that stale snapshot.
        await this.foreground.exited;
        const finalStderr = this.readStartupOutput(stderrPath);
        if (terminalRuntimeErrorCode(finalStderr) === "provider_busy") {
          this.record(`known_product_bug_provider_busy_${label}`, {
            operation: command,
            exit: this.foreground.exitCode,
            evidence: `${label}.stderr`,
          });
          throw new Failure(
            `${name}: KNOWN_PRODUCT_BUG provider_busy during ${command}; this does not establish a provider pin regression (see evidence ${label}.stderr)`
          );
        }
        throw new Failure(
          `${name} exited ${this.foreground.exitCode} before readiness (see evidence ${label}.stderr)`
        );
      }
      const readyRun = foregroundReadyRun(stderr);
      if (!readyRun) {
        await Bun.sleep(500);
        continue;
      }
      // This is a confirmation after the child's startup signal, never startup polling.
      const ps = this.exec(
        `${name}-ps`,
        [this.options.hack, "ps", "--path", this.project, "--json"],
        { cwd: this.project, timeout: 30, allowFailure: true }
      );
      const data = readyData(ps.stdout);
      const items =
        (data?.items as Record<string, unknown>[] | undefined) ?? [];
      const container =
        items.find((item) => item.service === "web")?.container ??
        items[0]?.container;
      if (
        ps.code === 0 &&
        data?.run === readyRun &&
        items.length > 0 &&
        container !== previousContainer
      ) {
        const seconds = round((performance.now() - started) / 1000);
        if (previous && command === "restart") {
          await this.waitForReplacedForeground(name, previous);
        }
        return { seconds, ps: data };
      }
      throw new Failure(
        `${name}: foreground signalled ready but its run was not confirmed by ps (see evidence ${label}.stderr)`
      );
    }
    throw new Failure(`${name} readiness deadline`);
  }

  /** A replaced child remains tracked until its bounded exit observation succeeds. */
  async waitForReplacedForeground(
    name: string,
    previous: ReturnType<typeof Bun.spawn>
  ): Promise<void> {
    const code = await Promise.race([
      previous.exited,
      Bun.sleep(this.exitWaitMs).then(() => null),
    ]);
    if (code === null) {
      throw new Failure(
        `${name}: the previous foreground is still running ${this.exitWaitMs / 1000} s after its replacement became ready (${this.identity(previous)}); it is kept for cleanup`
      );
    }
    const previousIndex = this.strays.indexOf(previous);
    if (previousIndex >= 0) {
      this.strays.splice(previousIndex, 1);
    }
    this.check(
      `${name}: the previous foreground exits 0`,
      code === 0,
      `exit ${code}`
    );
  }

  async down(name: string, extra: string[] = []): Promise<number> {
    const result = this.hack(
      name,
      ["down", ...extra, "--path", this.project],
      300
    );
    if (this.foreground) {
      const code = await Promise.race([
        this.foreground.exited,
        Bun.sleep(this.exitWaitMs).then(() => -1),
      ]);
      if (code === -1) {
        this.strays.push(this.foreground);
      }
      this.foreground = null;
      if (extra.length === 0) {
        this.check(
          `${name}: the foreground exits 0 after down`,
          code === 0,
          `exit ${code}`
        );
      }
    }
    return result.seconds;
  }

  /** PID, start time and command of a child of this run, for a report. */
  identity(child: ReturnType<typeof Bun.spawn>): string {
    const row = this.exec(
      "foreground-identity",
      [
        "/bin/ps",
        "-ww",
        "-o",
        "pid=,lstart=,command=",
        "-p",
        String(child.pid),
      ],
      { timeout: 30, allowFailure: true }
    ).stdout.trim();
    return row || `PID ${child.pid}, no longer listed`;
  }

  /** The children of this run that are still running after waiting up to `ms`. */
  async alive(
    children: ReturnType<typeof Bun.spawn>[],
    ms: number
  ): Promise<ReturnType<typeof Bun.spawn>[]> {
    await Promise.race([
      Promise.all(children.map((child) => child.exited)),
      Bun.sleep(ms),
    ]);
    return children.filter(
      (child) => child.exitCode === null && child.signalCode === null
    );
  }

  /** Provider processes running from a home's own provider tree. */
  providerPids(home: string): number[] {
    if (!existsSync(join(home, ".hack-local/providers"))) {
      return [];
    }
    return this.processes(home).map((row) => row.pid);
  }

  /** The prepared-base store; its verifier VMs run from work roots below `.work/`. */
  store(): string {
    return join(this.options.root, "prepared-bases");
  }

  /** Every pool home of this run. */
  homes(): string[] {
    return [this.main, this.aux, this.isolated];
  }

  /**
   * Ask every pool of this run to stop: the project first, then each home's pool. This is
   * the cleanup after a failed step and at the end, so the pool stop is forced
   * (HACK-2477): a failed `hack down` can leave a live run (a lost foreground, an unclean
   * stop), and a plain `runtime down` would then refuse and leave the VM running.
   */
  stopAll(name: string): void {
    this.hack(`down-${name}`, ["down", "--path", this.project], 300, true);
    for (const home of this.homes()) {
      if (existsSync(join(home, ".hack-local/run/smolvm/owner.json"))) {
        this.exec(
          `runtime-down-${name}`,
          [
            this.options.native,
            "--candidate-root",
            home,
            "runtime",
            "down",
            "--force",
            "--json",
          ],
          { timeout: 300, allowFailure: true }
        );
      }
    }
  }

  /**
   * After a failed step under --keep-going, before another step boots a pool: stop what this
   * run owns, then show that no provider of any of its homes and no foreground it started is
   * still running. Without that, every later step is skipped (each boots a pool, and two
   * pools must never run at once, nor may a stale one skew measurements); the evidence is
   * kept and recorded.
   */
  async settle(after: string): Promise<void> {
    if (this.foreground) {
      this.strays.push(this.foreground);
      this.foreground = null;
    }
    const key = `stopped_after_${after.replace(/\W+/g, "_")}`;
    try {
      this.stopAll("after-failed-step");
      const foregrounds = await this.alive(this.strays, this.exitWaitMs);
      const evidence = {
        foregrounds_running: foregrounds.map((child) => this.identity(child)),
        providers_running: await this.lingeringProviders(),
      };
      this.record(key, evidence);
      if (
        evidence.foregrounds_running.length > 0 ||
        evidence.providers_running.length > 0
      ) {
        this.blocked = `step ${after} left processes running after cleanup: ${JSON.stringify(evidence)}`;
      } else {
        this.strays.length = 0;
      }
    } catch (error) {
      // An absence that could not be shown is treated as presence.
      const message = error instanceof Error ? error.message : String(error);
      this.record(key, { cleanup_check_failed: message });
      this.blocked = `the cleanup check after step ${after} failed: ${message}`;
    }
  }

  /**
   * Provider processes of every home of this run, as `home:pid`, and of the prepared-base
   * store's work roots, as `prepared-bases:pid`.
   */
  runningProviders(): string[] {
    const running = this.homes().flatMap((home) =>
      this.providerPids(home).map((pid) => `${basename(home)}:${pid}`)
    );
    if (existsSync(join(this.store(), ".work"))) {
      const work = `${realpathSync(join(this.store(), ".work"))}/`;
      const listing = this.exec("ps", [
        "/bin/ps",
        "-A",
        "-ww",
        "-o",
        "pid=,ppid=,rss=,time=,command=",
      ]);
      for (const row of parseProcessRows(listing.stdout)) {
        if (row.command.startsWith(work)) {
          running.push(`prepared-bases:${row.pid}`);
        }
      }
    }
    return running;
  }

  /**
   * Provider processes still running after up to `exitWaitMs`: `runtime down` waits only for
   * the receipt's VM process, and a helper of the same tree may take a moment longer.
   */
  async lingeringProviders(): Promise<string[]> {
    const deadline = performance.now() + this.exitWaitMs;
    let running = this.runningProviders();
    while (running.length > 0 && performance.now() < deadline) {
      await Bun.sleep(500);
      running = this.runningProviders();
    }
    return running;
  }

  /** The current foreground; a method so flow narrowing does not pin an earlier value. */
  running(): ReturnType<typeof Bun.spawn> | null {
    return this.foreground;
  }

  /**
   * `hack down` stops the project but leaves the pool's VM running. Stop the main pool too,
   * so the second home's pool never boots beside it.
   */
  stopMainPool(before: string): void {
    this.runtime(
      this.main,
      `runtime-down-before-${before}`,
      ["runtime", "down", "--json"],
      300
    );
    const stopped = this.status(this.main).process_alive !== true;
    if (!stopped) {
      throw new Failure(
        "The main pool is still running; refusing auxiliary pool boot."
      );
    }
    this.check(
      `the main pool is stopped before the ${before} pool boots`,
      true
    );
  }

  /** The main pool's provider process as `pid@start`, from its receipt, or null. */
  providerIdentity(): string | null {
    try {
      const process = this.owner(this.main).process as
        | Record<string, unknown>
        | undefined;
      return process?.pid && process.start_micros
        ? `${String(process.pid)}@${String(process.start_micros)}`
        : null;
    } catch {
      return null;
    }
  }

  observedReady(label = "ps-after-recover"): boolean {
    const ps = this.exec(
      label,
      [this.options.hack, "ps", "--path", this.project, "--json"],
      { cwd: this.project, timeout: 30, allowFailure: true }
    );
    return readyData(ps.stdout) !== null;
  }

  inContainer(
    name: string,
    service: string,
    script: string,
    timeout = 120
  ): string {
    return this.hack(
      name,
      ["exec", "--path", this.project, service, "--", "/bin/sh", "-c", script],
      timeout
    ).stdout;
  }

  diskIdentity(): Record<string, { size: number; ino: number; dev: number }> {
    const directory = this.dataDirectory(this.main);
    const identity: Record<string, { size: number; ino: number; dev: number }> =
      {};
    for (const name of ["storage.raw", "overlay.raw"]) {
      const stat = statSync(join(directory, name));
      identity[name] = { size: stat.size, ino: stat.ino, dev: stat.dev };
    }
    return identity;
  }

  // 3. First start: template expansion and digests.
  async firstStart(): Promise<Record<string, unknown>> {
    this.step = "3 templates";
    const { seconds, ps } = await this.upForeground("up-cold", "up");
    this.measure("cold_up_to_ready_seconds", seconds);
    const templates = join(this.main, PROVIDER_HOME, ".smolvm");
    const digests: Record<string, string> = {};
    for (const [name, length] of Object.entries(TEMPLATE_LENGTHS)) {
      const path = join(templates, name);
      this.check(
        `${name} expanded in the provider home`,
        existsSync(path) && lstatSync(path).isFile()
      );
      const digest = contentDigest(path);
      digests[name] = digest.sha256;
      this.check(
        `${name} has its logical length`,
        digest.length === length,
        String(digest.length)
      );
    }
    this.measure("expanded_template_digests", digests);
    const source = join(
      import.meta.dir,
      "../packages/runtime-core/src/provider/disk_template.rs"
    );
    const pins = existsSync(source)
      ? sourceTemplatePins(readFileSync(source, "utf8"))
      : null;
    // The templates come from the upstream archive; Hack's build carries them unchanged.
    const smolvm = this.pins.smolvm as Record<string, unknown>;
    const upstream = smolvm.upstream as Record<string, string> | undefined;
    const archive = upstream?.archive_sha256 ?? String(smolvm.archive_sha256);
    if (pins && pins.archive === archive) {
      for (const [name, expected] of Object.entries(pins.templates)) {
        this.check(
          `${name} digest equals the repository pin`,
          digests[name] === expected,
          `got ${digests[name]}, pinned ${expected}`
        );
      }
    } else {
      this.note(
        "INFO template digests not compared: this checkout pins another archive; record the values above"
      );
    }
    const directory = this.dataDirectory(this.main);
    for (const marker of ["storage.formatted", "overlay.formatted"]) {
      this.check(
        `${marker} recorded by the first start`,
        existsSync(join(directory, marker))
      );
    }
    return ps;
  }

  // 4. Exact-size disk identity with trim off.
  async diskChecks(): Promise<
    Record<string, { size: number; ino: number; dev: number }>
  > {
    this.step = "4 disk identity";
    this.probeDevelopmentBudget("running");
    const identity = this.diskIdentity();
    const expected = PROFILE_DISKS.development;
    this.check(
      "storage.raw has exactly the profile size",
      identity["storage.raw"]?.size === expected.storage,
      JSON.stringify(identity)
    );
    this.check(
      "overlay.raw has exactly the profile size",
      identity["overlay.raw"]?.size === expected.overlay,
      JSON.stringify(identity)
    );
    const owner = this.owner(this.main);
    const pid = Number(
      (owner.process as Record<string, unknown> | undefined)?.pid
    );
    const environment = this.exec(
      "provider-environment",
      ["/bin/ps", "eww", "-o", "command=", "-p", String(pid)],
      { allowFailure: true }
    ).stdout;
    if (environment.includes("SMOLVM_")) {
      this.check(
        "provider runs with SMOLVM_DISK_TRIM=0",
        /\bSMOLVM_DISK_TRIM=0\b/.test(environment)
      );
      this.measure(
        "provider_idle_reclaim_minutes",
        /\bSMOLVM_IDLE_RECLAIM=(\d+)/.exec(environment)?.[1] ?? null
      );
    } else {
      this.note(
        "INFO provider environment not readable through ps; trim is checked by disk size after the guest trim interval"
      );
    }
    this.inContainer(
      "fill-and-delete",
      "db",
      "dd if=/dev/zero of=/var/lib/postgresql/data/qualification.fill bs=1M count=512 2>/dev/null && sync && rm /var/lib/postgresql/data/qualification.fill && sync",
      300
    );
    // The guest trim thread polls every 30 s and acts after 256 MiB of freed space; wait past
    // three polls so an enabled trim would have shortened the disk before the comparison.
    await Bun.sleep(100_000);
    const after = this.diskIdentity();
    this.check(
      "disk identity and size survive a 512 MiB write, delete and the trim interval",
      JSON.stringify(after) === JSON.stringify(identity),
      JSON.stringify(after)
    );
    return identity;
  }

  async dbReady(): Promise<void> {
    for (let attempt = 0; attempt < 90; attempt++) {
      const result = this.exec(
        "pg-isready",
        [
          this.options.hack,
          "exec",
          "--path",
          this.project,
          "db",
          "--",
          "pg_isready",
          "-U",
          "postgres",
        ],
        { cwd: this.project, allowFailure: true, timeout: 30 }
      );
      if (result.code === 0) {
        return;
      }
      await Bun.sleep(1000);
    }
    throw new Failure("database did not become ready");
  }

  psql(name: string, sql: string): string {
    return this.inContainer(
      name,
      "db",
      `PGPASSWORD=qualification psql -X -v ON_ERROR_STOP=1 -h db -U postgres -tAc "${sql}"`
    ).trim();
  }

  // 7. --mount-socket: the framed dependency relay, both directions.
  relay(name: string): void {
    const blob = this.inContainer(
      `${name}-get`,
      "web",
      "wget -qO- http://dependency.qualification.test/blob | sha256sum"
    )
      .trim()
      .split(/\s+/)[0];
    this.check(
      `${name}: 64 KiB host-to-guest over the dependency socket`,
      blob === BLOB_SHA256,
      blob
    );
    const echo = this.inContainer(
      `${name}-post`,
      "web",
      "head -c 65536 /dev/urandom | tr '\\000' '\\001' > /tmp/q && sha256sum /tmp/q | cut -d ' ' -f 1 && wget -qO- --post-file=/tmp/q http://dependency.qualification.test/echo"
    )
      .trim()
      .split(/\s+/);
    this.check(
      `${name}: 64 KiB guest-to-host over the dependency socket`,
      echo.length === 3 && echo[0] === echo[1] && echo[2] === "65536",
      echo.join(" ")
    );
  }

  relayCycles(): void {
    const result = this.inContainer("relay-cycles", "web", RELAY_CYCLES_SCRIPT);
    this.check(
      "relay: 256 successive connections return the complete payload",
      result.trim() === "256",
      result.trim()
    );
  }

  async run(): Promise<number> {
    mkdirSync(this.evidence, { mode: 0o700 });
    for (const directory of ["user-home", "cli-home", "tmp"]) {
      mkdirSync(join(this.options.root, directory), { mode: 0o700 });
    }
    writeFileSync(
      join(this.evidence, "preflight.json"),
      JSON.stringify(
        { options: this.options, env: this.env, host: hostFacts() },
        null,
        2
      )
    );
    const marker = `marker-${crypto.randomUUID()}`;
    let first: Record<string, unknown> = {};
    let identity: Record<string, { size: number; ino: number; dev: number }> =
      {};
    // Steps 1-3 set up everything later steps use: a failure there ends the run even with
    // --keep-going. Every later step runs whatever happened before it under --keep-going.
    const steps: [string, boolean, () => Promise<void> | void][] = [
      ["1 archive", true, () => this.archive()],
      ["2 prepare", true, () => this.prepare()],
      ["2a prepared base", false, () => this.preparedBase()],
      ["2b pool without internet", false, () => this.isolatedBoot()],
      [
        "3 templates",
        true,
        async () => {
          this.writeProject();
          await this.startDependencyServer();
          first = await this.firstStart();
          await this.dbReady();
          this.psql(
            "db-write",
            `CREATE TABLE qualification(v text); INSERT INTO qualification VALUES ('${marker}')`
          );
        },
      ],
      [
        "4 disk identity",
        false,
        async () => {
          identity = await this.diskChecks();
        },
      ],
      ["5 lifecycle", false, () => this.lifecycle(first, marker)],
      [
        "6 network modes",
        false,
        async () => {
          // The second home boots only while the project pool is stopped, so host memory
          // admission never has to fit both pools.
          await this.ensureDown("down-before-network");
          this.stopMainPool("network");
          this.probeDevelopmentBudget("stopped");
          this.networkModes();
        },
      ],
      [
        "7 mount-socket",
        false,
        async () => {
          const ready = await this.upForeground("up-relay", "up");
          this.relay("relay");
          this.relayCycles();
          await this.upForeground(
            "restart-relay",
            "restart",
            readyContainer(ready.ps)
          );
          this.relay("relay-after-restart");
        },
      ],
      [
        "8 rosetta",
        false,
        async () => {
          await this.ensureDown("down-before-rosetta");
          this.stopMainPool("rosetta");
          this.rosetta();
        },
      ],
      ["9 web+db", false, () => this.webAndDatabase(marker, identity)],
      [
        "10 measurements",
        false,
        async () => {
          await this.idle();
          this.check(
            "disk identity is unchanged after the idle period",
            JSON.stringify(this.diskIdentity()) === JSON.stringify(identity)
          );
          this.measure(
            "final_down_seconds",
            round(await this.down("down-final"))
          );
          await this.warm();
        },
      ],
      [
        "10a multi-service reconciliation",
        false,
        () => this.reconcileServices(marker),
      ],
      ["11 crash durability", false, () => this.uncleanStop(marker)],
    ];
    // --warm-only: steps 1-3 and the warm `up -d` runs, for a quick before/after comparison.
    const selected: typeof steps = this.options.warmOnly
      ? [
          ...steps.slice(0, 2),
          ...steps.filter(([name]) => name === "3 templates"),
          [
            "10 warm up -d",
            false,
            async () => {
              await this.ensureDown("down-before-warm");
              await this.warm();
            },
          ],
        ]
      : steps;
    const failed = await this.runSteps(selected);
    if (failed !== null) {
      return failed;
    }
    this.step = "cleanup";
    this.stopAll("cleanup");
    const children = this.foreground
      ? [...this.strays, this.foreground]
      : [...this.strays];
    // Only this run's own children, after every pool was asked to stop.
    const lingering = await this.alive(children, this.exitWaitMs);
    if (lingering.length > 0) {
      this.record(
        "foregrounds_terminated_at_cleanup",
        lingering.map((child) => this.identity(child))
      );
      for (const child of lingering) {
        child.kill("SIGTERM");
      }
    }
    // Pools asked to stop must be gone: one still running fails the run and is listed.
    let left: string[];
    try {
      left = await this.lingeringProviders();
    } catch (error) {
      left = [
        `not shown: ${error instanceof Error ? error.message : String(error)}`,
      ];
    }
    this.record("providers_running_at_exit", left);
    if (left.length > 0) {
      this.failed.push(
        `cleanup: provider processes still running after runtime down: ${left.join(", ")}`
      );
    }
    this.dependencyServer?.kill("SIGTERM");
    writeFileSync(
      join(this.evidence, "qualification.json"),
      JSON.stringify(
        {
          passed: this.passed,
          failed: this.failed,
          recorded: this.recorded,
          // With --caddy every step runs with the HTTPS frontend, so timings from runs
          // with and without it are not comparable.
          https: this.options.caddy !== null,
          measurements: this.measurements,
        },
        null,
        2
      )
    );
    if (this.failed.length > 0) {
      for (const line of this.failed) {
        console.log(`FAIL ${line}`);
      }
      console.log(
        `${this.failed.length} check(s) failed${this.options.keepGoing ? " (--keep-going)" : ""}; evidence in ${this.evidence}.`
      );
      return 1;
    }
    this.note(
      "PASS all checks; every pool was asked to stop. See qualification.json for the checks and recovery observations. Remove the root yourself once the evidence is copied."
    );
    return 0;
  }

  /**
   * Run the steps in order. Returns the exit code when a failure ends the run, or null when
   * every step ran or was recorded as failed or skipped under --keep-going.
   */
  async runSteps(
    steps: [string, boolean, () => Promise<void> | void][]
  ): Promise<number | null> {
    for (const [name, required, step] of steps) {
      this.step = name;
      this.stepRequired = required;
      if (this.blocked) {
        this.failed.push(`${name}: skipped: ${this.blocked}`);
        this.note(`SKIP ${name}: ${this.blocked}`);
        continue;
      }
      const failuresBefore = this.failed.length;
      try {
        await step();
      } catch (error) {
        const message = error instanceof Error ? error.message : String(error);
        if (!this.options.keepGoing || required) {
          return this.fail(message);
        }
        this.failed.push(`${name}: ${message}`);
        this.note(`FAIL ${name}: ${message} (continuing: --keep-going)`);
      }
      if (this.failed.length > failuresBefore) {
        await this.settle(name);
      }
    }
    return null;
  }

  fail(message: string): number {
    writeFileSync(
      join(this.evidence, "failure.json"),
      JSON.stringify(
        {
          step: this.step,
          failure: message,
          failed: this.failed,
          passed: this.passed,
          recorded: this.recorded,
          measurements: this.measurements,
        },
        null,
        2
      )
    );
    console.log(`FAIL ${this.step}: ${message}`);
    console.log(
      `Nothing was stopped or removed. Stop the pools with: ${this.options.native} --candidate-root <home> runtime down --force --json for ${this.main}, ${this.aux} and ${this.isolated}; the dependency listener is PID ${this.dependencyServer?.pid ?? "none"}; foregrounds of this run: ${[...this.strays, ...(this.foreground ? [this.foreground] : [])].map((child) => child.pid).join(", ") || "none"}.`
    );
    return 1;
  }

  /** Record an observed behaviour that is reported, not asserted. */
  record(name: string, value: unknown): void {
    this.recorded[name] = value;
    this.note(`RECORD ${this.step}: ${name} = ${JSON.stringify(value)}`);
  }

  /** `hack down` for the project when a run may be up; a project already down is fine. */
  async ensureDown(name: string): Promise<void> {
    if (this.running() || this.observedReady()) {
      await this.down(name);
    }
  }

  // 5. Restart, down and up, then a lost foreground: what the release does is recorded.
  async lifecycle(
    first: Record<string, unknown>,
    marker: string
  ): Promise<void> {
    let ready = await this.upForeground(
      "restart",
      "restart",
      readyContainer(first)
    );
    this.measure("restart_to_ready_seconds", ready.seconds);
    this.measure("down_seconds", round(await this.down("down")));
    ready = await this.upForeground("up-warm", "up");
    this.measure("warm_up_to_ready_seconds", ready.seconds);
    await this.dbReady();
    this.check(
      "the database row survives down and up",
      this.psql("db-read-warm", "SELECT v FROM qualification") === marker
    );

    // A lost foreground: this run's own child, killed. The release's answer to
    // `down --recover` is recorded; if it refuses, its documented recovery (plain `down`,
    // then `restart --recover-frontend`, then `down`) is followed and recorded too.
    const lost = this.running();
    lost?.kill("SIGKILL");
    await lost?.exited;
    this.foreground = null;
    const recovered = this.hack(
      "down-recover",
      ["down", "--recover", "--path", this.project],
      300,
      true
    );
    this.record("down_recover_after_lost_foreground_exit", recovered.code);
    if (recovered.code !== 0) {
      const plain = this.hack(
        "down-after-lost-foreground",
        ["down", "--path", this.project],
        300,
        true
      );
      this.record("plain_down_after_lost_foreground_exit", plain.code);
      const attempt = /--expect-finalization-attempt ([0-9a-f]+)/.exec(
        plain.stderr + plain.stdout
      )?.[1];
      this.record("recover_frontend_attempt_offered", attempt !== undefined);
      if (attempt) {
        const resumed = await this.upForeground(
          "restart-recover-frontend",
          "restart",
          null,
          ["--recover-frontend", "--expect-finalization-attempt", attempt]
        );
        this.record("recover_frontend_to_ready_seconds", resumed.seconds);
        await this.down("down-after-frontend-recovery");
      }
    }
    this.check(
      "the run whose foreground was lost is retired (down --recover or the documented recovery)",
      !this.observedReady()
    );
    await this.upForeground("up-after-recover", "up");
  }

  // 9. The web and database project after every earlier step.
  async webAndDatabase(
    marker: string,
    identity: Record<string, { size: number; ino: number; dev: number }>
  ): Promise<void> {
    await this.upForeground("up-web-db", "up");
    await this.dbReady();
    this.check(
      "the database row survives every restart and recovery",
      this.psql("db-read-final", "SELECT v FROM qualification") === marker
    );
    this.check(
      "web serves its index",
      this.inContainer(
        "web-index",
        "web",
        "wget -qO- http://127.0.0.1:8080/index.txt"
      ).trim() === "ready"
    );
    if (this.options.caddy && this.options.httpsPort) {
      this.httpsRoute();
    }
    this.check(
      "web reaches db by service name",
      this.inContainer(
        "web-to-db",
        "web",
        "nc -w 3 db 5432 </dev/null >/dev/null 2>&1; echo $?"
      ).trim() === "0"
    );
    const record = this.machineRecord(this.main);
    this.check(
      "the project pool record keeps every newer capability inert",
      activeFields(record, INERT_RECORD_FIELDS).length === 0,
      activeFields(record, INERT_RECORD_FIELDS).join(",")
    );
    this.check(
      "disk identity is unchanged at the end",
      JSON.stringify(this.diskIdentity()) === JSON.stringify(identity)
    );
  }

  async reconcileServices(marker: string): Promise<void> {
    await this.ensureDown("down-before-topology");
    const composePath = join(this.project, ".hack/docker-compose.yml");
    const original = readFileSync(composePath, "utf8");
    const initial = await this.upForeground("up-before-add-worker", "up");
    const run = initial.ps.run;
    if (typeof run !== "string") {
      throw new Failure("multi-service baseline did not report a run ID");
    }
    const volume = await this.stopTopology(run, "before-add-worker", [
      "web",
      "db",
    ]);
    writeFileSync(
      composePath,
      compose(
        this.options.webImage,
        this.options.dbImage,
        "dependency.qualification.test",
        this.options.caddy ? HTTPS_ROUTE_HOST : null,
        "web-db-worker"
      )
    );
    const added = await this.upForeground(
      "up-with-worker",
      "up",
      readyContainer(initial.ps)
    );
    this.check("adding a service retains the run ID", added.ps.run === run);
    this.check(
      "the added worker reaches web by service name",
      this.inContainer(
        "worker-to-web",
        "worker",
        "wget -qO- http://web:8080/index.txt"
      ).trim() === "ready"
    );
    const addedVolume = await this.stopTopology(run, "with-worker", [
      "web",
      "db",
      "worker",
    ]);
    this.check(
      "adding a service retains the database volume",
      addedVolume === volume
    );
    writeFileSync(composePath, original);
    const removed = await this.upForeground(
      "up-after-remove-worker",
      "up",
      readyContainer(added.ps)
    );
    this.check("removing a service retains the run ID", removed.ps.run === run);
    await this.dbReady();
    this.check(
      "SQL data survives adding and removing a service",
      this.psql("db-read-after-topology", "SELECT v FROM qualification") ===
        marker
    );
    const removedVolume = await this.stopTopology(run, "after-remove-worker", [
      "web",
      "db",
    ]);
    this.check(
      "removing a service retains the database volume",
      removedVolume === volume
    );
  }

  async stopTopology(
    run: string,
    phase: string,
    services: string[]
  ): Promise<string> {
    await this.down(`down-${phase}`);
    const snapshot = this.runtime(
      this.main,
      `inspect-stopped-${phase}`,
      ["graph", "inspect", "--run-id", run, "--json"],
      60
    );
    const volume = stoppedFixtureVolume(snapshot, run, services);
    if (!volume) {
      throw new Failure(
        `${phase}: graph inspection did not confirm absent compute and retained data`
      );
    }
    this.check(`${phase}: stopped topology and retained data confirmed`, true);
    return volume;
  }

  /** Fetch the fixture's route over native HTTPS, trusting only this home's Caddy root. */
  httpsRoute(): void {
    const ca = nativeCaRoot(this.main);
    this.check("the native HTTPS frontend created its CA", existsSync(ca), ca);
    const fetched = this.exec(
      "https-route",
      httpsRouteRequest(ca, HTTPS_ROUTE_HOST, this.options.httpsPort as number),
      { allowFailure: true }
    );
    this.check(
      "web answers its route over native HTTPS with the home's CA",
      fetched.code === 0 && fetched.stdout.trim() === "ready",
      `exit ${fetched.code}: ${(fetched.stderr || fetched.stdout).trim().slice(-300)}`
    );
  }

  // 11. Test an acknowledged database commit without a checkpoint or a clean stop.
  async uncleanStop(originalMarker: string): Promise<void> {
    await this.upForeground("up-before-unclean", "up");
    await this.dbReady();
    const identity = this.diskIdentity();
    const boot = this.owner(this.main).guest_boot_id;
    if (typeof boot !== "string" || !boot) {
      throw new Failure("the running pool has no guest boot ID");
    }
    const marker = `crash-${crypto.randomUUID()}`;
    const inserted = this.psql(
      "db-commit-before-unclean",
      `INSERT INTO qualification SELECT '${marker}'
       WHERE current_setting('fsync') = 'on'
         AND current_setting('synchronous_commit') = 'on'
         AND (current_setting('data_directory') = '/var/lib/postgresql/data'
           OR current_setting('data_directory') LIKE '/var/lib/postgresql/data/%')`
    );
    if (inserted !== "INSERT 0 1") {
      throw new Failure(
        "PostgreSQL did not acknowledge one synchronous commit on db-data"
      );
    }

    await this.killProvider(boot);
    await this.recoverAfterCrash();

    const recovered = this.owner(this.main).guest_boot_id;
    this.check(
      "the project restarted on a new guest boot",
      typeof recovered === "string" &&
        recovered.length > 0 &&
        recovered !== boot
    );
    const retained =
      JSON.stringify(this.diskIdentity()) === JSON.stringify(identity);
    this.record("disk_identity_unchanged_after_unclean_stop", retained);
    this.check("the recovered pool retained its machine disks", retained);
    await this.dbReady();
    const rows = this.psql(
      "db-read-after-unclean",
      "SELECT v FROM qualification"
    ).split("\n");
    this.check(
      "the database retained both the original row and the commit acknowledged before SIGKILL",
      rows.length === 2 &&
        rows.includes(marker) &&
        rows.includes(originalMarker),
      rows.join(", ")
    );
  }

  async killProvider(boot: string): Promise<void> {
    const providers = realpathSync(join(this.main, ".hack-local/providers"));
    const owner = this.owner(this.main);
    if (owner.guest_boot_id !== boot) {
      throw new Failure("the provider boot changed before the crash test");
    }
    const recorded = owner.process as Record<string, unknown> | undefined;
    const pid = Number(recorded?.pid);
    const executable = String(recorded?.executable ?? "");
    const listed = this.processes(this.main).find((row) => row.pid === pid);
    const owned =
      Number.isInteger(pid) &&
      pid > 1 &&
      executable.startsWith(`${providers}/smolvm-`) &&
      listed !== undefined;
    this.check(
      "the receipt's provider runs from this home's provider tree",
      owned,
      `${pid} ${executable}`
    );
    // Immediately before the signal: the live process still has the receipt's user and
    // start time, so a reused PID is never signalled.
    // `lstart` is local time without a zone: print it in UTC and parse it as UTC.
    const live = this.exec("provider-identity", [
      "/usr/bin/env",
      "TZ=UTC",
      "/bin/ps",
      "-o",
      "uid=,lstart=",
      "-p",
      String(pid),
    ]).stdout.trim();
    const [uid, ...started] = live.split(/\s+/);
    const startedMs = Date.parse(`${started.join(" ")} GMT`);
    const recordedMs = Number(recorded?.start_micros) / 1000;
    const same =
      Number(uid) === Number(recorded?.uid) &&
      Number.isFinite(startedMs) &&
      Math.abs(startedMs - recordedMs) < 2000;
    this.check(
      "the live provider matches the receipt's user and start time",
      same,
      `${live} vs uid ${String(recorded?.uid)} start ${recordedMs}`
    );
    // Never signal a process that did not verify, even when --keep-going continues.
    if (!(owned && same)) {
      throw new Failure(
        "provider identity did not verify; nothing was signalled"
      );
    }
    process.kill(pid, "SIGKILL");
    for (
      let attempt = 0;
      attempt < 120 && this.processes(this.main).some((row) => row.pid === pid);
      attempt++
    ) {
      await Bun.sleep(500);
    }
    if (this.processes(this.main).some((row) => row.pid === pid)) {
      throw new Failure("the signalled provider is still present");
    }
  }

  async recoverAfterCrash(): Promise<void> {
    // The foreground is not signalled: whether it notices the lost provider is recorded.
    const code = await Promise.race([
      this.running()?.exited,
      Bun.sleep(120_000).then(() => "still running after 120 s"),
    ]);
    this.record("foreground_after_unclean_stop", String(code));
    const after = this.running();
    if (after && after.exitCode === null && after.signalCode === null) {
      this.strays.push(after);
    }
    this.foreground = null;
    const recover = this.exec(
      "runtime-recover",
      [
        this.options.native,
        "--candidate-root",
        this.main,
        "runtime",
        "recover",
        "--json",
      ],
      { timeout: 300, allowFailure: true }
    );
    this.record("runtime_recover_exit", recover.code);
    if (recover.code !== 0) {
      throw new Failure(`runtime recover exited ${recover.code}`);
    }
    this.record("runtime_status_after_recover", this.status(this.main).phase);
    const retired = this.hack(
      "down-recover-after-unclean",
      ["down", "--recover", "--path", this.project],
      300,
      true
    );
    this.record("down_recover_after_unclean_stop_exit", retired.code);
    if (retired.code !== 0) {
      throw new Failure(`down --recover exited ${retired.code}`);
    }
    const up = this.hack(
      "up-d-after-unclean",
      ["up", "-d", "--path", this.project],
      900,
      true
    );
    this.record("up_d_after_unclean_stop_exit", up.code);
    if (up.code !== 0) {
      throw new Failure(`up -d exited ${up.code}`);
    }
  }

  networkModes(): void {
    const [first, second] = this.options.approvedHosts;
    const mainRecord = this.machineRecord(this.main);
    // Recorded, not asserted: the frontend chooses the project pool's network.
    this.record("project_pool_network", {
      network: mainRecord.network,
      network_backend: mainRecord.network_backend ?? null,
      allowed_cidrs: mainRecord.allowed_cidrs ?? null,
      dns_filter_hosts: mainRecord.dns_filter_hosts ?? null,
    });
    this.runtime(
      this.aux,
      "aux-up-approved",
      [
        "runtime",
        "up",
        "--profile",
        this.options.profile,
        "--allow-host",
        first,
        "--json",
      ],
      600
    );
    let record = this.machineRecord(this.aux);
    const cidrs = record.allowed_cidrs as unknown[] | null;
    this.check(
      "approved-hosts record",
      record.network_backend === "virtio-net" &&
        JSON.stringify(record.dns_filter_hosts) === JSON.stringify([first]) &&
        Array.isArray(cidrs) &&
        cidrs.length > 0,
      JSON.stringify({ hosts: record.dns_filter_hosts, cidrs })
    );
    const running = this.runningConfig(this.aux);
    const resources = running.resources as Record<string, unknown>;
    this.check(
      "approved-hosts running configuration",
      resources.network === true &&
        resources.network_backend === "virtio-net" &&
        activeFields(resources, INERT_RUNNING_RESOURCES).length === 0,
      JSON.stringify(resources)
    );
    this.runtime(this.aux, "aux-down-approved", ["runtime", "down", "--json"]);
    this.runtime(this.aux, "aux-extend", [
      "runtime",
      "network",
      "extend",
      "--allow-host",
      second,
      "--json",
    ]);
    record = this.machineRecord(this.aux);
    this.check(
      "extended approved-hosts record",
      JSON.stringify(record.dns_filter_hosts) ===
        JSON.stringify([first, second].sort()),
      JSON.stringify(record.dns_filter_hosts)
    );
    this.runtime(this.aux, "aux-internet", [
      "runtime",
      "network",
      "internet",
      "--json",
    ]);
    record = this.machineRecord(this.aux);
    this.check(
      "internet record",
      record.network === true &&
        record.network_backend === "virtio-net" &&
        record.allowed_cidrs == null &&
        record.dns_filter_hosts == null,
      JSON.stringify({
        network: record.network,
        cidrs: record.allowed_cidrs,
        hosts: record.dns_filter_hosts,
      })
    );
    this.runtime(
      this.aux,
      "aux-up-internet",
      [
        "runtime",
        "up",
        "--profile",
        this.options.profile,
        "--internet",
        "--json",
      ],
      600
    );
    const status = this.status(this.aux);
    this.check(
      "internet pool boots and reports its intent",
      status.process_alive === true &&
        JSON.stringify(status.network).includes("internet"),
      JSON.stringify(status.network)
    );
    this.check(
      "every record keeps newer capabilities inert",
      activeFields(this.machineRecord(this.aux), INERT_RECORD_FIELDS).length ===
        0
    );
    this.runtime(this.aux, "aux-down-internet", ["runtime", "down", "--json"]);
  }

  rosetta(): void {
    this.runtime(
      this.aux,
      "aux-up-rosetta",
      [
        "runtime",
        "up",
        "--profile",
        this.options.profile,
        "--internet",
        "--amd64-emulation",
        "--json",
      ],
      600
    );
    const record = this.machineRecord(this.aux);
    this.check(
      "the stored record enables Rosetta",
      record.rosetta === true,
      String(record.rosetta)
    );
    const resources = this.runningConfig(this.aux).resources as Record<
      string,
      unknown
    >;
    this.check(
      "the running configuration enables Rosetta",
      resources.rosetta === true
    );
    if (this.options.amd64Image) {
      const ensured = this.runtime(
        this.aux,
        "aux-ensure-amd64",
        [
          "runtime",
          "ensure-image",
          "--reference",
          this.options.amd64Image,
          "--emulation",
          "amd64",
          "--json",
        ],
        600
      );
      this.check(
        "an amd64 image is admitted under translation",
        JSON.stringify(ensured).includes("amd64"),
        JSON.stringify(ensured).slice(0, 300)
      );
    }
    this.runtime(this.aux, "aux-down-rosetta", ["runtime", "down", "--json"]);
  }

  /**
   * Footprint and CPU of this home's provider processes. `footprint_mib` and
   * `resident_mib` are the kernel's figures for the root provider process (`runtime
   * status`, the value admission charges); `tree_footprint_mib` sums the kernel footprint
   * over the provider's whole process tree; `footprint_tool_mib` sums what `footprint` or
   * `top` report per provider process, for comparison. Sampling is best-effort: a failed
   * status (for example a provider helper starting between its two tree inventories)
   * records `null` and its error code instead of failing a long idle measurement.
   */
  sample(label: string): Record<string, unknown> {
    const result = this.exec(
      `status-${label}`,
      [
        this.options.native,
        "--candidate-root",
        this.main,
        "runtime",
        "status",
        "--json",
      ],
      { allowFailure: true }
    );
    let status: Record<string, unknown> = {};
    let statusError: string | null = null;
    let parsedObject = false;
    try {
      const parsed: unknown = JSON.parse(result.stdout);
      if (
        typeof parsed === "object" &&
        parsed !== null &&
        !Array.isArray(parsed)
      ) {
        status = parsed as Record<string, unknown>;
        parsedObject = true;
      }
    } catch {
      // An unreadable status is recorded just below.
    }
    if (result.code !== 0) {
      statusError = executorErrorCode(result.stderr) ?? `exit ${result.code}`;
      status = {};
    } else if (!parsedObject) {
      statusError = "invalid_status_json";
    }
    const kernel = kernelProviderMemory(status);
    const rows = this.processes(this.main);
    let footprint = 0;
    let measured = true;
    for (const row of rows) {
      // `footprint` needs the task port, which a hardened provider may refuse to a same-user
      // caller; `top` reads the same physical footprint (MEM) through libproc.
      const output = this.exec(
        `footprint-${label}`,
        ["/usr/bin/footprint", String(row.pid)],
        { allowFailure: true }
      );
      let bytes = parseFootprint(output.stdout + output.stderr);
      if (bytes === null) {
        const top = this.exec(
          `top-${label}`,
          [
            "/usr/bin/top",
            "-l",
            "1",
            "-pid",
            String(row.pid),
            "-stats",
            "pid,mem",
          ],
          { allowFailure: true }
        );
        bytes = parseTopMemory(top.stdout, row.pid);
      }
      if (bytes === null) {
        measured = false;
      } else {
        footprint += bytes;
      }
    }
    return {
      processes: rows.map((row) => ({
        pid: row.pid,
        rss_kib: row.rssKib,
        command: row.command.split(" ").slice(0, 2).join(" "),
      })),
      footprint_mib: kernel ? round(kernel.footprint / 1024 / 1024) : null,
      resident_mib: kernel ? round(kernel.resident / 1024 / 1024) : null,
      tree_footprint_mib:
        kernel?.treeFootprint == null
          ? null
          : round(kernel.treeFootprint / 1024 / 1024),
      status_error: statusError,
      footprint_tool_mib: measured ? round(footprint / 1024 / 1024) : null,
      rss_mib: round(rows.reduce((sum, row) => sum + row.rssKib, 0) / 1024),
      cpu_seconds: rows.reduce((sum, row) => sum + row.cpuSeconds, 0),
    };
  }

  /**
   * Warm `up -d` on the running pool, `warmRuns` times: total time and phases from this
   * home's executor processes sampled every 50 ms, then `down`. Prints each run and medians.
   */
  async warm(): Promise<void> {
    const runs: WarmPhases[] = [];
    for (let run = 1; run <= this.options.warmRuns; run++) {
      const label = this.label(`warm-up-d-${run}`);
      const providerBefore = this.providerIdentity();
      const started = performance.now();
      const child = Bun.spawn(
        [this.options.hack, "up", "-d", "--path", this.project],
        {
          cwd: this.project,
          env: this.env,
          stdin: "ignore",
          stdout: Bun.file(join(this.evidence, `${label}.stdout`)),
          stderr: Bun.file(join(this.evidence, `${label}.stderr`)),
        }
      );
      const samples: PhaseSample[] = [];
      const deadline = started + 600_000;
      while (child.exitCode === null && performance.now() < deadline) {
        const at = (performance.now() - started) / 1000;
        const listing = Bun.spawn(["/bin/ps", "-A", "-ww", "-o", "command="], {
          stdout: "pipe",
          stderr: "ignore",
        });
        const text = await new Response(listing.stdout).text();
        samples.push({
          at,
          commands: text
            .split("\n")
            .filter((command) =>
              isExecutor(command, this.options.native, this.main)
            ),
        });
        await Bun.sleep(50);
      }
      if (child.exitCode === null) {
        // This run's own child; the pool is left for the failure report.
        child.kill("SIGTERM");
        await Promise.race([child.exited, Bun.sleep(10_000)]);
        if (child.exitCode === null) {
          child.kill("SIGKILL");
        }
      }
      const code = await child.exited;
      const total = (performance.now() - started) / 1000;
      const phases = warmPhases(samples, total);
      // The evidence first, so a failed check below still leaves it.
      writeFileSync(
        join(this.evidence, `${label}.phases.json`),
        JSON.stringify({ phases, samples }, null, 2)
      );
      // A phase shorter than one sample period is not seen; its time is unknown, not a
      // failure. That the warm start happened is shown independently: the command exits 0,
      // the project is observed ready, and the pool kept the same provider process.
      this.check(
        `warm up -d run ${run} exits 0`,
        code === 0,
        `exit ${code} (see ${label}.stderr)`
      );
      this.check(
        `warm up -d run ${run}: the project is observed ready`,
        this.observedReady(`warm-ready-${run}`)
      );
      const providerAfter = this.providerIdentity();
      this.check(
        `warm up -d run ${run}: the pool kept its provider process (no cold boot)`,
        providerBefore !== null && providerAfter === providerBefore,
        `${providerBefore} -> ${providerAfter}`
      );
      for (const key of ["retained_preflight_s", "runtime_up_s"] as const) {
        if (phases[key] === null) {
          this.note(
            `INFO warm up -d run ${run}: ${key} not sampled (shorter than one ${phases.sample_period_s ?? "?"} s period, or not run); recorded as unknown`
          );
        }
      }
      runs.push(phases);
      this.measure(`warm_up_d_run_${run}`, phases);
      this.hack(`warm-down-${run}`, ["down", "--path", this.project], 300);
    }
    if (runs.length > 0) {
      const median = (values: (number | null)[]) => {
        const known = values
          .filter((value): value is number => value !== null)
          .sort((a, b) => a - b);
        return known.length === 0
          ? null
          : (known[Math.floor((known.length - 1) / 2)] as number);
      };
      const keys = [
        "launcher_to_preflight_s",
        "retained_preflight_s",
        "preflight_to_runtime_up_s",
        "runtime_up_s",
        "serve_to_ready_s",
        "total_s",
        "sample_period_s",
      ] as const;
      this.measure(
        "warm_up_d_median",
        Object.fromEntries(
          keys.map((key) => [key, median(runs.map((phases) => phases[key]))])
        )
      );
    }
  }

  async idle(): Promise<void> {
    if (this.options.skipIdle) {
      this.note("INFO idle measurements skipped (--skip-idle)");
      return;
    }
    const started = performance.now();
    for (const minute of this.options.idleMinutes) {
      const wait = started + minute * 60_000 - performance.now();
      if (wait > 0) {
        await Bun.sleep(wait);
      }
      const before = this.sample(`idle-${minute}m`);
      await Bun.sleep(30_000);
      const after = this.sample(`idle-${minute}m-cpu`);
      const cpu = round(
        ((Number(after.cpu_seconds) - Number(before.cpu_seconds)) / 30) * 100
      );
      this.measure(`idle_${minute}m`, {
        footprint_mib: before.footprint_mib,
        resident_mib: before.resident_mib,
        tree_footprint_mib: before.tree_footprint_mib,
        status_error: before.status_error,
        footprint_tool_mib: before.footprint_tool_mib,
        rss_mib: before.rss_mib,
        cpu_percent_over_30s: cpu,
        processes: before.processes,
      });
    }
  }
}

function readyContainer(status: Record<string, unknown>): string | null {
  const items = (status.items as Record<string, unknown>[] | undefined) ?? [];
  return (
    (items.find((item) => item.service === "web")?.container as
      | string
      | undefined) ?? null
  );
}

/** A JSON object printed by a command, or null when it printed anything else. */
export function readJson(stdout: string): Record<string, unknown> | null {
  try {
    const value: unknown = JSON.parse(stdout);
    return typeof value === "object" && value !== null && !Array.isArray(value)
      ? (value as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

/** `hack ps --json` data when the run is observed ready. */
export function readyData(stdout: string): Record<string, unknown> | null {
  try {
    const value = JSON.parse(stdout) as {
      ok?: unknown;
      data?: Record<string, unknown>;
    };
    const data = value.ok === true ? value.data : undefined;
    return data && data.status === "observed" && data.phase === "ready-observed"
      ? data
      : null;
  } catch {
    return null;
  }
}

/** Check every supplied provider input, including the optional runtime builder's
 * pin, before qualification extracts or prepares anything. A stale/missing exact
 * length is a broken bump even when the new hash was updated correctly. */
export function qualificationInputSizes(
  options: Pick<
    Options,
    "providerArchive" | "engineArchive" | "builderArchive" | "networkTools"
  >,
  value: unknown
): { name: string; expected: number; actual: number }[] {
  const record = (input: unknown): Record<string, unknown> => {
    if (typeof input !== "object" || input === null || Array.isArray(input)) {
      throw new Error("Invalid provider size pin.");
    }
    return input as Record<string, unknown>;
  };
  const pins = record(value);
  if (!Array.isArray(pins.network_tools)) {
    throw new Error("Missing guest package size pins.");
  }
  const files = [
    { pin: pins.smolvm, path: options.providerArchive },
    { pin: pins.docker, path: options.engineArchive },
    { pin: pins.buildx, path: options.builderArchive },
    ...pins.network_tools.map((pin: unknown) => ({ pin, path: null })),
  ];
  return files.map(({ pin: input, path }) => {
    const pin = record(input);
    const expected = pin.size_bytes;
    if (
      typeof pin.url !== "string" ||
      typeof expected !== "number" ||
      !Number.isSafeInteger(expected) ||
      expected <= 0
    ) {
      throw new Error("Missing or invalid size_bytes in provider pin.");
    }
    const name = basename(new URL(pin.url).pathname);
    if (!/^[a-zA-Z0-9_.-]+$/.test(name) || name === "." || name === "..") {
      throw new Error("Unsafe provider pin filename.");
    }
    const metadata = statSync(path ?? join(options.networkTools, name));
    if (!metadata.isFile()) {
      throw new Error(`${name}: expected a regular pinned file.`);
    }
    return { name, expected, actual: metadata.size };
  });
}

function sha256File(path: string): string {
  const hash = createHash("sha256");
  const descriptor = openSync(path, "r");
  try {
    const buffer = Buffer.alloc(1024 * 1024);
    let offset = 0;
    for (;;) {
      const read = readSync(descriptor, buffer, 0, buffer.length, offset);
      if (read <= 0) {
        break;
      }
      hash.update(buffer.subarray(0, read));
      offset += read;
    }
  } finally {
    closeSync(descriptor);
  }
  return hash.digest("hex");
}

function round(value: number): number {
  return Math.round(value * 100) / 100;
}

function hostFacts(): Record<string, string> {
  const facts: Record<string, string> = {};
  for (const [name, argv] of [
    ["os", ["/usr/bin/sw_vers"]],
    ["arch", ["/usr/bin/uname", "-m"]],
    ["memory", ["/usr/sbin/sysctl", "-n", "hw.memsize"]],
    ["cpu", ["/usr/sbin/sysctl", "-n", "machdep.cpu.brand_string"]],
  ] as const) {
    const result = Bun.spawnSync([...argv], {
      stdout: "pipe",
      stderr: "ignore",
    });
    facts[name] = result.stdout.toString().trim();
  }
  return facts;
}

/** Root checks: an existing, empty, private, canonical directory owned by this user. */
export function rootProblem(root: string): string | null {
  if (/[?#%]/.test(root)) {
    return "--home must not contain ?, # or % (it is used in an SQLite URI)";
  }
  if (!existsSync(root)) {
    return "--home must exist";
  }
  const stat = lstatSync(root);
  if (
    !stat.isDirectory() ||
    (stat.mode & 0o077) !== 0 ||
    stat.uid !== process.getuid?.()
  ) {
    return "--home must be a private (0700) directory owned by this user";
  }
  if (realpathSync(root) !== resolve(root)) {
    return "--home must be canonical (on macOS use /private/tmp, not /tmp)";
  }
  if (readdirSync(root).length > 0) {
    return "--home must be empty";
  }
  return null;
}

export async function main(argv: string[]): Promise<number> {
  let options: Options;
  try {
    options = parseOptions(argv);
  } catch (error) {
    console.error(error instanceof Error ? error.message : String(error));
    return 64;
  }
  const plan = {
    hack: options.hack,
    native: options.native,
    home: options.root,
    homes: {
      main: join(options.root, "candidate"),
      network: join(options.root, "candidate-network"),
    },
    images: {
      web: options.webImage,
      db: options.dbImage,
      amd64: options.amd64Image,
    },
    approved_hosts: options.approvedHosts,
    https:
      options.caddy === null
        ? null
        : {
            caddy: options.caddy,
            caddy_sha256: options.caddySha256,
            port: options.httpsPort,
          },
    idle_minutes: options.idleMinutes,
    sequence: [
      "1 archive",
      "2 prepare",
      "2a prepared base",
      "2b pool without internet",
      "3 templates",
      "4 disk identity",
      "5 lifecycle",
      "6 network modes",
      "7 mount-socket",
      "8 rosetta",
      "9 web+db",
      "10 measurements",
      "10a multi-service reconciliation",
      "11 crash durability",
    ],
  };
  if (!options.run) {
    console.log(JSON.stringify({ preview: plan }, null, 2));
    return 0;
  }
  if (process.platform !== "darwin" || process.arch !== "arm64") {
    console.error("Qualification runs only on Apple Silicon macOS.");
    return 64;
  }
  if (process.getuid?.() === 0) {
    console.error("Run as your own user, never as root.");
    return 64;
  }
  const problem = rootProblem(options.root);
  for (const path of [
    options.hack,
    options.native,
    join(options.bundle, "provider-pins.json"),
    options.providerArchive,
    options.engineArchive,
    options.builderArchive,
    options.networkTools,
  ]) {
    if (!existsSync(path)) {
      console.error(`Missing ${path}.`);
      return 64;
    }
  }
  if (problem) {
    console.error(problem);
    return 64;
  }
  const caddy = caddyProblem(options);
  if (caddy) {
    console.error(caddy);
    return 64;
  }
  return await new Qualification(options).run();
}

if (import.meta.main) {
  process.exit(await main(Bun.argv.slice(2)));
}

import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  readProcessIdentities,
  selectProcessTree,
  signalVerifiedProcessTree,
} from "../src/lib/process-tree.ts";
import { withProjectsRegistryLock } from "../src/lib/projects-registry-lock.ts";
import {
  ensureSharedHostHelper,
  isSharedHostProcessRunning,
  parseSharedHostClaim,
  releaseSharedHostHelper,
  SHARED_HOST_CENSUS_TIMEOUT_MS,
  SHARED_HOST_KILL_CONFIRM_MS,
  type SharedHostEvent,
  type SharedHostHelperSpec,
  type SharedHostProcesses,
} from "../src/lib/shared-host-lifecycle.ts";
import { restoreEnv } from "./helpers/env.ts";

/**
 * Portable process fixtures for the shared host helper contract
 * (docs/reference/shared-host-lifecycle.md). Every fixture is a local Bun
 * process on a loopback port: no Docker, no real HOME, no privileged effect.
 * Foreign processes are started and stopped by the test through their own
 * handles; the library under test may only signal the helpers it claimed.
 */

const HELPER = resolve(import.meta.dir, "fixtures/shared-host-helper.ts");
const STARTER = resolve(import.meta.dir, "fixtures/shared-host-starter.ts");
const TIMEOUT = 30_000;

type Foreign = Bun.Subprocess<"ignore", "pipe", "ignore">;
const foreign: Foreign[] = [];
const starters: Bun.Subprocess<"pipe", "pipe", "ignore">[] = [];
const claimedHelpers: { pid: number; birth: string }[] = [];
const roots: string[] = [];

/**
 * Cleanup can take a census or two (each up to the shared host guard) plus
 * process exits, so it gets the same budget as a test instead of Bun's 5 s
 * hook default. It takes this test's resources up front: a hook that overran
 * its timeout would otherwise keep running into the next test and remove that
 * test's scratch root, which showed up there as `claim-invalid`.
 */
afterEach(async () => {
  const ownRoots = roots.splice(0);
  const ownProcesses = [...starters.splice(0), ...foreign.splice(0)];
  const owned = [...claimedHelpers.splice(0)];
  for (const proc of ownProcesses) {
    proc.kill("SIGKILL");
    await proc.exited;
  }
  // Reap every helper the library claimed, through the shared birth-verified
  // tree primitives rather than the code under test, so a failing or mutated
  // run cannot leak fixture processes onto a shared host.
  for (const root of ownRoots) {
    const text = await readFile(
      join(root, "state", "issuer-bridge.claim.json"),
      "utf8"
    ).catch(() => null);
    const claim = text === null ? null : parseSharedHostClaim(text);
    if (claim?.ownership === "owned") {
      owned.push({ pid: claim.pid, birth: claim.birth });
    }
  }
  // Cleanup tolerates a failed census rather than masking the test's result.
  const rows = await readProcessIdentities({
    timeoutMs: SHARED_HOST_CENSUS_TIMEOUT_MS,
  });
  for (const identity of owned) {
    if (
      rows.some(
        (row) => row.pid === identity.pid && row.birth === identity.birth
      )
    ) {
      await signalVerifiedProcessTree(
        selectProcessTree(rows, identity.pid),
        "SIGKILL",
        { censusTimeoutMs: SHARED_HOST_CENSUS_TIMEOUT_MS }
      );
    }
  }
  for (const root of ownRoots) {
    await rm(root, { recursive: true, force: true });
  }
}, TIMEOUT);

/**
 * The test's own process census, with the product's shared host hang guard.
 * A failed read (no row for this process) is no observation, so it is read
 * again; after three failures it throws instead of returning `[]`, so a blind
 * census can never pass as "that process is gone".
 */
async function census() {
  for (let attempt = 0; attempt < 3; attempt += 1) {
    const rows = await readProcessIdentities({
      timeoutMs: SHARED_HOST_CENSUS_TIMEOUT_MS,
    });
    if (rows.some((row) => row.pid === process.pid)) {
      return rows;
    }
  }
  throw new Error("process census failed");
}

function childEnv(home: string): Record<string, string> {
  return { PATH: process.env.PATH ?? "/usr/bin:/bin", HOME: home };
}

async function scratch(): Promise<string> {
  const root = await mkdtemp(join(tmpdir(), "hack-shared-host-"));
  roots.push(root);
  return root;
}

function freePort(): number {
  const probe = Bun.listen({
    hostname: "127.0.0.1",
    port: 0,
    socket: {
      data() {
        // Bind probe only.
      },
    },
  });
  const port = probe.port;
  probe.stop(true);
  return port;
}

function specFor(opts: {
  readonly root: string;
  readonly port: number;
  readonly upstream?: string;
  readonly mode?:
    | "identity"
    | "placeholder"
    | "parent"
    | "stubborn"
    | "slow-term"
    | "oversized"
    | "exit";
  readonly backoff?: SharedHostHelperSpec["backoff"];
  readonly probeTimeoutMs?: number;
  readonly deadlineMs?: number;
}): SharedHostHelperSpec {
  const upstream = opts.upstream ?? "https://issuer.branch-a.test";
  return {
    name: "issuer-bridge",
    enabled: true,
    stateDir: join(opts.root, "state"),
    port: opts.port,
    identityPath: "/__hack/identity",
    expected: { helper: "issuer-bridge", upstream },
    command: [
      process.execPath,
      HELPER,
      opts.mode ?? "identity",
      String(opts.port),
      "issuer-bridge",
      upstream,
    ],
    cwd: opts.root,
    env: childEnv(opts.root),
    deadlineMs: opts.deadlineMs ?? 10_000,
    backoff: opts.backoff ?? { initialMs: 25, maxMs: 200 },
    probeTimeoutMs: opts.probeTimeoutMs ?? 500,
  };
}

/**
 * Reads fixture stdout continuously, so `lines` is current even while the
 * test is not waiting (a negative check can inspect what was printed).
 */
function lineReader(stream: ReadableStream<Uint8Array>) {
  const reader = stream.getReader();
  const decoder = new TextDecoder();
  const lines: string[] = [];
  let buffer = "";
  let closed = false;
  const pump = (async () => {
    try {
      while (true) {
        const { done, value } = await reader.read();
        if (done) {
          break;
        }
        buffer += decoder.decode(value, { stream: true });
        const parts = buffer.split("\n");
        buffer = parts.pop() ?? "";
        lines.push(...parts);
      }
    } catch {
      // The fixture was killed; keep what was read.
    } finally {
      closed = true;
    }
  })();
  return {
    lines,
    async waitFor(match: (line: string) => boolean): Promise<string> {
      const deadline = performance.now() + 15_000;
      while (performance.now() < deadline) {
        const found = lines.find(match);
        if (found !== undefined) {
          return found;
        }
        if (closed) {
          break;
        }
        await Promise.race([pump, Bun.sleep(10)]);
      }
      const found = lines.find(match);
      if (found === undefined) {
        throw new Error(`fixture line not observed; saw ${lines.join(" | ")}`);
      }
      return found;
    },
  };
}

async function startForeign(opts: {
  readonly mode: "identity" | "tcp" | "reset" | "placeholder" | "oversized";
  readonly port: number;
  readonly helper?: string;
  readonly upstream?: string;
  readonly home: string;
}): Promise<Foreign> {
  const proc = Bun.spawn(
    [
      process.execPath,
      HELPER,
      opts.mode,
      String(opts.port),
      opts.helper ?? "issuer-bridge",
      opts.upstream ?? "https://issuer.branch-a.test",
    ],
    {
      env: childEnv(opts.home),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
    }
  );
  foreign.push(proc);
  await lineReader(proc.stdout).waitFor((line) => line === "listening");
  return proc;
}

function startStarter(opts: {
  readonly spec: SharedHostHelperSpec;
  readonly holder: string;
  readonly pauseAt?: SharedHostEvent;
  /** Resume a paused starter with {@link resumeStarter} instead of never. */
  readonly resumable?: boolean;
  /** Keep the starter process alive after it prints its result. */
  readonly linger?: boolean;
  /** The starter client's own time zone. */
  readonly tz?: string;
}) {
  const proc = Bun.spawn(
    [
      process.execPath,
      STARTER,
      JSON.stringify(opts.spec),
      opts.holder,
      JSON.stringify({
        pauseAt: opts.pauseAt,
        resume: opts.resumable ? "stdin" : "never",
        linger: opts.linger === true,
      }),
    ],
    {
      env: {
        ...childEnv(opts.spec.cwd),
        ...(opts.tz ? { TZ: opts.tz } : {}),
      },
      stdin: "pipe",
      stdout: "pipe",
      stderr: "ignore",
    }
  );
  starters.push(proc);
  return { proc, output: lineReader(proc.stdout) };
}

async function resumeStarter(starter: ReturnType<typeof startStarter>) {
  starter.proc.stdin.write("resume\n");
  await starter.proc.stdin.flush();
}

async function starterResult(starter: ReturnType<typeof startStarter>) {
  const line = await starter.output.waitFor((entry) =>
    entry.startsWith("result ")
  );
  return JSON.parse(line.slice("result ".length)) as Record<string, unknown>;
}

async function identityOf(pid: number) {
  const row = (await census()).find((entry) => entry.pid === pid);
  return row ? { pid: row.pid, birth: row.birth } : null;
}

/**
 * Whether the exact process still runs, by the product's own rule: a zombie
 * (exited, not yet reaped) is not alive. On Linux an orphaned helper is reaped
 * by init or a subreaper, which may lag behind the stop that observed its exit.
 */
async function isAlive(identity: { pid: number; birth: string }) {
  return isSharedHostProcessRunning(await census(), identity);
}

/** Whether the exact process is still in the census at all, zombie or not. */
async function isPresent(identity: { pid: number; birth: string }) {
  return (await census()).some(
    (row) => row.pid === identity.pid && row.birth === identity.birth
  );
}

async function waitUntil(check: () => Promise<boolean>) {
  const deadline = performance.now() + 5000;
  while (performance.now() < deadline) {
    if (await check()) {
      return true;
    }
    await Bun.sleep(50);
  }
  return false;
}

/** Wait until the exact process has exited (a zombie has exited). */
function waitGone(identity: { pid: number; birth: string }) {
  return waitUntil(async () => !(await isAlive(identity)));
}

/** Wait until the exact process is reaped: no row, not even a zombie. */
function waitReaped(identity: { pid: number; birth: string }) {
  return waitUntil(async () => !(await isPresent(identity)));
}

async function readClaim(spec: SharedHostHelperSpec) {
  const text = await readFile(
    join(spec.stateDir, `${spec.name}.claim.json`),
    "utf8"
  ).catch(() => null);
  return text === null ? null : parseSharedHostClaim(text);
}

async function trackClaimedHelper(spec: SharedHostHelperSpec) {
  const claim = await readClaim(spec);
  if (claim?.ownership !== "owned") {
    throw new Error("expected an owned claim");
  }
  const identity = { pid: claim.pid, birth: claim.birth };
  claimedHelpers.push(identity);
  return identity;
}

function recorder() {
  const events: SharedHostEvent[] = [];
  return {
    events,
    observe: (event: SharedHostEvent) => {
      events.push(event);
    },
  };
}

test(
  "a disabled helper takes no lock, writes no claim and starts no child",
  async () => {
    const root = await scratch();
    const spec = { ...specFor({ root, port: freePort() }), enabled: false };
    const seen = recorder();
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-a",
      observe: seen.observe,
    });
    expect(result).toEqual({ state: "disabled", ownership: "disabled" });
    expect(seen.events).toEqual([]);
    expect(await readdir(root)).toEqual([]);
  },
  TIMEOUT
);

test(
  "an owned helper becomes ready by identity, serves its branch upstream and is stopped by its last holder",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const seen = recorder();
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-a",
      observe: seen.observe,
    });
    const owned = await trackClaimedHelper(spec);
    expect(result).toMatchObject({
      state: "ready",
      ownership: "owned",
      spawned: true,
      holderAdded: true,
      pid: owned.pid,
      endpoint: `http://127.0.0.1:${spec.port}`,
    });
    expect(seen.events).toContain("claimed");
    expect(seen.events.indexOf("claimed")).toBeLessThan(
      seen.events.indexOf("gate-opened")
    );
    expect(await (await fetch(`http://127.0.0.1:${spec.port}/`)).text()).toBe(
      "served:https://issuer.branch-a.test"
    );
    expect(await readClaim(spec)).toMatchObject({
      phase: "ready",
      holders: ["branch-a"],
    });

    expect(await releaseSharedHostHelper({ spec, holder: "branch-a" })).toEqual(
      { state: "stopped" }
    );
    expect(await isAlive(owned)).toBe(false);
    expect(await readClaim(spec)).toBeNull();
  },
  TIMEOUT
);

test(
  "holderAdded reports whether this call recorded the holder, so a rollback releases only its own",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    expect(
      await ensureSharedHostHelper({ spec, holder: "branch-a" })
    ).toMatchObject({ state: "ready", spawned: true, holderAdded: true });
    const owned = await trackClaimedHelper(spec);
    expect(
      await ensureSharedHostHelper({ spec, holder: "branch-a" })
    ).toMatchObject({ state: "ready", spawned: false, holderAdded: false });
    expect(
      await ensureSharedHostHelper({ spec, holder: "branch-b" })
    ).toMatchObject({ state: "ready", spawned: false, holderAdded: true });
    expect(await readClaim(spec)).toMatchObject({
      holders: ["branch-a", "branch-b"],
    });
    expect(await releaseSharedHostHelper({ spec, holder: "branch-b" })).toEqual(
      { state: "retained" }
    );
    expect(await releaseSharedHostHelper({ spec, holder: "branch-a" })).toEqual(
      { state: "stopped" }
    );
    expect(await isAlive(owned)).toBe(false);
  },
  TIMEOUT
);

test(
  "a healthy shared helper started elsewhere is adopted and never signalled on release",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const existing = await startForeign({
      mode: "identity",
      port: spec.port,
      home: root,
    });
    const seen = recorder();
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-a",
      observe: seen.observe,
    });
    expect(result).toEqual({
      state: "ready",
      ownership: "adopted",
      endpoint: `http://127.0.0.1:${spec.port}`,
      spawned: false,
      holderAdded: true,
    });
    expect(seen.events).not.toContain("spawned");
    expect(await (await fetch(`http://127.0.0.1:${spec.port}/`)).text()).toBe(
      "served:https://issuer.branch-a.test"
    );
    expect(await releaseSharedHostHelper({ spec, holder: "branch-a" })).toEqual(
      { state: "released-adopted" }
    );
    await Bun.sleep(200);
    expect(existing.exitCode).toBeNull();
    expect(await readClaim(spec)).toBeNull();
  },
  TIMEOUT
);

test(
  "a helper serving the wrong upstream is refused and left running",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const existing = await startForeign({
      mode: "identity",
      port: spec.port,
      upstream: "https://issuer.production.example",
      home: root,
    });
    const seen = recorder();
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-a",
      observe: seen.observe,
    });
    expect(result).toMatchObject({ state: "failed", reason: "wrong-upstream" });
    expect(JSON.stringify(result)).not.toContain("production");
    expect(seen.events).not.toContain("spawned");
    expect(await readClaim(spec)).toBeNull();
    await Bun.sleep(200);
    expect(existing.exitCode).toBeNull();
  },
  TIMEOUT
);

test(
  "foreign listeners on the helper port are refused and preserved",
  async () => {
    for (const fixture of [
      { mode: "tcp" as const },
      { mode: "reset" as const },
      { mode: "identity" as const, helper: "unrelated-dev-server" },
    ]) {
      const root = await scratch();
      // The first probe decides; the deadline only bounds it. It must leave
      // room for the lock, a census and one full probe on a loaded host, or a
      // cut-short probe reads as `deadline` instead.
      const spec = specFor({ root, port: freePort(), deadlineMs: 15_000 });
      const existing = await startForeign({
        ...fixture,
        port: spec.port,
        home: root,
      });
      const seen = recorder();
      const result = await ensureSharedHostHelper({
        spec,
        holder: "branch-a",
        observe: seen.observe,
      });
      expect(result).toMatchObject({
        state: "failed",
        reason: "foreign-listener",
      });
      expect(seen.events).not.toContain("spawned");
      await Bun.sleep(200);
      expect(existing.exitCode).toBeNull();
    }
  },
  TIMEOUT
);

test(
  "independent concurrent starters are serialized onto one owned helper; sibling holders and branches are preserved",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    // Barrier: the first starter holds the lock until it is resumed, and the
    // second is already contending for it, so both runs overlap for certain.
    const first = startStarter({
      spec,
      holder: "branch-a",
      pauseAt: "lock-acquired",
      resumable: true,
    });
    await first.output.waitFor((line) => line === "event lock-acquired");
    const second = startStarter({ spec, holder: "branch-b" });
    await second.output.waitFor((line) => line === "event lock-waiting");
    await Bun.sleep(300);
    expect(second.output.lines).not.toContain("event lock-acquired");
    await resumeStarter(first);
    const results = await Promise.all([
      starterResult(first),
      starterResult(second),
    ]);
    // Whole results first, so a failure shows its reason.
    expect(results).toMatchObject([
      { state: "ready", ownership: "owned" },
      { state: "ready", ownership: "owned" },
    ]);
    const owned = await trackClaimedHelper(spec);
    expect(results.map((entry) => entry.pid)).toEqual([owned.pid, owned.pid]);
    expect(results.filter((entry) => entry.spawned === true)).toHaveLength(1);
    const spawnedEvents = [first, second].filter((starter) =>
      starter.output.lines.includes("event spawned")
    );
    expect(spawnedEvents).toHaveLength(1);
    expect([...((await readClaim(spec))?.holders ?? [])].sort()).toEqual([
      "branch-a",
      "branch-b",
    ]);

    // A sibling branch with a different upstream cannot take over the helper.
    const sibling = await ensureSharedHostHelper({
      spec: specFor({
        root,
        port: spec.port,
        upstream: "https://issuer.branch-c.test",
      }),
      holder: "branch-c",
    });
    expect(sibling).toMatchObject({
      state: "failed",
      reason: "wrong-upstream",
    });

    expect(await releaseSharedHostHelper({ spec, holder: "branch-a" })).toEqual(
      { state: "retained" }
    );
    expect(await isAlive(owned)).toBe(true);
    expect(await (await fetch(`http://127.0.0.1:${spec.port}/`)).text()).toBe(
      "served:https://issuer.branch-a.test"
    );
    expect(await releaseSharedHostHelper({ spec, holder: "branch-b" })).toEqual(
      { state: "stopped" }
    );
    expect(await isAlive(owned)).toBe(false);
  },
  TIMEOUT
);

test(
  "a stale claim whose PID was reused is discarded without signalling the live process",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const bystander = await startForeign({
      mode: "placeholder",
      port: 0,
      home: root,
    });
    const reused = await identityOf(bystander.pid);
    expect(reused).not.toBeNull();
    const staleClaim = {
      version: 1,
      helper: spec.name,
      port: spec.port,
      ownership: "owned",
      phase: "ready",
      pid: bystander.pid,
      birth: "Thu Jan 1 00:00:00 1970",
      holders: ["branch-old"],
    };
    await mkdir(spec.stateDir, { recursive: true, mode: 0o700 });
    const claimFile = join(spec.stateDir, `${spec.name}.claim.json`);
    await writeFile(claimFile, JSON.stringify(staleClaim), { mode: 0o600 });

    // Release by the last holder must not signal the reused PID.
    expect(
      await releaseSharedHostHelper({ spec, holder: "branch-old" })
    ).toEqual({ state: "stale-cleared" });
    await Bun.sleep(200);
    expect(bystander.exitCode).toBeNull();

    // A starter treats the same stale claim as no ownership and starts fresh.
    await writeFile(claimFile, JSON.stringify(staleClaim), { mode: 0o600 });
    const seen = recorder();
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-a",
      observe: seen.observe,
    });
    const owned = await trackClaimedHelper(spec);
    expect(seen.events).toContain("claim-stale");
    expect(result).toMatchObject({ state: "ready", ownership: "owned" });
    expect(owned.pid).not.toBe(bystander.pid);
    expect((await readClaim(spec))?.holders).toEqual([
      "branch-old",
      "branch-a",
    ]);
    await Bun.sleep(200);
    expect(bystander.exitCode).toBeNull();
    expect(await isAlive(reused ?? owned)).toBe(true);
  },
  TIMEOUT
);

test(
  "a crashed owned child is restarted under a fresh claim by the next starter",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const first = await ensureSharedHostHelper({ spec, holder: "branch-a" });
    const crashed = await trackClaimedHelper(spec);
    expect(first).toMatchObject({ state: "ready", spawned: true });
    process.kill(crashed.pid, "SIGKILL");
    expect(await waitGone(crashed)).toBe(true);

    const seen = recorder();
    const second = await ensureSharedHostHelper({
      spec,
      holder: "branch-b",
      observe: seen.observe,
    });
    const restarted = await trackClaimedHelper(spec);
    expect(seen.events).toContain("claim-stale");
    expect(second).toMatchObject({
      state: "ready",
      ownership: "owned",
      spawned: true,
      pid: restarted.pid,
    });
    expect(restarted).not.toEqual(crashed);
    expect((await readClaim(spec))?.holders).toEqual(["branch-a", "branch-b"]);
    expect(await (await fetch(`http://127.0.0.1:${spec.port}/`)).text()).toBe(
      "served:https://issuer.branch-a.test"
    );
  },
  TIMEOUT
);

test(
  "cancellation during bounded readiness retries stops the owned placeholder and keeps foreign processes",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort(), mode: "placeholder" });
    const controller = new AbortController();
    let bystander: Foreign | undefined;
    let owned: { pid: number; birth: string } | null = null;
    let retries = 0;
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-a",
      signal: controller.signal,
      observe: async (event) => {
        if (event === "claimed") {
          owned = await trackClaimedHelper(spec);
        }
        if (event === "probe-retry") {
          retries += 1;
          if (retries === 3) {
            // The placeholder never binds. Give the next probe a foreign
            // identity to find only after startup has reached this retry.
            bystander = await startForeign({
              mode: "identity",
              helper: "unrelated-dev-server",
              port: spec.port,
              home: root,
            });
            controller.abort();
          }
        }
      },
    });
    expect(result).toMatchObject({ state: "failed", reason: "cancelled" });
    expect(retries).toBe(3);
    expect(owned).not.toBeNull();
    expect(await isAlive(owned ?? { pid: 0, birth: "" })).toBe(false);
    expect(await readClaim(spec)).toBeNull();
    expect(bystander?.exitCode).toBeNull();
  },
  TIMEOUT
);

test(
  "a live placeholder is never readiness: the deadline bounds retries and stops the owned child",
  async () => {
    const root = await scratch();
    const spec = specFor({
      root,
      port: freePort(),
      mode: "placeholder",
      deadlineMs: 800,
    });
    let owned: { pid: number; birth: string } | null = null;
    const started = performance.now();
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-a",
      observe: async (event) => {
        if (event === "claimed") {
          owned = await trackClaimedHelper(spec);
        }
      },
    });
    expect(result).toMatchObject({ state: "failed", reason: "deadline" });
    // Retries end at the 800 ms deadline; stopping the owned child adds its
    // TERM grace and kill-confirm waits plus censuses, which take seconds on a
    // loaded host. Retries that ignored the deadline would hit the test timeout.
    expect(performance.now() - started).toBeLessThan(15_000);
    expect(await isAlive(owned ?? { pid: 0, birth: "" })).toBe(false);
    expect(await readClaim(spec)).toBeNull();
  },
  TIMEOUT
);

test(
  "a reused ready claim is not ready when a different process answers its identity, and neither process is signalled",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort(), deadlineMs: 2000 });
    const claimedProcess = await startForeign({
      mode: "placeholder",
      port: 0,
      home: root,
    });
    const impostor = await startForeign({
      mode: "identity",
      port: spec.port,
      home: root,
    });
    const identity = await identityOf(claimedProcess.pid);
    await mkdir(spec.stateDir, { recursive: true, mode: 0o700 });
    await writeFile(
      join(spec.stateDir, `${spec.name}.claim.json`),
      JSON.stringify({
        version: 1,
        helper: spec.name,
        port: spec.port,
        ownership: "owned",
        phase: "ready",
        pid: claimedProcess.pid,
        birth: identity?.birth ?? "",
        holders: ["branch-a"],
      }),
      { mode: 0o600 }
    );
    const seen = recorder();
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-b",
      observe: seen.observe,
    });
    expect(seen.events).toContain("claim-reused");
    expect(result).toMatchObject({
      state: "failed",
      reason: "foreign-listener",
    });
    expect((await readClaim(spec))?.holders).toEqual(["branch-a"]);
    await Bun.sleep(200);
    expect(claimedProcess.exitCode).toBeNull();
    expect(impostor.exitCode).toBeNull();
  },
  TIMEOUT
);

test(
  "a starter lost before its claim opens the gate leaves no helper running",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const starter = startStarter({
      spec,
      holder: "branch-a",
      pauseAt: "claimed",
    });
    await starter.output.waitFor((line) => line === "event claimed");
    const gated = await trackClaimedHelper(spec);
    starter.proc.kill("SIGKILL");
    await starter.proc.exited;
    expect(await waitGone(gated)).toBe(true);
    const port = await fetch(`http://127.0.0.1:${spec.port}/`).catch(
      () => null
    );
    expect(port).toBeNull();

    const seen = recorder();
    const next = await ensureSharedHostHelper({
      spec,
      holder: "branch-b",
      observe: seen.observe,
    });
    await trackClaimedHelper(spec);
    expect(seen.events).toContain("claim-stale");
    expect(next).toMatchObject({ state: "ready", spawned: true });
  },
  TIMEOUT
);

test(
  "a starter lost after readiness leaves a claimed helper that another client reuses and releases",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const starter = startStarter({
      spec,
      holder: "branch-a",
      pauseAt: "ready",
    });
    await starter.output.waitFor((line) => line === "event ready");
    const owned = await trackClaimedHelper(spec);
    starter.proc.kill("SIGKILL");
    await starter.proc.exited;
    await Bun.sleep(200);
    expect(await isAlive(owned)).toBe(true);

    const seen = recorder();
    const reused = await ensureSharedHostHelper({
      spec,
      holder: "branch-b",
      observe: seen.observe,
    });
    expect(seen.events).toContain("claim-reused");
    expect(reused).toMatchObject({
      state: "ready",
      ownership: "owned",
      spawned: false,
      pid: owned.pid,
    });
    expect(await releaseSharedHostHelper({ spec, holder: "branch-a" })).toEqual(
      { state: "retained" }
    );
    expect(await releaseSharedHostHelper({ spec, holder: "branch-b" })).toEqual(
      { state: "stopped" }
    );
    expect(await isAlive(owned)).toBe(false);
  },
  TIMEOUT
);

test(
  "release stops the owned helper's own descendants and nothing else",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort(), mode: "parent" });
    const bystander = await startForeign({
      mode: "placeholder",
      port: 0,
      home: root,
    });
    const result = await ensureSharedHostHelper({ spec, holder: "branch-a" });
    expect(result).toMatchObject({ state: "ready", ownership: "owned" });
    const owned = await trackClaimedHelper(spec);
    const grandchildRow = (await census()).find(
      (row) => row.parentPid === owned.pid
    );
    expect(grandchildRow).toBeDefined();
    const grandchild = {
      pid: grandchildRow?.pid ?? 0,
      birth: grandchildRow?.birth ?? "",
    };
    claimedHelpers.push(grandchild);
    expect(await releaseSharedHostHelper({ spec, holder: "branch-a" })).toEqual(
      { state: "stopped" }
    );
    expect(await isAlive(owned)).toBe(false);
    expect(await waitGone(grandchild)).toBe(true);
    expect(bystander.exitCode).toBeNull();
  },
  TIMEOUT
);

test(
  "an unreadable claim fails closed for start and release",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    await mkdir(spec.stateDir, { recursive: true, mode: 0o700 });
    await writeFile(
      join(spec.stateDir, `${spec.name}.claim.json`),
      '{"version":1,"helper":"issuer-bridge","ownership":"owned"}',
      { mode: 0o600 }
    );
    const seen = recorder();
    expect(
      await ensureSharedHostHelper({
        spec,
        holder: "branch-a",
        observe: seen.observe,
      })
    ).toMatchObject({ state: "failed", reason: "claim-invalid" });
    expect(seen.events).not.toContain("spawned");
    expect(
      await releaseSharedHostHelper({ spec, holder: "branch-a" })
    ).toMatchObject({ state: "failed", reason: "claim-invalid" });
  },
  TIMEOUT
);

test(
  "an unavailable process census fails closed: no spawn, no signal, claim kept",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const bystander = await startForeign({
      mode: "placeholder",
      port: 0,
      home: root,
    });
    const identity = await identityOf(bystander.pid);
    await mkdir(spec.stateDir, { recursive: true, mode: 0o700 });
    const claimFile = join(spec.stateDir, `${spec.name}.claim.json`);
    const claim = JSON.stringify({
      version: 1,
      helper: spec.name,
      port: spec.port,
      ownership: "owned",
      phase: "ready",
      pid: bystander.pid,
      birth: identity?.birth ?? "",
      holders: ["branch-a"],
    });
    await writeFile(claimFile, claim, { mode: 0o600 });
    const bin = join(root, "bin");
    await mkdir(bin);
    await writeFile(join(bin, "ps"), "#!/bin/sh\nexit 1\n", { mode: 0o755 });
    const savedPath = process.env.PATH;
    process.env.PATH = `${bin}:${savedPath ?? "/usr/bin:/bin"}`;
    try {
      const seen = recorder();
      expect(
        await ensureSharedHostHelper({
          spec,
          holder: "branch-b",
          observe: seen.observe,
        })
      ).toMatchObject({ state: "failed", reason: "census-unavailable" });
      expect(seen.events).not.toContain("spawned");
      expect(
        await releaseSharedHostHelper({ spec, holder: "branch-a" })
      ).toMatchObject({ state: "failed", reason: "census-unavailable" });
    } finally {
      restoreEnv("PATH", savedPath);
    }
    expect(await readFile(claimFile, "utf8")).toBe(claim);
    await Bun.sleep(200);
    expect(bystander.exitCode).toBeNull();
  },
  TIMEOUT
);

test("claim parser accepts only the exact v1 shapes", () => {
  const owned = {
    version: 1,
    helper: "issuer-bridge",
    port: 4100,
    ownership: "owned",
    phase: "ready",
    pid: 4242,
    birth: "Mon Oct 19 10:00:00 2026",
    holders: ["branch-a"],
  };
  const adopted = {
    version: 1,
    helper: "issuer-bridge",
    port: 4100,
    ownership: "adopted",
    holders: ["branch-a"],
  };
  expect(parseSharedHostClaim(JSON.stringify(owned))).toEqual(owned as never);
  expect(parseSharedHostClaim(JSON.stringify(adopted))).toEqual(
    adopted as never
  );
  for (const invalid of [
    { ...owned, pid: 1 },
    { ...owned, birth: "" },
    { ...owned, phase: "failed" },
    { ...owned, extra: true },
    { ...owned, holders: ["branch-a", "branch-a"] },
    { ...owned, holders: ["../escape"] },
    { ...adopted, pid: 4242 },
    { ...adopted, version: 2 },
    { ...adopted, port: 70_000 },
  ]) {
    expect(parseSharedHostClaim(JSON.stringify(invalid))).toBeNull();
  }
  expect(parseSharedHostClaim("not json")).toBeNull();
});

async function writeClaimFile(
  spec: SharedHostHelperSpec,
  value: unknown,
  opts: { readonly mode?: number; readonly padding?: number } = {}
) {
  await mkdir(spec.stateDir, { recursive: true, mode: 0o700 });
  const path = join(spec.stateDir, `${spec.name}.claim.json`);
  const text = `${JSON.stringify(value)}${" ".repeat(opts.padding ?? 0)}`;
  await writeFile(path, text, { mode: 0o600 });
  await chmod(path, opts.mode ?? 0o600);
  return { path, text };
}

async function processGroupOf(pid: number): Promise<number> {
  const proc = Bun.spawn(["ps", "-o", "pgid=", "-p", String(pid)], {
    env: { PATH: process.env.PATH ?? "/usr/bin:/bin", LC_ALL: "C" },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "ignore",
  });
  const text = await new Response(proc.stdout).text();
  await proc.exited;
  return Number(text.trim());
}

test(
  "clients in different time zones agree on an owned helper's birth: it is reused, stays owned and is stopped by its last holder",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    // POSIX zone strings need no zoneinfo, so the zones differ on minimal hosts too.
    const first = startStarter({ spec, holder: "branch-a", tz: "UTC0" });
    expect(await starterResult(first)).toMatchObject({
      state: "ready",
      ownership: "owned",
      spawned: true,
    });
    const owned = await trackClaimedHelper(spec);
    const second = startStarter({ spec, holder: "branch-b", tz: "HST10" });
    expect(await starterResult(second)).toMatchObject({
      state: "ready",
      ownership: "owned",
      spawned: false,
      pid: owned.pid,
    });
    expect(second.output.lines).toContain("event claim-reused");
    expect(second.output.lines).not.toContain("event claim-stale");
    expect(second.output.lines).not.toContain("event adopted");
    expect(await readClaim(spec)).toMatchObject({
      ownership: "owned",
      pid: owned.pid,
      birth: owned.birth,
      holders: ["branch-a", "branch-b"],
    });
    expect(await releaseSharedHostHelper({ spec, holder: "branch-a" })).toEqual(
      { state: "retained" }
    );
    expect(await releaseSharedHostHelper({ spec, holder: "branch-b" })).toEqual(
      { state: "stopped" }
    );
    expect(await isAlive(owned)).toBe(false);
  },
  TIMEOUT
);

test(
  "a starter lost after opening the gate leaves a starting helper that the next starter stops when it never becomes ready",
  async () => {
    const root = await scratch();
    const spec = specFor({
      root,
      port: freePort(),
      mode: "placeholder",
      deadlineMs: 1500,
    });
    const starter = startStarter({
      spec,
      holder: "branch-a",
      pauseAt: "gate-opened",
    });
    await starter.output.waitFor((line) => line === "event gate-opened");
    const abandoned = await trackClaimedHelper(spec);
    starter.proc.kill("SIGKILL");
    await starter.proc.exited;
    expect(await readClaim(spec)).toMatchObject({ phase: "starting" });
    expect(await isAlive(abandoned)).toBe(true);

    const seen = recorder();
    const next = await ensureSharedHostHelper({
      spec,
      holder: "branch-b",
      observe: seen.observe,
    });
    expect(next).toMatchObject({ state: "failed", reason: "deadline" });
    expect(seen.events).toContain("claim-reused");
    expect(seen.events).toContain("stopped-after-failure");
    expect(await waitGone(abandoned)).toBe(true);
    expect(await readClaim(spec)).toBeNull();

    // The helper port is free again for a fresh, working start.
    const fresh = await ensureSharedHostHelper({
      spec: specFor({ root, port: spec.port }),
      holder: "branch-c",
    });
    await trackClaimedHelper(spec);
    expect(fresh).toMatchObject({ state: "ready", spawned: true });
  },
  TIMEOUT
);

test(
  "a lock wait that uses up the deadline reports deadline, never a foreign listener, and adopts nothing",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort(), deadlineMs: 600 });
    const healthy = await startForeign({
      mode: "identity",
      port: spec.port,
      home: root,
    });
    const seen = recorder();
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-a",
      observe: async (event) => {
        seen.observe(event);
        if (event === "lock-acquired") {
          // Stands in for lock contention that consumed the whole deadline.
          await Bun.sleep(700);
        }
      },
    });
    expect(result).toMatchObject({ state: "failed", reason: "deadline" });
    expect(seen.events).not.toContain("adopted");
    expect(await readClaim(spec)).toBeNull();
    expect(healthy.exitCode).toBeNull();
  },
  TIMEOUT
);

test(
  "a port probe cut short by the deadline reports deadline; a full-length silent probe is a foreign listener",
  async () => {
    const root = await scratch();
    const port = freePort();
    const silent = await startForeign({ mode: "tcp", port, home: root });
    const cut = await ensureSharedHostHelper({
      spec: specFor({ root, port, deadlineMs: 600, probeTimeoutMs: 5000 }),
      holder: "branch-a",
    });
    expect(cut).toMatchObject({ state: "failed", reason: "deadline" });
    const full = await ensureSharedHostHelper({
      spec: specFor({ root, port, deadlineMs: 5000, probeTimeoutMs: 300 }),
      holder: "branch-a",
    });
    expect(full).toMatchObject({ state: "failed", reason: "foreign-listener" });
    expect(silent.exitCode).toBeNull();
  },
  TIMEOUT
);

test(
  "a stale owned claim whose PID still answers as the helper is kept, not adopted, and nothing is signalled",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const answering = await startForeign({
      mode: "identity",
      port: spec.port,
      home: root,
    });
    const { path, text } = await writeClaimFile(spec, {
      version: 1,
      helper: spec.name,
      port: spec.port,
      ownership: "owned",
      phase: "ready",
      pid: answering.pid,
      birth: "Thu Jan 1 00:00:00 1970",
      holders: ["branch-a"],
    });
    const seen = recorder();
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-b",
      observe: seen.observe,
    });
    expect(result).toMatchObject({ state: "failed", reason: "claim-invalid" });
    expect(seen.events).toContain("claim-stale");
    expect(seen.events).not.toContain("adopted");
    expect(await readFile(path, "utf8")).toBe(text);
    await Bun.sleep(200);
    expect(answering.exitCode).toBeNull();
  },
  TIMEOUT
);

test(
  "a claim for another port, a group-readable claim and an oversized claim fail closed",
  async () => {
    const root = await scratch();
    const bystander = await startForeign({
      mode: "placeholder",
      port: 0,
      home: root,
    });
    const identity = await identityOf(bystander.pid);
    const cases = [
      { label: "other port", portOffset: 1, ownership: "owned" },
      { label: "group-readable", mode: 0o640, ownership: "owned" },
      { label: "oversized", padding: 9000, ownership: "adopted" },
    ] as const;
    for (const entry of cases) {
      const spec = specFor({ root: await scratch(), port: freePort() });
      const portOffset = "portOffset" in entry ? entry.portOffset : 0;
      const claim =
        entry.ownership === "owned"
          ? {
              version: 1,
              helper: spec.name,
              port: spec.port + portOffset,
              ownership: "owned",
              phase: "ready",
              pid: bystander.pid,
              birth: identity?.birth ?? "",
              holders: ["branch-a"],
            }
          : {
              version: 1,
              helper: spec.name,
              port: spec.port,
              ownership: "adopted",
              holders: ["branch-a"],
            };
      const { path, text } = await writeClaimFile(spec, claim, {
        mode: "mode" in entry ? entry.mode : undefined,
        padding: "padding" in entry ? entry.padding : undefined,
      });
      const seen = recorder();
      expect({
        label: entry.label,
        result: await ensureSharedHostHelper({
          spec,
          holder: "branch-b",
          observe: seen.observe,
        }),
      }).toMatchObject({
        label: entry.label,
        result: { state: "failed", reason: "claim-invalid" },
      });
      expect(seen.events).not.toContain("spawned");
      expect(seen.events).not.toContain("claim-reused");
      if (portOffset === 0) {
        expect(
          await releaseSharedHostHelper({ spec, holder: "branch-a" })
        ).toMatchObject({ state: "failed", reason: "claim-invalid" });
      }
      expect(await readFile(path, "utf8")).toBe(text);
    }
    await Bun.sleep(200);
    expect(bystander.exitCode).toBeNull();
  },
  TIMEOUT
);

test(
  "a helper that exits during startup reports child-exited and leaves no claim",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort(), mode: "exit" });
    const seen = recorder();
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-a",
      observe: seen.observe,
    });
    expect(result).toMatchObject({ state: "failed", reason: "child-exited" });
    expect(seen.events).toContain("gate-opened");
    expect(seen.events).toContain("stopped-after-failure");
    expect(await readClaim(spec)).toBeNull();
  },
  TIMEOUT
);

test(
  "cancellation after the claim and before the gate never runs the helper",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const controller = new AbortController();
    let gated: { pid: number; birth: string } | null = null;
    const seen = recorder();
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-a",
      signal: controller.signal,
      observe: async (event) => {
        seen.observe(event);
        if (event === "claimed") {
          gated = await trackClaimedHelper(spec);
          controller.abort();
        }
      },
    });
    expect(result).toMatchObject({ state: "failed", reason: "cancelled" });
    expect(seen.events).not.toContain("gate-opened");
    expect(await waitGone(gated ?? { pid: 0, birth: "" })).toBe(true);
    expect(await readClaim(spec)).toBeNull();
    expect(
      await fetch(`http://127.0.0.1:${spec.port}/`).catch(() => null)
    ).toBeNull();
  },
  TIMEOUT
);

test(
  "a helper that ignores SIGTERM is stopped by SIGKILL after the grace period",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort(), mode: "stubborn" });
    expect(
      await ensureSharedHostHelper({ spec, holder: "branch-a" })
    ).toMatchObject({ state: "ready", ownership: "owned" });
    const owned = await trackClaimedHelper(spec);
    expect(
      await releaseSharedHostHelper({ spec, holder: "branch-a", graceMs: 200 })
    ).toEqual({ state: "stopped" });
    expect(await isAlive(owned)).toBe(false);
    expect(await readClaim(spec)).toBeNull();
  },
  TIMEOUT
);

test(
  "a census slower than two seconds, as on a loaded host, still stops the owned helper",
  async () => {
    // A busy machine gives `ps` a small share of the CPU. A census that takes
    // longer than the process-tree default guard must still be usable, not
    // read as `census-unavailable`.
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    expect(
      await ensureSharedHostHelper({ spec, holder: "branch-a" })
    ).toMatchObject({ state: "ready", ownership: "owned" });
    const owned = await trackClaimedHelper(spec);
    const realPs = Bun.which("ps");
    expect(realPs).not.toBeNull();
    const bin = join(root, "bin");
    const slowOnce = join(root, "slow-census-used");
    await mkdir(bin);
    await writeFile(
      join(bin, "ps"),
      `#!/bin/sh\nif [ ! -e '${slowOnce}' ]; then : > '${slowOnce}'; sleep 2.5; fi\nexec '${realPs}' "$@"\n`,
      { mode: 0o755 }
    );
    const savedPath = process.env.PATH;
    process.env.PATH = `${bin}:${savedPath ?? "/usr/bin:/bin"}`;
    try {
      expect(
        await releaseSharedHostHelper({ spec, holder: "branch-a" })
      ).toEqual({ state: "stopped" });
    } finally {
      restoreEnv("PATH", savedPath);
    }
    expect(await Bun.file(slowOnce).exists()).toBe(true);
    expect(await isAlive(owned)).toBe(false);
    expect(await readClaim(spec)).toBeNull();
  },
  TIMEOUT
);

/** Mirrors `SLOW_TERM_MS` in fixtures/shared-host-helper.ts. */
const SLOW_TERM_MS = 600;

test(
  "a helper that ignores SIGTERM briefly is reported stopped only after its exit is observed, without SIGKILL",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort(), mode: "slow-term" });
    expect(
      await ensureSharedHostHelper({ spec, holder: "branch-a" })
    ).toMatchObject({ state: "ready", ownership: "owned" });
    const owned = await trackClaimedHelper(spec);
    const started = performance.now();
    const released = await releaseSharedHostHelper({
      spec,
      holder: "branch-a",
      graceMs: 10_000,
    });
    const elapsed = performance.now() - started;
    // Checked first: `stopped` must already be true when release returns.
    expect(await isAlive(owned)).toBe(false);
    expect(released).toEqual({ state: "stopped" });
    // The helper left through its own TERM path after its delay, so release
    // waited for the exit instead of reporting early or escalating to KILL.
    expect(await readFile(join(root, "term-exited"), "utf8")).toBe(
      `${owned.pid}\n`
    );
    expect(elapsed).toBeGreaterThanOrEqual(SLOW_TERM_MS - 20);
    expect(await readClaim(spec)).toBeNull();
  },
  TIMEOUT
);

/** A census that fails: `ps` gave no rows (not even this process). */
const CENSUS_FAILED = "census-failed";

/** A simulated census and signal boundary around one claimed helper. */
async function simulatedStop(opts: {
  readonly spec: SharedHostHelperSpec;
  /**
   * The helper's census row for the given poll after TERM, null if gone, or
   * {@link CENSUS_FAILED}. `sinceKillMs` is the time since KILL was
   * requested, or null before that.
   */
  readonly afterTerm: (
    poll: number,
    sinceKillMs: number | null
  ) =>
    | { readonly birth: string; readonly zombie: boolean }
    | null
    | typeof CENSUS_FAILED;
  readonly graceMs?: number;
}) {
  const birth = "Thu Jan 1 00:00:00 1970";
  const self = {
    pid: process.pid,
    parentPid: process.ppid,
    birth,
    zombie: false,
  };
  await writeClaimFile(opts.spec, {
    version: 1,
    helper: opts.spec.name,
    port: opts.spec.port,
    ownership: "owned",
    phase: "ready",
    pid: 4242,
    birth,
    holders: ["branch-a"],
  });
  const signals: [NodeJS.Signals, number[]][] = [];
  let polls = 0;
  let killedAt: number | null = null;
  const processes: SharedHostProcesses = {
    census: async () => {
      if (signals.length === 0) {
        return [self, { pid: 4242, parentPid: 1, birth, zombie: false }];
      }
      polls += 1;
      const row = opts.afterTerm(
        polls,
        killedAt === null ? null : performance.now() - killedAt
      );
      if (row === CENSUS_FAILED) {
        return [];
      }
      return row ? [self, { pid: 4242, parentPid: 1, ...row }] : [self];
    },
    signalTree: async (tree, signal) => {
      signals.push([signal, tree.map((row) => row.pid)]);
      if (signal === "SIGKILL") {
        killedAt = performance.now();
      }
    },
  };
  const result = await releaseSharedHostHelper({
    spec: opts.spec,
    holder: "branch-a",
    graceMs: opts.graceMs ?? 2000,
    processes,
  });
  return {
    result,
    signals,
    polls: () => polls,
    birth,
    /** When release returned, in ms after KILL was requested; null without KILL. */
    returnedAfterKillMs:
      killedAt === null ? null : performance.now() - killedAt,
  };
}

test(
  "a census that fails during the TERM wait keeps the wait going instead of escalating to KILL",
  async () => {
    // A failed census proves nothing either way, so release keeps polling
    // within the TERM grace; the next good census shows the helper gone.
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const stop = await simulatedStop({
      spec,
      afterTerm: (poll) => (poll <= 3 ? CENSUS_FAILED : null),
    });
    expect(stop.result).toEqual({ state: "stopped" });
    expect(stop.polls()).toBe(4);
    expect(stop.signals).toEqual([["SIGTERM", [4242]]]);
    expect(await readClaim(spec)).toBeNull();
  },
  TIMEOUT
);

test(
  "after KILL, release keeps polling for the whole kill-confirm wait before giving up",
  async () => {
    // The helper outlives a short TERM grace, and its exit is observed only
    // late in the SHARED_HOST_KILL_CONFIRM_MS wait that follows KILL.
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const exitAfterKillMs = SHARED_HOST_KILL_CONFIRM_MS * 0.8;
    const running = { birth: "Thu Jan 1 00:00:00 1970", zombie: false };
    const stop = await simulatedStop({
      spec,
      graceMs: 100,
      afterTerm: (_poll, sinceKillMs) =>
        sinceKillMs !== null && sinceKillMs >= exitAfterKillMs ? null : running,
    });
    expect(stop.result).toEqual({ state: "stopped" });
    expect(stop.signals).toEqual([
      ["SIGTERM", [4242]],
      ["SIGKILL", [4242]],
    ]);
    expect(stop.returnedAfterKillMs).toBeGreaterThanOrEqual(exitAfterKillMs);
    expect(await readClaim(spec)).toBeNull();
  },
  TIMEOUT
);

test(
  "release keeps waiting while the helper still runs after TERM and reports stopped once a census shows it a zombie",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    // Running for three polls after TERM, then an unreaped zombie.
    const stop = await simulatedStop({
      spec,
      afterTerm: (poll) => ({
        birth: "Thu Jan 1 00:00:00 1970",
        zombie: poll > 3,
      }),
    });
    expect(stop.result).toEqual({ state: "stopped" });
    expect(stop.polls()).toBe(4);
    expect(stop.signals).toEqual([["SIGTERM", [4242]]]);
    expect(await readClaim(spec)).toBeNull();
  },
  TIMEOUT
);

test(
  "a PID that keeps running with another birth time after TERM is not an observed exit: stop-unconfirmed, claim kept",
  async () => {
    // Linux `lstart` can drift with the wall clock, so the same running
    // process may report a new birth. That must never read as stopped.
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const stop = await simulatedStop({
      spec,
      afterTerm: () => ({ birth: "Thu Jan 1 00:00:01 1970", zombie: false }),
    });
    expect(stop.result).toEqual({ state: "stop-unconfirmed" });
    // The simulated boundary records the KILL request. In production the
    // signal re-checks the birth, so this PID would not be signalled.
    expect(stop.signals).toEqual([
      ["SIGTERM", [4242]],
      ["SIGKILL", [4242]],
    ]);
    // Only after the whole kill-confirm wait.
    expect(stop.returnedAfterKillMs).toBeGreaterThanOrEqual(
      SHARED_HOST_KILL_CONFIRM_MS
    );
    expect(await readClaim(spec)).toEqual({
      version: 1,
      helper: spec.name,
      port: spec.port,
      ownership: "owned",
      phase: "ready",
      pid: 4242,
      birth: stop.birth,
      holders: [],
    });
  },
  TIMEOUT + SHARED_HOST_KILL_CONFIRM_MS
);

test(
  "an owned helper runs in its own session with only the caller's environment",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const saved = process.env.HACK_SHARED_HOST_RUNNER_ONLY;
    process.env.HACK_SHARED_HOST_RUNNER_ONLY = "runner-value";
    try {
      expect(
        await ensureSharedHostHelper({ spec, holder: "branch-a" })
      ).toMatchObject({ state: "ready", ownership: "owned" });
    } finally {
      restoreEnv("HACK_SHARED_HOST_RUNNER_ONLY", saved);
    }
    const owned = await trackClaimedHelper(spec);
    const keys = (await (
      await fetch(`http://127.0.0.1:${spec.port}/__fixture/env`)
    ).json()) as string[];
    expect(keys).toContain("HOME");
    expect(keys).not.toContain("HACK_SHARED_HOST_RUNNER_ONLY");
    const helperGroup = await processGroupOf(owned.pid);
    expect(helperGroup).toBe(owned.pid);
    expect(helperGroup).not.toBe(await processGroupOf(process.pid));
  },
  TIMEOUT
);

test(
  "cancellation interrupts the readiness backoff sleep",
  async () => {
    const root = await scratch();
    const spec = specFor({
      root,
      port: freePort(),
      mode: "placeholder",
      deadlineMs: 120_000,
      // A sleep far longer than the bound below, so only an interrupted sleep
      // can pass, with room for stopping the owned child on a loaded host.
      backoff: { initialMs: 60_000, maxMs: 60_000 },
    });
    const controller = new AbortController();
    let abortedAt = 0;
    let owned: { pid: number; birth: string } | null = null;
    const result = await ensureSharedHostHelper({
      spec,
      holder: "branch-a",
      signal: controller.signal,
      observe: async (event) => {
        if (event === "claimed") {
          owned = await trackClaimedHelper(spec);
        }
        if (event === "probe-retry") {
          setTimeout(() => {
            abortedAt = performance.now();
            controller.abort();
          }, 50);
        }
      },
    });
    expect(result).toMatchObject({ state: "failed", reason: "cancelled" });
    expect(abortedAt).toBeGreaterThan(0);
    expect(performance.now() - abortedAt).toBeLessThan(15_000);
    expect(await isAlive(owned ?? { pid: 0, birth: "" })).toBe(false);
  },
  TIMEOUT
);

test(
  "release waits for the helper lock and fails closed when it is held past the timeout",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    expect(
      await ensureSharedHostHelper({ spec, holder: "branch-a" })
    ).toMatchObject({ state: "ready", ownership: "owned" });
    const owned = await trackClaimedHelper(spec);
    const claimFile = join(spec.stateDir, `${spec.name}.claim.json`);
    const before = await readFile(claimFile, "utf8");
    const blocked = await withProjectsRegistryLock({
      lockPath: join(spec.stateDir, `${spec.name}.lock`),
      label: "test holder",
      run: () =>
        releaseSharedHostHelper({ spec, holder: "branch-a", timeoutMs: 300 }),
    });
    expect(blocked).toMatchObject({
      state: "failed",
      reason: "lock-unavailable",
    });
    expect(await isAlive(owned)).toBe(true);
    expect(await readFile(claimFile, "utf8")).toBe(before);
    expect(await releaseSharedHostHelper({ spec, holder: "branch-a" })).toEqual(
      { state: "stopped" }
    );
  },
  TIMEOUT
);

test(
  "an identity answer larger than 4 KiB is not identity: the listener is refused and preserved",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const oversized = await startForeign({
      mode: "oversized",
      port: spec.port,
      home: root,
    });
    const seen = recorder();
    expect(
      await ensureSharedHostHelper({
        spec,
        holder: "branch-a",
        observe: seen.observe,
      })
    ).toMatchObject({ state: "failed", reason: "foreign-listener" });
    expect(seen.events).not.toContain("adopted");
    expect(await readClaim(spec)).toBeNull();
    await Bun.sleep(200);
    expect(oversized.exitCode).toBeNull();
  },
  TIMEOUT
);

test(
  "a stop that cannot be confirmed keeps the claim so the process stays recorded",
  async () => {
    // No real process can portably survive SIGKILL, so the census and signal
    // boundary is simulated: the claimed helper and its child stay in every
    // census whatever is sent to them.
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const birth = "Thu Jan 1 00:00:00 1970";
    const helper = { pid: 4242, parentPid: 1, birth, zombie: false };
    const child = { pid: 4243, parentPid: 4242, birth, zombie: false };
    const self = {
      pid: process.pid,
      parentPid: process.ppid,
      birth,
      zombie: false,
    };
    await writeClaimFile(spec, {
      version: 1,
      helper: spec.name,
      port: spec.port,
      ownership: "owned",
      phase: "ready",
      pid: helper.pid,
      birth,
      holders: ["branch-a"],
    });
    const signals: [NodeJS.Signals, number[]][] = [];
    const processes: SharedHostProcesses = {
      census: async () => [self, helper, child],
      signalTree: async (tree, signal) => {
        signals.push([signal, tree.map((row) => row.pid)]);
      },
    };
    expect(
      await releaseSharedHostHelper({
        spec,
        holder: "branch-a",
        graceMs: 100,
        processes,
      })
    ).toEqual({ state: "stop-unconfirmed" });
    // TERM, then KILL, each to the whole captured tree and nothing else.
    expect(signals).toEqual([
      ["SIGTERM", [helper.pid, child.pid]],
      ["SIGKILL", [helper.pid, child.pid]],
    ]);
    // The claim keeps the exact process recorded, now with no holders.
    expect(await readClaim(spec)).toEqual({
      version: 1,
      helper: spec.name,
      port: spec.port,
      ownership: "owned",
      phase: "ready",
      pid: helper.pid,
      birth,
      holders: [],
    });
  },
  TIMEOUT
);

test(
  "an exited helper its parent has not reaped yet is stopped, not unconfirmed",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    // The starter stays alive and is then frozen, so the helper it spawned
    // cannot be reaped: once it exits on SIGTERM it is a zombie in the census.
    const starter = startStarter({ spec, holder: "branch-a", linger: true });
    expect(await starterResult(starter)).toMatchObject({
      state: "ready",
      ownership: "owned",
    });
    const owned = await trackClaimedHelper(spec);
    // process.kill, not Subprocess.kill: Bun 1.4.2 on macOS delivers SIGCONT
    // for Subprocess.kill("SIGSTOP"), which would leave the starter running.
    process.kill(starter.proc.pid, "SIGSTOP");
    try {
      expect(
        await releaseSharedHostHelper({
          spec,
          holder: "branch-a",
          graceMs: 1000,
        })
      ).toEqual({ state: "stopped" });
      expect(await readClaim(spec)).toBeNull();
      // The helper really is an unreaped zombie, so this run exercised the
      // zombie path rather than an ordinary reaped exit.
      const row = (await census()).find(
        (entry) => entry.pid === owned.pid && entry.birth === owned.birth
      );
      expect(row).toMatchObject({ parentPid: starter.proc.pid, zombie: true });
      // The fixtures read liveness by the same rule: this zombie is not alive.
      // A zombie-blind check here is the HACK-1336 Linux false failure.
      expect(await isAlive(owned)).toBe(false);
      expect(await isPresent(owned)).toBe(true);
    } finally {
      process.kill(starter.proc.pid, "SIGCONT");
    }
    expect(await waitReaped(owned)).toBe(true);
  },
  TIMEOUT
);

test(
  "an observer error is rethrown after the waiting gate is closed and its claim removed",
  async () => {
    const root = await scratch();
    const spec = specFor({ root, port: freePort() });
    const children = async () =>
      (await census())
        .filter((row) => row.parentPid === process.pid)
        .map((row) => ({ pid: row.pid, birth: row.birth }));
    const before = new Set((await children()).map((row) => row.pid));
    let gates: { pid: number; birth: string }[] = [];
    const failure = new Error("observer failed on purpose");
    await expect(
      ensureSharedHostHelper({
        spec,
        holder: "branch-a",
        observe: async (event) => {
          if (event === "spawned") {
            // Each census sees its own short-lived `ps` child; the gate is
            // the new child present in two consecutive censuses.
            const first = await children();
            const second = await children();
            gates = first.filter(
              (row) =>
                !before.has(row.pid) &&
                second.some(
                  (entry) => entry.pid === row.pid && entry.birth === row.birth
                )
            );
            claimedHelpers.push(...gates);
            throw failure;
          }
        },
      })
    ).rejects.toBe(failure);
    expect(gates.length).toBeGreaterThan(0);
    for (const gate of gates) {
      expect(await waitGone(gate)).toBe(true);
    }
    expect(await readClaim(spec)).toBeNull();
  },
  TIMEOUT
);

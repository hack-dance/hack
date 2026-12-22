import { afterEach, expect, test } from "bun:test";
import {
  link,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  readProcessIdentities,
  selectProcessTree,
  signalVerifiedProcessTree,
} from "../src/lib/process-tree.ts";
import { readProjectConfig } from "../src/lib/project.ts";
import {
  buildSharedHelperSpec,
  captureSharedHelperShutdownGeneration,
  createSharedHelperSessionOwnership,
  directStopMarker,
  markSharedHelperInstanceStopping,
  type ProjectSharedHelperConfig,
  parseProjectSharedHelpers,
  releaseProjectSharedHelpers,
  resolveSharedHelperHolder,
  resolveSharedHelperStateDir,
  SharedHelperStartError,
  SharedHelperSupersededError,
  selectDirectHelperStop,
  startProjectSharedHelpers,
} from "../src/lib/project-shared-helpers.ts";
import { withProjectsRegistryLock } from "../src/lib/projects-registry-lock.ts";
import {
  isSharedHostProcessRunning,
  parseSharedHostClaim,
} from "../src/lib/shared-host-lifecycle.ts";

/**
 * Project wiring for lifecycle.sharedHelpers. Two Compose projects
 * (`demo--branch-a`, `demo--branch-b`) stand in for two branches; the helper
 * is the portable fixture from tests/fixtures/shared-host-helper.ts. The CLI
 * path (`hack up`/`down` on two branches) is the e2e scenario
 * tests/e2e/scenarios/shared-host-helpers.ts.
 */

const HELPER = resolve(import.meta.dir, "fixtures/shared-host-helper.ts");
const TIMEOUT = 30_000;
const BRANCH_A = "demo--branch-a";
const BRANCH_B = "demo--branch-b";
const UPSTREAM_A = "https://issuer.branch-a.test";

const roots: string[] = [];
const foreign: Bun.Subprocess<"ignore", "pipe", "ignore">[] = [];

afterEach(async () => {
  for (const proc of foreign.splice(0)) {
    proc.kill("SIGKILL");
    await proc.exited;
  }
  // Reap any owned helper through birth-verified primitives, not the code
  // under test, so a failing run cannot leak fixture processes.
  const census = await readProcessIdentities();
  for (const root of roots) {
    for (const name of ["issuer-bridge", "second-bridge"]) {
      for (const claimPath of await claimFiles(root, name)) {
        const text = await readFile(claimPath, "utf8").catch(() => null);
        const claim = text === null ? null : parseSharedHostClaim(text);
        if (
          claim?.ownership === "owned" &&
          census.some(
            (row) => row.pid === claim.pid && row.birth === claim.birth
          )
        ) {
          await signalVerifiedProcessTree(
            selectProcessTree(census, claim.pid),
            "SIGKILL"
          );
        }
      }
    }
  }
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function claimFiles(root: string, name: string): Promise<string[]> {
  const dir = join(root, "hack-home", "shared-helpers");
  const entries = await import("node:fs/promises")
    .then((fs) => fs.readdir(dir))
    .catch(() => [] as string[]);
  return entries
    .filter((entry) => entry.startsWith(`${name}-`))
    .map((entry) => join(dir, entry, `${name}.claim.json`));
}

async function scratch(): Promise<string> {
  const root = await mkdtemp(join(tmpdir(), "hack-project-shared-"));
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

function helperConfig(opts: {
  readonly port: number;
  readonly name?: string;
  readonly mode?: "identity" | "placeholder";
  readonly upstream?: string;
  readonly readyTimeoutMs?: number;
}): ProjectSharedHelperConfig {
  const name = opts.name ?? "issuer-bridge";
  const upstream = opts.upstream ?? UPSTREAM_A;
  return {
    name,
    enabled: true,
    command: [
      process.execPath,
      HELPER,
      opts.mode ?? "identity",
      String(opts.port),
      name,
      upstream,
    ],
    port: opts.port,
    identityPath: "/__hack/identity",
    upstream,
    env: ["HOME"],
    readyTimeoutMs: opts.readyTimeoutMs ?? 10_000,
  };
}

function context(root: string) {
  return {
    projectRoot: root,
    env: {},
    hackDir: join(root, "hack-home"),
    // HOME is the scratch root: the fixture exits once it is removed.
    processEnv: { PATH: process.env.PATH ?? "/usr/bin:/bin", HOME: root },
  };
}

async function readHelperClaim(
  root: string,
  helper: ProjectSharedHelperConfig
) {
  const text = await readFile(
    join(
      resolveSharedHelperStateDir({
        hackDir: join(root, "hack-home"),
        name: helper.name,
        port: helper.port,
      }),
      `${helper.name}.claim.json`
    ),
    "utf8"
  ).catch(() => null);
  return text === null ? null : parseSharedHostClaim(text);
}

async function ownedIdentity(root: string, helper: ProjectSharedHelperConfig) {
  const claim = await readHelperClaim(root, helper);
  if (claim?.ownership !== "owned") {
    throw new Error(
      `expected an owned claim; observed ${claim?.ownership ?? "missing"}`
    );
  }
  return { pid: claim.pid, birth: claim.birth };
}

async function isAlive(identity: { pid: number; birth: string }) {
  return isSharedHostProcessRunning(await readProcessIdentities(), identity);
}

async function startForeign(opts: {
  readonly root: string;
  readonly mode: "identity" | "tcp";
  readonly port: number;
  readonly upstream?: string;
}) {
  const proc = Bun.spawn(
    [
      process.execPath,
      HELPER,
      opts.mode,
      String(opts.port),
      "issuer-bridge",
      opts.upstream ?? UPSTREAM_A,
    ],
    {
      env: { PATH: process.env.PATH ?? "/usr/bin:/bin", HOME: opts.root },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
    }
  );
  foreign.push(proc);
  const reader = proc.stdout.getReader();
  let text = "";
  while (!text.includes("listening")) {
    const { done, value } = await reader.read();
    if (done) {
      throw new Error("foreign fixture exited before listening");
    }
    text += new TextDecoder().decode(value);
  }
  reader.releaseLock();
  const identity = (await readProcessIdentities()).find(
    (row) => row.pid === proc.pid
  );
  if (!identity) {
    throw new Error("foreign fixture not in census");
  }
  return { proc, identity: { pid: identity.pid, birth: identity.birth } };
}

async function served(port: number): Promise<string> {
  return await (await fetch(`http://127.0.0.1:${port}/`)).text();
}

test("parses a minimal shared helper with defaults", () => {
  expect(
    parseProjectSharedHelpers([
      {
        name: "issuer-bridge",
        command: ["bun", "run", "bridge"],
        port: 4100,
        upstreamEnv: "ISSUER_UPSTREAM",
      },
    ])
  ).toEqual({
    helpers: [
      {
        name: "issuer-bridge",
        enabled: true,
        command: ["bun", "run", "bridge"],
        port: 4100,
        identityPath: "/__hack/identity",
        upstreamEnv: "ISSUER_UPSTREAM",
        env: [],
        readyTimeoutMs: 30_000,
      },
    ],
    errors: [],
  });
  expect(parseProjectSharedHelpers(undefined)).toEqual({ errors: [] });
});

test("refuses invalid shared helper entries instead of skipping them", () => {
  const base = {
    name: "issuer-bridge",
    command: ["bridge"],
    port: 4100,
    upstream: "https://issuer.test",
  };
  const cases: readonly [unknown, string][] = [
    [{}, "must be an array"],
    [[{ ...base, command: "bun run bridge" }], "argv, not a shell string"],
    [[{ ...base, upstreamEnv: "X" }], "exactly one of upstream"],
    [[{ ...base, upstream: undefined }], "exactly one of upstream"],
    [[{ ...base, singleton: { ports: [1] } }], 'unknown key "singleton"'],
    [[{ ...base, name: "../escape" }], ".name must match"],
    [[{ ...base, port: 70_000 }], ".port must be"],
    [[{ ...base, env: ["NOT-A-NAME"] }], ".env must be"],
    [[{ ...base, identityPath: "identity" }], ".identityPath must be"],
    [[{ ...base, readyTimeoutMs: 0 }], ".readyTimeoutMs must be"],
    [[base, { ...base, port: 4101 }], 'duplicates "issuer-bridge"'],
    [[base, { ...base, name: "other" }], ".port duplicates 4100"],
  ];
  for (const [value, message] of cases) {
    const parsed = parseProjectSharedHelpers(value);
    expect(parsed.helpers).toBeUndefined();
    expect(parsed.errors.join(" ")).toContain(message);
  }
});

test("an invalid sharedHelpers entry is a project config parse error", async () => {
  const root = await scratch();
  await mkdir(join(root, ".hack"), { recursive: true });
  await writeFile(
    join(root, ".hack", "hack.config.json"),
    JSON.stringify({
      name: "demo",
      lifecycle: {
        sharedHelpers: [{ name: "issuer-bridge", command: "bridge", port: 1 }],
      },
    })
  );
  const cfg = await readProjectConfig({
    projectRoot: root,
    projectDir: join(root, ".hack"),
  } as Parameters<typeof readProjectConfig>[0]);
  expect(cfg.parseError).toContain("lifecycle.sharedHelpers[0].command");
  expect(cfg.lifecycle?.sharedHelpers).toBeUndefined();
});

test("the claim directory depends on helper and port only; the holder is the compose project", () => {
  const dir = resolveSharedHelperStateDir({
    hackDir: "/h",
    name: "issuer-bridge",
    port: 4100,
  });
  expect(dir).toBe("/h/shared-helpers/issuer-bridge-4100");
  expect(resolveSharedHelperHolder(BRANCH_A)).toBe(BRANCH_A);
  expect(() => resolveSharedHelperHolder("demo/branch a")).toThrow(
    "Compose project name"
  );
});

test("the helper gets PATH and only its listed env; upstreamEnv reads lifecycle env first", () => {
  const spec = buildSharedHelperSpec({
    helper: {
      ...helperConfig({ port: 4100 }),
      upstream: undefined,
      upstreamEnv: "ISSUER_UPSTREAM",
      env: ["ISSUER_TOKEN"],
    },
    projectRoot: "/repo",
    env: { ISSUER_UPSTREAM: "https://lifecycle.test", ISSUER_TOKEN: "t" },
    processEnv: {
      PATH: "/bin",
      ISSUER_UPSTREAM: "https://process.test",
      RUNNER_ONLY: "x",
    },
    hackDir: "/h",
  });
  expect(spec.env).toEqual({ PATH: "/bin", ISSUER_TOKEN: "t" });
  expect(spec.expected).toEqual({
    helper: "issuer-bridge",
    upstream: "https://lifecycle.test",
  });
  expect(spec.stateDir).toBe("/h/shared-helpers/issuer-bridge-4100");
  expect(() =>
    buildSharedHelperSpec({
      helper: { ...helperConfig({ port: 4100 }), env: ["MISSING_NAME"] },
      projectRoot: "/repo",
      env: {},
      processEnv: { PATH: "/bin" },
    })
  ).toThrow("lists env MISSING_NAME, but it is not set");
});

test(
  "two branches share one owned helper; the last branch release stops it",
  async () => {
    const root = await scratch();
    const helper = helperConfig({ port: freePort() });
    const a = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    expect(a.started[0]?.result).toMatchObject({
      state: "ready",
      ownership: "owned",
      spawned: true,
      holderAdded: true,
    });
    const owned = await ownedIdentity(root, helper);
    const b = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_B,
    });
    expect(b.started[0]?.result).toMatchObject({
      state: "ready",
      ownership: "owned",
      spawned: false,
      pid: owned.pid,
    });
    expect(await served(helper.port)).toBe(`served:${UPSTREAM_A}`);
    expect((await readHelperClaim(root, helper))?.holders).toEqual([
      BRANCH_A,
      BRANCH_B,
    ]);

    const releaseA = await releaseProjectSharedHelpers({
      helpers: [helper],
      composeProject: BRANCH_A,
      hackDir: join(root, "hack-home"),
    });
    expect(releaseA.map((entry) => entry.result.state)).toEqual(["retained"]);
    expect(await isAlive(owned)).toBe(true);
    expect(await served(helper.port)).toBe(`served:${UPSTREAM_A}`);

    const releaseB = await releaseProjectSharedHelpers({
      helpers: [helper],
      composeProject: BRANCH_B,
      hackDir: join(root, "hack-home"),
    });
    expect(releaseB.map((entry) => entry.result.state)).toEqual(["stopped"]);
    expect(await isAlive(owned)).toBe(false);
    expect(await readHelperClaim(root, helper)).toBeNull();
  },
  TIMEOUT
);

test(
  "a later helper's failure rolls back only the holders this run added; foreign listeners survive",
  async () => {
    const root = await scratch();
    const first = helperConfig({ port: freePort() });

    // Branch A already holds the first helper from an earlier successful up.
    await startProjectSharedHelpers({
      ...context(root),
      helpers: [first],
      composeProject: BRANCH_A,
    });
    const owned = await ownedIdentity(root, first);

    // Keep the first port bound while selecting the second: two closed bind
    // probes can return the same port, making the foreign fixture look adoptable.
    const second = helperConfig({
      port: freePort(),
      name: "second-bridge",
    });
    expect(second.port).not.toBe(first.port);
    // The second port is held by a different helper kind (foreign).
    const other = await startForeign({
      root,
      mode: "identity",
      port: second.port,
    });

    // Branch B's up acquires the first helper, then the second is refused:
    // B's new holder on the first helper is rolled back.
    const failedUp = startProjectSharedHelpers({
      ...context(root),
      helpers: [first, second],
      composeProject: BRANCH_B,
    });
    await expect(failedUp).rejects.toBeInstanceOf(SharedHelperStartError);
    await expect(failedUp).rejects.toThrow("(foreign-listener)");
    expect((await readHelperClaim(root, first))?.holders).toEqual([BRANCH_A]);
    expect(await isAlive(owned)).toBe(true);
    expect(await isAlive(other.identity)).toBe(true);

    // Branch A re-runs up with the same failure: its rollback must not drop
    // the holder its earlier up recorded, so the helper keeps running.
    await expect(
      startProjectSharedHelpers({
        ...context(root),
        helpers: [first, second],
        composeProject: BRANCH_A,
      })
    ).rejects.toThrow("(foreign-listener)");
    expect((await readHelperClaim(root, first))?.holders).toEqual([BRANCH_A]);
    expect(await isAlive(owned)).toBe(true);
    expect(await isAlive(other.identity)).toBe(true);
    expect(await served(first.port)).toBe(`served:${UPSTREAM_A}`);
  },
  TIMEOUT
);

test(
  "wrong upstream and a foreign port fail the start, spawn nothing and leave the listener running",
  async () => {
    const root = await scratch();
    const wrongPort = freePort();
    const wrong = await startForeign({
      root,
      mode: "identity",
      port: wrongPort,
      upstream: "https://issuer.branch-b.test",
    });
    await expect(
      startProjectSharedHelpers({
        ...context(root),
        helpers: [helperConfig({ port: wrongPort })],
        composeProject: BRANCH_A,
      })
    ).rejects.toThrow("(wrong-upstream)");
    expect(await isAlive(wrong.identity)).toBe(true);
    expect(await served(wrongPort)).toBe("served:https://issuer.branch-b.test");

    const tcpPort = freePort();
    const tcp = await startForeign({ root, mode: "tcp", port: tcpPort });
    const error = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helperConfig({ port: tcpPort, readyTimeoutMs: 3000 })],
      composeProject: BRANCH_A,
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(SharedHelperStartError);
    expect(String(error)).toContain("(foreign-listener)");
    expect(String(error)).not.toContain("branch-b.test");
    expect(await isAlive(tcp.identity)).toBe(true);
    expect(
      await readHelperClaim(root, helperConfig({ port: tcpPort }))
    ).toBeNull();
  },
  TIMEOUT
);

test(
  "a healthy helper started elsewhere is adopted and never stopped by down",
  async () => {
    const root = await scratch();
    const port = freePort();
    const existing = await startForeign({ root, mode: "identity", port });
    const helper = helperConfig({ port });
    const up = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    expect(up.started[0]?.result).toMatchObject({
      state: "ready",
      ownership: "adopted",
    });
    const down = await releaseProjectSharedHelpers({
      helpers: [helper],
      composeProject: BRANCH_A,
      hackDir: join(root, "hack-home"),
    });
    expect(down.map((entry) => entry.result.state)).toEqual([
      "released-adopted",
    ]);
    expect(await isAlive(existing.identity)).toBe(true);
    expect(await served(port)).toBe(`served:${UPSTREAM_A}`);
  },
  TIMEOUT
);

test(
  "shutdown during readiness retry cancels, stops the owned child and leaves no claim",
  async () => {
    const root = await scratch();
    const helper = helperConfig({
      port: freePort(),
      mode: "placeholder",
      readyTimeoutMs: 20_000,
    });
    const controller = new AbortController();
    const pending = startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
      signal: controller.signal,
    });
    let child: { pid: number; birth: string } | null = null;
    const deadline = performance.now() + 10_000;
    while (child === null && performance.now() < deadline) {
      const claim = await readHelperClaim(root, helper);
      if (claim?.ownership === "owned") {
        child = { pid: claim.pid, birth: claim.birth };
      }
      await Bun.sleep(50);
    }
    if (child === null) {
      throw new Error("the placeholder was never claimed");
    }
    await Bun.sleep(300);
    controller.abort();
    await expect(pending).rejects.toThrow("(cancelled)");
    expect(await isAlive(child)).toBe(false);
    expect(await readHelperClaim(root, helper)).toBeNull();
  },
  TIMEOUT
);

test("a disabled helper starts nothing and down still releases a recorded holder", async () => {
  const root = await scratch();
  const helper = { ...helperConfig({ port: freePort() }), enabled: false };
  const up = await startProjectSharedHelpers({
    ...context(root),
    helpers: [helper],
    composeProject: BRANCH_A,
  });
  expect(up.started[0]?.result).toEqual({
    state: "disabled",
    ownership: "disabled",
  });
  expect(await readHelperClaim(root, helper)).toBeNull();
  const down = await releaseProjectSharedHelpers({
    helpers: [helper],
    composeProject: BRANCH_A,
    hackDir: join(root, "hack-home"),
  });
  expect(down.map((entry) => entry.result.state)).toEqual(["absent"]);
});

test(
  "an overlapping start of the same instance is never revoked by the earlier run's rollback",
  async () => {
    const root = await scratch();
    const helper = helperConfig({ port: freePort() });
    // Run 1 adds the holder; run 2 of the same instance reuses it.
    const first = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    const owned = await ownedIdentity(root, helper);
    const second = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    expect(second.started[0]?.result).toMatchObject({
      state: "ready",
      holderAdded: false,
    });
    // Run 1 then fails later (Compose): its rollback must not stop the
    // helper under run 2.
    expect(await first.rollback()).toEqual([]);
    expect(await isAlive(owned)).toBe(true);
    expect((await readHelperClaim(root, helper))?.holders).toEqual([BRANCH_A]);
    expect(await served(helper.port)).toBe(`served:${UPSTREAM_A}`);
    // Without a newer start, a rollback releases what its run added.
    await releaseProjectSharedHelpers({
      helpers: [helper],
      composeProject: BRANCH_A,
      hackDir: join(root, "hack-home"),
    });
    const fresh = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    const freshOwned = await ownedIdentity(root, helper);
    expect((await fresh.rollback()).map((entry) => entry.result.state)).toEqual(
      ["stopped"]
    );
    expect(await isAlive(freshOwned)).toBe(false);
  },
  TIMEOUT
);

test("a disabled helper needs none of its runtime env", async () => {
  const root = await scratch();
  const helper: ProjectSharedHelperConfig = {
    ...helperConfig({ port: freePort() }),
    enabled: false,
    upstream: undefined,
    upstreamEnv: "UNSET_ISSUER_UPSTREAM",
    env: ["UNSET_ISSUER_TOKEN"],
  };
  const up = await startProjectSharedHelpers({
    ...context(root),
    helpers: [helper],
    composeProject: BRANCH_A,
  });
  expect(up.started[0]?.result).toEqual({
    state: "disabled",
    ownership: "disabled",
  });
});

test(
  "a signal anywhere in a guarded start runs its cleanup, then is re-raised",
  async () => {
    const root = await scratch();
    const script = join(root, "guard.ts");
    const marker = join(root, "cleaned");
    const module = resolve(
      import.meta.dir,
      "../src/lib/project-shared-helpers.ts"
    );
    await writeFile(
      script,
      `import { writeFileSync } from "node:fs";
import { withTerminationAbort } from ${JSON.stringify(module)};
await withTerminationAbort(
  async () => {
    // A step that does not watch the abort signal, like mux session setup.
    console.log("running");
    await Bun.sleep(1500);
  },
  { onSignalled: async () => writeFileSync(${JSON.stringify(marker)}, "yes") }
);
console.log("not reached");
`
    );
    const proc = Bun.spawn([process.execPath, script], {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
    });
    const reader = proc.stdout.getReader();
    let text = "";
    while (!text.includes("running")) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      text += new TextDecoder().decode(value);
    }
    reader.releaseLock();
    proc.kill("SIGTERM");
    expect(await proc.exited).toBe(143);
    expect(await readFile(marker, "utf8")).toBe("yes");
  },
  TIMEOUT
);

test(
  "a release waits for a start of the same instance, so up and down never split the helper set",
  async () => {
    const root = await scratch();
    const first = helperConfig({ port: freePort() });
    const second = helperConfig({ port: freePort(), name: "second-bridge" });
    // Pause the start between its two helpers (the report hook is awaited).
    let resume = (): void => undefined;
    const paused = new Promise<void>((resolvePause) => {
      resume = resolvePause;
    });
    let reachedPause = (): void => undefined;
    const atPause = new Promise<void>((resolveAt) => {
      reachedPause = resolveAt;
    });
    const start = startProjectSharedHelpers({
      ...context(root),
      helpers: [first, second],
      composeProject: BRANCH_A,
      report: async (record) => {
        if (record.name === first.name) {
          reachedPause();
          await paused;
        }
      },
    });
    await atPause;
    const firstHelper = await ownedIdentity(root, first);
    let released = false;
    const release = releaseProjectSharedHelpers({
      helpers: [first, second],
      composeProject: BRANCH_A,
      hackDir: join(root, "hack-home"),
    }).then((result) => {
      released = true;
      return result;
    });
    await Bun.sleep(500);
    // The release must not run inside the start: it waits for the instance.
    expect(released).toBe(false);
    expect(await isAlive(firstHelper)).toBe(true);
    resume();
    await start;
    const secondHelper = await ownedIdentity(root, second);
    expect((await release).map((entry) => entry.result.state).sort()).toEqual([
      "stopped",
      "stopped",
    ]);
    // Never split: both helpers end up stopped together.
    expect(await isAlive(firstHelper)).toBe(false);
    expect(await isAlive(secondHelper)).toBe(false);
  },
  TIMEOUT
);

test(
  "a down that marks the instance stopping, or releases it, supersedes an in-flight start",
  async () => {
    const root = await scratch();
    const helper = helperConfig({ port: freePort() });
    const hackDir = join(root, "hack-home");
    const up = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    await up.assertCurrent();
    expect(
      await markSharedHelperInstanceStopping({
        helpers: [helper],
        composeProject: BRANCH_A,
        hackDir,
      })
    ).toBe(true);
    const error = await up.assertCurrent().catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(SharedHelperSupersededError);
    expect(String(error)).toContain("before launching services");
    // The superseded start's rollback must not release: the down owns it.
    expect(await up.rollback()).toEqual([]);

    // A release without a prior mark (down that skipped marking) also
    // supersedes, and the after-start check names started services.
    const again = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    await releaseProjectSharedHelpers({
      helpers: [helper],
      composeProject: BRANCH_A,
      hackDir,
    });
    const after = await again
      .assertCurrent({ servicesStarted: true })
      .catch((caught: unknown) => caught);
    expect(after).toBeInstanceOf(SharedHelperSupersededError);
    expect(String(after)).toContain("while its services started");
    expect(await readHelperClaim(root, helper)).toBeNull();
  },
  TIMEOUT
);

test(
  "a down interrupted between its generation and operation-record writes still keeps a post-start rollback from releasing",
  async () => {
    const root = await scratch();
    const helper = helperConfig({ port: freePort() });
    const hackDir = join(root, "hack-home");
    const up = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    await up.assertCurrent();
    const owned = await ownedIdentity(root, helper);
    // The containers started; then a down published only its new shutdown
    // generation and died before replacing the operation record.
    const instanceDir = join(hackDir, "shared-helpers", ".instances");
    const holder = resolveSharedHelperHolder(BRANCH_A);
    await writeFile(
      join(instanceDir, `${holder}.shutdown-generation`),
      "interrupted-down\n"
    );
    const error = await up
      .assertCurrent({ servicesStarted: true })
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(SharedHelperSupersededError);
    // The superseded start's cleanup keeps the helper under its containers.
    expect(await up.rollback()).toEqual([]);
    expect(await isAlive(owned)).toBe(true);
    expect((await readHelperClaim(root, helper))?.holders).toEqual([holder]);
    // The next down releases it.
    await releaseProjectSharedHelpers({
      helpers: [helper],
      composeProject: BRANCH_A,
      hackDir,
    });
    expect(await isAlive(owned)).toBe(false);
    expect(await readHelperClaim(root, helper)).toBeNull();
  },
  TIMEOUT
);

test(
  "down releases helpers the instance acquired even after their config entry is removed or changed",
  async () => {
    const root = await scratch();
    const hackDir = join(root, "hack-home");
    const original = helperConfig({ port: freePort() });
    await startProjectSharedHelpers({
      ...context(root),
      helpers: [original],
      composeProject: BRANCH_A,
    });
    const owned = await ownedIdentity(root, original);
    // The entry is removed from config: down still releases and stops it.
    const removed = await releaseProjectSharedHelpers({
      helpers: undefined,
      composeProject: BRANCH_A,
      hackDir,
    });
    expect(removed.map((entry) => [entry.name, entry.result.state])).toEqual([
      ["issuer-bridge", "stopped"],
    ]);
    expect(await isAlive(owned)).toBe(false);
    expect(await readHelperClaim(root, original)).toBeNull();

    // The entry's port changes after start: the original port is released.
    await startProjectSharedHelpers({
      ...context(root),
      helpers: [original],
      composeProject: BRANCH_A,
    });
    const ownedAgain = await ownedIdentity(root, original);
    const moved = helperConfig({ port: freePort() });
    const changed = await releaseProjectSharedHelpers({
      helpers: [moved],
      composeProject: BRANCH_A,
      hackDir,
    });
    expect(changed.map((entry) => entry.result.state).sort()).toEqual([
      "absent",
      "stopped",
    ]);
    expect(await isAlive(ownedAgain)).toBe(false);
    expect(await readHelperClaim(root, original)).toBeNull();
    // Nothing is left to release.
    expect(
      await releaseProjectSharedHelpers({
        helpers: undefined,
        composeProject: BRANCH_A,
        hackDir,
      })
    ).toEqual([]);
  },
  TIMEOUT
);

test(
  "a failed release keeps the claim and the acquired record, so the next down retries it",
  async () => {
    const root = await scratch();
    const hackDir = join(root, "hack-home");
    const helper = helperConfig({ port: freePort() });
    await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    const owned = await ownedIdentity(root, helper);
    const claimPath = join(
      resolveSharedHelperStateDir({
        hackDir,
        name: helper.name,
        port: helper.port,
      }),
      `${helper.name}.claim.json`
    );
    const claimText = await readFile(claimPath, "utf8");
    await writeFile(claimPath, "{not json\n", { mode: 0o600 });
    // Config entry removed too: the record alone must carry the retry.
    const failed = await releaseProjectSharedHelpers({
      helpers: undefined,
      composeProject: BRANCH_A,
      hackDir,
    });
    expect(failed.map((entry) => entry.result)).toMatchObject([
      { state: "failed", reason: "claim-invalid" },
    ]);
    expect(await readFile(claimPath, "utf8")).toBe("{not json\n");
    expect(await isAlive(owned)).toBe(true);
    await writeFile(claimPath, claimText, { mode: 0o600 });
    const retried = await releaseProjectSharedHelpers({
      helpers: undefined,
      composeProject: BRANCH_A,
      hackDir,
    });
    expect(retried.map((entry) => entry.result.state)).toEqual(["stopped"]);
    expect(await isAlive(owned)).toBe(false);
  },
  TIMEOUT
);

test(
  "a newer start of the same instance does not supersede an earlier one; a down supersedes both",
  async () => {
    const root = await scratch();
    const helper = helperConfig({ port: freePort() });
    const first = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    const second = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    // The newer start holds the helpers: the earlier start may still launch.
    await first.assertCurrent();
    await first.assertCurrent({ servicesStarted: true });
    await second.assertCurrent();
    expect(
      await markSharedHelperInstanceStopping({
        helpers: [helper],
        composeProject: BRANCH_A,
        hackDir: join(root, "hack-home"),
      })
    ).toBe(true);
    for (const start of [first, second]) {
      expect(
        await start.assertCurrent().catch((caught: unknown) => caught)
      ).toBeInstanceOf(SharedHelperSupersededError);
    }
    await releaseProjectSharedHelpers({
      helpers: [helper],
      composeProject: BRANCH_A,
      hackDir: join(root, "hack-home"),
    });
  },
  TIMEOUT
);

test(
  "with no helper configured, an unreadable record or a held lock still fails the release",
  async () => {
    const root = await scratch();
    const hackDir = join(root, "hack-home");
    const instanceDir = join(hackDir, "shared-helpers", ".instances");
    await mkdir(instanceDir, { recursive: true, mode: 0o700 });
    const record = join(instanceDir, `${BRANCH_A}.acquired.json`);
    await writeFile(record, "{not json\n", { mode: 0o600 });
    // Both "no sharedHelpers key" and an empty list must report it.
    for (const helpers of [undefined, []]) {
      const failed = await releaseProjectSharedHelpers({
        helpers,
        composeProject: BRANCH_A,
        hackDir,
      });
      expect(failed.map((entry) => entry.name)).toEqual(["recorded-helpers"]);
    }
    const unreadable = await releaseProjectSharedHelpers({
      helpers: undefined,
      composeProject: BRANCH_A,
      hackDir,
    });
    expect(unreadable.map((entry) => [entry.name, entry.result])).toEqual([
      [
        "recorded-helpers",
        expect.objectContaining({
          state: "failed",
          reason: "state-unavailable",
        }),
      ],
    ]);
    expect(await readFile(record, "utf8")).toBe("{not json\n");

    await writeFile(
      record,
      `${JSON.stringify([{ name: "issuer-bridge", port: 4100 }])}\n`,
      { mode: 0o600 }
    );
    let releaseLock = (): void => undefined;
    const held = new Promise<void>((resolveHeld) => {
      releaseLock = resolveHeld;
    });
    let acquired = (): void => undefined;
    const isHeld = new Promise<void>((resolveAcquired) => {
      acquired = resolveAcquired;
    });
    const holder = withProjectsRegistryLock({
      lockPath: join(instanceDir, `${BRANCH_A}.lock`),
      run: async () => {
        acquired();
        await held;
      },
    });
    await isHeld;
    const locked = await releaseProjectSharedHelpers({
      helpers: undefined,
      composeProject: BRANCH_A,
      hackDir,
    });
    releaseLock();
    await holder;
    expect(locked.map((entry) => [entry.name, entry.result])).toEqual([
      [
        "recorded-helpers",
        expect.objectContaining({
          state: "failed",
          reason: "lock-unavailable",
        }),
      ],
    ]);
  },
  TIMEOUT
);

test(
  "a start that fails after a down keeps the shutdown in force for an earlier start",
  async () => {
    const root = await scratch();
    const helper = helperConfig({ port: freePort() });
    const hackDir = join(root, "hack-home");
    const earlier = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
    });
    // A down marks the instance stopping and releases its helpers.
    await markSharedHelperInstanceStopping({
      helpers: [helper],
      composeProject: BRANCH_A,
      hackDir,
    });
    await releaseProjectSharedHelpers({
      helpers: [helper],
      composeProject: BRANCH_A,
      hackDir,
    });
    // A later start of the same instance fails before any helper is ready.
    const failing = startProjectSharedHelpers({
      ...context(root),
      helpers: [
        { ...helper, upstream: undefined, upstreamEnv: "UNSET_E2E_UPSTREAM" },
      ],
      composeProject: BRANCH_A,
    });
    await expect(failing).rejects.toThrow("UNSET_E2E_UPSTREAM");
    // The earlier start must still see the shutdown.
    expect(
      await earlier.assertCurrent().catch((caught: unknown) => caught)
    ).toBeInstanceOf(SharedHelperSupersededError);
    expect(await readHelperClaim(root, helper)).toBeNull();
  },
  TIMEOUT
);

test(
  "a start whose operation record cannot be written rolls back its holders",
  async () => {
    const root = await scratch();
    const helper = helperConfig({ port: freePort() });
    const instanceDir = join(root, "hack-home", "shared-helpers", ".instances");
    // A directory where the operation record belongs makes its write fail.
    await mkdir(join(instanceDir, `${BRANCH_A}.operation`), {
      recursive: true,
    });
    await expect(
      startProjectSharedHelpers({
        ...context(root),
        helpers: [helper],
        composeProject: BRANCH_A,
      })
    ).rejects.toThrow();
    // The helper this start spawned was its only holder: it is stopped.
    expect(await readHelperClaim(root, helper)).toBeNull();
    expect(await served(helper.port).catch(() => "")).toBe("");
  },
  TIMEOUT
);

test(
  "a start refuses to grow the acquired record past its limit; down still releases",
  async () => {
    const root = await scratch();
    const hackDir = join(root, "hack-home");
    const instanceDir = join(hackDir, "shared-helpers", ".instances");
    await mkdir(instanceDir, { recursive: true, mode: 0o700 });
    const record = join(instanceDir, `${BRANCH_A}.acquired.json`);
    const full = Array.from({ length: 256 }, (_, index) => ({
      name: `old-helper-${index}`,
      port: 20_000 + index,
    }));
    const fullText = `${JSON.stringify(full)}\n`;
    await writeFile(record, fullText, { mode: 0o600 });
    const helper = helperConfig({ port: freePort() });
    await expect(
      startProjectSharedHelpers({
        ...context(root),
        helpers: [helper],
        composeProject: BRANCH_A,
      })
    ).rejects.toThrow("already records 256 shared helpers");
    expect(await readFile(record, "utf8")).toBe(fullText);
    expect(await readHelperClaim(root, helper)).toBeNull();
    // The record stays readable, so down releases every entry and clears it.
    const released = await releaseProjectSharedHelpers({
      helpers: undefined,
      composeProject: BRANCH_A,
      hackDir,
    });
    expect(released).toHaveLength(256);
    expect(released.every((entry) => entry.result.state === "absent")).toBe(
      true
    );
    expect(await readFile(record, "utf8").catch(() => null)).toBeNull();
  },
  TIMEOUT
);

test(
  "a later successful start does not restore an earlier start after a down, even with a disabled or changed helper",
  async () => {
    const root = await scratch();
    const hackDir = join(root, "hack-home");
    const helper = helperConfig({ port: freePort() });
    for (const later of [
      { ...helper, enabled: false },
      helperConfig({ port: freePort() }),
    ]) {
      const earlier = await startProjectSharedHelpers({
        ...context(root),
        helpers: [helper],
        composeProject: BRANCH_A,
      });
      await markSharedHelperInstanceStopping({
        helpers: [helper],
        composeProject: BRANCH_A,
        hackDir,
      });
      await releaseProjectSharedHelpers({
        helpers: [helper],
        composeProject: BRANCH_A,
        hackDir,
      });
      const newer = await startProjectSharedHelpers({
        ...context(root),
        helpers: [later],
        composeProject: BRANCH_A,
      });
      await newer.assertCurrent();
      expect(
        await earlier.assertCurrent().catch((caught: unknown) => caught)
      ).toBeInstanceOf(SharedHelperSupersededError);
      await releaseProjectSharedHelpers({
        helpers: [later],
        composeProject: BRANCH_A,
        hackDir,
      });
    }
  },
  TIMEOUT
);

function sessionOwnership(root: string, decisionTimeoutMs = 10_000) {
  return createSharedHelperSessionOwnership({
    composeProject: BRANCH_A,
    hackDir: join(root, "hack-home"),
    decisionTimeoutMs,
  });
}

test("a creator's session cleanup runs while the session is its own and is skipped once another start adopts it", async () => {
  const root = await scratch();
  const cleaned: string[] = [];
  const cleanup = (label: string) => () => {
    cleaned.push(label);
    return Promise.resolve();
  };
  const creator = sessionOwnership(root);
  await creator.withLock(() => creator.record("created"));
  expect(await creator.runIfOwned(cleanup("alone"))).toBe("ran");
  // Another start adopts the session: the creator's token would still kill it.
  const adopter = sessionOwnership(root);
  await adopter.withLock(() => adopter.record("adopted"));
  expect(await creator.runIfOwned(cleanup("after-adoption"))).toBe("adopted");
  expect(cleaned).toEqual(["alone"]);
});

test("session ownership follows adoption, not the order starts ensured their helpers", async () => {
  // Codex's sequence: A ensures helpers first, B ensures second and creates
  // the session, A then adopts it and succeeds, and B fails in Compose.
  const root = await scratch();
  const helper = helperConfig({ port: freePort() });
  await startProjectSharedHelpers({
    ...context(root),
    helpers: [helper],
    composeProject: BRANCH_A,
  });
  await startProjectSharedHelpers({
    ...context(root),
    helpers: [helper],
    composeProject: BRANCH_A,
  });
  const b = sessionOwnership(root);
  const a = sessionOwnership(root);
  await b.withLock(() => b.record("created"));
  await a.withLock(() => a.record("adopted"));
  let killed = false;
  expect(
    await b.runIfOwned(() => {
      killed = true;
      return Promise.resolve();
    })
  ).toBe("adopted");
  expect(killed).toBe(false);
  await releaseProjectSharedHelpers({
    helpers: [helper],
    composeProject: BRANCH_A,
    hackDir: join(root, "hack-home"),
  });
});

test("a creator's cleanup waits for an adoption decision in progress and then keeps the session", async () => {
  const root = await scratch();
  const creator = sessionOwnership(root);
  await creator.withLock(() => creator.record("created"));
  const adopter = sessionOwnership(root);
  let finishDecision = (): void => undefined;
  const deciding = new Promise<void>((resolveDecision) => {
    finishDecision = resolveDecision;
  });
  let inDecision = (): void => undefined;
  const decisionStarted = new Promise<void>((resolveStarted) => {
    inDecision = resolveStarted;
  });
  // The adopter has inspected the live session and is deciding to adopt it.
  const adoption = adopter.withLock(async () => {
    inDecision();
    await deciding;
    await adopter.record("adopted");
  });
  await decisionStarted;
  let killed = false;
  const cleanup = creator.runIfOwned(() => {
    killed = true;
    return Promise.resolve();
  });
  await Bun.sleep(200);
  expect(killed).toBe(false);
  finishDecision();
  await adoption;
  expect(await cleanup).toBe("adopted");
  expect(killed).toBe(false);
});

test(
  "when the instance lock outlasts the cleanup timeout, a creator keeps the session another start may have adopted",
  async () => {
    const root = await scratch();
    const hackDir = join(root, "hack-home");
    const creator = sessionOwnership(root);
    await creator.withLock(() => creator.record("created"));
    // Another start adopted the session and succeeded.
    const adopter = sessionOwnership(root);
    await adopter.withLock(() => adopter.record("adopted"));
    // A third start holds the instance lock (as a slow helper ensure would)
    // for longer than the cleanup's lock timeout.
    let releaseLock = (): void => undefined;
    const held = new Promise<void>((resolveHeld) => {
      releaseLock = resolveHeld;
    });
    let acquired = (): void => undefined;
    const isHeld = new Promise<void>((resolveAcquired) => {
      acquired = resolveAcquired;
    });
    const lockHolder = withProjectsRegistryLock({
      lockPath: join(
        hackDir,
        "shared-helpers",
        ".instances",
        `${BRANCH_A}.lock`
      ),
      run: async () => {
        acquired();
        await held;
      },
    });
    await isHeld;
    let cleaned = false;
    const outcome = await creator.runIfOwned(() => {
      cleaned = true;
      return Promise.resolve();
    });
    releaseLock();
    await lockHolder;
    expect(outcome).toBe("undecidable");
    expect(cleaned).toBe(false);
  },
  TIMEOUT
);

test(
  "a down during an operation's preparation hooks supersedes it before any helper starts",
  async () => {
    const root = await scratch();
    const hackDir = join(root, "hack-home");
    const helper = helperConfig({ port: freePort() });
    // Captured when the operation begins, before its up.before hooks.
    const captured = await captureSharedHelperShutdownGeneration({
      composeProject: BRANCH_A,
      hackDir,
    });
    // A down completes while the hooks run.
    await markSharedHelperInstanceStopping({
      helpers: [helper],
      composeProject: BRANCH_A,
      hackDir,
    });
    await releaseProjectSharedHelpers({
      helpers: [helper],
      composeProject: BRANCH_A,
      hackDir,
    });
    const error = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
      shutdownGeneration: captured,
    }).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(SharedHelperSupersededError);
    expect(await readHelperClaim(root, helper)).toBeNull();
    // A start that captures after the down proceeds normally.
    const fresh = await startProjectSharedHelpers({
      ...context(root),
      helpers: [helper],
      composeProject: BRANCH_A,
      shutdownGeneration: await captureSharedHelperShutdownGeneration({
        composeProject: BRANCH_A,
        hackDir,
      }),
    });
    await fresh.assertCurrent();
    await releaseProjectSharedHelpers({
      helpers: [helper],
      composeProject: BRANCH_A,
      hackDir,
    });
  },
  TIMEOUT
);

test("Direct helper shutdown binds the Rust CLI's ordered ledger, session, generation and owner", () => {
  const inputs = {
    run: "run",
    owner: "owner",
    holder: "lab",
    generation: "generation",
    epoch: "session",
    acquired: [
      { name: "tools", port: 8000 },
      { name: "preview", port: 1234 },
    ],
  };
  const marker = directStopMarker(inputs);
  expect(marker).toBe(
    "stopping:direct-v1:629088847356c4c2d99b6e9d86a0388bc295756c4c4cc9fff28e38ed92123a03"
  );
  for (const change of [
    { run: "other" },
    { owner: "other" },
    { holder: "other" },
    { generation: "other" },
    { epoch: null },
    { acquired: [...inputs.acquired].reverse() },
  ]) {
    expect(directStopMarker({ ...inputs, ...change })).not.toBe(marker);
  }
});

test(
  "Direct releases a helper through a symlinked home and refuses a retargeted home",
  async () => {
    const root = await scratch();
    const home = context(root);
    const hackDir = join(root, "home-alias");
    await mkdir(home.hackDir, { mode: 0o700 });
    await symlink(home.hackDir, hackDir);
    const helper = helperConfig({ port: freePort() });
    const args = {
      ...home,
      hackDir,
      composeProject: BRANCH_A,
      helpers: [helper],
    };
    await startProjectSharedHelpers(args);
    const process = await ownedIdentity(root, helper);
    const selection = await selectDirectHelperStop({
      ...args,
      run: "run",
      owner: "owner",
    });
    if (!selection) {
      throw new Error("missing helper state");
    }
    const valid = async () => {};
    await selection.mark(valid);
    await rm(hackDir);
    await symlink(root, hackDir);
    await expect(selection.release(valid)).rejects.toThrow("ownership changed");
    expect(await isAlive(process)).toBe(true);
    await rm(hackDir);
    await symlink(home.hackDir, hackDir);
    expect((await selection.release(valid))[0]?.result.state).toBe("stopped");
    expect(await isAlive(process)).toBe(false);
    expect(await readHelperClaim(root, helper)).toBeNull();
  },
  TIMEOUT
);

test(
  "Direct release retries the recorded claims after a partial failure without adopting changed config",
  async () => {
    const root = await realpath(await scratch());
    const a = helperConfig({ port: freePort() });
    const args = { ...context(root), composeProject: BRANCH_A };
    await startProjectSharedHelpers({ ...args, helpers: [a] });
    const b = helperConfig({ name: "second-bridge", port: freePort() });
    await startProjectSharedHelpers({ ...args, helpers: [a, b] });
    const first = await ownedIdentity(root, a);
    const second = await ownedIdentity(root, b);
    const stop = { ...args, run: "run", owner: "owner" };
    const selection = await selectDirectHelperStop(stop);
    if (!selection) {
      throw new Error("missing helper state");
    }
    const valid = async () => {};
    await selection.mark(valid);
    expect(selection.pending()).toBe(true);
    const firstClaim = join(
      resolveSharedHelperStateDir({ ...args, ...a }),
      `${a.name}.claim.json`
    );
    const alias = join(root, "first-claim");
    await link(firstClaim, alias);
    await expect(selection.release(valid)).rejects.toThrow(
      "release incomplete"
    );
    expect(await isAlive(first)).toBe(true);
    expect(await isAlive(second)).toBe(false);
    expect(await readHelperClaim(root, b)).toBeNull();
    await rm(alias);
    const changed = await selectDirectHelperStop({ ...stop, run: "foreign" });
    expect(() => changed?.pending()).toThrow("ownership changed");
    const retry = await selectDirectHelperStop({
      ...stop,
      helpers: [helperConfig({ name: "replacement", port: freePort() })],
    });
    expect(retry?.pending()).toBe(true);
    expect(
      (await retry?.release(valid))?.map((entry) => entry.result.state)
    ).toEqual(["absent", "stopped"]);
    expect(await isAlive(first)).toBe(false);
    expect(await readHelperClaim(root, a)).toBeNull();
    expect(await selectDirectHelperStop(stop)).toBeUndefined();
    await expect(selection.release(valid)).rejects.toThrow("ownership changed");
  },
  TIMEOUT
);

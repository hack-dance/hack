import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { DEFAULT_INGRESS_NETWORK } from "../src/constants.ts";
import {
  dockerDaemonIdentityFingerprint,
  dockerEngineSelectionFingerprint,
  isDockerTransportName,
} from "../src/lib/docker-helper-environment.ts";
import { openNativeComposeGenerationStore } from "../src/lib/native-compose-generation.ts";
import { renderNativeCompose } from "../src/lib/native-compose-renderer.ts";
import { openNativeComposeRouteClaims } from "../src/lib/native-compose-route-claims.ts";
import {
  prepareNativeComposeRouteOwner,
  readNativeComposeRouteMetadata,
} from "../src/lib/native-compose-route-owner.ts";
import type { NativeRoutingResolution } from "../src/lib/native-routing-plan-protocol.ts";
import { createMcpServer } from "../src/mcp/server.ts";
import { composeFixture } from "./helpers/native-compose.ts";
import { mkdirOwnedFixture } from "./helpers/owned-fixture.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const roots: string[] = [];
const children: Bun.Subprocess<"ignore", "pipe", "pipe">[] = [];
afterEach(async () => {
  for (const child of children.splice(0)) {
    if (child.exitCode === null) {
      child.kill("SIGKILL");
    }
    await child.exited;
  }
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

// A daemon ID is required even for an unrouted project. The global network
// inspection, not that ID, distinguishes a proxy read from a daemon check.
const fixtureIdentity = `
if (JSON.stringify(args)===JSON.stringify(["info","--format","{{json .ID}}"])) {
  console.log(JSON.stringify("fixture-engine:1"));process.exit(0);
}
`;
const ingressRead = `args[0]==="network" && args[1]==="inspect" && args.at(-1)===${JSON.stringify(DEFAULT_INGRESS_NETWORK)}`;

async function fixtureEngine(root: string, launchId: string) {
  // The fingerprint helper overlays its input on the launcher. Mirror the
  // isolated client used by the child, even if the test runner uses Docker.
  const cleared = Object.fromEntries(
    Object.keys(process.env)
      .filter(isDockerTransportName)
      .map((key) => [key, ""])
  );
  return {
    binding: {
      daemon: dockerDaemonIdentityFingerprint("fixture-engine:1", launchId),
      selection: await dockerEngineSelectionFingerprint({
        launchId,
        cwd: root,
        env: { ...cleared, ...privateCliEnv({ root }) },
      }),
    },
    assertCurrent: async () => {},
    assertCompletion: async () => {},
    assertId: () => {},
    assertActive: () => {},
  };
}

async function savedFixture(
  outcome: "complete" | "uncertain" = "complete",
  routed = false,
  legacy = false
) {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-saved-command-"))
  );
  roots.push(root);
  await mkdirOwnedFixture(join(root, ".hack"));
  await Bun.write(
    join(root, ".hack/hack.project.json"),
    "invalid authored input must not be parsed on saved operations"
  );
  const owner = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance: null,
    mode: "prepare",
  });
  await owner.withMutation(async (mutation) => {
    const reservation = mutation.reserveGeneration();
    const input = composeFixture();
    if (routed) {
      input.plan.routes = {
        domain: "dev.test",
        aliases: {},
        http: {
          app: {
            service: "web",
            port: 3000,
            protocol: "http",
            hostname: "project",
          },
        },
      };
    }
    const origin = "https://fixture.dev.test";
    const resolution: NativeRoutingResolution | undefined = routed
      ? {
          domain: "dev.test",
          domain_origin: "project",
          project_origin: origin,
          aliases: {},
          oauth_alias: null,
          open_preference: "auto",
          open_preference_origin: "default",
          open_origin: origin,
          routes: {
            app: {
              service: "web",
              port: 3000,
              protocol: "http",
              origin,
              aliases: {},
            },
          },
        }
      : undefined;
    const rendered = renderNativeCompose({
      ...input,
      projectRoot: root,
      runtimeIdentity: owner.identity.composeProject,
      generationIdentity: reservation.generationId,
      ownerToken: owner.identity.ownerToken,
      routingResolution: resolution,
      declaredWorkloads: { web: "service" },
    });
    await mkdirOwnedFixture(join(root, "home"));
    const routing = await prepareNativeComposeRouteOwner({
      owner: owner.identity,
      generationId: reservation.generationId,
      document: rendered.document,
      plan: input.plan,
      resolution,
      declared: { web: "service" },
      previous: [],
      io: {
        ingress: async () => ({
          engineId: "fixture-engine:1",
          proxyId: "a".repeat(64),
          networkId: "b".repeat(64),
          proxyIp: "172.29.0.2",
        }),
        inventory: async () => {},
        proxy: async () => {},
        claims: async (options) =>
          await openNativeComposeRouteClaims({
            ...options,
            root: join(root, "home", "compose-routing"),
          }),
      },
    });
    try {
      const generation = await mutation.publish({
        reservation,
        composeJson: JSON.stringify(routing?.document ?? rendered.document),
        profiles: [],
        inputRevision: createHash("sha256").update("fixture").digest("hex"),
        assertFresh: async () => {},
      });
      await mutation.runEffect({
        generation,
        engine: legacy
          ? undefined
          : await fixtureEngine(root, owner.identity.ownerToken),
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        ...(routing ? { beforeComplete: () => routing.complete() } : {}),
        effect: async () => {
          await routing?.markEffectsPossible();
          if (outcome === "complete") {
            await routing?.verifyTransition({ deadline: Date.now() + 5000 });
          }
          return { outcome, value: 0 };
        },
      });
    } finally {
      await routing?.close();
    }
  });
  const leases = join(
    root,
    ".hack/.internal/native-compose",
    owner.identity.instanceId,
    "leases"
  );
  const state = await owner.loadCurrent();
  const generation = state.generation ?? (await owner.loadPending());
  if (!generation) {
    throw new Error("Missing saved fixture generation");
  }
  const metadata = readNativeComposeRouteMetadata({
    generationId: generation.generationId,
    document: await owner.readGenerationDocument(generation),
  });
  await owner.close();
  const binary = join(root, "docker");
  await Bun.write(
    binary,
    `#!${process.execPath}
import { writeFileSync } from "node:fs";
const args = process.argv.slice(2);
${fixtureIdentity}
if (args[0] === "info" || (${ingressRead})) { writeFileSync(${JSON.stringify(join(root, "ingress-read"))}, "unexpected ingress read"); process.exit(23); }
if (args[0] !== "compose" && !(process.env.STUB_BLOCK_PS === "1" && args[0] === "container" && args[1] === "ls")) process.exit(0);
process.on("SIGTERM", () => { writeFileSync(${JSON.stringify(join(root, "stopped"))}, "reaped"); process.exit(143); });
// Publish readiness only after cancellation cleanup is installed.
writeFileSync(${JSON.stringify(join(root, "started"))}, String(process.pid));
await Bun.sleep(60_000);
`
  );
  await chmod(binary, 0o700);
  return {
    root,
    leases,
    identity: owner.identity,
    generationId: generation.generationId,
    routeReference: metadata?.reference,
  };
}

async function verifiedStopTransport(root: string) {
  const proxyId = "a".repeat(64);
  const reader = [
    "exec",
    proxyId,
    "curl",
    "--disable",
    "--silent",
    "--show-error",
    "--fail",
    "--proxy",
    "",
    "--noproxy",
    "*",
    "--proto",
    "=http",
    "--max-time",
    "10",
    "--max-redirs",
    "0",
    "--write-out",
    "\n%{http_code}",
    "--url",
    "http://127.0.0.1:2019/config/apps/http/servers",
  ];
  await Bun.write(
    join(root, "docker"),
    `#!${process.execPath}
import {appendFileSync} from "node:fs";
const args=process.argv.slice(2), proxyId=${JSON.stringify(proxyId)}, networkId=${JSON.stringify("b".repeat(64))};
appendFileSync(${JSON.stringify(join(root, "commands"))},JSON.stringify(args)+"\\n");
if(args[0]==="compose" && args.includes("down")) process.exit(0);
if(JSON.stringify(args)===${JSON.stringify(JSON.stringify(reader))}) {process.stdout.write('{}\\n200');process.exit(0);}
if(args[0]==="info") console.log(JSON.stringify("fixture-engine:1"));
else if(args[0]==="network" && args[1]==="inspect") console.log(JSON.stringify({id:networkId,name:"hack-dev"}));
else if(args[0]==="container" && args[1]==="ls") {
 if(args.includes("label=com.docker.compose.project=hack-dev-proxy") || !args.includes("--filter")) {
  const format=args[args.indexOf("--format")+1]??"";
  console.log(JSON.stringify(format.includes('"name"')?{id:proxyId,name:"hack-dev-proxy-caddy-1",project:"hack-dev-proxy"}:proxyId));
 }
} else if(args[0]==="container" && args[1]==="inspect") {
 const format=args[args.indexOf("--format")+1]??"";
 console.log(JSON.stringify(format.includes("sites")?{id:proxyId,project:"hack-dev-proxy",owner:null,instance:null,generation:null,sites:[null]}:{id:proxyId,project:"hack-dev-proxy",service:"caddy",running:true,network:networkId,ip:"172.29.0.2"}));
} else if(!(["network","volume"].includes(args[0]) && args[1]==="ls")) process.exit(97);
`
  );
}

async function createdSavedTransport(fixture: {
  root: string;
  identity: { composeProject: string; ownerToken: string };
  generationId: string;
}) {
  const { root, identity, generationId } = fixture;
  const network = `${identity.composeProject}_default`;
  const name = `${identity.composeProject}-web-1`;
  const container = {
    id: "c".repeat(64),
    name: `/${name}`,
    project: identity.composeProject,
    version: "1",
    instance: identity.composeProject,
    owner: identity.ownerToken,
    generation: generationId,
    service: "web",
    oneoff: "False",
    state: "created",
    exitCode: 0,
    health: null,
    networks: { [network]: { NetworkID: "", Aliases: [name, "web"] } },
  };
  const bridge = {
    id: "d".repeat(64),
    name: network,
    project: identity.composeProject,
    version: "1",
    instance: identity.composeProject,
    owner: identity.ownerToken,
    driver: "bridge",
    internal: false,
    containers: {},
  };
  await Bun.write(
    join(root, "docker"),
    `#!${process.execPath}
import {writeFileSync} from "node:fs";
const args=process.argv.slice(2), container=${JSON.stringify(container)}, bridge=${JSON.stringify(bridge)};
${fixtureIdentity}
if (args[0]==="compose" && args.includes("logs")) {console.log("synthetic pending logs");process.exit(0);}
if (["container","network","volume"].includes(args[0]) && ["ls","inspect"].includes(args[1])) {
 const row=args[0]==="container"?container:args[0]==="network"?bridge:null;
 if (row) console.log(JSON.stringify(args[1]==="ls"?{id:row.id,name:row.name.replace(/^\\//,""),project:row.project}:row));
 process.exit(0);
}
writeFileSync(${JSON.stringify(join(root, "unexpected-engine-effect"))},JSON.stringify(args));process.exit(99);
`
  );
}

test.each([
  "ps",
  "logs",
  "exec",
] as const)("saved %s handles created workloads without granting mutation authority", async (operation) => {
  const fixture = await savedFixture(
    operation === "exec" ? "complete" : "uncertain",
    false,
    true
  );
  await createdSavedTransport(fixture);
  const args =
    operation === "exec"
      ? ["exec", "web", "--", "true"]
      : operation === "ps"
        ? ["ps", "--json"]
        : ["logs"];
  const child = Bun.spawn(
    [process.execPath, resolve(import.meta.dir, "../index.ts"), ...args],
    {
      cwd: fixture.root,
      env: privateCliEnv({
        root: fixture.root,
        env: {
          PATH: `${fixture.root}:/usr/bin:/bin`,
          HACK_HOME: join(fixture.root, "home"),
          HACK_RUNTIME_BACKEND: "compose",
          HACK_LOGGER: "console",
          HACK_NO_INTERACTIVE: "1",
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  children.push(child);
  const stdout = new Response(child.stdout).text();
  const stderr = new Response(child.stderr).text();
  expect(await child.exited).toBe(operation === "exec" ? 1 : 0);
  const output = await stdout;
  const diagnostic = await stderr;
  if (operation === "ps") {
    expect(JSON.parse(output)).toMatchObject({
      ok: true,
      data: {
        pending: true,
        services: [{ service: "web", status: "created" }],
      },
    });
  } else if (operation === "logs") {
    expect(output).toContain("synthetic pending logs");
  } else {
    expect(`${output}\n${diagnostic}`).toContain("E_CONFIG_INVALID");
  }
  expect(diagnostic).not.toContain("invalid authored input");
  expect(await readdir(fixture.leases)).toEqual([]);
  expect(
    await Bun.file(join(fixture.root, "unexpected-engine-effect")).exists()
  ).toBe(false);
}, 20_000);

async function recoverSavedStop(root: string) {
  const child = Bun.spawn(
    [
      process.execPath,
      resolve(import.meta.dir, "../index.ts"),
      "down",
      "--recover",
      "--json",
    ],
    {
      cwd: root,
      env: privateCliEnv({
        root,
        env: {
          PATH: `${root}:/usr/bin:/bin`,
          HACK_HOME: join(root, "home"),
          HACK_RUNTIME_BACKEND: "compose",
          HACK_LOGGER: "console",
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  children.push(child);
  const stdout = new Response(child.stdout).text();
  const stderr = new Response(child.stderr).text();
  return {
    exit: await child.exited,
    outputs: await Promise.all([stdout, stderr]),
  };
}

test("saved ps reports pending state after an incomplete first startup", async () => {
  const { root, leases } = await savedFixture("uncertain");
  const child = Bun.spawn(
    [process.execPath, resolve(import.meta.dir, "../index.ts"), "ps", "--json"],
    {
      cwd: root,
      env: privateCliEnv({
        root,
        env: {
          PATH: `${root}:/usr/bin:/bin`,
          HACK_HOME: join(root, "home"),
          HACK_RUNTIME_BACKEND: "compose",
          HACK_LOGGER: "console",
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  children.push(child);
  const stdout = new Response(child.stdout).text();
  const stderr = new Response(child.stderr).text();
  expect(await child.exited).toBe(0);
  expect(JSON.parse(await stdout)).toMatchObject({
    ok: true,
    data: { stopped: true, pending: true, services: [] },
  });
  expect(await stderr).not.toContain("invalid authored input");
  expect(await readdir(leases)).toEqual([]);
}, 20_000);

test.each([
  { operation: "exec", routed: false },
  { operation: "logs", routed: false },
  { operation: "ps", routed: false },
  { operation: "exec", routed: true },
  { operation: "logs", routed: true },
  { operation: "ps", routed: true },
] as const)("saved $operation forwards cancellation with routing $routed and releases the lease", async ({
  operation,
  routed,
}) => {
  const { root, leases } = await savedFixture("complete", routed);
  const child = Bun.spawn(
    [
      process.execPath,
      resolve(import.meta.dir, "../index.ts"),
      operation,
      ...(operation === "exec" ? ["web", "--", "sleep", "60"] : []),
    ],
    {
      cwd: root,
      env: privateCliEnv({
        root,
        env: {
          PATH: `${root}:/usr/bin:/bin`,
          HACK_HOME: join(root, "home"),
          HACK_RUNTIME_BACKEND: "compose",
          HACK_LOGGER: "console",
          STUB_BLOCK_PS: operation === "ps" ? "1" : "",
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  children.push(child);
  const stdout = new Response(child.stdout).text(),
    stderr = new Response(child.stderr).text();
  const deadline = Date.now() + 15_000;
  let pid = 0;
  while (Date.now() < deadline && child.exitCode === null) {
    if (await Bun.file(join(root, "started")).exists()) {
      pid = Number(await readFile(join(root, "started"), "utf8"));
      break;
    }
    await Bun.sleep(20);
  }
  expect(pid).toBeGreaterThan(1);
  expect((await readdir(leases)).length).toBe(1);
  child.kill("SIGTERM");
  const exit = await Promise.race([
    child.exited,
    Bun.sleep(5000).then(() => -1),
  ]);
  const outputs = await Promise.all([stdout, stderr]);
  expect(exit).toBe(143);
  const stopped = Bun.file(join(root, "stopped"));
  if (operation === "ps") {
    // The read-only ownership probe kills and awaits its subprocess group.
    // Unlike a Compose stream it does not forward SIGTERM to the process.
    expect(await stopped.exists()).toBe(false);
  } else {
    expect(await stopped.text()).toBe("reaped");
  }
  expect(() => process.kill(pid, 0)).toThrow();
  expect(await readdir(leases)).toEqual([]);
  expect(outputs.join("")).not.toContain("invalid authored input");
  expect(await Bun.file(join(root, "ingress-read")).exists()).toBe(false);
}, 20_000);

test.each([
  "complete",
  "uncertain",
  "interrupted-hook",
] as const)("saved routed stop after %s startup runs before retained-claims diagnostics", async (outcome) => {
  const { root, generationId, routeReference } = await savedFixture(
    outcome === "uncertain" ? "uncertain" : "complete",
    true,
    true
  );
  if (outcome === "interrupted-hook") {
    const hookOwner = await openNativeComposeGenerationStore({
      projectRoot: root,
      instance: null,
      mode: "prepare",
    });
    try {
      await hookOwner.withMutation((mutation) =>
        mutation.runBeforeHooks({
          assertFresh: async () => {},
          effect: async () => ({ outcome: "uncertain", value: 143 }),
        })
      );
    } finally {
      await hookOwner.close();
    }
  }
  await Bun.write(
    join(root, "docker"),
    `#!${process.execPath}
import { appendFileSync, writeFileSync } from "node:fs";
const root = ${JSON.stringify(root)};
const args = process.argv.slice(2);
appendFileSync(root + "/commands", JSON.stringify(args) + "\\n");
if (args[0] === "compose") {
  if (!args.includes("down")) process.exit(88);
  writeFileSync(root + "/owned-stop", "complete");
  process.exit(0);
}
${fixtureIdentity}
if (args[0] === "info" || (${ingressRead})) { console.error("private-routing-canary"); process.exit(23); }
process.exit(0);
`
  );
  const child = Bun.spawn(
    [
      process.execPath,
      resolve(import.meta.dir, "../index.ts"),
      "down",
      "--json",
      ...(outcome === "uncertain" ? ["--recover"] : []),
    ],
    {
      cwd: root,
      env: privateCliEnv({
        root,
        env: {
          PATH: `${root}:/usr/bin:/bin`,
          HACK_HOME: join(root, "home"),
          HACK_RUNTIME_BACKEND: "compose",
          HACK_LOGGER: "console",
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  children.push(child);
  const stdout = new Response(child.stdout).text(),
    stderr = new Response(child.stderr).text();
  expect(await child.exited).toBe(1);
  const outputs = await Promise.all([stdout, stderr]);
  expect(outputs.join("")).toContain("Owned native Compose containers stopped");
  expect(outputs.join("")).not.toContain("private-routing-canary");
  expect(outputs.join("")).not.toContain("invalid authored input");
  if (outcome === "interrupted-hook") {
    expect(outputs.join("")).toContain("E_LIFECYCLE_FAILED");
    expect(outputs.join("")).toContain(
      "routing claims and the recovery generation are retained"
    );
    expect(outputs.join("")).toContain("host hook");
  }
  expect(await Bun.file(join(root, "owned-stop")).text()).toBe("complete");
  const commands: string[][] = (await readFile(join(root, "commands"), "utf8"))
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
  const stopped = commands.findIndex(
    (args) => args[0] === "compose" && args.includes("down")
  );
  expect(stopped).toBeGreaterThanOrEqual(0);
  const identity = commands.findIndex((args) => args[0] === "info");
  expect(identity).toBeGreaterThanOrEqual(0);
  expect(identity).toBeLessThan(stopped);
  const ingress = commands.findIndex(
    (args) =>
      args[0] === "network" &&
      args[1] === "inspect" &&
      args.at(-1) === DEFAULT_INGRESS_NETWORK
  );
  if (outcome !== "interrupted-hook") {
    expect(ingress).toBeGreaterThan(stopped);
  } else {
    expect(ingress).toBe(-1);
  }
  expect(commands[stopped]).not.toContain("--volumes");
  const saved = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance: null,
    mode: "saved",
  });
  try {
    const current = await saved.loadCurrent();
    expect(current.stopped).toBe(outcome === "uncertain");
    expect(current.pending?.generationId).toBe(generationId);
    const recovery = await saved.loadPending();
    if (!recovery) {
      throw new Error("Lost stop recovery generation");
    }
    expect(
      readNativeComposeRouteMetadata({
        generationId: recovery.generationId,
        document: await saved.readGenerationDocument(recovery),
      })?.reference
    ).toEqual(routeReference);
    expect(current.beforeHooksPending).toBe(outcome === "interrupted-hook");
  } finally {
    await saved.close();
  }
  const foreign = await openNativeComposeRouteClaims({
    root: join(root, "home", "compose-routing"),
    binding: {
      engineId: "fixture-engine:1",
      proxyId: "a".repeat(64),
      networkId: "b".repeat(64),
    },
    owner: {
      composeProject: "foreign-native-fixture",
      ownerToken: "e".repeat(32),
    },
  });
  try {
    await expect(
      foreign.acquire({
        hostnames: ["fixture.dev.test"],
        generationIdentity: "f".repeat(32),
      })
    ).rejects.toThrow();
    await verifiedStopTransport(root);
    const retry = await recoverSavedStop(root);
    expect(retry.exit, retry.outputs.join("")).toBe(
      outcome === "interrupted-hook" ? 1 : 0
    );
    expect(retry.outputs.join("")).not.toContain("invalid authored input");
    if (outcome === "interrupted-hook") {
      expect(retry.outputs.join("")).toContain("E_LIFECYCLE_FAILED");
      await expect(
        foreign.acquire({
          hostnames: ["fixture.dev.test"],
          generationIdentity: "f".repeat(32),
        })
      ).rejects.toThrow();
    } else {
      const replacement = await foreign.acquire({
        hostnames: ["fixture.dev.test"],
        generationIdentity: "f".repeat(32),
      });
      await foreign.rollback(replacement);
    }
    const recovered = await openNativeComposeGenerationStore({
      projectRoot: root,
      instance: null,
      mode: "saved",
    });
    try {
      const current = await recovered.loadCurrent();
      expect(current.generation?.generationId).toBe(generationId);
      expect(current.pending === null).toBe(outcome !== "interrupted-hook");
      expect(current.beforeHooksPending).toBe(outcome === "interrupted-hook");
    } finally {
      await recovered.close();
    }
  } finally {
    await foreign.close();
  }
}, 20_000);

// ---------------------------------------------------------------------------
// HACK-3040: `hack logs --json` for a native-format project on the Compose
// backend writes the `hack.logs.v1` stream of docs/reference/logs-json.md.
// A stub `docker` plays fixed `compose logs` output; no engine is read.
// ---------------------------------------------------------------------------

const CLI = resolve(import.meta.dir, "../index.ts");
const STDOUT_LOG_LINES = [
  "web-1  | 2026-01-02T03:04:05.000000000Z listening on 3000",
  'web-1  | 2026-01-02T03:04:06.000000000Z {"level":"warn","msg":"slow request","path":"/"}',
];
const STDERR_LOG_LINE = "web-1  | 2026-01-02T03:04:07.000000000Z stack trace";
/**
 * `compose logs` prints the fixed lines and exits with `status`. The status is
 * part of the script: a Compose-format project's log reader does not pass the
 * caller's environment on.
 */
const snapshotScript = (status = 0) => `
process.stdout.write(${JSON.stringify(`${STDOUT_LOG_LINES.join("\n")}\n`)});
process.stderr.write(${JSON.stringify(`${STDERR_LOG_LINE}\n`)});
process.exit(${status});
`;

/** A stub `docker` in `dir` whose `compose logs` runs `script`. */
async function logsTransport(opts: {
  readonly dir: string;
  readonly script: string;
  /** The saved commands of a native-format project never read the ingress. */
  readonly refuseInfo: boolean;
}) {
  const { dir } = opts;
  const binary = join(dir, "docker");
  await Bun.write(
    binary,
    `#!${process.execPath}
import { appendFileSync, writeFileSync } from "node:fs";
const args = process.argv.slice(2);
${fixtureIdentity}
if (${JSON.stringify(opts.refuseInfo)} && (args[0] === "info" || (${ingressRead}))) { writeFileSync(${JSON.stringify(join(dir, "ingress-read"))}, "unexpected ingress read"); process.exit(23); }
if (!(args[0] === "compose" && args.includes("logs"))) process.exit(0);
appendFileSync(${JSON.stringify(join(dir, "logs-args"))}, JSON.stringify(args) + "\\n");
${opts.script}
`
  );
  await chmod(binary, 0o700);
}

function spawnLogs(opts: {
  readonly cwd: string;
  /** The fixture root: owns the stub `docker`, the home and the child env. */
  readonly root: string;
  readonly args: readonly string[];
  readonly env?: Readonly<Record<string, string>>;
}) {
  const child = Bun.spawn([process.execPath, CLI, "logs", ...opts.args], {
    cwd: opts.cwd,
    env: privateCliEnv({
      root: opts.root,
      env: {
        PATH: `${opts.root}:/usr/bin:/bin`,
        HACK_HOME: join(opts.root, "home"),
        HACK_RUNTIME_BACKEND: "compose",
        HACK_LOGGER: "console",
        HACK_NO_INTERACTIVE: "1",
        ...opts.env,
      },
    }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  children.push(child);
  return child;
}

async function runLogs(opts: Parameters<typeof spawnLogs>[0]) {
  const child = spawnLogs(opts);
  const [exit, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  return { exit, stdout, stderr };
}

type LogRecord = {
  type: string;
  ts: string;
  project?: string;
  entry?: Record<string, unknown>;
} & Record<string, unknown>;

/** Every line of a `--json` stream must be one whole JSON object. */
function logRecords(stdout: string): LogRecord[] {
  expect(stdout.endsWith("\n")).toBe(true);
  return stdout
    .slice(0, -1)
    .split("\n")
    .map((line) => JSON.parse(line) as LogRecord);
}

async function logsCalls(dir: string): Promise<string[][]> {
  const text = await readFile(join(dir, "logs-args"), "utf8").catch(() => "");
  return text
    .split("\n")
    .filter((line) => line.length > 0)
    .map((line) => JSON.parse(line) as string[]);
}

test("saved logs --json writes the hack.logs.v1 stream with the Compose project name", async () => {
  const fixture = await savedFixture();
  await logsTransport({
    dir: fixture.root,
    script: snapshotScript(),
    refuseInfo: true,
  });
  const project = fixture.identity.composeProject;

  const result = await runLogs({
    cwd: fixture.root,
    root: fixture.root,
    args: ["--json", "--no-follow", "--tail", "7"],
  });

  expect(result.exit, result.stderr).toBe(0);
  const records = logRecords(result.stdout);
  expect(records[0]).toEqual({
    schema: "hack.logs.v1",
    type: "start",
    ts: expect.any(String),
    project,
    backend: "compose",
    follow: false,
  });
  expect(records.at(-1)).toEqual({
    type: "end",
    ts: expect.any(String),
    project,
    backend: "compose",
    reason: "eof",
  });
  const logs = records.slice(1, -1);
  expect(logs.map((record) => record.type)).toEqual(["log", "log", "log"]);
  const entries = logs
    .map((record) => record.entry)
    .sort((a, b) => String(a?.timestamp).localeCompare(String(b?.timestamp)));
  // `project` is the generated name; `service` and `instance` are readable.
  expect(entries).toEqual([
    {
      source: "compose",
      message: "listening on 3000",
      raw: STDOUT_LOG_LINES[0],
      stream: "stdout",
      project,
      service: "web",
      instance: "1",
      timestamp: "2026-01-02T03:04:05.000000000Z",
    },
    {
      source: "compose",
      message: "slow request",
      raw: STDOUT_LOG_LINES[1],
      stream: "stdout",
      project,
      service: "web",
      instance: "1",
      timestamp: "2026-01-02T03:04:06.000000000Z",
      level: "warn",
      fields: { path: "/" },
    },
    {
      source: "compose",
      message: "stack trace",
      raw: STDERR_LOG_LINE,
      stream: "stderr",
      project,
      service: "web",
      instance: "1",
      timestamp: "2026-01-02T03:04:07.000000000Z",
    },
  ]);
  const [call] = await logsCalls(fixture.root);
  expect(call?.slice(call.indexOf("logs"))).toEqual([
    "logs",
    "--tail",
    "7",
    "--timestamps",
    "--no-color",
  ]);
  expect(await readdir(fixture.leases)).toEqual([]);
  expect(await Bun.file(join(fixture.root, "ingress-read")).exists()).toBe(
    false
  );
}, 20_000);

test("saved logs --json names the service and ends with the exit status of a failed read", async () => {
  const fixture = await savedFixture();
  await logsTransport({
    dir: fixture.root,
    script: snapshotScript(7),
    refuseInfo: true,
  });

  const result = await runLogs({
    cwd: fixture.root,
    root: fixture.root,
    args: ["--json", "--no-follow", "web"],
  });

  expect(result.exit, result.stderr).toBe(7);
  const records = logRecords(result.stdout);
  expect(records[0]).toMatchObject({ type: "start", services: ["web"] });
  expect(records.filter((record) => record.type === "end")).toEqual([
    expect.objectContaining({ reason: "exit:7" }),
  ]);
  expect(records.at(-1)?.type).toBe("end");
  expect((await logsCalls(fixture.root))[0]?.at(-1)).toBe("web");
  expect(await readdir(fixture.leases)).toEqual([]);
}, 20_000);

/**
 * A Compose-format project (`.hack/hack.config.json` and
 * `.hack/docker-compose.yml`) with the same `web` service and the same stub.
 */
async function composeFormatFixture(script: string) {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "compose-format-logs-"))
  );
  roots.push(root);
  await mkdirOwnedFixture(join(root, ".hack"));
  await Bun.write(
    join(root, ".hack/hack.config.json"),
    `${JSON.stringify({
      name: "sample",
      dev_host: "sample.hack",
      internal: { dns: false, tls: false },
    })}\n`
  );
  await Bun.write(
    join(root, ".hack/docker-compose.yml"),
    "name: sample\nservices:\n  web:\n    image: alpine:3.22\n"
  );
  await logsTransport({ dir: root, script, refuseInfo: false });
  return root;
}

/**
 * The record with its run-specific values checked and replaced: the wall-clock
 * `ts` of `start` and `end`, and the project name.
 */
function comparable(record: LogRecord, project: string): LogRecord {
  expect(record.project).toBe(project);
  if (record.entry) {
    expect(record.entry.project).toBe(project);
  }
  if (record.type !== "log") {
    expect(Number.isNaN(Date.parse(record.ts))).toBe(false);
  }
  return {
    ...record,
    project: "<project>",
    ...(record.type === "log" ? {} : { ts: "<now>" }),
    ...(record.entry
      ? { entry: { ...record.entry, project: "<project>" } }
      : {}),
  };
}

/** `start`, the `log` records in engine-time order, then `end`. */
function comparableStream(stdout: string, project: string): LogRecord[] {
  const records = logRecords(stdout).map((record) =>
    comparable(record, project)
  );
  return [
    ...records.slice(0, 1),
    ...records.slice(1, -1).sort((a, b) => a.ts.localeCompare(b.ts)),
    ...records.slice(-1),
  ];
}

test.each([
  0, 3,
])("logs --json writes the same records for both project formats when compose logs exits %d", async (status) => {
  const fixture = await savedFixture();
  await logsTransport({
    dir: fixture.root,
    script: snapshotScript(status),
    refuseInfo: true,
  });
  const composeRoot = await composeFormatFixture(snapshotScript(status));
  const args = ["--json", "--no-follow", "--compose", "web"];

  const [native, compose] = await Promise.all([
    runLogs({ cwd: fixture.root, root: fixture.root, args }),
    runLogs({
      cwd: composeRoot,
      root: composeRoot,
      args,
      // A closed port: no Loki answers, as for the native-format project.
      env: { HACK_LOKI_URL: "http://127.0.0.1:9" },
    }),
  ]);

  expect(native.exit, native.stderr).toBe(status);
  expect(compose.exit, compose.stderr).toBe(status);
  const nativeStream = comparableStream(
    native.stdout,
    fixture.identity.composeProject
  );
  // start, three log records, end: whole records, not only their field names.
  expect(nativeStream.map((record) => record.type)).toEqual([
    "start",
    "log",
    "log",
    "log",
    "end",
  ]);
  expect(nativeStream).toEqual(comparableStream(compose.stdout, "sample"));
}, 30_000);

/**
 * Forced order, no timing: one write hands the CLI a whole line and the first
 * half of the next, so when the test has read the whole line's record the CLI
 * holds the half line. The signal then arrives while that line is unfinished.
 */
const halfLineScript = (dir: string) => `
const stop = (code) => () => { writeFileSync(${JSON.stringify(join(dir, "stopped"))}, "reaped"); process.exit(code); };
process.on("SIGTERM", stop(143));
process.on("SIGINT", stop(130));
process.stdout.write("web-1  | 2026-01-02T03:04:05.000000000Z whole line\\nweb-1  | 2026-01-02T03:04:06.000000000Z half a li");
await Bun.sleep(60_000);
`;

test.each([
  { signal: "SIGINT", exit: 130 },
  { signal: "SIGTERM", exit: 143 },
] as const)("saved logs --follow --json stopped by $signal mid-line exits $exit with whole records and no end line", async ({
  signal,
  exit,
}) => {
  const fixture = await savedFixture();
  await logsTransport({
    dir: fixture.root,
    script: halfLineScript(fixture.root),
    refuseInfo: true,
  });
  const child = spawnLogs({
    cwd: fixture.root,
    root: fixture.root,
    args: ["--follow", "--json"],
  });
  const stderr = new Response(child.stderr).text();
  const reader = child.stdout.getReader();
  const decoder = new TextDecoder();
  let stdout = "";
  const readMore = async () => {
    const { done, value } = await reader.read();
    if (value) {
      stdout += decoder.decode(value, { stream: true });
    }
    return !done;
  };
  while (!stdout.includes('"message":"whole line"')) {
    // The stream ending here means the CLI stopped before the record.
    expect(await readMore(), stdout).toBe(true);
  }
  expect((await readdir(fixture.leases)).length).toBe(1);

  child.kill(signal);
  while (await readMore()) {
    // Read to the end of the stream.
  }

  expect(await child.exited, await stderr).toBe(exit);
  const records = logRecords(stdout);
  expect(records.map((record) => record.type)).toEqual(["start", "log", "log"]);
  expect(records[0]).toMatchObject({ follow: true });
  expect(records[1]?.entry).toMatchObject({ message: "whole line" });
  expect(records[1]?.entry?.partial).toBeUndefined();
  // The unfinished line is one whole record, marked partial.
  expect(records[2]?.entry).toMatchObject({
    message: "half a li",
    partial: true,
    timestamp: "2026-01-02T03:04:06.000000000Z",
  });
  expect(await Bun.file(join(fixture.root, "stopped")).text()).toBe("reaped");
  expect(await readdir(fixture.leases)).toEqual([]);
}, 20_000);

test("saved logs --json answers a refused option with one ok:false envelope and reads nothing", async () => {
  const fixture = await savedFixture();
  await logsTransport({
    dir: fixture.root,
    script: snapshotScript(),
    refuseInfo: true,
  });
  for (const [option, value] of [
    ["--since", "10m"],
    ["--until", "10m"],
    ["--services", "web"],
    ["--max-line-bytes", "64"],
    ["--query", '{service="web"}'],
    ["--profile", "tools"],
  ] as const) {
    const result = await runLogs({
      cwd: fixture.root,
      root: fixture.root,
      args: ["--json", "--no-follow", option, value],
    });

    expect(result.exit, option).not.toBe(0);
    // One envelope document, not a stream: nothing started.
    expect(JSON.parse(result.stdout), option).toMatchObject({
      ok: false,
      error: { code: "E_USAGE", message: expect.stringContaining(option) },
    });
  }
  expect(await logsCalls(fixture.root)).toEqual([]);
}, 60_000);

const mcpClients: Client[] = [];
afterEach(async () => {
  await Promise.all(
    mcpClients.splice(0).map((client) => client.close().catch(() => undefined))
  );
});

/**
 * An MCP session in the project folder whose `hack` is this source CLI, with
 * the fixture's stub `docker` first on PATH.
 */
async function connectMcp(root: string): Promise<Client> {
  const cli = join(root, "hack-cli");
  await Bun.write(
    cli,
    `#!/bin/sh\nexec ${JSON.stringify(process.execPath)} ${JSON.stringify(CLI)} "$@"\n`
  );
  await chmod(cli, 0o700);
  const server = createMcpServer({
    cwd: root,
    env: privateCliEnv({
      root,
      env: {
        PATH: `${root}:/usr/bin:/bin`,
        HACK_HOME: join(root, "home"),
        HACK_RUNTIME_BACKEND: "compose",
        HACK_LOGGER: "console",
        HACK_MCP_COMMAND: cli,
      },
    }),
  });
  const client = new Client({ name: "saved-logs", version: "1" });
  mcpClients.push(client);
  const [clientTransport, serverTransport] =
    InMemoryTransport.createLinkedPair();
  await server.connect(serverTransport);
  await client.connect(clientTransport);
  return client;
}

type McpLogResult = {
  readonly ok: boolean;
  readonly data: {
    readonly events: LogRecord[];
    readonly count: number;
    readonly stop_reason?: string;
  };
};

/**
 * The opt-in MCP log tools, called with no project selector from the folder
 * of a native-format project, run the CLI there and return its stream.
 * `path`, `repoRoot` and `projectName` still need a registered project.
 */
test("MCP log tools read a native-format project at the working folder", async () => {
  const fixture = await savedFixture();
  await logsTransport({
    dir: fixture.root,
    script: snapshotScript(),
    refuseInfo: true,
  });
  const project = fixture.identity.composeProject;
  const client = await connectMcp(fixture.root);

  const snapshot = await client.callTool({
    name: "hack.project.logs.snapshot",
    arguments: {},
  });
  const snapshotResult = snapshot.structuredContent as McpLogResult;
  expect(snapshot.isError ?? false, JSON.stringify(snapshot)).toBe(false);
  expect(snapshotResult.ok).toBe(true);
  expect(snapshotResult.data.events.map((event) => event.type)).toEqual([
    "start",
    "log",
    "log",
    "log",
    "end",
  ]);
  expect(snapshotResult.data.events[0]).toMatchObject({
    schema: "hack.logs.v1",
    project,
    backend: "compose",
    follow: false,
  });
  expect(snapshotResult.data.events.at(-1)).toMatchObject({ reason: "eof" });
  expect(
    snapshotResult.data.events
      .filter((event) => event.type === "log")
      .map((event) => event.entry?.service)
  ).toEqual(["web", "web", "web"]);

  const tail = await client.callTool({
    name: "hack.project.logs.tail",
    arguments: { maxEvents: 2, maxMs: 10_000 },
  });
  const tailResult = tail.structuredContent as McpLogResult;
  expect(tail.isError ?? false, JSON.stringify(tail)).toBe(false);
  expect(tailResult.ok).toBe(true);
  expect(tailResult.data.stop_reason).toBe("max_events");
  expect(tailResult.data.events[0]).toMatchObject({
    type: "start",
    project,
    follow: true,
  });
  expect(
    tailResult.data.events.filter((event) => event.type === "log")
  ).toHaveLength(2);

  const calls = await logsCalls(fixture.root);
  expect(calls.map((call) => call.includes("--follow"))).toEqual([false, true]);

  const selected = await client.callTool({
    name: "hack.project.logs.snapshot",
    arguments: { path: fixture.root },
  });
  expect(selected.isError).toBe(true);
  expect(selected.structuredContent).toMatchObject({
    ok: false,
    error: { code: "E_PROJECT_NOT_FOUND" },
  });
  expect(await logsCalls(fixture.root)).toHaveLength(2);
  expect(await readdir(fixture.leases)).toEqual([]);
}, 60_000);

/**
 * Resolving a native-format project at the working folder is not limited to
 * the log tools: every MCP project tool with no selector hands the folder to
 * the CLI, which answers for its own command. Saved `ps --json` here.
 */
test("MCP status reads a native-format project at the working folder", async () => {
  const fixture = await savedFixture();
  await logsTransport({
    dir: fixture.root,
    script: snapshotScript(),
    refuseInfo: true,
  });
  const client = await connectMcp(fixture.root);

  const status = await client.callTool({
    name: "hack.project.status",
    arguments: {},
  });

  expect(status.isError ?? false, JSON.stringify(status)).toBe(false);
  expect(status.structuredContent).toMatchObject({
    ok: true,
    data: {
      ok: true,
      data: {
        composeProject: fixture.identity.composeProject,
        stopped: false,
        pending: false,
      },
    },
  });
  expect(await readdir(fixture.leases)).toEqual([]);
  expect(await Bun.file(join(fixture.root, "ingress-read")).exists()).toBe(
    false
  );
}, 30_000);

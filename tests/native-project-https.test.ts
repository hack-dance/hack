import { afterEach, expect, spyOn, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { createHash, generateKeyPairSync } from "node:crypto";
import { chmodSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import {
  access,
  chmod,
  copyFile,
  lstat,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rename,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { createServer, type Server } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { nativeAuthoredProjectPs } from "../src/backends/native-authored-project-observe.ts";
import { nativeAuthoredProjectNamespace } from "../src/backends/native-authored-project-run.ts";
import {
  borrowDirectHttps,
  directHttpsRoutes,
  observedDirectAddresses,
} from "../src/backends/native-direct-https.ts";
import { directPs } from "../src/backends/native-direct-observe.ts";
import type { DirectStatus } from "../src/backends/native-direct-project.ts";
import { ensureNativeHttpsOwner } from "../src/backends/native-https-owner.ts";
import { nativeHttpsLeaseIdentity } from "../src/backends/native-https-owner-protocol.ts";
import {
  nativeHttpsOwnerRoot,
  nativeHttpsRecordRelease,
  nativeHttpsWriteNew,
} from "../src/backends/native-https-owner-storage.ts";
import { NativeHttpsStartupError } from "../src/backends/native-https-startup-failure.ts";
import {
  captureNativeHttpsChildFailure,
  type HttpsChild,
  inspectActiveNativeHttpsOwner,
  isNativeHttpsProbePath,
  nativeHttpsVerificationError,
  parseNativeHttpsHeaders,
  retireExitedNativeHttpsChildren,
  spawnNativeHttpsChild,
  startNativeProjectHttps,
  verifyActiveNativeHttpsConnection,
  verifyNativeHttpsHostname,
} from "../src/backends/native-project-https.ts";
import { saveNativeProjectRun } from "../src/backends/native-project-run.ts";
import {
  type invokeNativeRuntime,
  NativeRuntimeRequestError,
} from "../src/backends/native-runtime-client.ts";
import { answerNativeAlreadyRunning } from "../src/commands/native-up-already-running.ts";
import { __testOnlyProjectsCommand } from "../src/commands/projects.ts";
import {
  type nativeAuthoredOpenTarget,
  observeNativeAuthoredRoutes,
} from "../src/lib/native-authored-open.ts";
import { observeNativeProject } from "../src/lib/project-native-observation.ts";
import {
  buildProjectViews,
  serializeProjectView,
} from "../src/lib/project-views.ts";
import { runtimeEngineScope } from "../src/lib/runtime-engine.ts";
import { listenPublishedUnixSocket } from "../src/lib/unix-socket-publish.ts";
import { authoredDirectEncoder } from "./helpers/authored-direct-record.ts";
import { CURRENT_CA_PEM, OLD_CA_PEM } from "./helpers/ca-certificates.ts";
import { expectClosedRefusal } from "./helpers/closed-refusal.ts";
import { restoreEnv } from "./helpers/env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

const compiler = requireTestConfigCompiler();

const cleanups: Array<() => Promise<void>> = [];
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) {
    await cleanup();
  }
});
const hash = (bytes: string | Buffer) =>
  createHash("sha256").update(bytes).digest("hex");
async function fixture(direct = false) {
  const root = await mkdtemp(join(await realpath(tmpdir()), "https-test-"));
  await chmod(root, 0o700);
  cleanups.push(() => rm(root, { recursive: true, force: true }));
  const binary = join(root, "caddy");
  await writeFile(binary, "synthetic executable", { mode: 0o700 });
  const socket = join(root, "route.sock");
  const children: Array<{ child: HttpsChild; finish: (code: number) => void }> =
    [];
  const servers: Server[] = [];
  cleanups.push(async () => {
    for (const server of servers) {
      await new Promise<void>((resolve) => {
        if (server.listening) {
          server.close(() => resolve());
        } else {
          resolve();
        }
      });
    }
  });
  let inspectCount = 0;
  let authorityExited = false;
  let configText = "";
  let foreign = false;
  let failCaddy = false;
  let wrongIdentity = false;
  let wrongListener = false;
  let wrongPeer = false;
  let peerAccepted = true;
  const peerProofCalls: string[][] = [];
  const authorityCalls: string[][] = [];
  let providerCalls = 0;
  let authorityUnavailable = false;
  const events: string[] = [];
  const deps: NonNullable<
    Parameters<typeof startNativeProjectHttps>[0]["dependencies"]
  > = {
    checkPort: async () => {},
    permissionPort: async () => 18_443,
    adminReady: async () => true,
    invoke: async (request) => {
      providerCalls++;
      if (request.args[1] === "inspect-host-listener") {
        const peer = request.args.includes("--peer-port");
        if (peer) {
          peerProofCalls.push([...request.args]);
        }
        return {
          pid: 1001,
          start_micros: 1_700_000_000_000_000,
          uid: process.getuid?.(),
          executable: binary,
          port: 443,
          fingerprint:
            wrongListener || (peer && wrongPeer)
              ? "f".repeat(64)
              : "a".repeat(64),
          ...(peer ? { accepted: peerAccepted } : {}),
        };
      }
      if (request.args[1] === "stop-hostname-authority") {
        expect(request.args).toEqual([
          "runtime",
          "stop-hostname-authority",
          "--socket",
          socket,
          "--expect-sha256",
          hash(await readFile(`${socket}.identity`)),
          "--json",
        ]);
        events.push("0:cooperative-stop");
        children[0]?.finish(0);
        return { stopped: true, process_exit_observed: true };
      }
      authorityCalls.push([...request.args]);
      const expected = direct
        ? ["direct-vmm", "https", "inspect", "--json"]
        : ["runtime", "managed-hostname-authority", "--json"];
      if (
        authorityUnavailable ||
        request.args.join(" ") !== expected.join(" ")
      ) {
        throw new Error("Authority unavailable for the requested engine");
      }
      inspectCount++;
      if (authorityExited) {
        return { socket, authority: { present: false } };
      }
      if (inspectCount === 1) {
        return { socket, authority: { present: foreign } };
      }
      if (wrongIdentity) {
        writeFileSync(
          `${socket}.identity`,
          JSON.stringify({ process: { pid: 99_999 } }),
          { mode: 0o600 }
        );
        setTimeout(() => children[0]?.finish(1), 10);
      }
      const bytes = await readFile(`${socket}.identity`);
      return {
        socket,
        authority: {
          present: true,
          process_present: true,
          socket_present: true,
          sha256: hash(bytes),
        },
      };
    },
    spawn: (input) => {
      const index = children.length;
      let resolveExit: (code: number) => void = () => {};
      const exited = new Promise<number>((resolve) => {
        resolveExit = resolve;
      });
      let server: Server | undefined;
      const finish = (code: number) => {
        if (input.pipe) {
          authorityExited = true;
        }
        if (server?.listening) {
          server.close(() => resolveExit(code));
        } else {
          resolveExit(code);
        }
      };
      const child: HttpsChild = {
        pid: 1000 + index,
        exited,
        kill: (signal) => {
          events.push(`${index}:${signal}`);
          finish(signal === "SIGKILL" ? 137 : 0);
        },
        endInput: () => {
          events.push(`${index}:EOF`);
          finish(0);
        },
      };
      children.push({ child, finish });
      if (input.pipe) {
        expect(input.argv.slice(3, direct ? 6 : 5)).toEqual(
          direct
            ? ["direct-vmm", "https", "serve"]
            : ["runtime", "serve-managed-hostnames"]
        );
        server = createServer();
        servers.push(server);
        server.listen(socket, () => chmodSync(socket, 0o600));
        writeFileSync(
          `${socket}.identity`,
          JSON.stringify({ process: { pid: child.pid } }),
          { mode: 0o600 }
        );
      } else {
        if (failCaddy) {
          finish(1);
          return child;
        }
        const filename = input.argv[input.argv.indexOf("--config") + 1];
        if (!filename) {
          throw new Error("missing config");
        }
        configText = readFileSync(filename, "utf8");
        const admin = join(dirname(filename), "admin.sock");
        server = createServer();
        servers.push(server);
        server.listen(admin, () => chmodSync(admin, 0o600));
        const ca = join(
          input.env.XDG_DATA_HOME ?? "",
          "caddy/pki/authorities/local/root.crt"
        );
        mkdirSync(dirname(ca), { recursive: true, mode: 0o700 });
        writeFileSync(ca, CURRENT_CA_PEM, { mode: 0o600 });
      }
      return child;
    },
  };
  const opts = {
    direct,
    runtime: { binary: join(root, "hack-native"), home: root },
    caddyBinary: binary,
    caddySha256: hash("synthetic executable"),
    httpsPort: 443,
    dependencies: deps,
  };
  return {
    root,
    opts,
    authorityCalls,
    providerCalls: () => providerCalls,
    setUnavailable: (value: boolean) => {
      authorityUnavailable = value;
    },
    events,
    children,
    config: () => configText,
    wrongIdentity: () => {
      wrongIdentity = true;
    },
    wrongListener: () => {
      wrongListener = true;
    },
    wrongPeer: () => {
      wrongPeer = true;
    },
    rejectPeer: () => {
      peerAccepted = false;
    },
    peerProofCalls,
    foreign: () => {
      foreign = true;
    },
    fail: () => {
      failCaddy = true;
    },
  };
}

test("owns authority and Caddy lifetimes, writes strict routing config and preserves CA", async () => {
  const f = await fixture();
  const running = await startNativeProjectHttps(f.opts);
  cleanups.push(() => running.close());
  expect(f.config()).toContain("strict_sni_host on");
  expect(f.config()).toContain("skip_install_trust");
  expect(f.config()).toContain("uri /route?");
  expect(f.config()).toContain("request_header -X-Hack-Endpoint");
  expect(f.config()).toContain("header_up -X-Hack-Endpoint");
  expect(f.config()).toContain(
    "vars native_probe {http.request.header.X-Hack-Probe-Request}"
  );
  expect(f.config()).toContain("request_header -X-Hack-Probe-Request");
  expect(f.config()).toContain(
    "header_down X-Hack-Upstream-Proof {http.vars.native_probe}"
  );
  expect(f.config()).toContain("https://:443");
  expect(f.config()).toContain("bind 127.0.0.1");
  expect(f.config()).toContain("permission http http://127.0.0.1:18443/ask");
  const owner = await inspectActiveNativeHttpsOwner({
    runtime: f.opts.runtime,
    invoke: f.opts.dependencies.invoke,
  });
  expect(owner).toMatchObject({
    caPath: running.caPath,
    httpsPort: 443,
    listenerFingerprint: "a".repeat(64),
    caddyPid: 1001,
    caddyBinary: f.opts.caddyBinary,
  });
  await running.close();
  await running.close();
  expect(f.events).toEqual(["1:SIGTERM", "0:cooperative-stop", "0:EOF"]);
  expect(await readFile(running.caPath, "utf8")).toBe(CURRENT_CA_PEM);
  await expect(
    access(join(f.root, "native-https/owner.lock"))
  ).rejects.toThrow();
  await expect(
    access(join(f.root, "native-https/active-owner.json"))
  ).rejects.toThrow();
});
test("Direct HTTPS uses its bound authority at startup, on independent inspection and for the accepted peer", async () => {
  const f = await fixture(true);
  const {
    runtime,
    dependencies: { invoke },
  } = f.opts;
  await ensureNativeHttpsOwner({
    binding: {
      runtime,
      frontend: { binary: process.execPath, sha256: "a".repeat(64) },
      runtimeSha256: "b".repeat(64),
      pool: {
        kind: "direct",
        owner: "a".repeat(32),
        bootId: "12345678-1234-1234-1234-123456789abc",
      },
      caddyBinary: f.opts.caddyBinary,
      caddySha256: f.opts.caddySha256,
      httpsPort: f.opts.httpsPort,
      certificateNameLimit: 256,
    },
    spawnOwner: async () => undefined,
  });
  const running = await startNativeProjectHttps(f.opts);
  cleanups.push(() => running.close());
  const owner = await inspectActiveNativeHttpsOwner({ runtime, invoke });
  const peer = () =>
    verifyActiveNativeHttpsConnection({
      runtime,
      owner,
      peerPort: 52_341,
      invoke,
    });
  await peer();
  expect(f.peerProofCalls.length).toBe(1);
  const before = f.authorityCalls.length;
  f.setUnavailable(true);
  try {
    await expectClosedRefusal(peer(), "ownership verification failed");
  } finally {
    f.setUnavailable(false);
  }
  expect(f.authorityCalls.length).toBe(before + 1);
  expect(f.peerProofCalls.length).toBe(1);
  await running.close();
  expect(f.authorityCalls.length).toBeGreaterThanOrEqual(7);
  for (const args of f.authorityCalls) {
    expect(args).toEqual(["direct-vmm", "https", "inspect", "--json"]);
  }
});
async function borrowedFixture(branch: string | null = null) {
  const f = await fixture(true);
  const { runtime, caddyBinary, caddySha256, httpsPort } = f.opts;
  const selection = { caddyBinary, caddySha256, httpsPort };
  const original = join(f.root, "other-cli");
  await writeFile(original, "original", { mode: 0o700 });
  await writeFile(runtime.binary, "runtime", { mode: 0o700 });
  const pool = {
    kind: "direct",
    owner: "a".repeat(32),
    bootId: "12345678-1234-1234-1234-123456789abc",
  } as const;
  const configuration = await ensureNativeHttpsOwner({
    binding: {
      runtime,
      pool,
      frontend: { binary: original, sha256: hash("original") },
      runtimeSha256: hash("runtime"),
      ...selection,
      certificateNameLimit: 256,
    },
    spawnOwner: async () => undefined,
  });
  const scope = {
    projectRoot: f.root,
    projectDir: join(f.root, ".hack"),
    nativeHome: f.root,
    branch,
  };
  const run = {
    owner: "b".repeat(32),
    run: "c".repeat(32),
    namespace: nativeAuthoredProjectNamespace(scope),
    planId: "e".repeat(64),
    direct: { phase: "running", boot: "01234567-1234-4567-89ab-123456789abc" },
  } as const;
  const identity = nativeHttpsLeaseIdentity(configuration, {
    run: run.run,
    attempt: run.owner,
    namespace: run.namespace,
    planId: run.planId,
  });
  const root = nativeHttpsOwnerRoot(runtime.home);
  const lease = join(root, "leases", `${identity.leaseId}.json`);
  await nativeHttpsWriteNew(lease, identity);
  const running = await startNativeProjectHttps(f.opts);
  cleanups.push(() => running.close());
  const proofs: string[][] = [];
  const state = { valid: true, afterProof: async () => {} };
  const invoke: typeof invokeNativeRuntime = async (req) => {
    if (req.args[2] === "verify") {
      proofs.push([...req.args]);
      await state.afterProof();
      return { verified: state.valid };
    }
    if (!f.opts.dependencies.invoke) {
      throw new Error("missing listener fixture");
    }
    return f.opts.dependencies.invoke(req);
  };
  const opts = { ctx: { runtime, scope, invoke }, run, selection };
  return {
    f,
    opts,
    proofs,
    state,
    original,
    lease,
    identity,
    configuration,
    config: join(root, "configuration.json"),
    proof: [
      "direct-vmm",
      "https",
      "verify",
      "acquire",
      pool.owner,
      pool.bootId,
      run.namespace,
      run.owner,
      run.run,
      run.planId,
      "--json",
    ],
  };
}

async function addressFixture(authored?: { branch: string | null }) {
  const fixture = await borrowedFixture(authored?.branch);
  const { ctx, selection } = fixture.opts;
  mkdirSync(ctx.scope.projectDir, { mode: 0o700 });
  const run = {
    ...fixture.opts.run,
    profiles: [],
    aws: null,
    effectiveEnvName: null,
  };
  if (!authored) {
    await saveNativeProjectRun({ ...ctx.scope, run });
  }
  const view: DirectStatus = {
    phase: "running",
    boot: run.direct.boot,
    plan: run.planId,
    running: true,
    ready: true,
    services: ["web"],
    completed: [],
    containers: [
      {
        id: "web",
        state: "running",
        pid: 12,
        exit_code: 0,
        memory_current_bytes: 0,
      },
    ],
    forwards: [
      { service_id: "web", host_port: 8000, guest_port: 80, published: false },
    ],
    routes: [{ service: "web", hostname: "web.hack", target: 80, port: 8000 }],
  };
  const input = {
    selection,
    direct: { ctx, run, view },
    addresses: new Map([["web", ["https://web.hack"]]]),
    composeYaml:
      'services: {web: {labels: {caddy: web.hack, caddy.reverse_proxy: "{{upstreams 80}}"}}}',
  };
  return { ...fixture, input };
}

async function routedAuthoredFixture(branch: string | null) {
  const fixture = await addressFixture({ branch });
  const { input } = fixture;
  const { ctx, run, view } = input.direct;
  const { projectDir, projectRoot } = ctx.scope;
  const store = join(projectDir, ".internal", "native-authored-runs");
  mkdirSync(store, { recursive: true, mode: 0o700 });
  await writeFile(join(store, ".gitignore"), "*\n", { mode: 0o600 });
  const encode = await authoredDirectEncoder(ctx.scope);
  const mapping = join(store, `${hash(JSON.stringify(branch))}.json`);
  await writeFile(mapping, encode({ ...run, profiles: ["ui"] }), {
    mode: 0o600,
  });
  const configure = (port: number | null) =>
    writeFile(
      join(projectDir, "hack.config.json"),
      JSON.stringify({
        schema_version: 1,
        name: "web",
        runtime: { engine: "native" },
        oauth: port === null ? undefined : { enabled: true },
        profiles: ["ui", "extra"],
        services: {
          web: {
            profiles: ["ui"],
            image: `sha256:${"d".repeat(64)}`,
            command: { exec: ["/bin/true"] },
          },
        },
        routes:
          port === null
            ? undefined
            : { http: { site: { service: "web", port, hostname: "project" } } },
      })
    );
  await configure(80);
  const dev = `${branch ? `${branch}.` : ""}web.hack.local`;
  const alias = dev.replace(".local", ".gy");
  const live = {
    ...view,
    routes: [dev, alias].map((hostname) => ({
      hostname,
      service: "web",
      target: 80,
      port: 8000,
    })),
  };
  let reads = 0;
  const invoke: typeof invokeNativeRuntime = async (call) => {
    if (call.args[1] === "project") {
      expect(call.args).toEqual(["direct-vmm", "project", "ps", "--json"]);
      reads++;
      return live;
    }
    return await ctx.invoke(call);
  };
  const env = {
    HACK_NATIVE_BINARY: ctx.runtime.binary,
    HACK_NATIVE_HOME: ctx.runtime.home,
    HACK_NATIVE_CADDY_BINARY: input.selection.caddyBinary,
    HACK_NATIVE_CADDY_SHA256: input.selection.caddySha256,
    HACK_NATIVE_HTTPS_PORT: String(input.selection.httpsPort),
    HACK_CONFIG_COMPILER_BINARY: compiler,
    HACK_GLOBAL_CONFIG_PATH: join(projectRoot, "global.json"),
    XDG_CONFIG_HOME: join(projectRoot, "config"),
  };
  const before = Object.keys(env).map(
    (key) => [key, process.env[key]] as const
  );
  cleanups.push(async () => {
    for (const [key, value] of before) {
      restoreEnv(key, value);
    }
  });
  Object.assign(process.env, env);
  return {
    ...fixture,
    configure,
    mapping,
    live,
    dev,
    alias,
    env,
    reads: () => reads,
    request: { ...ctx, invoke },
  };
}

test("authored Direct ps and open verify the exact branch host, selected alias, upstream and held run", async () => {
  const {
    request,
    env,
    configure,
    live,
    dev,
    alias,
    proofs,
    proof,
    mapping,
    state,
  } = await routedAuthoredFixture("test");
  const observe = (
    open?: Awaited<ReturnType<typeof nativeAuthoredOpenTarget>>
  ) =>
    observeNativeAuthoredRoutes(request, {
      ps: nativeAuthoredProjectPs,
      env,
      open,
    });
  const target = await runtimeEngineScope.run(
    { engine: "native", engine_source: "project" },
    async () => {
      const { tryNativeComposeOpenResult } = await import(
        "../src/lib/native-compose-open.ts"
      );
      return await tryNativeComposeOpenResult({
        cwd: request.scope.projectRoot,
        instance: "test",
        prefer: "dev",
      });
    }
  );
  if (target?.kind !== "authored") {
    throw new Error("expected the selected authored target");
  }
  expect((await observe(target)).result.items[0]?.address).toBe(
    `https://${dev}`
  );
  expect((await observe()).result.items[0]?.address).toBe(`https://${alias}`);
  expect(proofs).toEqual([proof, proof]);
  await configure(81);
  expect((await observe()).route).toBeUndefined();
  await configure(80);
  live.routes.shift();
  expect((await observe(target)).route).toBeUndefined();
  expect(proofs).toEqual([proof, proof]);
  state.afterProof = () => configure(81);
  expect((await observe()).route).toBeUndefined();
  expect(proofs).toEqual([proof, proof, proof]);
  await configure(80);
  state.afterProof = async () => {
    const moved = `${mapping}.old`;
    await rename(mapping, moved);
    await copyFile(moved, mapping);
  };
  await expect(observe()).rejects.toThrow();
  expect(proofs).toEqual([proof, proof, proof, proof]);
}, 30_000);

test("authored Direct detached up confirms all saved hosts and detects a newly declared route", async () => {
  const { request, configure, live, proof, proofs, reads, mapping, env } =
    await routedAuthoredFixture("test");
  const { projectRoot, branch } = request.scope;
  const original = await readFile(mapping);
  const answer = async () => {
    const output: string[] = [];
    const write = spyOn(process.stdout, "write").mockImplementation(
      (chunk: string | Uint8Array) => {
        output.push(String(chunk));
        return true;
      }
    );
    try {
      const code = await answerNativeAlreadyRunning({
        native: request.runtime,
        json: true,
        selection: { path: projectRoot },
        resolveAuthored: async () => ({ projectRoot, branch }),
        resolveProject: () => Promise.reject(new Error("unexpected project")),
        resolveBranch: () => Promise.reject(new Error("unexpected branch")),
        authoredPs: (input) =>
          nativeAuthoredProjectPs({ ...input, invoke: request.invoke }),
      });
      expect(code).toBe(0);
      return JSON.parse(output.join("")).data;
    } finally {
      write.mockRestore();
    }
  };
  const unverified = async () => {
    await expect(answer()).rejects.toMatchObject({
      code: "E_STARTUP_INCOMPLETE",
      message: expect.stringContaining("could not confirm its HTTPS routes"),
    });
  };
  const ready = { alreadyRunning: true, readiness: "ready" };
  expect(await answer()).toMatchObject(ready);
  expect(proofs).toEqual([proof]);
  process.env.HACK_NATIVE_HTTPS_PORT = "19443";
  await unverified();
  process.env.HACK_NATIVE_HTTPS_PORT = env.HACK_NATIVE_HTTPS_PORT;
  await configure(81);
  await unverified();
  await configure(80);
  const routes = [...live.routes];
  live.routes.shift(); // The preferred alias alone is insufficient.
  await unverified();
  live.routes.push(...live.routes);
  await unverified();
  live.routes.splice(0);
  await unverified();
  await configure(null);
  expect(await answer()).toMatchObject(ready);
  live.routes.push(...routes);
  await unverified();
  expect(proofs).toEqual([proof]);
  await configure(80);
  expect(await answer()).toMatchObject(ready);
  expect(proofs).toEqual([proof, proof]);
  expect(reads()).toBe(9);
  expect(await readFile(mapping)).toEqual(original);
}, 30_000);

test("mixed authored Direct status ignores a stale registry address and rechecks the live lease on every read", async () => {
  const { request, alias, proof, proofs, reads, lease, live, input } =
    await routedAuthoredFixture(null);
  const { projectRoot, projectDir } = request.scope;
  const [base] = await buildProjectViews({
    registryProjects: [
      {
        id: "1".repeat(12),
        name: "web",
        projectDirName: ".hack",
        projectDir,
        repoRoot: projectRoot,
        createdAt: "2026-01-01T00:00:00Z",
        devHost: "stale.hack.local",
      },
    ],
    runtime: [],
    runtimeOk: false,
    filter: null,
    includeUnregistered: false,
    muxSessions: [],
  });
  if (!base || base.projectFormat !== "native") {
    throw new Error("missing authored registration");
  }
  const engineSelection = {
    engine: "native",
    engine_source: "project",
  } as const;
  const inspect = async (inspectRoutes = true) => {
    const observation = await runtimeEngineScope.run(engineSelection, () =>
      observeNativeProject({
        view: base,
        inspectRoutes,
        authoredPs: (opts) =>
          nativeAuthoredProjectPs({ ...opts, invoke: request.invoke }),
      })
    );
    const view = { ...base, engineSelection, observation };
    const routes = await __testOnlyProjectsCommand.inspectProjectViewRoutes({
      view,
      runtimeOk: false,
      caddyIp: null,
      lookup: async () => ({ state: "no-answer" }),
    });
    const text = JSON.stringify(serializeProjectView({ ...view, routes }));
    expect(text).not.toContain(input.direct.run.owner);
    expect(text).not.toContain(request.runtime.binary);
    return { state: observation.state, routes };
  };
  const absent = { state: "running", routes: [] } as const;
  expect(await inspect(false)).toEqual(absent);
  expect(proofs).toEqual([]);
  expect(await inspect()).toMatchObject({
    state: "running",
    routes: [{ url: `https://${alias}`, service: "web", serving: true }],
  });
  expect(reads()).toBe(2);
  expect(proofs).toEqual([proof]);
  process.env.HACK_NATIVE_HTTPS_PORT = "19443";
  expect(await inspect()).toEqual(absent);
  process.env.HACK_NATIVE_HTTPS_PORT = "443";
  await rename(lease, `${lease}.moved`);
  expect(await inspect()).toEqual(absent);
  live.ready = false;
  expect(await inspect()).toEqual({ state: "degraded", routes: [] });
  live.boot = "00000000-0000-0000-0000-000000000000";
  expect(await inspect()).toEqual({ state: "unknown", routes: [] });
  expect(reads()).toBe(6);
  expect(proofs).toEqual([proof]);
}, 30_000);

test("Direct addresses require the observed boot, hostname, listener, service and HTTP upstream", async () => {
  const { input, f, proofs, proof } = await addressFixture();
  const before = f.providerCalls();
  const wrong = new Map([
    ["web", ["http://web.hack", "https://web.hack:8443", "https://other.hack"]],
    ["other", ["https://web.hack"]],
  ]);
  const { direct } = input;
  for (const change of [
    { selection: undefined },
    { addresses: wrong },
    { composeYaml: input.composeYaml.replace("80", "81") },
    { composeYaml: input.composeYaml.replace("80", "https 80") },
    { composeYaml: input.composeYaml.replace("80", "h2c 80") },
    { direct: { ...direct, view: { ...direct.view, boot: null } } },
    { direct: { ...direct, view: { ...direct.view, ready: false } } },
    { direct: { ...direct, view: { ...direct.view, containers: [] } } },
  ]) {
    expect((await observedDirectAddresses({ ...input, ...change })).size).toBe(
      0
    );
  }
  expect(f.providerCalls()).toBe(before);
  expect(proofs).toEqual([]);
  wrong.get("web")?.push("https://web.hack");
  expect(await observedDirectAddresses({ ...input, addresses: wrong })).toEqual(
    input.addresses
  );
  expect(proofs).toEqual([proof]);
});

test("Direct addresses require the runtime path that owns the HTTPS lease", async () => {
  const { input, f, proofs, proof } = await addressFixture();
  const { ctx } = input.direct;
  // A second installation can read the same VM but cannot vouch for its listener.
  const binary = join(f.root, "second-runtime");
  await copyFile(ctx.runtime.binary, binary);
  const other = { ...ctx, runtime: { ...ctx.runtime, binary } };
  const before = f.providerCalls();
  const routes = await observedDirectAddresses({
    ...input,
    direct: { ...input.direct, ctx: other },
  });
  expect(routes.size).toBe(0);
  expect(f.providerCalls()).toBe(before);
  expect(proofs).toEqual([]);
  expect(await observedDirectAddresses(input)).toEqual(input.addresses);
  expect(proofs).toEqual([proof]);
});

test("mixed status verifies the same boot once and never serializes private route evidence", async () => {
  const { input, proofs, proof, lease } = await addressFixture();
  const { ctx, run, view: live } = input.direct;
  const { projectRoot, projectDir } = ctx.scope;
  const project = {
    id: "1".repeat(12),
    name: "verified",
    projectDirName: ".hack" as const,
    projectDir,
    repoRoot: projectRoot,
    createdAt: "2026-01-01T00:00:00Z",
  };
  await writeFile(join(projectDir, "docker-compose.yml"), input.composeYaml);
  await writeFile(
    join(projectDir, "hack.config.json"),
    JSON.stringify({
      name: project.name,
      runtime: { engine: "native" },
    })
  );
  const [base] = await buildProjectViews({
    registryProjects: [project],
    runtime: [],
    runtimeOk: false,
    filter: null,
    includeUnregistered: false,
    muxSessions: [],
  });
  if (!base) {
    throw new Error("missing registered project");
  }
  const engineSelection = {
    engine: "native",
    engine_source: "project",
  } as const;
  let reads = 0;
  const observe = () =>
    runtimeEngineScope.run(engineSelection, () =>
      observeNativeProject({
        view: base,
        ps: (request) =>
          directPs(
            {
              ...request,
              invoke: async (call) => {
                if (call.args[1] === "project") {
                  reads++;
                  return live;
                }
                return ctx.invoke(call);
              },
            },
            run
          ),
      })
    );
  const env = {
    HACK_NATIVE_BINARY: ctx.runtime.binary,
    HACK_NATIVE_HOME: ctx.runtime.home,
    HACK_NATIVE_CADDY_BINARY: input.selection.caddyBinary,
    HACK_NATIVE_CADDY_SHA256: input.selection.caddySha256,
    HACK_NATIVE_HTTPS_PORT: String(input.selection.httpsPort),
    XDG_CONFIG_HOME: join(projectRoot, "config"),
  };
  const before = Object.keys(env).map(
    (key) => [key, process.env[key]] as const
  );
  try {
    Object.assign(process.env, env);
    const observation = await observe();
    expect(observation.state).toBe("running");
    const view = { ...base, engineSelection, observation };
    const inspect = () =>
      __testOnlyProjectsCommand.inspectProjectViewRoutes({
        view,
        runtimeOk: false,
        caddyIp: null,
        lookup: async () => ({ state: "no-answer" }),
      });
    const routes = await inspect();
    expect(routes).toMatchObject([
      { url: "https://web.hack", service: "web", serving: true },
    ]);
    const json = JSON.stringify(serializeProjectView({ ...view, routes }));
    expect(json).not.toContain(run.owner);
    expect(json).not.toContain(ctx.runtime.binary);
    expect(json).not.toContain(run.direct.boot);
    process.env.HACK_NATIVE_HTTPS_PORT = "19443";
    expect(await inspect()).toEqual([]);
    process.env.HACK_NATIVE_HTTPS_PORT = env.HACK_NATIVE_HTTPS_PORT;
    await rename(lease, `${lease}.moved`);
    expect(await inspect()).toEqual([]);
    expect(reads).toBe(1);
    expect(proofs).toEqual([proof]);
  } finally {
    for (const [key, value] of before) {
      restoreEnv(key, value);
    }
  }
});

test("Direct addresses disappear when the lease or saved run changes during verification", async () => {
  const { input, state, proofs, proof, lease } = await addressFixture();
  const { ctx, run } = input.direct;
  state.afterProof = async () => rename(lease, `${lease}.moved`);
  expect((await observedDirectAddresses(input)).size).toBe(0);
  await rename(`${lease}.moved`, lease);
  state.afterProof = () =>
    saveNativeProjectRun({
      ...ctx.scope,
      expected: run,
      run: { ...run, direct: { phase: "idle", boot: null } },
    });
  expect((await observedDirectAddresses(input)).size).toBe(0);
  expect(proofs).toEqual([proof, proof]);
});

test("canceling Direct address inspection propagates the caller's reason", async () => {
  const { input, state } = await addressFixture();
  const controller = new AbortController();
  const reason = new Error("stopped observing");
  state.afterProof = async () => controller.abort(reason);
  const ctx = { ...input.direct.ctx, signal: controller.signal };
  await expect(
    observedDirectAddresses({ ...input, direct: { ...input.direct, ctx } })
  ).rejects.toBe(reason);
});

test("a different client can borrow the same Direct HTTPS owner without acquiring or releasing", async () => {
  const { opts, proofs, proof, state, lease } = await borrowedFixture();
  const before = await lstat(lease);
  const borrowed = await borrowDirectHttps(opts);
  expect(borrowed.httpsPort).toBe(443);
  await borrowed.current();
  expect(proofs).toEqual([proof, proof]);
  expect((await lstat(lease)).ino).toBe(before.ino);
  state.valid = false;
  await expectClosedRefusal(borrowed.current(), "HTTPS");
  expect(proofs).toEqual([proof, proof, proof]);
});

test("Direct HTTPS resume rejects changed selections and an already released lease before provider I/O", async () => {
  const { opts, f, identity, configuration } = await borrowedFixture();
  const before = f.providerCalls();
  for (const selection of [
    { httpsPort: 19_443 },
    { caddyBinary: opts.ctx.runtime.binary },
    { caddySha256: "f".repeat(64) },
  ]) {
    await expectClosedRefusal(
      borrowDirectHttps({
        ...opts,
        selection: { ...opts.selection, ...selection },
      }),
      "HTTPS"
    );
  }
  for (const changed of [
    { run: "1".repeat(32) },
    { owner: "2".repeat(32) },
    { namespace: "3".repeat(64) },
    { planId: "4".repeat(64) },
  ]) {
    await expectClosedRefusal(
      borrowDirectHttps({
        ...opts,
        run: { ...opts.run, ...changed },
      }),
      "HTTPS"
    );
  }
  await nativeHttpsRecordRelease({
    version: 1,
    identity,
    binding: configuration.binding,
    finalOwner: false,
  });
  await expectClosedRefusal(borrowDirectHttps(opts), "HTTPS");
  expect(f.providerCalls()).toBe(before);
});

test.each([
  "lease",
  "config",
  "original",
] as const)("Direct HTTPS resume rejects even a byte-identical replacement of %s", async (name) => {
  const f = await borrowedFixture();
  const borrowed = await borrowDirectHttps(f.opts);
  const path = f[name];
  await rename(path, `${path}.old`);
  await writeFile(path, await readFile(`${path}.old`), {
    mode: name === "original" ? 0o700 : 0o600,
    flag: "wx",
  });
  await expectClosedRefusal(borrowed.current(), "HTTPS");
});

test("Direct HTTPS resume rechecks the lease after the claim proof and refuses same-length owner edits", async () => {
  const { lease, original, opts, state, proofs, proof } =
    await borrowedFixture();
  state.afterProof = async () => rename(lease, `${lease}.moved`);
  await expectClosedRefusal(borrowDirectHttps(opts), "HTTPS");
  expect(proofs).toEqual([proof]);
  await rename(`${lease}.moved`, lease);
  state.afterProof = async () => {};
  const borrowed = await borrowDirectHttps(opts);
  await writeFile(original, "replaced");
  await expectClosedRefusal(borrowed.current(), "HTTPS");
});

test("Direct HTTPS resume requires the live authority and the exact lease contents", async () => {
  const { f, opts, lease, identity, proofs } = await borrowedFixture();
  f.setUnavailable(true);
  await expectClosedRefusal(borrowDirectHttps(opts), "HTTPS");
  f.setUnavailable(false);
  for (const text of [
    JSON.stringify({ ...identity, attempt: "9".repeat(32) }),
    JSON.stringify({ ...identity, extra: true }),
    JSON.stringify(identity).replace("{", '{"version":0,'),
  ]) {
    await writeFile(lease, `${text}\n`);
    await expectClosedRefusal(borrowDirectHttps(opts), "HTTPS");
  }
  expect(proofs).toEqual([]);
});

test("Direct route verification covers the entire active review once", () => {
  const service = {
    active: true,
    routing: { hostnames: ["web.hack"], port: 80 },
  };
  const routes = directHttpsRoutes({
    services: {
      web: service,
      other: { ...service, active: false },
      db: { active: true },
    },
  });
  const web = { service: "web", hostname: "web.hack", target: 80, port: 8000 };
  expect(routes.match({ routes: [web] })).toEqual(new Set(["web"]));
  for (const rows of [
    [],
    [web, web],
    [{ ...web, service: "db" }],
    [{ ...web, target: 81 }],
    [{ ...web, hostname: "other.hack" }],
  ]) {
    expect(() => routes.match({ routes: rows })).toThrow("HTTPS");
  }
  expect(() =>
    directHttpsRoutes({ services: { web: service, other: service } })
  ).toThrow("HTTPS");
});

test("an invalid shared owner binding stops inspection before either provider is queried", async () => {
  const f = await fixture();
  const running = await startNativeProjectHttps(f.opts);
  cleanups.push(() => running.close());
  const before = f.providerCalls();
  const shared = join(f.root, "native-https/shared-owner");
  mkdirSync(shared, { mode: 0o700 });
  const config = join(shared, "configuration.json");
  const inspect = () =>
    inspectActiveNativeHttpsOwner({
      runtime: f.opts.runtime,
      invoke: f.opts.dependencies.invoke,
    });
  await expectClosedRefusal(inspect(), "ownership verification failed");
  await writeFile(config, "{}", { flag: "wx", mode: 0o600 });
  await expectClosedRefusal(inspect(), "ownership verification failed");
  expect(f.providerCalls()).toBe(before);
});
test("owner receipt verifier refuses a replaced listener", async () => {
  const f = await fixture();
  const running = await startNativeProjectHttps(f.opts);
  cleanups.push(() => running.close());
  f.wrongListener();
  await expectClosedRefusal(
    inspectActiveNativeHttpsOwner({
      runtime: f.opts.runtime,
      invoke: f.opts.dependencies.invoke,
    }),
    "ownership verification failed"
  );
});
test("peer proof requires the accepted socket and exact receipted listener", async () => {
  const f = await fixture();
  const running = await startNativeProjectHttps(f.opts);
  cleanups.push(() => running.close());
  const owner = await inspectActiveNativeHttpsOwner({
    runtime: f.opts.runtime,
    invoke: f.opts.dependencies.invoke,
  });
  await verifyActiveNativeHttpsConnection({
    runtime: f.opts.runtime,
    owner,
    peerPort: 52_341,
    invoke: f.opts.dependencies.invoke,
  });
  expect(f.peerProofCalls).toContainEqual([
    "runtime",
    "inspect-host-listener",
    "--pid",
    "1001",
    "--port",
    "443",
    "--executable",
    f.opts.caddyBinary,
    "--peer-port",
    "52341",
    "--json",
  ]);
  f.wrongPeer();
  await expectClosedRefusal(
    verifyActiveNativeHttpsConnection({
      runtime: f.opts.runtime,
      owner,
      peerPort: 52_342,
      invoke: f.opts.dependencies.invoke,
    }),
    "ownership verification failed"
  );
  const other = await fixture();
  const otherRunning = await startNativeProjectHttps(other.opts);
  cleanups.push(() => otherRunning.close());
  const otherOwner = await inspectActiveNativeHttpsOwner({
    runtime: other.opts.runtime,
    invoke: other.opts.dependencies.invoke,
  });
  other.rejectPeer();
  await expectClosedRefusal(
    verifyActiveNativeHttpsConnection({
      runtime: other.opts.runtime,
      owner: otherOwner,
      peerPort: 52_343,
      invoke: other.opts.dependencies.invoke,
    }),
    "ownership verification failed"
  );
});
test("owner receipt verifier refuses CA rotation", async () => {
  const f = await fixture();
  const running = await startNativeProjectHttps(f.opts);
  cleanups.push(() => running.close());
  await writeFile(running.caPath, OLD_CA_PEM);
  await expectClosedRefusal(
    inspectActiveNativeHttpsOwner({
      runtime: f.opts.runtime,
      invoke: f.opts.dependencies.invoke,
    }),
    "ownership verification failed"
  );
});
test("owner receipt verifier refuses a dead frontend challenge even while children remain", async () => {
  const f = await fixture();
  const running = await startNativeProjectHttps(f.opts);
  cleanups.push(() => running.close());
  await rm(join(f.root, "native-https/owner.sock"));
  await expectClosedRefusal(
    inspectActiveNativeHttpsOwner({
      runtime: f.opts.runtime,
      invoke: f.opts.dependencies.invoke,
    }),
    "ownership verification failed"
  );
});
test("owner receipt verifier refuses malformed or publicly readable receipts", async () => {
  const f = await fixture();
  const running = await startNativeProjectHttps(f.opts);
  cleanups.push(() => running.close());
  const receipt = join(f.root, "native-https/active-owner.json");
  const original = await readFile(receipt);
  await writeFile(receipt, "{}");
  await expectClosedRefusal(
    inspectActiveNativeHttpsOwner({
      runtime: f.opts.runtime,
      invoke: f.opts.dependencies.invoke,
    }),
    "ownership verification failed"
  );
  await writeFile(receipt, original);
  await chmod(receipt, 0o644);
  await expectClosedRefusal(
    inspectActiveNativeHttpsOwner({
      runtime: f.opts.runtime,
      invoke: f.opts.dependencies.invoke,
    }),
    "ownership verification failed"
  );
  await chmod(receipt, 0o600);
});
test("owner challenge refuses a valid receipt with a different signing key", async () => {
  const f = await fixture();
  const running = await startNativeProjectHttps(f.opts);
  cleanups.push(() => running.close());
  const receipt = join(f.root, "native-https/active-owner.json");
  const original = await readFile(receipt);
  const parsed = JSON.parse(original.toString("utf8"));
  const foreign = generateKeyPairSync("ed25519");
  parsed.owner.publicKey = foreign.publicKey
    .export({ format: "der", type: "spki" })
    .toString("base64");
  await writeFile(receipt, JSON.stringify(parsed));
  await expectClosedRefusal(
    inspectActiveNativeHttpsOwner({
      runtime: f.opts.runtime,
      invoke: f.opts.dependencies.invoke,
    }),
    "ownership verification failed"
  );
  await writeFile(receipt, original);
});
test("owner socket preparation failure retires only its bound socket and lock", async () => {
  const f = await fixture();
  await expect(
    startNativeProjectHttps({
      ...f.opts,
      dependencies: {
        ...f.opts.dependencies,
        afterOwnerSocketPublish: async () => {
          throw new Error("simulated socket preparation failure");
        },
      },
    })
  ).rejects.toThrow("startup failed (owner-challenge)");
  expect(f.children).toHaveLength(0);
  await expect(
    access(join(f.root, "native-https/owner.lock"))
  ).rejects.toThrow();
  await expect(
    access(join(f.root, "native-https/owner.sock"))
  ).rejects.toThrow();
});
test("refuses foreign authority without spawning or terminating any process", async () => {
  const f = await fixture();
  f.foreign();
  await expect(startNativeProjectHttps(f.opts)).rejects.toThrow();
  expect(f.children).toHaveLength(0);
  expect(f.events).toEqual([]);
});
test("invalid executable pin, aliases and unsafe ports refuse before processes", async () => {
  const f = await fixture();
  await expect(
    startNativeProjectHttps({ ...f.opts, caddySha256: "0".repeat(64) })
  ).rejects.toThrow();
  const alias = join(f.root, "alias");
  await symlink(f.opts.caddyBinary, alias);
  await expect(
    startNativeProjectHttps({ ...f.opts, caddyBinary: alias })
  ).rejects.toThrow();
  for (const httpsPort of [0, 65_536, 1.5]) {
    await expect(
      startNativeProjectHttps({ ...f.opts, httpsPort })
    ).rejects.toThrow();
  }
  expect(f.children).toHaveLength(0);
});
test("startup child failure closes only its owned authority and retains persistent data", async () => {
  const f = await fixture();
  f.fail();
  await expect(startNativeProjectHttps(f.opts)).rejects.toThrow();
  expect(f.events).toContain("0:EOF");
  await access(join(f.root, "native-https/data"));
});
test("exclusive lifetime refuses a second owner and reports child exit", async () => {
  const f = await fixture();
  const running = await startNativeProjectHttps(f.opts);
  cleanups.push(() => running.close());
  await expect(startNativeProjectHttps(f.opts)).rejects.toThrow();
  expect(f.children).toHaveLength(2);
  f.children[1]?.finish(23);
  expect(await running.exited).toEqual({ component: "caddy", code: 23 });
  await running.close();
});

test("a mismatched authority PID cannot authorize Caddy startup", async () => {
  const f = await fixture();
  f.wrongIdentity();
  await expect(startNativeProjectHttps(f.opts)).rejects.toThrow();
  expect(f.children).toHaveLength(1);
  expect(f.events).toContain("0:EOF");
});

test("default authority child receives a real FIFO and remains owned until EOF", async () => {
  const directory = await mkdtemp(join(tmpdir(), "https-fifo-test-"));
  const marker = join(directory, "ready");
  const child = spawnNativeHttpsChild({
    argv: [
      process.execPath,
      "-e",
      "const fs=require('node:fs'); if(!fs.fstatSync(0).isFIFO())process.exit(42); fs.writeFileSync(process.argv[1],'fifo'); const b=Buffer.alloc(1); while(fs.readSync(0,b,0,1,null)>0){}",
      marker,
    ],
    env: { PATH: "/usr/bin:/bin" },
    pipe: true,
  });
  try {
    for (let attempt = 0; attempt < 100; attempt++) {
      if (await Bun.file(marker).exists()) {
        break;
      }
      await Bun.sleep(10);
    }
    expect(await readFile(marker, "utf8")).toBe("fifo");
    let finished = false;
    void child.exited.then(() => {
      finished = true;
    });
    await Bun.sleep(20);
    expect(finished).toBe(false);
    child.endInput();
    expect(
      await Promise.race([child.exited, Bun.sleep(2000).then(() => -1)])
    ).toBe(0);
  } finally {
    child.endInput();
    child.kill("SIGKILL");
    await child.exited;
    await rm(directory, { recursive: true, force: true });
  }
});

test("native shell owner observes FIFO EOF without inherited writer", async () => {
  const child = spawnNativeHttpsChild({
    argv: ["/bin/sh", "-c", "test -p /dev/stdin || exit 42; cat >/dev/null"],
    env: { PATH: "/usr/bin:/bin" },
    pipe: true,
  });
  try {
    await Bun.sleep(30);
    child.endInput();
    expect(
      await Promise.race([child.exited, Bun.sleep(2000).then(() => -1)])
    ).toBe(0);
  } finally {
    child.endInput();
    child.kill("SIGKILL");
    await child.exited;
  }
});

for (const changed of [false, true]) {
  test(`shutdown ${changed ? "refuses changed" : "recovers exact dead"} authority receipt`, async () => {
    const { opts, root } = await fixture();
    const invoke = opts.dependencies.invoke!;
    let stale = false;
    let recovered = false;
    let observed:
      | {
          socket: string;
          authority: {
            present: boolean;
            sha256: string;
            process_present: boolean;
            socket_present: boolean;
          };
        }
      | undefined;
    opts.dependencies = {
      ...opts.dependencies,
      invoke: async (request) => {
        if (request.args[1] === "recover-hostname-authority") {
          expect(changed).toBe(false);
          expect(request.args).toContain(observed!.authority.sha256);
          recovered = true;
          stale = false;
          return {};
        }
        const result = await invoke(request);
        if (
          !stale &&
          result &&
          typeof result === "object" &&
          "authority" in result &&
          (result as typeof observed)?.authority.sha256
        ) {
          observed = result as typeof observed;
        }
        if (stale) {
          return {
            ...observed,
            authority: {
              ...observed!.authority,
              process_present: false,
              sha256: changed ? "f".repeat(64) : observed!.authority.sha256,
            },
          };
        }
        return result;
      },
    };
    const frontend = await startNativeProjectHttps(opts);
    stale = true;
    if (changed) {
      await expect(frontend.close()).rejects.toThrow(
        "ownership verification failed"
      );
      expect(recovered).toBe(false);
      await access(join(root, "native-https/owner.lock"));
    } else {
      await frontend.close();
      expect(recovered).toBe(true);
      await expect(
        access(join(root, "native-https/owner.lock"))
      ).rejects.toThrow();
    }
  });
}

test("HTTPS port refusal happens before authority or certificate state is created", async () => {
  const f = await fixture();
  await expect(
    startNativeProjectHttps({
      ...f.opts,
      dependencies: {
        ...f.opts.dependencies,
        checkPort: async () => {
          throw new Error("Native HTTPS port 443 requires host permission.");
        },
      },
    })
  ).rejects.toThrow("requires host permission");
  expect(f.children).toHaveLength(0);
  await expect(access(join(f.root, "native-https"))).rejects.toThrow();
});

test("HTTPS errors preserve only reviewed codes and distinguish wall timeouts", () => {
  for (const code of [
    "ERR_SSL_TLSV1_ALERT_INTERNAL_ERROR",
    "ECONNREFUSED",
    "ERR_TLS_CERT_ALTNAME_INVALID",
  ]) {
    const error = nativeHttpsVerificationError({
      code,
      message: "secret peer URL",
      stack: "secret trace",
    });
    expect(error.message).toContain(code);
    expect(error.message).not.toContain("secret");
  }
  expect(
    nativeHttpsVerificationError({ code: "secret-value", message: "secret" })
      .message
  ).toContain("TLS_OR_TRANSPORT_ERROR");
  expect(
    nativeHttpsVerificationError(new Error("secret")).message
  ).not.toContain("secret");
  expect(
    nativeHttpsVerificationError({ code: "ECONNRESET" }, true).message
  ).toContain("VERIFICATION_TIMEOUT");
});

test("verification timeouts identify handshake versus HTTP response", () => {
  expect(
    nativeHttpsVerificationError(undefined, true, "handshake").message
  ).toContain("VERIFICATION_TIMEOUT_HANDSHAKE");
  expect(
    nativeHttpsVerificationError(undefined, true, "response").message
  ).toContain("VERIFICATION_TIMEOUT_RESPONSE");
});

test("real TLS verification pins loopback, SNI, Host and CA and bounds status parsing", async () => {
  const root = await mkdtemp(join(await realpath(tmpdir()), "https-wire-"));
  cleanups.push(() => rm(root, { recursive: true, force: true }));
  const cert = join(root, "cert.pem");
  const key = join(root, "key.pem");
  const generated = spawnSync(
    "/usr/bin/openssl",
    [
      "req",
      "-x509",
      "-newkey",
      "rsa:2048",
      "-nodes",
      "-days",
      "1",
      "-subj",
      "/CN=fixture.invalid",
      "-addext",
      "subjectAltName=DNS:fixture.invalid",
      "-addext",
      "basicConstraints=critical,CA:TRUE",
      "-keyout",
      key,
      "-out",
      cert,
    ],
    { stdio: "ignore", timeout: 10_000 }
  );
  expect(generated.status).toBe(0);
  const responsePath = join(root, "response");
  const seenPath = join(root, "seen");
  await writeFile(
    responsePath,
    "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n"
  );
  const script = join(root, "server.py");
  await writeFile(
    script,
    String.raw`import json,socket,ssl,sys,pathlib
root=pathlib.Path(sys.argv[1])
context=ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain(str(root/'cert.pem'),str(root/'key.pem'))
seen={}
def sni(sock,name,ctx): seen['sni']=name
context.set_servername_callback(sni)
server=socket.socket();server.bind(('127.0.0.1',0));server.listen(8)
print(server.getsockname()[1],flush=True)
while True:
 client,remote=server.accept()
 try:
  with context.wrap_socket(client,server_side=True) as conn:
   conn.settimeout(3)
   data=b''
   while b'\r\n\r\n' not in data:
    chunk=conn.recv(4096)
    if not chunk: break
    data+=chunk
   if data:
    seen.update(request=data.decode(),remote=remote[0],remote_port=remote[1])
    (root/'seen').write_text(json.dumps(seen))
    response=(root/'response').read_bytes()
    if (root/'echo-proof').exists():
     proof=next((line.split(b': ',1)[1] for line in data.split(b'\r\n') if line.startswith(b'X-Hack-Probe-Request: ')),b'')
     response=response.replace(b'\r\n\r\n',b'\r\nX-Hack-Upstream-Proof: '+proof+b'\r\n\r\n')
    conn.sendall(response)
 except (OSError,ssl.SSLError): client.close()
`
  );
  const child = Bun.spawn(["python3", "-I", "-S", script, root], {
    stdout: "pipe",
    stderr: "ignore",
  });
  cleanups.push(async () => {
    child.kill();
    await child.exited;
  });
  const reader = child.stdout.getReader();
  const announced = await reader.read();
  reader.releaseLock();
  const port = Number(new TextDecoder().decode(announced.value).trim());
  expect(Number.isInteger(port) && port > 0).toBe(true);
  const address = { port };
  expect(
    await verifyNativeHttpsHostname(
      "fixture.invalid",
      address.port,
      cert,
      "/health"
    )
  ).toEqual({ statusCode: 204 });
  expect(JSON.parse(await readFile(seenPath, "utf8"))).toMatchObject({
    sni: "fixture.invalid",
    request: expect.stringMatching(
      new RegExp(
        `^GET /health HTTP/1\\.1\\r\\nHost: fixture\\.invalid:${address.port}\\r\\nX-Hack-Probe-Request: [a-f0-9]{32}\\r\\nConnection: close\\r\\n\\r\\n$`
      )
    ),
    remote: "127.0.0.1",
  });
  await rm(seenPath);
  let peerPort = 0;
  const proof = verifyNativeHttpsHostname(
    "fixture.invalid",
    address.port,
    cert,
    "/health",
    async (port) => {
      peerPort = port;
      await Bun.sleep(30);
      expect(await Bun.file(seenPath).exists()).toBe(false);
    }
  );
  expect(await proof).toEqual({ statusCode: 204 });
  expect(peerPort).toBeGreaterThan(0);
  expect(JSON.parse(await readFile(seenPath, "utf8")).remote_port).toBe(
    peerPort
  );
  await rm(seenPath);
  await expectClosedRefusal(
    verifyNativeHttpsHostname(
      "fixture.invalid",
      address.port,
      cert,
      "/health",
      async () => {
        throw new Error("untrusted peer detail");
      }
    ),
    "Native HTTPS verification failed"
  );
  expect(await Bun.file(seenPath).exists()).toBe(false);
  await expectClosedRefusal(
    verifyNativeHttpsHostname("wrong.invalid", address.port, cert, "/health"),
    "Native HTTPS verification failed"
  );
  const foreignCa = join(root, "foreign.pem");
  await writeFile(foreignCa, CURRENT_CA_PEM);
  await expectClosedRefusal(
    verifyNativeHttpsHostname(
      "fixture.invalid",
      address.port,
      foreignCa,
      "/health"
    ),
    "Native HTTPS verification failed"
  );
  await writeFile(
    responsePath,
    "HTTP/1.1 307 Temporary Redirect\r\nLocation: https://canonical.invalid/health\r\nContent-Length: 0\r\n\r\n"
  );
  expect(
    await verifyNativeHttpsHostname(
      "fixture.invalid",
      address.port,
      cert,
      "/health"
    )
  ).toEqual({ statusCode: 307, location: "https://canonical.invalid/health" });
  await writeFile(join(root, "echo-proof"), "");
  await writeFile(responsePath, "HTTP/1.1 404 Not Found\r\n\r\n");
  expect(
    await verifyNativeHttpsHostname("fixture.invalid", address.port, cert, "/")
  ).toEqual({ statusCode: 404, upstreamVerified: true });
  await writeFile(
    responsePath,
    "HTTP/1.1 103 Early Hints\r\n\r\nHTTP/1.1 404 Not Found\r\n\r\n"
  );
  expect(
    await verifyNativeHttpsHostname("fixture.invalid", address.port, cert, "/")
  ).toEqual({ statusCode: 404, upstreamVerified: true });
  await rm(join(root, "echo-proof"));
  for (const invalid of [
    "HTTP/1.1 100 Continue\r\n\r\n",
    "malformed\r\n",
    `HTTP/1.1 200 ${"x".repeat(2048)}\r\n`,
    "HTTP/1.1 200 OK",
  ]) {
    await writeFile(responsePath, invalid);
    await expectClosedRefusal(
      verifyNativeHttpsHostname(
        "fixture.invalid",
        address.port,
        cert,
        "/health"
      ),
      "Native HTTPS verification failed"
    );
  }
});

test("HTTPS probe paths match native path bounds and reject request injection", () => {
  for (const path of [
    "/health",
    "/api/health?ready=1",
    `/${"a".repeat(511)}`,
  ]) {
    expect(isNativeHttpsProbePath(path)).toBe(true);
  }
  for (const path of [
    undefined,
    "",
    "health",
    "/bad path",
    "/bad#fragment",
    "/bad\r\nHost: evil",
    "/é",
    `/${"a".repeat(512)}`,
  ]) {
    expect(isNativeHttpsProbePath(path)).toBe(false);
  }
});

test("HTTPS header parsing refuses duplicate, folded and oversized fields", () => {
  for (const value of [
    "HTTP/1.1 307 Redirect\r\nLocation: /a\r\nlocation: /b\r\n\r\n",
    "HTTP/1.1 200 OK\r\n folded\r\n\r\n",
    `HTTP/1.1 200 OK\r\nX: ${"x".repeat(8192)}\r\n\r\n`,
    "HTTP/1.1 200 OK\r\nX: bad\0value\r\n\r\n",
  ]) {
    expect(() => parseNativeHttpsHeaders(value)).toThrow();
  }
});

test("upstream proof requires this request's exact challenge, never merely a 4xx status", () => {
  const proof = "a".repeat(32);
  for (const response of [
    "HTTP/1.1 403 Denied\r\n\r\n",
    "HTTP/1.1 404 Missing\r\nX-Hack-Upstream-Proof: stale\r\n\r\n",
    "HTTP/1.1 421 Misdirected\r\n\r\n",
    "HTTP/1.1 502 Missing Socket\r\n\r\n",
  ]) {
    expect(
      parseNativeHttpsHeaders(response, proof).upstreamVerified
    ).toBeUndefined();
  }
  expect(
    parseNativeHttpsHeaders(
      `HTTP/1.1 404 Not Found\r\nX-Hack-Upstream-Proof: ${proof}\r\n\r\n`,
      proof
    )
  ).toEqual({ statusCode: 404, upstreamVerified: true });
  expect(() =>
    parseNativeHttpsHeaders(
      `HTTP/1.1 404 Not Found\r\nX-Hack-Upstream-Proof: ${proof}\r\nx-hack-upstream-proof: ${proof}\r\n\r\n`,
      proof
    )
  ).toThrow();
});

test("HTTPS headers permit unrelated duplicates but keep Location unambiguous", () => {
  expect(
    parseNativeHttpsHeaders(
      "HTTP/1.1 200 OK\r\nSet-Cookie: first=synthetic\r\nSet-Cookie: second=synthetic\r\n\r\n"
    )
  ).toEqual({ statusCode: 200 });
  expect(() =>
    parseNativeHttpsHeaders(
      "HTTP/1.1 307 Redirect\r\nLocation: /health\r\nLOCATION: /health\r\n\r\n"
    )
  ).toThrow();
});

test("initial authority observation retains a safe startup stage without retrying the request", async () => {
  const f = await fixture();
  let calls = 0;
  const invoke = async () => {
    calls++;
    throw new NativeRuntimeRequestError({
      message: "private native stderr",
      nativeCode: "provider_busy",
    });
  };
  let failure: unknown;
  try {
    await startNativeProjectHttps({
      ...f.opts,
      dependencies: { ...f.opts.dependencies, invoke },
    });
  } catch (error) {
    failure = error;
  }
  expect(String(failure)).toContain("authority-observation: provider_busy");
  expect(String(failure)).not.toContain("private");
  expect(calls).toBe(1);
  expect(f.children).toHaveLength(0);
  await expect(
    access(join(f.root, "native-https/owner.lock"))
  ).rejects.toThrow();
});

test.each([
  [
    JSON.stringify({ code: "provider_busy", message: "secret-CANARY" }),
    2,
    "provider_busy",
  ],
  [
    JSON.stringify({ code: "authority_ownership", message: "secret-CANARY" }),
    2,
    "authority_ownership",
  ],
  ["secret-CANARY", 2, null],
  ["x".repeat(9000), 2, null],
  [JSON.stringify({ code: "secret_canary" }), 2, null],
  ["", 7, null],
  [JSON.stringify({ code: "provider_busy" }), 0, null],
] as const)("authority child output is classified without exposing values (%#)", async (output, code, expected) => {
  const child = spawnNativeHttpsChild({
    argv: [
      process.execPath,
      "-e",
      `process.stderr.write(${JSON.stringify(output)}); process.exit(${code});`,
    ],
    env: { PATH: "/usr/bin:/bin" },
    pipe: true,
    nativeDiagnostics: true,
  });
  try {
    expect(await child.exited).toBe(code);
    const failure = await child.failure;
    const classified = new NativeHttpsStartupError("authority-ready", failure);
    expect(classified.diagnostic.nativeCode).toBe(expected);
    expect(classified.message).not.toContain("CANARY");
    if (code === 0) {
      expect(failure).toBeUndefined();
    }
  } finally {
    child.endInput();
    child.kill("SIGKILL");
    await child.exited;
  }
});

test("authority child classification bounds an inherited stderr stream after exit", async () => {
  let canceled = false;
  const stderr = new ReadableStream<Uint8Array>({
    start(controller) {
      controller.enqueue(
        new TextEncoder().encode(
          '{"code":"provider_busy","message":"secret-CANARY"}'
        )
      );
    },
    cancel() {
      canceled = true;
    },
  });
  const start = Date.now();
  const failure = await captureNativeHttpsChildFailure({
    exited: Promise.resolve(2),
    stderr,
  });
  expect(Date.now() - start).toBeLessThan(2000);
  expect(canceled).toBe(true);
  expect(failure?.nativeCode).toBe("provider_busy");
  expect(failure?.message).not.toContain("CANARY");
});

test("authority exits carry the typed failure through readiness without starting Caddy", async () => {
  const f = await fixture();
  const spawn = f.opts.dependencies.spawn!;
  await expect(
    startNativeProjectHttps({
      ...f.opts,
      dependencies: {
        ...f.opts.dependencies,
        spawn: (input) => {
          const child = spawn(input);
          if (input.pipe) {
            expect(input.nativeDiagnostics).toBe(true);
            f.children[0]?.finish(2);
            return {
              ...child,
              failure: Bun.sleep(100).then(
                () =>
                  new NativeRuntimeRequestError({
                    message: "secret-CANARY",
                    nativeCode: "provider_busy",
                  })
              ),
            };
          }
          return child;
        },
      },
    })
  ).rejects.toThrow("authority-ready: provider_busy");
  expect(f.children).toHaveLength(1);
});

test("permission-port failure is distinct from authority readiness", async () => {
  const f = await fixture();
  await expect(
    startNativeProjectHttps({
      ...f.opts,
      dependencies: {
        ...f.opts.dependencies,
        permissionPort: async () => {
          throw new Error("secret-CANARY");
        },
      },
    })
  ).rejects.toThrow("permission-port");
  expect(f.children).toHaveLength(1);
});

test("the authority is told its Caddy's admin socket, and Caddy's graceful stop is bounded (HACK-2720)", async () => {
  const f = await fixture();
  let authorityArgv: readonly string[] = [];
  const running = await startNativeProjectHttps({
    ...f.opts,
    dependencies: {
      ...f.opts.dependencies,
      spawn: (input) => {
        if (input.pipe) {
          authorityArgv = input.argv;
        }
        return (
          f.opts.dependencies.spawn as NonNullable<
            typeof f.opts.dependencies.spawn
          >
        )(input);
      },
    },
  });
  cleanups.push(() => running.close());
  const admin =
    authorityArgv[authorityArgv.indexOf("--caddy-admin-socket") + 1];
  expect(authorityArgv.at(-2)).toBe("--caddy-admin-socket");
  expect(f.config()).toContain(`admin ${JSON.stringify(`unix/${admin}|0600`)}`);
  expect(f.config()).toContain("grace_period 1s");
});

/**
 * What a shared owner that was killed while serving leaves behind (HACK-2720):
 * its receipt, its dead challenge socket and its empty owner lock, plus an
 * authority (served from `route.sock`) and a Caddy on the HTTPS port.
 */
async function exitedOwnerFixture(
  options: {
    readonly owner?: "dead" | "live";
    readonly receiptAuthority?: "named" | "other";
  } = {}
) {
  const root = await mkdtemp(join(await realpath(tmpdir()), "hk-exited-"));
  await chmod(root, 0o700);
  const servers: Server[] = [];
  cleanups.push(async () => {
    for (const server of servers) {
      await new Promise<void>((resolve) =>
        server.listening ? server.close(() => resolve()) : resolve()
      );
    }
    await rm(root, { recursive: true, force: true });
  });
  const storage = join(root, "native-https");
  mkdirSync(storage, { mode: 0o700 });
  const lock = join(storage, "owner.lock");
  mkdirSync(lock, { mode: 0o700 });
  const ownerSocket = join(storage, "owner.sock");
  const ownerServer = createServer((socket) => socket.end());
  const ownerIdentity = await listenPublishedUnixSocket(
    ownerServer,
    ownerSocket
  );
  if (options.owner === "live") {
    servers.push(ownerServer);
  } else {
    // Closing removes only the staging name: the published socket stays and
    // refuses connections, as after a SIGKILL.
    await new Promise<void>((resolve) => ownerServer.close(() => resolve()));
  }
  const authority = join(root, "route.sock");
  const authorityServer = createServer((socket) => socket.end());
  servers.push(authorityServer);
  await new Promise<void>((resolve) =>
    authorityServer.listen(authority, () => resolve())
  );
  chmodSync(authority, 0o600);
  const identityBytes = JSON.stringify({ process: { pid: 4242 } });
  writeFileSync(`${authority}.identity`, identityBytes, { mode: 0o600 });
  const authoritySha = hash(identityBytes);
  const lockIdentity = await lstat(lock);
  writeFileSync(
    join(storage, "active-owner.json"),
    `${JSON.stringify({
      version: 1,
      listener: {
        pid: 4243,
        start_micros: 1_700_000_000_000_000,
        uid: process.getuid?.(),
        executable: join(root, "caddy"),
        port: 19_443,
        fingerprint: "a".repeat(64),
      },
      caddySha256: "b".repeat(64),
      caSha256: "c".repeat(64),
      authority: {
        pid: 4242,
        socket: authority,
        sha256:
          options.receiptAuthority === "other" ? "d".repeat(64) : authoritySha,
      },
      lock: { dev: lockIdentity.dev, ino: lockIdentity.ino },
      owner: {
        publicKey: Buffer.from("public key").toString("base64"),
        dev: ownerIdentity.dev,
        ino: ownerIdentity.ino,
      },
    })}\n`,
    { mode: 0o600 }
  );
  const calls: string[][] = [];
  /** The authority as `managed-hostname-authority` reports it. */
  let state: "serving" | "dead" | "gone" = "serving";
  const invoke: typeof invokeNativeRuntime = async (request) => {
    calls.push([...request.args]);
    const command = request.args[1];
    if (command === "stop-hostname-authority") {
      state = "gone";
      return { stopped: true, process_exit_observed: true };
    }
    if (command === "recover-hostname-authority") {
      state = "gone";
      return { recovered: true, already_absent: false };
    }
    if (command !== "managed-hostname-authority") {
      throw new Error("unexpected runtime command");
    }
    return state === "gone"
      ? { socket: authority, authority: { present: false } }
      : {
          socket: authority,
          authority: {
            present: true,
            process_present: state === "serving",
            socket_present: true,
            sha256: authoritySha,
          },
        };
  };
  const leftovers = async () =>
    (await readdir(storage))
      .filter((name) =>
        ["active-owner.json", "owner.lock", "owner.sock"].includes(name)
      )
      .sort();
  const effects = () =>
    calls.filter((args) => args[1] !== "managed-hostname-authority");
  return {
    runtime: { binary: join(root, "hack-native"), home: root },
    authority,
    authoritySha,
    calls,
    effects,
    invoke,
    setState: (next: typeof state) => {
      state = next;
    },
    leftovers,
  };
}
const ALL_LEFT = ["active-owner.json", "owner.lock", "owner.sock"];

test("an exited owner's records are retired once its authority exits on its own (HACK-2720)", async () => {
  const f = await exitedOwnerFixture();
  let inspections = 0;
  await retireExitedNativeHttpsChildren({
    runtime: f.runtime,
    httpsPort: 19_443,
    checkPort: async () => {},
    exitWaitMs: 5000,
    invoke: async (request) => {
      // The authority notices its closed owner pipe a moment later.
      inspections += 1;
      if (inspections === 3) {
        f.setState("gone");
      }
      return await f.invoke(request);
    },
  });
  expect(inspections).toBe(3);
  expect(f.effects()).toEqual([]);
  expect(await f.leftovers()).toEqual([]);
});

test("an orphaned authority still serving is stopped only cooperatively, by its exact identity", async () => {
  const f = await exitedOwnerFixture();
  await retireExitedNativeHttpsChildren({
    runtime: f.runtime,
    httpsPort: 19_443,
    checkPort: async () => {},
    exitWaitMs: 50,
    invoke: f.invoke,
  });
  expect(f.effects()).toEqual([
    [
      "runtime",
      "stop-hostname-authority",
      "--socket",
      f.authority,
      "--expect-sha256",
      f.authoritySha,
      "--json",
    ],
  ]);
  expect(await f.leftovers()).toEqual([]);
});

test("a dead authority's records are recovered by their exact hash", async () => {
  const f = await exitedOwnerFixture();
  f.setState("dead");
  await retireExitedNativeHttpsChildren({
    runtime: f.runtime,
    httpsPort: 19_443,
    checkPort: async () => {},
    exitWaitMs: 50,
    invoke: f.invoke,
  });
  expect(f.effects()).toEqual([
    [
      "runtime",
      "recover-hostname-authority",
      "--socket",
      f.authority,
      "--expect-sha256",
      f.authoritySha,
      "--json",
    ],
  ]);
  expect(await f.leftovers()).toEqual([]);
});

test("an authority the exited owner's receipt does not name is refused with a next step", async () => {
  const f = await exitedOwnerFixture({ receiptAuthority: "other" });
  await expectClosedRefusal(
    retireExitedNativeHttpsChildren({
      runtime: f.runtime,
      httpsPort: 19_443,
      checkPort: async () => {},
      exitWaitMs: 50,
      invoke: f.invoke,
    }),
    "Run hack down again in a few seconds"
  );
  expect(f.effects()).toEqual([]);
  expect(await f.leftovers()).toEqual(ALL_LEFT);
});

test("a Caddy that still holds the HTTPS port is refused with a next step, never stopped", async () => {
  const f = await exitedOwnerFixture();
  f.setState("gone");
  await expectClosedRefusal(
    retireExitedNativeHttpsChildren({
      runtime: f.runtime,
      httpsPort: 19_443,
      checkPort: async () => {
        throw new Error("in use");
      },
      exitWaitMs: 50,
      invoke: f.invoke,
    }),
    "HTTPS port 19443 is still in use"
  );
  expect(f.effects()).toEqual([]);
  expect(await f.leftovers()).toEqual(ALL_LEFT);
});

test("a receipt whose owner still answers is never retired", async () => {
  const f = await exitedOwnerFixture({ owner: "live" });
  await expectClosedRefusal(
    retireExitedNativeHttpsChildren({
      runtime: f.runtime,
      httpsPort: 19_443,
      checkPort: async () => {},
      exitWaitMs: 50,
      invoke: f.invoke,
    }),
    "owner.sock) still answers, so its owner may still run. Nothing was stopped"
  );
  expect(f.calls).toEqual([]);
  expect(await f.leftovers()).toEqual(ALL_LEFT);
});

test("a refusal after the orphaned authority was stopped says so, and keeps every record", async () => {
  const f = await exitedOwnerFixture();
  const error = await expectClosedRefusal(
    retireExitedNativeHttpsChildren({
      runtime: f.runtime,
      httpsPort: 19_443,
      checkPort: async () => {
        throw new Error("in use");
      },
      exitWaitMs: 50,
      invoke: f.invoke,
    }),
    "HTTPS port 19443 is still in use"
  );
  expect(error.message).toContain(
    "hostname authority was stopped through its cooperative stop; nothing else was stopped"
  );
  expect(error.message).not.toContain("Nothing was stopped");
  expect(f.effects().map((args) => args[1])).toEqual([
    "stop-hostname-authority",
  ]);
  expect(await f.leftovers()).toEqual(ALL_LEFT);
});

test("an authority stop that times out is refused with a next step", async () => {
  const f = await exitedOwnerFixture();
  await expectClosedRefusal(
    retireExitedNativeHttpsChildren({
      runtime: f.runtime,
      httpsPort: 19_443,
      checkPort: async () => {},
      exitWaitMs: 50,
      invoke: async (request) => {
        if (request.args[1] === "stop-hostname-authority") {
          throw new Error("timed out");
        }
        return await f.invoke(request);
      },
    }),
    "cooperative stop did not confirm its exit (it may have timed out). Nothing was stopped, and the retained records were kept. Run hack down again"
  );
  expect(await f.leftovers()).toEqual(ALL_LEFT);
});

test("every runtime call of the children step stays inside its budget", async () => {
  const f = await exitedOwnerFixture();
  const timeouts: number[] = [];
  await retireExitedNativeHttpsChildren({
    runtime: f.runtime,
    httpsPort: 19_443,
    checkPort: async () => {},
    exitWaitMs: 50,
    budgetMs: 2000,
    invoke: async (request) => {
      timeouts.push(request.timeoutMs ?? Number.POSITIVE_INFINITY);
      return await f.invoke(request);
    },
  });
  expect(timeouts.length).toBeGreaterThan(1);
  expect(Math.max(...timeouts)).toBeLessThanOrEqual(2000);
  // An exhausted budget refuses before any further call.
  const g = await exitedOwnerFixture();
  await expectClosedRefusal(
    retireExitedNativeHttpsChildren({
      runtime: g.runtime,
      httpsPort: 19_443,
      checkPort: async () => {},
      exitWaitMs: 5000,
      budgetMs: 150,
      invoke: g.invoke,
    }),
    "Run hack down again"
  );
  expect(g.effects()).toEqual([]);
  expect(await g.leftovers()).toEqual(ALL_LEFT);
});

test("malformed or mismatched records are refused with a next step that keeps them", async () => {
  const cases: Array<{
    readonly name: string;
    readonly change: (storage: string) => void;
    readonly text: string;
  }> = [
    {
      name: "receipt",
      change: (storage) =>
        writeFileSync(join(storage, "active-owner.json"), "{", {
          mode: 0o600,
        }),
      text: "receipt (active-owner.json) is unreadable or malformed",
    },
    {
      name: "lock",
      change: (storage) =>
        writeFileSync(join(storage, "owner.lock", "stray"), "x", {
          mode: 0o600,
        }),
      text: "owner lock (owner.lock) is not empty",
    },
  ];
  for (const item of cases) {
    const f = await exitedOwnerFixture();
    item.change(join(f.runtime.home, "native-https"));
    const error = await expectClosedRefusal(
      retireExitedNativeHttpsChildren({
        runtime: f.runtime,
        httpsPort: 19_443,
        checkPort: async () => {},
        exitWaitMs: 50,
        invoke: f.invoke,
      }),
      item.text
    );
    expect(error.message).toContain("keep its records");
    expect(f.calls).toEqual([]);
    expect(await f.leftovers()).toEqual(ALL_LEFT);
  }
  const port = await exitedOwnerFixture();
  await expectClosedRefusal(
    retireExitedNativeHttpsChildren({
      runtime: port.runtime,
      httpsPort: 19_444,
      checkPort: async () => {},
      exitWaitMs: 50,
      invoke: port.invoke,
    }),
    "receipt names HTTPS port 19443, not 19444"
  );
  expect(await port.leftovers()).toEqual(ALL_LEFT);
});

test("a removal that fails part way says which records it already removed", async () => {
  const f = await exitedOwnerFixture();
  f.setState("gone");
  const storage = join(f.runtime.home, "native-https");
  const error = await expectClosedRefusal(
    retireExitedNativeHttpsChildren({
      runtime: f.runtime,
      httpsPort: 19_443,
      checkPort: async () => {},
      exitWaitMs: 50,
      invoke: f.invoke,
      // The challenge socket is replaced before removal: the receipt goes,
      // then the socket no longer matches.
      beforeRemoval: async () => {
        await rm(join(storage, "owner.sock"));
        writeFileSync(join(storage, "owner.sock"), "replacement", {
          mode: 0o600,
        });
      },
    }),
    "changed while it was retired"
  );
  expect(error.message).toContain(
    "the receipt (active-owner.json) was already removed and the other retained records were kept"
  );
  expect(error.message).not.toContain("and the retained records were kept");
  expect(await f.leftovers()).toEqual(["owner.lock", "owner.sock"]);
});

test("nothing is removed when the caller's last check before removal refuses", async () => {
  const f = await exitedOwnerFixture();
  f.setState("gone");
  await expect(
    retireExitedNativeHttpsChildren({
      runtime: f.runtime,
      httpsPort: 19_443,
      checkPort: async () => {},
      exitWaitMs: 50,
      invoke: f.invoke,
      beforeRemoval: async () => {
        throw new Error("owner running again");
      },
    })
  ).rejects.toThrow("owner running again");
  expect(await f.leftovers()).toEqual(ALL_LEFT);
});

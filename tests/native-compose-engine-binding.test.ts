import { expect, test } from "bun:test";
import { mkdir, rename, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { nativeComposeEffectReason } from "../src/lib/native-compose-effect-diagnostics.ts";
import { nativeComposeCompletionCheck } from "../src/lib/native-compose-engine-binding.ts";
import { openNativeComposeGenerationStore } from "../src/lib/native-compose-generation.ts";
import { fixture, invoke } from "./helpers/native-compose-command.ts";

const UP = ["up", "--detach", "--json"];
const DOWN = ["down", "--json"];
const RECOVER = ["down", "--recover", "--json"];
const PS = ["ps", "--json"];
const GENERATION = "io.hack.native-config.generation";

test("completion has a bounded identity budget independent of the child and hooks", async () => {
  let now = 90_000;
  const admitted: number[] = [];
  const check = nativeComposeCompletionCheck(
    async (remaining) => {
      admitted.push(remaining);
      now += 2000.25;
    },
    () => now
  );
  await check();
  now += 60_000;
  await check();
  const late = check();
  await expect(late).rejects.toMatchObject({
    detail: { reason: "compose_engine_timeout" },
  });
  expect(await late.catch(nativeComposeEffectReason)).toBe("probe-timeout");
  // A late answer cannot publish, and a spent budget never starts another read.
  await expect(check()).rejects.toMatchObject({
    detail: { reason: "compose_engine_timeout" },
  });
  expect(admitted).toEqual([5000, 2999, 999]);
});

// Same executable, socket name, client settings and checkout throughout.
// The ledger identifies the actual daemon for every call, including calls
// that see an empty inventory. Never contact a real engine.
const docker = `
if (process.cwd()!==root || process.env.DOCKER_CONFIG!=="docker-client") process.exit(91);
const selected=await Bun.file(root+"/selected").text();
const action=args[0]==="compose" ? args.find(arg=>["up","down","exec","run","logs"].includes(arg)) : args[0];
await appendFile(root+"/ledger",selected+" "+action+"\\n");
const fault=Bun.file(root+"/fault");
const mode=await fault.exists()?await fault.text():"";
if (args[0]==="info") {
  if (process.env.APP_FIXTURE_VALUE) process.exit(92);
  if (mode==="malformed") {console.log("bad-private-value");process.exit(0);}
  if (mode==="failed") process.exit(93);
  if (mode==="final-save" && await Bun.file(engine).exists()) {
    if (await Bun.file(root+"/ready").exists()) await Bun.write(root+"/armed","after readiness");
    else await Bun.write(root+"/ready","readiness");
  }
  if (await Bun.file(root+"/armed").exists()) {
    await Bun.write(root+"/selected","daemon-B");console.log(JSON.stringify("daemon-B"));process.exit(0);
  }
  console.log(JSON.stringify(selected));process.exit(0);
}
if (mode==="before-dispatch" && args[0]==="network" && args[1]==="ls") {
  const directory=root+"/.hack/.internal/native-compose";
  const entries=await (await import("node:fs/promises")).readdir(directory,{withFileTypes:true});
  const instances=entries.filter(entry=>entry.isDirectory());
  if (instances.length!==1) process.exit(94);
  const receipt=await Bun.file(directory+"/"+instances[0].name+"/receipt.json").json();
  if (receipt.pending?.operation==="up") await Bun.write(root+"/armed","pending");
}
if (action==="up" && mode==="lost") {
  await Bun.write(engine,await Bun.file(args[args.indexOf("-f")+1]).text());
  process.exit(17);
}
if (args[0]==="container" && args[1]==="inspect" && mode==="ready")
  await Bun.write(root+"/selected","daemon-B");
`;

async function setup() {
  const root = await fixture("", false, { noHooks: true, onDocker: docker });
  const selected = join(root, "selected");
  const current = join(root, "engine");
  const original = join(root, "original");
  await Bun.write(selected, "daemon-A");
  const run = (args: string[], env: Record<string, string> = {}) =>
    invoke(
      root,
      args,
      8000,
      30_000,
      {
        DOCKER_HOST: `unix://${root}/fixed.sock`,
        DOCKER_CONFIG: "docker-client",
        APP_FIXTURE_VALUE: "app-only",
        ...env,
      },
      { cwd: join(root, "user-home") }
    );
  return {
    root,
    run,
    current,
    fault: (mode: string) => Bun.write(join(root, "fault"), mode),
    ledger: () => Bun.file(join(root, "ledger")).text(),
    async replace() {
      await rename(current, original);
      await Bun.write(selected, "daemon-B");
    },
    async restore() {
      expect(await Bun.file(current).exists()).toBe(false);
      await rename(original, current);
      await Bun.write(selected, "daemon-A");
    },
  };
}

async function saved(root: string) {
  const store = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance: null,
    mode: "saved",
  });
  try {
    const state = await store.loadCurrent();
    const path = join(
      root,
      ".hack",
      ".internal",
      "native-compose",
      store.identity.instanceId,
      "receipt.json"
    );
    const text = await Bun.file(path).text();
    expect(JSON.stringify(state)).not.toContain('"engine"');
    expect(text).not.toContain("daemon-A");
    expect(text).not.toContain("fixed.sock");
    expect(text).not.toContain("app-only");
    return { state, text, path };
  } finally {
    await store.close();
  }
}

// Simulate a genuine pre-binding installation. Keep its original private
// manifest and owner, and only remove the new receipt fields.
async function legacyReceipt(root: string) {
  const { path, text } = await saved(root);
  const { engine, stateVersion, ...receipt } = JSON.parse(text);
  expect(engine).toBeDefined();
  expect(stateVersion).toBe(1);
  await writeFile(path, JSON.stringify({ ...receipt, version: stateVersion }));
  const result = await saved(root);
  expect(result.state.engine).toBeNull();
  return result;
}

test("an older running generation needs its own live evidence before binding", async () => {
  const f = await setup();
  expect((await f.run(UP)).code).toBe(0);
  const before = await legacyReceipt(f.root);
  await f.replace();
  for (const args of [UP, DOWN]) {
    const refused = await f.run(args);
    expect(refused.code).toBe(1);
    expect(JSON.parse(refused.stdout).error.detail.reason).toBe(
      "compose_engine_unknown"
    );
  }
  expect((await saved(f.root)).text).toBe(before.text);
  expect(await f.ledger()).not.toMatch(/daemon-B (up|down)/);
  await f.restore();
  expect((await f.run(PS)).code).toBe(0);
  expect((await saved(f.root)).text).toBe(before.text);
  expect((await f.run(UP)).code).toBe(0);
  const bound = await saved(f.root);
  expect(bound.state.engine).not.toBeNull();
  expect(bound.state.generation?.generationId).toBe(
    before.state.generation?.generationId
  );
  await f.replace();
  expect(JSON.parse((await f.run(DOWN)).stdout).error.detail.reason).toBe(
    "compose_engine_changed"
  );
  expect((await saved(f.root)).text).toBe(bound.text);
}, 60_000);

test("an older completed stop with no retained data can start again", async () => {
  const f = await setup();
  expect((await f.run(UP)).code).toBe(0);
  expect((await f.run(DOWN)).code).toBe(0);
  const before = await legacyReceipt(f.root);
  expect(before.state.stopped).toBe(true);
  expect(await Bun.file(f.current).exists()).toBe(false);
  expect((await f.run(UP)).code).toBe(0);
  expect((await saved(f.root)).state.engine).not.toBeNull();
}, 60_000);

test("a confirmed stop with no engine resources allows a new daemon and client", async () => {
  const f = await setup();
  expect((await f.run(UP)).code).toBe(0);
  expect((await f.run(DOWN)).code).toBe(0);
  const stop = await saved(f.root);
  expect(stop.state.stopped).toBe(true);
  expect(stop.state.engine).not.toBeNull();
  expect(await Bun.file(f.current).exists()).toBe(false);
  await Bun.write(join(f.root, "selected"), "daemon-B");
  const env = { DOCKER_CONTEXT: "replacement" };
  const status = await f.run(PS, env);
  expect(status.code, status.stdout).toBe(0);
  expect(JSON.parse(status.stdout).data).toMatchObject({
    stopped: true,
    pending: false,
    services: [],
  });
  expect((await saved(f.root)).text).toBe(stop.text);
  const launch = await f.run(UP, env);
  expect(launch.code, launch.stdout).toBe(0);
  expect(await f.ledger()).toContain("daemon-B up");
  const started = await saved(f.root);
  expect(started.state.stopped).toBe(false);
  expect(started.state.engine?.daemon).not.toBe(stop.state.engine?.daemon);
  expect(started.state.engine?.selection).not.toBe(
    stop.state.engine?.selection
  );
  expect(JSON.parse((await f.run(DOWN)).stdout).error.detail.reason).toBe(
    "compose_engine_changed"
  );
  expect((await saved(f.root)).text).toBe(started.text);
  expect((await f.run(DOWN, env)).code).toBe(0);
}, 90_000);

test("an empty inventory cannot resolve a pre-binding start that dispatched nothing", async () => {
  const f = await setup();
  await f.fault("before-dispatch");
  expect((await f.run(UP)).code).toBe(1);
  expect(await Bun.file(f.current).exists()).toBe(false);
  const before = await legacyReceipt(f.root);
  expect(before.state.pending?.operation).toBe("up");
  for (const args of [PS, RECOVER]) {
    const result = await f.run(args);
    expect(result.code).toBe(1);
    expect(JSON.parse(result.stdout).error).toMatchObject({
      code: "E_RECOVERY_REQUIRED",
      detail: {
        reason: "compose_engine_unknown",
        pendingOperation: "up",
        hasCurrentGeneration: false,
      },
    });
  }
  expect(await f.ledger()).not.toMatch(/daemon-[AB] (up|down)/);
  expect((await saved(f.root)).text).toBe(before.text);
}, 60_000);

test("relative config is read from the checkout even when the CLI starts elsewhere", async () => {
  const f = await setup();
  const client = join(f.root, "docker-client");
  await mkdir(client, { recursive: true, mode: 0o700 });
  const configure = (currentContext: string) =>
    writeFile(join(client, "config.json"), JSON.stringify({ currentContext }));
  const env = { DOCKER_HOST: "" };
  await configure("first");
  expect((await f.run(UP, env)).code).toBe(0);
  const before = await f.ledger();
  await configure("second");
  const result = await f.run(DOWN, env);
  expect(JSON.parse(result.stdout).error.detail.reason).toBe(
    "compose_engine_changed"
  );
  expect(await f.ledger()).toBe(before);
  await configure("first");
  expect((await f.run(DOWN, env)).code).toBe(0);
}, 60_000);

test("a replacement cannot reuse, inspect, exec or stop a generation on the original daemon", async () => {
  const f = await setup();
  const start = await f.run(UP);
  expect(start.code, start.stdout).toBe(0);
  const generation = async () =>
    (await Bun.file(f.current).json()).services.web.labels[GENERATION];
  const id = await generation();
  expect(id).toBeString();
  expect((await f.run(UP)).code).toBe(0);
  expect(await generation()).toBe(id);
  const before = await saved(f.root);
  expect(before.state.generation?.generationId).toBe(id);
  expect(JSON.parse(before.text)).toMatchObject({
    version: 4,
    stateVersion: 1,
    engine: {
      daemon: expect.stringMatching(/^[a-f0-9]{64}$/),
      selection: expect.stringMatching(/^[a-f0-9]{64}$/),
    },
  });
  await f.replace();
  for (const args of [
    UP,
    PS,
    DOWN,
    ["restart", "--json"],
    ["down", "--remove-data", "--yes", "--json"],
    ["exec", "web", "--", "true"],
    ["logs", "web"],
  ]) {
    const result = await f.run(args, { HACK_RUNTIME_BACKEND: "" });
    expect(result.code).toBe(1);
    const output = result.stderr + result.stdout;
    expect(output).toContain("original Docker");
    expect(output).not.toContain("daemon-B");
    expect(output).not.toContain("fixed.sock");
  }
  const calls = (await f.ledger())
    .trim()
    .split("\n")
    .filter((line) => line.startsWith("daemon-B"));
  expect(calls).toEqual(new Array(7).fill("daemon-B info"));
  expect((await saved(f.root)).text).toBe(before.text);
  await f.restore();
  expect(JSON.parse((await f.run(PS)).stdout).data).toMatchObject({
    stopped: false,
    pending: false,
    services: [{ service: "web", status: "running" }],
  });
  expect((await f.run(DOWN)).code).toBe(0);
  expect(await Bun.file(f.current).exists()).toBe(false);
}, 90_000);

test("a lost reply leaves recovery bound to the daemon that received the start", async () => {
  const f = await setup();
  await f.fault("lost");
  expect(JSON.parse((await f.run(UP)).stdout).error.code).toBe(
    "E_STARTUP_INCOMPLETE"
  );
  const before = await saved(f.root);
  expect(before.state.pending?.operation).toBe("up");
  expect(before.state.engine).not.toBeNull();
  await f.replace();
  const refused = await f.run(RECOVER, { HACK_RUNTIME_BACKEND: "" });
  expect(JSON.parse(refused.stdout).error.detail.reason).toBe(
    "compose_engine_changed"
  );
  expect((await saved(f.root)).text).toBe(before.text);
  expect(await f.ledger()).not.toContain("daemon-B down");
  await f.restore();
  expect((await f.run(RECOVER)).code).toBe(0);
  expect((await saved(f.root)).state.pending).toBeNull();
  expect(await Bun.file(f.current).exists()).toBe(false);
}, 60_000);

test("a changed selection or an unreadable ID never substitutes an empty inventory", async () => {
  const f = await setup();
  expect((await f.run(UP)).code).toBe(0);
  const before = await saved(f.root);
  const ledger = await f.ledger();
  const other = await f.run(DOWN, { DOCKER_CONTEXT: "other-context" });
  expect(JSON.parse(other.stdout).error.detail.reason).toBe(
    "compose_engine_changed"
  );
  expect(await f.ledger()).toBe(ledger);
  for (const mode of ["malformed", "failed"]) {
    await f.fault(mode);
    const result = await f.run(DOWN);
    expect(JSON.parse(result.stdout).error.detail.reason).toBe(
      "compose_engine_unverified"
    );
    expect(result.stderr + result.stdout).not.toContain("bad-private-value");
  }
  expect((await saved(f.root)).text).toBe(before.text);
  expect(await f.ledger()).not.toContain(" down");
}, 45_000);

for (const mode of ["before-dispatch", "ready", "final-save"]) {
  test(`a daemon switch at ${mode} cannot commit ready`, async () => {
    const f = await setup();
    await f.fault(mode);
    const result = await f.run(UP);
    expect(result.code, result.stdout).toBe(1);
    expect(JSON.parse(result.stdout).error.detail).toMatchObject({
      native_compose_effect_refusal: { reason: "engine-changed" },
    });
    const { state } = await saved(f.root);
    expect(state.generation).toBeNull();
    expect(state.pending?.operation, result.stdout).toBe("up");
    expect(await Bun.file(f.current).exists()).toBe(mode !== "before-dispatch");
    expect(await Bun.file(join(f.root, "selected")).text()).toBe("daemon-B");
    expect(await f.ledger()).not.toContain("daemon-B up");
    expect((await f.run(RECOVER)).code).toBe(1);
    expect((await saved(f.root)).state.pending).toEqual(state.pending);
  }, 40_000);
}

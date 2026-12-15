import { expect, setDefaultTimeout, test } from "bun:test";
import { chmod, rename } from "node:fs/promises";
import { join } from "node:path";
import {
  DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS,
  DEFAULT_NATIVE_STORAGE_TIMEOUT_MS,
} from "../src/lib/compose-startup-budget.ts";
import { openNativeComposeGenerationStore } from "../src/lib/native-compose-generation.ts";
import { nativeComposeStopOwnershipTimeoutMs } from "../src/lib/native-compose-ownership.ts";
import { nativeComposeRetainedVolumesValid } from "../src/lib/native-compose-retained-storage.ts";
import {
  enrollNativeComposeStorageWitness,
  enrollNativeComposeStorageXattrWitness,
  prepareNativeComposeStorageWitness,
  prepareNativeComposeStorageXattrWitness,
  verifyNativeComposeStorageXattrWitness,
} from "../src/lib/native-compose-storage-witness.ts";
import { captureNativeComposeStorageXattrCarrier } from "../src/lib/native-compose-storage-witness-xattr-carrier.ts";
import { encodeNativeComposeStorageXattrResponse } from "../src/lib/native-compose-storage-witness-xattr-codec.ts";
import { runNativeComposeStorageXattrHelper } from "../src/lib/native-compose-storage-witness-xattr-helper.ts";
import { restoreEnv } from "./helpers/env.ts";
import { invoke } from "./helpers/native-compose-command.ts";
import { legacyStorageFixture } from "./helpers/native-compose-legacy-storage.ts";

/**
 * `down --recover` bounds its owned stop by `HACK_COMPOSE_STARTUP_TIMEOUT_MS`,
 * which `invoke` sets to 1 s by default. On a loaded host (HACK-1459: load
 * average above 60) the stop's synthetic Docker processes alone take longer,
 * the deadline expires mid-stop, and the CLI reports a `private-uncertain`
 * effect refusal instead of the `E_COMPOSE_FAILED` these cases pin. A 30 s
 * deadline still expired at load average 120. Every source CLI process here
 * (`ps`, `down`, `up`/`run`/`exec` refusals and recovery) therefore runs with
 * the product's default budget, as on a host that sets none; a CLI that hangs
 * is still killed by {@link CLI_COMMAND_TIMEOUT_MS}.
 */
const RECOVERY_DEADLINE_MS = DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS;
/**
 * Kill bound for one source CLI process here. `invoke`'s 15 s default killed a
 * cold CLI start with its synthetic Docker and compiler processes (exit 137)
 * at load average 110. It stays a minute above the recovery deadline, which
 * covers the stop's bounded cleanup after that deadline.
 */
const CLI_COMMAND_TIMEOUT_MS = RECOVERY_DEADLINE_MS + 60_000;
/**
 * Each case builds a legacy fixture through the public store, runs up to four
 * source CLI processes (each a cold Bun start plus synthetic Docker and compiler
 * processes) and reads saved state back. At load average 120 a case took up to
 * 4 minutes; Bun's old 30 s per-case budget ended cases while their CLI child
 * still ran. In CI the whole file takes about 5 s.
 */
const STORAGE_WITNESS_CASE_BUDGET_MS = 8 * 60_000;
setDefaultTimeout(STORAGE_WITNESS_CASE_BUDGET_MS);

function cli(root: string, args: string[]) {
  return invoke(root, args, RECOVERY_DEADLINE_MS, CLI_COMMAND_TIMEOUT_MS);
}

function recover(root: string) {
  return invoke(
    root,
    ["down", "--recover", "--json"],
    RECOVERY_DEADLINE_MS,
    CLI_COMMAND_TIMEOUT_MS
  );
}

/**
 * Longer than the 15 s floor of an ownership query in `down`, so the slow-engine
 * case fails with `probe-timeout` if the query ignores the stop's budget. On a
 * loaded host (HACK-1459) many slow stand-in processes add up to the same wait.
 */
const SLOW_OWNERSHIP_QUERY_MS = 16_000;

/**
 * Delay the first ownership inventory, leaving the separate daemon identity
 * check alone. The marker proves the slow inventory was actually requested.
 */
async function delayOwnershipRead(root: string, delayMs: number) {
  const docker = join(root, "docker");
  const standIn = join(root, "docker-stand-in");
  const armed = join(root, "docker-delay-armed");
  await rename(docker, standIn);
  await Bun.write(armed, "");
  await Bun.write(
    docker,
    `#!${process.execPath}
import {rm} from "node:fs/promises";
const args=process.argv.slice(2);
const inventory=args[0]==="container"&&args[1]==="ls"&&args[2]==="--all";
const claimed=inventory&&await rm(${JSON.stringify(armed)}).then(()=>true,()=>false);
if(claimed)await Bun.sleep(${delayMs});
const child=Bun.spawn([${JSON.stringify(standIn)},...args],{stdio:["inherit","inherit","inherit"]});
process.exit(await child.exited);
`
  );
  await chmod(docker, 0o700);
  return armed;
}

/**
 * Docker client selection a contributor or CI step may export. No case may read
 * it: the source CLI runs with an isolated client config and the in-process
 * store never selects an engine, so a missing socket changes nothing.
 */
const AMBIENT_DOCKER_SELECTIONS = [
  { label: "", env: {} },
  {
    label: " with an ambient DOCKER_HOST at a missing socket",
    env: {
      DOCKER_HOST: "unix:///nonexistent-hack-test/missing-docker.sock",
      DOCKER_CONTEXT: "hack-test-missing-context",
    },
  },
] as const;

async function withAmbientEnv<T>(
  env: Readonly<Record<string, string>>,
  run: () => Promise<T>
): Promise<T> {
  const saved = new Map<string, string | undefined>();
  for (const [key, value] of Object.entries(env)) {
    saved.set(key, process.env[key]);
    process.env[key] = value;
  }
  try {
    return await run();
  } finally {
    for (const [key, value] of saved) {
      restoreEnv(key, value);
    }
  }
}

const FIXTURE_ENGINE = "fixture-engine";

async function prepared(enroll: boolean, engineId = FIXTURE_ENGINE) {
  const root = await legacyStorageFixture();
  const store = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance: null,
    mode: "prepare",
  });
  try {
    const current = await store.loadCurrent();
    const generation = current.generation;
    const volume = current.retainedStorage?.[0];
    if (
      !(generation && volume && nativeComposeRetainedVolumesValid([volume]))
    ) {
      throw new Error("Expected public-store retained generation and birth");
    }
    let archive: Uint8Array = new Uint8Array();
    await store.withMutation(async (mutation) => {
      const result = await mutation.runEffect({
        generation,
        operation: "up",
        assertFresh: async () => {},
        assertOwned: async () => {},
        effect: async () => {
          const enrollment = await prepareNativeComposeStorageWitness({
            authority: mutation.materialAuthority,
            generation,
            engineId,
            volume: { name: volume.name, storage: volume.storage },
            admission: "explicit-adoption",
            originalVolume: volume,
            assertAdmission: async () => {},
          });
          if (enroll) {
            await enrollNativeComposeStorageWitness({
              enrollment,
              seed: async (bytes) => {
                archive = bytes;
              },
              observe: async () => ({ volume, archive }),
            });
          }
          return { value: 0, outcome: enroll ? "complete" : "uncertain" };
        },
      });
      expect(result.outcome).toBe(enroll ? "complete" : "uncertain");
    });
    return {
      root,
      witnesses: (await store.loadCurrent()).storageWitnesses,
      generationId: generation.generationId,
    };
  } finally {
    await store.close();
  }
}

async function saved(root: string) {
  const store = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance: null,
    mode: "saved",
  });
  try {
    return await store.loadCurrent();
  } finally {
    await store.close();
  }
}

async function noRecoveryHelperRequests(root: string, before: string) {
  const after = await Bun.file(join(root, "requests")).text();
  expect(after.startsWith(before)).toBe(true);
  const requests: string[][] = after
    .slice(before.length)
    .trim()
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
  expect(
    requests.some((args) => args[0] === "compose" && args.includes("down"))
  ).toBe(true);
  expect(
    requests.some((args) =>
      ["image", "create", "start"].includes(args[0] ?? "")
    )
  ).toBe(false);
}

test("source CLI cannot fall back to metadata for enrolled v3 startup, run or exec", async () => {
  const { root, witnesses } = await prepared(true);
  const requests = await Bun.file(join(root, "requests")).text();
  const order = await Bun.file(join(root, "order")).text();
  for (const args of [
    ["up", "--detach", "--json"],
    ["run", "web", "--", "synthetic"],
    ["exec", "web", "--", "synthetic"],
  ]) {
    const result = await cli(root, args);
    expect(result.code).toBe(1);
    expect(`${result.stdout}\n${result.stderr}`).toContain(
      "E_NATIVE_PROJECT_UNSUPPORTED"
    );
    expect(`${result.stdout}\n${result.stderr}`).not.toContain(
      ".hack-storage-"
    );
  }
  expect(await Bun.file(join(root, "requests")).text()).toBe(requests);
  expect(await Bun.file(join(root, "order")).text()).toBe(order);
  expect((await saved(root)).storageWitnesses).toEqual(witnesses);
});

test("saved recovery refuses a different legacy witness daemon before inspecting or stopping resources", async () => {
  const { root } = await prepared(false, "d".repeat(64));
  const before = await saved(root);
  const requests = await Bun.file(join(root, "requests")).text();
  const result = await recover(root);
  expect(result.code).toBe(1);
  expect(JSON.parse(result.stdout)).toMatchObject({
    ok: false,
    error: {
      code: "E_RECOVERY_REQUIRED",
      detail: { reason: "compose_engine_changed" },
    },
  });
  const identity = JSON.stringify(["info", "--format", "{{json .ID}}"]);
  expect(await Bun.file(join(root, "requests")).text()).toBe(
    `${requests}${identity}\n`
  );
  expect(await saved(root)).toEqual(before);
});

for (const ambient of AMBIENT_DOCKER_SELECTIONS) {
  test(`source-unavailable explicit saved recovery stops engine but retains Expected intent and ownership anchor${ambient.label}`, async () => {
    await withAmbientEnv(ambient.env, async () => {
      const { root, witnesses, generationId } = await prepared(false);
      const requests = await Bun.file(join(root, "requests")).text();
      const compiler = await Bun.file(join(root, "compiler-requests")).text();
      await Bun.write(
        join(root, ".hack/hack.project.json"),
        "malformed authored source"
      );
      await Bun.write(
        join(root, ".hack/hack.env.default.yaml"),
        "malformed private env"
      );
      const normal = await cli(root, ["down", "--json"]);
      expect(normal.code).toBe(1);
      expect(await Bun.file(join(root, "requests")).text()).toBe(requests);
      const recovery = await recover(root);
      expect(recovery.code).toBe(1);
      expect(JSON.parse(recovery.stdout)).toMatchObject({
        ok: false,
        error: { code: "E_COMPOSE_FAILED" },
      });
      expect(await Bun.file(join(root, "engine")).exists()).toBe(false);
      await noRecoveryHelperRequests(root, requests);
      expect(await Bun.file(join(root, "compiler-requests")).text()).toBe(
        compiler
      );
      const current = await saved(root);
      expect(current.storageWitnesses).toEqual(witnesses);
      expect(current.storageWitnessesPending).toBe(true);
      expect(current.pending?.generationId).toBe(generationId);
      expect(current.retainedStorage).toHaveLength(1);
      expect(JSON.stringify(current)).not.toContain(".hack-storage-");
    });
  });
}

test("the ownership query in down follows the stop budget between its floor and the probe ceiling", () => {
  expect(nativeComposeStopOwnershipTimeoutMs(1000)).toBe(15_000);
  expect(nativeComposeStopOwnershipTimeoutMs(15_000)).toBe(15_000);
  expect(nativeComposeStopOwnershipTimeoutMs(30_000)).toBe(30_000);
  expect(nativeComposeStopOwnershipTimeoutMs(60_000)).toBe(60_000);
  expect(nativeComposeStopOwnershipTimeoutMs(RECOVERY_DEADLINE_MS)).toBe(
    60_000
  );
  expect(nativeComposeStopOwnershipTimeoutMs(3_600_000)).toBe(60_000);
});

test("explicit saved recovery keeps its ownership query alive on a slow engine within the stop budget", async () => {
  const { root, witnesses, generationId } = await prepared(false);
  const requests = await Bun.file(join(root, "requests")).text();
  await Bun.write(
    join(root, ".hack/hack.project.json"),
    "malformed authored source"
  );
  await Bun.write(
    join(root, ".hack/hack.env.default.yaml"),
    "malformed private env"
  );
  const armed = await delayOwnershipRead(root, SLOW_OWNERSHIP_QUERY_MS);
  const recovery = await recover(root);
  expect(await Bun.file(armed).exists()).toBe(false);
  expect(recovery.code).toBe(1);
  expect(JSON.parse(recovery.stdout)).toMatchObject({
    ok: false,
    error: { code: "E_COMPOSE_FAILED" },
  });
  expect(await Bun.file(join(root, "engine")).exists()).toBe(false);
  await noRecoveryHelperRequests(root, requests);
  const current = await saved(root);
  expect(current.storageWitnesses).toEqual(witnesses);
  expect(current.pending?.generationId).toBe(generationId);
});

test("source CLI reports and explicitly stops saved resources for unknown enrolled preflight helper with no main pending", async () => {
  const root = await legacyStorageFixture();
  const store = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance: null,
    mode: "prepare",
  });
  let generationId = "";
  let witnesses: Awaited<
    ReturnType<typeof store.loadCurrent>
  >["storageWitnesses"] = null;
  const marker = new Map<string, Uint8Array>();
  let unknown = false;
  let helperId = 1;
  try {
    const current = await store.loadCurrent();
    const generation = current.generation;
    const volume = current.retainedStorage?.[0];
    if (!(generation && volume)) {
      throw new Error("Missing saved synthetic volume");
    }
    generationId = generation.generationId;
    const carrier = captureNativeComposeStorageXattrCarrier({
      artifact: {
        version: 1,
        imageId: `sha256:${"a".repeat(64)}`,
        platform: "linux/arm64",
        bunVersion: "1.4.4",
        bunHash: "b".repeat(64),
        libcHash: "c".repeat(64),
        helperHash: "e".repeat(64),
        kernelAbi: 1,
      },
      signal: new AbortController().signal,
      // The product's default per-carrier budget. A shorter one expired under
      // load before enrollment finished and failed the case as uncertain.
      deadline: Date.now() + DEFAULT_NATIVE_STORAGE_TIMEOUT_MS,
      ports: {
        inspect: async () => ({
          engineId: FIXTURE_ENGINE,
          runtimeIdentity: store.identity.composeProject,
          ownerToken: store.identity.ownerToken,
          name: volume.name,
          storage: volume.storage,
          volume,
          mountpoint: `/var/lib/docker/volumes/${volume.name}/_data`,
          driver: "local",
          options: {},
          holders: [],
        }),
        invoke: async (input) => {
          if (unknown) {
            throw new Error(
              "Synthetic create outcome unknown; no actual helper or Docker"
            );
          }
          const id = (helperId++).toString(16).padStart(64, "0");
          await input.recordCreated({ id, createdAt: volume.createdAt });
          const rootFacts = { device: "1", inode: "42", uid: 0, gid: 0 };
          const response = runNativeComposeStorageXattrHelper({
            request: input.request,
            kernel: {
              effectiveUid: () => input.uid,
              effectiveGid: () => input.gid,
              probeRoot: () => rootFacts,
              openRoot: () => 42,
              statRoot: () => rootFacts,
              createXattr: (_, name, bytes) => {
                if (input.readonly || marker.has(name)) {
                  throw new Error("EEXIST/EROFS");
                }
                marker.set(name, new Uint8Array(bytes));
              },
              syncRoot: () => {},
              readXattr: (_, name) => marker.get(name) ?? new Uint8Array(),
              closeRoot: () => {},
            },
          });
          const exitCode = response.outcome === "refused" ? 1 : 0;
          return {
            artifact: input.artifact,
            carrierId: id,
            carrierCreatedAt: volume.createdAt,
            engineId: input.target.engineId,
            invocationId: input.invocationId,
            readonly: input.readonly,
            uid: input.uid,
            gid: input.gid,
            target: input.target,
            scope: input.scope,
            response: encodeNativeComposeStorageXattrResponse(response),
            outcome: "complete",
            exitCode,
            stopped: { id, running: false, pid: 0, exitCode },
            containersAfterCleanup: [],
          };
        },
      },
    });
    await store.withMutation(async (mutation) => {
      expect(
        await mutation.runEffect({
          generation,
          operation: "up",
          assertFresh: async () => {},
          assertOwned: async () => {},
          effect: async () => {
            const enrollment = await prepareNativeComposeStorageXattrWitness({
              authority: mutation.materialAuthority,
              generation,
              engineId: FIXTURE_ENGINE,
              volume: { name: volume.name, storage: volume.storage },
              admission: "explicit-adoption",
              originalVolume: volume,
              assertAdmission: async () => {},
              carrier,
            });
            await enrollNativeComposeStorageXattrWitness({ enrollment });
            return { value: 0, outcome: "complete" };
          },
        })
      ).toEqual({ value: 0, outcome: "complete" });
    });
    const enrolled = (await store.loadCurrent()).storageWitnesses?.[0];
    if (
      !enrolled ||
      enrolled.state !== "enrolled" ||
      enrolled.reference.version !== 3
    ) {
      throw new Error("Missing issued xattr enrollment");
    }
    unknown = true;
    await store.withMutation(async (mutation) => {
      await expect(
        verifyNativeComposeStorageXattrWitness({
          authority: mutation.materialAuthority,
          generation,
          engineId: FIXTURE_ENGINE,
          reference: enrolled.reference,
          carrier,
        })
      ).rejects.toThrow("values omitted");
    });
    const uncertain = await store.loadCurrent();
    expect(uncertain.pending).toBeNull();
    expect(uncertain.storageWitnessesPending).toBe(true);
    witnesses = uncertain.storageWitnesses;
  } finally {
    await store.close();
  }
  const ps = await cli(root, ["ps", "--json"]);
  expect(ps.code).toBe(0);
  expect(JSON.parse(ps.stdout)).toMatchObject({
    ok: true,
    data: { pending: true },
  });
  expect(ps.stdout).not.toContain("carrierJournalToken");
  expect(ps.stdout).not.toContain("user.hack.storage.");
  const requests = await Bun.file(join(root, "requests")).text();
  const compiler = await Bun.file(join(root, "compiler-requests")).text();
  await Bun.write(
    join(root, ".hack/hack.project.json"),
    "malformed authored source"
  );
  await Bun.write(
    join(root, ".hack/hack.env.default.yaml"),
    "malformed private env"
  );
  expect((await cli(root, ["down", "--json"])).code).toBe(1);
  expect(await Bun.file(join(root, "requests")).text()).toBe(requests);
  const recovered = await recover(root);
  expect(recovered.code).toBe(1);
  expect(JSON.parse(recovered.stdout)).toMatchObject({
    ok: false,
    error: { code: "E_COMPOSE_FAILED" },
  });
  expect(await Bun.file(join(root, "engine")).exists()).toBe(false);
  await noRecoveryHelperRequests(root, requests);
  expect(await Bun.file(join(root, "compiler-requests")).text()).toBe(compiler);
  const retained = await saved(root);
  expect(retained.pending?.generationId).toBe(generationId);
  expect(retained.storageWitnesses).toEqual(witnesses);
  expect(retained.storageWitnessesPending).toBe(true);
  expect(retained.retainedStorage).toHaveLength(1);
});

import {
  afterEach,
  beforeEach,
  expect,
  setDefaultTimeout,
  setSystemTime,
  spyOn,
  test,
} from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  composeEnvOverridePath,
  prepareForegroundComposeEnvOverride,
} from "../src/lib/compose-env-at-rest.ts";
import {
  acquireLegacyComposeAdoptionBinding,
  inspectLegacyComposeAdoptionResources,
  inspectLegacyComposeSourceBindResources,
  LegacyComposeAdoptionBindingError,
} from "../src/lib/native-compose-adoption-binding.ts";
import { executeLegacyComposeRetainedPlan } from "../src/lib/native-compose-adoption-execution.ts";
import {
  type LegacyComposeJobState,
  legacyComposeFreshJobResult,
} from "../src/lib/native-compose-adoption-jobs.ts";
import {
  planLegacyComposeAdoption,
  planLegacyComposeSourceBindAdoption,
} from "../src/lib/native-compose-adoption-plan.ts";
import {
  hasLegacyComposeGeneratedSources,
  legacyAdoptionInternalOverridePath,
} from "../src/lib/native-compose-adoption-projection.ts";
import { legacyComposeRetainedPlan } from "../src/lib/native-compose-adoption-readiness.ts";
import { acquireNativeConfigImportInputs } from "../src/lib/native-config-import-inputs.ts";
import { mapLegacyNativeStorageAdoption } from "../src/lib/native-config-import-plan.ts";
import { restoreEnv } from "./helpers/env.ts";

/**
 * The product's default deadline for one aggregate Docker probe
 * (`createNativeComposeProbe`).
 */
const PROBE_DEADLINE_MS = 15_000;
/**
 * The probe deadline this file's acquisitions use unless a test names its own
 * `timeoutMs` (see {@link acquireFixtureBinding}). Each acquisition and each
 * freshness check owns one probe with this deadline. Every fake Docker query
 * is a cold Bun process, and one probe runs a dozen or more, so under heavy
 * host load the product default refused with `E_LEGACY_COMPOSE_BINDING_PROBE`
 * in tests that do not test deadlines (HACK-1452).
 */
const FIXTURE_PROBE_DEADLINE_MS = 3 * PROBE_DEADLINE_MS;
/**
 * Bun's 5 s default would budget host process start-up rather than the
 * product, and an expired test keeps running against the next test's shared
 * root (HACK-1432, as HACK-1367 found for the ownership tests). Apart from the
 * moving job snapshot case, which names {@link MOVING_JOB_TEST_TIMEOUT_MS},
 * each test here creates at most seven probes (counted per test, HACK-1452),
 * each bounded by at most a fixture probe deadline, so a slow host ends in the
 * product's own closed refusal before this budget expires.
 */
const FAKE_DOCKER_TEST_TIMEOUT_MS = 8 * FIXTURE_PROBE_DEADLINE_MS;
setDefaultTimeout(FAKE_DOCKER_TEST_TIMEOUT_MS);
/**
 * The largest probe deadline `createNativeComposeProbe` admits. The
 * cancellation tests give their hanging probe this deadline so that only their
 * abort ends it. They do not wait on their own clock for the child to start:
 * {@link startedChild} returns when the child publishes its PID, and fails
 * distinctly if the acquisition settles first (HACK-1319).
 */
const CANCELLED_CHILD_PROBE_DEADLINE_MS = 60_000;
/** How often {@link startedChild} checks for the published PID. */
const CHILD_START_POLL_MS = 10;
/**
 * The deadline of the probe the timeout test lets expire. The test pins
 * `Date.now()` while it acquires, so the probe arms this whole deadline as a
 * real timer after it spawns its child, however long the host takes to get
 * there (HACK-1319).
 */
const EXPIRING_PROBE_DEADLINE_MS = 150;
/**
 * How many freshness checks the moving job snapshot case's ordered start makes.
 * Each is one `assertFresh`, one fixture-deadline probe. The V7 job executor
 * checks once on entry; for `db`, once before its start and twice in its
 * started wait (one poll, one closing check); for the `seed` job, twice in its
 * dependency wait, once for its attempt, once before its start and three times
 * in its completion wait (its first poll still sees the job running); for
 * `web`, twice in its dependency wait, once before its start and twice in its
 * started wait; then twice in the final wait, once for the final read and once
 * on exit. The case asserts that it made no more than this.
 */
const ORDERED_START_FRESHNESS_CHECKS = 20;
/**
 * The aggregate deadline of the moving job snapshot case's ordered start: one
 * fixture probe deadline for each freshness check, so the start refuses for
 * its own deadline only after a probe could have refused for its own. The
 * maintained job fixture's 20 s bound, and then a 180 s bound sized from four
 * checks, refused with "did not become ready" under heavy load; each check
 * took 7-17 s at a load average of about 115 (HACK-1452).
 */
const ORDERED_OPERATION_DEADLINE_MS =
  ORDERED_START_FRESHNESS_CHECKS * FIXTURE_PROBE_DEADLINE_MS;
/**
 * The moving job snapshot case's own test budget: its ordered start, plus the
 * 5 probes it makes outside the start (3 before it: the acquisition creates 2
 * and the first resolve 1; 2 after it: the closing freshness check and the
 * closing resolve), each one fixture-deadline probe, plus one more probe
 * deadline for the fixture's file reads and the readiness polls' sleeps. A
 * slow host therefore ends in the closed refusal before Bun's timeout.
 */
const MOVING_JOB_TEST_TIMEOUT_MS =
  ORDERED_OPERATION_DEADLINE_MS + 6 * FIXTURE_PROBE_DEADLINE_MS;
/**
 * The probe deadline of the tests that prove a moving snapshot exhausts it.
 * Each repeated scan is several cold fake Docker processes, so a 3 s deadline
 * under heavy load ended before the first bridge read (HACK-1452). The test
 * still requires repeated scans and a refusal soon after this deadline.
 */
const EXHAUSTED_PROBE_DEADLINE_MS = PROBE_DEADLINE_MS;
/** How late after its deadline an exhausted probe may refuse under load. */
const EXHAUSTED_REFUSAL_SLACK_MS = 5000;
/**
 * A placeholder acquisition repeats bridge scans under one probe deadline
 * (two extra scans with two owned bridges). The default refused one under
 * heavy host load (HACK-1432), so the placeholder tests name a wider deadline
 * for their clean baseline and their placeholder acquisition alike.
 */
const PLACEHOLDER_RESCAN_PROBE_TIMEOUT_MS = 3 * PROBE_DEADLINE_MS;
/** A clean acquire and resolve, then a placeholder acquire and resolve. */
const PLACEHOLDER_RESCAN_TEST_TIMEOUT_MS =
  4 * PLACEHOLDER_RESCAN_PROBE_TIMEOUT_MS;
const CANARY = "synthetic-private-adoption-canary";
const ID = "a".repeat(64);
const NETWORK = "b".repeat(64);
const VOLUME = "original_private_database";
const CREATED = "2026-01-01T01:02:03Z";
type Fixture = {
  engine: string;
  container: Record<string, unknown>[];
  volume: Record<string, unknown>[];
  network: Record<string, unknown>[];
  mode?: string;
};
let root: string;
let projectRoot: string;
let priorPath: string | undefined;
let fixture: Fixture;
let snapshotCaseActive = false;
let snapshotCaseUnconfirmed = false;
beforeEach(async () => {
  if (snapshotCaseUnconfirmed) {
    throw new Error("Snapshot case lifetime unconfirmed; fixture retained.");
  }
  priorPath = process.env.PATH;
  root = await realpath(
    await mkdtemp(join(tmpdir(), "native-adoption-binding-"))
  );
  projectRoot = join(root, "checkout");
  await mkdir(join(projectRoot, ".hack"), { recursive: true });
  await writeFile(
    join(projectRoot, ".hack/hack.config.json"),
    '{"name":"fixture"}\n'
  );
  await writeFile(
    join(projectRoot, ".hack/docker-compose.yml"),
    `name: fixture\nservices:\n  db:\n    image: ${CANARY}\n    environment:\n      PRIVATE: ${CANARY}\n      EMPTY: ""\n    volumes:\n      - data:/var/lib/database\nvolumes:\n  data:\n    name: ${VOLUME}\n`
  );
  fixture = {
    engine: CANARY,
    container: [
      {
        id: ID,
        name: "/fixture-db-1",
        project: "fixture",
        native: "",
        service: "db",
        number: "1",
        oneoff: "False",
        running: true,
        workingDir: join(projectRoot, ".hack"),
        configFiles: join(projectRoot, ".hack/docker-compose.yml"),
        mounts: [
          {
            type: "volume",
            name: VOLUME,
            source: "/var/lib/docker/volumes/original/_data",
            target: "/var/lib/database",
            rw: true,
          },
        ],
        networks: [{ name: "fixture_default", id: NETWORK }],
      },
    ],
    volume: [
      {
        id: VOLUME,
        name: VOLUME,
        project: "fixture",
        native: "",
        storage: "data",
        createdAt: CREATED,
        driver: "local",
        scope: "local",
        mountpoint: "/var/lib/docker/volumes/original/_data",
        options: null,
      },
    ],
    network: [
      {
        id: NETWORK,
        name: "fixture_default",
        project: "fixture",
        native: "",
        logical: "default",
        createdAt: CREATED,
        driver: "bridge",
        scope: "local",
        internal: false,
        containers: [ID],
      },
    ],
  };
  await writeFile(
    join(root, "docker"),
    `#!${process.execPath}
import {appendFileSync, existsSync, readFileSync, renameSync, writeFileSync} from "node:fs";
const root = ${JSON.stringify(root)};
const args = process.argv.slice(2);
appendFileSync(root + "/commands", JSON.stringify(args) + "\\n");
const fixture = JSON.parse(readFileSync(root + "/fixture.json", "utf8"));
const [kind, action] = args;
if (!(kind === "info" && action === "--format") && (!['container','volume','network'].includes(kind) || !['ls','inspect'].includes(action) || !args.includes('--format'))) {writeFileSync(root + "/mutation", "unauthorized command");process.exit(99);}
if (fixture.mode === "fail") {console.error(${JSON.stringify(CANARY)});process.exit(29);}
if (fixture.mode === "malformed") {console.log(${JSON.stringify(CANARY)});process.exit(0);}
// Publish the PID by rename: a child killed mid-write must never leave an empty "started" (HACK-1452).
if (fixture.mode === "hang") {writeFileSync(root + "/started.tmp", String(process.pid));renameSync(root + "/started.tmp", root + "/started");await Bun.sleep(60_000);}
if (fixture.mode === "overflow") {await Bun.write(Bun.stdout, "x".repeat(9 * 1024 * 1024));process.exit(0);}
if (fixture.mode === "stderr-overflow") {await Bun.write(Bun.stderr, "x".repeat(17 * 1024));process.exit(0);}
let networkOrdinal = 0;
if (kind === "network" && action === "inspect" && existsSync(root+'/snapshot-network-ordinal')) {
 networkOrdinal = Number(readFileSync(root+'/snapshot-network-ordinal','utf8')) + 1;
 writeFileSync(root+'/snapshot-network-ordinal',String(networkOrdinal));
}
if (fixture.mode === "snapshot-wrong-bridge" && networkOrdinal === 4) {
 fixture.container[0].running = false;
 for (const bridge of fixture.network) bridge.containers = bridge.containers.filter(id => id !== 'a'.repeat(64));
 fixture.network.find(row => row.logical === 'edge').containers.push('c'.repeat(64));
}
if (fixture.mode?.startsWith('source-bind-c2-') && kind === 'container' && action === 'inspect') {
 const path = root+'/source-bind-container-ordinal';
 const ordinal = existsSync(path) ? Number(readFileSync(path,'utf8')) + 1 : 1;
 writeFileSync(path,String(ordinal));
 if (ordinal === 2) {
  const bind = fixture.container[0].mounts.find(row => row.type === 'bind');
  if (!bind) process.exit(98);
  if (fixture.mode === 'source-bind-c2-source') bind.source += '-replaced';
  if (fixture.mode === 'source-bind-c2-target') bind.target = '/changed';
  if (fixture.mode === 'source-bind-c2-access') bind.rw = false;
  writeFileSync(root+'/fixture.json',JSON.stringify(fixture));
 }
}
if (fixture.mode?.startsWith("snapshot-placeholder-") && kind === "network" && action === "inspect") {
 // Docker keys an endpoint that has no sandbox (mid start/stop) as ep-<endpoint>; this read only.
 const at = fixture.mode.slice("snapshot-placeholder-".length);
 const key = at.endsWith("-malformed") ? "ep-not-an-endpoint" : "ep-" + "d".repeat(64);
 if (at.startsWith("always") || at === String(networkOrdinal)) for (const bridge of fixture.network) bridge.containers = [...bridge.containers, key];
}
if (kind === "info") {console.log(JSON.stringify({id: fixture.engine, os: "linux"}));}
else if (action === "ls") {for (const row of fixture[kind]) console.log(JSON.stringify({id: row.id, name: kind === 'container' ? row.name.slice(1) : row.name, project: row.project ?? ""}));}
else {
 const selected = args.slice(4);const rows = selected.flatMap(id => fixture[kind].filter(row => row.id === id));
 if (!rows.length) process.exit(1);
 for (const row of rows) console.log(JSON.stringify(row));
}
if (fixture.mode === "replace-volume" && kind === "volume" && action === "inspect") {fixture.volume[0].createdAt = '2026-02-02T01:02:03Z';delete fixture.mode;writeFileSync(root + '/fixture.json',JSON.stringify(fixture));}
if (fixture.mode === "source-change" && kind === "info") {appendFileSync(${JSON.stringify(join(projectRoot, ".hack/docker-compose.yml"))}, '\\n');}
if (fixture.mode === "inventory-change" && kind === "container" && action === "ls") {fixture.container.push({...fixture.container[0],id:'c'.repeat(64),name:'/fixture-db-2'});delete fixture.mode;writeFileSync(root+'/fixture.json',JSON.stringify(fixture));}
if (fixture.mode === "snapshot-job-exit" && networkOrdinal === 2) {
 const before = structuredClone(fixture);
 const job = fixture.container.find(row => row.id === 'e'.repeat(64) && row.service === 'seed');
 if (!job || job.running !== true) process.exit(98);
 job.running = false;
 fixture.network[0].containers = fixture.network[0].containers.filter(id => id !== job.id);
 delete fixture.mode;
 writeFileSync(root+'/snapshot-transition.json', JSON.stringify({before, after:fixture, ordinal:networkOrdinal}));
 writeFileSync(root+'/fixture.json', JSON.stringify(fixture));
}
if (fixture.mode?.startsWith("snapshot-guard-") && kind === "network" && action === "inspect") {
 const current = fixture.container[0];
 current.running = !current.running;
 fixture.network[0].containers = current.running ? [current.id] : [];
 if (fixture.mode === "snapshot-guard-foreign") fixture.network[0].containers.push('f'.repeat(64));
 if (fixture.mode === "snapshot-guard-container") current.id = 'f'.repeat(64);
 if (fixture.mode === "snapshot-guard-network") fixture.network[0].createdAt = '2026-02-02T01:02:03Z';
 if (fixture.mode === "snapshot-guard-volume") {
  fixture.volume[0].createdAt = '2026-02-02T01:02:03Z';
  delete fixture.mode;
 }
 writeFileSync(root+'/fixture.json', JSON.stringify(fixture));
}
if (fixture.mode === "snapshot-wrong-bridge" && networkOrdinal === 4) {
 fixture.network.find(row => row.logical === 'edge').containers = [];
 delete fixture.mode;
 writeFileSync(root+'/fixture.json', JSON.stringify(fixture));
}
`
  );
  await chmod(join(root, "docker"), 0o700);
  process.env.PATH = root;
  await save();
});
afterEach(async () => {
  if (snapshotCaseActive || snapshotCaseUnconfirmed) {
    snapshotCaseUnconfirmed = true;
    return;
  }
  restoreEnv("PATH", priorPath);
  await rm(root, { recursive: true, force: true });
});
async function save() {
  await writeFile(join(root, "fixture.json"), JSON.stringify(fixture));
}
async function customBridge() {
  const path = join(projectRoot, ".hack/docker-compose.yml");
  const original = await readFile(path, "utf8");
  await writeFile(
    path,
    `${original.replace(
      "    volumes:\n      - data:/var/lib/database",
      "    networks:\n      private:\n        aliases: [database]\n    volumes:\n      - data:/var/lib/database"
    )}networks:\n  private:\n    driver: bridge\n    internal: true\n`
  );
  container().networks = [
    {
      name: "fixture_private",
      id: NETWORK,
      aliases: ["fixture-db-1", "db", "database"],
    },
  ];
  network().name = "fixture_private";
  network().logical = "private";
  network().internal = true;
  await save();
}
async function twoBridges() {
  await writeFile(
    join(projectRoot, ".hack/docker-compose.yml"),
    `name: fixture\nservices:\n  db:\n    image: ${CANARY}\n    networks:\n      private:\n        aliases: [database]\n      edge:\n        aliases: [writer]\n    volumes:\n      - data:/var/lib/database\n  reader:\n    image: ${CANARY}\n    networks:\n      private:\n        aliases: [read-alias]\nnetworks:\n  private:\n    driver: bridge\n    internal: true\n  edge:\n    driver: bridge\n    internal: false\nvolumes:\n  data:\n    name: ${VOLUME}\n`
  );
  const reader = "c".repeat(64);
  const edge = "d".repeat(64);
  container().networks = [
    {
      name: "fixture_private",
      id: NETWORK,
      aliases: ["fixture-db-1", "db", "database"],
    },
    {
      name: "fixture_edge",
      id: edge,
      aliases: ["fixture-db-1", "db", "writer"],
    },
  ];
  fixture.container.push({
    ...container(),
    id: reader,
    name: "/fixture-reader-1",
    service: "reader",
    mounts: [],
    networks: [
      {
        name: "fixture_private",
        id: NETWORK,
        aliases: ["fixture-reader-1", "reader", "read-alias"],
      },
    ],
  });
  fixture.network[0] = {
    ...network(),
    name: "fixture_private",
    logical: "private",
    internal: true,
    containers: [ID, reader],
  };
  fixture.network.push({
    ...network(),
    id: edge,
    name: "fixture_edge",
    logical: "edge",
    internal: false,
    containers: [ID],
  });
  await save();
}
function container() {
  const row = fixture.container[0];
  if (!row) {
    throw new Error("fixture missing");
  }
  return row;
}
function volume() {
  const row = fixture.volume[0];
  if (!row) {
    throw new Error("fixture missing");
  }
  return row;
}
function network() {
  const row = fixture.network[0];
  if (!row) {
    throw new Error("fixture missing");
  }
  return row;
}
async function refusal(pending: Promise<unknown>, code?: string) {
  try {
    await pending;
    throw new Error("unexpected binding success");
  } catch (error: unknown) {
    expect(error).toBeInstanceOf(LegacyComposeAdoptionBindingError);
    if (code) {
      expect(error).toMatchObject({ code });
    }
    for (const value of [CANARY, projectRoot, VOLUME]) {
      expect(String(error)).not.toContain(value);
      expect(JSON.stringify(error)).not.toContain(value);
    }
  }
  expect(await Bun.file(join(root, "mutation")).exists()).toBe(false);
}
async function commands(): Promise<string[][]> {
  return (await readFile(join(root, "commands"), "utf8"))
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
}
/** Acquires with {@link FIXTURE_PROBE_DEADLINE_MS} unless the test names a deadline. */
function acquireFixtureBinding(opts: {
  readonly projectRoot: string;
  readonly signal?: AbortSignal;
  readonly timeoutMs?: number;
}) {
  return acquireLegacyComposeAdoptionBinding({
    ...opts,
    timeoutMs: opts.timeoutMs ?? FIXTURE_PROBE_DEADLINE_MS,
  });
}
/**
 * Waits for the hanging fake Docker child of `pending` to publish its PID, and
 * returns it. This is a handshake, not a timed wait: it ends when the child
 * publishes, or fails when `pending` settles first, since a settled operation
 * owns no child left to cancel. Under load the acquisition alone took about
 * 14 s before its first probe, so a fixed start-up wait expired (HACK-1319).
 * The fake publishes by rename, and a PID must be a positive integer above 1:
 * `Number("")` is 0, and `process.kill(0, 0)` signals this test's own process
 * group and succeeds.
 */
async function startedChild(pending: Promise<unknown>): Promise<number> {
  const started = join(root, "started");
  let settled = false;
  pending.then(
    () => {
      settled = true;
    },
    () => {
      settled = true;
    }
  );
  while (!(await Bun.file(started).exists())) {
    if (settled) {
      throw new Error(
        "The operation settled before its fake Docker child published a PID."
      );
    }
    await Bun.sleep(CHILD_START_POLL_MS);
  }
  const pid = Number(await readFile(started, "utf8"));
  expect(Number.isSafeInteger(pid) && pid > 1).toBe(true);
  return pid;
}
type ObservedChild = {
  readonly child: ReturnType<typeof Bun.spawn>;
  exited: boolean;
};
/**
 * Records each fake Docker child the product spawns, and when it exits, without
 * changing spawn or the product's timers. The exit callback is registered at
 * spawn, before the probe awaits the same exit, so a refusal that waited for
 * the reaped child always observes `exited` as true. `release` restores
 * `Bun.spawn` and kills any child a broken reaping path left alive.
 */
function observeDockerChildren() {
  const binary = join(root, "docker");
  const children: ObservedChild[] = [];
  const actualSpawn = Bun.spawn;
  const spawn = spyOn(Bun, "spawn").mockImplementation((...args) => {
    const child: ReturnType<typeof Bun.spawn> = Reflect.apply(
      actualSpawn,
      Bun,
      args
    );
    const argv = args[0];
    if (Array.isArray(argv) && argv[0] === binary) {
      const observed: ObservedChild = { child, exited: false };
      children.push(observed);
      void child.exited.then(() => {
        observed.exited = true;
      });
    }
    return child;
  });
  return {
    children,
    release: async () => {
      spawn.mockRestore();
      for (const { child } of children) {
        if (child.exitCode === null && child.signalCode === null) {
          child.kill("SIGKILL");
          await child.exited;
        }
      }
    },
  };
}
/** The refusal resolved only after every observed child was reaped. */
function expectReaped(children: readonly ObservedChild[], pid: number) {
  expect(children.map(({ child }) => child.pid)).toContain(pid);
  for (const { child, exited } of children) {
    expect(exited).toBe(true);
    expect(child.signalCode).toBe("SIGKILL");
    expect(() => process.kill(child.pid, 0)).toThrow();
  }
}

test.each([
  "unchanged",
  "source",
  "target",
  "access",
])("source-bind bracket keeps the exact original mount through C2 (%s)", async (change) => {
  const composePath = join(projectRoot, ".hack/docker-compose.yml");
  const composeText = (await readFile(composePath, "utf8")).replace(
    "      - data:/var/lib/database",
    "      - data:/var/lib/database\n      - ../source:/work:rw"
  );
  await writeFile(composePath, composeText);
  await mkdir(join(projectRoot, "source"));
  const declaredMounts = container().mounts;
  if (!Array.isArray(declaredMounts)) {
    throw new Error("Missing original mount rows");
  }
  container().mounts = [
    ...declaredMounts,
    {
      type: "bind",
      name: null,
      source: join(projectRoot, "source"),
      target: "/work",
      rw: true,
    },
  ];
  fixture.mode = `source-bind-c2-${change}`;
  await save();
  const plan = planLegacyComposeSourceBindAdoption({
    configText: await readFile(
      join(projectRoot, ".hack/hack.config.json"),
      "utf8"
    ),
    composeText,
  });
  if (!(plan.intent && "sourceBinds" in plan.intent)) {
    throw new Error("Missing source-bind candidate");
  }
  const observed = inspectLegacyComposeSourceBindResources({
    root: projectRoot,
    intent: plan.intent,
    timeoutMs: FIXTURE_PROBE_DEADLINE_MS,
  });
  if (change === "unchanged") {
    expect(await observed).toMatchObject({
      binding_version: 12,
      sourceBinds: [
        { service: "db", source: "source", target: "/work", readOnly: false },
      ],
      containers: [{ id: ID, service: "db" }],
    });
  } else {
    await expect(observed).rejects.toThrow();
  }
  expect(
    await readFile(join(root, "source-bind-container-ordinal"), "utf8")
  ).toBe("2");
  const reads = (await commands()).filter(
    (args) => args[0] === "container" && args[1] === "inspect"
  );
  expect(reads).toHaveLength(2);
  expect(reads.every((args) => args[3]?.includes('index $m "Name"'))).toBe(
    true
  );
  expect(await Bun.file(join(root, "mutation")).exists()).toBe(false);
});

test("stopped originals retain configured network identity without active endpoints", async () => {
  const acquired = await acquireFixtureBinding({ projectRoot });
  const original = await acquired.resolveBinding({ projectRoot });
  container().running = false;
  network().containers = [];
  await save();
  await acquired.assertFresh({ projectRoot });
  expect(await acquired.resolveBinding({ projectRoot })).toEqual(original);
  expect(JSON.stringify(original)).not.toContain("running");
});

test(
  "moving job snapshot counterexample retains identity and admits a fresh completed exit",
  async () => {
    snapshotCaseActive = true;
    try {
      const job = "e".repeat(64);
      const web = "c".repeat(64);
      const composeText = JSON.stringify({
        name: "fixture",
        services: {
          db: {
            image: CANARY,
            volumes: ["data:/var/lib/database"],
            healthcheck: {
              test: ["CMD", "probe"],
              interval: "1s",
              timeout: "1s",
              retries: 2,
            },
          },
          seed: {
            image: CANARY,
            command: ["seed-once"],
            labels: { "hack.service.one-shot": "true" },
            depends_on: { db: { condition: "service_healthy" } },
          },
          web: {
            image: CANARY,
            depends_on: {
              seed: { condition: "service_completed_successfully" },
            },
          },
        },
        volumes: { data: { name: VOLUME } },
      });
      await writeFile(
        join(projectRoot, ".hack/docker-compose.yml"),
        composeText
      );
      fixture.container.push(
        {
          ...container(),
          id: job,
          name: "/fixture-seed-1",
          service: "seed",
          mounts: [],
          running: false,
        },
        {
          ...container(),
          id: web,
          name: "/fixture-web-1",
          service: "web",
          mounts: [],
          running: false,
        }
      );
      network().containers = [ID];
      await save();
      const mapped = mapLegacyNativeStorageAdoption({
        configText: '{"name":"fixture"}',
        composeText,
      });
      if (!mapped.candidate) {
        throw new Error("Missing completed-job candidate");
      }
      const plan = legacyComposeRetainedPlan(mapped.candidate);
      expect(plan.requiresV7).toBe(true);
      expect(plan.ordered.find((item) => item.service === "seed")?.kind).toBe(
        "job"
      );
      const acquired = await acquireFixtureBinding({ projectRoot });
      const original = await acquired.resolveBinding({ projectRoot });
      const effects: string[] = [];
      let jobStarted = false;
      let jobArmCommandCursor = 0;
      let bracketTrace: string[][] = [];
      const priorStartedAt = "2026-10-08T00:00:01Z";
      async function observed(): Promise<LegacyComposeJobState[]> {
        const current: Fixture = JSON.parse(
          await readFile(join(root, "fixture.json"), "utf8")
        );
        return current.container.map((row) => ({
          id: String(row.id),
          running: row.running === true,
          paused: false,
          status: row.running ? "running" : "exited",
          health: row.id === ID ? "healthy" : "",
          exitCode: 0,
          startedAt:
            row.id === job && jobStarted
              ? "2026-10-08T00:00:02Z"
              : priorStartedAt,
          finishedAt: row.running
            ? "0001-01-01T00:00:00Z"
            : "2026-10-08T00:00:03Z",
          restartPolicy: "no",
          maximumRetryCount: 0,
        }));
      }
      // The case bound is sized from the counted freshness checks and stays
      // inside this case's own test budget, so a slow host ends in the
      // operation's own refusal rather than an unconfirmed snapshot lifetime.
      let freshnessChecks = 0;
      const deadline = Date.now() + ORDERED_OPERATION_DEADLINE_MS;
      await executeLegacyComposeRetainedPlan({
        plan,
        binding: original,
        operation: "start",
        deadline,
        assertFresh: async () => {
          freshnessChecks += 1;
          await acquired.assertFresh({ projectRoot });
        },
        observe: observed,
        effect: async (action, id) => {
          effects.push(`${action}:${id}`);
          if (action !== "start" || ![ID, job, web].includes(id)) {
            throw new Error("Unexpected synthetic lifecycle call");
          }
          if (id === job) {
            jobStarted = true;
            const selected = fixture.container.find((row) => row.id === job);
            if (!selected) {
              throw new Error("Missing seed fixture");
            }
            selected.running = true;
            network().containers = [ID, job];
            fixture.mode = "snapshot-job-exit";
            await writeFile(join(root, "snapshot-network-ordinal"), "0");
            jobArmCommandCursor = (await commands()).length;
            await save();
          }
          if (id === web) {
            bracketTrace = (await commands()).slice(jobArmCommandCursor);
            // Read the stand-in's persisted terminal seed state before changing
            // only the newly admitted dependent's own running endpoint.
            fixture = JSON.parse(
              await readFile(join(root, "fixture.json"), "utf8")
            );
            const selected = fixture.container.find((row) => row.id === web);
            if (!selected) {
              throw new Error("Missing web fixture");
            }
            selected.running = true;
            network().containers = [ID, web];
            await save();
          }
          return 0;
        },
      });
      expect(Date.now()).toBeLessThan(deadline);
      // The deadline's sizing holds only while the start makes no more checks.
      expect(freshnessChecks).toBeLessThanOrEqual(
        ORDERED_START_FRESHNESS_CHECKS
      );
      expect(effects).toEqual([`start:${ID}`, `start:${job}`, `start:${web}`]);
      const networkOffsets = bracketTrace.flatMap((args, index) =>
        args[0] === "network" && args[1] === "inspect" ? [index] : []
      );
      expect(networkOffsets.length).toBeGreaterThanOrEqual(3);
      for (const offset of [0, 1]) {
        expect(
          bracketTrace
            .slice(networkOffsets[offset]! + 1, networkOffsets[offset + 1]!)
            .map((args) => args.slice(0, 2))
        ).toEqual([["container", "inspect"]]);
      }
      const transition: { before: Fixture; after: Fixture; ordinal: number } =
        JSON.parse(
          await readFile(join(root, "snapshot-transition.json"), "utf8")
        );
      expect(transition.ordinal).toBe(2);
      const expectedAfter = structuredClone(transition.before);
      const selected = expectedAfter.container.find((row) => row.id === job);
      if (!selected) {
        throw new Error("Missing original seed transition");
      }
      selected.running = false;
      expectedAfter.network[0]!.containers = [ID];
      const { mode: _mode, ...expectedWithoutMode } = expectedAfter;
      expect(transition.after).toEqual(expectedWithoutMode);
      const completed = (await observed()).find((row) => row.id === job);
      if (!completed) {
        throw new Error("Missing completed seed observation");
      }
      expect(
        legacyComposeFreshJobResult({
          attempt: { id: job, priorStartedAt },
          observed: completed,
        })
      ).toBe("ready");
      expect(
        legacyComposeFreshJobResult({
          attempt: { id: job, priorStartedAt: completed.startedAt },
          observed: completed,
        })
      ).toBe("waiting");
      expect(
        legacyComposeFreshJobResult({
          attempt: { id: "f".repeat(64), priorStartedAt },
          observed: completed,
        })
      ).toBe("refused");
      expect(
        legacyComposeFreshJobResult({
          attempt: { id: job, priorStartedAt },
          observed: { ...completed, finishedAt: "0001-01-01T00:00:00Z" },
        })
      ).toBe("refused");
      await acquired.assertFresh({ projectRoot });
      expect(await acquired.resolveBinding({ projectRoot })).toEqual(original);
      expect(await Bun.file(join(root, "mutation")).exists()).toBe(false);
    } finally {
      snapshotCaseActive = false;
    }
  },
  MOVING_JOB_TEST_TIMEOUT_MS
);

test.each([
  "foreign",
  "container",
  "network",
  "volume",
])("moving snapshot guard refuses %s drift without mutation", async (kind) => {
  fixture.mode = `snapshot-guard-${kind}`;
  await save();
  await refusal(
    acquireFixtureBinding({ projectRoot }),
    kind === "container"
      ? "E_LEGACY_COMPOSE_BINDING_PROBE"
      : "E_LEGACY_COMPOSE_BINDING_IDENTITY"
  );
  expect(await Bun.file(join(root, "mutation")).exists()).toBe(false);
});

test("moving snapshot guard exhausts the original shared deadline", async () => {
  fixture.mode = "snapshot-guard-unstable";
  await save();
  const started = Date.now();
  await refusal(
    acquireFixtureBinding({
      projectRoot,
      timeoutMs: EXHAUSTED_PROBE_DEADLINE_MS,
    }),
    "E_LEGACY_COMPOSE_BINDING_TIMEOUT"
  );
  expect(Date.now() - started).toBeLessThan(
    EXHAUSTED_PROBE_DEADLINE_MS + EXHAUSTED_REFUSAL_SLACK_MS
  );
  const commands = (await readFile(join(root, "commands"), "utf8"))
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line) as string[]);
  expect(
    commands.filter(
      ([kind, action]) => kind === "network" && action === "inspect"
    ).length
  ).toBeGreaterThan(2);
  expect(await Bun.file(join(root, "mutation")).exists()).toBe(false);
});

function networkInspections(observed: readonly string[][]): number {
  return observed.filter(
    ([kind, action]) => kind === "network" && action === "inspect"
  ).length;
}

test.each([
  // The identity-only first read is always followed by a fresh loop read.
  ["1", 0],
  // A placeholder in the accepted loop read costs exactly one more scan.
  ["2", 1],
] as const)(
  "a sandbox-less endpoint placeholder on bridge read %s is re-observed, never admitted or refused (HACK-1421)",
  async (ordinal, extra) => {
    const clean = await acquireFixtureBinding({
      projectRoot,
      timeoutMs: PLACEHOLDER_RESCAN_PROBE_TIMEOUT_MS,
    });
    const original = await clean.resolveBinding({ projectRoot });
    const baseline = networkInspections(await commands());
    await rm(join(root, "commands"));
    fixture.mode = `snapshot-placeholder-${ordinal}`;
    await writeFile(join(root, "snapshot-network-ordinal"), "0");
    await save();
    const acquired = await acquireFixtureBinding({
      projectRoot,
      timeoutMs: PLACEHOLDER_RESCAN_PROBE_TIMEOUT_MS,
    });
    expect(await acquired.resolveBinding({ projectRoot })).toEqual(original);
    expect(networkInspections(await commands())).toBe(baseline + extra);
    expect(JSON.stringify(original)).not.toContain("ep-");
    expect(await Bun.file(join(root, "mutation")).exists()).toBe(false);
  },
  PLACEHOLDER_RESCAN_TEST_TIMEOUT_MS
);

test(
  "a placeholder on one of two owned bridges is re-observed with both bridges (HACK-1421)",
  async () => {
    await twoBridges();
    const clean = await acquireFixtureBinding({
      projectRoot,
      timeoutMs: PLACEHOLDER_RESCAN_PROBE_TIMEOUT_MS,
    });
    const original = await clean.resolveBinding({ projectRoot });
    const baseline = networkInspections(await commands());
    await rm(join(root, "commands"));
    // Reads 1-2 fix identity; read 3 is the first bridge of the accepted loop scan.
    fixture.mode = "snapshot-placeholder-3";
    await writeFile(join(root, "snapshot-network-ordinal"), "0");
    await save();
    const acquired = await acquireFixtureBinding({
      projectRoot,
      timeoutMs: PLACEHOLDER_RESCAN_PROBE_TIMEOUT_MS,
    });
    expect(await acquired.resolveBinding({ projectRoot })).toEqual(original);
    expect(networkInspections(await commands())).toBe(baseline + 2);
    expect(await Bun.file(join(root, "mutation")).exists()).toBe(false);
  },
  PLACEHOLDER_RESCAN_TEST_TIMEOUT_MS
);

test("a persistent endpoint placeholder exhausts the original shared deadline", async () => {
  fixture.mode = "snapshot-placeholder-always";
  await save();
  const started = Date.now();
  await refusal(
    acquireFixtureBinding({
      projectRoot,
      timeoutMs: EXHAUSTED_PROBE_DEADLINE_MS,
    }),
    "E_LEGACY_COMPOSE_BINDING_TIMEOUT"
  );
  expect(Date.now() - started).toBeLessThan(
    EXHAUSTED_PROBE_DEADLINE_MS + EXHAUSTED_REFUSAL_SLACK_MS
  );
  // Identity read plus at least two discarded loop reads before the deadline.
  expect(networkInspections(await commands())).toBeGreaterThan(2);
});

test("a malformed placeholder-shaped bridge member still refuses identity without retry", async () => {
  fixture.mode = "snapshot-placeholder-always-malformed";
  await save();
  await refusal(
    acquireFixtureBinding({ projectRoot }),
    "E_LEGACY_COMPOSE_BINDING_IDENTITY"
  );
  expect(networkInspections(await commands())).toBe(1);
});

// A duplicate `.Containers` key is never one member or one transient
// placeholder: the first bridge read refuses identity without a retry.
test.each([
  ["container ID", () => [ID, ID]],
  [
    "endpoint placeholder",
    () => [ID, `ep-${"d".repeat(64)}`, `ep-${"d".repeat(64)}`],
  ],
] as const)("a duplicate bridge member key (%s) refuses identity without retry", async (_kind, members) => {
  network().containers = members();
  await save();
  await refusal(
    acquireFixtureBinding({ projectRoot }),
    "E_LEGACY_COMPOSE_BINDING_IDENTITY"
  );
  expect(networkInspections(await commands())).toBe(1);
});

test("moving snapshot guard rejects a selected ID on its undeclared bridge before retry", async () => {
  await twoBridges();
  fixture.mode = "snapshot-wrong-bridge";
  await writeFile(join(root, "snapshot-network-ordinal"), "0");
  await save();
  await refusal(
    acquireFixtureBinding({ projectRoot }),
    "E_LEGACY_COMPOSE_BINDING_IDENTITY"
  );
  const observed = await commands();
  expect(
    observed.filter(
      ([kind, action]) => kind === "network" && action === "inspect"
    )
  ).toHaveLength(4);
  expect(
    observed.filter(
      ([kind, action]) => kind === "container" && action === "inspect"
    )
  ).toHaveLength(1);
  expect(await Bun.file(join(root, "mutation")).exists()).toBe(false);
});

test("one authored bridge binds original physical ID, internal policy and exact live aliases", async () => {
  await customBridge();
  const acquired = await acquireFixtureBinding({ projectRoot });
  expect(acquired.report.binding_version).toBe(3);
  const original = await acquired.resolveBinding({ projectRoot });
  if (original.binding_version !== 3) {
    throw new Error("Expected one owned bridge binding");
  }
  expect(original.network).toMatchObject({
    id: NETWORK,
    name: "fixture_private",
    logical: "private",
    internal: true,
  });
  expect(original.containers).toEqual([
    { id: ID, name: "fixture-db-1", service: "db" },
  ]);
  expect(JSON.stringify(acquired)).not.toContain(NETWORK);
  const customFormat = (await commands())
    .filter((args) => args[0] === "container" && args[1] === "inspect")
    .map((args) => args[args.indexOf("--format") + 1]);
  expect(customFormat.every((value) => value?.includes("$n.Aliases"))).toBe(
    true
  );

  container().running = false;
  network().containers = [];
  (container().networks as Record<string, unknown>[])[0]!.aliases = null;
  await save();
  await acquired.assertFresh({ projectRoot });
  expect(await acquired.resolveBinding({ projectRoot })).toEqual(original);
});

test("two owned bridges bind both original IDs, policies, aliases and exact members", async () => {
  await twoBridges();
  const acquired = await acquireFixtureBinding({ projectRoot });
  expect(acquired.report.binding_version).toBe(5);
  const original = await acquired.resolveBinding({ projectRoot });
  expect(original.binding_version).toBe(5);
  if (original.binding_version !== 5) {
    throw new Error("missing plural binding");
  }
  expect(
    original.networks.map((network) => [
      network.logical,
      network.id,
      network.internal,
    ])
  ).toEqual([
    ["edge", "d".repeat(64), false],
    ["private", NETWORK, true],
  ]);
  expect(original.containers.map((container) => container.id)).toEqual([
    ID,
    "c".repeat(64),
  ]);
  container().running = false;
  fixture.network[0]!.containers = ["c".repeat(64)];
  fixture.network[1]!.containers = [];
  (container().networks as Record<string, unknown>[]).forEach((network) => {
    network.aliases = null;
  });
  await save();
  await acquired.assertFresh({ projectRoot });
  expect(await acquired.resolveBinding({ projectRoot })).toEqual(original);
});

test.each([
  [
    "foreign member",
    () => {
      fixture.network[1]!.containers = [ID, "e".repeat(64)];
    },
  ],
  [
    "duplicate selected name",
    () => {
      fixture.network[1]!.name = "fixture_private";
    },
  ],
  [
    "replaced bridge",
    () => {
      fixture.network[1]!.id = "e".repeat(64);
    },
  ],
  [
    "changed policy",
    () => {
      fixture.network[1]!.internal = true;
    },
  ],
  [
    "alias drift",
    () => {
      (container().networks as Record<string, unknown>[])[1]!.aliases = [
        "db",
        "writer",
      ];
    },
  ],
  [
    "extra attachment",
    () => {
      (fixture.container[1]!.networks as Record<string, unknown>[]).push({
        name: "fixture_edge",
        id: "d".repeat(64),
        aliases: [],
      });
    },
  ],
])("plural binding refuses %s before effect", async (_, change) => {
  await twoBridges();
  const acquired = await acquireFixtureBinding({ projectRoot });
  change();
  await save();
  await refusal(acquired.assertFresh({ projectRoot }));
});

test.each([
  [
    "foreign bridge ID",
    () => {
      (container().networks as Record<string, unknown>[])[0]!.id = "c".repeat(
        64
      );
    },
  ],
  [
    "foreign alias",
    () => {
      (container().networks as Record<string, unknown>[])[0]!.aliases = [
        "fixture-db-1",
        "db",
        "foreign",
      ];
    },
  ],
  [
    "extra alias",
    () => {
      (container().networks as Record<string, unknown>[])[0]!.aliases = [
        "fixture-db-1",
        "db",
        "database",
        "foreign",
      ];
    },
  ],
  [
    "missing alias",
    () => {
      (container().networks as Record<string, unknown>[])[0]!.aliases = [
        "fixture-db-1",
        "db",
      ];
    },
  ],
  [
    "changed policy",
    () => {
      network().internal = false;
    },
  ],
  [
    "foreign member",
    () => {
      network().containers = [ID, "c".repeat(64)];
    },
  ],
  [
    "replacement bridge",
    () => {
      network().id = "c".repeat(64);
    },
  ],
])("owned bridge refuses %s before adoption effects", async (_, change) => {
  await customBridge();
  const acquired = await acquireFixtureBinding({ projectRoot });
  change();
  await save();
  await refusal(acquired.assertFresh({ projectRoot }));
});

test("running original cannot hide absent aliases behind stopped endpoint allowance", async () => {
  await customBridge();
  (container().networks as Record<string, unknown>[])[0]!.aliases = null;
  await save();
  await refusal(acquireFixtureBinding({ projectRoot }));
});

test("mixed stopped and running originals require exactly the running endpoint IDs", async () => {
  const second = "c".repeat(64),
    path = join(projectRoot, ".hack/docker-compose.yml");
  const text = await readFile(path, "utf8"),
    insert = text.lastIndexOf("volumes:\n  data:");
  await writeFile(
    path,
    `${text.slice(0, insert)}  worker:\n    image: ${CANARY}\n    volumes:\n      - data:/var/lib/database\n${text.slice(insert)}`
  );
  fixture.container.push({
    ...container(),
    id: second,
    name: "/fixture-worker-1",
    service: "worker",
    running: false,
  });
  await save();
  const acquired = await acquireFixtureBinding({ projectRoot });
  expect(
    (await acquired.resolveBinding({ projectRoot })).containers
  ).toHaveLength(2);
  network().containers = [];
  await save();
  await refusal(acquired.assertFresh({ projectRoot }));
  network().containers = [ID, second];
  await save();
  await refusal(acquired.assertFresh({ projectRoot }));
  network().containers = [ID, "d".repeat(64)];
  await save();
  await refusal(acquired.assertFresh({ projectRoot }));
});

test("stopped configured NetworkID drift and malformed running state refuse", async () => {
  container().running = false;
  network().containers = [];
  await save();
  const acquired = await acquireFixtureBinding({ projectRoot });
  container().networks = [{ name: "fixture_default", id: "d".repeat(64) }];
  await save();
  await refusal(acquired.assertFresh({ projectRoot }));
  container().networks = [{ name: "fixture_default", id: NETWORK }];
  container().running = "false";
  await save();
  await refusal(acquired.assertFresh({ projectRoot }));
});
test("adoption accepts only a byte-identical foreground env alias in the canonical position", async () => {
  const projectDir = join(projectRoot, ".hack");
  const composeFile = join(projectDir, "docker-compose.yml");
  const canonicalEnv = composeEnvOverridePath({ projectDir });
  const alias = await prepareForegroundComposeEnvOverride({
    projectDir,
    text: 'services:\n  db:\n    environment:\n      PRIVATE: "${FIXTURE_PRIVATE}"\n',
  });
  if (!alias) {
    throw new Error("expected a foreground reference file");
  }
  expect(await hasLegacyComposeGeneratedSources(projectRoot)).toBe(true);
  const { intent } = planLegacyComposeAdoption({
    configText: await readFile(join(projectDir, "hack.config.json"), "utf8"),
    composeText: await readFile(composeFile, "utf8"),
  });
  if (!intent) {
    throw new Error("expected a verified storage intent");
  }
  const composeFiles = [composeFile, canonicalEnv];
  const observe = () =>
    inspectLegacyComposeAdoptionResources({
      root: projectRoot,
      intent,
      composeFiles,
      timeoutMs: FIXTURE_PROBE_DEADLINE_MS,
    });
  container().configFiles = [composeFile, alias].join(",");
  await save();
  const binding = await observe();
  expect(binding).toMatchObject({
    binding_version: 2,
    composeFiles,
    containers: [{ id: ID, name: "fixture-db-1", service: "db" }],
  });
  container().configFiles = composeFile;
  await save();
  await refusal(observe());
  container().configFiles = [alias, composeFile].join(",");
  await save();
  await refusal(observe());
  container().configFiles = [composeFile, alias].join(",");
  await save();
  await writeFile(alias, "services: {}\n");
  await refusal(observe());
});

test("adoption accepts hack up's file list with Hack's internal override in its place (HACK-2967)", async () => {
  const priorHome = process.env.HACK_HOME;
  process.env.HACK_HOME = join(root, "hack-home");
  try {
    const projectDir = join(projectRoot, ".hack");
    const composeFile = join(projectDir, "docker-compose.yml");
    const runtime = join(projectDir, ".internal/compose.runtime.override.yml");
    const canonicalEnv = composeEnvOverridePath({ projectDir });
    // The one path `hack up` writes for this checkout's base instance.
    const internal = legacyAdoptionInternalOverridePath(projectRoot);
    expect(
      internal.startsWith(`${join(root, "hack-home/compose-overrides")}/`)
    ).toBe(true);
    const { intent } = planLegacyComposeAdoption({
      configText: await readFile(join(projectDir, "hack.config.json"), "utf8"),
      composeText: await readFile(composeFile, "utf8"),
    });
    if (!intent) {
      throw new Error("expected a verified storage intent");
    }
    const observe = (composeFiles: readonly string[]) =>
      inspectLegacyComposeAdoptionResources({
        root: projectRoot,
        intent,
        composeFiles,
        timeoutMs: FIXTURE_PROBE_DEADLINE_MS,
      });
    const recorded = async (files: readonly string[]) => {
      container().configFiles = files.join(",");
      await save();
    };
    // What a container started by `hack up` records: the project's file,
    // Hack's internal override, then the generated overrides.
    for (const files of [
      [composeFile, internal, runtime],
      [composeFile, internal, runtime, canonicalEnv],
      [composeFile, internal],
    ]) {
      await recorded(files);
      expect(await observe(files)).toMatchObject({
        binding_version: 2,
        composeFiles: files,
        containers: [{ id: ID, name: "fixture-db-1", service: "db" }],
      });
    }
    const upFiles = [composeFile, internal, runtime];
    // A file the container recorded beyond the canonical list still refuses,
    // whether or not the caller names it.
    const extra = join(root, "extra.override.yml");
    await recorded([...upFiles, extra]);
    await refusal(observe(upFiles));
    await refusal(observe([...upFiles, extra]));
    await recorded([composeFile, extra, internal, runtime]);
    await refusal(observe([composeFile, extra, internal, runtime]));
    // Another project's stored override is not this checkout's.
    const foreign = join(
      root,
      "hack-home/compose-overrides/other-0123456789abcdef/@base.yml"
    );
    await recorded([composeFile, foreign, runtime]);
    await refusal(observe([composeFile, foreign, runtime]));
    // Out of the place `hack up` gives it.
    await recorded([composeFile, runtime, internal]);
    await refusal(observe([composeFile, runtime, internal]));
    // The container recorded it but the verified list leaves it out.
    await recorded(upFiles);
    await refusal(observe([composeFile, runtime]));
  } finally {
    restoreEnv("HACK_HOME", priorHome);
  }
});

/**
 * A project started by `hack up` after the local CA is exported (HACK-2982):
 * Hack's home is under this case's root, the container records `hack up`'s
 * file list, and `trust` holds the two binds the internal override adds, as
 * the engine reports them.
 */
async function startedWithLocalCa() {
  const home = join(root, "hack-home");
  const projectDir = join(projectRoot, ".hack");
  const composeFile = join(projectDir, "docker-compose.yml");
  const runtime = join(projectDir, ".internal/compose.runtime.override.yml");
  const priorHome = process.env.HACK_HOME;
  process.env.HACK_HOME = home;
  const files = [
    composeFile,
    legacyAdoptionInternalOverridePath(projectRoot),
    runtime,
  ];
  const { intent } = planLegacyComposeAdoption({
    configText: await readFile(join(projectDir, "hack.config.json"), "utf8"),
    composeText: await readFile(composeFile, "utf8"),
  });
  if (!intent) {
    throw new Error("expected a verified storage intent");
  }
  const own = [...(container().mounts as Record<string, unknown>[])];
  const pki = join(home, "caddy/pki");
  const trust = {
    ca: {
      type: "bind",
      name: "",
      source: join(pki, "caddy-local-authority.crt"),
      target: "/etc/hack/ca/caddy-local-authority.crt",
      rw: false,
    },
    bundle: {
      type: "bind",
      name: "",
      source: join(pki, "caddy-host-trust-bundle.pem"),
      target: "/etc/hack/ca/trust-bundle.pem",
      rw: false,
    },
  };
  return {
    composeFile,
    runtime,
    files,
    own,
    pki,
    trust,
    /** Records the file list and the first container's mounts, then observes. */
    observe: async (opts: {
      readonly mounts: readonly Record<string, unknown>[];
      readonly composeFiles?: readonly string[];
    }) => {
      const composeFiles = opts.composeFiles ?? files;
      for (const row of fixture.container) {
        row.configFiles = composeFiles.join(",");
      }
      container().mounts = [...opts.mounts];
      await save();
      return await inspectLegacyComposeAdoptionResources({
        root: projectRoot,
        intent,
        composeFiles,
        timeoutMs: FIXTURE_PROBE_DEADLINE_MS,
      });
    },
    restore: () => restoreEnv("HACK_HOME", priorHome),
  };
}

test("adoption accepts the local CA mounts hack up adds, and the binding does not grow (HACK-2982)", async () => {
  const up = await startedWithLocalCa();
  try {
    const { own, trust } = up;
    const plain = await up.observe({ mounts: own });
    // The CA alone (no trust bundle on this home yet), both, in any order.
    for (const mounts of [
      [...own, trust.ca],
      [...own, trust.ca, trust.bundle],
      [trust.bundle, trust.ca, ...own],
    ]) {
      const binding = await up.observe({ mounts });
      expect(binding).toMatchObject({
        binding_version: 2,
        composeFiles: up.files,
        containers: [{ id: ID, name: "fixture-db-1", service: "db" }],
      });
      // The internal override that declares them is bound in the proof; the
      // binding itself keeps its shape, so no saved version moves.
      expect(binding).toEqual(plain);
      expect(JSON.stringify(binding)).not.toContain("/etc/hack/ca");
    }
  } finally {
    up.restore();
  }
});

type LocalCaCase = Awaited<ReturnType<typeof startedWithLocalCa>>;
const refusedLocalCaMounts: readonly (readonly [
  string,
  (up: LocalCaCase) => {
    readonly mounts: readonly Record<string, unknown>[];
    readonly composeFiles?: readonly string[];
  },
])[] = [
  [
    "the CA from another source path",
    ({ own, trust }) => ({
      mounts: [
        ...own,
        {
          ...trust.ca,
          source: join(root, "other-home/caddy/pki/caddy-local-authority.crt"),
        },
        trust.bundle,
      ],
    }),
  ],
  [
    "the trust bundle from another source path",
    ({ own, trust }) => ({
      mounts: [
        ...own,
        trust.ca,
        {
          ...trust.bundle,
          source: join(
            root,
            "other-home/caddy/pki/caddy-host-trust-bundle.pem"
          ),
        },
      ],
    }),
  ],
  [
    "the CA file at another target",
    ({ own, trust }) => ({
      mounts: [
        ...own,
        { ...trust.ca, target: "/usr/local/share/ca-certificates/hack.crt" },
      ],
    }),
  ],
  [
    "an extra mount beside the CA and the bundle",
    ({ own, trust, pki }) => ({
      mounts: [
        ...own,
        trust.ca,
        trust.bundle,
        {
          ...trust.ca,
          source: join(pki, "extra.pem"),
          target: "/etc/hack/ca/extra.pem",
        },
      ],
    }),
  ],
  [
    "a writable CA mount",
    ({ own, trust }) => ({ mounts: [...own, { ...trust.ca, rw: true }] }),
  ],
  [
    "a writable trust bundle mount",
    ({ own, trust }) => ({
      mounts: [...own, trust.ca, { ...trust.bundle, rw: true }],
    }),
  ],
  [
    "a volume at the CA target",
    ({ own, trust }) => ({
      mounts: [...own, { ...trust.ca, type: "volume", name: "local-ca" }],
    }),
  ],
  [
    "the trust bundle without the CA",
    ({ own, trust }) => ({ mounts: [...own, trust.bundle] }),
  ],
  [
    "the CA mounted twice",
    ({ own, trust }) => ({ mounts: [...own, trust.ca, trust.ca] }),
  ],
  [
    "the CA mounts with no internal override in the verified file list",
    ({ own, trust, composeFile, runtime }) => ({
      mounts: [...own, trust.ca, trust.bundle],
      composeFiles: [composeFile, runtime],
    }),
  ],
];
for (const [name, mounts] of refusedLocalCaMounts) {
  test(`adoption refuses ${name} (HACK-2982)`, async () => {
    const up = await startedWithLocalCa();
    try {
      // The same case without the odd mount is accepted, so the refusal is
      // this mount's and not the fixture's.
      await up.observe({ mounts: [...up.own, up.trust.ca, up.trust.bundle] });
      await refusal(
        up.observe(mounts(up)),
        "E_LEGACY_COMPOSE_BINDING_IDENTITY"
      );
    } finally {
      up.restore();
    }
  });
}

test("adoption refuses local CA mounts that differ between the project's services (HACK-2982)", async () => {
  await writeFile(
    join(projectRoot, ".hack/docker-compose.yml"),
    `name: fixture\nservices:\n  db:\n    image: ${CANARY}\n    volumes:\n      - data:/var/lib/database\n  cache:\n    image: ${CANARY}\nvolumes:\n  data:\n    name: ${VOLUME}\n`
  );
  const cache = "c".repeat(64);
  fixture.container.push({
    ...container(),
    id: cache,
    name: "/fixture-cache-1",
    service: "cache",
    mounts: [],
  });
  network().containers = [ID, cache];
  const up = await startedWithLocalCa();
  try {
    const { own, trust } = up;
    const second = fixture.container[1];
    if (!second) {
      throw new Error("fixture missing");
    }
    // `hack up` gives every service the same two mounts.
    second.mounts = [trust.ca, trust.bundle];
    const binding = await up.observe({
      mounts: [...own, trust.ca, trust.bundle],
    });
    expect(binding.containers.map((row) => row.service).sort()).toEqual([
      "cache",
      "db",
    ]);
    second.mounts = [];
    await refusal(
      up.observe({ mounts: [...own, trust.ca, trust.bundle] }),
      "E_LEGACY_COMPOSE_BINDING_IDENTITY"
    );
    second.mounts = [trust.ca];
    await refusal(
      up.observe({ mounts: [...own, trust.ca, trust.bundle] }),
      "E_LEGACY_COMPOSE_BINDING_IDENTITY"
    );
    second.mounts = [trust.ca, trust.bundle];
    await refusal(
      up.observe({ mounts: own }),
      "E_LEGACY_COMPOSE_BINDING_IDENTITY"
    );
  } finally {
    up.restore();
  }
});

test("exact existing identities are private, frozen and repeatedly verified without writes", async () => {
  const before = await readFile(join(projectRoot, ".hack/docker-compose.yml"));
  const acquired = await acquireFixtureBinding({ projectRoot });
  expect(acquired.report).toEqual({
    binding_version: 1,
    status: "verified",
    adoption: "not_performed",
    containers: 1,
    volumes: 1,
  });
  const binding = await acquired.resolveBinding({ projectRoot });
  expect(binding).toMatchObject({
    composeProject: "fixture",
    projectRoot,
    engineId: CANARY,
    containers: [{ id: ID, name: "fixture-db-1", service: "db" }],
    volumes: [
      {
        storage: "data",
        name: VOLUME,
        createdAt: CREATED,
        mountpoint: "/var/lib/docker/volumes/original/_data",
      },
    ],
    network: { id: NETWORK, name: "fixture_default" },
  });
  expect(Object.isFrozen(binding.volumes)).toBe(true);
  expect(Object.keys(acquired)).toEqual(["report"]);
  for (const text of [
    JSON.stringify(acquired),
    JSON.stringify({ ...acquired }),
    JSON.stringify({ ...acquired }),
  ]) {
    for (const value of [
      CANARY,
      ID,
      NETWORK,
      VOLUME,
      projectRoot,
      "assertFresh",
      "resolveBinding",
      "revision",
    ]) {
      expect(text).not.toContain(value);
    }
  }
  expect(await readFile(join(projectRoot, ".hack/docker-compose.yml"))).toEqual(
    before
  );
  expect(
    await Bun.file(join(projectRoot, ".hack/hack.project.json")).exists()
  ).toBe(false);
  for (const args of await commands()) {
    expect(
      args[0] === "info" || args[1] === "ls" || args[1] === "inspect"
    ).toBe(true);
    const format = args[args.indexOf("--format") + 1] ?? "";
    expect(format).not.toContain(".Config.Env");
    expect(format).not.toContain(".Config.Image");
    expect(format).not.toContain("{{json .}}");
  }
});
test("missing existing database volume refuses instead of allocating an empty replacement", async () => {
  fixture.volume = [];
  await save();
  await refusal(
    acquireFixtureBinding({ projectRoot }),
    "E_LEGACY_COMPOSE_BINDING_IDENTITY"
  );
});
test.each([
  ["container", "workingDir", "foreign-checkout"],
  ["container", "configFiles", "multiple,foreign,files"],
  ["container", "service", "foreign"],
  ["container", "oneoff", "True"],
  ["container", "number", "2"],
  ["container", "native", "1"],
  ["volume", "project", "foreign"],
  ["volume", "storage", "replacement"],
  ["volume", "createdAt", null],
  ["volume", "driver", "nfs"],
  ["volume", "scope", "global"],
  ["volume", "options", { device: CANARY }],
  ["volume", "native", "1"],
  ["network", "logical", "other"],
  ["network", "driver", "overlay"],
  ["network", "internal", true],
  ["network", "containers", [ID, "c".repeat(64)]],
])("wrong existing identity refuses: %s.%s", async (kind, key, value) => {
  let row = network();
  if (kind === "container") {
    row = container();
  }
  if (kind === "volume") {
    row = volume();
  }
  row[String(key)] = value;
  await save();
  await refusal(acquireFixtureBinding({ projectRoot }));
});
test.each([
  [
    {
      type: "volume",
      name: "replacement",
      source: "/different",
      target: "/var/lib/database",
      rw: true,
    },
  ],
  [
    {
      type: "volume",
      name: VOLUME,
      source: "/different",
      target: "/var/lib/database",
      rw: true,
    },
  ],
  [
    {
      type: "volume",
      name: VOLUME,
      source: "/var/lib/docker/volumes/original/_data",
      target: "/wrong",
      rw: true,
    },
  ],
  [
    {
      type: "volume",
      name: VOLUME,
      source: "/var/lib/docker/volumes/original/_data",
      target: "/var/lib/database",
      rw: false,
    },
  ],
  [],
])("mounted identity must exactly match authored path and original data: %j", async (...mounts) => {
  container().mounts = mounts;
  await save();
  await refusal(acquireFixtureBinding({ projectRoot }));
});
test.each([
  undefined,
  "",
])("a named volume cannot acquire an absent or empty observed name: %j", async (name) => {
  const mount = container().mounts;
  if (!(Array.isArray(mount) && mount[0])) {
    throw new Error("Missing synthetic retained mount");
  }
  mount[0].name = name;
  await save();
  await refusal(acquireFixtureBinding({ projectRoot }));
});
test.each([
  "container",
  "network",
])("missing existing %s refuses", async (kind) => {
  if (kind === "container") {
    fixture.container = [];
  } else {
    fixture.network = [];
  }
  await save();
  await refusal(acquireFixtureBinding({ projectRoot }));
});
test("the authored default volume name must exist exactly, with no generated native replacement", async () => {
  const path = join(projectRoot, ".hack/docker-compose.yml");
  await writeFile(
    path,
    (await readFile(path, "utf8")).replace(`    name: ${VOLUME}`, "    {}")
  );
  await refusal(acquireFixtureBinding({ projectRoot }));
});
test.each([
  "replace-volume",
  "source-change",
  "inventory-change",
])("changes during acquisition cannot return a stale capability: %s", async (mode) => {
  fixture.mode = mode;
  await save();
  await refusal(acquireFixtureBinding({ projectRoot }));
});
test.each([
  "volume",
  "container",
  "network",
  "engine",
])("captured binding detects later %s replacement", async (kind) => {
  const acquired = await acquireFixtureBinding({ projectRoot });
  if (kind === "volume") {
    volume().createdAt = "2026-02-02T01:02:03Z";
  }
  if (kind === "container") {
    container().id = "c".repeat(64);
  }
  if (kind === "network") {
    network().createdAt = "2026-02-02T01:02:03Z";
  }
  if (kind === "engine") {
    fixture.engine = "other-engine";
  }
  await save();
  await refusal(acquired.assertFresh({ projectRoot }));
});
test.each([
  ".hack/docker-compose.yml",
  ".hack/hack.config.json",
])("raw whitespace-only source change invalidates private binding: %s", async (path) => {
  const acquired = await acquireFixtureBinding({ projectRoot });
  const file = join(projectRoot, path);
  await writeFile(file, `${await readFile(file, "utf8")}\n`);
  await refusal(acquired.resolveBinding({ projectRoot }));
});
test.each([
  ".hack/hack.local.json",
  ".env",
  ".hack/hack.project.json",
  ".git",
])("adding a relevant marker after resolve invalidates binding: %s", async (path) => {
  const acquired = await acquireFixtureBinding({ projectRoot });
  await acquired.resolveBinding({ projectRoot });
  await writeFile(join(projectRoot, path), CANARY);
  await refusal(acquired.assertFresh({ projectRoot }));
});
test("a different checkout target and changed Docker route refuse before a new probe", async () => {
  const acquired = await acquireFixtureBinding({ projectRoot });
  const count = (await commands()).length;
  await refusal(
    acquired.assertFresh({ projectRoot: join(root, "sibling") }),
    "E_LEGACY_COMPOSE_BINDING_CHANGED"
  );
  process.env.PATH = `${root}:changed`;
  await refusal(
    acquired.assertFresh({ projectRoot }),
    "E_LEGACY_COMPOSE_BINDING_CHANGED"
  );
  expect((await commands()).length).toBe(count);
});
test("caller option mutation cannot redirect acquisition", async () => {
  const opts = {
    projectRoot,
    timeoutMs: FIXTURE_PROBE_DEADLINE_MS,
    signal: new AbortController().signal,
  };
  const pending = acquireLegacyComposeAdoptionBinding(opts);
  opts.projectRoot = join(root, "foreign");
  opts.timeoutMs = 1;
  opts.signal = AbortSignal.abort(CANARY);
  const acquired = await pending;
  expect((await acquired.resolveBinding({ projectRoot })).projectRoot).toBe(
    projectRoot
  );
});
test.each([
  "fail",
  "malformed",
  "overflow",
  "stderr-overflow",
])("bounded real probe failures stay redacted: %s", async (mode) => {
  fixture.mode = mode;
  await save();
  await refusal(acquireFixtureBinding({ projectRoot, timeoutMs: 1000 }));
});
test("cancelled real child is reaped and abort reason stays private", async () => {
  fixture.mode = "hang";
  await save();
  const observed = observeDockerChildren();
  const controller = new AbortController();
  const pending = acquireFixtureBinding({
    projectRoot,
    signal: controller.signal,
    timeoutMs: CANCELLED_CHILD_PROBE_DEADLINE_MS,
  });
  try {
    const pid = await startedChild(pending);
    controller.abort(CANARY);
    await refusal(pending, "E_LEGACY_COMPOSE_BINDING_CANCELLED");
    expectReaped(observed.children, pid);
  } finally {
    // A failed start-up wait must not leave this acquisition to reject into a
    // later test, or leave its child alive (HACK-1452).
    controller.abort(CANARY);
    await pending.catch(() => undefined);
    await observed.release();
  }
});
test("timeout reaps real child without authorizing any mutation", async () => {
  const binary = join(root, "docker");
  // A slow startup may be killed before its script can publish a PID. Force that
  // case; observe the actual returned child without changing spawn or the timer.
  await writeFile(binary, `#!${process.execPath}\nawait Bun.sleep(60_000);\n`);
  const observed = observeDockerChildren();
  // The probe reads its deadline from Date.now() when it is created and arms
  // the remainder as a real timer when it spawns. A stall between the two once
  // used up all 150 ms, so the probe refused before it spawned any child.
  // Pinning the clock arms the whole deadline after the spawn; the timer itself
  // still runs in real time (HACK-1319).
  setSystemTime(Date.now());
  try {
    await refusal(
      acquireFixtureBinding({
        projectRoot,
        timeoutMs: EXPIRING_PROBE_DEADLINE_MS,
      }),
      "E_LEGACY_COMPOSE_BINDING_TIMEOUT"
    );
    expect(observed.children.length).toBeGreaterThan(0);
    for (const { child, exited } of observed.children) {
      expect(exited).toBe(true);
      expect(child.signalCode).toBe("SIGKILL");
      expect(await child.exited).not.toBe(0);
      expect(() => process.kill(child.pid, 0)).toThrow();
    }
    expect(await Bun.file(join(root, "started")).exists()).toBe(false);
  } finally {
    setSystemTime();
    // Preserve the assertion failure while preventing a broken reaping path from
    // leaving this exact synthetic child alive in the rest of the test suite.
    await observed.release();
  }
});
test("abort before acquisition starts no Docker process", async () => {
  await refusal(
    acquireFixtureBinding({
      projectRoot,
      signal: AbortSignal.abort(CANARY),
    }),
    "E_LEGACY_COMPOSE_BINDING_CANCELLED"
  );
  expect(await Bun.file(join(root, "commands")).exists()).toBe(false);
});
test("symlinked source and linked Git marker refuse before any engine probe", async () => {
  const file = join(projectRoot, ".hack/hack.config.json");
  await rm(file);
  await symlink(join(projectRoot, ".hack/docker-compose.yml"), file);
  await refusal(acquireFixtureBinding({ projectRoot }));
  expect(await Bun.file(join(root, "commands")).exists()).toBe(false);
  await rm(file);
  await writeFile(file, '{"name":"fixture"}');
  await writeFile(join(projectRoot, ".git"), "gitdir: ../other");
  await refusal(
    acquireFixtureBinding({ projectRoot }),
    "E_LEGACY_COMPOSE_BINDING_UNSUPPORTED"
  );
});
test("source capability hides bytes and detects changes without decrypting or writing", async () => {
  const source = await acquireNativeConfigImportInputs({ projectRoot });
  expect(source.ok).toBe(true);
  expect(JSON.stringify(source)).toBe('{"ok":true}');
  if (!source.ok) {
    throw new Error("fixture source refused");
  }
  expect(source.composeText).toContain(CANARY);
  expect(Object.isFrozen(source)).toBe(true);
  await writeFile(
    join(projectRoot, ".hack/hack.config.json"),
    '{ "name": "fixture" }'
  );
  await expect(source.assertFresh()).rejects.toThrow("values omitted");
  expect(await Bun.file(join(root, "commands")).exists()).toBe(false);
});
test("unknown inactive-profile behavior refuses before Docker inspection", async () => {
  const path = join(projectRoot, ".hack/docker-compose.yml");
  await writeFile(
    path,
    (await readFile(path, "utf8")).replace(
      "volumes:\n  data:",
      "  inactive:\n    image: fixture\n    profiles: [later]\n    privileged: true\nvolumes:\n  data:"
    )
  );
  await refusal(
    acquireFixtureBinding({ projectRoot }),
    "E_LEGACY_COMPOSE_BINDING_UNSUPPORTED"
  );
  expect(await Bun.file(join(root, "commands")).exists()).toBe(false);
});
test("different checkout containers in one project cannot be mistaken for the selected instance", async () => {
  fixture.container.push({
    ...container(),
    id: "c".repeat(64),
    name: "/fixture-db-2",
    workingDir: join(root, "sibling/.hack"),
  });
  await save();
  await refusal(
    acquireFixtureBinding({ projectRoot }),
    "E_LEGACY_COMPOSE_BINDING_IDENTITY"
  );
  expect(await Bun.file(join(root, "commands")).exists()).toBe(true);
});
test("two independently named checkouts retain separate existing data bindings", async () => {
  const sibling = join(root, "sibling");
  await mkdir(join(sibling, ".hack"), { recursive: true });
  await writeFile(
    join(sibling, ".hack/hack.config.json"),
    '{"name":"sibling"}'
  );
  await writeFile(
    join(sibling, ".hack/docker-compose.yml"),
    "name: sibling\nservices:\n  db:\n    image: fixture\n    volumes: [data:/database]\nvolumes:\n  data: {}\n"
  );
  const siblingId = "c".repeat(64);
  const siblingNetwork = "d".repeat(64);
  const siblingVolume = "sibling_data";
  fixture.container.push({
    ...container(),
    id: siblingId,
    name: "/sibling-db-1",
    project: "sibling",
    workingDir: join(sibling, ".hack"),
    configFiles: join(sibling, ".hack/docker-compose.yml"),
    mounts: [
      {
        type: "volume",
        name: siblingVolume,
        source: "/var/lib/docker/volumes/sibling/_data",
        target: "/database",
        rw: true,
      },
    ],
    networks: [{ id: siblingNetwork, name: "sibling_default" }],
  });
  fixture.volume.push({
    ...volume(),
    id: siblingVolume,
    name: siblingVolume,
    project: "sibling",
    mountpoint: "/var/lib/docker/volumes/sibling/_data",
  });
  fixture.network.push({
    ...network(),
    id: siblingNetwork,
    name: "sibling_default",
    project: "sibling",
    containers: [siblingId],
  });
  await save();
  const selected = await acquireFixtureBinding({ projectRoot });
  const other = await acquireFixtureBinding({
    projectRoot: sibling,
  });
  expect(
    (await selected.resolveBinding({ projectRoot })).volumes[0]?.name
  ).toBe(VOLUME);
  expect(
    (await other.resolveBinding({ projectRoot: sibling })).volumes[0]?.name
  ).toBe(siblingVolume);
  await writeFile(
    join(sibling, ".hack/hack.config.json"),
    '{ "name": "sibling" }'
  );
  await selected.assertFresh({ projectRoot });
  await refusal(other.assertFresh({ projectRoot: sibling }));
});
test("captured cancellation cannot be replaced by a later fresh signal", async () => {
  const controller = new AbortController();
  // The freshness check below reuses this deadline for its hanging probe.
  const acquired = await acquireFixtureBinding({
    projectRoot,
    signal: controller.signal,
    timeoutMs: CANCELLED_CHILD_PROBE_DEADLINE_MS,
  });
  fixture.mode = "hang";
  await save();
  const observed = observeDockerChildren();
  const pending = acquired.assertFresh({
    projectRoot,
    signal: new AbortController().signal,
  });
  try {
    // Read the PID before the abort. This test once read it afterwards, from a
    // "started" file a child killed between create and write left empty:
    // Number("") is 0, and process.kill(0, 0) succeeded (HACK-1452).
    const pid = await startedChild(pending);
    controller.abort(CANARY);
    await refusal(pending, "E_LEGACY_COMPOSE_BINDING_CANCELLED");
    // The probe joins its child before it refuses, so this holds at once.
    expectReaped(observed.children, pid);
  } finally {
    controller.abort(CANARY);
    await pending.catch(() => undefined);
    await observed.release();
  }
});
const malformedArguments: readonly {
  readonly label: string;
  readonly value: unknown;
}[] = [
  { label: "null", value: null },
  { label: "undefined", value: undefined },
  { label: "missing root", value: {} },
  { label: "nonstring root", value: { projectRoot: { private: CANARY } } },
  {
    label: "throwing root",
    value: {
      get projectRoot() {
        throw new Error(CANARY);
      },
    },
  },
  {
    label: "invalid signal",
    value: {
      projectRoot: "/",
      signal: {
        get aborted() {
          throw new Error(CANARY);
        },
      },
    },
  },
];
for (const { label, value } of malformedArguments) {
  test(`malformed runtime acquisition argument remains redacted: ${label}`, async () => {
    // Reflect exercises the untyped runtime boundary without weakening API types.
    await refusal(
      Reflect.apply(acquireLegacyComposeAdoptionBinding, undefined, [value]),
      "E_LEGACY_COMPOSE_BINDING_INPUT"
    );
    expect(await Bun.file(join(root, "commands")).exists()).toBe(false);
  });
  test(`malformed runtime freshness argument remains redacted: ${label}`, async () => {
    const acquired = await acquireFixtureBinding({ projectRoot });
    const count = (await commands()).length;
    await refusal(
      Reflect.apply(acquired.assertFresh, undefined, [value]),
      "E_LEGACY_COMPOSE_BINDING_INPUT"
    );
    expect((await commands()).length).toBe(count);
  });
}
test("private source owner redacts malformed argument and getter diagnostics", async () => {
  const source = await acquireNativeConfigImportInputs({ projectRoot });
  if (!source.ok) {
    throw new Error("fixture source refused");
  }
  for (const current of [
    null,
    {
      get signal() {
        throw new Error(CANARY);
      },
    },
    { signal: CANARY },
  ]) {
    const pending = Reflect.apply(source.assertFresh, undefined, [current]);
    await expect(pending).rejects.toThrow("values omitted");
    try {
      await pending;
    } catch (error: unknown) {
      expect(String(error)).not.toContain(CANARY);
    }
  }
  for (const opts of [
    null,
    {
      get projectRoot() {
        throw new Error(CANARY);
      },
    },
    { projectRoot, signal: CANARY },
  ]) {
    const pending = Reflect.apply(acquireNativeConfigImportInputs, undefined, [
      opts,
    ]);
    await expect(pending).rejects.toThrow("values omitted");
    try {
      await pending;
    } catch (error: unknown) {
      expect(String(error)).not.toContain(CANARY);
    }
  }
});

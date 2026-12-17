import {
  afterEach,
  beforeEach,
  expect,
  setDefaultTimeout,
  spyOn,
  test,
} from "bun:test";
import { chmod, mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  assertNativeComposeOwned,
  mergeNativeComposeNetworkPolicies,
  NativeComposeOwnershipError,
  type NativeComposeOwnershipOptions,
  type NativeComposeOwnershipRefusal,
  type NativeComposeTopologyPredicate,
  nativeComposeOwnershipRefusal,
  nativeComposeTopologyPredicate,
  observeNativeComposeStartupOwned,
  observeSavedNativeComposeOwned,
  waitForNativeComposeNetworkMembers,
  waitNativeComposeStartupOwned,
} from "../src/lib/native-compose-ownership.ts";
import { restoreEnv } from "./helpers/env.ts";

const PROJECT = "hack-fixture-instance";
const OWNER = "0".repeat(32);
const GENERATION = "a".repeat(32);
const PENDING = "b".repeat(32);
const ID = "c".repeat(64);
const NETWORK_ID = "d".repeat(64);
const VOLUME = "hack-21-hack-fixture-instance-4-data";
const CREATED = "2026-10-08T00:00:00.123456789Z";
const REBORN = "2026-10-08T00:00:01.123456789Z";
const CANARY = "synthetic-private-env-image-canary";
/**
 * Every fake Docker query here is a cold Bun process, and one scenario can launch
 * dozens. Bun's 5 s default then budgets host process start-up rather than the
 * product, and an expired test keeps running against the next test's shared
 * root. The probe keeps its own default (or test-chosen) timeout in every query.
 */
const FAKE_DOCKER_TEST_TIMEOUT_MS = 60_000;
setDefaultTimeout(FAKE_DOCKER_TEST_TIMEOUT_MS);

const options: NativeComposeOwnershipOptions = {
  composeProject: PROJECT,
  runtimeIdentity: PROJECT,
  ownerToken: OWNER,
  generationIds: [GENERATION, PENDING],
  expectedServices: ["web", "install"],
  expectedVolumes: [{ name: VOLUME, storage: "data" }],
  expectedNetwork: `${PROJECT}_default`,
};
type Fixture = {
  container?: Record<string, unknown>[];
  volume?: Record<string, unknown>[];
  network?: Record<string, unknown>[];
  /** Inspect rows served after the first inspect of that kind (the recheck scan onward). */
  recheck?: {
    container?: Record<string, unknown>[];
    network?: Record<string, unknown>[];
  };
  mode?: string;
  /** Real delay before every fake Docker reply: a slow, loaded host. */
  probeDelayMs?: number;
};
let root: string;
let path: string | undefined;
beforeEach(async () => {
  path = process.env.PATH;
  root = await mkdtemp(join(tmpdir(), "native-compose-ownership-"));
  process.env.PATH = root;
  await Bun.write(
    join(root, "docker"),
    `#!${process.execPath}
import {appendFileSync, existsSync, readFileSync, renameSync, writeFileSync} from "node:fs";
const root = ${JSON.stringify(root)};
const args = process.argv.slice(2);
appendFileSync(root + "/commands", JSON.stringify(args) + "\\n");
const fixture = JSON.parse(readFileSync(root + "/fixture.json", "utf8"));
const [kind, action] = args;
if (!["container","volume","network"].includes(kind) || !["ls","inspect"].includes(action) || !args.includes("--format")) {
 writeFileSync(root + "/mutated", "unexpected engine mutation"); process.exit(99);
}
// Handshake markers appear atomically: a reader never observes a partial pid.
const signal = (name, pid) => { writeFileSync(root + "/" + name + ".tmp", String(pid)); renameSync(root + "/" + name + ".tmp", root + "/" + name); };
if (fixture.probeDelayMs) await Bun.sleep(fixture.probeDelayMs);
if (fixture.mode === "hang") { signal("started", process.pid); await Bun.sleep(60_000); }
if (fixture.mode === "descendant") {
 const child = Bun.spawn([process.execPath, "-e", 'await Bun.sleep(60_000)'], {stdout: "inherit", stderr: "inherit"});
 signal("descendant", child.pid); process.exit(0);
}
if (fixture.mode === "fail") { console.error(${JSON.stringify(CANARY)}); process.exit(23); }
if (fixture.mode === "stderr-overflow") { await Bun.write(Bun.stderr, "x".repeat(17 * 1024)); process.exit(0); }
if (fixture.mode === "overflow") { await Bun.write(Bun.stdout, "x".repeat(9 * 1024 * 1024)); process.exit(0); }
if (fixture.mode === "malformed") { console.log(${JSON.stringify(CANARY)}); process.exit(0); }
if (action === "ls") {
 if (fixture.mode === "cumulative") { const name = "x".repeat(1536 * 1024); await Bun.write(Bun.stdout, JSON.stringify({id: kind === "volume" ? name : "f".repeat(64), name, project: "foreign"}) + "\\n"); process.exit(0); }
 let count = 0; const counter = root + "/lists-" + kind;
 if (existsSync(counter)) count = Number(readFileSync(counter, "utf8"));
 writeFileSync(counter, String(count + 1));
 const rows = (fixture[kind] ?? []).map(row => ({id: row.id, name: kind === "container" ? row.name.replace(/^\\//, "") : row.name, project: row.project ?? ""}));
 if (fixture.mode === "inventory-change" && kind === "container" && count > 0) rows.push({id: "e".repeat(64), name: ${JSON.stringify(`${PROJECT}-web-1`)}, project: "foreign"});
 for (const row of rows) console.log(JSON.stringify(row));
} else {
 const selected = args.slice(args.indexOf("--format") + 2);
 if (fixture.mode === "vanished") process.exit(1);
 const counter = root + "/inspects-" + kind;
 const count = existsSync(counter) ? Number(readFileSync(counter, "utf8")) : 0;
 writeFileSync(counter, String(count + 1));
 const rows = (count > 0 ? fixture.recheck?.[kind] : undefined) ?? fixture[kind] ?? [];
 if (fixture.mode === "endpoint-drift" && kind === "container" && count > 0) {
   rows[0].networks[Object.keys(rows[0].networks)[0]].NetworkID = "f".repeat(64);
 }
 if (fixture.mode === "restart-member-transition" && kind === "container" && count > 0) {
   rows[0].state = "running";
 }
 if (fixture.mode === "restart-member-transition" && kind === "network" && count > 0) {
   rows[0].containers[${JSON.stringify(ID)}] = {};
 }
 if (["restart-placeholder-transition", "restart-placeholder-next-query"].includes(fixture.mode) && kind === "container" && count > 0) {
   for (const row of rows) if (row.state === "restarting") row.state = "running";
 }
 if (["restart-placeholder-transition", "restart-placeholder-next-query"].includes(fixture.mode) && kind === "network" && count > (fixture.mode === "restart-placeholder-next-query" ? 1 : 0)) {
   for (const row of rows) for (const [key, member] of Object.entries(row.containers)) {
     if (!key.startsWith("ep-")) continue;
     const owner = fixture.container.find(container => container.name === "/" + member.Name);
     delete row.containers[key];
     row.containers[owner.id] = member;
   }
 }
 if (fixture.mode === "placeholder-to-foreign" && kind === "network" && count > 0) {
   for (const row of rows) for (const key of Object.keys(row.containers)) {
     if (!key.startsWith("ep-")) continue;
     delete row.containers[key];
     row.containers["f".repeat(64)] = {Name: "foreign-member"};
   }
 }
 const order = fixture.mode === "volume-order" && kind === "volume" && count > 0 ? [...selected].reverse() : selected;
 for (const id of order) { const row = rows.find(row => row.id === id); if (!row) process.exit(1); console.log(JSON.stringify(row)); }
 if (fixture.mode === "volume-rebirth" && kind === "volume" && count === 0) {
   fixture.volume[0].createdAt = ${JSON.stringify(REBORN)};
   writeFileSync(root + "/fixture.json", JSON.stringify(fixture));
 }
}
`
  );
  await chmod(join(root, "docker"), 0o700);
});
afterEach(async () => {
  restoreEnv("PATH", path);
  await rm(root, { recursive: true, force: true });
});
function owned(): Fixture {
  return {
    container: [
      {
        id: ID,
        name: `/${PROJECT}-web-1`,
        project: PROJECT,
        version: "1",
        instance: PROJECT,
        owner: OWNER,
        generation: GENERATION,
        service: "web",
        oneoff: "False",
        state: "running",
        exitCode: 0,
        health: "healthy",
        networks: {
          [`${PROJECT}_default`]: {
            NetworkID: NETWORK_ID,
            Aliases: [`${PROJECT}-web-1`, "web"],
          },
        },
      },
    ],
    volume: [
      {
        id: VOLUME,
        name: VOLUME,
        project: PROJECT,
        version: "1",
        instance: PROJECT,
        owner: OWNER,
        storage: "data",
        createdAt: CREATED,
      },
    ],
    network: [
      {
        id: NETWORK_ID,
        name: `${PROJECT}_default`,
        project: PROJECT,
        version: "1",
        instance: PROJECT,
        owner: OWNER,
        driver: "bridge",
        internal: false,
        containers: { [ID]: { Name: `${PROJECT}-web-1` } },
      },
    ],
  };
}
async function prepare(value: Fixture): Promise<void> {
  await Promise.all(
    ["container", "volume", "network"].flatMap((kind) =>
      ["lists", "inspects"].map((query) =>
        rm(join(root, `${query}-${kind}`), { force: true })
      )
    )
  );
  await Bun.write(join(root, "fixture.json"), JSON.stringify(value));
}
async function commands(): Promise<string[][]> {
  return (await readFile(join(root, "commands"), "utf8"))
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
}
async function expectRefusal(
  opts = options,
  code = "E_NATIVE_COMPOSE_OWNERSHIP",
  reason?: NativeComposeOwnershipRefusal,
  topologyPredicate?: NativeComposeTopologyPredicate
) {
  let captured: unknown;
  try {
    await assertNativeComposeOwned(opts);
    throw new Error("unexpected probe success");
  } catch (error: unknown) {
    captured = error;
    expect(error).toBeInstanceOf(NativeComposeOwnershipError);
    expect(error).toMatchObject({ code });
    if (reason !== undefined) {
      expect(nativeComposeOwnershipRefusal(error)).toBe(reason);
    }
    if (topologyPredicate !== undefined) {
      expect(nativeComposeTopologyPredicate(error)).toBe(topologyPredicate);
    }
    expect(String(error)).not.toContain(CANARY);
    expect(JSON.stringify(error)).not.toContain(CANARY);
  }
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
  return captured;
}

test("ownership refusal diagnostics cannot be forged, copied or obtained through getters", () => {
  let issued: unknown;
  try {
    mergeNativeComposeNetworkPolicies({
      proposed: [],
      retained: [
        [{ name: "fixture_default", driver: "bridge", internal: false }],
      ],
    });
  } catch (error: unknown) {
    issued = error;
  }
  expect(issued).toBeInstanceOf(NativeComposeOwnershipError);
  if (!(issued instanceof NativeComposeOwnershipError)) {
    throw new Error("Missing owner-issued refusal");
  }
  expect(nativeComposeOwnershipRefusal(issued)).toBe("bridge-policy");
  expect(issued).toMatchObject({ code: "E_NATIVE_COMPOSE_NETWORK_TRANSITION" });
  expect(String(issued)).toBe(
    "NativeComposeOwnershipError: Native Compose network topology changed. Run hack down for this instance before applying the change; values omitted."
  );
  expect(JSON.parse(JSON.stringify(issued))).toEqual({
    code: "E_NATIVE_COMPOSE_NETWORK_TRANSITION",
    name: "NativeComposeOwnershipError",
  });
  const clone = { ...issued, reason: "bridge-policy", secret: CANARY };
  let getters = 0;
  const accessor = Object.defineProperty({}, "reason", {
    get() {
      getters += 1;
      throw new Error(CANARY);
    },
  });
  const proxy = new Proxy(
    {},
    {
      get() {
        getters += 1;
        throw new Error(CANARY);
      },
    }
  );
  for (const candidate of [
    new NativeComposeOwnershipError("E_NATIVE_COMPOSE_OWNERSHIP"),
    clone,
    Object.create(issued),
    accessor,
    proxy,
    null,
    undefined,
    CANARY,
    1,
  ]) {
    expect(nativeComposeOwnershipRefusal(candidate)).toBeUndefined();
    expect(nativeComposeTopologyPredicate(candidate)).toBeUndefined();
  }
  expect(getters).toBe(0);
});

test("topology predicates distinguish original refusal sites and preserve the first failure", async () => {
  const predicates: NativeComposeTopologyPredicate[] = [
    "network-members-shape",
    "network-member-id",
    "member-container-endpoint",
    "workload-policy",
    "workload-endpoint-keyset",
    "created-endpoint-membership",
    "live-endpoint-membership",
  ];
  for (const predicate of predicates) {
    const fixture = owned();
    const container = fixture.container?.[0];
    const network = fixture.network?.[0];
    if (!(container && network)) {
      throw new Error("Missing topology fixture");
    }
    let selection = options;
    if (predicate === "network-members-shape") {
      network.containers = null;
      // A later keyset failure must not replace the first refused predicate.
      container.networks = {};
    } else if (predicate === "network-member-id") {
      network.containers = { invalid: {} };
    } else if (predicate === "member-container-endpoint") {
      network.containers = { ["f".repeat(64)]: {} };
    } else if (predicate === "workload-policy") {
      selection = { ...options, expectedWorkloadNetworks: [] };
    } else if (predicate === "workload-endpoint-keyset") {
      (container.networks as Record<string, unknown>).foreign = {};
    } else if (predicate === "created-endpoint-membership") {
      container.state = "created";
      container.networks = {
        [`${PROJECT}_default`]: { NetworkID: "", Aliases: null },
      };
    } else {
      network.containers = {};
    }
    await prepare(fixture);
    let error: unknown;
    if (predicate === "created-endpoint-membership") {
      try {
        await observeSavedNativeComposeOwned(selection);
      } catch (caught) {
        error = caught;
      }
      expect(nativeComposeOwnershipRefusal(error)).toBe("topology");
      expect(nativeComposeTopologyPredicate(error)).toBe(predicate);
    } else {
      error = await expectRefusal(
        selection,
        "E_NATIVE_COMPOSE_OWNERSHIP",
        "topology",
        predicate
      );
    }
    const serialized = JSON.stringify(error);
    expect(serialized).not.toContain(predicate);
    expect(serialized).not.toContain(CANARY);
    expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
  }
}, 30_000);

test("topology predicate evidence rejects hostile fields and cannot be copied or forged", async () => {
  const fixture = owned();
  const network = fixture.network?.[0];
  if (!network) {
    throw new Error("Missing topology fixture");
  }
  network.containers = {};
  await prepare(fixture);
  const issued = await expectRefusal(
    options,
    "E_NATIVE_COMPOSE_OWNERSHIP",
    "topology",
    "live-endpoint-membership"
  );
  expect(nativeComposeTopologyPredicate(issued)).toBe(
    "live-endpoint-membership"
  );
  let reads = 0;
  const hostile = new Proxy(
    {},
    {
      get() {
        reads++;
        throw new Error(CANARY);
      },
      has() {
        reads++;
        throw new Error(CANARY);
      },
    }
  );
  const accessor = Object.defineProperty({}, "topologyPredicate", {
    get() {
      reads++;
      throw new Error(CANARY);
    },
  });
  for (const candidate of [
    { topologyPredicate: "live-endpoint-membership" },
    { ...(issued as object), topologyPredicate: "live-endpoint-membership" },
    Object.create(issued as object),
    new NativeComposeOwnershipError("E_NATIVE_COMPOSE_OWNERSHIP"),
    hostile,
    accessor,
    null,
    undefined,
    CANARY,
  ]) {
    expect(nativeComposeTopologyPredicate(candidate)).toBeUndefined();
  }
  expect(reads).toBe(0);
  // A later independent refusal cannot relabel the exact first issued error.
  network.containers = null;
  await prepare(fixture);
  await expectRefusal(
    options,
    "E_NATIVE_COMPOSE_OWNERSHIP",
    "topology",
    "network-members-shape"
  );
  expect(nativeComposeTopologyPredicate(issued)).toBe(
    "live-endpoint-membership"
  );
});

test("selected on-failure restart is unready until two stable owned scans", async () => {
  const fixture = owned();
  const container = fixture.container?.[0];
  const network = fixture.network?.[0];
  if (!(container && network)) {
    throw new Error("Missing owned retry fixture");
  }
  container.state = "restarting";
  network.containers = {};
  await prepare(fixture);
  expect(await observeNativeComposeStartupOwned(options, ["web"])).toBeNull();
  // The same observation must never authorize effect or finalization ownership.
  await expectRefusal(options, "E_NATIVE_COMPOSE_OWNERSHIP", "topology");
  fixture.mode = "restart-member-transition";
  await prepare(fixture);
  await expectRefusal(options);
  await prepare(fixture);
  expect(await observeNativeComposeStartupOwned(options, ["web"])).toBeNull();
  expect(
    (await observeNativeComposeStartupOwned(options, ["web"]))?.containers[0]
  ).toMatchObject({ id: ID, state: "running" });
  expect((await assertNativeComposeOwned(options)).containers[0]).toMatchObject(
    {
      id: ID,
      state: "running",
    }
  );
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

const PLACEHOLDER_KEY = `ep-${"9".repeat(64)}`;
async function inspectCount(): Promise<number> {
  return (await Bun.file(join(root, "commands")).exists())
    ? (await commands()).filter(([, action]) => action === "inspect").length
    : 0;
}
const RETRY_ID = "3".repeat(64);
const placeholderOptions: NativeComposeOwnershipOptions = {
  ...options,
  expectedServices: ["web", "install", "worker", "retry"],
};
/** Captured docker-e2e shape: three container-ID members plus one `ep-` key for the restarting retry service. */
function restartingPlaceholder(): Fixture {
  const fixture = owned();
  const web = fixture.container?.[0];
  const network = fixture.network?.[0];
  if (!(web && network)) {
    throw new Error("Missing owned placeholder fixture");
  }
  const service = (id: string, name: string, state: string) => ({
    ...web,
    id,
    name: `/${PROJECT}-${name}-1`,
    service: name,
    state,
    exitCode: state === "restarting" ? 17 : 0,
    health: null,
    networks: {
      [`${PROJECT}_default`]: {
        NetworkID: NETWORK_ID,
        Aliases: [`${PROJECT}-${name}-1`, name],
      },
    },
  });
  fixture.container = [
    web,
    service("1".repeat(64), "install", "running"),
    service("2".repeat(64), "worker", "running"),
    service(RETRY_ID, "retry", "restarting"),
  ];
  network.containers = {
    [ID]: { Name: `${PROJECT}-web-1` },
    ["1".repeat(64)]: { Name: `${PROJECT}-install-1` },
    ["2".repeat(64)]: { Name: `${PROJECT}-worker-1` },
    [PLACEHOLDER_KEY]: { Name: `${PROJECT}-retry-1` },
  };
  return fixture;
}

test("a restarting endpoint placeholder member must resolve to a container ID in the recheck scan", async () => {
  const fixture = restartingPlaceholder();
  // Unresolved past the scan budget: the placeholder persists into the recheck scan.
  await prepare(fixture);
  const before = await inspectCount();
  const unresolved = await observeNativeComposeStartupOwned(
    placeholderOptions,
    ["retry"]
  ).catch((error: unknown) => error);
  expect(unresolved).toBeInstanceOf(NativeComposeOwnershipError);
  expect(nativeComposeOwnershipRefusal(unresolved)).toBe("topology");
  expect(nativeComposeTopologyPredicate(unresolved)).toBe("network-member-id");
  expect((await inspectCount()) - before).toBe(6);
  expect(JSON.stringify(unresolved)).not.toContain("ep-");
  expect(String(unresolved)).not.toContain(PLACEHOLDER_KEY);
  await prepare(fixture);
  await expectRefusal(
    placeholderOptions,
    "E_NATIVE_COMPOSE_OWNERSHIP",
    "topology",
    "network-member-id"
  );
  // Resolved within the budget: the recheck observes the retry container ID instead.
  fixture.mode = "restart-placeholder-transition";
  await prepare(fixture);
  expect(
    await observeNativeComposeStartupOwned(placeholderOptions, ["retry"])
  ).toBeNull();
  expect(
    (await observeNativeComposeStartupOwned(placeholderOptions, ["retry"]))
      ?.containers
  ).toMatchObject([
    { id: "1".repeat(64), state: "running" },
    { id: "2".repeat(64), state: "running" },
    { id: RETRY_ID, service: "retry", state: "running" },
    { id: ID, state: "running" },
  ]);
  expect(
    (await assertNativeComposeOwned(placeholderOptions)).containers
  ).toHaveLength(4);
  // The placeholder never grants effect authority while its container restarts.
  await prepare(fixture);
  await expectRefusal(
    placeholderOptions,
    "E_NATIVE_COMPOSE_OWNERSHIP",
    "topology"
  );
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

/**
 * Captured docker-e2e shape (HACK-1271): the same-scan container inspect runs before the
 * network inspect, so the retry container is observed `running` and then exits and begins
 * its on-failure restart before the bridge is read, which shows only its `ep-` placeholder.
 */
test("a placeholder for a running on-failure container inspected before its restart re-observes instead of refusing", async () => {
  const fixture = restartingPlaceholder();
  const retry = fixture.container?.[3];
  if (!retry) {
    throw new Error("Missing owned placeholder fixture");
  }
  retry.state = "running";
  retry.exitCode = 0;
  // Resolved within the budget: the recheck observes the retry container ID instead.
  fixture.mode = "restart-placeholder-transition";
  await prepare(fixture);
  const before = await inspectCount();
  expect(
    await observeNativeComposeStartupOwned(placeholderOptions, ["retry"])
  ).toBeNull();
  expect((await inspectCount()) - before).toBe(6);
  expect(
    (await observeNativeComposeStartupOwned(placeholderOptions, ["retry"]))
      ?.containers
  ).toMatchObject([
    { id: "1".repeat(64), state: "running" },
    { id: "2".repeat(64), state: "running" },
    { id: RETRY_ID, service: "retry", state: "running" },
    { id: ID, state: "running" },
  ]);
  // The placeholder never grants effect authority, and strict/saved reads never admit it.
  await prepare(fixture);
  await expectRefusal(
    placeholderOptions,
    "E_NATIVE_COMPOSE_OWNERSHIP",
    "topology",
    "network-member-id"
  );
  await prepare(fixture);
  await expect(
    observeSavedNativeComposeOwned(placeholderOptions)
  ).rejects.toBeInstanceOf(NativeComposeOwnershipError);
  // Unresolved past the scan budget: the placeholder persists into the recheck scan.
  fixture.mode = undefined;
  await prepare(fixture);
  const unresolved = await observeNativeComposeStartupOwned(
    placeholderOptions,
    ["retry"]
  ).catch((error: unknown) => error);
  expect(unresolved).toBeInstanceOf(NativeComposeOwnershipError);
  expect(nativeComposeOwnershipRefusal(unresolved)).toBe("topology");
  expect(nativeComposeTopologyPredicate(unresolved)).toBe("network-member-id");
  expect(String(unresolved)).not.toContain(PLACEHOLDER_KEY);
  // The settled check after the readiness deadline refuses the running placeholder.
  fixture.mode = "restart-placeholder-transition";
  await prepare(fixture);
  const settled = await observeNativeComposeStartupOwned(
    placeholderOptions,
    ["retry"],
    { membership: "settled" }
  ).catch((error: unknown) => error);
  expect(nativeComposeTopologyPredicate(settled)).toBe("network-member-id");
  // A running container with no placeholder and no membership (its restart backoff,
  // HACK-1279) stays unready, and the settled check refuses it.
  const memberless = restartingPlaceholder();
  const memberlessRetry = memberless.container?.[3];
  const memberlessNetwork = memberless.network?.[0];
  if (!(memberlessRetry && memberlessNetwork)) {
    throw new Error("Missing owned placeholder fixture");
  }
  memberlessRetry.state = "running";
  delete (memberlessNetwork.containers as Record<string, unknown>)[
    PLACEHOLDER_KEY
  ];
  await prepare(memberless);
  expect(
    await observeNativeComposeStartupOwned(placeholderOptions, ["retry"])
  ).toBeNull();
  await prepare(memberless);
  const fenced = await observeNativeComposeStartupOwned(
    placeholderOptions,
    ["retry"],
    { membership: "settled" }
  ).catch((error: unknown) => error);
  expect(fenced).toBeInstanceOf(NativeComposeOwnershipError);
  expect(nativeComposeTopologyPredicate(fenced)).toBe(
    "live-endpoint-membership"
  );
  await prepare(memberless);
  await expectRefusal(
    placeholderOptions,
    "E_NATIVE_COMPOSE_OWNERSHIP",
    "topology",
    "live-endpoint-membership"
  );
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

test("endpoint placeholders for non-restarting, unknown, duplicate or memberless containers refuse", async () => {
  for (const change of [
    "created",
    "exited",
    "unknown-name",
    "missing-name",
    "non-record",
    "also-member",
    "duplicate",
    "other-prefix",
    "no-endpoint",
    "unselected",
    "oneoff",
  ]) {
    const fixture = restartingPlaceholder();
    const network = fixture.network?.[0];
    const retry = fixture.container?.[3];
    if (!(network && retry)) {
      throw new Error("Missing owned placeholder fixture");
    }
    const members = network.containers as Record<string, unknown>;
    if (change === "running" || change === "created" || change === "exited") {
      retry.state = change;
    } else if (change === "unknown-name") {
      members[PLACEHOLDER_KEY] = { Name: `${PROJECT}-foreign-1` };
    } else if (change === "missing-name") {
      members[PLACEHOLDER_KEY] = {};
    } else if (change === "non-record") {
      members[PLACEHOLDER_KEY] = `${PROJECT}-retry-1`;
    } else if (change === "also-member") {
      members[RETRY_ID] = { Name: `${PROJECT}-retry-1` };
    } else if (change === "duplicate") {
      members[`ep-${"8".repeat(64)}`] = { Name: `${PROJECT}-retry-1` };
    } else if (change === "other-prefix") {
      delete members[PLACEHOLDER_KEY];
      members[`endpoint-${"9".repeat(64)}`] = { Name: `${PROJECT}-retry-1` };
    } else if (change === "no-endpoint") {
      retry.networks = {};
    } else if (change === "oneoff") {
      retry.oneoff = "True";
    }
    fixture.mode = "restart-placeholder-transition";
    await prepare(fixture);
    const before = await inspectCount();
    const error = await observeNativeComposeStartupOwned(
      placeholderOptions,
      change === "unselected" ? ["web"] : ["retry"]
    ).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(NativeComposeOwnershipError);
    expect(nativeComposeOwnershipRefusal(error)).toBe("topology");
    expect(nativeComposeTopologyPredicate(error)).toBe("network-member-id");
    expect((await inspectCount()) - before).toBe(3);
  }
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

/**
 * HACK-1279 case 1: `retry` was a container-ID member in the first scan, then exited and
 * restarted; the recheck reads its new endpoint before the sandbox joins.
 */
function recheckPlaceholder(recheckState: "restarting" | "running"): Fixture {
  const fixture = restartingPlaceholder();
  const retry = fixture.container?.[3];
  const network = fixture.network?.[0];
  if (!(retry && network)) {
    throw new Error("Missing owned placeholder fixture");
  }
  retry.state = "running";
  retry.exitCode = 0;
  const recheck = structuredClone(fixture);
  const members = network.containers as Record<string, unknown>;
  members[RETRY_ID] = members[PLACEHOLDER_KEY];
  delete members[PLACEHOLDER_KEY];
  const recheckRetry = recheck.container?.[3];
  if (!recheckRetry) {
    throw new Error("Missing owned placeholder fixture");
  }
  recheckRetry.state = recheckState;
  recheckRetry.exitCode = recheckState === "restarting" ? 17 : 0;
  fixture.recheck = { container: recheck.container, network: recheck.network };
  return fixture;
}

test("a placeholder first seen in the recheck scan stays unready only for the exact restarted container", async () => {
  for (const state of ["running", "restarting"] as const) {
    await prepare(recheckPlaceholder(state));
    const before = await inspectCount();
    expect(
      await observeNativeComposeStartupOwned(placeholderOptions, ["retry"])
    ).toBeNull();
    expect((await inspectCount()) - before).toBe(6);
    // Strict, saved and settled reads never admit it.
    await prepare(recheckPlaceholder(state));
    await expectRefusal(
      placeholderOptions,
      "E_NATIVE_COMPOSE_OWNERSHIP",
      "topology",
      "network-member-id"
    );
    await prepare(recheckPlaceholder(state));
    await expect(
      observeSavedNativeComposeOwned(placeholderOptions)
    ).rejects.toBeInstanceOf(NativeComposeOwnershipError);
    await prepare(recheckPlaceholder(state));
    const settled = await observeNativeComposeStartupOwned(
      placeholderOptions,
      ["retry"],
      { membership: "settled" }
    ).catch((error: unknown) => error);
    expect(nativeComposeTopologyPredicate(settled)).toBe("network-member-id");
  }
  for (const change of [
    "created",
    "exited",
    "unknown-name",
    "missing-name",
    "non-record",
    "also-member",
    "duplicate",
    "other-prefix",
    "no-endpoint",
    "unselected",
    "oneoff",
    "first-exited",
    "first-placeholder",
  ]) {
    const fixture = recheckPlaceholder("running");
    const network = fixture.recheck?.network?.[0];
    const retry = fixture.recheck?.container?.[3];
    const firstRetry = fixture.container?.[3];
    const firstNetwork = fixture.network?.[0];
    if (!(network && retry && firstRetry && firstNetwork)) {
      throw new Error("Missing owned placeholder fixture");
    }
    const members = network.containers as Record<string, unknown>;
    const firstMembers = firstNetwork.containers as Record<string, unknown>;
    if (change === "created" || change === "exited") {
      retry.state = change;
    } else if (change === "unknown-name") {
      members[PLACEHOLDER_KEY] = { Name: `${PROJECT}-foreign-1` };
    } else if (change === "missing-name") {
      members[PLACEHOLDER_KEY] = {};
    } else if (change === "non-record") {
      members[PLACEHOLDER_KEY] = `${PROJECT}-retry-1`;
    } else if (change === "also-member") {
      members[RETRY_ID] = { Name: `${PROJECT}-retry-1` };
    } else if (change === "duplicate") {
      members[`ep-${"8".repeat(64)}`] = { Name: `${PROJECT}-retry-1` };
    } else if (change === "other-prefix") {
      delete members[PLACEHOLDER_KEY];
      members[`endpoint-${"9".repeat(64)}`] = { Name: `${PROJECT}-retry-1` };
    } else if (change === "no-endpoint") {
      retry.networks = {};
    } else if (change === "oneoff") {
      retry.oneoff = "True";
    } else if (change === "first-exited") {
      // The first scan must have seen the same container live (on-failure backoff
      // reports `restarting`, never `exited`).
      firstRetry.state = "exited";
      firstRetry.exitCode = 17;
      delete firstMembers[RETRY_ID];
    } else if (change === "first-placeholder") {
      // A placeholder that persists from the first scan into the recheck.
      delete firstMembers[RETRY_ID];
      firstMembers[PLACEHOLDER_KEY] = { Name: `${PROJECT}-retry-1` };
    }
    await prepare(fixture);
    const error = await observeNativeComposeStartupOwned(
      placeholderOptions,
      change === "unselected" ? ["web"] : ["retry"]
    ).catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(NativeComposeOwnershipError);
    expect(nativeComposeOwnershipRefusal(error)).toBe("topology");
    expect([change, nativeComposeTopologyPredicate(error)]).toEqual([
      change,
      "network-member-id",
    ]);
  }
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

test("restart observation keeps foreign and incomplete endpoint shapes fenced", async () => {
  for (const change of [
    "wrong-service",
    "running",
    "wrong-id",
    "empty-id",
    "alias-drift",
    "empty-aliases",
    "foreign-owner",
    "foreign-generation",
    "foreign-member",
    "extra-attachment",
    "ingress",
  ]) {
    const fixture = owned();
    const container = fixture.container?.[0];
    const network = fixture.network?.[0];
    if (!(container && network)) {
      throw new Error("Missing owned retry fixture");
    }
    container.state = change === "running" ? "running" : "restarting";
    network.containers =
      change === "foreign-member" ? { ["f".repeat(64)]: {} } : {};
    let selection = options;
    if (change === "wrong-id" || change === "empty-id") {
      container.networks = {
        [`${PROJECT}_default`]: {
          NetworkID: change === "wrong-id" ? "f".repeat(64) : "",
          Aliases: [`${PROJECT}-web-1`, "web"],
        },
      };
    } else if (change === "alias-drift" || change === "empty-aliases") {
      container.networks = {
        [`${PROJECT}_default`]: {
          NetworkID: NETWORK_ID,
          Aliases:
            change === "alias-drift" ? [`${PROJECT}-web-1`, "foreign"] : [],
        },
      };
    } else if (change === "extra-attachment") {
      (container.networks as Record<string, unknown>).foreign = {
        NetworkID: "f".repeat(64),
        Aliases: ["foreign"],
      };
    } else if (change === "foreign-owner") {
      network.owner = "f".repeat(32);
    } else if (change === "foreign-generation") {
      container.generation = "f".repeat(32);
    } else if (change === "ingress") {
      (container.networks as Record<string, unknown>)["hack-dev"] = {
        NetworkID: "e".repeat(64),
        Aliases: [`${PROJECT}-web-1`, "web"],
      };
      selection = {
        ...options,
        expectedWorkloadNetworks: [
          {
            generationId: GENERATION,
            service: "web",
            networks: [
              { name: `${PROJECT}_default`, aliases: [] },
              { name: "hack-dev", aliases: [], externalId: "e".repeat(64) },
            ],
          },
        ],
      };
    }
    const restarting = change === "wrong-service" ? ["install"] : ["web"];
    // A selected `running` container absent from its bridge is the restart-backoff race
    // (HACK-1279): unready while transient, refused once settled. Every other shape
    // refuses in both.
    await prepare(fixture);
    if (change === "running") {
      expect(
        await observeNativeComposeStartupOwned(selection, restarting)
      ).toBeNull();
    } else {
      await expect(
        observeNativeComposeStartupOwned(selection, restarting)
      ).rejects.toBeInstanceOf(NativeComposeOwnershipError);
    }
    await prepare(fixture);
    await expect(
      observeNativeComposeStartupOwned(selection, restarting, {
        membership: "settled",
      })
    ).rejects.toBeInstanceOf(NativeComposeOwnershipError);
  }
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

/** Virtual readiness budget; each probe's real timeout is capped by what remains. */
const STARTUP_BUDGET_MS = 30_000;
type StallingClock = ReturnType<typeof stallingClock>;
/**
 * A virtual wall clock that moves only when the wait backs off, and then by
 * `stallMs` (by default a stall longer than {@link STARTUP_BUDGET_MS}). It starts far
 * behind `Date.now()`, so a wait that ignored it would see every deadline as passed.
 */
function stallingClock(stallMs = STARTUP_BUDGET_MS * 2) {
  let now = 1_000_000;
  const backoffs: number[] = [];
  return {
    backoffs,
    clock: {
      now: () => now,
      sleep: async (ms: number) => {
        backoffs.push(ms);
        now += stallMs;
      },
    },
  };
}

/** HACK-1279: a restart race may keep startup unready only until the caller's readiness deadline. */
test("startup wait bounds a missing running member by the readiness deadline", async () => {
  const backoff = owned();
  const container = backoff.container?.[0];
  const network = backoff.network?.[0];
  if (!(container && network)) {
    throw new Error("Missing owned retry fixture");
  }
  // Inspected `running`, then absent from the bridge: the restart backoff race.
  network.containers = {};
  // HACK-2637: the readiness deadline is virtual, so host load cannot reorder it.
  // Every fake Docker reply is slowed: one query takes longer in real time than the
  // whole wall-clock budget this test once used. Each backoff stalls past the
  // deadline, so every wait makes exactly the observations asserted below.
  backoff.probeDelayMs = 50;
  const wait = (
    time: StallingClock,
    deadline = time.clock.now() + STARTUP_BUDGET_MS
  ) =>
    waitNativeComposeStartupOwned({
      ownership: options,
      restartingServices: ["web"],
      deadline,
      ready: () => true,
      clock: time.clock,
    });
  // Permanently missing: unready until the deadline, then the settled check refuses.
  await prepare(backoff);
  const missingTime = stallingClock();
  const started = performance.now();
  const missing = await wait(missingTime).catch((error: unknown) => error);
  expect(performance.now() - started).toBeGreaterThan(250);
  expect(missing).toBeInstanceOf(NativeComposeOwnershipError);
  expect(nativeComposeOwnershipRefusal(missing)).toBe("topology");
  expect(nativeComposeTopologyPredicate(missing)).toBe(
    "live-endpoint-membership"
  );
  expect(missingTime.backoffs).toEqual([500]);
  // The member rejoins: the next observation is owned and ready before the deadline.
  // Here the backoff takes only its requested time.
  backoff.mode = "restart-member-transition";
  await prepare(backoff);
  const observed: unknown[] = [];
  const rejoinTime = stallingClock(500);
  expect(
    (
      await waitNativeComposeStartupOwned({
        ownership: options,
        restartingServices: ["web"],
        deadline: rejoinTime.clock.now() + STARTUP_BUDGET_MS,
        ready: () => true,
        observed: (state) => observed.push(state),
        clock: rejoinTime.clock,
      })
    )?.containers[0]
  ).toMatchObject({ id: ID, state: "running" });
  expect(observed).toHaveLength(1);
  expect(rejoinTime.backoffs).toEqual([500]);
  // A container inspected `restarting` past the deadline times out unready, as before.
  const restarting = owned();
  const restartingContainer = restarting.container?.[0];
  const restartingNetwork = restarting.network?.[0];
  if (!(restartingContainer && restartingNetwork)) {
    throw new Error("Missing owned retry fixture");
  }
  restartingContainer.state = "restarting";
  restartingNetwork.containers = {};
  restarting.probeDelayMs = backoff.probeDelayMs;
  await prepare(restarting);
  const restartingTime = stallingClock();
  expect(await wait(restartingTime)).toBeNull();
  expect(restartingTime.backoffs).toEqual([500]);
  // A deadline that passes before the first observation reads nothing.
  await prepare(backoff);
  const before = await inspectCount();
  const expiredTime = stallingClock();
  expect(await wait(expiredTime, expiredTime.clock.now() - 1)).toBeNull();
  expect(await inspectCount()).toBe(before);
  expect(expiredTime.backoffs).toEqual([]);
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});
test("owned resources yield only bounded readiness observations and exact read-only queries", async () => {
  await prepare(owned());
  expect(await assertNativeComposeOwned(options)).toEqual({
    containers: [
      {
        id: ID,
        name: `${PROJECT}-web-1`,
        generationId: GENERATION,
        service: "web",
        state: "running",
        exitCode: 0,
        health: "healthy",
        oneoff: false,
      },
    ],
    volumes: [{ name: VOLUME, storage: "data", createdAt: CREATED }],
    networks: [{ id: NETWORK_ID, name: `${PROJECT}_default` }],
  });
  for (const args of await commands()) {
    expect(["ls", "inspect"]).toContain(args[1] ?? "");
    expect(args).toContain("--format");
    const format = args[args.indexOf("--format") + 1] ?? "";
    expect(format).not.toContain(".Config.Env");
    expect(format).not.toContain(".Config.Image");
    expect(format).not.toContain("{{json .}}");
    if (args[1] === "inspect" && args[0] !== "volume") {
      expect(args.at(-1)).toMatch(/^[a-f0-9]{64}$/);
    }
  }
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});
test("empty fresh inventory passes and unrelated foreign resources are not inspected", async () => {
  await prepare({
    container: [{ id: ID, name: "/other-web-1", project: "other" }],
  });
  expect(await assertNativeComposeOwned(options)).toEqual({
    containers: [],
    volumes: [],
    networks: [],
  });
  expect((await commands()).every((args) => args[1] === "ls")).toBe(true);
});
test("fully completed real queries never signal an exited process group", async () => {
  await prepare(owned());
  const signals = spyOn(process, "kill").mockImplementation(() => true);
  try {
    expect((await assertNativeComposeOwned(options)).containers).toHaveLength(
      1
    );
    expect(await commands()).toHaveLength(12);
    expect(signals).not.toHaveBeenCalled();
  } finally {
    signals.mockRestore();
  }
});
test("oneoffs and successful jobs use receipt-selected generations and explicit state", async () => {
  const fixture = owned();
  fixture.container = [
    {
      id: ID,
      name: `/${PROJECT}-install-run-random`,
      project: PROJECT,
      version: "1",
      instance: PROJECT,
      owner: OWNER,
      generation: PENDING,
      service: "install",
      oneoff: "True",
      state: "exited",
      exitCode: 0,
      health: null,
      networks: {
        [`${PROJECT}_default`]: {
          NetworkID: NETWORK_ID,
          Aliases: [`${PROJECT}-install-run-random`],
        },
      },
    },
  ];
  await prepare(fixture);
  expect((await assertNativeComposeOwned(options)).containers).toEqual([
    {
      id: ID,
      name: `${PROJECT}-install-run-random`,
      generationId: PENDING,
      service: "install",
      state: "exited",
      exitCode: 0,
      health: null,
      oneoff: true,
    },
  ]);
});
test("mixed receipt-selected generations remain distinct in sanitized observations", async () => {
  const fixture = owned();
  const [current] = fixture.container ?? [];
  if (!current) {
    throw new Error("Missing fixture resource");
  }
  const pendingId = "e".repeat(64);
  fixture.container = [
    current,
    {
      ...current,
      id: pendingId,
      name: `/${PROJECT}-web-run-pending`,
      generation: PENDING,
      oneoff: "True",
      state: "exited",
      health: null,
      networks: {
        [`${PROJECT}_default`]: {
          NetworkID: NETWORK_ID,
          Aliases: [`${PROJECT}-web-run-pending`],
        },
      },
    },
  ];
  await prepare(fixture);
  const { containers } = await assertNativeComposeOwned(options);
  expect(containers).toMatchObject([
    {
      id: ID,
      name: `${PROJECT}-web-1`,
      generationId: GENERATION,
      service: "web",
      oneoff: false,
    },
    {
      id: pendingId,
      name: `${PROJECT}-web-run-pending`,
      generationId: PENDING,
      service: "web",
      oneoff: true,
    },
  ]);
});
test("same-name foreign containers, volumes and networks refuse even without a project label", async () => {
  for (const kind of ["container", "volume", "network"] as const) {
    const fixture = owned();
    const [row] = fixture[kind] ?? [];
    if (!row) {
      throw new Error("Missing fixture resource");
    }
    row.project = null;
    row.instance = "foreign";
    await prepare(fixture);
    await expectRefusal();
  }
});
test("old or missing owner tokens never adopt same-instance resources", async () => {
  for (const kind of ["container", "volume", "network"] as const) {
    for (const owner of ["f".repeat(32), null]) {
      const fixture = owned();
      const [row] = fixture[kind] ?? [];
      if (!row) {
        throw new Error("Missing fixture resource");
      }
      row.owner = owner;
      await prepare(fixture);
      await expectRefusal(
        options,
        "E_NATIVE_COMPOSE_OWNERSHIP",
        "resource-label"
      );
    }
  }
});
test("unsolicited raw inspect fields are rejected without disclosing private values", async () => {
  const fixture = owned();
  const [row] = fixture.container ?? [];
  if (!row) {
    throw new Error("Missing fixture resource");
  }
  row.Config = { Env: [CANARY], Image: CANARY };
  await prepare(fixture);
  await expectRefusal(options, "E_NATIVE_COMPOSE_OWNERSHIP", "unknown");
});
test("every project container is checked, including unknown services and stale or absent generation", async () => {
  for (const fields of [
    { generation: "f".repeat(32) },
    { generation: null },
    { service: "unknown" },
    { version: null },
    { instance: "foreign" },
    { oneoff: null },
    { state: CANARY },
    { health: CANARY },
    { exitCode: -1 },
  ]) {
    const fixture = owned();
    fixture.container = [
      {
        id: ID,
        name: "/otherwise-unexpected-name",
        project: PROJECT,
        version: "1",
        instance: PROJECT,
        owner: OWNER,
        generation: GENERATION,
        service: "web",
        oneoff: "False",
        state: "running",
        exitCode: 0,
        health: null,
        networks: {
          [`${PROJECT}_default`]: {
            NetworkID: NETWORK_ID,
            Aliases: ["otherwise-unexpected-name", "web"],
          },
        },
        ...fields,
      },
    ];
    await prepare(fixture);
    const reason =
      "generation" in fields
        ? "generation"
        : "state" in fields || "health" in fields || "exitCode" in fields
          ? "state"
          : "resource-label";
    await expectRefusal(options, "E_NATIVE_COMPOSE_OWNERSHIP", reason);
  }
});
test("persistent storage must match exact generated name and logical storage ownership", async () => {
  const fixture = owned();
  fixture.volume = [
    {
      id: VOLUME,
      name: VOLUME,
      project: PROJECT,
      version: "1",
      instance: PROJECT,
      owner: OWNER,
      storage: "wrong",
      createdAt: CREATED,
    },
  ];
  await prepare(fixture);
  await expectRefusal();
  await prepare(owned());
  await expectRefusal({ ...options, expectedVolumes: [] });
  await expectRefusal({ ...options, expectedNetwork: "another-default" });
});
test("retained volume policy requires exact presence and birth while cold inventory stays admissible", async () => {
  const retained: NativeComposeOwnershipOptions = {
    ...options,
    expectedVolumes: [
      { name: VOLUME, storage: "data", mustExist: true, createdAt: CREATED },
    ],
  };
  await prepare(owned());
  expect((await assertNativeComposeOwned(retained)).volumes).toEqual([
    { name: VOLUME, storage: "data", createdAt: CREATED },
  ]);
  await prepare({});
  await expectRefusal(retained, "E_NATIVE_COMPOSE_OWNERSHIP", "volume-birth");
  // Legacy history can require presence without inventing a prior birth.
  await expectRefusal({
    ...options,
    expectedVolumes: [{ name: VOLUME, storage: "data", mustExist: true }],
  });
  expect((await assertNativeComposeOwned(options)).volumes).toEqual([]);
  const replaced = owned();
  const volume = replaced.volume?.[0];
  if (!volume) {
    throw new Error("Missing volume fixture");
  }
  volume.createdAt = REBORN;
  await prepare(replaced);
  await expectRefusal(retained, "E_NATIVE_COMPOSE_OWNERSHIP", "volume-birth");
});
test.each([
  null,
  "",
  "0",
  CANARY,
  "2026-10-08 00:00:00",
])("volume creation facts refuse malformed %j without exposing values", async (createdAt) => {
  const fixture = owned();
  const volume = fixture.volume?.[0];
  if (!volume) {
    throw new Error("Missing volume fixture");
  }
  volume.createdAt = createdAt;
  await prepare(fixture);
  await expectRefusal();
});
test("a same-name same-label volume replacement between inspections refuses before effect authority", async () => {
  await prepare({ ...owned(), mode: "volume-rebirth" });
  await expectRefusal({
    ...options,
    expectedVolumes: [
      { name: VOLUME, storage: "data", mustExist: true, createdAt: CREATED },
    ],
  });
});
test("stable volume births tolerate reordered complete inspect rows", async () => {
  const fixture = owned();
  const volume = fixture.volume?.[0];
  if (!volume) {
    throw new Error("Missing volume fixture");
  }
  fixture.volume = [
    volume,
    {
      ...volume,
      id: `${VOLUME}-archive`,
      name: `${VOLUME}-archive`,
      storage: "archive",
    },
  ];
  fixture.mode = "volume-order";
  await prepare(fixture);
  const result = await assertNativeComposeOwned({
    ...options,
    expectedVolumes: [
      { name: VOLUME, storage: "data", createdAt: CREATED },
      { name: `${VOLUME}-archive`, storage: "archive", createdAt: CREATED },
    ],
  });
  expect(
    [...result.volumes].sort((left, right) =>
      left.name.localeCompare(right.name)
    )
  ).toEqual([
    { name: VOLUME, storage: "data", createdAt: CREATED },
    { name: `${VOLUME}-archive`, storage: "archive", createdAt: CREATED },
  ]);
});
test("vanished resources and changed selected inventory refuse without retry or mutation", async () => {
  for (const mode of ["vanished", "inventory-change"]) {
    await prepare({ ...owned(), mode });
    await expectRefusal(
      options,
      mode === "vanished"
        ? "E_NATIVE_COMPOSE_PROBE"
        : "E_NATIVE_COMPOSE_OWNERSHIP",
      mode === "vanished" ? undefined : "cross-scan-drift"
    );
  }
});
test("daemon failures and malformed replies are fixed and redacted", async () => {
  for (const mode of ["fail", "malformed"]) {
    await prepare({ mode });
    await expectRefusal(options, "E_NATIVE_COMPOSE_PROBE");
  }
});
test("stream budgets are enforced while the child writes stdout or stderr", async () => {
  for (const mode of ["overflow", "stderr-overflow", "cumulative"]) {
    await prepare({ mode });
    await expectRefusal(options, "E_NATIVE_COMPOSE_PROBE_BUDGET");
  }
});
test("inspect argv batching does not cap the number of owned resources", async () => {
  const container = Array.from({ length: 300 }, (_, index) => ({
    id: index.toString(16).padStart(64, "0"),
    name: `/${PROJECT}-web-run-${index}`,
    project: PROJECT,
    version: "1",
    instance: PROJECT,
    owner: OWNER,
    generation: GENERATION,
    service: "web",
    oneoff: "True",
    state: "exited",
    exitCode: 0,
    health: null,
    networks: {
      [`${PROJECT}_default`]: {
        NetworkID: NETWORK_ID,
        Aliases: [`${PROJECT}-web-run-${index}`],
      },
    },
  }));
  const fixture = owned();
  fixture.container = container;
  const [network] = fixture.network ?? [];
  if (!network) {
    throw new Error("Missing owned network fixture");
  }
  network.containers = {};
  await prepare(fixture);
  expect((await assertNativeComposeOwned(options)).containers).toHaveLength(
    300
  );
  const inspected = (await commands()).filter((args) => args[1] === "inspect");
  expect(inspected.filter((args) => args[0] === "container")).toHaveLength(4);
  for (const args of inspected) {
    const ids = args.slice(args.indexOf("--format") + 2);
    expect(
      ids.reduce((size, id) => size + Buffer.byteLength(id) + 1, 0)
    ).toBeLessThanOrEqual(16 * 1024);
  }
});
/**
 * Probe timeouts tried in order for one hanging fake Docker. The kill proof needs
 * the fake Docker to publish its pid before the probe fires; on a loaded host a
 * cold Bun start can exceed the fast rung. An attempt without that handshake is
 * inconclusive (its process died before it could be observed) and escalates; it
 * never counts as a pass. Every attempt still has to refuse with the timeout code.
 * Both modes at every rung plus reaping stay within FAKE_DOCKER_TEST_TIMEOUT_MS.
 */
const HANG_PROBE_TIMEOUTS_MS = [500, 2000, 8000] as const;
/** Bound for the kernel to reap a SIGKILLed orphan after the probe refuses. */
const HANG_REAP_DEADLINE_MS = 10_000;

async function hangHandshakePid(marker: string): Promise<number | undefined> {
  if (!(await Bun.file(marker).exists())) {
    return;
  }
  const pid = Number(await readFile(marker, "utf8"));
  if (!(Number.isSafeInteger(pid) && pid > 1)) {
    throw new Error(`Malformed ${marker} handshake`);
  }
  return pid;
}

async function exitedWithin(pid: number, deadlineMs: number): Promise<boolean> {
  const deadline = Date.now() + deadlineMs;
  while (true) {
    try {
      process.kill(pid, 0);
    } catch {
      return true;
    }
    if (Date.now() >= deadline) {
      return false;
    }
    await Bun.sleep(10);
  }
}

test("a real hanging process times out and its inherited-pipe descendant is killed", async () => {
  for (const mode of ["hang", "descendant"]) {
    const marker = join(root, mode === "hang" ? "started" : "descendant");
    let pid: number | undefined;
    for (const timeoutMs of HANG_PROBE_TIMEOUTS_MS) {
      await rm(marker, { force: true });
      await prepare({ mode });
      await expectRefusal(
        { ...options, timeoutMs },
        "E_NATIVE_COMPOSE_PROBE_TIMEOUT"
      );
      pid = await hangHandshakePid(marker);
      if (pid !== undefined) {
        break;
      }
    }
    if (pid === undefined) {
      throw new Error(
        `Fake Docker never published its ${mode} pid before the longest probe timeout`
      );
    }
    expect(await exitedWithin(pid, HANG_REAP_DEADLINE_MS)).toBe(true);
  }
});

/** Keep a real process and the original deadlines. A cold Bun process on a
 * loaded host can consume the entire first read before it signals its PID. */
async function prepareStalledProbe(stall: "list" | "inspect"): Promise<void> {
  const rows = restartingPlaceholder().container ?? [];
  expect(rows).toHaveLength(4);
  const inventory = rows.map(({ id, name, project }) => ({
    id,
    name: String(name).slice(1),
    project,
  }));
  const targets = inventory
    .map(({ id }) => String(id))
    .sort((a, b) => a.localeCompare(b))
    .join(" ");
  const reply = rows.map((row, index) =>
    index === 0 ? { ...row, owner: "f".repeat(32) } : row
  );
  for (const [file, data] of [
    ["list", inventory],
    ["foreign", reply],
  ] as const) {
    await Bun.write(
      join(root, file),
      `${data.map((row) => JSON.stringify(row)).join("\n")}\n`
    );
  }
  const docker = join(root, "docker");
  await Bun.write(
    docker,
    `#!/bin/sh
set -eu
cd "\${0%/*}"
stall() {
  echo "$$" > "$1.tmp"
  /bin/mv "$1.tmp" "$1"
  exec /bin/sleep 60
}
echo "$1 $2" >> commands
case "$1 $2" in
  "container ls")
    [ "$5" = --format ] || exit 97
    if [ "${stall}" = list ]; then stall started; fi
    exec /bin/cat list ;;
  "container inspect")
    [ "$3" = --format ] && [ "$#" = 8 ] || exit 97
    shift 4
    [ "$*" = "${targets}" ] || exit 98
    if [ ! -f stalled-0 ]; then stall stalled-0; fi
    if [ ! -f stalled-1 ]; then stall stalled-1; fi
    exec /bin/cat foreign ;;
  *) echo unexpected > mutated; exit 99 ;;
esac
`
  );
  await chmod(docker, 0o700);
}

test("abort before spawn and during a real read-only query refuses and reaps the child", async () => {
  await prepareStalledProbe("list");
  await expectRefusal(
    { ...options, signal: AbortSignal.abort() },
    "E_NATIVE_COMPOSE_PROBE_CANCELLED"
  );
  expect(await Bun.file(join(root, "commands")).exists()).toBe(false);
  const controller = new AbortController();
  const attempt = assertNativeComposeOwned({
    ...options,
    signal: controller.signal,
  }).catch((error: unknown) => error);
  const deadline = Date.now() + 2000;
  while (
    !(await Bun.file(join(root, "started")).exists()) &&
    Date.now() < deadline
  ) {
    await Bun.sleep(5);
  }
  controller.abort();
  const result = await attempt;
  expect(await Bun.file(join(root, "started")).exists()).toBe(true);
  expect(result).toMatchObject({ code: "E_NATIVE_COMPOSE_PROBE_CANCELLED" });
  const pid = Number(await readFile(join(root, "started"), "utf8"));
  expect(() => process.kill(pid, 0)).toThrow();
});
test("invalid or conflicting selection refuses before Docker discovery/spawn", async () => {
  for (const invalid of [
    { composeProject: "--malicious" },
    { generationIds: [CANARY] },
    { expectedServices: ["web", "web"] },
    {
      expectedVolumes: [
        { name: VOLUME, storage: "data" },
        { name: VOLUME, storage: "other" },
      ],
    },
  ]) {
    await expectRefusal({ ...options, ...invalid });
  }
  expect(await Bun.file(join(root, "commands")).exists()).toBe(false);
});

const CUSTOM = `hack-net-${PROJECT.length}-${PROJECT}-4-data`;
function customOwned() {
  const fixture = owned();
  const container = fixture.container?.[0];
  const network = fixture.network?.[0];
  if (!(container && network)) {
    throw new Error("Missing owned fixture");
  }
  container.networks = {
    [CUSTOM]: {
      NetworkID: NETWORK_ID,
      Aliases: [`${PROJECT}-web-1`, "web", "db-query"],
    },
  };
  network.name = CUSTOM;
  network.internal = true;
  const { expectedNetwork: _legacy, ...base } = options;
  const selection: NativeComposeOwnershipOptions = {
    ...base,
    expectedNetworks: [{ name: CUSTOM, driver: "bridge", internal: true }],
    expectedWorkloadNetworks: [
      {
        generationId: GENERATION,
        service: "web",
        networks: [{ name: CUSTOM, aliases: ["db-query"] }],
      },
    ],
  };
  return { fixture, selection, container, network };
}

test("custom-only bridge topology validates exact policy, generation and aliases without adding default", async () => {
  const { fixture, selection } = customOwned();
  await prepare(fixture);
  const observed = await assertNativeComposeOwned(selection);
  expect(observed.networks).toEqual([{ id: NETWORK_ID, name: CUSTOM }]);
  expect(observed.containers[0]).toMatchObject({
    generationId: GENERATION,
    service: "web",
    state: "running",
    health: "healthy",
  });
  expect(JSON.stringify(observed)).not.toContain("db-query");
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

test("custom bridge driver, internal flag, aliases, generation and unexpected endpoint drift refuse", async () => {
  for (const change of [
    "driver",
    "internal",
    "alias",
    "generation",
    "extra",
    "missing",
    "reverse-missing",
    "foreign-member",
    "endpoint-drift",
  ]) {
    const { fixture, selection, container, network } = customOwned();
    if (change === "driver") {
      network.driver = "host";
    }
    if (change === "internal") {
      network.internal = false;
    }
    if (change === "alias") {
      container.networks = {
        [CUSTOM]: {
          NetworkID: NETWORK_ID,
          Aliases: [`${PROJECT}-web-1`, "web", "unrequested"],
        },
      };
    }
    if (change === "generation") {
      container.generation = PENDING;
    }
    if (change === "extra") {
      container.networks = {
        [CUSTOM]: {
          NetworkID: NETWORK_ID,
          Aliases: [`${PROJECT}-web-1`, "web", "db-query"],
        },
        foreign: { NetworkID: "f".repeat(64), Aliases: ["web"] },
      };
    }
    if (change === "missing") {
      container.networks = {};
    }
    if (change === "reverse-missing") {
      network.containers = {};
    }
    if (change === "foreign-member") {
      network.containers = { [ID]: {}, ["f".repeat(64)]: {} };
    }
    if (change === "endpoint-drift") {
      fixture.mode = change;
    }
    await prepare(fixture);
    const reason =
      change === "driver" || change === "internal"
        ? "bridge-policy"
        : change === "alias" || change === "endpoint-drift"
          ? "endpoint"
          : "topology";
    await expectRefusal(selection, "E_NATIVE_COMPOSE_OWNERSHIP", reason);
    expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
  }
});

test("unexpected same-project bridges and foreign expected custom names are not silently reused", async () => {
  const { fixture, selection, network } = customOwned();
  fixture.network?.push({
    ...network,
    id: "e".repeat(64),
    name: `${PROJECT}-extra`,
  });
  await prepare(fixture);
  await expectRefusal(selection);
  fixture.network?.pop();
  network.project = "foreign";
  await prepare(fixture);
  await expectRefusal(selection);
});

test("separately pinned ingress must match exact endpoint ID and receives no missing-network recovery waiver", async () => {
  const { fixture, selection, container } = customOwned();
  const ingressId = "e".repeat(64);
  const endpoints = {
    [CUSTOM]: {
      NetworkID: NETWORK_ID,
      Aliases: [`${PROJECT}-web-1`, "web", "db-query"],
    },
    "hack-dev": { NetworkID: ingressId, Aliases: [`${PROJECT}-web-1`, "web"] },
  };
  container.networks = endpoints;
  const routed: NativeComposeOwnershipOptions = {
    ...selection,
    expectedWorkloadNetworks: [
      {
        generationId: GENERATION,
        service: "web",
        networks: [
          { name: CUSTOM, aliases: ["db-query"] },
          { name: "hack-dev", aliases: [], externalId: ingressId },
        ],
      },
    ],
  };
  await prepare(fixture);
  expect((await assertNativeComposeOwned(routed)).containers).toHaveLength(1);
  endpoints["hack-dev"].NetworkID = "f".repeat(64);
  await prepare(fixture);
  await expectRefusal(routed);
  container.state = "exited";
  container.networks = {
    [CUSTOM]: { NetworkID: "", Aliases: null },
    "hack-dev": { NetworkID: "", Aliases: null },
  };
  fixture.network = [];
  await prepare(fixture);
  await expectRefusal({ ...routed, recovery: "down" });
});

test("explicit down recovery can inspect stopped known containers after their owned bridge is absent", async () => {
  const { fixture, selection, container } = customOwned();
  container.state = "exited";
  container.networks = { [CUSTOM]: { NetworkID: "", Aliases: null } };
  fixture.network = [];
  await prepare(fixture);
  await expectRefusal(selection);
  expect(
    (await assertNativeComposeOwned({ ...selection, recovery: "down" }))
      .containers[0]
  ).toMatchObject({ id: ID, generationId: GENERATION, state: "exited" });
  for (const state of ["running", "paused", "restarting"]) {
    container.state = state;
    await prepare(fixture);
    await expectRefusal({ ...selection, recovery: "down" });
  }
  container.state = "exited";
  container.networks = { foreign: { NetworkID: "", Aliases: null } };
  await prepare(fixture);
  await expectRefusal({ ...selection, recovery: "down" });
  container.networks = { [CUSTOM]: { NetworkID: "", Aliases: null } };
  fixture.network = [{ ...customOwned().network, project: "foreign" }];
  await prepare(fixture);
  await expectRefusal({ ...selection, recovery: "down" });
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

test("absent owned bridge recovery refuses an unbound nonempty network ID", async () => {
  for (const aliases of [null, [`${PROJECT}-web-1`, "web", "db-query"]]) {
    const { fixture, selection, container } = customOwned();
    container.state = "exited";
    container.networks = {
      [CUSTOM]: { NetworkID: "f".repeat(64), Aliases: aliases },
    };
    fixture.network = [];
    await prepare(fixture);
    await expectRefusal({ ...selection, recovery: "down" });
  }
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

test("ownership options are captured before awaits so caller alias and generation mutations cannot retarget proof", async () => {
  const { fixture, selection } = customOwned();
  await prepare(fixture);
  const aliases = ["db-query"];
  const generations = [GENERATION];
  const mutable = {
    ...selection,
    generationIds: generations,
    expectedWorkloadNetworks: [
      {
        generationId: GENERATION,
        service: "web",
        networks: [{ name: CUSTOM, aliases }],
      },
    ],
  };
  const spawn = Bun.spawn.bind(Bun);
  const observed = spyOn(Bun, "spawn").mockImplementation(((
    ...args: unknown[]
  ) => {
    const child = Reflect.apply(spawn, Bun, args);
    if (Array.isArray(args[0]) && args[0][0] === join(root, "docker")) {
      aliases.splice(0, aliases.length, "unrequested");
      generations.splice(0, generations.length, PENDING);
    }
    return child;
  }) as typeof Bun.spawn);
  try {
    expect(
      (await assertNativeComposeOwned(mutable)).containers[0]?.generationId
    ).toBe(GENERATION);
  } finally {
    observed.mockRestore();
  }
});

test("saved down recovery admits created empty endpoints only on freshly verified owned bridges", async () => {
  const { fixture, selection, container, network } = customOwned();
  container.state = "created";
  container.networks = { [CUSTOM]: { NetworkID: "", Aliases: null } };
  network.containers = {};
  await prepare(fixture);
  await expectRefusal(selection);
  expect(
    (await assertNativeComposeOwned({ ...selection, recovery: "down" }))
      .containers[0]
  ).toMatchObject({ id: ID, generationId: GENERATION, state: "created" });
  container.networks = {
    [CUSTOM]: {
      NetworkID: "",
      Aliases: [`${PROJECT}-web-1`, "web", "db-query"],
    },
  };
  await prepare(fixture);
  expect(
    (await assertNativeComposeOwned({ ...selection, recovery: "down" }))
      .containers[0]
  ).toMatchObject({ id: ID, state: "created" });
  container.networks = { [CUSTOM]: { NetworkID: "", Aliases: null } };
  for (const change of [
    "wrong-id",
    "alias-drift",
    "running",
    "foreign-bridge",
    "ingress",
  ]) {
    const attempt = structuredClone(fixture);
    const row = attempt.container?.[0];
    const bridge = attempt.network?.[0];
    if (!(row && bridge)) {
      throw new Error("Missing created fixture");
    }
    if (change === "wrong-id") {
      row.networks = { [CUSTOM]: { NetworkID: "f".repeat(64), Aliases: null } };
    }
    if (change === "alias-drift") {
      row.networks = { [CUSTOM]: { NetworkID: "", Aliases: ["unrequested"] } };
    }
    if (change === "running") {
      row.state = "running";
    }
    if (change === "foreign-bridge") {
      bridge.owner = "f".repeat(32);
    }
    const recovery: NativeComposeOwnershipOptions = {
      ...selection,
      recovery: "down",
    };
    if (change === "ingress") {
      row.networks = {
        [CUSTOM]: { NetworkID: "", Aliases: null },
        "hack-dev": { NetworkID: "", Aliases: null },
      };
      await prepare(attempt);
      await expectRefusal({
        ...recovery,
        expectedWorkloadNetworks: [
          {
            generationId: GENERATION,
            service: "web",
            networks: [
              { name: CUSTOM, aliases: ["db-query"] },
              { name: "hack-dev", aliases: [], externalId: "e".repeat(64) },
            ],
          },
        ],
      });
    } else {
      await prepare(attempt);
      await expectRefusal(recovery);
    }
  }
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

test("saved read observes a created unrealized endpoint without authorizing ordinary effects", async () => {
  const { fixture, selection, container, network } = customOwned();
  container.state = "created";
  container.networks = {
    [CUSTOM]: {
      NetworkID: "",
      Aliases: [`${PROJECT}-web-1`, "web", "db-query"],
    },
  };
  network.containers = {};
  await prepare(fixture);
  expect(
    (await observeSavedNativeComposeOwned(selection)).containers[0]
  ).toMatchObject({
    id: ID,
    state: "created",
  });
  await expectRefusal(selection);
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

function interruptedReplacement(): Fixture {
  const fixture = owned();
  const predecessor = fixture.container?.[0];
  if (!predecessor) {
    throw new Error("Missing replacement predecessor");
  }
  fixture.container?.push({
    ...structuredClone(predecessor),
    id: "e".repeat(64),
    name: `/${ID.slice(0, 12)}_${PROJECT}-web-1`,
    generation: PENDING,
    state: "created",
    health: null,
    networks: {
      [`${PROJECT}_default`]: {
        NetworkID: "",
        Aliases: [`${PROJECT}-web-1`, "web"],
      },
    },
  });
  return fixture;
}

test("interrupted replacement observes and recovers only a verified predecessor's temporary name", async () => {
  await prepare(interruptedReplacement());
  const observed = await observeSavedNativeComposeOwned(options);
  expect(observed.containers).toHaveLength(2);
  expect(
    observed.containers.find((row) => row.generationId === PENDING)
  ).toMatchObject({
    state: "created",
    name: `${ID.slice(0, 12)}_${PROJECT}-web-1`,
  });
  await expectRefusal(options);
  expect(
    (await assertNativeComposeOwned({ ...options, recovery: "down" }))
      .containers
  ).toHaveLength(2);
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

test.each([
  "unknown-prefix",
  "missing-predecessor",
  "same-generation",
  "other-service",
  "oneoff",
  "running",
  "alias-drift",
])("interrupted replacement refuses %s", async (change) => {
  const fixture = interruptedReplacement();
  const current = fixture.container?.[0];
  const pending = fixture.container?.[1];
  if (!(current && pending)) {
    throw new Error("Missing replacement fixture");
  }
  if (change === "unknown-prefix") {
    pending.name = `/${"f".repeat(12)}_${PROJECT}-web-1`;
  } else if (change === "missing-predecessor") {
    fixture.container = [pending];
    const network = fixture.network?.[0];
    if (!network) {
      throw new Error("Missing replacement network");
    }
    network.containers = {};
  } else if (change === "same-generation") {
    pending.generation = GENERATION;
  } else if (change === "other-service") {
    current.service = "install";
  } else if (change === "oneoff") {
    pending.oneoff = "True";
  } else if (change === "running") {
    pending.state = "running";
  } else {
    pending.networks = {
      [`${PROJECT}_default`]: { NetworkID: "", Aliases: ["unknown", "web"] },
    };
  }
  await prepare(fixture);
  await expect(observeSavedNativeComposeOwned(options)).rejects.toBeInstanceOf(
    NativeComposeOwnershipError
  );
  await expectRefusal({ ...options, recovery: "down" });
});

test("empty created aliases retain owned renamed-container observation without authorizing effects", async () => {
  const fixture = interruptedReplacement();
  const pending = fixture.container?.[1];
  if (!pending) {
    throw new Error("Missing replacement fixture");
  }
  pending.name = "/unknown-owned-created-name";
  pending.networks = {
    [`${PROJECT}_default`]: { NetworkID: "", Aliases: null },
  };
  await prepare(fixture);
  expect(
    (await observeSavedNativeComposeOwned(options)).containers
  ).toHaveLength(2);
  expect(
    (await assertNativeComposeOwned({ ...options, recovery: "down" }))
      .containers
  ).toHaveLength(2);
  await expectRefusal(options);
});

test.each([
  "running",
  "paused",
  "restarting",
  "exited",
  "missing-bridge",
  "foreign-bridge",
  "foreign-member",
  "created-member",
  "wrong-id",
  "alias-drift",
  "foreign-key",
  "endpoint-drift",
  "recovery-option",
])("saved created observation refuses %s", async (change) => {
  const { fixture, selection, container, network } = customOwned();
  container.state = "created";
  container.networks = { [CUSTOM]: { NetworkID: "", Aliases: null } };
  network.containers = {};
  if (["running", "paused", "restarting", "exited"].includes(change)) {
    container.state = change;
  } else if (change === "missing-bridge") {
    fixture.network = [];
  } else if (change === "foreign-bridge") {
    network.owner = "f".repeat(32);
  } else if (change === "foreign-member" || change === "created-member") {
    network.containers = {
      [change === "created-member" ? ID : "f".repeat(64)]: {},
    };
  } else if (change === "wrong-id") {
    container.networks = {
      [CUSTOM]: { NetworkID: "f".repeat(64), Aliases: null },
    };
  } else if (change === "alias-drift") {
    container.networks = {
      [CUSTOM]: { NetworkID: "", Aliases: ["unrequested"] },
    };
  } else if (change === "foreign-key") {
    container.networks = { foreign: { NetworkID: "", Aliases: null } };
  } else if (change === "endpoint-drift") {
    fixture.mode = change;
  }
  await prepare(fixture);
  await expect(
    observeSavedNativeComposeOwned({
      ...selection,
      ...(change === "recovery-option" ? { recovery: "down" as const } : {}),
    })
  ).rejects.toBeInstanceOf(NativeComposeOwnershipError);
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

test("active topology changes retain every old physical policy; verified stop permits replacement while recovery keeps known union", async () => {
  const old = { name: CUSTOM, driver: "bridge" as const, internal: true };
  const added = {
    name: `${PROJECT}_default`,
    driver: "bridge" as const,
    internal: false,
  };
  expect(
    mergeNativeComposeNetworkPolicies({
      proposed: [old, added],
      retained: [[old]],
    })
  ).toEqual([old, added]);
  for (const proposed of [[added], [{ ...old, internal: false }]]) {
    expect(() =>
      mergeNativeComposeNetworkPolicies({ proposed, retained: [[old]] })
    ).toThrow("Run hack down");
  }
  expect(
    mergeNativeComposeNetworkPolicies({ proposed: [added], retained: [] })
  ).toEqual([added]);
  expect(
    mergeNativeComposeNetworkPolicies({
      proposed: [added],
      retained: [[old]],
      retiring: true,
    })
  ).toEqual([added, old]);
  expect(() =>
    mergeNativeComposeNetworkPolicies({
      proposed: [{ ...old, internal: false }],
      retained: [[old]],
      retiring: true,
    })
  ).toThrow("Run hack down");
  expect(await Bun.file(join(root, "commands")).exists()).toBe(false);
});

/** Post-Compose retry: acquire a fresh complete strict proof, never admit an endpoint key. */
async function afterComposeOwnership() {
  let now = 0;
  let reads = 0;
  const value = await waitForNativeComposeNetworkMembers({
    read: () => {
      reads++;
      return assertNativeComposeOwned(placeholderOptions);
    },
    now: () => now,
    sleep: async () => {
      now += 1000;
    },
  }).catch((error: unknown) => error);
  return { value, reads };
}

test("after-Compose ownership re-reads three IDs plus one attaching endpoint before accepting", async () => {
  const fixture = restartingPlaceholder();
  fixture.mode = "restart-placeholder-transition";
  await prepare(fixture);
  const { value, reads } = await afterComposeOwnership();
  expect(reads).toBe(2);
  expect(value).toMatchObject({
    containers: expect.arrayContaining([
      expect.objectContaining({
        id: RETRY_ID,
        service: "retry",
        state: "running",
        generationId: GENERATION,
        name: `${PROJECT}-retry-1`,
        health: null,
        oneoff: false,
      }),
    ]),
  });
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

test("after-Compose ownership refuses an endpoint that stays unresolved at the bounded deadline", async () => {
  await prepare(restartingPlaceholder());
  const { value, reads } = await afterComposeOwnership();
  expect(value).toBeInstanceOf(NativeComposeOwnershipError);
  expect(nativeComposeTopologyPredicate(value)).toBe("network-member-id");
  expect(reads).toBe(3);
  expect(JSON.stringify(value)).not.toContain(PLACEHOLDER_KEY);
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

test("after-Compose ownership refuses an endpoint that resolves to a named foreign member", async () => {
  const fixture = restartingPlaceholder();
  fixture.mode = "placeholder-to-foreign";
  await prepare(fixture);
  const { value, reads } = await afterComposeOwnership();
  expect(value).toBeInstanceOf(NativeComposeOwnershipError);
  expect(nativeComposeOwnershipRefusal(value)).toBe("topology");
  expect(nativeComposeTopologyPredicate(value)).toBe(
    "member-container-endpoint"
  );
  expect(reads).toBe(2);
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

test("post-Compose retries never swallow probe failures or caller-forged topology errors", async () => {
  for (const error of [
    new NativeComposeOwnershipError("E_NATIVE_COMPOSE_PROBE"),
    {
      code: "E_NATIVE_COMPOSE_OWNERSHIP",
      topologyPredicate: "network-member-id",
    },
  ]) {
    let reads = 0;
    const value = await waitForNativeComposeNetworkMembers({
      read: async () => {
        reads++;
        throw error;
      },
    }).catch((caught: unknown) => caught);
    expect(value).toBe(error);
    expect(reads).toBe(1);
  }
});

for (const outcome of ["cancel", "foreign"] as const) {
  test(`two stalled four-target inspections still refuse on ${outcome}`, async () => {
    await prepareStalledProbe("inspect");
    const controller = new AbortController();
    const attempts: number[] = [];
    let observed = false;
    const result = await waitNativeComposeStartupOwned({
      ownership: { ...placeholderOptions, signal: controller.signal },
      restartingServices: ["retry"],
      deadline: Date.now() + 4000,
      settleNetworkMembers: true,
      ready: () => true,
      observed: () => {
        observed = true;
      },
      onReadRetry: (timeout) => {
        expect(timeout.read).toBe("container inspect");
        expect(timeout.target_count).toBe(4);
        attempts.push(timeout.attempt);
        if (timeout.attempt === 1 && outcome === "cancel") {
          controller.abort();
        }
      },
    }).catch((error: unknown) => error);
    expect(attempts).toEqual([0, 1]);
    expect(result).toMatchObject({
      code:
        outcome === "cancel"
          ? "E_NATIVE_COMPOSE_PROBE_CANCELLED"
          : "E_NATIVE_COMPOSE_OWNERSHIP",
    });
    expect(observed).toBe(false);
    if (outcome === "foreign") {
      expect(nativeComposeOwnershipRefusal(result)).toBe("resource-label");
    }
    const scans = outcome === "cancel" ? 2 : 3;
    expect(await readFile(join(root, "commands"), "utf8")).toBe(
      "container ls\ncontainer inspect\n".repeat(scans)
    );
    for (const attempt of attempts) {
      const pid = Number(
        await readFile(join(root, `stalled-${attempt}`), "utf8")
      );
      expect(pid).toBeGreaterThan(1);
      expect(() => process.kill(pid, 0)).toThrow();
    }
    expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
  });
}

test("post-Compose cancellation and an exhausted readiness deadline do not retry", async () => {
  await prepare(restartingPlaceholder());
  const refusal = await assertNativeComposeOwned(placeholderOptions).catch(
    (error: unknown) => error
  );
  expect(nativeComposeTopologyPredicate(refusal)).toBe("network-member-id");
  const controller = new AbortController();
  controller.abort();
  for (const bound of [{ signal: controller.signal }, { deadline: 0 }]) {
    let reads = 0;
    const value = await waitForNativeComposeNetworkMembers({
      read: async () => {
        reads++;
        throw refusal;
      },
      ...bound,
    }).catch((error: unknown) => error);
    expect(value).toBe(refusal);
    expect(reads).toBe(1);
  }
});

test("member settlement window starts at the refusal rather than the beginning of a slow observation", async () => {
  await prepare(restartingPlaceholder());
  const refusal = await assertNativeComposeOwned(placeholderOptions).catch(
    (error: unknown) => error
  );
  let now = 0;
  let reads = 0;
  const result = await waitForNativeComposeNetworkMembers({
    read: async () => {
      reads++;
      if (reads === 1) {
        now += 10_000;
        throw refusal;
      }
      return "owned";
    },
    now: () => now,
    sleep: async (ms) => {
      now += ms;
    },
  });
  expect(result).toBe("owned");
  expect(reads).toBe(2);
});

test("post-Compose readiness opts into re-acquisition without changing strict observations", async () => {
  const fixture = restartingPlaceholder();
  fixture.mode = "restart-placeholder-next-query";
  await prepare(fixture);
  const result = await waitNativeComposeStartupOwned({
    ownership: placeholderOptions,
    restartingServices: ["retry"],
    deadline: Date.now() + 10_000,
    settleNetworkMembers: true,
    ready: (state) =>
      state.containers.every((container) => container.state === "running"),
  });
  expect(result?.containers).toHaveLength(4);
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});

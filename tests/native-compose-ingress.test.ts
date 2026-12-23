import { afterEach, beforeEach, expect, test } from "bun:test";
import { chmod, mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  observeNativeComposeIngress,
  observeNativeComposeIngressBirths,
} from "../src/lib/native-compose-ingress.ts";
import { NativeComposeRoutingError } from "../src/lib/native-compose-routing.ts";
import { restoreEnv } from "./helpers/env.ts";

const ENGINE = "synthetic-engine";
const NETWORK = "a".repeat(64);
const PROXY = "b".repeat(64);
const CANARY = "synthetic-private-ingress-canary";
const PROXY_CREATED = "2026-01-01T01:02:03Z";
const NETWORK_CREATED = "2026-01-02T01:02:03Z";
const binding = {
  engineId: ENGINE,
  networkId: NETWORK,
  proxyId: PROXY,
  proxyIp: "172.29.0.2",
};
const births = {
  binding,
  proxyCreatedAt: PROXY_CREATED,
  networkCreatedAt: NETWORK_CREATED,
};
const proxyRow = {
  id: PROXY,
  project: "hack-dev-proxy",
  service: "caddy",
  running: true,
  network: NETWORK,
  ip: "172.29.0.2",
};
let root: string;
let path: string | undefined;

beforeEach(async () => {
  path = process.env.PATH;
  root = await mkdtemp(join(tmpdir(), "native-compose-ingress-"));
  process.env.PATH = root;
  await Bun.write(join(root, "fixture.json"), "{}");
  await Bun.write(
    join(root, "docker"),
    `#!${process.execPath}
import { appendFileSync, existsSync, readFileSync, writeFileSync } from "node:fs";
const root = ${JSON.stringify(root)};
const args = process.argv.slice(2);
appendFileSync(root + "/commands", JSON.stringify(args) + "\\n");
const f = JSON.parse(readFileSync(root + "/fixture.json", "utf8"));
const [kind, action] = args;
const format = args[args.indexOf("--format") + 1] ?? "";
if (!args.includes("--format") || !(kind === "info" || (kind === "network" && action === "inspect") || (kind === "container" && ["ls", "inspect"].includes(action)))) {
 writeFileSync(root + "/mutated", "unexpected command"); process.exit(99);
}
if (f.mode === "fail") { console.error(${JSON.stringify(CANARY)}); process.exit(23); }
if (f.mode === "malformed") { console.log(${JSON.stringify(CANARY)}); process.exit(0); }
if (f.mode === "overflow") { await Bun.write(Bun.stdout, "x".repeat(9 * 1024 * 1024)); process.exit(0); }
if (f.mode === "hang") { writeFileSync(root + "/started", String(process.pid)); await Bun.sleep(60_000); }
const counter = root + "/info-count";
const count = existsSync(counter) ? Number(readFileSync(counter, "utf8")) : 0;
// Each ingress read starts with its engine read; "second" overrides apply from the second read on.
const read = kind === "info" ? count + 1 : count;
const g = read >= 2 && f.second ? { ...f, ...f.second } : f;
// A creation time is returned only by a format that asks for it; false omits it.
const born = (value, fallback) => format.includes('"created":{{json .Created}}') && value !== false ? { created: value ?? fallback } : {};
if (kind === "info") {
 writeFileSync(counter, String(count + 1));
 console.log(JSON.stringify(g.engine ?? (f.mode === "replacement" && count > 0 ? "other-engine" : ${JSON.stringify(ENGINE)})));
} else if (kind === "network") {
 console.log(JSON.stringify({ ...(g.network ?? {id: ${JSON.stringify(NETWORK)}, name: "hack-dev"}), ...born(g.networkCreated, ${JSON.stringify(NETWORK_CREATED)}) }));
} else if (action === "ls") {
 for (const id of g.ids ?? [${JSON.stringify(PROXY)}]) console.log(JSON.stringify(id));
} else {
 console.log(JSON.stringify({ ...(g.proxy ?? ${JSON.stringify(proxyRow)}), ...born(g.proxyCreated, ${JSON.stringify(PROXY_CREATED)}) }));
}
`
  );
  await chmod(join(root, "docker"), 0o700);
});
afterEach(async () => {
  restoreEnv("PATH", path);
  await rm(root, { recursive: true, force: true });
});

async function prepare(value: unknown) {
  await rm(join(root, "info-count"), { force: true });
  await Bun.write(join(root, "fixture.json"), JSON.stringify(value));
}
async function refusal(signal?: AbortSignal) {
  try {
    await observeNativeComposeIngress({ signal });
    throw new Error("unexpected ingress acceptance");
  } catch (error: unknown) {
    expect(error).toBeInstanceOf(NativeComposeRoutingError);
    expect(String(error)).not.toContain(CANARY);
    expect(JSON.stringify(error)).not.toContain(CANARY);
  }
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
}

test("binds only a running global proxy on its exact engine and external network", async () => {
  const observed = await observeNativeComposeIngress();
  expect(observed).toEqual(binding);
  expect(Object.isFrozen(observed)).toBe(true);
  const commands: string[][] = (await readFile(join(root, "commands"), "utf8"))
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
  expect(commands).toHaveLength(8);
  for (const args of commands) {
    const format = args[args.indexOf("--format") + 1] ?? "";
    expect(format).not.toContain(".Config.Env");
    expect(format).not.toContain(".Config.Image");
    expect(format).not.toContain("{{json .}}");
    if (args[0] === "container" && args[1] === "inspect") {
      expect(args.at(-1)).toBe(PROXY);
    }
  }
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});
test("binding comparisons are field based and refuse changed identities", async () => {
  expect(
    await observeNativeComposeIngress({
      expected: {
        proxyIp: binding.proxyIp,
        proxyId: binding.proxyId,
        networkId: binding.networkId,
        engineId: binding.engineId,
      },
    })
  ).toEqual(binding);
  await expect(
    observeNativeComposeIngress({
      expected: { ...binding, proxyId: "c".repeat(64) },
    })
  ).rejects.toBeInstanceOf(NativeComposeRoutingError);
  await prepare({ mode: "replacement" });
  await refusal();
});
async function commandLog(): Promise<string[][]> {
  return (await readFile(join(root, "commands"), "utf8"))
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
}
async function resetCommandLog() {
  await rm(join(root, "commands"), { force: true });
}
const OTHER = "c".repeat(64);
/** One changed fact per case. Every case is a complete, valid ingress on its own. */
const changedIdentity = {
  engine: { engine: "other-engine" },
  network: {
    network: { id: OTHER, name: "hack-dev" },
    proxy: { ...proxyRow, network: OTHER },
  },
  proxy: { ids: [OTHER], proxy: { ...proxyRow, id: OTHER } },
  address: { proxy: { ...proxyRow, ip: "172.29.0.9" } },
};
const changedBirth = {
  "proxy birth": { proxyCreated: "2026-03-01T01:02:03Z" },
  "network birth": { networkCreated: "2026-03-02T01:02:03Z" },
};
test("an anchored observation reads each resource once", async () => {
  await resetCommandLog();
  expect(await observeNativeComposeIngress({ expected: binding })).toEqual(
    binding
  );
  // One engine, network, proxy selection and proxy read: half an unanchored observation.
  expect(await commandLog()).toHaveLength(4);
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});
for (const [field, changed] of Object.entries(changedIdentity)) {
  test(`an anchored observation refuses a changed ${field}`, async () => {
    await prepare(changed);
    expect(await observeNativeComposeIngress()).not.toEqual(binding);
    await prepare(changed);
    await expect(
      observeNativeComposeIngress({ expected: binding })
    ).rejects.toBeInstanceOf(NativeComposeRoutingError);
    // The same change between the two reads of an unanchored observation.
    await prepare({ second: changed });
    await refusal();
    expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
  });
}
test("the folded read returns each identity with its creation time from one inspect", async () => {
  await resetCommandLog();
  const observed = await observeNativeComposeIngressBirths();
  expect(observed).toEqual(births);
  expect(Object.isFrozen(observed)).toBe(true);
  expect(Object.isFrozen(observed.binding)).toBe(true);
  const folded = await commandLog();
  expect(folded).toHaveLength(8);
  await resetCommandLog();
  await prepare({});
  expect(await observeNativeComposeIngress()).toEqual(binding);
  const plain = await commandLog();
  // The same commands on the same objects. Each inspect format is the plain
  // one with the creation time added, so no separately read field is lost
  // and no second inspect by ID is needed for the birth.
  expect(folded.map((args) => args.slice(0, 2))).toEqual(
    plain.map((args) => args.slice(0, 2))
  );
  for (const [index, args] of folded.entries()) {
    const format = args[args.indexOf("--format") + 1] ?? "";
    const plainArgs = plain[index] ?? [];
    const plainFormat = plainArgs[plainArgs.indexOf("--format") + 1] ?? "";
    expect(args.at(-1)).toBe(plainArgs.at(-1) ?? "");
    if (args[1] === "inspect") {
      expect(format).toBe(
        `${plainFormat.slice(0, -1)},"created":{{json .Created}}}`
      );
    } else {
      expect(format).toBe(plainFormat);
    }
    expect(format).not.toContain(".Config.Env");
  }
  await resetCommandLog();
  await prepare({});
  expect(await observeNativeComposeIngressBirths({ expected: births })).toEqual(
    births
  );
  expect(await commandLog()).toHaveLength(4);
  expect(await Bun.file(join(root, "mutated")).exists()).toBe(false);
});
// Give each field its own fixture and deadline. Each case starts several
// Docker processes to compare an anchored read with two independent reads.
for (const [field, changed] of Object.entries({
  ...changedIdentity,
  ...changedBirth,
})) {
  test(`folded reads refuse a changed ${field} against the anchor and between reads`, async () => {
    // The changed ingress is valid by itself: only the comparison refuses it.
    await prepare(changed);
    expect(await observeNativeComposeIngressBirths()).not.toEqual(births);
    await prepare(changed);
    await expect(
      observeNativeComposeIngressBirths({ expected: births })
    ).rejects.toBeInstanceOf(NativeComposeRoutingError);
    await prepare({ second: changed });
    await expect(observeNativeComposeIngressBirths()).rejects.toBeInstanceOf(
      NativeComposeRoutingError
    );
  });
}

test("only the folded binding compares creation times", async () => {
  // A birth is not part of the plain binding, which still accepts it.
  for (const changed of Object.values(changedBirth)) {
    await prepare(changed);
    expect(await observeNativeComposeIngress({ expected: binding })).toEqual(
      binding
    );
  }
  await prepare({});
  expect(await observeNativeComposeIngressBirths({ expected: births })).toEqual(
    births
  );
});
for (const key of ["proxyCreated", "networkCreated"]) {
  test(`folded reads refuse missing or malformed ${key}`, async () => {
    for (const value of [false, "", "yesterday", "2026-13-45T99:99:99Z", 7]) {
      await prepare({ [key]: value });
      await expect(observeNativeComposeIngressBirths()).rejects.toBeInstanceOf(
        NativeComposeRoutingError
      );
      // The plain read never asks for it.
      await prepare({ [key]: value });
      expect(await observeNativeComposeIngress()).toEqual(binding);
    }
  });
}
test("missing, ambiguous, stopped, foreign and disconnected proxy selections refuse", async () => {
  for (const fixture of [
    { ids: [] },
    { ids: [PROXY, "c".repeat(64)] },
    { ids: ["short-id"] },
    { engine: "" },
    { network: { id: NETWORK, name: "other" } },
    {
      proxy: {
        id: PROXY,
        project: "other",
        service: "caddy",
        running: true,
        network: NETWORK,
        ip: "172.29.0.2",
      },
    },
    {
      proxy: {
        id: PROXY,
        project: "hack-dev-proxy",
        service: "caddy",
        running: false,
        network: NETWORK,
        ip: "172.29.0.2",
      },
    },
    {
      proxy: {
        id: PROXY,
        project: "hack-dev-proxy",
        service: "caddy",
        running: true,
        network: null,
        ip: null,
      },
    },
  ]) {
    await prepare(fixture);
    await refusal();
  }
});
test("malformed, failed and oversized engine output stays redacted", async () => {
  for (const mode of ["fail", "malformed", "overflow"]) {
    await prepare({ mode });
    await refusal();
  }
});
test("cancellation reaps the owned read-only probe", async () => {
  await prepare({ mode: "hang" });
  const controller = new AbortController();
  const task = refusal(controller.signal);
  const deadline = Date.now() + 5000;
  while (
    !(await Bun.file(join(root, "started")).exists()) &&
    Date.now() < deadline
  ) {
    await Bun.sleep(10);
  }
  expect(await Bun.file(join(root, "started")).exists()).toBe(true);
  const pid = Number(await readFile(join(root, "started"), "utf8"));
  controller.abort();
  await task;
  expect(() => process.kill(pid, 0)).toThrow();
});

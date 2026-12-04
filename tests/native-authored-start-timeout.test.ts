import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  assertCompiledNativeStartTimeout,
  assertNativeAuthoredStartTimeoutWithinCap,
  authoredNativeStartTimeoutSeconds,
  nativeAuthoredStartTimeoutLines,
  nativeStartTimeoutSecondsFromInput,
  readNativeStartTimeoutSeconds,
  resolveNativeAuthoredStartupTimeoutMs,
} from "../src/lib/native-authored-start-timeout.ts";

// HACK-2854 (B): native.startTimeoutSeconds is a native-format project's
// whole-start deadline on the native engine; the host variable wins, and the
// native engine caps it at 300 s.
const ENV = "HACK_COMPOSE_STARTUP_TIMEOUT_MS";

test("the project value is the start budget when the host variable is unset", () => {
  expect(
    resolveNativeAuthoredStartupTimeoutMs({ env: {}, projectSeconds: 120 })
  ).toBe(120_000);
  expect(
    resolveNativeAuthoredStartupTimeoutMs({ env: {}, projectSeconds: 300 })
  ).toBe(300_000);
  // An empty host variable is the host's, as everywhere else: E_USAGE.
  expect(() =>
    resolveNativeAuthoredStartupTimeoutMs({
      env: { [ENV]: "" },
      projectSeconds: 60,
    })
  ).toThrow("Compose startup timeout must be an integer");
});

test("HACK_COMPOSE_STARTUP_TIMEOUT_MS wins, even over a value above the cap", () => {
  for (const projectSeconds of [120, 450]) {
    expect(
      resolveNativeAuthoredStartupTimeoutMs({
        env: { [ENV]: "1500" },
        projectSeconds,
      })
    ).toBe(1500);
  }
});

test("without either, the existing default stays", () => {
  expect(
    resolveNativeAuthoredStartupTimeoutMs({
      env: {},
      projectSeconds: undefined,
    })
  ).toBe(90_000);
});

test("a value above 300 s refuses and names the cap", () => {
  expect(() =>
    resolveNativeAuthoredStartupTimeoutMs({ env: {}, projectSeconds: 301 })
  ).toThrow(
    "native.startTimeoutSeconds is 301 seconds; a native-format project on the native engine supports at most 300 seconds. Lower it, or set HACK_COMPOSE_STARTUP_TIMEOUT_MS for one invocation."
  );
  try {
    resolveNativeAuthoredStartupTimeoutMs({ env: {}, projectSeconds: 600 });
  } catch (error) {
    expect((error as { code?: string }).code).toBe("E_CONFIG_INVALID");
  }
});

test("only a whole number is read from the document", () => {
  expect(
    authoredNativeStartTimeoutSeconds({ native: { startTimeoutSeconds: 90 } })
  ).toBe(90);
  for (const document of [
    {},
    { native: {} },
    { native: { startTimeoutSeconds: 90.5 } },
    { native: { startTimeoutSeconds: "90" } },
    { native: null },
  ]) {
    expect(authoredNativeStartTimeoutSeconds(document)).toBeUndefined();
  }
});

test("validate lines: the override, the cap, and nothing otherwise", () => {
  const set = (seconds: number) => ({
    native: { startTimeoutSeconds: seconds },
  });
  expect(
    nativeAuthoredStartTimeoutLines({ document: set(120), env: {} })
  ).toEqual([]);
  expect(
    nativeAuthoredStartTimeoutLines({ document: {}, env: { [ENV]: "1" } })
  ).toEqual([]);
  expect(
    nativeAuthoredStartTimeoutLines({
      document: set(120),
      env: { [ENV]: "60000" },
    })
  ).toEqual([
    "native.startTimeoutSeconds is set, but HACK_COMPOSE_STARTUP_TIMEOUT_MS wins for this invocation.",
  ]);
  expect(
    nativeAuthoredStartTimeoutLines({ document: set(450), env: {} })
  ).toEqual([
    "native.startTimeoutSeconds is 450 seconds; a native-format project on the native engine supports at most 300 seconds. hack up refuses it.",
  ]);
});

const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function nativeProject(document: Record<string, unknown>) {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "hack-start-timeout-"))
  );
  roots.push(root);
  await mkdir(join(root, ".hack"), { mode: 0o755 });
  await writeFile(
    join(root, ".hack/hack.project.json"),
    JSON.stringify({
      schema_version: 1,
      name: "acme-web",
      services: { web: { image: `sha256:${"a".repeat(64)}` } },
      ...document,
    })
  );
  return root;
}

test("the value is read from the exact bytes, with no import-parser node limit", () => {
  // More nodes than the import parser accepts (20,000): still read, so a
  // document the compiler accepts never falls back to the default budget.
  const environment = Object.fromEntries(
    Array.from({ length: 10_001 }, (_, index) => [`K${index}`, "v"])
  );
  const bytes = new TextEncoder().encode(
    JSON.stringify({
      native: { startTimeoutSeconds: 240 },
      services: { web: { environment } },
    })
  );
  expect(nativeStartTimeoutSecondsFromInput(bytes)).toBe(240);
  expect(
    nativeStartTimeoutSecondsFromInput(new TextEncoder().encode("{"))
  ).toBeUndefined();
});

test("the compiled input must carry the value the budget was chosen from", () => {
  expect(() =>
    assertCompiledNativeStartTimeout({ expected: undefined, compiled: 450 })
  ).not.toThrow();
  expect(() =>
    assertCompiledNativeStartTimeout({ expected: null, compiled: undefined })
  ).not.toThrow();
  expect(() =>
    assertCompiledNativeStartTimeout({ expected: 60, compiled: 60 })
  ).not.toThrow();
  for (const [expected, compiled] of [
    [60, 300],
    [60, undefined],
    [null, 450],
  ] as const) {
    try {
      assertCompiledNativeStartTimeout({ expected, compiled });
      throw new Error("expected a refusal");
    } catch (error) {
      expect((error as { code?: string }).code).toBe("E_CONFIG_INPUT");
      expect((error as Error).message).toContain(
        "native.startTimeoutSeconds changed while this command read it; nothing was started."
      );
    }
  }
});

test("the detached launcher refuses over the cap before an owner starts", async () => {
  const over = await nativeProject({ native: { startTimeoutSeconds: 450 } });
  expect(await readNativeStartTimeoutSeconds(over)).toBe(450);
  await expect(
    assertNativeAuthoredStartTimeoutWithinCap({ projectRoot: over, env: {} })
  ).rejects.toThrow("supports at most 300 seconds");
  await expect(
    assertNativeAuthoredStartTimeoutWithinCap({
      projectRoot: over,
      env: { [ENV]: "1500" },
    })
  ).resolves.toBeUndefined();
  const within = await nativeProject({ native: { startTimeoutSeconds: 300 } });
  await expect(
    assertNativeAuthoredStartTimeoutWithinCap({ projectRoot: within, env: {} })
  ).resolves.toBeUndefined();
  // A legacy project, or none, is not this check's to refuse.
  const legacy = await realpath(
    await mkdtemp(join(tmpdir(), "hack-start-timeout-"))
  );
  roots.push(legacy);
  await mkdir(join(legacy, ".hack"));
  await writeFile(join(legacy, ".hack/docker-compose.yml"), "services: {}\n");
  await writeFile(
    join(legacy, ".hack/hack.config.json"),
    JSON.stringify({ name: "acme-web", native: { startTimeoutSeconds: 600 } })
  );
  expect(await readNativeStartTimeoutSeconds(legacy)).toBeUndefined();
  await expect(
    assertNativeAuthoredStartTimeoutWithinCap({ projectRoot: legacy, env: {} })
  ).resolves.toBeUndefined();
});

import { expect, test } from "bun:test";
import {
  authoredNativeStartTimeoutSeconds,
  nativeAuthoredStartTimeoutLines,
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
  expect(
    resolveNativeAuthoredStartupTimeoutMs({
      env: { [ENV]: "" },
      projectSeconds: 60,
    })
  ).toBe(60_000);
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

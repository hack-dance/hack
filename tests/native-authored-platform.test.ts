import { expect, test } from "bun:test";
import {
  type AuthoredForm,
  authoredFormRefusalCode,
  NATIVE_AUTHORED_UNSUPPORTED,
  refusedOnMacosAs,
  supportedOnMacos,
  unsupportedEverywhere,
} from "./helpers/native-authored-platform.ts";

/**
 * HACK-2950: the contract behind tests/helpers/native-authored-platform.ts.
 * Off macOS, authored dispatch refuses every native-engine form as
 * unsupported, so these cases evaluate the source's form checks
 * (`nativeAuthoredFormRefusal` in src/lib/native-authored-command.ts) for
 * macOS and Linux on any host. PR #1422 listed `restart --json` as unsupported
 * everywhere; that passed on Linux and failed only on a Mac.
 */

/** Forms macOS's form checks pass: the support matrix's supported rows. */
const SUPPORTED_ON_MACOS: readonly AuthoredForm[] = [
  { operation: "up" },
  { operation: "up", profiles: ["dev"], overlay: "staging" },
  { operation: "down" },
  // HACK-3003: a stop and a recovery print their result as one JSON value.
  { operation: "down", json: true },
  { operation: "down", recover: true, json: true },
  { operation: "restart" },
  // HACK-2927: a detached restart through the launcher.
  { operation: "restart", json: true },
  { operation: "restart", profiles: ["dev"], overlay: "staging" },
  { operation: "down", recover: true },
  { operation: "ps" },
  { operation: "ps", json: true },
  { operation: "logs", service: "web", follow: false, tail: 200 },
  { operation: "logs", service: "web", json: true, logFormat: "json" },
  { operation: "exec", service: "web", command: ["true"] },
  { operation: "exec", service: "web", command: ["true"], workdir: "/srv" },
  { operation: "run", service: "web", command: ["true"] },
];

test.each(
  SUPPORTED_ON_MACOS
)("macOS's form checks pass %j; off macOS the platform gate refuses it", (form) => {
  expect(authoredFormRefusalCode(form, "darwin")).toBeNull();
  expect(authoredFormRefusalCode(form, "linux")).toBe(
    NATIVE_AUTHORED_UNSUPPORTED
  );
  expect(supportedOnMacos(form, { darwin: "E_SENTINEL" })).toBe(
    process.platform === "darwin" ? "E_SENTINEL" : NATIVE_AUTHORED_UNSUPPORTED
  );
});

test.each(
  SUPPORTED_ON_MACOS
)("a row may not list %j as unsupported everywhere (the #1422 mislabel)", (form) => {
  expect(() => unsupportedEverywhere(form)).toThrow();
});

test.each([
  { operation: "up", detach: true },
  { operation: "restart", detach: true },
] as const)("macOS refuses detached %j with the foreground-only E_USAGE", (form) => {
  expect(refusedOnMacosAs(form, "E_USAGE")).toBe(
    process.platform === "darwin" ? "E_USAGE" : NATIVE_AUTHORED_UNSUPPORTED
  );
  expect(() => unsupportedEverywhere(form)).toThrow();
  expect(() => supportedOnMacos(form, { darwin: "E_USAGE" })).toThrow();
});

test.each([
  { operation: "down", json: true, profiles: ["jobs"] },
  { operation: "down", recover: true, json: true, overlay: "staging" },
  { operation: "restart", services: ["web"] },
  { operation: "restart", unsupportedOptions: true, json: true },
  { operation: "logs" },
  { operation: "ps", profiles: ["jobs"] },
  { operation: "exec", service: "web", command: ["true"], json: true },
] as const)("%j refuses as unsupported on macOS too", (form) => {
  expect(unsupportedEverywhere(form)).toBe(NATIVE_AUTHORED_UNSUPPORTED);
  expect(() => supportedOnMacos(form, { darwin: "E_SENTINEL" })).toThrow();
});

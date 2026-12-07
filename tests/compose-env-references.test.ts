/**
 * Small rules behind external secret references in Compose commands
 * (HACK-2882). The command behaviour is in compose-external-ref-cli.test.ts.
 * Every value here is synthetic.
 */
import { expect, test } from "bun:test";
import { emptyDeliveryNames } from "../src/lib/compose-env-references.ts";
import { composeModelUsesOmittedValues } from "../src/lib/compose-omission-probe.ts";
import {
  type ProjectSharedHelperConfig,
  sharedHelperConfigKeys,
  sharedHelperEnvNames,
} from "../src/lib/project-shared-helpers.ts";

test("every shared helper field has a decision: names a host variable, or does not", () => {
  // A helper field that names an environment variable is an input a
  // reference may not supply. When a field is added to the helper config,
  // decide here, and add it to sharedHelperEnvNames when the answer is yes.
  const namesVariable: Readonly<Record<string, boolean>> = {
    name: false,
    enabled: false,
    command: false,
    cwd: false,
    port: false,
    identityPath: false,
    upstream: false,
    upstreamEnv: true,
    env: true,
    readyTimeoutMs: false,
  };
  expect([...sharedHelperConfigKeys()].sort()).toEqual(
    Object.keys(namesVariable).sort()
  );

  const helper: ProjectSharedHelperConfig = {
    name: "proxy",
    enabled: true,
    command: ["true"],
    port: 45_999,
    identityPath: "/__hack/identity",
    upstreamEnv: "UPSTREAM_URL",
    env: ["PASSED_ON", "UPSTREAM_URL"],
    readyTimeoutMs: 1000,
  };
  expect([...sharedHelperEnvNames([helper])].sort()).toEqual([
    "PASSED_ON",
    "UPSTREAM_URL",
  ]);
  expect(sharedHelperEnvNames(undefined)).toEqual([]);
});

test("a command without values sets every delivery name it could read", () => {
  const names = emptyDeliveryNames({
    // This command's own rendering: one reference (empty), one value.
    rendered: {
      HACK_ENV_AAAAAAAAAAAA_TOKEN: "",
      HACK_ENV_BBBBBBBBBBBB_PORT: "1",
    },
    // The file an earlier `up` left names a delivery variable the current
    // layers no longer produce, and one this command already sets.
    storedOverrideText: [
      "services:",
      "  api:",
      "    environment:",
      "      TOKEN: ${HACK_ENV_CCCCCCCCCCCC_TOKEN}",
      "      PORT: ${HACK_ENV_BBBBBBBBBBBB_PORT}",
      "",
    ].join("\n"),
    env: { HACK_ENV_BBBBBBBBBBBB_PORT: "1" },
  });
  expect(names).toEqual({
    HACK_ENV_AAAAAAAAAAAA_TOKEN: "",
    HACK_ENV_CCCCCCCCCCCC_TOKEN: "",
  });
  expect(
    emptyDeliveryNames({
      rendered: undefined,
      storedOverrideText: null,
      env: {},
    })
  ).toEqual({});
});

test("the model probe reports any variable of a left-out family", async () => {
  const listing = (names: readonly string[]) => () =>
    Promise.resolve({
      exitCode: 0,
      stdout: JSON.stringify(
        Object.fromEntries(names.map((name) => [name, { Name: name }]))
      ),
      stderr: "",
    });
  const probe = (names: readonly string[]) =>
    composeModelUsesOmittedValues({
      // No such file: only Compose's own variable list is in play.
      composeFile: "/nonexistent-synthetic/docker-compose.yml",
      env: {},
      omitted: ["API_TOKEN"],
      omittedPrefix: "HACK_ENV_",
      executeDocker: listing(names) as never,
    });
  expect(await probe(["OTHER"])).toBe("clean");
  expect(await probe(["HACK_ENV_0123456789AB_API_TOKEN"])).toBe("uses");
  expect(await probe(["API_TOKEN"])).toBe("uses");
});

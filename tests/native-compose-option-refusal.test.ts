import { expect, test } from "bun:test";
import {
  composeUpUsageRefusal,
  composeUpWaitRefusal,
  DOWN_RECOVER_REMOVE_DATA_REFUSAL,
  givenOptionNames,
  nativeComposeOptionRefusal,
  UP_WAIT_ON_COMPOSE_REFUSAL,
} from "../src/lib/native-compose-option-refusal.ts";

const INTERNAL_WORDS = /native Compose slice|retained generation|ownership/i;

test("accepts plain and detached up, and the saved commands without options", () => {
  for (const input of [
    { operation: "up" },
    { operation: "up", overlay: "staging", profiles: ["tools"] },
    { operation: "restart", overlay: null },
    { operation: "run", profiles: ["tools"] },
    { operation: "down", recover: true },
    { operation: "ps" },
    { operation: "logs", logFormat: "plain" },
    { operation: "logs", logFormat: "json" },
    { operation: "exec", refusedOptions: [], unsupportedOptions: false },
  ] as const) {
    expect(nativeComposeOptionRefusal(input)).toBeNull();
  }
});

test("names one refused flag and the command it was given to", () => {
  const line = nativeComposeOptionRefusal({
    operation: "down",
    unsupportedOptions: true,
    refusedOptions: ["--remove-data"],
  });
  expect(line).toBe(
    "hack down: --remove-data is not supported for a native-format project on the Compose backend yet."
  );
});

test("names every refused flag once", () => {
  const line = nativeComposeOptionRefusal({
    operation: "down",
    refusedOptions: ["--timeout", "--yes", "--prune-caches", "--yes"],
  });
  expect(line).toBe(
    "hack down: --timeout, --yes and --prune-caches are not supported for a native-format project on the Compose backend yet."
  );
});

test("down --remove-data takes --remove-data and --yes and still refuses the rest (HACK-3019)", () => {
  expect(
    nativeComposeOptionRefusal({
      operation: "down",
      removeData: true,
      unsupportedOptions: true,
      refusedOptions: ["--remove-data", "--yes"],
    })
  ).toBeNull();
  expect(
    nativeComposeOptionRefusal({
      operation: "down",
      removeData: true,
      unsupportedOptions: true,
      refusedOptions: ["--remove-data", "--timeout", "--yes"],
    })
  ).toBe(
    "hack down: --timeout is not supported for a native-format project on the Compose backend yet."
  );
  expect(
    nativeComposeOptionRefusal({
      operation: "down",
      removeData: true,
      recover: true,
      refusedOptions: ["--remove-data"],
    })
  ).toBe(DOWN_RECOVER_REMOVE_DATA_REFUSAL);
  expect(DOWN_RECOVER_REMOVE_DATA_REFUSAL).not.toMatch(INTERNAL_WORDS);
  // --yes alone confirms nothing, and other commands never take the flags.
  expect(
    nativeComposeOptionRefusal({
      operation: "down",
      unsupportedOptions: true,
      refusedOptions: ["--yes"],
    })
  ).toBe(
    "hack down: --yes is not supported for a native-format project on the Compose backend yet."
  );
  expect(
    nativeComposeOptionRefusal({
      operation: "up",
      removeData: true,
      unsupportedOptions: true,
      refusedOptions: ["--remove-data"],
    })
  ).toBe(
    "hack up: --remove-data is not supported for a native-format project on the Compose backend yet."
  );
});

test("a caller that cannot name its flag still gets a plain line", () => {
  expect(
    nativeComposeOptionRefusal({ operation: "exec", unsupportedOptions: true })
  ).toBe(
    "hack exec: an option given here is not supported for a native-format project on the Compose backend yet."
  );
});

test("a service argument names the whole-project command", () => {
  expect(
    nativeComposeOptionRefusal({ operation: "up", services: ["web"] })
  ).toBe(
    "hack up <service> acts on one service, which a native-format project does not support yet. Run hack up for the whole project."
  );
});

test("--pretty logs name the flag and the two forms that work", () => {
  expect(
    nativeComposeOptionRefusal({ operation: "logs", logFormat: "pretty" })
  ).toBe(
    "hack logs: --pretty is not supported for a native-format project on the Compose backend yet. Run hack logs for plain lines or hack logs --json for records."
  );
});

test("env and profile on a saved command name the given flags only", () => {
  expect(nativeComposeOptionRefusal({ operation: "ps", overlay: null })).toBe(
    "hack ps: --env is set when the project starts. Run hack up or hack restart with it; hack ps uses the selection the project started with."
  );
  expect(
    nativeComposeOptionRefusal({
      operation: "down",
      overlay: "staging",
      profiles: ["tools"],
    })
  ).toBe(
    "hack down: --env and --profile are set when the project starts. Run hack up or hack restart with them; hack down uses the selection the project started with."
  );
  expect(
    nativeComposeOptionRefusal({ operation: "logs", profiles: [] })
  ).toBeNull();
});

test("recover outside down names the flag", () => {
  expect(nativeComposeOptionRefusal({ operation: "up", recover: true })).toBe(
    "hack up: --recover is only supported by hack down for a native-format project."
  );
});

test("no refusal uses internal words", () => {
  const lines = [
    nativeComposeOptionRefusal({ operation: "up", unsupportedOptions: true }),
    nativeComposeOptionRefusal({ operation: "up", services: ["web"] }),
    nativeComposeOptionRefusal({ operation: "logs", logFormat: "pretty" }),
    nativeComposeOptionRefusal({ operation: "exec", overlay: "x" }),
    nativeComposeOptionRefusal({ operation: "ps", recover: true }),
  ];
  for (const line of lines) {
    expect(line).not.toBeNull();
    expect(line).not.toMatch(INTERNAL_WORDS);
  }
});

test("givenOptionNames keeps the flags with a truthy value, in order", () => {
  expect(
    givenOptionNames({
      "--target": undefined,
      "--timeout": true,
      "--yes": false,
      "--progress": "plain",
      "--query": "",
    })
  ).toEqual(["--timeout", "--progress"]);
});

test("up --wait on Compose is refused unless the start is detached", () => {
  expect(UP_WAIT_ON_COMPOSE_REFUSAL).toBe(
    "On the Compose backend, --wait needs -d (or --json): docker compose up --wait runs detached."
  );
  expect(composeUpWaitRefusal({ wait: true })).toBe(UP_WAIT_ON_COMPOSE_REFUSAL);
  expect(composeUpWaitRefusal({ wait: true, detach: false, json: false })).toBe(
    UP_WAIT_ON_COMPOSE_REFUSAL
  );
  for (const flags of [
    {},
    { wait: false },
    { detach: true },
    { wait: true, detach: true },
    { wait: true, json: true },
    { wait: true, detach: true, json: true },
  ]) {
    expect(composeUpWaitRefusal(flags)).toBeUndefined();
  }
  expect(composeUpUsageRefusal({ wait: true })).toEqual({
    composeUsageRefusal: UP_WAIT_ON_COMPOSE_REFUSAL,
  });
  expect(composeUpUsageRefusal({ wait: true, json: true })).toEqual({});
});

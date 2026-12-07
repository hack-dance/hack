import { afterEach, beforeEach, expect, test } from "bun:test";
import { createServer } from "node:net";
import { NativeAuthoredProjectStartError } from "../src/backends/native-authored-project-start.ts";
import { checkNativeHttpsPort } from "../src/backends/native-https-port.ts";
import { NativeHttpsStartupError } from "../src/backends/native-https-startup-failure.ts";
import { nativeHttpsVerificationError } from "../src/backends/native-project-https.ts";
import { NativePartialShutdownError } from "../src/backends/native-project-interrupted-cleanup.ts";
import {
  NATIVE_RUN_SELECTION_REFUSAL,
  requireNativeRunSelection,
} from "../src/backends/native-project-one-off.ts";
import { NativeRuntimeRequestError } from "../src/backends/native-runtime-client.ts";
import { CliUsageError } from "../src/cli/command.ts";
import { handleRunCliError, usagePathFromArgv } from "../src/cli/run.ts";
import { CLI_SPEC } from "../src/cli/spec.ts";
import { ClosedCliError, HackCliError } from "../src/lib/cli-result.ts";
import { MissingProjectContextError } from "../src/lib/missing-project-error.ts";
import { nativeAuthoredStartRefusal } from "../src/lib/native-authored-command.ts";
import { refuseUnsupportedNativeUpOptions } from "../src/lib/native-up-refusals.ts";
import { ProjectEnvValueDecryptError } from "../src/lib/project-env-decrypt-error.ts";
import { setLoggerBackendOverride } from "../src/ui/logger.ts";
import { restoreEnv } from "./helpers/env.ts";

/**
 * The top-level handler prints a known error's closed message only; its stack
 * is shown with HACK_DEBUG=1. Unexpected exceptions keep their stack.
 */

const STACK_FRAME = /^\s+at /m;
let output = "";
let stderrOutput = "";
let restoreWrites: () => void = () => undefined;
const savedDebug = process.env.HACK_DEBUG;

function chunkText(chunk: string | Uint8Array): string {
  return typeof chunk === "string" ? chunk : new TextDecoder().decode(chunk);
}

beforeEach(() => {
  output = "";
  stderrOutput = "";
  Reflect.deleteProperty(process.env, "HACK_DEBUG");
  setLoggerBackendOverride({ backend: "console" });
  const stdout = process.stdout.write.bind(process.stdout);
  const stderr = process.stderr.write.bind(process.stderr);
  const captureStdout = (chunk: string | Uint8Array): boolean => {
    output += chunkText(chunk);
    return true;
  };
  const captureStderr = (chunk: string | Uint8Array): boolean => {
    const text = chunkText(chunk);
    output += text;
    stderrOutput += text;
    return true;
  };
  process.stdout.write = captureStdout as typeof process.stdout.write;
  process.stderr.write = captureStderr as typeof process.stderr.write;
  restoreWrites = () => {
    process.stdout.write = stdout;
    process.stderr.write = stderr;
  };
});

afterEach(() => {
  restoreWrites();
  setLoggerBackendOverride({ backend: null });
  restoreEnv("HACK_DEBUG", savedDebug);
});

function nativeRefusal(): NativeRuntimeRequestError {
  return new NativeRuntimeRequestError({
    message:
      "Native runtime request failed (graph_journal_incomplete); inspect owned state before retrying.",
    nativeCode: "graph_journal_incomplete",
  });
}

test("a closed native refusal prints its message once and no stack", async () => {
  const error = nativeRefusal();
  expect(error).toBeInstanceOf(ClosedCliError);
  expect(await handleRunCliError({ error, jsonRequested: false })).toBe(1);
  expect(output).toBe(`ERROR: ${error.message}\n`);
  expect(output).not.toMatch(STACK_FRAME);
});

test("HACK_DEBUG=1 adds the stack to closed and coded errors", async () => {
  process.env.HACK_DEBUG = "1";
  expect(
    await handleRunCliError({ error: nativeRefusal(), jsonRequested: false })
  ).toBe(1);
  expect(output).toMatch(STACK_FRAME);
  output = "";
  const coded = new HackCliError({
    code: "E_LIFECYCLE_FAILED",
    message: "Closed lifecycle refusal.",
  });
  expect(await handleRunCliError({ error: coded, jsonRequested: false })).toBe(
    1
  );
  expect(output).toContain(
    "ERROR: E_LIFECYCLE_FAILED: Closed lifecycle refusal."
  );
  expect(output).toMatch(STACK_FRAME);
});

test("a coded error prints no stack without HACK_DEBUG", async () => {
  const coded = new HackCliError({
    code: "E_LIFECYCLE_FAILED",
    message: "Closed lifecycle refusal.",
  });
  expect(await handleRunCliError({ error: coded, jsonRequested: false })).toBe(
    1
  );
  expect(output).toBe("ERROR: E_LIFECYCLE_FAILED: Closed lifecycle refusal.\n");
});

/**
 * HACK-2978: the start refusal of a foreground native `up`, as the command
 * line throws it. A real run printed this error a second time with its stack;
 * that run had `HACK_DEBUG=1` in its environment.
 */
function startRefusal(): HackCliError {
  return nativeAuthoredStartRefusal(
    new NativeAuthoredProjectStartError({
      outcome: "removed",
      canceled: false,
      stage: "runtime",
    })
  );
}

/**
 * HACK-2978: the three known error families and the handler paths that render
 * them differently. None reaches the unconditional stack printer at the end
 * of the handler: only a thrown value outside these families does.
 */
const KNOWN_ERRORS: readonly (readonly [
  name: string,
  error: () => Error,
  handlerPath: readonly string[] | undefined,
  debugStack: boolean,
])[] = [
  [
    "a usage error found while parsing",
    () => new CliUsageError("Unknown option."),
    undefined,
    false,
  ],
  [
    "a usage error from a handler",
    () => new CliUsageError("Refused by the handler."),
    ["down"],
    false,
  ],
  [
    "a coded error",
    () => new HackCliError({ code: "E_LIFECYCLE_FAILED", message: "Closed." }),
    ["down"],
    true,
  ],
  [
    "a coded error subclass on up",
    () => new MissingProjectContextError(),
    ["up"],
    true,
  ],
  ["the coded start refusal on up", startRefusal, ["up"], true],
  ["the coded start refusal on restart", startRefusal, ["restart"], true],
  [
    "a coded error from exec",
    () => new HackCliError({ code: "E_LIFECYCLE_FAILED", message: "Closed." }),
    ["exec"],
    true,
  ],
  [
    "a closed error",
    () => new ClosedCliError("A closed refusal."),
    ["down"],
    true,
  ],
  [
    "a closed error subclass",
    () => new ProjectEnvValueDecryptError(),
    ["env", "list"],
    true,
  ],
  [
    "a closed error from run",
    () => new ClosedCliError("A closed refusal."),
    ["run"],
    true,
  ],
];

test.each(
  KNOWN_ERRORS
)("HACK-2978: %s prints no stack frame by default", async (_name, error, handlerPath, debugStack) => {
  const thrown = error();
  expect(thrown.stack).toMatch(STACK_FRAME);
  expect(
    await handleRunCliError({
      error: thrown,
      jsonRequested: false,
      handlerPath,
    })
  ).toBe(1);
  expect(output).toContain(thrown.message.split("\n")[0] ?? "");
  expect(output).not.toMatch(STACK_FRAME);
  expect(output).not.toContain("HackCliError");
  // The stack is a debugging aid: only HACK_DEBUG=1 shows it, and never for
  // a usage error.
  output = "";
  process.env.HACK_DEBUG = "1";
  expect(
    await handleRunCliError({
      error: error(),
      jsonRequested: false,
      handlerPath,
    })
  ).toBe(1);
  expect(STACK_FRAME.test(output)).toBe(debugStack);
});

test("HACK-2978: the foreground start refusal prints its coded line once", async () => {
  const error = startRefusal();
  expect(error.detail).toBeDefined();
  expect(
    await handleRunCliError({
      error,
      jsonRequested: false,
      handlerPath: ["up"],
    })
  ).toBe(1);
  expect(output).toBe(`ERROR: E_STARTUP_INCOMPLETE: ${error.message}\n`);
});

/**
 * HACK-3054: with HACK_DEBUG=1 a known error's message is printed once. The
 * stack follows as its frames only; before, the whole stack was printed, and
 * it starts with the message again (`HackCliError: ...`).
 */
test("HACK-3054: HACK_DEBUG=1 adds the frames without printing the message again", async () => {
  process.env.HACK_DEBUG = "1";
  const error = startRefusal();
  const [first] = error.message.split("\n");
  expect(
    await handleRunCliError({
      error,
      jsonRequested: false,
      handlerPath: ["up"],
    })
  ).toBe(1);
  expect(output.split(first ?? "").length - 1).toBe(1);
  expect(output).not.toContain("HackCliError:");
  expect(output).toContain("HackCliError stack (HACK_DEBUG=1):");
  expect(output).toMatch(STACK_FRAME);
  // A stack without frames adds nothing.
  output = "";
  const bare = new HackCliError({
    code: "E_LIFECYCLE_FAILED",
    message: "Closed.",
  });
  bare.stack = "HackCliError: Closed.";
  expect(await handleRunCliError({ error: bare, jsonRequested: false })).toBe(
    1
  );
  expect(output).toBe("ERROR: E_LIFECYCLE_FAILED: Closed.\n");
});

test("an unexpected exception keeps its stack", async () => {
  const error = new TypeError("unexpected internal failure");
  expect(await handleRunCliError({ error, jsonRequested: false })).toBe(1);
  expect(output).toContain("unexpected internal failure");
  expect(output).toMatch(STACK_FRAME);
});

test("a coded native refusal also names its closed boundary without --json", async () => {
  const coded = new HackCliError({
    code: "E_COMPOSE_FAILED",
    message: "Native Compose operation failed. Values omitted.",
    detail: {
      native_compose_effect_refusal: {
        stage: "storage-helper-start",
        reason: "probe-timeout",
      },
    },
  });
  expect(await handleRunCliError({ error: coded, jsonRequested: false })).toBe(
    1
  );
  expect(output).toBe(
    "ERROR: E_COMPOSE_FAILED: Native Compose operation failed. Values omitted.\nERROR: Refusal boundary: storage-helper-start (probe-timeout); values omitted.\n"
  );
});

test("unknown or accessor-backed boundary detail prints nothing extra", async () => {
  const canary = "private-boundary-canary";
  for (const detail of [
    {
      native_compose_effect_refusal: { stage: canary, reason: "probe-timeout" },
    },
    {
      native_compose_effect_refusal: {
        stage: "storage-target",
        reason: canary,
      },
    },
    { native_compose_effect_refusal: "storage-target" },
    {
      native_compose_effect_refusal: {
        get stage() {
          return "storage-target";
        },
        reason: "unclassified",
      },
    },
    { other: { stage: "storage-target", reason: "unclassified" } },
    canary,
  ]) {
    output = "";
    const coded = new HackCliError({
      code: "E_COMPOSE_FAILED",
      message: "Closed refusal.",
      detail,
    });
    expect(
      await handleRunCliError({ error: coded, jsonRequested: false })
    ).toBe(1);
    expect(output).toBe("ERROR: E_COMPOSE_FAILED: Closed refusal.\n");
  }
});

test("--json keeps one envelope for a closed refusal", async () => {
  const error = nativeRefusal();
  expect(await handleRunCliError({ error, jsonRequested: true })).toBe(1);
  expect(JSON.parse(output)).toEqual({
    ok: false,
    error: { code: "E_UNEXPECTED", message: error.message },
  });
});

test("a handler's usage refusal prints its message and one hint line, not the help", async () => {
  // The `run` handler's own refusal of a missing service positional.
  const error = new CliUsageError("Missing required argument: service");
  expect(
    await handleRunCliError({
      error,
      jsonRequested: false,
      handlerPath: ["run"],
    })
  ).toBe(1);
  expect(output).toBe(
    `ERROR: ${error.message}\nSee \`hack run --help\` for usage.\n`
  );
  expect(stderrOutput).toBe(output);
});

test("restart renders an explicit start blocker but not the code-based up guidance (HACK-2541)", async () => {
  const blocked = new HackCliError({
    code: "E_STARTUP_INCOMPLETE",
    message: "Closed startup refusal.",
    startBlocker: {
      thing: "project",
      problem: "startup incomplete · pending start retained",
      needs: "this start needs the pending start stopped first",
      command: "hack down --recover",
    },
  });
  expect(
    await handleRunCliError({
      error: blocked,
      jsonRequested: false,
      handlerPath: ["restart"],
    })
  ).toBe(1);
  expect(stderrOutput).toBe(
    "! project  startup incomplete · pending start retained\n  this start needs the pending start stopped first. run:\n  hack down --recover\n"
  );
  output = "";
  stderrOutput = "";
  // E_LIFECYCLE_FAILED has up guidance that prints `hack up`; restart keeps
  // the closed sentence instead.
  const coded = new HackCliError({
    code: "E_LIFECYCLE_FAILED",
    message: "Closed lifecycle refusal.",
  });
  expect(
    await handleRunCliError({
      error: coded,
      jsonRequested: false,
      handlerPath: ["restart"],
    })
  ).toBe(1);
  expect(output).toBe("ERROR: E_LIFECYCLE_FAILED: Closed lifecycle refusal.\n");
});

test("a handler's usage refusal stays on stderr when the logger backend is clack", async () => {
  // Hosted CI has no gum, so the default backend is clack, which writes to
  // stdout. Usage refusals must still put their specific message on stderr
  // (HACK-2332).
  setLoggerBackendOverride({ backend: "clack" });
  const error = new CliUsageError("--plaintext-values requires --json");
  expect(
    await handleRunCliError({
      error,
      jsonRequested: false,
      handlerPath: ["env", "list"],
    })
  ).toBe(1);
  expect(stderrOutput).toBe(
    `ERROR: ${error.message}\nSee \`hack env list --help\` for usage.\n`
  );
});

test("the native run selection refusal prints one coded closed line and no hint", async () => {
  // The current refusal (#368) replaced the removed "restart with the
  // requested selections first" usage error; it is a coded E_USAGE error.
  const error = thrownBy(() =>
    requireNativeRunSelection({
      run: {
        run: "a".repeat(32),
        owner: "b".repeat(32),
        namespace: "c".repeat(64),
        planId: "d".repeat(64),
        profiles: ["toolchain"],
        effectiveEnvName: null,
        aws: null,
      },
      selection: { profiles: ["web"] },
    })
  );
  expect(error).toBeInstanceOf(HackCliError);
  expect(
    await handleRunCliError({
      error,
      jsonRequested: false,
      handlerPath: ["run"],
    })
  ).toBe(1);
  expect(output).toBe(`ERROR: E_USAGE: ${NATIVE_RUN_SELECTION_REFUSAL}\n`);
});

test("a usage error found while parsing still prints the help", async () => {
  const error = new CliUsageError("Unknown option(s): --bogus");
  expect(await handleRunCliError({ error, jsonRequested: false })).toBe(1);
  expect(output).toStartWith(`ERROR: ${error.message}\n`);
  expect(output).toContain("hack <command> [options]");
});

test("a parse error under a named command prints that command's help, not the root help (HACK-2938)", async () => {
  const error = new CliUsageError("Unknown option(s): --bogus");
  expect(
    await handleRunCliError({
      error,
      jsonRequested: false,
      usagePath: ["host", "exec"],
    })
  ).toBe(1);
  expect(output).toStartWith(`ERROR: ${error.message}\n`);
  expect(output).toContain("hack host exec [command...]");
  expect(output).not.toContain("Core promises");
});

test("the usage path comes from the command words in argv", () => {
  expect(
    usagePathFromArgv(CLI_SPEC, ["host", "exec", "--bogus", "--", "env"])
  ).toEqual(["host", "exec"]);
  expect(
    usagePathFromArgv(CLI_SPEC, ["--no-interactive", "env", "exec", "-x"])
  ).toEqual(["env", "exec"]);
  expect(usagePathFromArgv(CLI_SPEC, ["--bogus"])).toEqual([]);
  // Option values are never read as command words (review finding).
  expect(
    usagePathFromArgv(CLI_SPEC, ["host", "--scope", "shell", "exec", "--bogus"])
  ).toEqual(["host", "exec"]);
  expect(
    usagePathFromArgv(CLI_SPEC, ["--path", "/tmp/example", "logs", "--bogus"])
  ).toEqual(["logs"]);
  expect(usagePathFromArgv(CLI_SPEC, ["nosuchcommand", "--x"])).toEqual([]);
});

test("a handler's usage refusal under --json stays one E_USAGE envelope", async () => {
  const error = new CliUsageError(
    "Native exec does not support --env or --profile changes; it uses the running service environment."
  );
  expect(
    await handleRunCliError({
      error,
      jsonRequested: true,
      handlerPath: ["exec"],
    })
  ).toBe(1);
  expect(JSON.parse(output)).toEqual({
    ok: false,
    error: { code: "E_USAGE", message: error.message },
  });
});

function thrownBy(action: () => void): unknown {
  try {
    action();
  } catch (error: unknown) {
    return error;
  }
  return undefined;
}

test.each([
  {
    refusal: () =>
      refuseUnsupportedNativeUpOptions({ restart: false, detach: true }),
    text: "E_USAGE: Native `hack up` runs in the foreground only, so --detach is not supported. Run `hack up` without --detach in its own terminal and keep it open;",
  },
  {
    refusal: () =>
      refuseUnsupportedNativeUpOptions({ restart: true, json: true }),
    text: "E_USAGE: Native `hack restart` does not support --json",
  },
  {
    refusal: () =>
      refuseUnsupportedNativeUpOptions({ restart: false, target: "remote" }),
    text: "E_USAGE: Native `hack up` does not support --target;",
  },
  {
    refusal: () =>
      refuseUnsupportedNativeUpOptions({ restart: true, services: ["web"] }),
    text: "E_USAGE: Native `hack restart` starts the whole project; service selection is not supported.",
  },
])("native up option refusal prints one closed line: $text", async ({
  refusal,
  text,
}) => {
  const error = thrownBy(refusal);
  expect(error).toBeInstanceOf(HackCliError);
  expect(await handleRunCliError({ error, jsonRequested: false })).toBe(1);
  expect(output).toStartWith(`ERROR: ${text}`);
  expect(output.trimEnd().split("\n")).toHaveLength(1);
  expect(output).not.toMatch(STACK_FRAME);
});

test("supported native up options are not refused", () => {
  expect(
    thrownBy(() =>
      refuseUnsupportedNativeUpOptions({
        restart: false,
        detach: false,
        json: false,
        services: ["web"],
      })
    )
  ).toBeUndefined();
});

test.each([
  () => new NativePartialShutdownError(),
  () => new NativeHttpsStartupError("frontend-start"),
])("native refusal class %# prints its closed message without a stack", async (make) => {
  const error = make();
  expect(error).toBeInstanceOf(ClosedCliError);
  expect(await handleRunCliError({ error, jsonRequested: false })).toBe(1);
  expect(output).toBe(`ERROR: ${error.message}\n`);
});

/**
 * HTTPS verification and port refusals are raised inside the foreground
 * owner's readiness step, which a CLI spawn reaches only with a live serve
 * owner. Their real errors still render as one closed line here.
 */
test("a native HTTPS verification failure prints one closed line", async () => {
  const error = nativeHttpsVerificationError({ code: "ECONNREFUSED" });
  expect(error).toBeInstanceOf(ClosedCliError);
  expect(await handleRunCliError({ error, jsonRequested: false })).toBe(1);
  expect(output).toBe(
    "ERROR: Native HTTPS verification failed (ECONNREFUSED); peer values omitted.\n"
  );
});

test("an occupied native HTTPS port prints one coded line without the port", async () => {
  const server = createServer();
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  try {
    const address = server.address();
    if (!address || typeof address === "string") {
      throw new Error("Fixture has no TCP address");
    }
    const error = await checkNativeHttpsPort(address.port).catch(
      (caught: unknown) => caught
    );
    expect(error).toBeInstanceOf(HackCliError);
    expect(await handleRunCliError({ error, jsonRequested: false })).toBe(1);
    expect(output).toBe(
      "ERROR: E_CONFIG_INVALID: The selected native HTTPS port is already in use; the existing listener was left untouched. Select a free port.\n"
    );
  } finally {
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});

test("follow JSON pre-session failures reserve stdout for stream events", async () => {
  let stdout = "";
  const original = process.stdout.write;
  process.stdout.write = ((chunk: string | Uint8Array) => {
    stdout += String(chunk);
    return true;
  }) as typeof process.stdout.write;
  try {
    for (const error of [new CliUsageError("Invalid tail"), nativeRefusal()]) {
      output = "";
      expect(
        await handleRunCliError({
          error,
          jsonRequested: true,
          logFollowJson: true,
        })
      ).toBe(1);
      expect(stdout).toBe("");
      expect(output.trim().split("\n")).toHaveLength(1);
      expect(JSON.parse(output).ok).toBe(false);
    }
  } finally {
    process.stdout.write = original;
  }
});

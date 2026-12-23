#!/usr/bin/env bun

import { isRecord } from "../src/lib/guards.ts";

export type SmokeVariant = "runtime" | "slim";

export type DoctorCheckEntry = {
  readonly id: string;
  readonly status: "ok" | "warn" | "error";
  readonly detail: string;
};

export type DoctorJsonEnvelope = {
  readonly ok: true;
  readonly data: {
    readonly engine: string;
    readonly schema: number;
    readonly checks: readonly DoctorCheckEntry[];
    readonly summary: readonly string[];
    readonly counts: {
      readonly ok: number;
      readonly warn: number;
      readonly error: number;
    };
  };
};

type SmokeArgs = {
  readonly image: string;
  readonly variant: SmokeVariant;
  readonly platform: string | null;
  readonly expectedVersion: string | null;
};

const VERSION_LINE_PATTERN =
  /^hack v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)(?:-[0-9A-Za-z.-]+)?$/;

/**
 * Parse and strictly validate the JSON envelope returned by `hack doctor --json`.
 * Also checks that the process exit code agrees with `data.counts.error`.
 */
function isNonNegativeInt(value: unknown): value is number {
  return typeof value === "number" && Number.isInteger(value) && value >= 0;
}

function parseDoctorCounts(raw: unknown): {
  readonly ok: number;
  readonly warn: number;
  readonly error: number;
} {
  if (!isRecord(raw)) {
    throw new Error("hack doctor --json missing data.counts.");
  }
  const { ok, warn, error } = raw;
  if (
    !(isNonNegativeInt(ok) && isNonNegativeInt(warn) && isNonNegativeInt(error))
  ) {
    throw new Error("hack doctor --json counts must be non-negative integers.");
  }
  return { ok, warn, error };
}

function parseDoctorChecks(rawChecks: readonly unknown[]): {
  readonly checks: readonly DoctorCheckEntry[];
  readonly counted: {
    readonly ok: number;
    readonly warn: number;
    readonly error: number;
  };
} {
  const checks: DoctorCheckEntry[] = [];
  const counted = { ok: 0, warn: 0, error: 0 };
  for (const entry of rawChecks) {
    if (
      !isRecord(entry) ||
      typeof entry.id !== "string" ||
      typeof entry.detail !== "string" ||
      (entry.status !== "ok" &&
        entry.status !== "warn" &&
        entry.status !== "error")
    ) {
      throw new Error("hack doctor --json check entry has invalid shape.");
    }
    counted[entry.status] += 1;
    checks.push({ id: entry.id, status: entry.status, detail: entry.detail });
  }
  return { checks, counted };
}

function assertRuntimeDoctorChecks(checks: readonly DoctorCheckEntry[]): void {
  for (const id of ["docker", "docker compose"] as const) {
    const check = checks.find((entry) => entry.id === id);
    if (check?.status !== "ok") {
      throw new Error(
        `runtime image doctor check "${id}" must be ok (got ${JSON.stringify(check ?? null)}).`
      );
    }
  }
}

export function validateDoctorJsonResult(opts: {
  readonly stdout: string;
  readonly exitCode: number;
  readonly variant: SmokeVariant;
}): DoctorJsonEnvelope {
  let parsed: unknown;
  try {
    parsed = JSON.parse(opts.stdout);
  } catch (error) {
    throw new Error(
      `hack doctor --json did not emit valid JSON: ${error instanceof Error ? error.message : String(error)}`
    );
  }

  if (!isRecord(parsed) || parsed.ok !== true || !isRecord(parsed.data)) {
    throw new Error("hack doctor --json missing { ok: true, data: {...} }.");
  }

  const { data } = parsed;
  if (typeof data.engine !== "string" || data.engine.length === 0) {
    throw new Error("hack doctor --json missing non-empty data.engine.");
  }
  if (typeof data.schema !== "number") {
    throw new Error("hack doctor --json missing numeric data.schema.");
  }
  if (!Array.isArray(data.checks) || data.checks.length === 0) {
    throw new Error("hack doctor --json missing non-empty data.checks array.");
  }
  if (
    !(
      Array.isArray(data.summary) &&
      data.summary.every((line) => typeof line === "string")
    )
  ) {
    throw new Error("hack doctor --json missing string[] data.summary.");
  }

  const counts = parseDoctorCounts(data.counts);
  const { checks, counted } = parseDoctorChecks(data.checks);
  if (
    counted.ok !== counts.ok ||
    counted.warn !== counts.warn ||
    counted.error !== counts.error
  ) {
    throw new Error(
      `hack doctor --json counts mismatch: reported ${JSON.stringify(counts)}, actual ${JSON.stringify(counted)}.`
    );
  }

  const expectedExit = counts.error > 0 ? 1 : 0;
  if (opts.exitCode !== expectedExit) {
    throw new Error(
      `hack doctor --json exited ${opts.exitCode}, expected ${expectedExit} (counts.error=${counts.error}).`
    );
  }

  if (opts.variant === "runtime") {
    assertRuntimeDoctorChecks(checks);
  }

  return {
    ok: true,
    data: {
      engine: data.engine,
      schema: data.schema,
      checks,
      summary: data.summary,
      counts,
    },
  };
}

/**
 * Validate `hack --version` stdout against the expected semver (or general format).
 */
export function validateVersionOutput(opts: {
  readonly stdout: string;
  readonly expectedVersion: string | null;
}): string {
  const line = opts.stdout.trim();
  if (opts.expectedVersion) {
    const normalized = opts.expectedVersion.replace(/^v/, "");
    const expected = `hack v${normalized}`;
    if (line !== expected) {
      throw new Error(
        `hack --version printed "${line}", expected "${expected}".`
      );
    }
    return line;
  }
  if (!VERSION_LINE_PATTERN.test(line)) {
    throw new Error(
      `hack --version printed unexpected format "${line}" (expected "hack vX.Y.Z...").`
    );
  }
  return line;
}

async function execCommand(cmd: readonly string[]): Promise<{
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
}> {
  const child = Bun.spawn([...cmd], {
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [exitCode, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  return { exitCode, stdout, stderr };
}

function dockerRunArgs(
  args: SmokeArgs,
  extraArgs: readonly string[]
): string[] {
  const cmd = ["docker", "run", "--rm"];
  if (args.platform) {
    cmd.push("--platform", args.platform);
  }
  cmd.push(...extraArgs);
  return cmd;
}

async function runSmoke(args: SmokeArgs): Promise<void> {
  // 1. Default CMD runs cleanly without starting a daemon or gateway.
  const inspect = await execCommand([
    "docker",
    "image",
    "inspect",
    "--format",
    "{{json .Config.Entrypoint}}",
    args.image,
  ]);
  if (inspect.exitCode !== 0) {
    throw new Error(
      `docker image inspect failed for ${args.image}: ${inspect.stderr.trim()}`
    );
  }
  const entrypoint: unknown = JSON.parse(inspect.stdout.trim());
  const entrypointList = Array.isArray(entrypoint)
    ? entrypoint.filter((item): item is string => typeof item === "string")
    : [];
  if (args.variant === "runtime") {
    if (entrypoint !== null && entrypointList.length > 0) {
      throw new Error(
        `Expected ${args.image} to have no surprising ENTRYPOINT (got ${JSON.stringify(entrypoint)}).`
      );
    }
  } else if (
    entrypointList.some((item) => item.includes("hack-node-entrypoint"))
  ) {
    throw new Error(
      `Expected ${args.image} not to use retired hack-node-entrypoint (got ${JSON.stringify(entrypoint)}).`
    );
  }

  const defaultRun = await execCommand(dockerRunArgs(args, [args.image]));
  if (defaultRun.exitCode !== 0 || !defaultRun.stdout.includes("Usage:")) {
    throw new Error(
      `Default container run failed for ${args.image} (exit ${defaultRun.exitCode}): ${defaultRun.stderr.trim()}`
    );
  }

  // 2. hack --version
  const versionRun = await execCommand(
    dockerRunArgs(args, [args.image, "hack", "--version"])
  );
  if (versionRun.exitCode !== 0) {
    throw new Error(
      `hack --version failed in ${args.image} (exit ${versionRun.exitCode}): ${versionRun.stderr.trim()}`
    );
  }
  const versionLine = validateVersionOutput({
    stdout: versionRun.stdout,
    expectedVersion: args.expectedVersion,
  });

  // 3. hack doctor --json exit code and JSON shape
  const doctorRun = await execCommand(
    dockerRunArgs(args, [
      "-e",
      "HACK_NO_INTERACTIVE=1",
      "-e",
      "HACK_DAEMON_AUTOSTART_DISABLE=1",
      args.image,
      "hack",
      "doctor",
      "--json",
    ])
  );
  const doctor = validateDoctorJsonResult({
    stdout: doctorRun.stdout,
    exitCode: doctorRun.exitCode,
    variant: args.variant,
  });

  // 4. Variant-specific checks
  if (args.variant === "runtime") {
    const composeRun = await execCommand(
      dockerRunArgs(args, [args.image, "docker", "compose", "version"])
    );
    if (
      composeRun.exitCode !== 0 ||
      !composeRun.stdout.includes("Docker Compose version")
    ) {
      throw new Error(
        `docker compose version failed in ${args.image} (exit ${composeRun.exitCode}): ${composeRun.stdout.trim()} ${composeRun.stderr.trim()}`
      );
    }

    const toolsRun = await execCommand(
      dockerRunArgs(args, [
        args.image,
        "sh",
        "-c",
        "command -v hack >/dev/null && command -v docker >/dev/null && command -v git >/dev/null && command -v curl >/dev/null && command -v tmux >/dev/null && test -x /usr/local/bin/hack-cli-compat && test -x /usr/local/bin/hack-lifecycle-supervisor && test -x /usr/local/bin/hack-config-compiler",
      ])
    );
    if (toolsRun.exitCode !== 0) {
      throw new Error(
        `runtime image missing expected executables in ${args.image}: ${toolsRun.stderr.trim()}`
      );
    }
    process.stdout.write(
      `Smoke passed (${args.variant}): ${args.image} | ${versionLine} | ${composeRun.stdout.trim()} | doctor counts=${JSON.stringify(doctor.data.counts)}\n`
    );
  } else {
    const slimRun = await execCommand(
      dockerRunArgs(args, [
        args.image,
        "sh",
        "-c",
        'command -v bun >/dev/null && command -v hack >/dev/null && ! command -v docker >/dev/null && test -x /usr/local/bin/hack-cli-compat && test -x /usr/local/bin/hack-lifecycle-supervisor && test -x /usr/local/bin/hack-config-compiler && test "${HACK_EXECUTION_MODE}" = "codex" && test "${HACK_DAEMON_DISABLE_DOCKER_EVENTS}" = "1"',
      ])
    );
    if (slimRun.exitCode !== 0) {
      throw new Error(
        `slim image defaults check failed in ${args.image}: ${slimRun.stderr.trim()}`
      );
    }
    process.stdout.write(
      `Smoke passed (${args.variant}): ${args.image} | ${versionLine} | doctor counts=${JSON.stringify(doctor.data.counts)}\n`
    );
  }
}

function readSmokeFlag(
  argv: readonly string[],
  index: number,
  flag: string
): { readonly value: string; readonly nextIndex: number } | null {
  const token = argv[index] ?? "";
  if (token === flag) {
    return { value: argv[index + 1] ?? "", nextIndex: index + 1 };
  }
  if (token.startsWith(`${flag}=`)) {
    return { value: token.slice(flag.length + 1), nextIndex: index };
  }
  return null;
}

function parseCliArgs(argv: readonly string[]): SmokeArgs {
  const state = {
    image: "",
    variantRaw: "",
    platform: null as string | null,
    expectedVersion: null as string | null,
  };

  for (let i = 0; i < argv.length; i += 1) {
    if (!argv[i]) {
      continue;
    }
    const imageArg = readSmokeFlag(argv, i, "--image");
    if (imageArg) {
      state.image = imageArg.value;
      i = imageArg.nextIndex;
      continue;
    }
    const variantArg = readSmokeFlag(argv, i, "--variant");
    if (variantArg) {
      state.variantRaw = variantArg.value;
      i = variantArg.nextIndex;
      continue;
    }
    const platformArg = readSmokeFlag(argv, i, "--platform");
    if (platformArg) {
      state.platform = platformArg.value || null;
      i = platformArg.nextIndex;
      continue;
    }
    const versionArg = readSmokeFlag(argv, i, "--expected-version");
    if (versionArg) {
      state.expectedVersion = versionArg.value || null;
      i = versionArg.nextIndex;
      continue;
    }
    throw new Error(`Unknown argument: ${argv[i]}`);
  }

  if (!state.image) {
    throw new Error("Missing required --image argument.");
  }
  if (state.variantRaw !== "runtime" && state.variantRaw !== "slim") {
    throw new Error(
      `Invalid --variant "${state.variantRaw}". Expected "runtime" or "slim".`
    );
  }

  return {
    image: state.image,
    variant: state.variantRaw,
    platform: state.platform,
    expectedVersion: state.expectedVersion,
  };
}

if (import.meta.main) {
  const args = parseCliArgs(Bun.argv.slice(2));
  await runSmoke(args);
}

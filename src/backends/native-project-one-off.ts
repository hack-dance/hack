import { noteNativeExitConfirmed } from "../lib/background-command/native-exit.ts";
import { ClosedCliError, HackCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import { waitForNativeProjectReady } from "../lib/native-start-wait.ts";
import { isNativeCommandNotRun } from "./native-command-lease.ts";
import { prepareNativeExecEnvironment } from "./native-exec-environment.ts";
import { resolveNativeStartTimeoutSeconds } from "./native-graph-start-budget.ts";
import { refreshNativeProjectDependencies } from "./native-project-dependency-refresh.ts";
import { nativeProjectPs } from "./native-project-observe.ts";
import {
  loadNativeProjectRun,
  type NativeProjectRun,
  type NativeProjectRunScope,
  normalizeNativeProfiles,
} from "./native-project-run.ts";
import {
  invokeNativeRuntime,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";

const SERVICE = /^[A-Za-z0-9_.-]{1,128}$/;
const DIGEST = /^[a-f0-9]{64}$/;
const JOB = /^[a-f0-9]{32}$/;
function refused(): Error {
  return new ClosedCliError(
    "Native one-off identity or cleanup is unconfirmed; inspect owned job state before retrying. No command was replayed."
  );
}
function decode(value: unknown): Buffer {
  if (typeof value !== "string" || value.length > 6 * 1024 * 1024) {
    throw refused();
  }
  const bytes = Buffer.from(value, "base64");
  if (bytes.toString("base64") !== value) {
    throw refused();
  }
  return bytes;
}
/** The closed `E_USAGE` refusal of a run whose selection differs from the running one. */
export const NATIVE_RUN_SELECTION_REFUSAL =
  "Native `hack run` uses the running project's environment and profiles, and the requested --env or --profile does not match them. Omit --env and --profile, or pass exactly the selection `hack up` started with. No command ran.";

/** The closed `E_USAGE` refusal of an empty native `run --env` or `--profile`. */
export const NATIVE_RUN_EMPTY_SELECTION_REFUSAL =
  "Native `hack run` does not accept an empty --env or --profile value. Omit the option to use the running selection, or pass the env or profiles `hack up` started with. No command ran.";

/**
 * The closed `E_USAGE` refusal of native `exec --env` or `--profile`. Exec
 * runs in the running service's environment, so any given value refuses,
 * an empty one included; omitting both options is the only accepted form.
 */
export const NATIVE_EXEC_SELECTION_REFUSAL =
  "Native exec does not support --env or --profile changes; it uses the running service environment.";

/**
 * Refuse an empty native `run --env` or `--profile` value before it is
 * resolved. Elsewhere an empty `--env` means base layers and an empty
 * `--profile` means no profiles, but a native run never changes the running
 * selection, so an empty value could only silently mean "inherit" or an
 * explicit empty selection. Whitespace and comma-only values count as empty.
 * A profile list is empty only when every entry is: an empty entry beside a
 * real one is dropped, so `--profile "web,"` asks for `web`. On the native
 * backend `hack run` calls this before any project dispatch.
 */
export function requireNonEmptyNativeRunOptions(opts: {
  readonly env: string | undefined;
  readonly profile: string | undefined;
  /** The refusal text; native exec passes {@link NATIVE_EXEC_SELECTION_REFUSAL}. */
  readonly refusal?: string;
}): void {
  const emptyEnv = opts.env?.trim() === "";
  const emptyProfile =
    opts.profile?.split(",").every((part) => part.trim() === "") === true;
  if (emptyEnv || emptyProfile) {
    throw new HackCliError({
      code: "E_USAGE",
      message: opts.refusal ?? NATIVE_RUN_EMPTY_SELECTION_REFUSAL,
    });
  }
}

/**
 * The selection a native one-off asks for. An omitted field inherits the
 * running selection; a given field must equal it exactly. Profiles compare as
 * a set (order and duplicates do not matter), and an explicit base env is
 * `null`. A run never restarts the project to change its selection.
 */
export type NativeRunSelection = {
  readonly envName?: string | null;
  readonly profiles?: readonly string[];
};

/**
 * Refuse, before any runtime request, a requested selection that differs from
 * the running one or that a legacy mapping without recorded selectors cannot
 * confirm.
 */
export function requireNativeRunSelection(opts: {
  readonly run: NativeProjectRun;
  readonly selection?: NativeRunSelection;
}): void {
  const { run, selection } = opts;
  if (Object.hasOwn(run, "direct")) {
    throw new HackCliError({
      code: "E_USAGE",
      message:
        "Direct VM projects cannot start a separate one-off container yet. No command ran. To use a running service, use hack exec <service> -- <command>.",
    });
  }
  // A legacy mapping without a recorded env has `effectiveEnvName` undefined,
  // which never equals a given selection (a string or the base `null`).
  const envDiffers =
    selection?.envName !== undefined &&
    selection.envName !== run.effectiveEnvName;
  const profilesDiffer =
    selection?.profiles !== undefined &&
    (run.profiles === undefined ||
      JSON.stringify(normalizeNativeProfiles(selection.profiles)) !==
        JSON.stringify(run.profiles));
  if (envDiffers || profilesDiffer) {
    throw new HackCliError({
      code: "E_USAGE",
      message: NATIVE_RUN_SELECTION_REFUSAL,
    });
  }
}

/**
 * A separate service container; completion requires confirmed job cleanup. A
 * refusal whose command was never sent (its dependency refresh could not take
 * the lease, HACK-2729) releases a native background command's admission slot:
 * no job exists for it.
 */
export async function nativeProjectOneOff(
  opts: Parameters<typeof nativeProjectOneOffAttempt>[0]
): Promise<Awaited<ReturnType<typeof nativeProjectOneOffAttempt>>> {
  try {
    return await nativeProjectOneOffAttempt(opts);
  } catch (error) {
    if (isNativeCommandNotRun(error)) {
      await noteNativeExitConfirmed();
    }
    throw error;
  }
}

async function nativeProjectOneOffAttempt(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly scope: NativeProjectRunScope;
  readonly service: string;
  readonly argv: readonly string[];
  readonly workdir?: string;
  readonly composeFile: string;
  /** Optional `--env`/`--profile` request; it must match the running selection. */
  readonly selection?: NativeRunSelection;
  readonly invoke?: typeof invokeNativeRuntime;
  readonly environment?: typeof prepareNativeExecEnvironment;
}) {
  if (
    !SERVICE.test(opts.service) ||
    opts.argv.length > 256 ||
    (opts.argv.length > 0 && !opts.argv[0]) ||
    opts.argv.some(
      (arg) => arg.includes("\0") || Buffer.byteLength(arg) > 16_384
    ) ||
    opts.argv.reduce((n, arg) => n + Buffer.byteLength(arg), 0) > 65_536 ||
    (opts.workdir !== undefined &&
      (!opts.workdir.startsWith("/") ||
        opts.workdir.includes("\0") ||
        Buffer.byteLength(opts.workdir) > 4096))
  ) {
    throw new ClosedCliError(
      "Native run requires a service, bounded arguments and an optional absolute workdir."
    );
  }
  const mapping = await loadNativeProjectRun(opts.scope);
  if (!mapping) {
    throw new ClosedCliError(
      "Native run currently requires a started project; run up first."
    );
  }
  try {
    requireNativeRunSelection({ run: mapping, selection: opts.selection });
  } catch (error) {
    // A rejected selection never acquired a command lease or started a job.
    await noteNativeExitConfirmed();
    throw error;
  }
  // `up` may have returned at started: wait for ready first, as scripts
  // written for `up -d && hack exec` expect (bounded by the start budget).
  await waitForNativeProjectReady({
    ps: () => nativeProjectPs({ ...opts, includeReadiness: true }),
    budgetMs:
      resolveNativeStartTimeoutSeconds({
        env: process.env,
        project: undefined,
      }) * 1000,
    onWaiting: (line) => {
      process.stderr.write(`${line}\n`);
    },
  });
  const refreshed = await refreshNativeProjectDependencies({
    ...opts,
    command: "hack run",
  });
  if (JSON.stringify(refreshed.mapping) !== JSON.stringify(mapping)) {
    throw refused();
  }
  const invoke = opts.invoke ?? invokeNativeRuntime;
  const selected = await invoke({
    runtime: opts.runtime,
    cwd: opts.scope.projectRoot,
    args: [
      "graph",
      "run-selection",
      "--run-id",
      mapping.run,
      "--service",
      opts.service,
      "--json",
    ],
    timeoutMs: 30_000,
  });
  if (
    !isRecord(selected) ||
    selected.run !== mapping.run ||
    selected.owner !== mapping.owner ||
    selected.namespace !== mapping.namespace ||
    selected.plan !== mapping.planId ||
    selected.service !== opts.service ||
    typeof selected.generation !== "string" ||
    !DIGEST.test(selected.generation) ||
    typeof selected.boot !== "string" ||
    selected.boot.length < 1 ||
    selected.boot.length > 128 ||
    selected.boot.includes("\0")
  ) {
    throw refused();
  }
  const values = await (opts.environment ?? prepareNativeExecEnvironment)({
    scope: opts.scope,
    run: mapping,
    composeFile: opts.composeFile,
    service: opts.service,
  });
  if (
    JSON.stringify(await loadNativeProjectRun(opts.scope)) !==
    JSON.stringify(mapping)
  ) {
    throw refused();
  }
  const payload = Buffer.from(
    JSON.stringify({
      version: 1,
      plan: mapping.planId,
      run: mapping.run,
      lifetime_seconds: 300,
      // An empty map is explicit no-managed-values input, never an absent pipe.
      services: Object.keys(values).length ? { [opts.service]: values } : {},
    })
  );
  let value: unknown;
  try {
    value = await invoke({
      runtime: opts.runtime,
      cwd: opts.scope.projectRoot,
      // The owner may first wait up to 15 s for a briefly held provider lease
      // (HACK-2669), then runs the job for up to 300 s and reads its output
      // for up to 20 s; do not kill the request first.
      timeoutMs: 345_000,
      serviceExecResponse: true,
      privateInput: payload,
      args: [
        "graph",
        "run-service",
        "--run-id",
        mapping.run,
        "--service",
        opts.service,
        "--expect-plan",
        mapping.planId,
        "--expect-generation",
        selected.generation,
        "--expect-boot",
        selected.boot,
        "--timeout-seconds",
        "300",
        "--environment-stdin",
        "--json",
        ...(opts.workdir ? ["--workdir", opts.workdir] : []),
        "--",
        ...opts.argv,
      ],
    });
  } finally {
    payload.fill(0);
  }
  if (
    !(isRecord(value) && Number.isInteger(value.exit_code)) ||
    typeof value.exit_code !== "number" ||
    value.exit_code < 0 ||
    value.exit_code > 255 ||
    typeof value.truncated !== "boolean" ||
    value.cleanup_confirmed !== true ||
    typeof value.job !== "string" ||
    !JOB.test(value.job)
  ) {
    throw refused();
  }
  const stdout = decode(value.stdout_base64),
    stderr = decode(value.stderr_base64);
  if (
    JSON.stringify(await loadNativeProjectRun(opts.scope)) !==
    JSON.stringify(mapping)
  ) {
    throw refused();
  }
  // A native background command's supervisor holds the admission slot
  // unless the guest exit code is known; it is, from here on.
  await noteNativeExitConfirmed();
  return {
    exitCode: value.exit_code,
    stdout,
    stderr,
    truncated: value.truncated,
  };
}

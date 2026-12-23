import { lstat, readdir } from "node:fs/promises";
import { join } from "node:path";
import { buildStaleNativeEnvWarning } from "../lib/compose-env-fingerprint.ts";
import {
  evaluateNativeServiceEnvFreshness,
  loadNativeEnvFingerprint,
  type NativeEnvSelection,
} from "../lib/native-env-fingerprint-state.ts";
import { acquireNativeExecutionInputs } from "../lib/native-execution-inputs.ts";
import {
  hasPrimaryLocalInputs,
  shouldInheritPrimaryLocalInputs,
} from "../lib/worktree-local-config.ts";
import {
  loadNativeAuthoredProjectRun,
  type NativeAuthoredProjectRunScope,
} from "./native-authored-project-run.ts";
import { selectNativeAuthoredManagedEnvironment } from "./native-authored-project-start.ts";
import { prepareNativeProjectInput } from "./native-project-input.ts";
import {
  loadNativeProjectRun,
  type NativeProjectRunScope,
} from "./native-project-run.ts";

/**
 * Advisory stale-env checks for native `hack exec` (HACK-1140).
 *
 * Each resolver compares the value-free record the foreground up/restart
 * wrote for the current run with the env selection resolved now, and returns
 * a closed warning naming the service, or null. Null covers unchanged env, no
 * record, a record from another run, and any failure: the check never refuses
 * exec and never reports a key or value. Resolution runs only when a record
 * for the current run exists.
 */

/**
 * Native image project: the selection is the Compose-file env resolved for
 * the run's recorded env name, before adaptation, AWS or runtime metadata,
 * exactly as startup digested it. Native exec delivers freshly resolved values
 * to the exec itself, so the warning is about the running service.
 */
export async function resolveNativeImageExecStaleEnvWarning(opts: {
  readonly scope: NativeProjectRunScope;
  readonly service: string;
  readonly composeFile: string;
  readonly loadRun?: typeof loadNativeProjectRun;
  readonly prepare?: typeof prepareNativeProjectInput;
}): Promise<string | null> {
  try {
    const entry = await loadNativeEnvFingerprint({
      projectDir: opts.scope.projectDir,
      owner: "image",
      branch: opts.scope.branch,
    });
    if (!entry) {
      return null;
    }
    const mapping = await (opts.loadRun ?? loadNativeProjectRun)(opts.scope);
    if (
      !mapping ||
      mapping.run !== entry.run ||
      mapping.effectiveEnvName === undefined
    ) {
      return null;
    }
    const input = await (opts.prepare ?? prepareNativeProjectInput)({
      projectRoot: opts.scope.projectRoot,
      projectDir: opts.scope.projectDir,
      composeFile: opts.composeFile,
      envName: mapping.effectiveEnvName,
      managedOnly: true,
    });
    if (input.effectiveEnvName !== mapping.effectiveEnvName) {
      return null;
    }
    const freshness = evaluateNativeServiceEnvFreshness({
      entry,
      run: mapping.run,
      service: opts.service,
      currentEnv: input.managedEnvironment[opts.service] ?? {},
    });
    return freshness === "changed"
      ? buildStaleNativeEnvWarning({ service: opts.service, exec: "fresh" })
      : null;
  } catch {
    return null;
  }
}

/** The run id of the authored scope's published ready run, or null. */
async function currentAuthoredRun(
  scope: NativeAuthoredProjectRunScope
): Promise<string | null> {
  return (await currentAuthoredReview(scope))?.run ?? null;
}

/** The run and review id of the authored scope's published ready run, or null. */
async function currentAuthoredReview(
  scope: NativeAuthoredProjectRunScope
): Promise<{ readonly run: string; readonly review: string } | null> {
  const ready = await loadNativeAuthoredProjectRun(scope);
  const review = ready?.record.receipt.review;
  return review
    ? { run: review.provenance.run, review: review.review_id }
    : null;
}

/**
 * The managed selection an authored startup with `selection` would deliver
 * now: fresh input acquisition, then the same projection startup digests.
 */
async function resolveAuthoredEnvironment(opts: {
  readonly scope: NativeAuthoredProjectRunScope;
  readonly selection: NativeEnvSelection;
  readonly signal?: AbortSignal;
}): Promise<Readonly<Record<string, Readonly<Record<string, string>>>>> {
  const inputs = await acquireNativeExecutionInputs({
    projectRoot: opts.scope.projectRoot,
    ...(opts.selection.profiles === undefined
      ? {}
      : { profiles: opts.selection.profiles }),
    ...(opts.selection.overlay === undefined
      ? {}
      : { explicitOverlay: opts.selection.overlay }),
    compilerBranch: opts.scope.branch ?? undefined,
    signal: opts.signal,
  });
  return selectNativeAuthoredManagedEnvironment({
    environmentPlan: inputs.result.environment_plan,
    values: await inputs.resolveManagedValues(),
  });
}

/**
 * The managed values one authored service's process receives, under their
 * destination names: each compiler `managed` binding of the service names its
 * source key, as the runtime maps them at startup (`project/native.rs`). An
 * `env_ref` remap is such a binding under another name. Literal, default and
 * runtime bindings are public and already in the container's own env.
 */
export function nativeAuthoredServiceDelivery(opts: {
  readonly environmentPlan: Awaited<
    ReturnType<typeof acquireNativeExecutionInputs>
  >["result"]["environment_plan"];
  readonly values: Readonly<Record<string, string>>;
  readonly service: string;
}): Readonly<Record<string, string>> {
  const bindings = opts.environmentPlan.workloads[opts.service] ?? {};
  return Object.fromEntries(
    Object.entries(bindings).flatMap(([destination, binding]) => {
      if (binding.kind !== "managed") {
        return [];
      }
      const value = Object.hasOwn(opts.values, binding.key)
        ? opts.values[binding.key]
        : undefined;
      if (typeof value !== "string") {
        throw new Error("Native managed selection changed; values omitted.");
      }
      return [[destination, value]];
    })
  );
}

/**
 * The destination-named managed values of one service under `selection`:
 * fresh input acquisition, resolved only when the service has managed bindings.
 */
async function resolveAuthoredServiceValues(opts: {
  readonly scope: NativeAuthoredProjectRunScope;
  readonly selection: NativeEnvSelection;
  readonly service: string;
  readonly signal?: AbortSignal;
}): Promise<Readonly<Record<string, string>>> {
  const inputs = await acquireNativeExecutionInputs({
    projectRoot: opts.scope.projectRoot,
    ...(opts.selection.profiles === undefined
      ? {}
      : { profiles: opts.selection.profiles }),
    ...(opts.selection.overlay === undefined
      ? {}
      : { explicitOverlay: opts.selection.overlay }),
    compilerBranch: opts.scope.branch ?? undefined,
    signal: opts.signal,
  });
  const environmentPlan = inputs.result.environment_plan;
  const bindings = Object.values(environmentPlan.workloads[opts.service] ?? {});
  if (!bindings.some((binding) => binding.kind === "managed")) {
    return {};
  }
  const values = (await inputs.resolveManagedValues())[opts.service];
  return nativeAuthoredServiceDelivery({
    environmentPlan,
    values: values ?? {},
    service: opts.service,
  });
}

/**
 * `hack exec` or `hack run` on a ready authored run whose env selection is not
 * recorded (HACK-2944 review, HACK-2948). Startup records the run's public env
 * and profile selectors after readiness, and that write is advisory; without
 * it the command cannot resolve the values the service started with, so it
 * refuses before sending anything rather than run without them. Value-free.
 */
export class NativeAuthoredExecSelectionUnknownError extends Error {
  constructor(command: "hack exec" | "hack run" = "hack exec") {
    super(
      [
        `${command} cannot resolve the service's env values: the env selection this run started with is not recorded; nothing ran.`,
        "If the project has just started, retry in a moment. Otherwise run hack restart, then retry.",
      ].join("\n")
    );
    this.name = "NativeAuthoredExecSelectionUnknownError";
  }
}

const ENV_LAYER = /^hack\.env\..+\.yaml$/i;

/**
 * Whether the project has any env layer (`.hack/hack.env.*.yaml`), the only
 * source of managed values. Unreadable counts as present (fail closed).
 */
async function hasEnvLayers(
  scope: NativeAuthoredProjectRunScope
): Promise<boolean> {
  try {
    if (
      (await readdir(scope.projectDir)).some((name) => ENV_LAYER.test(name))
    ) {
      return true;
    }
    // An opted-in linked checkout may have only a primary local layer.
    // Inspect names without opening any layer or resolving its providers.
    if (!shouldInheritPrimaryLocalInputs({ inheritLocal: true })) {
      return false;
    }
    const marker = await lstat(join(scope.projectRoot, ".git")).catch(
      (error: unknown) => {
        if (
          error instanceof Error &&
          "code" in error &&
          error.code === "ENOENT"
        ) {
          return null;
        }
        throw error;
      }
    );
    if (!marker || marker.isDirectory()) {
      return false;
    }
    return !marker.isFile() || (await hasPrimaryLocalInputs(scope));
  } catch {
    return true;
  }
}

/**
 * One authored service's managed values for `hack exec` (HACK-2944) or a
 * one-off `hack run` (HACK-2948, `command`), resolved
 * with the env and profile selectors its ready run started with (from the
 * run's value-free record) and named exactly as startup delivers them.
 * Undefined when the service has no managed values, when no ready run exists
 * (the exec then refuses as not started), or when the project has no env
 * layer, so no managed values exist. A ready run with env layers but no record
 * of its selection refuses with {@link NativeAuthoredExecSelectionUnknownError}:
 * guessing the selection could deliver the wrong values, and running without
 * them is the bug this fixes. A failed resolution throws its own value-free
 * error. Values never leave the returned object except as the exec's private
 * stdin.
 */
export async function resolveNativeAuthoredExecEnvironment(opts: {
  readonly scope: NativeAuthoredProjectRunScope;
  readonly service: string;
  readonly signal?: AbortSignal;
  /** The command named in a refusal; `hack exec` by default. */
  readonly command?: "hack exec" | "hack run";
  readonly currentReview?: typeof currentAuthoredReview;
  readonly resolveValues?: typeof resolveAuthoredServiceValues;
}): Promise<
  | {
      readonly run: string;
      readonly review: string;
      readonly values: Readonly<Record<string, string>>;
    }
  | undefined
> {
  const entry = await loadNativeEnvFingerprint({
    projectDir: opts.scope.projectDir,
    owner: "authored",
    branch: opts.scope.branch,
  });
  const current = await (opts.currentReview ?? currentAuthoredReview)(
    opts.scope
  );
  if (!current) {
    return;
  }
  if (entry?.run !== current.run) {
    if (await hasEnvLayers(opts.scope)) {
      throw new NativeAuthoredExecSelectionUnknownError(opts.command);
    }
    return;
  }
  const values = await (opts.resolveValues ?? resolveAuthoredServiceValues)({
    scope: opts.scope,
    selection: entry.selection,
    service: opts.service,
    signal: opts.signal,
  });
  if (Object.keys(values).length === 0) {
    return;
  }
  return { ...current, values };
}

/**
 * Authored native project: the selection is the compiler-selected managed
 * values delivered at startup, resolved again with the recorded env and
 * profile selectors. Authored exec receives the values resolved now
 * (HACK-2944), so the warning is about the running service.
 */
export async function resolveNativeAuthoredExecStaleEnvWarning(opts: {
  readonly scope: NativeAuthoredProjectRunScope;
  readonly service: string;
  readonly signal?: AbortSignal;
  readonly currentRun?: typeof currentAuthoredRun;
  readonly resolveEnvironment?: typeof resolveAuthoredEnvironment;
}): Promise<string | null> {
  try {
    const entry = await loadNativeEnvFingerprint({
      projectDir: opts.scope.projectDir,
      owner: "authored",
      branch: opts.scope.branch,
    });
    if (!entry) {
      return null;
    }
    const run = await (opts.currentRun ?? currentAuthoredRun)(opts.scope);
    if (run === null || run !== entry.run) {
      return null;
    }
    const environment = await (
      opts.resolveEnvironment ?? resolveAuthoredEnvironment
    )({ scope: opts.scope, selection: entry.selection, signal: opts.signal });
    const freshness = evaluateNativeServiceEnvFreshness({
      entry,
      run,
      service: opts.service,
      currentEnv: environment[opts.service] ?? {},
    });
    return freshness === "changed"
      ? buildStaleNativeEnvWarning({ service: opts.service, exec: "fresh" })
      : null;
  } catch {
    return null;
  }
}

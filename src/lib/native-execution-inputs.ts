import { createHash } from "node:crypto";
import {
  type NativeAuthoredRuntimeMetadataSelection,
  nativeAuthoredRuntimeMetadata,
} from "./native-authored-runtime-metadata.ts";
import { nativeStartTimeoutSecondsFromInput } from "./native-authored-start-timeout.ts";
import { assertNativeComposeFileSubset } from "./native-compose-file-subset.ts";
import { NativeConfigCompilerError } from "./native-config-compiler.ts";
import { NativeConfigInvalidError } from "./native-config-diagnostics.ts";
import { environmentNameRefusal } from "./native-environment-name-error.ts";
import { authoredFilePlanningRequired } from "./native-file-plan-protocol.ts";
import {
  type NativePreparedProject,
  type NativeProjectSelection,
  nativeEnvironmentMetadata,
  planPreparedNativeProject,
  prepareNativeProjectSelection,
} from "./native-project-validation.ts";
import {
  acquireProjectEnvForNativeExecution,
  type NativeProjectEnvSelectionOptions,
  selectProjectEnvValuesForNativeExecutionTarget,
} from "./project-env-config.ts";

function refused(): never {
  throw new NativeConfigCompilerError(
    "E_CONFIG_INVALID",
    "Native execution inputs are invalid or changed; prepare a fresh generation. Values omitted."
  );
}

function freezePlan(value: unknown): void {
  if (typeof value === "object" && value !== null) {
    for (const child of Object.values(value)) {
      freezePlan(child);
    }
    Object.freeze(value);
  }
}

/** Private receipt fingerprint. Managed env fingerprints remain inside their owner. */
export function nativeExecutionSourceRevision(
  prepared: NativePreparedProject
): string {
  const digest = createHash("sha256");
  const add = (name: string, bytes: Uint8Array | undefined) => {
    digest.update(name);
    digest.update(bytes === undefined ? "absent" : `${bytes.byteLength}:`);
    if (bytes !== undefined) {
      digest.update(bytes);
    }
  };
  add("project", prepared.input);
  add("primary-local", prepared.locals.primaryLocal);
  add("checkout-local", prepared.locals.checkoutLocal);
  digest.update(
    JSON.stringify({
      projectRoot: prepared.projectRoot,
      profiles: [...(prepared.selection.profiles ?? [])].sort(),
      explicitOverlay: prepared.selection.explicitOverlay,
      explicitDomain: prepared.selection.explicitDomain,
      routing: prepared.routingInputs,
      result: prepared.result.ok
        ? {
            semantic: prepared.result.semantic_hash,
            local: prepared.result.local_resolution,
            routing: prepared.result.routing_resolution,
            hosts: prepared.result.host_binding_resolution,
          }
        : null,
    })
  );
  return digest.digest("hex");
}

/**
 * Private preparation shared by native consumers. The same bounded env acquisition
 * supplies metadata and values. Neither values nor source revision belong in a
 * CLI report or engine labels. Rechecking detects changes; it does not freeze
 * unrelated editors or provide an atomic snapshot across files.
 */
type NativeExecutionInputSelection = {
  readonly projectRoot: string;
  readonly profiles?: readonly string[];
  readonly explicitOverlay?: string | null;
  readonly explicitDomain?: string;
  readonly compilerBranch?: string;
  /**
   * Instance identity for Hack-generated public runtime host metadata. When
   * present, every declared workload's plan carries the shared metadata keys as
   * public `runtime` bindings below managed and authored env.
   */
  readonly runtimeMetadata?: NativeAuthoredRuntimeMetadataSelection;
  readonly signal?: AbortSignal;
  /**
   * Budget of each compiler invocation, including the later freshness and
   * value checks of the returned inputs; read again for every invocation.
   * Undefined keeps the compiler's own default (HACK-1458).
   */
  readonly compilerTimeoutMs?: () => number | undefined;
};

function planDevHost(plan: Readonly<Record<string, unknown>>): {
  readonly devHost?: string;
  readonly oauth?: unknown;
} {
  return {
    ...(typeof plan.dev_host === "string" ? { devHost: plan.dev_host } : {}),
    ...(plan.oauth === undefined ? {} : { oauth: plan.oauth }),
  };
}

function projectName(plan: Readonly<Record<string, unknown>>): string {
  return typeof plan.name === "string" && plan.name.length > 0
    ? plan.name
    : refused();
}

/** Graph inputs always refuse raw file intent before environment acquisition. */
export function acquireNativeExecutionInputs(
  opts: NativeExecutionInputSelection
) {
  return acquireInputs({ selection: opts, filePolicy: "refuse" });
}

/** Symbolic file planning for the qualified Compose material owner only. */
export function acquireNativeExecutionFilePlanningInputs(
  opts: NativeExecutionInputSelection
) {
  return acquireInputs({ selection: opts, filePolicy: "plan" });
}

async function acquireInputs(input: {
  readonly selection: NativeExecutionInputSelection;
  readonly filePolicy: "refuse" | "plan";
}) {
  const opts = input.selection;
  const filePolicy = input.filePolicy;
  const projectRoot = opts.projectRoot;
  const signal = opts.signal;
  const selection: NativeProjectSelection = {
    startDir: projectRoot,
    ...(opts.profiles === undefined ? {} : { profiles: [...opts.profiles] }),
    explicitOverlay: opts.explicitOverlay,
    explicitDomain: opts.explicitDomain,
    compilerBranch: opts.compilerBranch,
    signal,
    compilerTimeoutMs: opts.compilerTimeoutMs,
  };
  const prepare = () =>
    prepareNativeProjectSelection({ ...selection, requireEnvPlanning: true });
  const prepared = await prepare();
  if (prepared.projectRoot === projectRoot && !prepared.result.ok) {
    // The one compiler refusal that names its subject: a non-portable
    // environment variable name the project sets (HACK-2219).
    const named = environmentNameRefusal(prepared.result.diagnostics);
    if (named) {
      throw named;
    }
    // HACK-3020: any other refusal prints the compiler's diagnostics, the
    // lines `hack config validate` prints.
    if (prepared.result.diagnostics.length > 0) {
      throw new NativeConfigInvalidError(prepared.result.diagnostics);
    }
  }
  if (prepared.projectRoot !== projectRoot || !prepared.result.ok) {
    return refused();
  }
  const resolved = prepared.result;
  if (authoredFilePlanningRequired(prepared.input)) {
    if (filePolicy === "refuse") {
      throw new NativeConfigCompilerError(
        "E_NATIVE_PROJECT_UNSUPPORTED",
        "Native file inputs require a qualified private material owner. No private values, hooks or engine operations ran. Values omitted."
      );
    }
    assertNativeComposeFileSubset(prepared.input);
  }
  const declared = resolved.declared_workloads;
  if (!declared) {
    return refused();
  }
  const envSelection: NativeProjectEnvSelectionOptions = {
    projectRoot: prepared.projectRoot,
    overlay: resolved.local_resolution.overlay,
    inheritLocal: resolved.local_resolution.inherit_local,
    declaredWorkloadNames: Object.keys(declared),
    ...(resolved.host_env_targets === undefined
      ? {}
      : {
          hostTargets: {
            includeDefault: resolved.host_env_targets.include_default,
            workloadNames: resolved.host_env_targets.workloads,
          },
        }),
    signal,
  };
  const env = await acquireProjectEnvForNativeExecution(envSelection);
  const runtime =
    opts.runtimeMetadata === undefined
      ? undefined
      : nativeAuthoredRuntimeMetadata({
          projectName: projectName(resolved.plan),
          ...planDevHost(resolved.plan),
          declaredWorkloads: declared,
          routing: resolved.routing_resolution,
          selection: opts.runtimeMetadata,
        });
  const metadata = nativeEnvironmentMetadata({
    metadata: env.metadata,
    declaredWorkloads: declared,
    runtime,
  });
  freezePlan(metadata);
  const planned = await planPreparedNativeProject({
    prepared,
    metadata: env.metadata,
    runtime,
    signal,
  });
  if (
    !(
      planned.ok &&
      planned.environment_plan.complete &&
      planned.file_plan?.complete !== false
    )
  ) {
    return refused();
  }
  const selectedWorkloads = Object.keys(planned.environment_plan.workloads);
  freezePlan(planned);
  const revision = nativeExecutionSourceRevision(prepared);
  const assertFresh = async () => {
    const current = await prepare();
    if (
      current.projectRoot !== prepared.projectRoot ||
      !current.result.ok ||
      nativeExecutionSourceRevision(current) !== revision
    ) {
      return refused();
    }
    await env.assertFresh(envSelection);
  };
  await assertFresh();
  const resolveManagedValues = async () => {
    const values = await env.resolveValues({ signal });
    await assertFresh();
    return Object.fromEntries(
      selectedWorkloads.map((name) => {
        const selected = values.workloadEnv[name];
        if (selected === undefined) {
          return refused();
        }
        return [name, selected];
      })
    );
  };
  const resolveHostValues = async (name: string) => {
    const reports = planned.environment_plan.host;
    if (!(reports && Object.hasOwn(reports, name))) {
      return refused();
    }
    const report = reports[name];
    if (!report) {
      return refused();
    }
    const values = await env.resolveValues({ signal });
    await assertFresh();
    return selectProjectEnvValuesForNativeExecutionTarget({
      resolved: values,
      target: "host",
      workloadName:
        report.env_target.kind === "workload" ? report.env_target.name : null,
    });
  };
  // Symbolic planning is serializable; private execution receipts and delivery
  // capabilities are deliberately absent from JSON/spread/public diagnostics.
  return Object.freeze(
    Object.defineProperties(
      { result: planned } as {
        readonly result: typeof planned;
        readonly metadata: typeof metadata;
        readonly inputRevision: string;
        /** `native.startTimeoutSeconds` in the exact bytes compiled. */
        readonly startTimeoutSeconds: number | undefined;
        /**
         * The machine's routing domain exactly as this compile received it
         * (HACK-2908), so the runtime's own review can resolve the same
         * hostnames. Absent when routing needed no machine input.
         */
        readonly globalDomain: string | undefined;
        readonly assertFresh: typeof assertFresh;
        readonly resolveManagedValues: typeof resolveManagedValues;
        readonly resolveHostValues: typeof resolveHostValues;
      },
      {
        metadata: { value: metadata },
        inputRevision: { value: revision },
        startTimeoutSeconds: {
          value: nativeStartTimeoutSecondsFromInput(prepared.input),
        },
        globalDomain: { value: prepared.routingInputs.globalDomain },
        assertFresh: { value: assertFresh },
        resolveManagedValues: { value: resolveManagedValues },
        resolveHostValues: { value: resolveHostValues },
      }
    )
  );
}

import { createHash } from "node:crypto";
import { NATIVE_CONFIG_COMPILER_MAX_TIMEOUT_MS } from "../lib/native-config-compiler.ts";
import { acquireNativeExecutionInputs } from "../lib/native-execution-inputs.ts";
import {
  prepareNativeFiniteHookPhase,
  selectNativeFiniteHooks,
} from "../lib/native-host-hook-runner.ts";
import {
  resolveNativeHostInvocationEnvironment,
  selectNativeHostLifecycle,
} from "../lib/native-host-lifecycle-contract.ts";
import { hookSelection } from "./native-authored-hook-lifecycle.ts";
import type { NativeAuthoredStopTakeover } from "./native-authored-project-recovery.ts";
import type { NativeAuthoredProjectRunScope } from "./native-authored-project-run.ts";
import {
  NativeAuthoredHookChangedError,
  NativeAuthoredHookInputsUnavailableError,
} from "./native-authored-stop-errors.ts";

/**
 * The part of a lost frontend's stop that only a CLI can do (HACK-2780):
 * acquire the run's inputs the way the frontend's own `down.before` does,
 * require the same hook selection and authored semantic identity as the run,
 * and prepare one down phase for the recovery's journaled execution. The
 * recovery holds the locks, writes the journal and runs the hook.
 */
export function nativeAuthoredStopTakeover(opts: {
  readonly scope: NativeAuthoredProjectRunScope;
  readonly httpsPort: number | null;
  /**
   * Cancels a running hook's preparation and supervision. A Ctrl-C during a
   * hook also reaches the hook's group, as for the frontend's own down hooks
   * during their stop, and cancels it.
   */
  readonly hookSignal: AbortSignal;
  readonly onTakeover?: NativeAuthoredStopTakeover["onTakeover"];
  readonly onDownAfterFailed?: () => void;
}): NativeAuthoredStopTakeover {
  return {
    onTakeover: opts.onTakeover,
    onDownAfterFailed: opts.onDownAfterFailed,
    async prepareHook(input) {
      const signal = opts.hookSignal;
      let inputs: Awaited<ReturnType<typeof acquireNativeExecutionInputs>>;
      try {
        inputs = await acquireNativeExecutionInputs({
          projectRoot: opts.scope.projectRoot,
          profiles: input.profiles,
          explicitOverlay: input.overlay,
          compilerBranch: opts.scope.branch ?? undefined,
          runtimeMetadata: {
            branch: opts.scope.branch,
            httpsPort: opts.httpsPort,
          },
          signal,
          // Down hooks are not part of startup: the compiler's largest budget.
          compilerTimeoutMs: () => NATIVE_CONFIG_COMPILER_MAX_TIMEOUT_MS,
        });
      } catch (error) {
        if (signal.aborted) {
          throw error;
        }
        throw new NativeAuthoredHookInputsUnavailableError();
      }
      if (
        createHash("sha256").update(hookSelection(inputs)).digest("hex") !==
          input.selection ||
        inputs.result.semantic_hash !== input.semanticHash
      ) {
        throw new NativeAuthoredHookChangedError();
      }
      const plan = inputs.result.plan;
      const lifecycle = selectNativeHostLifecycle(plan);
      const persistent =
        lifecycle.processes.length !== 0 || plan.host_bindings !== undefined;
      const hooks = persistent
        ? lifecycle.hooks
        : selectNativeFiniteHooks(plan);
      const assertFresh = async () => {
        await inputs.assertFresh();
        await input.assertFresh();
      };
      return await prepareNativeFiniteHookPhase({
        hooks: hooks[input.phase],
        report: inputs.result.environment_plan,
        projectRoot: opts.scope.projectRoot,
        signal,
        // Down hooks have no duration ceiling, as in the frontend.
        remaining: () => {
          if (signal.aborted) {
            throw new Error("Native hooks canceled; values omitted.");
          }
          return undefined;
        },
        assertFresh,
        resolveHostValues: inputs.resolveHostValues,
        beforeSpawn: () => {
          if (signal.aborted) {
            throw new Error("Native hooks canceled; values omitted.");
          }
        },
        onSpawn: input.child,
        resolveEnvironment: persistent
          ? resolveNativeHostInvocationEnvironment
          : undefined,
      });
    },
  };
}

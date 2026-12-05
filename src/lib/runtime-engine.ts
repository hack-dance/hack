import { AsyncLocalStorage } from "node:async_hooks";
import { nativePlatformRefusal } from "../backends/native-beta.ts";
import { isRecord } from "./guards.ts";
import {
  detectNativeDefaultAvailability,
  type NativeDefaultAvailability,
} from "./native-runtime-availability.ts";

export const ENGINE_CONFIG_KEY = "runtime.engine";
export const ENGINE_VALUES = ["compose", "native"] as const;
export type RuntimeEngine = (typeof ENGINE_VALUES)[number];
export type EngineSource =
  | "environment"
  | "project"
  | "global"
  | "default-native"
  | "default-compose";
export type EngineSelectionReason =
  | "environment_override"
  | "project_config"
  | "global_config"
  | "apple_silicon_bundled_native"
  | "unsupported_platform"
  | "bundled_native_missing"
  | "compose_project_running"
  | "compose_launch_unverified"
  | "native_project_unsupported_fallback";
export type EngineSelection = {
  readonly engine: RuntimeEngine;
  readonly engine_source: EngineSource;
  readonly engine_reason: EngineSelectionReason;
};

export const ENGINE_DATA_NOTICE =
  "Compose and Native (preview) keep separate data. Volumes and images stay with their original engine.";

export function parseRuntimeEngine(value: unknown): RuntimeEngine | undefined {
  return value === "compose" || value === "native" ? value : undefined;
}

export function readEngineSetting(config: unknown): unknown {
  if (!isRecord(config) || config.runtime === undefined) {
    return undefined;
  }
  return isRecord(config.runtime) ? config.runtime.engine : null;
}

export function selectRuntimeEngine(opts: {
  readonly environment?: string;
  readonly project?: RuntimeEngine;
  readonly global?: RuntimeEngine;
  readonly availability?: NativeDefaultAvailability;
}): EngineSelection {
  const override = parseRuntimeEngine(opts.environment?.trim());
  if (override) {
    return {
      engine: override,
      engine_source: "environment",
      engine_reason: "environment_override",
    };
  }
  if (opts.project) {
    return {
      engine: opts.project,
      engine_source: "project",
      engine_reason: "project_config",
    };
  }
  if (opts.global) {
    return {
      engine: opts.global,
      engine_source: "global",
      engine_reason: "global_config",
    };
  }
  const availability = opts.availability ?? detectNativeDefaultAvailability();
  const platformRefusal =
    availability.platformRefusal ??
    nativePlatformRefusal({
      platform: availability.platform,
      arch: availability.arch,
      env: {},
    });
  if (
    availability.platform !== "darwin" ||
    availability.arch !== "arm64" ||
    platformRefusal !== null
  ) {
    return {
      engine: "compose",
      engine_source: "default-compose",
      engine_reason: "unsupported_platform",
    };
  }
  if (!availability.bundledRuntimePresent) {
    return {
      engine: "compose",
      engine_source: "default-compose",
      engine_reason: "bundled_native_missing",
    };
  }
  return {
    engine: "native",
    engine_source: "default-native",
    engine_reason: "apple_silicon_bundled_native",
  };
}

// Keep the resolved selection local to one invocation, without exporting an
// environment override to tools or nested Hack commands run by a project.
export const runtimeEngineScope = new AsyncLocalStorage<EngineSelection>();

export type EngineSelectionTracker = {
  effective: EngineSelection;
};

const runtimeEngineTracker = new AsyncLocalStorage<EngineSelectionTracker>();

export function runTrackedRuntimeEngine<T>(
  tracker: EngineSelectionTracker,
  run: () => T
): T {
  return runtimeEngineTracker.run(tracker, () =>
    runtimeEngineScope.run(tracker.effective, run)
  );
}

export function runWithEffectiveRuntimeEngine<T>(
  selection: EngineSelection,
  run: () => T
): T {
  const tracker = runtimeEngineTracker.getStore();
  if (tracker) {
    tracker.effective = selection;
  }
  return runtimeEngineScope.run(selection, run);
}

export function activeRuntimeEngine(): EngineSelection {
  return (
    runtimeEngineScope.getStore() ??
    selectRuntimeEngine({ environment: process.env.HACK_RUNTIME_BACKEND })
  );
}

export function engineReasonDescription(reason: EngineSelectionReason): string {
  switch (reason) {
    case "environment_override":
      return "HACK_RUNTIME_BACKEND";
    case "project_config":
      return "project runtime.engine";
    case "global_config":
      return "global runtime.engine";
    case "apple_silicon_bundled_native":
      return "Apple Silicon macOS with bundled native runtime";
    case "unsupported_platform":
      return "native requires Apple Silicon macOS";
    case "bundled_native_missing":
      return "bundled native runtime not installed";
    case "compose_project_running":
      return "project is already running on Compose";
    case "compose_launch_unverified":
      return "saved Compose launch could not be verified as stopped";
    case "native_project_unsupported_fallback":
      return "project uses features native cannot run yet; fell back to Compose";
    default: {
      const exhaustive: never = reason;
      return String(exhaustive);
    }
  }
}

export function activeEngineLabel(
  selection: EngineSelection = activeRuntimeEngine()
): string {
  const { engine, engine_source, engine_reason } = selection;
  const name = engine === "native" ? "Native (preview)" : "Compose";
  const source =
    engine_source === "environment" ? "HACK_RUNTIME_BACKEND" : engine_source;
  if (
    engine_source === "default-native" ||
    engine_source === "default-compose"
  ) {
    return `${name} (${source}: ${engineReasonDescription(engine_reason)})`;
  }
  return `${name} (${source})`;
}

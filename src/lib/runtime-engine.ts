import { AsyncLocalStorage } from "node:async_hooks";
import { isRecord } from "./guards.ts";

declare const __HACK_STANDARD_NATIVE__: string | undefined;

// No environment switch. Source runs, candidate launchers and other targets
// retain their own defaults, even if the caller has a working native home.
export const standardNativeIdentity =
  typeof __HACK_STANDARD_NATIVE__ === "string"
    ? __HACK_STANDARD_NATIVE__
    : undefined;

export const ENGINE_CONFIG_KEY = "runtime.engine";
export const ENGINE_VALUES = ["compose", "native"] as const;
export type RuntimeEngine = (typeof ENGINE_VALUES)[number];
export const STANDARD_REASONS = {
  eligible:
    "The installed native bundle matches and this host supports virtualization.",
  compose_data: "This project has Compose state. Keeping its data on Compose.",
  bundle_missing:
    "The matching native bundle is missing or incomplete. Using Compose.",
  vm_unavailable: "This host does not support virtualization. Using Compose.",
  vm_unverified: "Hack could not verify virtualization support. Using Compose.",
} as const;

export type EngineSelection = {
  readonly engine_reason?: keyof typeof STANDARD_REASONS;
  readonly engine: RuntimeEngine;
  readonly engine_source: "environment" | "project" | "global" | "default";
};

// Keep paths out of JSON, project environments and user-facing messages.
const bindings = new WeakMap<
  EngineSelection,
  {
    readonly binary: string;
    readonly home: string;
  }
>();

export function bindStandardNative(
  binary: string,
  home: string
): EngineSelection {
  const selection: EngineSelection = {
    engine: "native",
    engine_source: "default",
    engine_reason: "eligible",
  };
  bindings.set(selection, { binary, home });
  return selection;
}

export function standardNativeBinding() {
  return bindings.get(activeRuntimeEngine());
}

// A machine choice cannot stand in for evidence about a registered row.
export const inspectedProjectRoots = new WeakMap<EngineSelection, string>();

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
  readonly defaultEngine?: RuntimeEngine;
}): EngineSelection {
  const override = parseRuntimeEngine(opts.environment?.trim());
  if (override) {
    return { engine: override, engine_source: "environment" };
  }
  if (opts.project) {
    return { engine: opts.project, engine_source: "project" };
  }
  if (opts.global) {
    return { engine: opts.global, engine_source: "global" };
  }
  return { engine: opts.defaultEngine ?? "compose", engine_source: "default" };
}

// Keep the resolved selection local to one invocation, without exporting an
// environment override to tools or nested Hack commands run by a project.
export const runtimeEngineScope = new AsyncLocalStorage<EngineSelection>();

export function activeRuntimeEngine(): EngineSelection {
  return (
    runtimeEngineScope.getStore() ??
    selectRuntimeEngine({ environment: process.env.HACK_RUNTIME_BACKEND })
  );
}

export function activeEngineLabel(): string {
  const { engine, engine_source } = activeRuntimeEngine();
  const name = engine === "native" ? "Native (preview)" : "Compose";
  const source =
    engine_source === "environment" ? "HACK_RUNTIME_BACKEND" : engine_source;
  return `${name} (${source})`;
}

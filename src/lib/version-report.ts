import { resolve } from "node:path";
import { readGlobalConfig } from "./config.ts";
import {
  detectNativeDefaultAvailability,
  type NativeDefaultAvailability,
} from "./native-runtime-availability.ts";
import {
  ENGINE_CONFIG_KEY,
  type EngineSelectionReason,
  type EngineSource,
  parseRuntimeEngine,
  type RuntimeEngine,
  selectRuntimeEngine,
} from "./runtime-engine.ts";
import { detectHackInstall, type HackInstallState } from "./self-update.ts";

type PresentInstall = Extract<HackInstallState, { status: "present" }>;

/** Local identity of this running CLI, without PATH discovery or runtime probes. */
export async function buildVersionReport(opts: {
  readonly version: string;
  readonly executable: string;
  readonly compiled: boolean;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly availability?: NativeDefaultAvailability;
  readonly globalEngine?: RuntimeEngine;
  readonly readGlobalEngine?: () => Promise<unknown>;
}): Promise<{
  readonly version: string;
  readonly channel: "stable" | "next" | "prerelease";
  readonly install_kind: PresentInstall["kind"] | "source" | "unknown";
  readonly binary_path: string;
  readonly backend: RuntimeEngine;
  readonly engine: RuntimeEngine;
  readonly engine_source: EngineSource;
  readonly engine_reason: EngineSelectionReason;
}> {
  const binaryPath = resolve(opts.executable);
  const install = opts.compiled
    ? await detectHackInstall({ path: binaryPath })
    : null;
  let channel: "stable" | "next" | "prerelease" = "stable";
  if (opts.version.includes("-next.")) {
    channel = "next";
  } else if (opts.version.includes("-")) {
    channel = "prerelease";
  }
  const installKind = install?.status === "present" ? install.kind : "unknown";
  const env = opts.env ?? process.env;
  const environment = env.HACK_RUNTIME_BACKEND;
  const global =
    opts.globalEngine ??
    (parseRuntimeEngine(environment?.trim())
      ? undefined
      : parseRuntimeEngine(
          await (
            opts.readGlobalEngine ??
            (() => readGlobalConfig({ path: ENGINE_CONFIG_KEY }))
          )()
        ));
  const selection = selectRuntimeEngine({
    environment,
    global,
    availability:
      opts.availability ??
      detectNativeDefaultAvailability({ env, execPath: binaryPath }),
  });
  return {
    version: opts.version,
    channel,
    install_kind: opts.compiled ? installKind : "source",
    binary_path: binaryPath,
    backend: selection.engine,
    ...selection,
  };
}

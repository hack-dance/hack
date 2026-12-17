import { lstat, readdir, realpath } from "node:fs/promises";
import { dirname, join, relative } from "node:path";
import { resolveNativeHome } from "../backends/native-runtime-client.ts";
import { nativeVmmBackendEnvironment } from "../backends/native-vmm-backend.ts";
import { HackCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import type { ProjectInputSelection } from "../lib/project-input-selection.ts";
import {
  bindStandardNative,
  type EngineSelection,
  inspectedProjectRoots,
} from "../lib/runtime-engine.ts";
import {
  type StandardCapability,
  standardCapability,
  standardInstallation,
} from "../lib/standard-native-bundle.ts";
import type {
  ComposeEvidence,
  EngineProjectOptions,
} from "./compose-project-evidence.ts";

type NativeState = "clear" | "home_only" | "project" | "unknown";

async function directoryExists(path: string): Promise<boolean> {
  try {
    if ((await lstat(path)).isDirectory()) {
      return true;
    }
  } catch (error) {
    if (isRecord(error) && error.code === "ENOENT") {
      return false;
    }
  }
  throw new Error("Unverified directory.");
}

/** A down may remove the mapping while preserving persistent storage.
 * Count even an empty native run directory. Never open a writable store.
 * Native-format Compose generations are accounted for by the other reader. */
export async function observeNativeState(
  selected: ProjectInputSelection,
  home: string
): Promise<NativeState> {
  try {
    if (selected.kind !== "native" && selected.kind !== "legacy") {
      return "unknown";
    }
    const setup = await directoryExists(home);
    const directory =
      selected.kind === "native"
        ? dirname(selected.nativeFile)
        : join(selected.projectRoot, selected.composeDirectories[0] ?? "");
    const child = relative(
      await realpath(selected.projectRoot),
      await realpath(directory)
    );
    if (
      !(await directoryExists(directory)) ||
      (child !== ".hack" && child !== ".dev") ||
      (selected.kind === "legacy" && selected.composeDirectories.length !== 1)
    ) {
      return "unknown";
    }
    const internal = join(directory, ".internal");
    if (await directoryExists(internal)) {
      const names = (await readdir(internal)).map((name) => name.toLowerCase());
      if (
        names.some(
          (name) =>
            name.startsWith("native") && !name.startsWith("native-compose")
        )
      ) {
        return setup ? "project" : "unknown";
      }
    }
    return setup ? "home_only" : "clear";
  } catch {
    return "unknown";
  }
}

function refuse(message: string): never {
  throw new HackCliError({
    code: "E_COMPOSE_FAILED",
    message: `${message} Check the selected home and project, or choose runtime.engine explicitly. No engine was started.`,
  });
}

type ProjectReads = {
  readonly native: () => Promise<NativeState>;
  readonly compose: (
    fallback: "none" | "inspect" | "start"
  ) => Promise<ComposeEvidence>;
};

/** Called once, only for implicit standard installs. No dispatch or error
 * recovery callback is available to this decision. */
export async function chooseStandardEngine(opts: {
  readonly capability: StandardCapability;
  readonly home: string;
  readonly project?: ProjectReads;
  readonly starting: boolean;
}): Promise<EngineSelection> {
  const { capability, project } = opts;
  if (project) {
    const native = await project.native();
    const eligible = capability.kind === "eligible";
    if (native === "unknown" || (!eligible && native === "project")) {
      refuse(
        "Native state may need recovery. Hack cannot switch stores automatically."
      );
    }
    const fallback = opts.starting ? "start" : "inspect";
    const evidence = await project.compose(eligible ? "none" : fallback);
    if (evidence === "unknown") {
      refuse(
        eligible
          ? "Cannot determine whether this project has existing Compose data."
          : "Native is unavailable or unverified. Hack could not verify the selected Docker inventory or Compose v2."
      );
    }
    if (evidence === "present") {
      if (native === "project") {
        refuse("Both native and Compose state may exist for this checkout.");
      }
      return {
        engine: "compose",
        engine_source: "default",
        engine_reason: "compose_data",
      };
    }
    if (!eligible && native === "home_only") {
      refuse(
        "Native is unavailable and the existing native home may retain data."
      );
    }
  }
  return capability.kind === "eligible"
    ? bindStandardNative(capability.binary, opts.home)
    : {
        engine: "compose",
        engine_source: "default",
        engine_reason: capability.kind,
      };
}

export async function resolveStandardEngine(opts: {
  readonly identity: string;
  readonly selected?: ProjectInputSelection | null;
  readonly options?: EngineProjectOptions;
  readonly starting?: boolean;
  readonly onStandardBundle?: (available: boolean) => void;
}): Promise<EngineSelection> {
  const home = resolveNativeHome();
  const overrides = nativeVmmBackendEnvironment(["runtime"]);
  if (Object.keys(overrides).some((key) => key !== "HACK_NATIVE_VMM")) {
    refuse("Native component overrides require an explicit engine selection.");
  }
  const capability = await standardCapability(
    standardInstallation(opts.identity)
  );
  opts.onStandardBundle?.(capability.kind !== "bundle_missing");
  const selected = opts.selected;
  const starting = opts.starting === true;
  if (!selected || selected.kind === "none") {
    if (starting && capability.kind !== "eligible") {
      const { reachableCompose } = await import(
        "./compose-project-evidence.ts"
      );
      if (!(await reachableCompose(process.cwd(), {}).catch(() => false))) {
        refuse(
          "Native is unavailable or unverified and Docker with Compose v2 is unreachable."
        );
      }
    }
    return await chooseStandardEngine({ capability, home, starting });
  }
  const { observeComposeProject } = await import(
    "./compose-project-evidence.ts"
  );
  const selection = await chooseStandardEngine({
    capability,
    home,
    starting,
    project: {
      native: () => observeNativeState(selected, home),
      compose: (fallback) =>
        observeComposeProject(selected, opts.options ?? {}, fallback),
    },
  });
  inspectedProjectRoots.set(selection, selected.projectRoot);
  return selection;
}

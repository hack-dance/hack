import { realpath } from "node:fs/promises";
import { join } from "node:path";
import { withAuthoredDirectStatus } from "../backends/native-authored-project-run.ts";
import { resolveNativeRuntimeSelection } from "../backends/native-runtime-client.ts";
import { CliUsageError } from "../cli/command.ts";
import { currentLauncherCommand } from "./candidate-launcher.ts";
import { HackCliError } from "./cli-result.ts";
import { nativeAuthoredCommandEnvironment } from "./native-authored-command.ts";
import {
  type NativeAuthoredOpenTarget,
  nativeAuthoredOpenTarget,
} from "./native-authored-open.ts";
import { selectLegacyComposeAdoptedRoot } from "./native-compose-adoption-command.ts";
import {
  LegacyComposeAdoptedGenerationError,
  openLegacyComposeAdoptedGenerationStore,
} from "./native-compose-adoption-generation.ts";
import {
  NativeComposeNotStartedError,
  openNativeComposeGenerationStore,
} from "./native-compose-generation.ts";
import { isDirectoryModeRefusal } from "./native-compose-private-state.ts";
import { readNativeComposeRouteMetadata } from "./native-compose-route-owner.ts";
import {
  requireNativeComposeBackend,
  selectNativeComposeProject,
} from "./native-compose-selection.ts";
import type { NativeRoutingResolution } from "./native-routing-plan-protocol.ts";
import { activeRuntimeEngine } from "./runtime-engine.ts";

export type NativeComposeOpenOptions = {
  readonly cwd: string;
  readonly path?: string;
  readonly project?: string;
  readonly instance?: string;
  readonly target?: string;
  readonly prefer?: string;
};

function unsupported(): never {
  throw new HackCliError({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message:
      "Native open requires a saved routed generation and supports only its default or named route. Run hack up to save current routing intent. Values omitted.",
  });
}

// An absent store or an empty, settled receipt has no saved start.
// Neither case can supply an origin. Never infer one from the source file.
function notStarted(): never {
  throw new HackCliError({
    code: "E_CONFIG_INVALID",
    message: `This Compose instance has no saved start. From the project root, run HACK_RUNTIME_BACKEND=compose ${currentLauncherCommand(["up", "-d"])} with the same --branch if you selected one. Then retry open.`,
    detail: { reason: "not_started" },
  });
}

function invalidSavedRouting(error: unknown): never {
  if (error instanceof HackCliError || error instanceof CliUsageError) {
    throw error;
  }
  if (error instanceof NativeComposeNotStartedError) {
    return notStarted();
  }
  if (
    isDirectoryModeRefusal(error) ||
    (error instanceof LegacyComposeAdoptedGenerationError &&
      error.code === "E_LEGACY_ADOPTION_EDITED")
  ) {
    // Keep the folder and the chmod that fixes it, or the way out of an
    // edited adopted project file (HACK-2905); both are fixed text.
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: error.message,
    });
  }
  throw new HackCliError({
    code: "E_CONFIG_INVALID",
    message: "Saved native routing selection is invalid; values omitted.",
  });
}

function preferredOrigin(opts: {
  readonly origin: string;
  readonly alias?: string;
  readonly automatic: string;
  readonly preference: string;
}): string {
  if (opts.preference === "dev") {
    return opts.origin;
  }
  if (opts.preference === "alias") {
    if (!opts.alias) {
      throw new CliUsageError(
        "OAuth alias origin is unavailable in this saved native generation."
      );
    }
    return opts.alias;
  }
  return opts.automatic;
}

/**
 * `auto` without `--prefer` follows the saved preference; an explicit
 * `--prefer auto` overrides it and takes the OAuth alias when there is one,
 * as v4's `hack open --prefer auto` does.
 */
function automaticOrigin(opts: {
  readonly explicitAuto: boolean;
  readonly defaults: boolean;
  readonly alias?: string;
  readonly origin: string;
  readonly saved: string;
  readonly route: string;
}): string {
  if (opts.explicitAuto) {
    return opts.alias ?? opts.origin;
  }
  return opts.defaults ? opts.saved : opts.route;
}

/** Select only admitted saved origins; this does not assert that a stopped app is reachable. */
export function resolveNativeComposeOpenOrigin(opts: {
  readonly resolution: NativeRoutingResolution;
  readonly target?: string;
  readonly prefer?: string;
}): string {
  const preference = opts.prefer ?? "auto";
  if (!["auto", "alias", "dev"].includes(preference)) {
    throw new CliUsageError("--prefer must be 'auto', 'alias', or 'dev'");
  }
  const target = opts.target?.trim() ?? "";
  const route =
    target !== "" && Object.hasOwn(opts.resolution.routes, target)
      ? opts.resolution.routes[target]
      : null;
  const defaults = target === "" || (target === "www" && !route);
  if (!(defaults || route)) {
    return unsupported();
  }
  const origin = route?.origin ?? opts.resolution.project_origin;
  const aliases = route?.aliases ?? opts.resolution.aliases;
  // A derived OAuth origin that is the project origin itself makes the
  // route's own origin its OAuth origin (one host serving both).
  const shared =
    opts.resolution.oauth_alias === null &&
    opts.resolution.derived_oauth_alias === opts.resolution.project_origin;
  const declared =
    opts.resolution.oauth_alias &&
    Object.hasOwn(aliases, opts.resolution.oauth_alias)
      ? aliases[opts.resolution.oauth_alias]
      : undefined;
  const alias = declared ?? (shared ? origin : undefined);
  const automaticRouteOrigin =
    alias && opts.resolution.open_preference !== "dev" ? alias : origin;
  const selected = preferredOrigin({
    origin,
    alias,
    automatic: automaticOrigin({
      explicitAuto: opts.prefer === "auto",
      defaults,
      alias,
      origin,
      saved: opts.resolution.open_origin,
      route: automaticRouteOrigin,
    }),
    preference,
  });
  const declaredOrigins = Object.values(opts.resolution.routes).flatMap(
    (value) => [value.origin, ...Object.values(value.aliases)]
  );
  if (!declaredOrigins.includes(selected)) {
    return unsupported();
  }
  return selected;
}

export type NativeComposeOpenResult =
  | {
      readonly kind: "saved";
      readonly url: string;
    }
  | (NativeAuthoredOpenTarget & {
      readonly kind: "authored";
      readonly projectRoot: string;
      readonly instance?: string;
    });

/** A profiled service may not exist in the default plan. Select it from
 * the authenticated Direct record before resolving the user's open target.
 * The separate live read must still confirm the exact run and boot. */
async function openRun(projectRoot: string, instance?: string) {
  const runtime = resolveNativeRuntimeSelection();
  if (!runtime) {
    return;
  }
  return await withAuthoredDirectStatus(
    {
      projectRoot,
      projectDir: join(projectRoot, ".hack"),
      nativeHome: runtime.home,
      branch: instance ?? null,
    },
    async (run) => run
  );
}

/**
 * Select native inputs before legacy context/registration. On the Compose
 * backend, read the immutable saved routing report under its generation lease.
 * Retained routing also rechecks its original resource owner; neither of those
 * paths compiles, decrypts or invents a host.
 *
 * A native-format project on the native engine has no saved generation: its
 * address is resolved from its configuration and the machine's native HTTPS
 * port, whether or not it runs (HACK-3024, {@link nativeAuthoredOpenTarget}).
 * An adopted Compose project still needs the Compose backend.
 */
export async function tryNativeComposeOpenResult(
  input: NativeComposeOpenOptions
): Promise<NativeComposeOpenResult | null> {
  const opts = { ...input };
  const adopted = await selectLegacyComposeAdoptedRoot(opts);
  if (adopted) {
    requireNativeComposeBackend({ backend: activeRuntimeEngine().engine });
    if (opts.instance !== undefined) {
      return unsupported();
    }
    try {
      const store = await openLegacyComposeAdoptedGenerationStore({
        projectRoot: adopted,
        mode: "saved",
      });
      try {
        const generation = await store.loadActive();
        if (!generation) {
          return unsupported();
        }
        const url = await store.withLease({
          generation,
          run: (input) => {
            if (!(input.retainedRouting && input.routingResolution)) {
              return unsupported();
            }
            return Promise.resolve(
              resolveNativeComposeOpenOrigin({
                resolution: input.routingResolution,
                target: opts.target,
                prefer: opts.prefer,
              })
            );
          },
        });
        return { kind: "saved", url };
      } finally {
        await store.close();
      }
    } catch (error: unknown) {
      return invalidSavedRouting(error);
    }
  }
  const selected = await selectNativeComposeProject(opts);
  if (!selected) {
    return null;
  }
  if (activeRuntimeEngine().engine === "native") {
    const projectRoot = await realpath(selected.projectRoot);
    const target = await nativeAuthoredOpenTarget({
      // The root a start uses: machine settings are kept for that path.
      projectRoot,
      instance: opts.instance,
      target: opts.target,
      prefer: opts.prefer,
      env: nativeAuthoredCommandEnvironment(),
      run: await openRun(projectRoot, opts.instance).catch(() => undefined),
    });
    return {
      kind: "authored",
      ...target,
      projectRoot,
      ...(opts.instance === undefined ? {} : { instance: opts.instance }),
    };
  }
  requireNativeComposeBackend({ backend: activeRuntimeEngine().engine });
  try {
    const store = await openNativeComposeGenerationStore({
      projectRoot: selected.projectRoot,
      instance: opts.instance ?? null,
      mode: "saved",
    });
    try {
      const state = await store.loadCurrent();
      if (
        state.pending ||
        state.beforeHooksPending ||
        state.storageWitnessesPending
      ) {
        throw new HackCliError({
          code: "E_CONFIG_INVALID",
          message:
            "Native open cannot select an origin while saved effects are pending. Recover the instance first. Values omitted.",
        });
      }
      const generation = state.generation;
      if (!generation) {
        return notStarted();
      }
      const url = await store.withLease({
        generation,
        run: async () => {
          const document = await store.readGenerationDocument(generation);
          const metadata = readNativeComposeRouteMetadata({
            generationId: generation.generationId,
            document,
          });
          if (!metadata?.resolution) {
            throw new HackCliError({
              code: "E_NATIVE_PROJECT_UNSUPPORTED",
              message:
                "This Compose instance has no saved HTTP route. To open it, add a route under routes.http and start the same instance again.",
              detail: { reason: "no_http_route" },
            });
          }
          return resolveNativeComposeOpenOrigin({
            resolution: metadata.resolution,
            target: opts.target,
            prefer: opts.prefer,
          });
        },
      });
      return { kind: "saved", url };
    } finally {
      await store.close();
    }
  } catch (error: unknown) {
    return invalidSavedRouting(error);
  }
}

export async function tryNativeComposeOpen(
  input: NativeComposeOpenOptions
): Promise<string | null> {
  return (await tryNativeComposeOpenResult(input))?.url ?? null;
}

import { resolve } from "node:path";
import { nativeAuthoredImageFormRefusals } from "../backends/native-authored-images.ts";
import { resolveNativeHttpsSelection } from "../backends/native-project-settings.ts";
import {
  CliUsageError,
  defineCommand,
  defineOption,
  withHandler,
} from "../cli/command.ts";
import { resolveRequestedEnvName } from "../cli/env-selection.ts";
import { optBranch, optEnv, optJson, optPath } from "../cli/options.ts";
import {
  resolveCliEngine,
  selectEngineProject,
} from "../cli/runtime-engine-selection.ts";
import { HackCliError } from "../lib/cli-result.ts";
import {
  type NativeAuthoredImageRefusal,
  nativeAuthoredImageRefusalCode,
  nativeAuthoredImageRefusalDetail,
  nativeAuthoredImageValidationMessage,
} from "../lib/native-authored-image-references.ts";
import { nativeStartPreview } from "../lib/native-authored-start-admission.ts";
import { nativeComposeStartPreview } from "../lib/native-compose-render-refusal.ts";
import {
  compileNativeConfig,
  type NativeConfigCompileResult,
  NativeConfigCompilerError,
  type NativeConfigResolveResult,
  readNativeConfigInput,
} from "../lib/native-config-compiler.ts";
import { formatNativeConfigDiagnostic } from "../lib/native-config-diagnostics.ts";
import { validateNativeProject } from "../lib/native-project-validation.ts";
import {
  projectOriginSourceLine,
  unroutedDevHostLine,
} from "../lib/native-routing-plan-protocol.ts";
import { warnNativeSettingsNotApplied } from "../lib/native-settings-not-applied.ts";
import { readProjectConfigInDirectory } from "../lib/project.ts";
import { discoverProjectInputs } from "../lib/project-input-selection.ts";
import { validateConfigEditorStdin } from "./config-editor.ts";

const spec = defineCommand({
  name: "validate",
  summary: "Validate project configuration without starting workloads",
  group: "Project",
  description:
    "With --stdin and --json, checks a Compose config patch read from stdin. Otherwise checks the on-disk configuration and never reads stdin, using the matching bundled Rust compiler for native projects. Without --file, discovers a Compose or native project. Native validation resolves permitted worktree-local overlay and routing settings. --file validates only the explicit document. With the native engine selected, a selected workload image may be a name:tag, a registry host, a name@sha256: digest or a sha256: image ID (the first three are resolved when the project starts); any other form is refused by service and reference with native_image_reference, and an image with a pull_policy with native_image_pull_policy (error.images in --json), and a native-format project whose routes are not the one shape the native engine serves, that sets open, or whose route needs native HTTPS that is not configured on this machine, is reported as not starting on the native engine yet (native_start in --json). With the Compose backend selected, a native-format project with an http or tcp readiness check is reported as not starting there yet, naming the service (compose_start in --json). Neither mode decrypts env secrets, writes state, or starts workloads.",
  options: [
    defineOption({
      name: "file",
      type: "string",
      long: "--file",
      valueHint: "<path>",
      description:
        "Validate only this native project JSON file, without discovery or local overrides",
    } as const),
    defineOption({
      name: "profile",
      type: "string",
      long: "--profile",
      valueHint: "<names>",
      description: "Comma-separated declared native profiles",
    } as const),
    defineOption({
      name: "domain",
      type: "string",
      long: "--domain",
      valueHint: "<suffix>",
      description: "Select the generated native routing domain suffix",
    } as const),
    defineOption({
      name: "stdin",
      type: "boolean",
      long: "--stdin",
      description:
        "Read a JSON Compose config patch from stdin and check it (requires --json; not with --file, --profile or --domain)",
    } as const),
    optPath,
    optBranch,
    optEnv,
    optJson,
  ],
  positionals: [],
  subcommands: [],
} as const);

export const configValidateCommand = withHandler(
  spec,
  async ({ ctx, args }) => {
    const file = args.options.file;
    if (args.options.stdin) {
      return await validatePatchFromStdin(ctx.cwd, args.options);
    }
    if (args.options.branch !== undefined) {
      throw new CliUsageError(
        "--branch requires --stdin with a JSON config patch on stdin."
      );
    }
    if (file !== undefined && !file.trim()) {
      throw new CliUsageError("Native file paths must not be empty.");
    }
    if (
      file !== undefined &&
      (args.options.path !== undefined ||
        args.options.env !== undefined ||
        args.options.domain !== undefined)
    ) {
      throw new CliUsageError(
        "--file validates one document and cannot be combined with --path or --env or --domain."
      );
    }
    const profiles = args.options.profile
      ?.split(",")
      .map((name) => name.trim());
    if (profiles?.some((name) => name.length === 0)) {
      throw new CliUsageError("Native profile names must not be empty.");
    }
    const explicitOverlay = resolveRequestedEnvName({
      envOption: args.options.env,
    });
    const controller = new AbortController();
    const cancel = () => controller.abort();
    process.once("SIGINT", cancel);
    process.once("SIGTERM", cancel);
    try {
      const startDir = resolve(ctx.cwd, args.options.path ?? ".");
      if (
        file === undefined &&
        (await validateComposeConfiguration(
          startDir,
          args.options.json === true
        ))
      ) {
        return 0;
      }
      const result =
        file === undefined
          ? await validateNativeProject({
              startDir: resolve(ctx.cwd, args.options.path ?? "."),
              profiles,
              explicitDomain: args.options.domain,
              explicitOverlay,
              signal: controller.signal,
            })
          : await compileNativeConfig({
              input: await readNativeConfigInput({
                path: resolve(ctx.cwd, file),
              }),
              profiles,
              signal: controller.signal,
            });
      const engine = result.ok
        ? await validatedEngine({ file, startDir })
        : undefined;
      // HACK-3008: on the native engine a tag, a registry host and a
      // repository digest are resolved when the project starts. Only a
      // reference whose form `hack up` refuses, or an image with a
      // pull_policy, is refused here, by name.
      if (result.ok && engine === "native") {
        await refuseNativeImageForms({
          plan: result.plan,
          projectRoot: startDir,
          signal: controller.signal,
        });
      }
      reportValidation({
        result,
        engine,
        json: args.options.json === true,
        https:
          result.ok && engine === "native" && file === undefined
            ? await nativeHttpsConfigured({ plan: result.plan, startDir })
            : undefined,
      });
      await reportSettingsNotApplied({
        report: result.ok && file === undefined && !args.options.json,
        startDir,
        engine,
      });
      return result.ok ? 0 : 1;
    } catch (error: unknown) {
      const failure =
        error instanceof NativeConfigCompilerError ||
        error instanceof HackCliError
          ? error
          : new NativeConfigCompilerError(
              "E_COMPILER_REQUEST",
              "Native configuration validation failed."
            );
      if (args.options.json) {
        process.stdout.write(`${failureJson(failure)}\n`);
      } else {
        process.stderr.write(`${failure.code}: ${failure.message}\n`);
      }
      return 1;
    } finally {
      process.removeListener("SIGINT", cancel);
      process.removeListener("SIGTERM", cancel);
    }
  }
);

/**
 * A native-format project whose image `hack up` on the native engine refuses
 * before it starts anything: a reference form, or a `pull_policy`
 * (HACK-3008). The code is the first refusal's. `--json` adds `error.images`, one
 * `{ workloads, reference, code, reason }` entry per reference, the list
 * `hack up --json` gives in `error.detail.images`.
 */
class NativeImageReferenceError extends NativeConfigCompilerError {
  readonly images: readonly NativeAuthoredImageRefusal[];
  constructor(images: readonly NativeAuthoredImageRefusal[]) {
    super(
      nativeAuthoredImageRefusalCode(images),
      nativeAuthoredImageValidationMessage(images)
    );
    this.images = images;
  }
}

/** Refuse, by name, each image `hack up` refuses before it starts anything. */
async function refuseNativeImageForms(
  opts: Parameters<typeof nativeAuthoredImageFormRefusals>[0]
): Promise<void> {
  const images = await nativeAuthoredImageFormRefusals(opts);
  if (images.length > 0) {
    throw new NativeImageReferenceError(images);
  }
}

/** The `--json` line of a failed validation. */
function failureJson(failure: {
  readonly code: string;
  readonly message: string;
}): string {
  return JSON.stringify({
    transport_version: 1,
    ok: false,
    error: {
      code: failure.code,
      message: failure.message,
      ...(failure instanceof NativeImageReferenceError
        ? nativeAuthoredImageRefusalDetail(failure.images)
        : {}),
    },
  });
}

/** The engine the validated project runs on: its selection, or the machine's for --file. */
export async function validatedEngine(opts: {
  readonly file: string | undefined;
  readonly startDir: string;
}): Promise<string | undefined> {
  if (opts.file !== undefined) {
    // No project is discovered for --file: the environment, then the global
    // selection, as `hack up` resolves them outside a project.
    return (await resolveCliEngine({})).engine;
  }
  return (
    await resolveCliEngine({
      selectProject: () => selectEngineProject({ cwd: opts.startDir }),
    })
  ).engine;
}

/** Settings the discovered native-format project sets but does not apply yet. */
async function reportSettingsNotApplied(opts: {
  /** Only after a successful human-readable validation of a discovered project. */
  readonly report: boolean;
  readonly startDir: string;
  readonly engine: string | undefined;
}): Promise<void> {
  if (!opts.report) {
    return;
  }
  const selected = await discoverProjectInputs({
    startDir: opts.startDir,
  }).catch(() => null);
  if (selected?.kind !== "native") {
    return;
  }
  await warnNativeSettingsNotApplied({
    projectRoot: selected.projectRoot,
    backend: opts.engine === "native" ? "native" : "compose",
    warn: (line) => process.stdout.write(`${line}\n`),
  });
}

/**
 * Patch mode reads stdin only when asked with --stdin (HACK-2899): an
 * inherited open pipe or socket that never sends EOF must not hang a plain
 * validation.
 */
async function validatePatchFromStdin(
  cwd: string,
  options: {
    readonly json?: boolean;
    readonly file?: string;
    readonly profile?: string;
    readonly domain?: string;
    readonly path?: string;
    readonly env?: string;
    readonly branch?: string;
  }
): Promise<number> {
  if (!options.json) {
    throw new CliUsageError("--stdin requires --json.");
  }
  if (
    options.file !== undefined ||
    options.profile !== undefined ||
    options.domain !== undefined
  ) {
    throw new CliUsageError(
      "--stdin checks a Compose config patch and cannot be combined with --file, --profile or --domain."
    );
  }
  return await validateConfigEditorStdin({
    cwd,
    path: options.path,
    env: options.env,
    branch: options.branch,
  });
}

async function validateComposeConfiguration(
  startDir: string,
  json: boolean
): Promise<boolean> {
  const inputs = await discoverProjectInputs({ startDir });
  const directory = inputs?.composeDirectories[0];
  if (inputs?.kind !== "legacy" || !directory) {
    return false;
  }
  const config = await readProjectConfigInDirectory(
    resolve(inputs.projectRoot, directory)
  );
  if (config.prerequisites?.error) {
    throw config.prerequisites.error;
  }
  if (config.parseError) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: config.parseError,
    });
  }
  process.stdout.write(
    json
      ? `${JSON.stringify({ transport_version: 1, ok: true, kind: "compose" })}\n`
      : "Compose project configuration is valid.\n"
  );
  return true;
}

/**
 * HACK-2960: whether this machine has native HTTPS configured for the project
 * (the environment, the machine settings, then the setup Caddy, as `hack up`
 * selects it). A routed native-format project does not start without it.
 * Undefined when the project has no name to look settings up by or the
 * settings cannot be read: an unknown fact is not reported.
 */
async function nativeHttpsConfigured(opts: {
  readonly plan: unknown;
  readonly startDir: string;
}): Promise<boolean | undefined> {
  const name =
    typeof opts.plan === "object" && opts.plan !== null && "name" in opts.plan
      ? opts.plan.name
      : undefined;
  if (typeof name !== "string") {
    return;
  }
  try {
    // Machine settings are granted to the project's own root, not to the
    // directory the command was run in: validate from a subdirectory must
    // answer as validate from the root, and as `hack up`, does.
    const project = await discoverProjectInputs({ startDir: opts.startDir });
    if (project === null) {
      return;
    }
    return (
      (await resolveNativeHttpsSelection({
        env: process.env,
        projectName: name,
        projectRoot: project.projectRoot,
      })) !== undefined
    );
  } catch {
    return;
  }
}

/**
 * Print the validation result. HACK-2908: with the native engine selected it
 * also says, before `hack up`, that the engine will refuse this valid
 * configuration and why (`native_start` in JSON, one line in text).
 */
function reportValidation(opts: {
  readonly result: NativeConfigCompileResult | NativeConfigResolveResult;
  readonly engine: string | undefined;
  readonly json: boolean;
  /** Whether native HTTPS is configured here; undefined when not known. */
  readonly https: boolean | undefined;
}): void {
  const nativeStart =
    opts.result.ok && opts.engine === "native"
      ? nativeStartPreview(
          opts.result.plan,
          "routing_resolution" in opts.result
            ? opts.result.routing_resolution
            : undefined,
          opts.https === undefined ? {} : { https: opts.https }
        )
      : undefined;
  // HACK-3015: on the Compose backend, what `hack up` refuses there.
  const composeStart =
    opts.result.ok && opts.engine !== "native"
      ? nativeComposeStartPreview(opts.result.plan)
      : undefined;
  renderValidationResult({
    result: opts.result,
    json: opts.json,
    jsonExtra: {
      ...(nativeStart ? { native_start: nativeStart } : {}),
      ...(composeStart ? { compose_start: composeStart } : {}),
    },
  });
  for (const preview of [nativeStart, composeStart]) {
    if (preview && !opts.json) {
      process.stdout.write(`${preview.message}\n`);
    }
  }
}

function renderValidationResult(opts: {
  readonly result: NativeConfigCompileResult | NativeConfigResolveResult;
  readonly json: boolean;
  /** Fields added to the printed JSON result, such as `native_start`. */
  readonly jsonExtra?: Readonly<Record<string, unknown>>;
}): void {
  const result = opts.result;
  if (opts.json) {
    process.stdout.write(
      `${JSON.stringify({ ...result, ...opts.jsonExtra }, null, 2)}\n`
    );
  } else if (result.ok) {
    process.stdout.write(
      `Native configuration is valid. Semantic hash: ${result.semantic_hash}\n`
    );
    if ("local_resolution" in result) {
      const local = result.local_resolution;
      process.stdout.write(
        `Selected env: ${local.overlay ?? "base"} (${local.origin}). Local resolution hash: ${local.resolution_hash}\n`
      );
    }
    if ("routing_resolution" in result && result.routing_resolution) {
      const routing = result.routing_resolution;
      process.stdout.write(
        `Routing preview: ${routing.open_origin}. Domain: ${routing.domain} (${routing.domain_origin}). DNS and TLS are not checked.\n`
      );
      const source = projectOriginSourceLine(routing);
      if (source) {
        process.stdout.write(`${source}\n`);
      }
    } else {
      const unrouted = unroutedDevHostLine(result.plan);
      if (unrouted) {
        process.stdout.write(`${unrouted}\n`);
      }
    }
  } else {
    for (const diagnostic of result.diagnostics) {
      process.stderr.write(`${formatNativeConfigDiagnostic(diagnostic)}\n`);
    }
  }
}

import { basename, relative } from "node:path";
import YAML from "yaml";
import {
  HACK_PROJECT_DIR_PRIMARY,
  PROJECT_CONFIG_FILENAME,
} from "../constants.ts";
import { currentLauncherCommand } from "../lib/candidate-launcher.ts";
import { HackCliError } from "../lib/cli-result.ts";
import { pathExists, readTextFile } from "../lib/fs.ts";
import { isRecord } from "../lib/guards.ts";
import {
  NativeConfigCompilerError,
  resolveNativeConfig,
} from "../lib/native-config-compiler.ts";
import {
  discoverProjectInputs,
  inspectProjectInputsAtRoot,
} from "../lib/project-input-selection.ts";
import {
  INIT_DEFAULT_SERVICE_IMAGE,
  type InitComposeBackend,
} from "./compose.ts";
import {
  type BackingServiceDetection,
  findExistingComposeFiles,
  type InitDiscoveryFinding,
} from "./validation.ts";

/**
 * What `hack init` writes for the services it found. `native` is the default:
 * one `.hack/hack.config.json` in the native format, with no Compose file.
 * `compose` (`hack init --compose`, legacy) writes `.hack/docker-compose.yml`
 * beside a settings-only `.hack/hack.config.json`.
 */
export type InitScaffoldFormat = "compose" | "native";

const NATIVE_CONFIG_PATH = `${HACK_PROJECT_DIR_PRIMARY}/${PROJECT_CONFIG_FILENAME}`;

/** A Compose service field that the native format has no way to write. */
export type NativeInexpressibleComposeField = {
  /** Compose file name at the repository root. */
  readonly file: string;
  readonly service: string;
  readonly field: "ports" | "env_file" | "build.args";
};

/** What {@link findNativeInexpressibleComposeFields} read. */
export type NativeComposeFieldScan = {
  readonly fields: readonly NativeInexpressibleComposeField[];
  /** Root Compose file names that are not a YAML mapping, so were not checked. */
  readonly unreadable: readonly string[];
};

function isSet(value: unknown): boolean {
  if (value === undefined || value === null) {
    return false;
  }
  if (Array.isArray(value)) {
    return value.length > 0;
  }
  return !isRecord(value) || Object.keys(value).length > 0;
}

function inexpressibleFieldsOfService(
  service: unknown
): readonly NativeInexpressibleComposeField["field"][] {
  if (!isRecord(service)) {
    return [];
  }
  const fields: NativeInexpressibleComposeField["field"][] = [];
  if (isSet(service.ports)) {
    fields.push("ports");
  }
  if (isSet(service.env_file)) {
    fields.push("env_file");
  }
  if (isRecord(service.build) && isSet(service.build.args)) {
    fields.push("build.args");
  }
  return fields;
}

/**
 * Reads the repository-root Compose files (the ones `hack init` reports as
 * existing) and lists each service field the native format cannot express:
 * published `ports`, `env_file` and build `args`, whether written on the
 * service or inherited through an anchor or merge key. Read-only. A file that
 * is not a YAML mapping is named in `unreadable` instead of being treated as
 * clean.
 */
export async function findNativeInexpressibleComposeFields(opts: {
  readonly repoRoot: string;
}): Promise<NativeComposeFieldScan> {
  const fields: NativeInexpressibleComposeField[] = [];
  const unreadable: string[] = [];
  for (const path of await findExistingComposeFiles(opts)) {
    const file = basename(path);
    let parsed: unknown;
    try {
      // Compose resolves YAML merge keys (`<<: *defaults`), which the yaml
      // library leaves off by default; a field a service inherits from an
      // extension anchor counts as set on that service.
      parsed = YAML.parse((await readTextFile(path)) ?? "", { merge: true });
    } catch {
      unreadable.push(file);
      continue;
    }
    if (!isRecord(parsed)) {
      unreadable.push(file);
      continue;
    }
    const services = isRecord(parsed.services) ? parsed.services : {};
    for (const [service, definition] of Object.entries(services)) {
      for (const field of inexpressibleFieldsOfService(definition)) {
        fields.push({ file, service, field });
      }
    }
  }
  return { fields, unreadable };
}

/**
 * Refusal for `hack init` beside a Compose file that uses a field the native
 * format cannot express. Names every file, service and field, grouped by file.
 */
export function nativeInitComposeRefusal(opts: {
  readonly fields: readonly NativeInexpressibleComposeField[];
}): HackCliError {
  const byFile = new Map<string, string[]>();
  for (const { file, service, field } of opts.fields) {
    const named = byFile.get(file) ?? [];
    named.push(`services.${service}.${field}`);
    byFile.set(file, named);
  }
  const named = [...byFile]
    .map(([file, fields]) => `${file}: ${fields.join(", ")}`)
    .join("; ");
  return new HackCliError({
    code: "E_USAGE",
    message: [
      "hack init wrote nothing: an existing Compose file sets fields the native format cannot express.",
      `${named}.`,
      "A native-format project could not carry those services over as written.",
      "Run hack init --compose for the Compose format.",
      "To use the native format anyway, remove those fields or move the file aside, then rerun.",
    ].join(" "),
  });
}

/**
 * `hack init` run again in a project it already wrote (or under one): refuse
 * with what to do next, before the legacy-format guard answers with a message
 * about a format this command was not asked for.
 *
 * Only a native-format root is refused here. Every other shape is left to the
 * guards that follow.
 *
 * @throws HackCliError `E_PROJECT_EXISTS`; nothing was written.
 */
export async function assertNativeInitNotAlreadyNative(opts: {
  readonly startDir: string;
  /** Renders a command for the launcher the user ran. */
  readonly command?: (args: readonly string[]) => string;
}): Promise<void> {
  const selected = await discoverProjectInputs({ startDir: opts.startDir });
  if (selected?.kind !== "native") {
    return;
  }
  const command = opts.command ?? currentLauncherCommand;
  const file = relative(selected.projectRoot, selected.nativeFile);
  const dir = `${HACK_PROJECT_DIR_PRIMARY}/`;
  throw new HackCliError({
    code: "E_PROJECT_EXISTS",
    message: [
      `This project already has a native-format project file (${file}); nothing was written.`,
      `Next: ${command(["config", "validate"])} && ${command(["up", "--detach"])} && ${command(["open"])}.`,
      `To scaffold again from scratch, move ${dir} aside yourself, then rerun ${command(["init"])}.`,
    ].join(" "),
  });
}

/**
 * `hack init` writes a new project only. It refuses when `.hack/` exists or
 * the root already holds any Hack project input, so it can neither overwrite a
 * project nor leave a native file beside legacy ones.
 *
 * @throws HackCliError `E_PROJECT_EXISTS`; nothing was written.
 */
export async function assertNativeInitTargetEmpty(opts: {
  readonly repoRoot: string;
  readonly hackDir: string;
}): Promise<void> {
  const selection = await inspectProjectInputsAtRoot({
    projectRoot: opts.repoRoot,
  });
  if (selection.kind === "none" && !(await pathExists(opts.hackDir))) {
    return;
  }
  const dir = `${HACK_PROJECT_DIR_PRIMARY}/`;
  throw new HackCliError({
    code: "E_PROJECT_EXISTS",
    message: [
      "This project is already initialized; nothing was written.",
      `hack init writes a new project and never converts or overwrites an existing ${dir}.`,
      "hack config import --dry-run previews a conversion of a Compose-format project.",
      `To scaffold again from scratch, move ${dir} aside yourself, then rerun hack init.`,
    ].join(" "),
  });
}

/**
 * Preconditions for `hack init`, checked before any prompt or write: an empty
 * target ({@link assertNativeInitTargetEmpty}) and no existing Compose file
 * that uses a field the native format cannot express.
 *
 * @returns Root Compose file names that could not be checked.
 */
export async function assertNativeInitPreconditions(opts: {
  readonly repoRoot: string;
  readonly hackDir: string;
}): Promise<{ readonly unreadable: readonly string[] }> {
  await assertNativeInitTargetEmpty(opts);
  const scan = await findNativeInexpressibleComposeFields(opts);
  if (scan.fields.length > 0) {
    throw nativeInitComposeRefusal({ fields: scan.fields });
  }
  return { unreadable: scan.unreadable };
}

/** One line for a root Compose file the native check could not read. */
export function nativeInitUncheckedComposeNotice(file: string): string {
  return `${file} could not be read as a Compose file, so it was not checked for fields the native format cannot express (ports, env_file, build args).`;
}

function topLevelKeys(config: string): readonly string[] {
  try {
    const parsed: unknown = JSON.parse(config);
    return isRecord(parsed) ? Object.keys(parsed) : [];
  } catch {
    return [];
  }
}

/** Whether the rendered project file has any HTTP route. */
export function nativeInitConfigIsRouted(config: string): boolean {
  return topLevelKeys(config).includes("routes");
}

/** Whether the compiler plans routing for the file: it has `routes` or `open`. */
function nativeInitConfigPlansRouting(config: string): boolean {
  const keys = topLevelKeys(config);
  return keys.includes("routes") || keys.includes("open");
}

/**
 * Runs the rendered project file through the bundled config compiler, the
 * same check as `hack config validate`, so init never writes a file that
 * validation then refuses (a service name or dev host typed at a prompt can
 * be outside the native rules).
 *
 * @throws HackCliError `E_CONFIG_INVALID` with the compiler's diagnostics, or
 *   naming the compiler failure when the check could not run. Nothing was
 *   written in either case.
 */
export async function assertNativeInitConfigAccepted(opts: {
  readonly config: string;
}): Promise<void> {
  let result: Awaited<ReturnType<typeof resolveNativeConfig>>;
  try {
    result = await resolveNativeConfig({
      input: new TextEncoder().encode(opts.config),
      // As `hack config validate` does: routing is planned only for a file
      // that asks for it.
      requireRoutingPlanning: nativeInitConfigPlansRouting(opts.config),
    });
  } catch (error: unknown) {
    if (error instanceof NativeConfigCompilerError) {
      throw new HackCliError({
        code: "E_CONFIG_INVALID",
        message: `hack init wrote nothing: the config compiler could not check the project file (${error.code}: ${error.message}).`,
      });
    }
    throw error;
  }
  if (result.ok) {
    return;
  }
  const diagnostics = result.diagnostics
    .map((d) => `${d.pointer || "/"}: ${d.code}: ${d.message}`)
    .join("; ");
  throw new HackCliError({
    code: "E_CONFIG_INVALID",
    message: `hack init wrote nothing: the project file would not pass hack config validate. ${diagnostics}`,
  });
}

/**
 * Backing-service detections as findings. The Compose scaffold carries them
 * as header comments; the native file is JSON and has none, so `hack init`
 * reports them instead.
 */
export function buildBackingServiceFindings(opts: {
  readonly detections: readonly BackingServiceDetection[];
}): readonly InitDiscoveryFinding[] {
  return opts.detections.map((detection) => ({
    kind: "backing-service" as const,
    serviceKind: detection.kind,
    evidence: detection.evidence,
    alreadyContainerized: detection.alreadyContainerized,
  }));
}

/**
 * Follow-up commands `hack init` prints. On Compose, routes need the global
 * proxy to be running first; on the native engine, routes use the native HTTPS
 * frontend (`hack doctor --browser-url` checks it). A project with no HTTP
 * route has nothing to open, so its steps end with `hack ps`.
 */
export function initNativeNextSteps(opts: {
  readonly devHost: string;
  /** Whether the project file has an HTTP route (default true). */
  readonly routed?: boolean;
  /** Active runtime engine (default `compose`). */
  readonly backend?: InitComposeBackend;
  /** Renders a command for the launcher the user ran. */
  readonly command?: (args: readonly string[]) => string;
}): {
  readonly commands: readonly string[];
  readonly autoCommand: string;
  readonly routing: string;
} {
  const command = opts.command ?? currentLauncherCommand;
  const validate = command(["config", "validate"]);
  const up = command(["up", "--detach"]);
  const open = command(["open"]);
  const share =
    opts.backend === "native"
      ? `\nNative shares this checkout read-only, including ignored files. To allow it for one start, run HACK_NATIVE_SHARED_SOURCE=1 ${up}.`
      : "";
  if (opts.routed === false) {
    const ps = command(["ps"]);
    return {
      commands: [validate, up, ps],
      autoCommand: `${validate} && ${up} && ${ps}`,
      routing: `No service has an HTTP route, so there is nothing to open yet; add one under routes.http in ${NATIVE_CONFIG_PATH} to serve a service at ${opts.devHost}.${share}`,
    };
  }
  const routing =
    opts.backend === "native"
      ? `Routes for ${opts.devHost} use the Native HTTPS frontend. Check it with ${command(["doctor"])} --browser-url https://${opts.devHost}.${share}`
      : `Routes for ${opts.devHost} go through the global proxy, which must be running before ${up}; ${command(["global", "install"])} sets it up (needs sudo).`;
  return {
    commands: [validate, up, open],
    autoCommand: `${validate} && ${up} && ${open}`,
    routing,
  };
}

/** What a native placeholder scaffold is and what to change, in one sentence. */
export function nativeInitPlaceholderNotice(): string {
  return `No runnable service was found in this repository, so ${NATIVE_CONFIG_PATH} has a placeholder service "app" (a Bun image running "bun run dev"). Set its image and command to how this project starts before hack up --detach.`;
}

/** `.hack/README.md` for a native-format project. */
export function renderNativeHackFolderReadme(opts: {
  readonly devHost: string;
  /** OAuth-safe alias host, when the project enables one. */
  readonly oauthAliasHost?: string | null;
  /** Whether the project file has an HTTP route (default true). */
  readonly routed?: boolean;
  /** Active runtime engine (default `compose`). */
  readonly backend?: InitComposeBackend;
}): string {
  const sourceAccess = opts.backend === "native" ? "read-only" : "read-write";
  const example = {
    services: {
      api: {
        image: INIT_DEFAULT_SERVICE_IMAGE,
        working_directory: "/app",
        command: { shell: "bun run dev -- --port 4000 --host 0.0.0.0" },
        mounts: [{ source: ".", target: "/app", access: sourceAccess }],
      },
    },
    routes: {
      http: { api: { service: "api", port: 4000, hostname: "api" } },
    },
  };
  return [
    "# hack local dev",
    "",
    "This repo is configured for the `hack` local-dev platform.",
    "",
    `\`${NATIVE_CONFIG_PATH}\` is the project file, in the native format`,
    '(`"schema_version": 1`). It holds the project name, the dev host, the services',
    "and their HTTP routes. There is no Compose file.",
    "",
    "## Commands",
    "",
    "```bash",
    "hack config validate   # check the project file; starts nothing",
    "hack up                # start every service and follow logs (Ctrl-C stops)",
    "hack up --detach       # start every service in the background",
    "hack open              # open the primary route",
    "hack ps                # list the services",
    "hack logs              # read service output",
    "hack down              # stop the project",
    "```",
    "",
    ...(opts.backend === "native"
      ? [
          "Native mounts the checkout read-only, including ignored files. Only share it",
          "with services you trust. To grant access for one start, run",
          "`HACK_NATIVE_SHARED_SOURCE=1 hack up --detach`.",
          "",
          "HTTP routes use the Native HTTPS frontend.",
        ]
      : [
          "Routes go through the global proxy, which `hack global install` sets up",
          "(needs sudo).",
        ]),
    "",
    "## Hostnames",
    "",
    ...(opts.routed === false
      ? [
          "No service has an HTTP route yet, so nothing is served and `hack open` has",
          "nothing to open. Once `routes.http` has an entry:",
          "",
        ]
      : []),
    `- Primary app: https://${opts.devHost}`,
    `- Other routes: https://<hostname>.${opts.devHost} (e.g. api.${opts.devHost})`,
    ...(opts.oauthAliasHost
      ? [
          "",
          "OAuth note:",
          `- OAuth-safe alias (public suffix): https://${opts.oauthAliasHost}`,
          `- OAuth-safe subdomains: https://<hostname>.${opts.oauthAliasHost} (e.g. api.${opts.oauthAliasHost})`,
        ]
      : []),
    "",
    'A route with `"hostname": "project"` is served at the dev host itself. Any other',
    "hostname is a subdomain of the dev host.",
    "",
    "## Adding a service",
    "",
    "Add an entry under `services`, and one under `routes.http` when it serves HTTP:",
    "",
    "```json",
    JSON.stringify(example, null, 2),
    "```",
    "",
    "Run `hack config validate` after each edit.",
    "",
    "## Not in this format",
    "",
    "Compose `ports`, `env_file` and build `args` have no equivalent in this format.",
    "HTTP services are reached through `routes.http`.",
    "",
  ].join("\n");
}

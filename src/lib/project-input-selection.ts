import { constants } from "node:fs";
import { type FileHandle, lstat, open } from "node:fs/promises";
import { basename, dirname, resolve } from "node:path";
import {
  HACK_PROJECT_DIR_LEGACY,
  HACK_PROJECT_DIR_PRIMARY,
  PROJECT_COMPOSE_FILENAME,
  PROJECT_CONFIG_FILENAME,
  PROJECT_CONFIG_LEGACY_FILENAME,
} from "../constants.ts";
import { HackCliError } from "./cli-result.ts";
import { isRecord } from "./guards.ts";
import { assertLegacyComposeAdoptionSelectionStable } from "./native-compose-adoption-marker.ts";
import {
  attachValueFreeDiagnostic,
  readValueFreeDiagnostic,
  valueFreeErrorDiagnostic,
} from "./value-free-diagnostic.ts";

export const NATIVE_PROJECT_FILENAME = "hack.project.json";
/**
 * The single project file name. It is native when its JSON object has an own
 * `schema_version` key, and legacy otherwise (including when it is not valid
 * JSON or not a regular file), so legacy projects keep their behavior.
 */
export const NATIVE_CONFIG_FILENAME = PROJECT_CONFIG_FILENAME;
/** Names a native project file may have, in selection order. */
export const NATIVE_PROJECT_FILENAMES = [
  NATIVE_PROJECT_FILENAME,
  NATIVE_CONFIG_FILENAME,
] as const;
export type NativeProjectFilename = (typeof NATIVE_PROJECT_FILENAMES)[number];
type ProjectDirName =
  | typeof HACK_PROJECT_DIR_PRIMARY
  | typeof HACK_PROJECT_DIR_LEGACY;
const PROJECT_DIRECTORIES = [
  HACK_PROJECT_DIR_PRIMARY,
  HACK_PROJECT_DIR_LEGACY,
] as const;
const LEGACY_FILES = [
  PROJECT_COMPOSE_FILENAME,
  PROJECT_CONFIG_FILENAME,
  PROJECT_CONFIG_LEGACY_FILENAME,
] as const;

export interface ProjectInputSelection {
  readonly kind: "none" | "legacy" | "native" | "conflict";
  readonly projectRoot: string;
  /**
   * The selected native file: `.hack/hack.project.json` when present,
   * otherwise a native `.hack/hack.config.json`, otherwise the
   * `hack.project.json` path (absent).
   */
  readonly nativeFile: string;
  readonly legacyFiles: readonly string[];
  readonly composeDirectories: readonly ProjectDirName[];
}

/** Stable refusal before native input can be interpreted by a legacy reader or writer. */
export class ProjectInputSelectionError extends HackCliError {
  override readonly code:
    | "E_NATIVE_PROJECT_CONFLICT"
    | "E_NATIVE_PROJECT_UNSUPPORTED";

  constructor(kind: "native" | "conflict") {
    const code =
      kind === "conflict"
        ? "E_NATIVE_PROJECT_CONFLICT"
        : "E_NATIVE_PROJECT_UNSUPPORTED";
    super({
      code,
      message:
        kind === "conflict"
          ? `${code}: A native project file (.hack/hack.project.json, or .hack/hack.config.json with schema_version) and other Hack project inputs coexist. Keep one project file and reconcile the rest before using project commands; no input was changed.`
          : `${code}: A native project file (.hack/hack.project.json, or .hack/hack.config.json with schema_version) marks this project. This command reads only the legacy format. Use hack config validate for the native file.`,
    });
    this.name = "ProjectInputSelectionError";
    this.code = code;
  }
}

const DEFAULT_DIAGNOSTIC = "ProjectInputAccessError";

/**
 * Stable, value-free refusal when a project input's presence cannot be
 * checked (for example a file where `.dev` belongs, or a project directory the
 * caller cannot search). Only ENOENT means absence, so the guard refuses
 * rather than guessing. `access` classifies the fault without its OS message,
 * which carries the absolute path and is therefore never kept.
 *
 * The fault itself is kept only as a value-free diagnostic: the class name and
 * errno code of the underlying error (for example `Error:ENOTDIR`), never its
 * message or path. It is a non-enumerable own property rather than `cause`,
 * so envelopes, printed errors and serializers stay unchanged. Read it with
 * {@link projectInputAccessDiagnostic}.
 */
export class ProjectInputAccessError extends HackCliError {
  readonly access: "permission" | "unreadable";

  constructor(
    access: "permission" | "unreadable",
    diagnostic: string = DEFAULT_DIAGNOSTIC
  ) {
    super({
      code: "E_CONFIG_INVALID",
      message:
        "Cannot inspect Hack project inputs. Check filesystem permissions and paths before retrying. Values omitted.",
    });
    this.name = "ProjectInputAccessError";
    this.access = access;
    attachValueFreeDiagnostic({
      target: this,
      diagnostic,
      fallback: DEFAULT_DIAGNOSTIC,
    });
  }
}

/**
 * The value-free diagnostic of a {@link ProjectInputAccessError} (for example
 * `Error:EACCES`), for tests and debugging. Undefined for any other value.
 */
export function projectInputAccessDiagnostic(
  error: unknown
): string | undefined {
  return error instanceof ProjectInputAccessError
    ? readValueFreeDiagnostic(error)
    : undefined;
}

/**
 * The closed refusal for a fault other than ENOENT while checking whether a
 * project input exists: `permission` for `EACCES`/`EPERM`, `unreadable` for
 * any other fault, keeping only the fault's class/code diagnostic. Exported
 * as a seam so faults a fixture cannot produce (such as `EPERM`) stay tested.
 */
export function projectInputAccessFault(
  error: unknown
): ProjectInputAccessError {
  const code = isRecord(error) ? error.code : undefined;
  return new ProjectInputAccessError(
    code === "EACCES" || code === "EPERM" ? "permission" : "unreadable",
    valueFreeErrorDiagnostic(error)
  );
}

/**
 * Inspect only the named root, without parsing, following authored-file links,
 * searching ancestors, touching registration, or normalizing configuration.
 * Any native marker is a boundary, including malformed/nonregular input. Only
 * ENOENT means absence; denied/invalid filesystem access cannot enable fallback.
 */
export async function inspectProjectInputsAtRoot(opts: {
  readonly projectRoot: string;
}): Promise<ProjectInputSelection> {
  const projectRoot = resolve(opts.projectRoot);
  const adoption = await assertLegacyComposeAdoptionSelectionStable({
    projectRoot,
  });
  const projectFile = resolve(
    projectRoot,
    HACK_PROJECT_DIR_PRIMARY,
    NATIVE_PROJECT_FILENAME
  );
  const configFile = resolve(
    projectRoot,
    HACK_PROJECT_DIR_PRIMARY,
    NATIVE_CONFIG_FILENAME
  );
  const projectFilePresent = await inputPresent(projectFile);
  const configNative = await nativeConfigMarked(configFile);
  const nativeFile =
    !projectFilePresent && configNative ? configFile : projectFile;
  const nativePresent =
    adoption === "active" || projectFilePresent || configNative;
  const { legacyFiles, composeDirectories } = await scanLegacyInputs({
    projectRoot,
    nativeConfigFile: configNative ? configFile : null,
  });
  if (projectFilePresent && configNative) {
    // Two native project files: neither is authoritative.
    legacyFiles.push(configFile);
  }
  let kind: ProjectInputSelection["kind"] = "none";
  if (nativePresent) {
    kind = legacyFiles.length > 0 ? "conflict" : "native";
  } else if (legacyFiles.length > 0) {
    kind = "legacy";
  }
  return { kind, projectRoot, nativeFile, legacyFiles, composeDirectories };
}

/**
 * Present legacy inputs at one root. `nativeConfigFile` is skipped: the
 * single project file in the native format is not a legacy input.
 */
async function scanLegacyInputs(opts: {
  readonly projectRoot: string;
  readonly nativeConfigFile: string | null;
}): Promise<{ legacyFiles: string[]; composeDirectories: ProjectDirName[] }> {
  const legacyFiles: string[] = [];
  const composeDirectories: ProjectDirName[] = [];
  for (const directory of PROJECT_DIRECTORIES) {
    for (const name of LEGACY_FILES) {
      const file = resolve(opts.projectRoot, directory, name);
      if (file === opts.nativeConfigFile || !(await inputPresent(file))) {
        continue;
      }
      legacyFiles.push(file);
      // Presence still conflicts with native input, but legacy discovery keeps
      // its existing stat-based behavior for dangling Compose links.
      if (name === PROJECT_COMPOSE_FILENAME && (await targetPresent(file))) {
        composeDirectories.push(directory);
      }
    }
  }
  return { legacyFiles, composeDirectories };
}

/**
 * Preserve legacy .hack-before-.dev discovery, bounded by the first native
 * root. A nested legacy project may be selected below that boundary; discovery
 * never crosses it to select an ancestor Compose project instead.
 */
export async function discoverProjectInputs(opts: {
  readonly startDir: string;
}): Promise<ProjectInputSelection | null> {
  let current = resolve(opts.startDir);
  let nearestLegacy: ProjectInputSelection | null = null;
  while (true) {
    const selected = await inspectProjectInputsAtRoot({ projectRoot: current });
    if (selected.kind === "native" || selected.kind === "conflict") {
      return nearestLegacy ?? selected;
    }
    if (selected.composeDirectories.includes(HACK_PROJECT_DIR_PRIMARY)) {
      return selected;
    }
    if (
      !nearestLegacy &&
      selected.composeDirectories.includes(HACK_PROJECT_DIR_LEGACY)
    ) {
      nearestLegacy = selected;
    }
    const parent = dirname(current);
    if (parent === current) {
      return nearestLegacy;
    }
    current = parent;
  }
}

export function requireLegacyProjectInputs(
  selection: ProjectInputSelection
): void {
  if (selection.kind === "native" || selection.kind === "conflict") {
    throw new ProjectInputSelectionError(selection.kind);
  }
}

/** A read/write preflight, not an atomic fence against concurrent external edits. */
export async function assertLegacyProjectInputFamily(opts: {
  readonly projectRoot: string;
}): Promise<void> {
  if ((await assertLegacyComposeAdoptionSelectionStable(opts)) === "active") {
    throw new ProjectInputSelectionError("native");
  }
  // Legacy reads/writes need only the marker checks on their common path.
  // Full authored-family classification is needed when a marker is present.
  if (
    !(
      (await inputPresent(
        resolve(
          opts.projectRoot,
          HACK_PROJECT_DIR_PRIMARY,
          NATIVE_PROJECT_FILENAME
        )
      )) ||
      (await nativeConfigMarked(
        resolve(
          opts.projectRoot,
          HACK_PROJECT_DIR_PRIMARY,
          NATIVE_CONFIG_FILENAME
        )
      ))
    )
  ) {
    return;
  }
  requireLegacyProjectInputs(await inspectProjectInputsAtRoot(opts));
}

/** Guard existing .hack/.dev directory-based owners without synthesizing native contexts. */
export async function assertLegacyProjectDirectory(opts: {
  readonly projectDir: string;
}): Promise<void> {
  await assertLegacyProjectInputFamily({
    projectRoot: dirname(resolve(opts.projectDir)),
  });
}

/**
 * Guard for the writer of a new native-format project (`hack init --native`):
 * the directory's root must hold a native `.hack/hack.config.json` and no
 * other Hack project input. A conflict keeps its own refusal; any other shape
 * means the file that was just written is gone or no longer native.
 */
export async function assertNativeFormatProjectDirectory(opts: {
  readonly projectDir: string;
}): Promise<void> {
  const projectRoot = dirname(resolve(opts.projectDir));
  const selection = await inspectProjectInputsAtRoot({ projectRoot });
  if (
    selection.kind === "native" &&
    selection.nativeFile ===
      resolve(projectRoot, HACK_PROJECT_DIR_PRIMARY, NATIVE_CONFIG_FILENAME)
  ) {
    return;
  }
  if (selection.kind === "conflict") {
    throw new ProjectInputSelectionError("conflict");
  }
  throw new HackCliError({
    code: "E_CONFIG_INVALID",
    message: `The native-format project file ${HACK_PROJECT_DIR_PRIMARY}/${NATIVE_CONFIG_FILENAME} is missing or no longer in the native format; the project was not registered.`,
  });
}

/**
 * Env layers (`.hack/hack.env.*.yaml`) are the same for both project formats:
 * the native engine reads them under `.hack/` (HACK-2904). A native-format
 * root is admitted for env layer reads and writes; a conflict and every other
 * shape keep the legacy check.
 */
export async function assertEnvLayerProjectInputFamily(opts: {
  readonly projectRoot: string;
}): Promise<void> {
  if ((await inspectProjectInputsAtRoot(opts)).kind === "native") {
    return;
  }
  await assertLegacyProjectInputFamily(opts);
}

/** {@link assertEnvLayerProjectInputFamily} for a project's `.hack` directory. */
export async function assertEnvLayerProjectDirectory(opts: {
  readonly projectDir: string;
}): Promise<void> {
  const projectDir = resolve(opts.projectDir);
  if (
    basename(projectDir) === HACK_PROJECT_DIR_PRIMARY &&
    (await inspectProjectInputsAtRoot({ projectRoot: dirname(projectDir) }))
      .kind === "native"
  ) {
    return;
  }
  await assertLegacyProjectDirectory(opts);
}

/** Stop init/discovery before it can choose an ancestor repository or start onboarding. */
export async function assertLegacyProjectDiscovery(opts: {
  readonly startDir: string;
}): Promise<void> {
  const selected = await discoverProjectInputs(opts);
  if (selected) {
    requireLegacyProjectInputs(selected);
  }
}

/**
 * Whether a present entry's target exists: a dangling link is absent, but a
 * target that cannot be inspected is an access fault, never absence
 * (HACK-2165), so it cannot drop a project from discovery.
 */
async function targetPresent(path: string): Promise<boolean> {
  try {
    // Through Bun.file, as pathExists did, so callers observe the same
    // access (the adoption probes count it).
    await Bun.file(path).stat();
    return true;
  } catch (error: unknown) {
    if (
      isRecord(error) &&
      (error.code === "ENOENT" || error.code === "ENOTDIR")
    ) {
      return false;
    }
    throw projectInputAccessFault(error);
  }
}

async function inputPresent(path: string): Promise<boolean> {
  try {
    await lstat(path);
    return true;
  } catch (error: unknown) {
    if (isRecord(error) && error.code === "ENOENT") {
      return false;
    }
    throw projectInputAccessFault(error);
  }
}

/**
 * Whether `.hack/hack.config.json` is in the native format: a regular file
 * (links followed, as legacy readers do) whose JSON is an object with an own
 * `schema_version` key. Absence, a non-regular entry, an unreadable file,
 * invalid JSON or a non-object stays legacy and never throws here: the
 * legacy presence scan still classifies the entry with its existing access
 * rules, and the legacy reader keeps reporting its contents as before.
 * Native acquisition later applies its own strict, no-follow file checks.
 */
export async function nativeConfigMarked(path: string): Promise<boolean> {
  const text = await readBoundedText(path);
  if (text === null) {
    return false;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    return false;
  }
  return isRecord(parsed) && Object.hasOwn(parsed, "schema_version");
}

/**
 * Native project documents are at most 1 MiB (the compiler's input limit). A
 * larger, unreadable or non-regular entry is not read past that bound and
 * stays legacy here; native acquisition refuses an oversized document itself.
 */
const NATIVE_CONFIG_MARKER_LIMIT = 1024 * 1024;

async function readBoundedText(path: string): Promise<string | null> {
  let handle: FileHandle | undefined;
  try {
    handle = await open(path, constants.O_RDONLY | constants.O_NONBLOCK);
    const info = await handle.stat();
    if (!info.isFile() || info.size > NATIVE_CONFIG_MARKER_LIMIT) {
      return null;
    }
    const buffer = Buffer.alloc(NATIVE_CONFIG_MARKER_LIMIT + 1);
    let size = 0;
    while (size < buffer.length) {
      const { bytesRead } = await handle.read(
        buffer,
        size,
        buffer.length - size,
        size
      );
      if (bytesRead === 0) {
        break;
      }
      size += bytesRead;
    }
    if (size > NATIVE_CONFIG_MARKER_LIMIT) {
      return null;
    }
    return buffer.subarray(0, size).toString("utf8");
  } catch {
    return null;
  } finally {
    await handle?.close().catch(() => undefined);
  }
}

/** The selected native file's name (`hack.project.json` or `hack.config.json`). */
export function nativeProjectFilename(
  selection: Pick<ProjectInputSelection, "nativeFile">
): NativeProjectFilename {
  return basename(selection.nativeFile) === NATIVE_CONFIG_FILENAME
    ? NATIVE_CONFIG_FILENAME
    : NATIVE_PROJECT_FILENAME;
}

/**
 * The native project file at an exact root, or null when the root is not a
 * native project. For name and display reads only: execution acquires bytes
 * through the strict native input boundary instead.
 */
export async function nativeProjectFileAtRoot(opts: {
  readonly projectRoot: string;
}): Promise<string | null> {
  const selected = await inspectProjectInputsAtRoot(opts);
  return selected.kind === "native" ? selected.nativeFile : null;
}

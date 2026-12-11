import {
  closeSync,
  constants as fsConstants,
  fstatSync,
  lstatSync,
  openSync,
  readSync,
} from "node:fs";
import { join } from "node:path";
import { HackCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";

/**
 * What the runtime reports (`runtime up --json`, field `hot_reload`) for a
 * pool boot whose choice about host-to-guest change notifications is not the
 * plain default: off, or forced on over shared folders past the entry limit.
 */
export type NativeHotReloadNotice = {
  readonly state: "on" | "off";
  readonly reason: "large_share" | "setting";
  readonly limit: number;
};

const LIMIT_MAX = 100_000_000;

/**
 * A notice from exactly `{state, reason, limit}` and nothing else, or null.
 * The runtime's own message is never read: what is printed is one of the
 * fixed sentences below with one bounded number in it.
 */
export function parseNativeHotReloadNotice(
  value: unknown
): NativeHotReloadNotice | null {
  if (
    !(
      isRecord(value) &&
      Object.keys(value).every((key) =>
        ["state", "reason", "limit"].includes(key)
      )
    )
  ) {
    return null;
  }
  const { state, reason, limit } = value;
  if (
    !(
      (state === "on" || state === "off") &&
      (reason === "large_share" || reason === "setting") &&
      Number.isSafeInteger(limit) &&
      Number(limit) > 0 &&
      Number(limit) <= LIMIT_MAX
    ) ||
    // On with a large share and no setting is the default the runtime never reports.
    (state === "on" && reason === "large_share")
  ) {
    return null;
  }
  return { state, reason, limit: Number(limit) };
}

/**
 * The notice in a `runtime up` or `runtime status` result, or null when the
 * pool keeps the plain default (the runtime then reports only `state: "on"`)
 * or the result is not what this build expects.
 */
export function nativeHotReloadNoticeFromPool(
  pool: unknown
): NativeHotReloadNotice | null {
  if (!(isRecord(pool) && isRecord(pool.hot_reload))) {
    return null;
  }
  const { state, reason, limit } = pool.hot_reload;
  return parseNativeHotReloadNotice({ state, reason, limit });
}

/**
 * What forcing it on costs a start, as measured on the pinned provider (see
 * the runtime README, "Hot reload on shared source").
 */
export const NATIVE_HOT_RELOAD_FORCED_COST =
  "seconds for every 100,000, and the start fails if that takes longer than 30 seconds";

/** What a start without notifications means for the project, in one sentence. */
const NATIVE_HOT_RELOAD_OFF_EFFECT =
  "Services read and write the same files, but an edit made on the Mac reaches them after up to about 5 seconds and file watchers inside them do not fire.";

/** The one line shown on stderr for a notice. */
export function renderNativeHotReloadNotice(
  notice: NativeHotReloadNotice
): string {
  const limit = notice.limit.toLocaleString("en-US");
  if (notice.state === "on") {
    return `Hot reload on shared source is forced on (HACK_NATIVE_HOT_RELOAD=on) with more than ${limit} files and folders shared: every start of the virtual machine first reads all of them (${NATIVE_HOT_RELOAD_FORCED_COST}).`;
  }
  if (notice.reason === "setting") {
    return `Hot reload on shared source is off: HACK_NATIVE_HOT_RELOAD=off. ${NATIVE_HOT_RELOAD_OFF_EFFECT}`;
  }
  return `Hot reload on shared source is off: the shared project folders hold more than ${limit} files and folders, and the virtual machine reads every one before it starts, which can make the start fail. ${NATIVE_HOT_RELOAD_OFF_EFFECT} Remove installed dependency folders from the checkout to bring it back (localDirectories keeps them on the virtual machine's disk), or set HACK_NATIVE_HOT_RELOAD=on to force it on.`;
}

/** The setting the runtime reads at `runtime up`: `auto` (the default), `on` or `off`. */
export const NATIVE_HOT_RELOAD_SETTING = "HACK_NATIVE_HOT_RELOAD";

/** Optional comma-separated hot-reload skip/include rules forwarded at `runtime up`. */
export const NATIVE_HOT_RELOAD_SKIP_SETTING = "HACK_NATIVE_HOT_RELOAD_SKIP";

/** Project-relative ignore file read per share root by `hack-vmm`. */
export const PROJECT_HOT_RELOAD_IGNORE_REL = ".hack/hot-reload-ignore";

const MAX_SKIP_RULES = 64;
const MAX_SKIP_RULE_BYTES = 256;
const MAX_SKIP_FILE_BYTES = 64 * 1024;
const LINE_SPLIT_REGEX = /\r?\n/;

function isValidHotReloadSkipRule(trimmed: string): boolean {
  if (
    trimmed.length === 0 ||
    Buffer.byteLength(trimmed, "utf8") > MAX_SKIP_RULE_BYTES
  ) {
    return false;
  }
  const rest = trimmed.startsWith("!") ? trimmed.slice(1) : trimmed;
  if (rest.length === 0) {
    return false;
  }
  for (let i = 0; i < rest.length; i += 1) {
    const code = rest.charCodeAt(i);
    if (
      code === 0 ||
      code === 0x5c || // '\'
      code === 0x2a || // '*'
      code === 0x3f || // '?'
      code === 0x2c || // ','
      code === 0x23 || // '#'
      code < 0x20 ||
      code === 0x7f
    ) {
      return false;
    }
  }
  let afterLead = rest;
  if (afterLead.startsWith("/")) {
    afterLead = afterLead.slice(1);
  } else if (afterLead.startsWith("./")) {
    afterLead = afterLead.slice(2);
  }
  const cleaned = afterLead.endsWith("/") ? afterLead.slice(0, -1) : afterLead;
  if (cleaned.length === 0) {
    return false;
  }
  return cleaned
    .split("/")
    .every(
      (seg) =>
        seg.length > 0 && seg !== "." && seg !== ".." && seg.trim() === seg
    );
}

/**
 * Validates and canonicalizes `HACK_NATIVE_HOT_RELOAD_SKIP`.
 * Undefined or empty string returns null; any invalid entry throws `E_CONFIG_INVALID`.
 */
export function parseNativeHotReloadSkip(
  value: string | undefined
): string | null {
  if (value === undefined || value === "") {
    return null;
  }
  const parts = value.split(",");
  if (parts.length > MAX_SKIP_RULES) {
    throw new HackCliError({
      code: "E_CONFIG_INVALID",
      message: `${NATIVE_HOT_RELOAD_SKIP_SETTING} must contain at most ${MAX_SKIP_RULES} rules.`,
    });
  }
  const normalized: string[] = [];
  for (const part of parts) {
    const trimmed = part.trim();
    if (!isValidHotReloadSkipRule(trimmed)) {
      throw new HackCliError({
        code: "E_CONFIG_INVALID",
        message: `${NATIVE_HOT_RELOAD_SKIP_SETTING} must be a comma-separated list of literal folder names or share-relative paths (optional leading ! to negate, no wildcards or ..).`,
      });
    }
    normalized.push(trimmed);
  }
  return normalized.join(",");
}

/**
 * The environment addition for one runtime request. Runtime subprocesses get
 * a closed system environment, so the hot-reload settings are handed to
 * `runtime up`, the one command that reads them, and to nothing else. Invalid
 * values are refused here, before the subprocess starts, instead of quietly
 * becoming defaults.
 */
export function nativeHotReloadEnvironment(
  args: readonly string[],
  env: Readonly<Record<string, string | undefined>> = process.env
): Record<string, string> {
  if (!(args[0] === "runtime" && args[1] === "up")) {
    return {};
  }
  const result: Record<string, string> = {};
  const value = env[NATIVE_HOT_RELOAD_SETTING];
  if (value !== undefined && value !== "") {
    if (!(value === "auto" || value === "on" || value === "off")) {
      throw new HackCliError({
        code: "E_CONFIG_INVALID",
        message: `${NATIVE_HOT_RELOAD_SETTING} must be auto, on or off.`,
      });
    }
    result[NATIVE_HOT_RELOAD_SETTING] = value;
  }
  const skip = parseNativeHotReloadSkip(env[NATIVE_HOT_RELOAD_SKIP_SETTING]);
  if (skip !== null) {
    result[NATIVE_HOT_RELOAD_SKIP_SETTING] = skip;
  }
  return result;
}

function readBoundedRegularNoFollow(
  filePath: string
):
  | { readonly kind: "ok"; readonly bytes: Buffer }
  | { readonly kind: "missing" }
  | { readonly kind: "not_regular" }
  | { readonly kind: "oversized" }
  | { readonly kind: "unreadable" } {
  const openFlags =
    fsConstants.O_RDONLY |
    (fsConstants.O_NOFOLLOW ?? 0) |
    (fsConstants.O_NONBLOCK ?? 0);
  let fd: number;
  try {
    fd = openSync(filePath, openFlags);
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code;
    if (code === "ENOENT") {
      return { kind: "missing" };
    }
    if (code === "ELOOP" || code === "EISDIR") {
      return { kind: "not_regular" };
    }
    return { kind: "unreadable" };
  }
  try {
    const info = fstatSync(fd);
    if (!info.isFile()) {
      return { kind: "not_regular" };
    }
    const buf = Buffer.allocUnsafe(MAX_SKIP_FILE_BYTES + 1);
    let offset = 0;
    while (offset < buf.length) {
      const n = readSync(fd, buf, offset, buf.length - offset, null);
      if (n === 0) {
        break;
      }
      offset += n;
    }
    if (offset > MAX_SKIP_FILE_BYTES) {
      return { kind: "oversized" };
    }
    return { kind: "ok", bytes: buf.subarray(0, offset) };
  } catch {
    return { kind: "unreadable" };
  } finally {
    closeSync(fd);
  }
}

function parseProjectHotReloadIgnoreWarnings(content: string): string[] {
  const body = content.startsWith("\uFEFF") ? content.slice(1) : content;
  const lines = body.split(LINE_SPLIT_REGEX);
  const invalidLines: number[] = [];
  let accepted = 0;
  let droppedExtra = 0;
  for (let i = 0; i < lines.length; i += 1) {
    const rawLine = lines[i] ?? "";
    const hashIdx = rawLine.indexOf("#");
    const withoutComment = hashIdx >= 0 ? rawLine.slice(0, hashIdx) : rawLine;
    const trimmed = withoutComment.trim();
    if (trimmed.length === 0) {
      continue;
    }
    if (isValidHotReloadSkipRule(trimmed)) {
      if (accepted < MAX_SKIP_RULES) {
        accepted += 1;
      } else {
        droppedExtra += 1;
      }
    } else {
      invalidLines.push(i + 1);
    }
  }
  const warnings: string[] = [];
  if (invalidLines.length > 0) {
    const preview =
      invalidLines.length <= 5
        ? invalidLines.join(", ")
        : `${invalidLines.slice(0, 5).join(", ")}, ...`;
    warnings.push(
      `${PROJECT_HOT_RELOAD_IGNORE_REL} skipped ${invalidLines.length} invalid rule(s) (line(s) ${preview}; use literal folder names or share-relative paths with optional leading ! and no wildcards or ..).`
    );
  }
  if (droppedExtra > 0) {
    warnings.push(
      `${PROJECT_HOT_RELOAD_IGNORE_REL} has more than ${MAX_SKIP_RULES} rules; ${droppedExtra} extra rule(s) after the first ${MAX_SKIP_RULES} were ignored.`
    );
  }
  return warnings;
}

/**
 * Inspects `<projectRoot>/.hack/hot-reload-ignore` using the same rules and
 * bounds as `hack-vmm`, returning user-visible warnings for symlinked,
 * non-regular, oversized, non-UTF-8, unreadable, invalid, or truncated files.
 * Missing or clean files return an empty array.
 */
export function inspectProjectHotReloadIgnore(projectRoot: string): string[] {
  const hackDir = join(projectRoot, ".hack");
  try {
    const hackInfo = lstatSync(hackDir);
    if (hackInfo.isSymbolicLink()) {
      return [
        `${PROJECT_HOT_RELOAD_IGNORE_REL} was ignored because .hack is a symlink.`,
      ];
    }
    if (!hackInfo.isDirectory()) {
      return [];
    }
  } catch {
    return [];
  }

  const read = readBoundedRegularNoFollow(join(hackDir, "hot-reload-ignore"));
  if (read.kind === "missing") {
    return [];
  }
  if (read.kind === "not_regular") {
    return [
      `${PROJECT_HOT_RELOAD_IGNORE_REL} was ignored because it is a symlink or not a regular file.`,
    ];
  }
  if (read.kind === "oversized") {
    return [
      `${PROJECT_HOT_RELOAD_IGNORE_REL} was ignored because it exceeds the 64 KiB size limit.`,
    ];
  }
  if (read.kind === "unreadable") {
    return [
      `${PROJECT_HOT_RELOAD_IGNORE_REL} could not be read and was ignored.`,
    ];
  }

  let content: string;
  try {
    content = new TextDecoder("utf-8", { fatal: true }).decode(read.bytes);
  } catch {
    return [
      `${PROJECT_HOT_RELOAD_IGNORE_REL} was ignored because it is not valid UTF-8.`,
    ];
  }
  return parseProjectHotReloadIgnoreWarnings(content);
}

/** Emits any `.hack/hot-reload-ignore` warnings through the caller's warning sink. */
export function emitProjectHotReloadIgnoreWarnings(
  projectRoot: string,
  warn: (message: string) => void
): void {
  for (const warning of inspectProjectHotReloadIgnore(projectRoot)) {
    warn(warning);
  }
}

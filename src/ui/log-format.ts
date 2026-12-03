import { isRecord } from "../lib/guards.ts";
import { isColorEnabled } from "./terminal.ts";

/** Matches a service name with instance suffix (e.g., "myservice#1") */
const SERVICE_INSTANCE_REGEX = /^(.*?)(#\d+)$/;

/** Matches ISO 8601 timestamp prefix from log line (e.g., "2024-01-15T12:34:56.789Z") */
const ISO_TIMESTAMP_PREFIX_REGEX =
  /^(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z)([\s\S]*)$/;

/** Extracts time components from ISO timestamp (e.g., "12:34:56" and optional fractional seconds) */
const ISO_TIME_COMPONENTS_REGEX = /T(\d{2}:\d{2}:\d{2})(?:\.(\d+))?Z$/;

export type OutputStream = "stdout" | "stderr";

export type LogInputFormat = "auto" | "docker-compose" | "plain";

export function formatPrettyLogLine(opts: {
  readonly line: string;
  readonly stream: OutputStream;
  readonly format?: LogInputFormat;
}): string {
  const format = opts.format ?? "auto";
  const parsed = format === "plain" ? null : splitDockerPrefix(opts.line);

  const service = parsed?.service ?? null;
  const rawPayload = parsed?.payload ?? opts.line;
  const { timestampIso, payload } = splitIsoTimestampPrefix(rawPayload);

  const tty = isColorEnabled();
  const structured = parseStructuredPayload(payload);

  const timePrefix = timestampIso
    ? formatTimePrefix({ iso: timestampIso, tty })
    : "";

  const level = opts.stream === "stderr" ? "error" : (structured.level ?? null);
  const msg = structured.message;
  const fields = structured.fields;

  const prefix = service ? formatServicePrefix({ service, tty }) : "";
  const tail = fields ? ` ${formatFields({ fields, tty })}` : "";

  if (!level) {
    return `${timePrefix}${prefix}${msg}${tail}`;
  }

  const head = `${timePrefix}${formatLevel({ level, tty })} ${prefix}${formatMessage({ level, msg, tty })}`;
  return head + tail;
}

type StructuredPayload = {
  readonly level: LogLevel | null;
  readonly message: string;
  readonly fields: Readonly<Record<string, string>> | null;
};

/**
 * Reads a level, message and extra fields from one service line: a JSON
 * object, a logfmt line with a `level=`/`lvl=`/`severity=` key, or plain
 * text that starts with a level word (`ERROR …`, `[warn] …`, `INFO: …`).
 * Anything else is returned unchanged with no level.
 */
function parseStructuredPayload(payload: string): StructuredPayload {
  const json = tryParseJson(payload);
  if (json) {
    return {
      level:
        parseAnyLevel(json.level) ??
        parseAnyLevel(json.lvl) ??
        parseAnyLevel(json.severity),
      message: extractLogMessage({ json, payload }),
      fields: extractFields(json),
    };
  }
  const logfmt = tryParseLogfmt(payload);
  if (logfmt) {
    return logfmt;
  }
  const plain = payload.match(PLAIN_LEVEL_PREFIX_REGEX);
  const word = plain?.[1] ?? plain?.[2];
  if (plain && word) {
    return {
      level: normalizeLevel(word),
      message: payload.slice(plain[0].length),
      fields: null,
    };
  }
  return { level: null, message: payload, fields: null };
}

/**
 * A leading level word: bracketed in any case (`[warn]`, `[ERROR]`), or a bare
 * upper-case word followed by `:`, ` -` or a space (`ERROR: …`, `WARN …`).
 * Only the delimiter goes: one `:`, spaces, and a ` - ` separator. The
 * message keeps its own punctuation (`-42`, `--flag`, `::1`).
 */
const PLAIN_LEVEL_PREFIX_REGEX =
  /^(?:\[(trace|debug|info|notice|warn|warning|error|err|fatal|crit|critical|panic)\]|(TRACE|DEBUG|INFO|NOTICE|WARN|WARNING|ERROR|ERR|FATAL|CRIT|CRITICAL|PANIC)(?=[:\s])):?\s*(?:-\s+)?/i;

const LOGFMT_LEVEL_KEYS = ["level", "lvl", "severity"] as const;
const LOGFMT_MESSAGE_KEYS = ["msg", "message"] as const;
const LOGFMT_OMIT_KEYS = new Set<string>([
  ...LOGFMT_LEVEL_KEYS,
  ...LOGFMT_MESSAGE_KEYS,
  "ts",
  "time",
  "timestamp",
]);
const LOGFMT_KEY_REGEX = /^[A-Za-z_][\w.-]*$/;
/** Longer lines are shown as plain text: service output is unbounded. */
const LOGFMT_MAX_LINE = 16 * 1024;
/** Distinct keys kept per line; scanning stops at this many. */
const LOGFMT_MAX_KEYS = 64;

type LogfmtPair = {
  readonly key: string;
  readonly raw: string;
  /** The pair's span in the line, for removing it. */
  readonly start: number;
  readonly end: number;
};

function isSpace(ch: string | undefined): boolean {
  return ch === " " || ch === "\t";
}

/** Index after a quoted value that opens at `from`, or the line's end. */
function quotedEnd(line: string, from: number): number {
  let i = from + 1;
  while (i < line.length && line[i] !== '"') {
    i += line[i] === "\\" ? 2 : 1;
  }
  return Math.min(i + 1, line.length);
}

/** Index of the next space or tab at or after `from`, or the line's end. */
function tokenEnd(line: string, from: number): number {
  let i = from;
  while (i < line.length && !isSpace(line[i])) {
    i += 1;
  }
  return i;
}

/**
 * The first `key=value` pair of each key that starts a space-separated token,
 * in one left-to-right pass. A log line is service output and may be
 * adversarial: each character is read once, a duplicate key allocates
 * nothing, and at most {@link LOGFMT_MAX_KEYS} pairs are kept.
 */
function logfmtPairs(line: string): Map<string, LogfmtPair> {
  const pairs = new Map<string, LogfmtPair>();
  let i = 0;
  while (i < line.length && pairs.size < LOGFMT_MAX_KEYS) {
    if (isSpace(line[i])) {
      i += 1;
      continue;
    }
    const start = i;
    while (i < line.length && !isSpace(line[i]) && line[i] !== "=") {
      i += 1;
    }
    if (line[i] !== "=") {
      continue;
    }
    const key = line.slice(start, i);
    const valueStart = i + 1;
    const end =
      line[valueStart] === '"'
        ? quotedEnd(line, valueStart)
        : tokenEnd(line, valueStart);
    if (!pairs.has(key) && LOGFMT_KEY_REGEX.test(key)) {
      pairs.set(key, { key, raw: line.slice(valueStart, end), start, end });
    }
    // A quoted value may end mid-token; skip what is left of the token.
    i = tokenEnd(line, end);
  }
  return pairs;
}

/** A logfmt line counts only when it names its level with a known key. */
function tryParseLogfmt(payload: string): StructuredPayload | null {
  if (payload.length > LOGFMT_MAX_LINE) {
    return null;
  }
  const pairs = logfmtPairs(payload);
  const levelPair = LOGFMT_LEVEL_KEYS.map((key) => pairs.get(key)).find(
    (pair) => pair !== undefined
  );
  const levelValue = levelPair ? unquoteLogfmt(levelPair.raw) : "";
  if (!(levelPair && levelValue)) {
    return null;
  }
  const messageKey = LOGFMT_MESSAGE_KEYS.find((key) => pairs.has(key));
  if (!messageKey) {
    // No message key: keep the line as written, minus its level pair.
    return {
      level: normalizeLevel(levelValue),
      message:
        `${payload.slice(0, levelPair.start)}${payload.slice(levelPair.end)}`
          .replace(/ {2,}/g, " ")
          .trim(),
      fields: null,
    };
  }
  const fields: Record<string, string> = {};
  for (const [key, pair] of pairs) {
    if (!LOGFMT_OMIT_KEYS.has(key)) {
      fields[key] = unquoteLogfmt(pair.raw);
    }
  }
  const message = pairs.get(messageKey);
  return {
    level: normalizeLevel(levelValue),
    message: message ? unquoteLogfmt(message.raw) : "",
    fields: Object.keys(fields).length > 0 ? fields : null,
  };
}

function unquoteLogfmt(raw: string): string {
  if (raw.length >= 2 && raw.startsWith('"') && raw.endsWith('"')) {
    return raw.slice(1, -1).replace(/\\(["\\])/g, "$1");
  }
  return raw;
}

/** Error and warning messages take their level's colour unless the service already coloured them. */
function formatMessage(opts: {
  readonly level: LogLevel;
  readonly msg: string;
  readonly tty: boolean;
}): string {
  if (!opts.tty || opts.msg.includes("\x1b[")) {
    return opts.msg;
  }
  if (opts.level === "error") {
    return color(opts.msg, "red");
  }
  if (opts.level === "warn") {
    return color(opts.msg, "yellow");
  }
  return opts.msg;
}

function formatServicePrefix(opts: {
  readonly service: string;
  readonly tty: boolean;
}): string {
  if (!opts.tty) {
    return `[${opts.service}] `;
  }
  const { base, instance } = splitServiceInstance(opts.service);
  const coloredBase = colorHashed(base);
  const suffix = instance ? color(instance, "dim") : "";
  return `${color("[", "dim")}${coloredBase}${suffix}${color("]", "dim")} `;
}

function splitDockerPrefix(
  line: string
): { readonly service: string; readonly payload: string } | null {
  // Typical docker compose logs format: "<service>  | <payload>"
  const idx = line.indexOf("|");
  if (idx === -1) {
    return null;
  }
  const service = line.slice(0, idx).trim();
  const after = line.slice(idx + 1);
  const payload = after.startsWith(" ") ? after.slice(1) : after;
  if (!service) {
    return null;
  }
  return { service, payload };
}

type JsonLog = Record<string, unknown> & {
  readonly level?: unknown;
  readonly lvl?: unknown;
  readonly severity?: unknown;
  readonly msg?: unknown;
  readonly message?: unknown;
  readonly ts?: unknown;
  readonly time?: unknown;
  readonly timestamp?: unknown;
};

function tryParseJson(text: string): JsonLog | null {
  const trimmed = text.trim();
  if (!(trimmed.startsWith("{") && trimmed.endsWith("}"))) {
    return null;
  }
  try {
    const value: unknown = JSON.parse(trimmed);
    return isRecord(value) ? (value as JsonLog) : null;
  } catch {
    return null;
  }
}

type LogLevel = "debug" | "info" | "warn" | "error";

function normalizeLevel(raw: string): LogLevel {
  const v = raw.trim().toLowerCase();
  if (v === "debug" || v === "trace") {
    return "debug";
  }
  if (v === "warn" || v === "warning") {
    return "warn";
  }
  if (
    v === "error" ||
    v === "err" ||
    v === "fatal" ||
    v === "panic" ||
    v === "crit" ||
    v === "critical"
  ) {
    return "error";
  }
  return "info";
}

function parseAnyLevel(raw: unknown): LogLevel | null {
  if (typeof raw === "string") {
    return normalizeLevel(raw);
  }
  if (typeof raw === "number") {
    return normalizePinoLevel(raw);
  }
  return null;
}

function normalizePinoLevel(level: number): LogLevel {
  // Pino levels: 10 trace, 20 debug, 30 info, 40 warn, 50 error, 60 fatal
  if (level >= 50) {
    return "error";
  }
  if (level >= 40) {
    return "warn";
  }
  if (level >= 30) {
    return "info";
  }
  return "debug";
}

function extractFields(json: JsonLog): Readonly<Record<string, string>> | null {
  const omit = new Set([
    "level",
    "lvl",
    "severity",
    "msg",
    "message",
    "ts",
    "time",
    "timestamp",
  ]);
  const out: Record<string, string> = {};
  for (const key of Object.keys(json)) {
    if (omit.has(key)) {
      continue;
    }
    const v = json[key];
    if (v === null || v === undefined) {
      continue;
    }
    if (
      typeof v === "string" ||
      typeof v === "number" ||
      typeof v === "boolean"
    ) {
      out[key] = String(v);
    }
  }
  const keys = Object.keys(out);
  return keys.length > 0 ? out : null;
}

function formatFields(opts: {
  readonly fields: Readonly<Record<string, string>>;
  readonly tty: boolean;
}): string {
  const parts: string[] = [];
  for (const key of Object.keys(opts.fields).sort()) {
    const v = opts.fields[key];
    const k = opts.tty ? color(key, "dim") : key;
    parts.push(`${k}=${v}`);
  }
  return parts.join(" ");
}

function formatLevel(opts: {
  readonly level: LogLevel;
  readonly tty: boolean;
}): string {
  const label = getLogLevelLabel(opts.level);

  if (!opts.tty) {
    return `[${label}]`;
  }
  const colored = (
    {
      DEBUG: color(label, "dim"),
      INFO: color(label, "cyan"),
      WARN: color(label, "yellow"),
      ERROR: color(label, "red"),
    } satisfies Record<string, string>
  )[label];
  return `${color("[", "dim")}${colored}${color("]", "dim")}`;
}

type AnsiColor = "dim" | "red" | "yellow" | "cyan";

function color(text: string, kind: AnsiColor): string {
  const code = getAnsiCode(kind);
  return `${code}${text}\x1b[0m`;
}

function colorHashed(text: string): string {
  const palette = [
    33, 39, 45, 69, 75, 81, 87, 93, 99, 105, 111, 141, 147, 153, 159, 165, 171,
    177, 183, 189,
  ] as const;
  const idx = fnv1a32(text) % palette.length;
  const code = palette[idx] ?? 39;
  return `\x1b[1m\x1b[38;5;${code}m${text}\x1b[0m`;
}

function fnv1a32(text: string): number {
  let hash = 0x81_1c_9d_c5;
  for (let i = 0; i < text.length; i += 1) {
    hash ^= text.charCodeAt(i);
    hash = Math.imul(hash, 0x01_00_01_93);
  }
  // Force unsigned 32-bit
  return hash >>> 0;
}

function splitServiceInstance(service: string): {
  readonly base: string;
  readonly instance: string | null;
} {
  const match = service.match(SERVICE_INSTANCE_REGEX);
  if (!match) {
    return { base: service, instance: null };
  }
  const base = match[1] ?? service;
  const instance = match[2] ?? null;
  return { base: base.length > 0 ? base : service, instance };
}

function splitIsoTimestampPrefix(payload: string): {
  readonly timestampIso: string | null;
  readonly payload: string;
} {
  const match = payload.match(ISO_TIMESTAMP_PREFIX_REGEX);
  if (!match) {
    return { timestampIso: null, payload };
  }

  const iso = match[1] ?? null;
  let rest = match[2] ?? "";
  // Docker adds a single separator space; keep any remaining indentation from the container output.
  if (rest.startsWith(" ")) {
    rest = rest.slice(1);
  }
  return { timestampIso: iso, payload: rest };
}

function formatTimePrefix(opts: {
  readonly iso: string;
  readonly tty: boolean;
}): string {
  const label = isoToClock(opts.iso);
  if (!opts.tty) {
    return `[${label}] `;
  }
  return `${color("[", "dim")}${color(label, "dim")}${color("]", "dim")} `;
}

function isoToClock(iso: string): string {
  const match = iso.match(ISO_TIME_COMPONENTS_REGEX);
  if (!match) {
    return iso;
  }
  const hms = match[1] ?? iso;
  const frac = match[2];
  if (!frac) {
    return hms;
  }
  const ms = frac.slice(0, 3).padEnd(3, "0");
  return `${hms}.${ms}`;
}

/**
 * Extracts the log message from a parsed JSON log or falls back to the raw payload.
 */
function extractLogMessage(opts: {
  readonly json: JsonLog | null;
  readonly payload: string;
}): string {
  if (typeof opts.json?.msg === "string") {
    return opts.json.msg;
  }
  if (typeof opts.json?.message === "string") {
    return opts.json.message;
  }
  return opts.payload;
}

/**
 * Returns the uppercase label for a log level.
 */
function getLogLevelLabel(
  level: LogLevel
): "DEBUG" | "WARN" | "ERROR" | "INFO" {
  switch (level) {
    case "debug":
      return "DEBUG";
    case "warn":
      return "WARN";
    case "error":
      return "ERROR";
    default:
      return "INFO";
  }
}

/**
 * Returns the ANSI escape code for a color.
 */
function getAnsiCode(kind: AnsiColor): string {
  switch (kind) {
    case "dim":
      return "\x1b[2m";
    case "red":
      return "\x1b[31m";
    case "yellow":
      return "\x1b[33m";
    case "cyan":
      return "\x1b[36m";
    default: {
      const _exhaustive: never = kind;
      return _exhaustive;
    }
  }
}

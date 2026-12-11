/**
 * Classifies and writes Hack-managed global install files (Corefile, logging
 * configs, and JSON schemas) so reinstalling after an upgrade does not prompt
 * once per file when files only differ from an older Hack rendering.
 *
 * Files matching an older Hack rendering are grouped into a single confirmation
 * prompt and backed up to `<path>.bak-<UTC>` siblings before replacement.
 * Files that appear hand-edited still ask individually (defaulting to keep)
 * and are also backed up before replacement if confirmed.
 */
import { DEFAULT_CADDY_IP } from "../constants.ts";
import {
  renderGlobalAlloyConfig,
  renderGlobalLokiConfigYaml,
  renderProjectBranchesSchemaJson,
  renderProjectConfigSchemaJson,
  renderProjectEnvSchemaJson,
  renderProjectManagedEnvSchemaJson,
} from "../templates.ts";
import { logger } from "../ui/logger.ts";
import { readTextFile, writeTextFileIfChanged } from "./fs.ts";
import { confirmSafe } from "./interactivity.ts";
import { backupExistingFile } from "./managed-proxy-compose.ts";

export type GlobalManagedAssetKind =
  | "corefile"
  | "alloy"
  | "loki"
  | "grafana-datasource"
  | "grafana-dashboards-provisioning"
  | "grafana-dashboard"
  | "config-schema"
  | "env-schema"
  | "managed-env-schema"
  | "branches-schema";

export type GlobalManagedAsset = {
  readonly path: string;
  readonly content: string;
  readonly kind: GlobalManagedAssetKind;
};

export type GlobalAssetClassification =
  | "unchanged"
  | "missing"
  | "older-hack"
  | "hand-edited";

export type GlobalManagedAssetsWriteResult = {
  readonly written: readonly string[];
  readonly backups: readonly {
    readonly path: string;
    readonly backupPath: string;
  }[];
  readonly kept: readonly string[];
};

const SCHEMA_DRAFT_2020_12 = "https://json-schema.org/draft/2020-12/schema";

const ALLOWED_SCHEMA_TOP_KEYS: ReadonlySet<string> = new Set([
  "$schema",
  "title",
  "type",
  "additionalProperties",
  "required",
  "properties",
  "$defs",
  "description",
]);

/** Retired top-level keys that older Hack config schemas included. */
const RETIRED_CONFIG_SCHEMA_PROPERTIES: ReadonlySet<string> = new Set([
  "tickets",
]);

const COREFILE_ANSWER_PATTERN =
  /^answer\s+"\{\{\s*\.Name\s*\}\}\s+(?:30|60)\s+IN\s+A\s+([0-9.]+)"$/;
const COREFILE_REWRITE_PATTERN = /^rewrite\s+name\s+regex\s+(\S+)\s+caddy$/;
const COREFILE_MATCH_PATTERN = /^match\s+(\S+)$/;
const EXACT_HACK_COREFILE_PATTERNS: ReadonlySet<string> = new Set([
  "(.*)\\.hack(\\..*)?\\.?$",
  "(.*)\\.hack\\.?$",
  "(^|.*\\.)hack\\.?$",
  "((^|.*\\.)hack\\.?$|(^|.*\\.)hack\\.local\\.?$)",
]);
const CUSTOM_DOMAIN_COREFILE_PATTERN =
  /^\(\?:\(\.\*\)\\\.hack\(\\\.\.\*\)\?\\\.\?\|\(\.\*\)\\\.[a-z0-9-]+(?:\\\.[a-z0-9-]+)*\\\.\?\)\$$/;

const LEGACY_ALLOY_V1 = [
  'discovery.docker "local" {',
  '  host = "unix:///var/run/docker.sock"',
  "}",
  "",
  'discovery.relabel "docker_compose" {',
  "  targets = discovery.docker.local.targets",
  "",
  "  // Only ingest Docker Compose containers (prevents unlabelled streams and avoids",
  "  // Loki rejecting huge backfills from random containers with very old timestamps).",
  "  rule {",
  '    action        = "keep"',
  '    source_labels = ["__meta_docker_container_label_com_docker_compose_project"]',
  '    regex         = ".+"',
  "  }",
  "",
  "  // Promote useful Docker/Compose metadata into stable labels.",
  "  rule {",
  '    action        = "replace"',
  '    source_labels = ["__meta_docker_container_name"]',
  '    target_label  = "container"',
  "  }",
  "",
  "  rule {",
  '    action        = "replace"',
  '    source_labels = ["__meta_docker_container_label_com_docker_compose_service"]',
  '    target_label  = "service"',
  "  }",
  "",
  "  rule {",
  '    action        = "replace"',
  '    source_labels = ["__meta_docker_container_label_com_docker_compose_project"]',
  '    target_label  = "project"',
  "  }",
  "}",
  "",
  'loki.source.docker "default" {',
  '  host       = "unix:///var/run/docker.sock"',
  "  targets    = discovery.relabel.docker_compose.output",
  '  labels     = {"app" = "docker"}',
  "  forward_to = [loki.write.local.receiver]",
  "}",
  "",
  'loki.write "local" {',
  "  endpoint {",
  '    url = "http://loki:3100/loki/api/v1/push"',
  '    // Lower latency for local dev tailing (default is "1s")',
  '    batch_wait = "200ms"',
  "  }",
  "}",
  "",
].join("\n");

const ALLOY_LOGGING_PREFIX = [
  "logging {",
  '  level  = "warn"',
  '  format = "logfmt"',
  "}",
  "",
  "",
].join("\n");

const LOKI_INGESTER_BLOCK = [
  "ingester:",
  "  lifecycler:",
  "    min_ready_duration: 0s",
  "",
  "",
].join("\n");

function normalizeTrailingNewline(text: string): string {
  return text.replace(/\r\n/g, "\n").trimEnd();
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

const LINE_SPLIT_PATTERN = /\r?\n/;

type CorefileState = {
  sawRouteRule: boolean;
  sawForward: boolean;
  sawCache: boolean;
};

function isHackCorefileMatchPattern(pattern: string | undefined): boolean {
  if (!pattern) {
    return false;
  }
  return (
    EXACT_HACK_COREFILE_PATTERNS.has(pattern) ||
    CUSTOM_DOMAIN_COREFILE_PATTERN.test(pattern)
  );
}

function consumeCorefileDirective(
  lines: readonly string[],
  index: number,
  end: number,
  state: CorefileState
): number | null {
  const line = lines[index] ?? "";
  if (line === "template IN A {") {
    const next = parseTemplateABlock(lines, index + 1, end);
    if (next === null) {
      return null;
    }
    state.sawRouteRule = true;
    return next;
  }
  if (line === "template IN AAAA {") {
    return parseTemplateAAAABlock(lines, index + 1, end);
  }
  if (isHackCorefileMatchPattern(COREFILE_REWRITE_PATTERN.exec(line)?.[1])) {
    state.sawRouteRule = true;
    return index + 1;
  }
  if (line === "forward . 127.0.0.11") {
    state.sawForward = true;
    return index + 1;
  }
  if (line === "cache 30") {
    state.sawCache = true;
    return index + 1;
  }
  return null;
}

/**
 * Matches only Hack's own CoreDNS Corefile templates (static-IP with or without
 * the AAAA NODATA block, or dynamic-IP rewrite to `caddy`, with Hack's forwarder
 * and cache settings). Any custom directive, IP, domain regex, or upstream
 * classifies as hand-edited.
 */
function isOlderHackCorefile(existing: string): boolean {
  const lines = existing
    .split(LINE_SPLIT_PATTERN)
    .map((line) => line.trim())
    .filter((line) => line.length > 0 && !line.startsWith("#"));

  if (lines.length < 4 || lines[0] !== ".:53 {" || lines.at(-1) !== "}") {
    return false;
  }

  let index = 1;
  const end = lines.length - 1;
  const state: CorefileState = {
    sawRouteRule: false,
    sawForward: false,
    sawCache: false,
  };

  while (index < end) {
    const next = consumeCorefileDirective(lines, index, end, state);
    if (next === null) {
      return false;
    }
    index = next;
  }

  return state.sawRouteRule && state.sawForward && state.sawCache;
}

function parseTemplateABlock(
  lines: readonly string[],
  start: number,
  end: number
): number | null {
  let sawMatch = false;
  let sawAnswer = false;
  let sawFallthrough = false;

  for (let i = start; i < end; i += 1) {
    const line = lines[i] ?? "";
    if (line === "}") {
      return sawMatch && sawAnswer && sawFallthrough ? i + 1 : null;
    }
    if (isHackCorefileMatchPattern(COREFILE_MATCH_PATTERN.exec(line)?.[1])) {
      sawMatch = true;
      continue;
    }
    const answerLine = COREFILE_ANSWER_PATTERN.exec(line);
    if (answerLine && answerLine[1] === DEFAULT_CADDY_IP) {
      sawAnswer = true;
      continue;
    }
    if (line === "fallthrough") {
      sawFallthrough = true;
      continue;
    }
    return null;
  }
  return null;
}

function parseTemplateAAAABlock(
  lines: readonly string[],
  start: number,
  end: number
): number | null {
  let sawMatch = false;
  let sawRcode = false;
  let sawFallthrough = false;

  for (let i = start; i < end; i += 1) {
    const line = lines[i] ?? "";
    if (line === "}") {
      return sawMatch && sawRcode && sawFallthrough ? i + 1 : null;
    }
    if (isHackCorefileMatchPattern(COREFILE_MATCH_PATTERN.exec(line)?.[1])) {
      sawMatch = true;
      continue;
    }
    if (line === "rcode NOERROR") {
      sawRcode = true;
      continue;
    }
    if (line === "fallthrough") {
      sawFallthrough = true;
      continue;
    }
    return null;
  }
  return null;
}

function isOlderHackAlloyConfig(existing: string): boolean {
  const normalized = normalizeTrailingNewline(existing);
  const current = renderGlobalAlloyConfig();
  const legacyV2 = current.startsWith(ALLOY_LOGGING_PREFIX)
    ? current.slice(ALLOY_LOGGING_PREFIX.length)
    : null;
  const known = [
    normalizeTrailingNewline(current),
    normalizeTrailingNewline(LEGACY_ALLOY_V1),
    ...(legacyV2 !== null ? [normalizeTrailingNewline(legacyV2)] : []),
  ];
  return known.includes(normalized);
}

function isOlderHackLokiConfig(existing: string): boolean {
  const normalized = normalizeTrailingNewline(existing);
  const current = renderGlobalLokiConfigYaml();
  const legacyWithoutIngester = current.replace(LOKI_INGESTER_BLOCK, "");
  return (
    normalized === normalizeTrailingNewline(current) ||
    normalized === normalizeTrailingNewline(legacyWithoutIngester)
  );
}

const ALLOWED_SCHEMA_NODE_KEYS: ReadonlySet<string> = new Set([
  "$schema",
  "$defs",
  "$ref",
  "title",
  "description",
  "type",
  "const",
  "enum",
  "properties",
  "required",
  "additionalProperties",
  "items",
  "minItems",
  "minimum",
  "maximum",
  "minLength",
  "pattern",
  "anyOf",
  "oneOf",
  "patternProperties",
  "default",
  "examples",
]);

const EXACT_SCHEMA_SCALAR_KEYS = [
  "type",
  "const",
  "minimum",
  "maximum",
  "minLength",
  "minItems",
  "pattern",
] as const;

function jsonValuesEqual(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

function isSubsetEnum(existing: unknown, current: unknown): boolean {
  if (!(Array.isArray(existing) && Array.isArray(current))) {
    return false;
  }
  return existing.every((item) =>
    current.some((candidate) => jsonValuesEqual(item, candidate))
  );
}

function isValidRequiredList(opts: {
  readonly required: unknown;
  readonly currentProps: Record<string, unknown> | null;
  readonly retiredKeys: ReadonlySet<string>;
}): boolean {
  if (!Array.isArray(opts.required)) {
    return false;
  }
  return opts.required.every(
    (entry) =>
      typeof entry === "string" &&
      (opts.retiredKeys.has(entry) ||
        (opts.currentProps !== null && Object.hasOwn(opts.currentProps, entry)))
  );
}

function getSchemaBranches(current: Record<string, unknown>): unknown[] | null {
  if (Array.isArray(current.anyOf)) {
    return current.anyOf;
  }
  if (Array.isArray(current.oneOf)) {
    return current.oneOf;
  }
  return null;
}

function matchesAnyCurrentBranch(
  existing: Record<string, unknown>,
  current: Record<string, unknown>,
  retiredKeys: ReadonlySet<string>
): boolean {
  const branches = getSchemaBranches(current);
  if (!branches) {
    return false;
  }
  return branches.some(
    (branch) =>
      isPlainRecord(branch) && isOlderSchemaNode(existing, branch, retiredKeys)
  );
}

function validateSchemaAdditionalProperties(
  existing: unknown,
  current: unknown
): boolean {
  if (typeof existing === "boolean") {
    return current === undefined || typeof current === "boolean";
  }
  if (isPlainRecord(existing) && isPlainRecord(current)) {
    return isOlderSchemaNode(existing, current, new Set());
  }
  return false;
}

function validateSchemaPropertiesMap(opts: {
  readonly existingProps: Record<string, unknown>;
  readonly currentProps: Record<string, unknown>;
  readonly retiredKeys: ReadonlySet<string>;
}): boolean {
  for (const [key, value] of Object.entries(opts.existingProps)) {
    if (opts.retiredKeys.has(key)) {
      if (!isPlainRecord(value)) {
        return false;
      }
      continue;
    }
    const currentChild = opts.currentProps[key];
    if (!(isPlainRecord(value) && isPlainRecord(currentChild))) {
      return false;
    }
    if (!isOlderSchemaNode(value, currentChild, new Set())) {
      return false;
    }
  }
  return true;
}

function validateSchemaBranchArray(
  existing: unknown,
  current: Record<string, unknown>
): boolean {
  if (!Array.isArray(existing)) {
    return false;
  }
  return existing.every(
    (branch) =>
      isPlainRecord(branch) &&
      (isOlderSchemaNode(branch, current, new Set()) ||
        matchesAnyCurrentBranch(branch, current, new Set()))
  );
}

function validateSchemaScalarConstraints(
  existing: Record<string, unknown>,
  current: Record<string, unknown>
): boolean {
  for (const key of EXACT_SCHEMA_SCALAR_KEYS) {
    if (
      existing[key] !== undefined &&
      !jsonValuesEqual(existing[key], current[key])
    ) {
      return false;
    }
  }
  if (
    existing.enum !== undefined &&
    !isSubsetEnum(existing.enum, current.enum)
  ) {
    return false;
  }
  if (
    existing.additionalProperties !== undefined &&
    !validateSchemaAdditionalProperties(
      existing.additionalProperties,
      current.additionalProperties
    )
  ) {
    return false;
  }
  return true;
}

function validateSchemaNestedStructures(
  existing: Record<string, unknown>,
  current: Record<string, unknown>,
  retiredKeys: ReadonlySet<string>
): boolean {
  const currentProps = isPlainRecord(current.properties)
    ? current.properties
    : null;
  if (
    existing.required !== undefined &&
    !isValidRequiredList({
      required: existing.required,
      currentProps,
      retiredKeys,
    })
  ) {
    return false;
  }
  if (existing.properties !== undefined) {
    if (!(isPlainRecord(existing.properties) && currentProps !== null)) {
      return false;
    }
    if (
      !validateSchemaPropertiesMap({
        existingProps: existing.properties,
        currentProps,
        retiredKeys,
      })
    ) {
      return false;
    }
  }
  if (existing.items !== undefined) {
    if (!(isPlainRecord(existing.items) && isPlainRecord(current.items))) {
      return false;
    }
    if (!isOlderSchemaNode(existing.items, current.items, new Set())) {
      return false;
    }
  }
  return true;
}

function isOlderSchemaNode(
  existing: Record<string, unknown>,
  current: Record<string, unknown>,
  retiredKeys: ReadonlySet<string>
): boolean {
  for (const key of Object.keys(existing)) {
    if (!ALLOWED_SCHEMA_NODE_KEYS.has(key)) {
      return false;
    }
  }

  const currentHasBranches = getSchemaBranches(current) !== null;
  const existingHasBranches = getSchemaBranches(existing) !== null;
  if (currentHasBranches && !existingHasBranches) {
    return matchesAnyCurrentBranch(existing, current, retiredKeys);
  }

  if (!validateSchemaScalarConstraints(existing, current)) {
    return false;
  }
  if (!validateSchemaNestedStructures(existing, current, retiredKeys)) {
    return false;
  }
  if (
    existing.anyOf !== undefined &&
    !validateSchemaBranchArray(existing.anyOf, current)
  ) {
    return false;
  }
  if (
    existing.oneOf !== undefined &&
    !validateSchemaBranchArray(existing.oneOf, current)
  ) {
    return false;
  }
  return true;
}

function expectedSchemaInfo(kind: GlobalManagedAssetKind): {
  readonly title: string;
  readonly current: Record<string, unknown>;
  readonly retiredKeys: ReadonlySet<string>;
} | null {
  let rendered: string;
  let title: string;
  let retiredKeys: ReadonlySet<string> = new Set();

  switch (kind) {
    case "config-schema":
      rendered = renderProjectConfigSchemaJson();
      title = "hack.config.json";
      retiredKeys = RETIRED_CONFIG_SCHEMA_PROPERTIES;
      break;
    case "env-schema":
      rendered = renderProjectEnvSchemaJson();
      title = "hack.env.json";
      break;
    case "managed-env-schema":
      rendered = renderProjectManagedEnvSchemaJson();
      title = "hack.env.managed.json";
      break;
    case "branches-schema":
      rendered = renderProjectBranchesSchemaJson();
      title = "hack.branches.json";
      break;
    default:
      return null;
  }

  const parsed: unknown = JSON.parse(rendered);
  if (!isPlainRecord(parsed)) {
    return null;
  }
  return {
    title,
    current: parsed,
    retiredKeys,
  };
}

function isOlderHackSchema(
  existing: string,
  kind: GlobalManagedAssetKind
): boolean {
  const expected = expectedSchemaInfo(kind);
  if (!expected) {
    return false;
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(existing);
  } catch {
    return false;
  }

  if (!isPlainRecord(parsed)) {
    return false;
  }
  if (
    parsed.$schema !== SCHEMA_DRAFT_2020_12 ||
    parsed.title !== expected.title ||
    parsed.type !== "object" ||
    !isPlainRecord(parsed.properties)
  ) {
    return false;
  }

  for (const key of Object.keys(parsed)) {
    if (!ALLOWED_SCHEMA_TOP_KEYS.has(key)) {
      return false;
    }
  }
  if (!isOlderSchemaNode(parsed, expected.current, expected.retiredKeys)) {
    return false;
  }

  return normalizeTrailingNewline(existing) === JSON.stringify(parsed, null, 2);
}

export function isOlderHackManagedAsset(opts: {
  readonly kind: GlobalManagedAssetKind;
  readonly existing: string;
  readonly content: string;
}): boolean {
  if (
    normalizeTrailingNewline(opts.existing) ===
    normalizeTrailingNewline(opts.content)
  ) {
    return true;
  }
  switch (opts.kind) {
    case "corefile":
      return isOlderHackCorefile(opts.existing);
    case "alloy":
      return isOlderHackAlloyConfig(opts.existing);
    case "loki":
      return isOlderHackLokiConfig(opts.existing);
    case "config-schema":
    case "env-schema":
    case "managed-env-schema":
    case "branches-schema":
      return isOlderHackSchema(opts.existing, opts.kind);
    default:
      return false;
  }
}

export function classifyGlobalManagedAsset(opts: {
  readonly kind: GlobalManagedAssetKind;
  readonly existing: string | null;
  readonly content: string;
}): GlobalAssetClassification {
  if (opts.existing === null) {
    return "missing";
  }
  if (
    normalizeTrailingNewline(opts.existing) ===
    normalizeTrailingNewline(opts.content)
  ) {
    return "unchanged";
  }
  return isOlderHackManagedAsset({
    kind: opts.kind,
    existing: opts.existing,
    content: opts.content,
  })
    ? "older-hack"
    : "hand-edited";
}

async function applyOlderHackAssetUpdates(opts: {
  readonly assets: readonly GlobalManagedAsset[];
  readonly now?: Date;
  readonly confirm: typeof confirmSafe;
  readonly written: string[];
  readonly backups: { readonly path: string; readonly backupPath: string }[];
  readonly kept: string[];
}): Promise<void> {
  if (opts.assets.length === 0) {
    return;
  }
  const countLabel =
    opts.assets.length === 1
      ? "1 Hack-managed file"
      : `${opts.assets.length} Hack-managed files`;
  const fileList = opts.assets.map((asset) => `- ${asset.path}`).join("\n");
  const ok = await opts.confirm({
    message: `Update ${countLabel} from an older Hack rendering?\n${fileList}\nCurrent copies will be backed up as .bak-<UTC> before replacing.`,
    initialValue: true,
    nonInteractive: "decline",
  });
  if (!ok) {
    for (const asset of opts.assets) {
      opts.kept.push(asset.path);
    }
    logger.info({
      message: `Kept ${countLabel} from an older Hack rendering.`,
    });
    return;
  }
  const batchBackups: { readonly path: string; readonly backupPath: string }[] =
    [];
  for (const asset of opts.assets) {
    const backupPath = await backupExistingFile({
      path: asset.path,
      now: opts.now,
    });
    await writeTextFileIfChanged(asset.path, asset.content);
    opts.written.push(asset.path);
    const entry = { path: asset.path, backupPath };
    opts.backups.push(entry);
    batchBackups.push(entry);
  }
  logger.info({
    message: [
      `Updated ${countLabel}; previous copies backed up:`,
      ...batchBackups.map((entry) => `- ${entry.backupPath}`),
    ].join("\n"),
  });
}

async function applyHandEditedAssetUpdates(opts: {
  readonly assets: readonly GlobalManagedAsset[];
  readonly now?: Date;
  readonly confirm: typeof confirmSafe;
  readonly written: string[];
  readonly backups: { readonly path: string; readonly backupPath: string }[];
  readonly kept: string[];
}): Promise<void> {
  for (const asset of opts.assets) {
    const ok = await opts.confirm({
      message: `Overwrite existing file?\n${asset.path}\nIt differs from Hack's rendering (edited by hand). The current copy will be backed up as .bak-<UTC> first.`,
      initialValue: false,
      nonInteractive: "accept-default",
    });
    if (!ok) {
      opts.kept.push(asset.path);
      continue;
    }
    const backupPath = await backupExistingFile({
      path: asset.path,
      now: opts.now,
    });
    await writeTextFileIfChanged(asset.path, asset.content);
    opts.written.push(asset.path);
    opts.backups.push({ path: asset.path, backupPath });
    logger.warn({
      message: `Replaced ${asset.path}; previous copy backed up at ${backupPath}`,
    });
  }
}

export async function writeGlobalManagedAssets(opts: {
  readonly assets: readonly GlobalManagedAsset[];
  /** Injected for tests; defaults to the current time. */
  readonly now?: Date;
  /** Injected for tests; defaults to `confirmSafe`. */
  readonly confirm?: typeof confirmSafe;
}): Promise<GlobalManagedAssetsWriteResult> {
  const written: string[] = [];
  const backups: { readonly path: string; readonly backupPath: string }[] = [];
  const kept: string[] = [];

  const olderHack: GlobalManagedAsset[] = [];
  const handEdited: GlobalManagedAsset[] = [];

  for (const asset of opts.assets) {
    const existing = await readTextFile(asset.path);
    const kind = classifyGlobalManagedAsset({
      kind: asset.kind,
      existing,
      content: asset.content,
    });
    if (kind === "unchanged") {
      continue;
    }
    if (kind === "missing") {
      await writeTextFileIfChanged(asset.path, asset.content);
      written.push(asset.path);
      continue;
    }
    if (kind === "older-hack") {
      olderHack.push(asset);
    } else {
      handEdited.push(asset);
    }
  }

  const confirmFn = opts.confirm ?? confirmSafe;
  await applyOlderHackAssetUpdates({
    assets: olderHack,
    now: opts.now,
    confirm: confirmFn,
    written,
    backups,
    kept,
  });
  await applyHandEditedAssetUpdates({
    assets: handEdited,
    now: opts.now,
    confirm: confirmFn,
    written,
    backups,
    kept,
  });

  return { written, backups, kept };
}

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
import { createHash } from "node:crypto";
import { DEFAULT_CADDY_IP } from "../constants.ts";
import {
  renderGlobalAlloyConfig,
  renderGlobalLokiConfigYaml,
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

// A subset of the current schema can also be a user's stricter schema.
// Match only complete renderings of the same kind. Each comment names a
// release that produced those bytes. To add a released version, run its
// renderProject*SchemaJson in src/templates.ts and hash the UTF-8 result
// after normalizeTrailingNewline. Unknown versions get a separate prompt.
const RELEASED_SCHEMAS = {
  "config-schema": new Set([
    "a4aecbc79f59632097ae80992ad7305df60d96ec7f7a6d6f903a8828d59aaa87", // v3.0.0
    "490bfd9f8ea79f9e17b59039a65ef67b199a42445ba100eb5182feb0eb849fb2", // v3.1.0
    "300cae158c2cb863ab93f1c543c113a5adc50460fa5f1c215b165956ed5619be", // v3.5.0
    "21c45528be64be9ffd48d6ffaf14cdb4c97f8fc183f9c6cbc7b3ded1b8995c4b", // v4.0.0
    "84faf677e1f96c92dca120031b2279145a3a193c75be5f02e664944dd1c47ca1", // v4.2.6
    "f94a33651eaab940d9dd877270abebd48adb46d5588e8fe34db9f426b696daee", // v5.0.0-next.9
    "40f9fb81413d4a935debe5ba3c78857f21814e3784ab87fcfd09973c2adf9b9f", // v5.0.0-next.13
    "d051ac0107b681cdf2c3f16c88a048f1a88f39947d16f9dd8a03b88b9d1285d0", // v5.0.0-next.17
    "8ede3fab44136875bfda663d7b59f580a76253b62997cc213bb7265d63bda108", // v5.0.0-next.18
    "8cde8c69349be79137986863dd27f5b6e34c544e467a61c7cff8e59ff1feedd9", // v5.0.0-next.19
    "052cd68d141aa87adc24c7a3bb9acc38ed1fdfa723140928024ddfe0023a045e", // v5.0.0-next.21
    "9e0f2afba11cdc58e30aa2a5301f506cede4ae29ed92c6285cef2d91bf2b80bd", // v5.0.0-next.23
    "f399e1504f7090fc26ac99a34d1dcb450dfaa9e627a4493f9de340d978c3ed27", // v5.0.0-next.25
    "9c1c449c9cfe0cdba709d59dfcb28d6b7bb6702639ff36d3b59b91826cf204e8", // v5.0.0-next.36
  ]),
  "branches-schema": new Set([
    "2efe4bdb0a95ecefaa886e816988e780720b7cdeac2a0bfd6b26812112deb851", // v3.0.0
    "4414adba60b12b3dd7f13ce00250f668d87e2d3f21f765c33d18f525e0928a42", // v4.2.7
  ]),
  "env-schema": new Set([
    "be2bae381a7e1c9cd92ac05c4d7099d2f4707cdb0feea099719892601632d687", // v3.0.0
  ]),
  "managed-env-schema": new Set([
    "590817d8af803679107deea84ac29060c502f6ca3b2ef35192e8ed3d10a9bfcd", // v3.0.0
  ]),
} as const;

function isOlderHackSchema(
  existing: string,
  kind: keyof typeof RELEASED_SCHEMAS
): boolean {
  const digest = createHash("sha256")
    .update(normalizeTrailingNewline(existing))
    .digest("hex");
  return RELEASED_SCHEMAS[kind].has(digest);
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

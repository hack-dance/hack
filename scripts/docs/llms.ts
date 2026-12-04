import { createRequire } from "node:module";
import { resolve } from "node:path";

export const SITE_ORIGIN = "https://hack.foo";

const docTargetPattern =
  /^(?:https:\/\/hack\.foo)?(\/docs\/(?:v4|v5)(?:\.md\/?|\/[^?#\s)>]*)?)(\?[^#\s)>]*)?(#[^)\s>]*)?$/;
const llmsTargetPattern =
  /^(?:https:\/\/hack\.foo)?(\/(?:v4|v5)\/llms(?:-full)?\.txt)(\?[^#\s)>]*)?(#[^)\s>]*)?$/;
const customHeadingIdPattern = /\s*\[#([^\]]+)\]\s*$/;
const htmlCommentOnlyPattern = /^(?:<!--(?:(?!-->)[\s\S])*-->[ \t\r\n]*)+$/;

interface MdastPoint {
  readonly line: number;
  readonly column: number;
  readonly offset?: number;
}

interface MdastPosition {
  readonly start: MdastPoint;
  readonly end: MdastPoint;
}

interface MdastNode {
  readonly type: string;
  readonly depth?: number;
  readonly url?: string;
  readonly value?: string;
  readonly children?: readonly MdastNode[];
  readonly position?: MdastPosition;
}

type FromMarkdownFn = (
  value: string,
  options?: {
    readonly extensions?: readonly unknown[];
    readonly mdastExtensions?: readonly unknown[];
  }
) => MdastNode;
type ToStringFn = (node: MdastNode) => string;
type SluggerCtor = new () => { slug(value: string): string };
type GfmTableExtensionFn = () => unknown;

const repositoryRoot = resolve(import.meta.dir, "../..");
const siteRequire = createRequire(resolve(repositoryRoot, "site/package.json"));
const { fromMarkdown } = (await import(
  siteRequire.resolve("mdast-util-from-markdown")
)) as { fromMarkdown: FromMarkdownFn };
const { gfmTable } = (await import(
  siteRequire.resolve("micromark-extension-gfm-table")
)) as { gfmTable: GfmTableExtensionFn };
const { gfmTableFromMarkdown } = (await import(
  siteRequire.resolve("mdast-util-gfm-table")
)) as { gfmTableFromMarkdown: GfmTableExtensionFn };
const { toString: mdastToString } = (await import(
  siteRequire.resolve("mdast-util-to-string")
)) as { toString: ToStringFn };
const { default: GithubSlugger } = (await import(
  siteRequire.resolve("github-slugger")
)) as { default: SluggerCtor };

export interface LlmsPageEntry {
  readonly slug: string;
  readonly title: string;
  readonly text: string;
}

export interface MarkdownDocumentSource {
  readonly revision: string;
  readonly label: string;
  readonly file: string;
  readonly explicit: boolean;
}

export interface MarkdownDocumentInput {
  readonly title: string;
  readonly file: string;
  readonly text: string;
  readonly source: MarkdownDocumentSource;
}

export type DocsVersion = "v4" | "v5";

export interface RewriteMarkdownLinksOptions {
  readonly rewriteAutolinks: boolean;
  readonly transform: (target: string) => string;
  readonly shouldConvertImageToLink?: (
    rawTarget: string,
    replacement: string
  ) => boolean;
}

interface TextEdit {
  readonly start: number;
  readonly end: number;
  readonly replacement: string;
}

interface DestinationToken {
  readonly start: number;
  readonly end: number;
  readonly isAngle: boolean;
  readonly rawUrl: string;
}

function visitMdast(node: MdastNode, visitor: (node: MdastNode) => void): void {
  visitor(node);
  for (const child of node.children ?? []) {
    visitMdast(child, visitor);
  }
}

function skipDestinationLeadingWhitespace(
  content: string,
  from: number,
  limit: number
): number {
  let pos = from;
  while (pos < limit) {
    const ch = content[pos];
    if (ch === " " || ch === "\t" || ch === "\r") {
      pos += 1;
    } else if (ch === "\n") {
      pos += 1;
      while (
        pos < limit &&
        (content[pos] === " " || content[pos] === "\t" || content[pos] === ">")
      ) {
        pos += 1;
      }
    } else {
      break;
    }
  }
  return pos;
}

function readAngleDestinationToken(
  content: string,
  tokenStart: number,
  limit: number
): DestinationToken | null {
  let pos = tokenStart + 1;
  while (pos < limit) {
    if (content[pos] === "\\" && pos + 1 < limit) {
      pos += 2;
    } else if (content[pos] === ">") {
      return {
        start: tokenStart,
        end: pos + 1,
        isAngle: true,
        rawUrl: content.slice(tokenStart + 1, pos),
      };
    } else {
      pos += 1;
    }
  }
  return null;
}

function readBareDestinationToken(
  content: string,
  tokenStart: number,
  limit: number
): DestinationToken | null {
  let pos = tokenStart;
  let parenDepth = 0;
  while (pos < limit) {
    const ch = content[pos];
    if (ch === "\\" && pos + 1 < limit) {
      pos += 2;
    } else if (ch === "(") {
      parenDepth += 1;
      pos += 1;
    } else if (ch === ")") {
      if (parenDepth === 0) {
        break;
      }
      parenDepth -= 1;
      pos += 1;
    } else if (ch === " " || ch === "\t" || ch === "\n" || ch === "\r") {
      break;
    } else {
      pos += 1;
    }
  }
  if (pos === tokenStart) {
    return null;
  }
  return {
    start: tokenStart,
    end: pos,
    isAngle: false,
    rawUrl: content.slice(tokenStart, pos),
  };
}

function readDestinationToken(
  content: string,
  from: number,
  limit: number
): DestinationToken | null {
  const pos = skipDestinationLeadingWhitespace(content, from, limit);
  if (pos >= limit) {
    return null;
  }
  return content[pos] === "<"
    ? readAngleDestinationToken(content, pos, limit)
    : readBareDestinationToken(content, pos, limit);
}

function findLinkDestinationStart(
  content: string,
  node: MdastNode,
  start: number,
  end: number
): number | null {
  const lastChild = node.children?.at(-1);
  let pos = lastChild?.position?.end.offset ?? start + 1;
  while (pos + 1 < end) {
    if (content[pos] === "\\" && pos + 1 < end) {
      pos += 2;
      continue;
    }
    if (content[pos] === "]" && content[pos + 1] === "(") {
      return pos + 2;
    }
    pos += 1;
  }
  return null;
}

function skipInlineCodeSpan(
  content: string,
  start: number,
  end: number
): number {
  let fenceLen = 0;
  while (start + fenceLen < end && content[start + fenceLen] === "`") {
    fenceLen += 1;
  }
  const fence = "`".repeat(fenceLen);
  let close = content.indexOf(fence, start + fenceLen);
  while (close !== -1 && close + fenceLen <= end) {
    if (content[close - 1] !== "`" && content[close + fenceLen] !== "`") {
      return close + fenceLen;
    }
    close = content.indexOf(fence, close + 1);
  }
  return start + fenceLen;
}

function findImageDestinationStart(
  content: string,
  start: number,
  end: number
): number | null {
  let pos = start + 2;
  let depth = 1;
  while (pos < end) {
    const ch = content[pos];
    if (ch === "\\" && pos + 1 < end) {
      pos += 2;
      continue;
    }
    if (ch === "`") {
      pos = skipInlineCodeSpan(content, pos, end);
      continue;
    }
    if (ch === "[") {
      depth += 1;
    } else if (ch === "]") {
      depth -= 1;
      if (depth === 0 && content[pos + 1] === "(") {
        return pos + 2;
      }
    }
    pos += 1;
  }
  return null;
}

function findInlineDestinationStart(
  content: string,
  node: MdastNode,
  start: number,
  end: number
): number | null {
  return node.type === "link"
    ? findLinkDestinationStart(content, node, start, end)
    : findImageDestinationStart(content, start, end);
}

function findDefinitionDestinationStart(
  content: string,
  start: number,
  end: number
): number | null {
  let pos = start + 1;
  while (pos + 1 < end) {
    if (content[pos] === "\\" && pos + 1 < end) {
      pos += 2;
    } else if (content[pos] === "]" && content[pos + 1] === ":") {
      return pos + 2;
    } else {
      pos += 1;
    }
  }
  return null;
}

function collectLinkEdit(
  content: string,
  node: MdastNode,
  options: RewriteMarkdownLinksOptions,
  edits: TextEdit[]
): void {
  const start = node.position?.start.offset;
  const end = node.position?.end.offset;
  if (start === undefined || end === undefined) {
    return;
  }
  if (
    node.type === "link" &&
    content[start] === "<" &&
    content[end - 1] === ">"
  ) {
    if (!options.rewriteAutolinks) {
      return;
    }
    const rawUrl = content.slice(start + 1, end - 1);
    const nextUrl = options.transform(rawUrl);
    if (nextUrl !== rawUrl) {
      edits.push({ start, end, replacement: `<${nextUrl}>` });
    }
    return;
  }
  const destStart =
    node.type === "definition"
      ? findDefinitionDestinationStart(content, start, end)
      : findInlineDestinationStart(content, node, start, end);
  if (destStart === null) {
    return;
  }
  const token = readDestinationToken(content, destStart, end);
  if (!token) {
    return;
  }
  const nextUrl = options.transform(token.rawUrl);
  if (nextUrl !== token.rawUrl) {
    edits.push({
      start: token.start,
      end: token.end,
      replacement: token.isAngle ? `<${nextUrl}>` : nextUrl,
    });
  }
  if (
    node.type === "image" &&
    content[start] === "!" &&
    options.shouldConvertImageToLink?.(token.rawUrl, nextUrl)
  ) {
    edits.push({ start, end: start + 1, replacement: "View image: " });
  }
}

/**
 * Rewrite Markdown links, images, definitions, and (optionally) autolinks using
 * CommonMark AST positions so code blocks, inline code, and HTML blocks remain
 * byte-for-byte untouched.
 */
export function rewriteMarkdownLinks(
  content: string,
  options: RewriteMarkdownLinksOptions
): string {
  const tree = fromMarkdown(content);
  const edits: TextEdit[] = [];
  visitMdast(tree, (node) => {
    if (
      node.type === "link" ||
      node.type === "image" ||
      node.type === "definition"
    ) {
      collectLinkEdit(content, node, options, edits);
    }
  });
  if (edits.length === 0) {
    return content;
  }
  edits.sort((a, b) => b.start - a.start);
  let output = content;
  for (const edit of edits) {
    output =
      output.slice(0, edit.start) + edit.replacement + output.slice(edit.end);
  }
  return output;
}

/** Public Markdown route for a versioned docs page (same URL as HTML plus `.md`). */
export function documentMarkdownRoute(version: string, slug: string): string {
  return `/docs/${version}${slug === "index" ? "" : `/${slug}`}.md`;
}

/** Absolute public Markdown URL for a versioned docs page. */
export function documentMarkdownUrl(version: string, slug: string): string {
  return `${SITE_ORIGIN}${documentMarkdownRoute(version, slug)}`;
}

/**
 * Rewrite an internal docs or LLM-export link target into an absolute URL that
 * an agent reading a raw `.md` document can fetch directly.
 */
export function rewriteMarkdownExportTarget(target: string): string {
  const docMatch = docTargetPattern.exec(target);
  if (docMatch) {
    const rawPath = (docMatch[1] ?? "").replace(/\/+$/, "");
    const query = docMatch[2] ?? "";
    const fragment = docMatch[3] ?? "";
    const path = rawPath.endsWith(".md") ? rawPath : `${rawPath}.md`;
    return `${SITE_ORIGIN}${path}${query}${fragment}`;
  }
  const llmsMatch = llmsTargetPattern.exec(target);
  if (llmsMatch) {
    const path = llmsMatch[1] ?? "";
    const query = llmsMatch[2] ?? "";
    const fragment = llmsMatch[3] ?? "";
    return `${SITE_ORIGIN}${path}${query}${fragment}`;
  }
  return target;
}

/** Rewrite internal docs links outside fenced, indented, HTML, and inline code to absolute `.md` URLs. */
export function rewriteMarkdownExportLinks(content: string): string {
  return rewriteMarkdownLinks(content, {
    rewriteAutolinks: true,
    transform: rewriteMarkdownExportTarget,
  });
}

/** Extract all CommonMark link, image, definition, and autolink destinations. */
export function extractMarkdownLinkTargets(content: string): string[] {
  const targets: string[] = [];
  visitMdast(fromMarkdown(content), (node) => {
    if (
      (node.type === "link" ||
        node.type === "image" ||
        node.type === "definition") &&
      node.url
    ) {
      targets.push(node.url);
    }
  });
  return targets;
}

/**
 * Compute Fumadocs / github-slugger heading anchor slugs present in a Markdown
 * document, covering ATX headings, Setext headings, custom `[#id]` overrides,
 * HTML entities, underscore preservation, and duplicate collision suffixes.
 */
export function extractMarkdownHeadingSlugs(content: string): Set<string> {
  const slugs = new Set<string>();
  const slugger = new GithubSlugger();
  visitMdast(fromMarkdown(content), (node) => {
    if (node.type !== "heading") {
      return;
    }
    const rawHeading = mdastToString(node).trim();
    const customMatch = customHeadingIdPattern.exec(rawHeading);
    if (customMatch?.[1]) {
      const id = customMatch[1].trim();
      if (id) {
        slugs.add(id);
      }
      return;
    }
    const slug = slugger.slug(rawHeading);
    if (slug) {
      slugs.add(slug);
    }
  });
  return slugs;
}

function trimBlankLines(content: string): string {
  const trimmed = content
    .replace(/^(?:[ \t]*\r?\n)+/, "")
    .replace(/(?:\r?\n[ \t]*)+$/, "");
  return /^[ \t]*$/.test(trimmed) ? "" : trimmed;
}

function findLeadingH1Node(tree: MdastNode): MdastNode | null {
  for (const child of tree.children ?? []) {
    if (
      child.type === "html" &&
      htmlCommentOnlyPattern.test((child.value ?? "").trim())
    ) {
      continue;
    }
    if (child.type === "heading" && child.depth === 1) {
      return child;
    }
    return null;
  }
  return null;
}

function leadingH1Span(content: string): {
  readonly lineStart: number;
  readonly lineEnd: number;
  readonly afterNewline: number;
} | null {
  const heading = findLeadingH1Node(fromMarkdown(content));
  const start = heading?.position?.start.offset;
  const end = heading?.position?.end.offset;
  if (start === undefined || end === undefined) {
    return null;
  }
  const previousNewline = start > 0 ? content.lastIndexOf("\n", start - 1) : -1;
  const candidateLineStart = previousNewline === -1 ? 0 : previousNewline + 1;
  const lineStart = /^[ \t]*$/.test(content.slice(candidateLineStart, start))
    ? candidateLineStart
    : start;
  let lineEnd = end;
  while (
    lineEnd < content.length &&
    (content[lineEnd] === " " || content[lineEnd] === "\t")
  ) {
    lineEnd += 1;
  }
  let afterNewline = lineEnd;
  if (content[afterNewline] === "\r" && content[afterNewline + 1] === "\n") {
    afterNewline += 2;
  } else if (content[afterNewline] === "\n") {
    afterNewline += 1;
  }
  return { lineStart, lineEnd, afterNewline };
}

/** Return the leading top-level H1 text outside code and HTML blocks, if present. */
export function extractLeadingMarkdownH1(content: string): string | null {
  const heading = findLeadingH1Node(fromMarkdown(content));
  if (!heading) {
    return null;
  }
  return mdastToString(heading).replace(/\s+/g, " ").trim();
}

/** Strip a leading top-level H1 outside code and HTML blocks without altering following indentation. */
export function stripLeadingMarkdownH1(content: string): string {
  const span = leadingH1Span(content);
  if (!span) {
    return trimBlankLines(content);
  }
  return trimBlankLines(
    content.slice(0, span.lineStart) + content.slice(span.afterNewline)
  );
}

/**
 * Align the document's leading H1 with the canonical manifest title so the
 * HTML page `<DocsTitle>`, `llms.txt` link text, and `.md` twin H1 agree,
 * without treating `# ` or Setext lines inside code or HTML blocks as headings.
 */
export function normalizeMarkdownTitle(content: string, title: string): string {
  const trimmed = trimBlankLines(content);
  const span = leadingH1Span(trimmed);
  if (!span) {
    return trimmed.trim().length > 0
      ? `# ${title}\n\n${trimmed}`
      : `# ${title}`;
  }
  return trimBlankLines(
    `${trimmed.slice(0, span.lineStart)}# ${title}${trimmed.slice(span.lineEnd)}`
  );
}

/** Extract inline backtick code span values from a short prose string such as an `llms.txt` description. */
export function extractBacktickCodeTokens(text: string): string[] {
  const tokens: string[] = [];
  visitMdast(fromMarkdown(text), (node) => {
    if (node.type === "inlineCode") {
      const token = (node.value ?? "").trim();
      if (token) {
        tokens.push(token);
      }
    }
  });
  return tokens;
}

export interface MarkdownTableRow {
  readonly headers: readonly string[];
  readonly cells: readonly string[];
}

export interface MarkdownProseExtract {
  readonly blocks: readonly string[];
  readonly tableRows: readonly MarkdownTableRow[];
}

function serializeMdastProse(node: MdastNode): string {
  if (node.type === "code" || node.type === "html") {
    return "";
  }
  if (node.type === "break") {
    return " ";
  }
  if (node.type === "inlineCode") {
    return `\`${node.value ?? ""}\``;
  }
  if (typeof node.value === "string") {
    return node.value;
  }
  return (node.children ?? []).map(serializeMdastProse).join("");
}

function normalizeProseText(node: MdastNode): string {
  return serializeMdastProse(node).replace(/\s+/g, " ").trim();
}

function collectMarkdownTableProse(
  tableNode: MdastNode,
  blocks: string[],
  tableRows: MarkdownTableRow[]
): void {
  const rows = (tableNode.children ?? []).filter(
    (child) => child.type === "tableRow"
  );
  const headers = (rows[0]?.children ?? []).map(normalizeProseText);
  for (const row of rows.slice(1)) {
    const cells = (row.children ?? []).map(normalizeProseText);
    for (const cell of cells) {
      if (cell) {
        blocks.push(cell);
      }
    }
    if (cells.length > 0) {
      tableRows.push({ headers, cells });
    }
  }
}

/**
 * Extract prose blocks and GFM table rows (excluding code and HTML blocks)
 * with inline code spans preserved using the same GFM table grammar as Fumadocs.
 */
export function extractMarkdownProse(content: string): MarkdownProseExtract {
  const blocks: string[] = [];
  const tableRows: MarkdownTableRow[] = [];
  const tree = fromMarkdown(content, {
    extensions: [gfmTable()],
    mdastExtensions: [gfmTableFromMarkdown()],
  });
  visitMdast(tree, (node) => {
    if (node.type === "paragraph" || node.type === "heading") {
      const normalized = normalizeProseText(node);
      if (normalized) {
        blocks.push(normalized);
      }
      return;
    }
    if (node.type === "table") {
      collectMarkdownTableProse(node, blocks, tableRows);
    }
  });
  return { blocks, tableRows };
}

/** Build the raw Markdown document served at `<page-url>.md`. */
export function renderMarkdownDocument(input: MarkdownDocumentInput): string {
  const rewritten = trimBlankLines(rewriteMarkdownExportLinks(input.text));
  const body = normalizeMarkdownTitle(rewritten, input.title);
  const sourceFile = input.source.explicit ? input.source.file : input.file;
  const sourceUrl = `https://github.com/hack-dance/hack/blob/${input.source.revision}/${input.source.file}`;
  return `${body}\n\n---\n\nSource: [${input.source.label} · ${sourceFile}](${sourceUrl}).\n`;
}

/** Shared curated one-line descriptions for `llms.txt` entries whose content matches across versions. */
const sharedSlugDescriptions: Readonly<Record<string, string>> = {
  // Start here
  index: "Documentation overview and entry points for Hack.",
  install: "Install the Hack CLI and set up local runtime prerequisites.",
  "getting-started":
    "Initialize and run your first local project with `hack up`.",
  upgrade: "Upgrade an existing Hack v4 installation and project to v5.",
  "release-notes":
    "Summary of Hack v5 changes, native preview, env layers, and retired commands.",
  env: "Environment variables, overlays, host/service scopes, and encrypted secrets.",
  lifecycle:
    "Host-side startup hooks and long-running lifecycle processes around `hack up`.",
  sessions: "Persistent project shells and tmux-backed workspaces.",
  dev: "Run a foreground project runner via `hack dev` and `.hack/dev.json` alongside an installed app.",
  cli: "Supported CLI command surface and decision guide for running commands.",
  troubleshooting:
    "Diagnostic checklist starting with `hack doctor` for common failures.",

  // Guides
  "guides/init-project": "Configure a repository under `.hack/` for Hack.",
  "guides/run-project":
    "Start, inspect, follow logs, and stop a project and its services.",
  "guides/machine-output":
    "Use `--json` stdout rules, exit codes, `ok` envelopes, and `--json --progress` streams in scripts.",
  "guides/parallel-work":
    "Isolate parallel feature branches and git worktrees with `--branch`.",
  "guides/share-environment":
    "Share environment config and encrypted secret keys safely across machines.",
  "guides/project-helpers":
    "Configure long-running host helpers (tunnels, proxies) and up-before lifecycle hooks.",
  "guides/development-runtime-safety":
    "Preserve hot reload in worktrees without runaway file watchers.",
  "guides/global-settings":
    "Machine-wide Hack configuration and default runtime settings.",
  "guides/dependency-cache-protocol":
    "Dependency installer and cache protocol for project services.",
  "guides/macos-browser-network":
    "macOS local DNS, HTTPS routing, and browser connectivity.",
  "guides/macos-certificate-trust": "Trust local HTTPS certificates on macOS.",
  "guides/linux-setup":
    "Configure Linux host DNS routing via `hack global install`, local CA trust via `hack global trust`, and the optional `hack daemon`.",
  "guides/linux-certificate-trust":
    "Configure Linux host trust env, distribution trust store (sudo), and browser CA trust.",
  "guides/install-plugin":
    "Install the v5 `hack` plugin (and optional `hack-mcp`) for Claude Code, Codex, Cursor, and T3 Code.",
  "guides/breaking-changes":
    "Breaking changes and retired commands moving from v4 to v5.",
  "guides/prereleases":
    "Prerelease channels, version pinning, and opting into candidate builds.",
  "guides/install-desktop": "Install the Hack Desktop preview application.",
  "guides/desktop-app":
    "Overview of the Hack Desktop preview app over the CLI.",
  "guides/slow-mac":
    "Diagnose and fix high CPU, fan noise, or slow project builds on macOS.",
  "guides/proxy-network-repair":
    "Repair the Docker-backed global proxy network when routing breaks.",

  // Cloud environments
  "guides/cloud-environments":
    "Overview of running Hack in cloud sandboxes and remote coding environments.",
  "guides/cloud-linux-docker":
    "Headless Hack setup on any Linux machine with Docker Engine.",
  "guides/cloud-dev-containers":
    "Run Hack inside GitHub Codespaces and dev containers.",
  "guides/cloud-claude-code":
    "Use Hack inside Claude Code on the web sandboxes.",
  "guides/cloud-cursor": "Use Hack inside Cursor cloud agent environments.",
  "guides/cloud-boat": "Use Hack inside boat.dev workspaces.",
  "guides/cloud-daytona": "Use Hack inside Daytona workspaces.",
  "guides/cloud-codex":
    "Status and limitations for OpenAI Codex cloud (Compose runtime unsupported without Docker; unverified slim env-only workflow).",
  "guides/codex-managed-environments":
    "Run Hack in managed coding-agent containers and slim execution mode.",

  // Recipes
  "recipes/overview":
    "Step-by-step copy-paste recipes for everyday workflows and external tools.",
  "recipes/cli-sign-in":
    "Authenticate an external CLI automatically during project startup.",
  "recipes/tunnels": "Expose a local Hack service through a tunnel.",
  "recipes/remote-database":
    "Connect local services to a remote database safely.",
  "recipes/migrations":
    "Run database migrations in the right service or host context.",
  "recipes/environments": "Switch between environment overlays cleanly.",
  "recipes/deps-service":
    "Install Node or Bun dependencies inside a dedicated deps service.",
  "recipes/dependency-directories":
    "Choose where `node_modules`, virtualenvs, caches, and build outputs live.",
  "recipes/cleanup":
    "Clean up branch instances, git worktrees, and Docker volumes.",
  "recipes/config-examples":
    "Complete copy-paste `.hack/` project configurations for common stacks.",
  "recipes/common-pitfalls":
    "Common Hack configuration mistakes and how to fix them.",

  // Native
  "native/start":
    "Quick start for trying the native backend preview on Apple Silicon.",
  "native/overview":
    "Overview of the opt-in native backend (beta) and how it compares to Compose.",
  "native/try-it":
    "Walkthrough for running a project on the native backend preview.",
  "native/preflight":
    "Run `--native-preflight` to inspect Compose compatibility blockers.",
  "native/setup":
    "Prepare native runtime assets and prerequisites on Apple Silicon.",
  "native/log-follow":
    "Follow live native service logs and understand idle-stop behavior.",
  "native/limits":
    "Supported commands and known limits of the native backend preview.",
  "native/install":
    "Install a pinned v5 prerelease bundle with the native runtime.",
  "native/existing-compose-project":
    "Adapt an existing Compose project to run on the native backend.",
  "native/reference": "Index map of native backend reference documents.",
  "native/authored-commands":
    "Command contract for native-authored project workflows.",
  "native/config-import":
    "How native config import translates Compose files and fields.",
  "native/full-reference":
    "Full technical reference for the native candidate runtime.",

  // Reference
  "reference/overview":
    "Overview of reference schemas, command contracts, and JSON reports.",
  "reference/cli":
    "Complete generated CLI command, subcommand, and flag reference.",
  "reference/configuration-fields":
    "Schema fields for `.hack/hack.config.json` and environment configuration.",
  "reference/command-contracts":
    "JSON output envelopes, bare reports, exit codes, and streamed records.",
  "reference/authored-schema-fields":
    "Schema fields for native-authored project configuration.",
  "reference/project-env-reports":
    "JSON report shapes for project status and environment inspection.",
  "reference/mcp-tools": "Tool definitions exposed by `hack mcp serve`.",
  "reference/mcp-fields":
    "Exact MCP tool input schemas and structured result fields.",
  "reference/mcp-logs": "Log streaming and inspection behavior through MCP.",
};

/** Version-specific curated descriptions where v4 and v5 pages diverge. */
const versionSlugDescriptions: Readonly<
  Record<DocsVersion, Readonly<Record<string, string>>>
> = {
  v4: {
    core: "Core v4 workflow: local project orchestration, stable hostnames, env, lifecycle, sessions, and `hack doctor`.",
    architecture:
      "System architecture: Caddy proxy, CoreDNS, logging stack, optional `hackd` daemon, and Compose networks.",
    "agent-handoff":
      "Context, agent instructions, and versioned LLM index URLs for handing a Hack v4 repo to an agent.",
    integrations:
      "Local helper setup, `hack setup sync`, `hack agent prime`, optional native plugin, and `hack mcp serve`.",
    "guides/run-commands":
      "Choose between `hack exec`, `hack run`, and `hack host exec` for container vs host commands.",
    "guides/agent-first-setup":
      "Agent-driven project onboarding via `hack init --with`, `hack agent onboard`, and partial adoption.",
    reference:
      "Index of Hack v4 CLI, architecture, environment, session, extension, and beta documentation.",
    "reference/diagnostic-reports":
      "JSON report shapes for doctor, update, host telemetry, and v4 setup diagnostics.",
  },
  v5: {
    core: "Core concepts: projects, instances, services, local URLs, `.hack/` config, and Compose/native backends.",
    architecture:
      "System architecture, proxy network, daemon, and container runtime layers.",
    "agent-handoff":
      "Context, agent instructions, and raw Markdown URLs for handing a Hack repo to an agent.",
    integrations:
      "Opt-in `hack` plugin skills and optional `hack mcp serve` integration (automatic instruction injection retired).",
    "guides/run-commands":
      "Choose between `hack exec`, `hack run`, and `hack host exec`, plus `hack files` and env overlays/scopes.",
    "guides/agent-first-setup":
      "Explicit opt-in agent onboarding (`hack agent onboard`) without modifying `AGENTS.md` or `CLAUDE.md`.",
    reference:
      "Index of Hack CLI, architecture, environment, session, and reference documentation.",
    "reference/diagnostic-reports":
      "JSON report shapes for doctor, `hack update`, host telemetry, and native config diagnostics.",
  },
};

const startHereOrder = [
  "index",
  "install",
  "getting-started",
  "upgrade",
  "release-notes",
  "core",
  "env",
  "lifecycle",
  "sessions",
  "dev",
  "agent-handoff",
  "integrations",
  "cli",
  "architecture",
  "troubleshooting",
];

const guidesOrder = [
  "guides/init-project",
  "guides/run-project",
  "guides/run-commands",
  "guides/machine-output",
  "guides/parallel-work",
  "guides/share-environment",
  "guides/project-helpers",
  "guides/development-runtime-safety",
  "guides/global-settings",
  "guides/dependency-cache-protocol",
  "guides/macos-browser-network",
  "guides/macos-certificate-trust",
  "guides/linux-setup",
  "guides/linux-certificate-trust",
  "guides/install-plugin",
  "guides/agent-first-setup",
  "guides/breaking-changes",
  "guides/prereleases",
  "guides/install-desktop",
  "guides/desktop-app",
  "guides/slow-mac",
  "guides/proxy-network-repair",
];

const cloudEnvironmentsOrder = [
  "guides/cloud-environments",
  "guides/cloud-linux-docker",
  "guides/cloud-dev-containers",
  "guides/cloud-claude-code",
  "guides/cloud-cursor",
  "guides/cloud-boat",
  "guides/cloud-daytona",
  "guides/cloud-codex",
  "guides/codex-managed-environments",
];

const recipesOrder = [
  "recipes/overview",
  "recipes/cli-sign-in",
  "recipes/tunnels",
  "recipes/remote-database",
  "recipes/migrations",
  "recipes/environments",
  "recipes/deps-service",
  "recipes/dependency-directories",
  "recipes/cleanup",
  "recipes/config-examples",
  "recipes/common-pitfalls",
];

const nativeOrder = [
  "native/start",
  "native/overview",
  "native/try-it",
  "native/preflight",
  "native/setup",
  "native/log-follow",
  "native/limits",
  "native/install",
  "native/existing-compose-project",
  "native/reference",
  "native/authored-commands",
  "native/config-import",
  "native/full-reference",
];

const referenceOrder = [
  "reference",
  "reference/overview",
  "reference/cli",
  "reference/configuration-fields",
  "reference/command-contracts",
  "reference/authored-schema-fields",
  "reference/project-env-reports",
  "reference/diagnostic-reports",
  "reference/mcp-tools",
  "reference/mcp-fields",
  "reference/mcp-logs",
];

type LlmsGroupName =
  | "Start here"
  | "Guides"
  | "Cloud environments"
  | "Recipes"
  | "Native"
  | "Reference";

const groupOrder: readonly {
  readonly name: LlmsGroupName;
  readonly preferredSlugs: readonly string[];
}[] = [
  { name: "Start here", preferredSlugs: startHereOrder },
  { name: "Guides", preferredSlugs: guidesOrder },
  { name: "Cloud environments", preferredSlugs: cloudEnvironmentsOrder },
  { name: "Recipes", preferredSlugs: recipesOrder },
  { name: "Native", preferredSlugs: nativeOrder },
  { name: "Reference", preferredSlugs: referenceOrder },
];

function groupForSlug(slug: string): LlmsGroupName {
  if (
    slug.startsWith("guides/cloud-") ||
    slug === "guides/codex-managed-environments"
  ) {
    return "Cloud environments";
  }
  if (slug.startsWith("guides/")) {
    return "Guides";
  }
  if (slug.startsWith("recipes/")) {
    return "Recipes";
  }
  if (slug.startsWith("native/")) {
    return "Native";
  }
  if (slug === "reference" || slug.startsWith("reference/")) {
    return "Reference";
  }
  return "Start here";
}

function fallbackDescription(page: LlmsPageEntry): string {
  for (const rawLine of page.text.split("\n")) {
    const line = rawLine.trim();
    if (
      !line ||
      line.startsWith("#") ||
      line.startsWith("<!--") ||
      line.startsWith("```") ||
      line.startsWith("~~~") ||
      line.startsWith("|") ||
      line.startsWith("-") ||
      line.startsWith("*")
    ) {
      continue;
    }
    const plain = line
      .replace(/^>\s*/, "")
      .replace(/\[([^\]\n]+)\]\([^)\n]+\)/g, "$1")
      .replace(/\*\*([^*]+)\*\*/g, "$1")
      .trim();
    if (plain.length > 0) {
      const sentence = plain.match(/^.+?[.!?](?:\s|$)/)?.[0]?.trim() ?? plain;
      return sentence.length > 140
        ? `${sentence.slice(0, 137).trimEnd()}...`
        : sentence;
    }
  }
  return `${page.title}.`;
}

export function getCuratedLlmsDescription(
  version: DocsVersion,
  slug: string
): string | undefined {
  return versionSlugDescriptions[version][slug] ?? sharedSlugDescriptions[slug];
}

export function describeLlmsPage(
  version: DocsVersion,
  page: LlmsPageEntry
): string {
  return (
    getCuratedLlmsDescription(version, page.slug) ?? fallbackDescription(page)
  );
}

/** Render a compact, grouped `llms.txt` index pointing at per-page `.md` URLs. */
export function renderLlmsIndex(input: {
  readonly version: DocsVersion;
  readonly label: string;
  readonly revision: string;
  readonly pages: readonly LlmsPageEntry[];
}): string {
  const byGroup = new Map<LlmsGroupName, LlmsPageEntry[]>();
  for (const { name } of groupOrder) {
    byGroup.set(name, []);
  }
  for (const page of input.pages) {
    byGroup.get(groupForSlug(page.slug))?.push(page);
  }

  const lines: string[] = [
    `# Hack ${input.label}`,
    "",
    `> Local-first CLI for project services, routing/TLS, environments, lifecycle processes, and agent workflows. Fetch any individual page as plain Markdown at its \`.md\` URL below, or fetch the full corpus at ${SITE_ORIGIN}/${input.version}/llms-full.txt.`,
    "",
    `Source revision: ${input.revision}`,
  ];

  for (const { name, preferredSlugs } of groupOrder) {
    const items = byGroup.get(name) ?? [];
    if (items.length === 0) {
      continue;
    }
    const ordered = [
      ...preferredSlugs
        .map((slug) => items.find((item) => item.slug === slug))
        .filter((item): item is LlmsPageEntry => item !== undefined),
      ...items.filter((item) => !preferredSlugs.includes(item.slug)),
    ];
    lines.push("", `## ${name}`, "");
    for (const page of ordered) {
      const url = documentMarkdownUrl(input.version, page.slug);
      lines.push(
        `- [${page.title}](${url}): ${describeLlmsPage(input.version, page)}`
      );
    }
  }

  return `${lines.join("\n")}\n`;
}

/** Extract all `https://hack.foo/...` URLs referenced in an `llms.txt` file. */
export function extractHackFooUrls(text: string): string[] {
  const urls: string[] = [];
  for (const match of text.matchAll(/https:\/\/hack\.foo\/[^\s)>]+/g)) {
    const raw = match[0]?.replace(/[.,;:]+$/, "");
    if (raw) {
      urls.push(raw);
    }
  }
  return urls;
}

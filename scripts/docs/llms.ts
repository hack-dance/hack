export const SITE_ORIGIN = "https://hack.foo";

const atxH1Pattern = /^ {0,3}#[ \t]+(.+?)(?:[ \t]+#+[ \t]*)?$/;
const setextH1UnderlinePattern = /^ {0,3}=+[ \t]*$/;
export const inlineLinkPattern =
  /(!?\[(?:[^[\]\n]|\n(?![ \t]*\n)|\[[^[\]\n]*\])*\]\([ \t]*(?:\n(?:[ \t]*>)*[ \t]*)?)(<[^>\n]+>|[^\s)]+)((?:[^)\n]|\n(?![ \t]*\n))*\))/g;
export const definitionLinkPattern =
  /^([ \t]{0,3}(?:(?:>[ \t]*|(?:[-*+]|\d+[.)])[ \t]+))*\[[^\]\n]+\]:[ \t]*(?:\n(?:[ \t]*>)*[ \t]*)?)(<[^>\n]+>|\S+)(.*)$/gm;
const autolinkPattern = /(<)(https:\/\/hack\.foo\/[^>\s]+)(>)/g;

const docTargetPattern =
  /^(?:https:\/\/hack\.foo)?(\/docs\/(?:v4|v5)(?:\.md\/?|\/[^?#\s)>]*)?)(\?[^#\s)>]*)?(#[^)\s>]*)?$/;
const llmsTargetPattern =
  /^(?:https:\/\/hack\.foo)?(\/(?:v4|v5)\/llms(?:-full)?\.txt)(\?[^#\s)>]*)?(#[^)\s>]*)?$/;
const fenceOpenPattern =
  /^([ \t]*(?:(?:>[ \t]*|(?:[-*+]|\d+[.)])[ \t]+))*)(`{3,}|~{3,})(.*)$/;
const atxHeadingPattern = /^ {0,3}#{1,6}[ \t]+(.+?)(?:[ \t]+#+[ \t]*)?$/;
const setextUnderlinePattern = /^ {0,3}(?:=+|-+)[ \t]*$/;
const nonSetextParagraphLinePattern =
  /^[ \t]*(?:$|>|#{1,6}(?:[ \t]|$)|(?:[-*+]|\d+[.)])[ \t]|\[[^\]\n]+\]:[ \t]|(?:[-*_][ \t]*){3,}$)/;
const customHeadingIdPattern = /\s*\[#([^\]]+)\]\s*$/;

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

export type MarkdownBlockKind =
  | "prose"
  | "fenced"
  | "indented-code"
  | "html-comment"
  | "html-block";

export interface MarkdownBlock {
  readonly text: string;
  readonly fenced: boolean;
  readonly kind: MarkdownBlockKind;
}

interface BlockContainer {
  readonly quoteDepth: number;
  readonly listContentIndent: number;
}

interface ActiveFence extends BlockContainer {
  readonly char: "`" | "~";
  readonly length: number;
}

interface ActiveHtmlBlock extends BlockContainer {
  readonly kind: "html-comment" | "html-block";
  readonly endPattern: RegExp | null;
}

interface LineContainer {
  readonly quoteDepth: number;
  readonly afterQuotes: string;
  readonly listContentIndent: number;
  readonly content: string;
}

const listItemPrefixPattern = /^([ \t]*(?:[-*+]|\d+[.)])[ \t]+)/;
const quotePrefixPattern = /^(?: {0,3}>[ \t]?)+/;
const htmlBlockType1Start = /^<(?:pre|script|style|textarea)(?:[ \t>]|$)/i;
const htmlBlockType1End = /<\/(?:pre|script|style|textarea)>/i;
const htmlBlockType2Start = /^<!--/;
const htmlBlockType2End = /-->/;
const htmlBlockType3Start = /^<\?/;
const htmlBlockType3End = /\?>/;
const htmlBlockType4Start = /^<![A-Z]/;
const htmlBlockType4End = />/;
const htmlBlockType5Start = /^<!\[CDATA\[/;
const htmlBlockType5End = /\]\]>/;
const htmlBlockType6Start =
  /^<\/?(?:address|article|aside|base|basefont|blockquote|body|caption|center|col|colgroup|dd|details|dialog|dir|div|dl|dt|fieldset|figcaption|figure|footer|form|frame|frameset|h[1-6]|head|header|hr|html|iframe|legend|li|link|main|menu|menuitem|nav|noframes|ol|optgroup|option|p|param|search|section|summary|table|tbody|td|tfoot|th|thead|title|tr|track|ul)(?:[ \t]|$|\/?>)/i;
const htmlBlockType7Open =
  /^<[a-zA-Z][a-zA-Z0-9-]*(?:[ \t]+[a-zA-Z_:][a-zA-Z0-9_.:-]*(?:[ \t]*=[ \t]*(?:[^"'=<>`\s]+|'[^']*'|"[^"]*"))?)*[ \t]*\/?>[ \t]*$/;
const htmlBlockType7Close = /^<\/[a-zA-Z][a-zA-Z0-9-]*[ \t]*>[ \t]*$/;

function columnWidth(text: string): number {
  let width = 0;
  for (const ch of text) {
    width += ch === "\t" ? 4 - (width % 4) : 1;
  }
  return width;
}

function leadingIndentWidth(text: string): number {
  let width = 0;
  for (const ch of text) {
    if (ch === " ") {
      width += 1;
    } else if (ch === "\t") {
      width += 4 - (width % 4);
    } else {
      break;
    }
  }
  return width;
}

function stripLeadingColumns(text: string, columns: number): string {
  if (columns <= 0) {
    return text;
  }
  let width = 0;
  let index = 0;
  while (index < text.length && width < columns) {
    const ch = text[index];
    if (ch === " ") {
      width += 1;
      index += 1;
    } else if (ch === "\t") {
      width += 4 - (width % 4);
      index += 1;
    } else {
      break;
    }
  }
  return text.slice(index);
}

function countQuoteDepth(prefix: string): number {
  let count = 0;
  for (const ch of prefix) {
    if (ch === ">") {
      count += 1;
    }
  }
  return count;
}

function stripQuotePrefix(line: string, depth: number): string | null {
  let cursor = 0;
  for (let i = 0; i < depth; i += 1) {
    while (line[cursor] === " " || line[cursor] === "\t") {
      cursor += 1;
    }
    if (line[cursor] !== ">") {
      return null;
    }
    cursor += 1;
    if (line[cursor] === " " || line[cursor] === "\t") {
      cursor += 1;
    }
  }
  return line.slice(cursor);
}

function extractLineContainer(
  line: string,
  activeListIndent: number
): LineContainer {
  const quoteMatch = quotePrefixPattern.exec(line);
  const quotePrefix = quoteMatch?.[0] ?? "";
  const quoteDepth = countQuoteDepth(quotePrefix);
  const afterQuotes = line.slice(quotePrefix.length);
  const listMatch = listItemPrefixPattern.exec(afterQuotes);
  if (
    listMatch?.[1] &&
    leadingIndentWidth(afterQuotes) < activeListIndent + 4
  ) {
    const listPrefix = listMatch[1];
    return {
      quoteDepth,
      afterQuotes,
      listContentIndent: columnWidth(listPrefix),
      content: afterQuotes.slice(listPrefix.length),
    };
  }
  if (
    activeListIndent > 0 &&
    leadingIndentWidth(afterQuotes) >= activeListIndent
  ) {
    return {
      quoteDepth,
      afterQuotes,
      listContentIndent: activeListIndent,
      content: stripLeadingColumns(afterQuotes, activeListIndent),
    };
  }
  return {
    quoteDepth,
    afterQuotes,
    listContentIndent: 0,
    content: afterQuotes,
  };
}

function matchFenceOpen(
  line: string,
  activeListIndent: number
): ActiveFence | null {
  const match = fenceOpenPattern.exec(line);
  if (!match) {
    return null;
  }
  const prefix = match[1] ?? "";
  const fence = match[2] ?? "";
  const info = match[3] ?? "";
  const char = fence[0] as "`" | "~";
  if (char === "`" && info.includes("`")) {
    return null;
  }
  const quoteDepth = countQuoteDepth(prefix);
  const afterQuotePrefix = stripQuotePrefix(prefix, quoteDepth) ?? "";
  let listContentIndent = 0;
  if (listItemPrefixPattern.test(afterQuotePrefix)) {
    listContentIndent = columnWidth(afterQuotePrefix);
  } else if (
    activeListIndent > 0 &&
    leadingIndentWidth(afterQuotePrefix) >= activeListIndent
  ) {
    listContentIndent = activeListIndent;
  }
  return {
    quoteDepth,
    listContentIndent,
    char,
    length: fence.length,
  };
}

function isFenceClose(line: string, fence: ActiveFence): boolean {
  const remainder = stripQuotePrefix(line, fence.quoteDepth);
  if (remainder === null) {
    return false;
  }
  const trimmed = remainder.trim();
  if (trimmed.length < fence.length) {
    return false;
  }
  for (const ch of trimmed) {
    if (ch !== fence.char) {
      return false;
    }
  }
  return true;
}

const nonParagraphProseLinePattern =
  /^ {0,3}(?:$|#{1,6}(?:[ \t]|$)|(?:[-*_][ \t]*){3,}$)/;

function classifyHtmlBlockStart(
  trimmed: string,
  inParagraph: boolean
): {
  readonly kind: "html-comment" | "html-block";
  readonly endPattern: RegExp | null;
} | null {
  if (htmlBlockType2Start.test(trimmed)) {
    return { kind: "html-comment", endPattern: htmlBlockType2End };
  }
  if (htmlBlockType1Start.test(trimmed)) {
    return { kind: "html-block", endPattern: htmlBlockType1End };
  }
  if (htmlBlockType3Start.test(trimmed)) {
    return { kind: "html-block", endPattern: htmlBlockType3End };
  }
  if (htmlBlockType4Start.test(trimmed)) {
    return { kind: "html-block", endPattern: htmlBlockType4End };
  }
  if (htmlBlockType5Start.test(trimmed)) {
    return { kind: "html-block", endPattern: htmlBlockType5End };
  }
  if (htmlBlockType6Start.test(trimmed)) {
    return { kind: "html-block", endPattern: null };
  }
  if (
    !inParagraph &&
    (htmlBlockType7Open.test(trimmed) || htmlBlockType7Close.test(trimmed))
  ) {
    return { kind: "html-block", endPattern: null };
  }
  return null;
}

function matchHtmlBlockOpen(
  container: LineContainer,
  inParagraph: boolean
): {
  readonly block: ActiveHtmlBlock;
  readonly closedOnStartLine: boolean;
} | null {
  if (leadingIndentWidth(container.content) >= 4) {
    return null;
  }
  const trimmed = container.content.trimStart();
  if (!trimmed.startsWith("<")) {
    return null;
  }
  const classified = classifyHtmlBlockStart(trimmed, inParagraph);
  if (!classified) {
    return null;
  }
  const closedOnStartLine = classified.endPattern?.test(trimmed) ?? false;
  return {
    block: {
      quoteDepth: container.quoteDepth,
      listContentIndent: container.listContentIndent,
      kind: classified.kind,
      endPattern: classified.endPattern,
    },
    closedOnStartLine,
  };
}

function didBlockContainerEnd(
  line: string,
  container: BlockContainer
): boolean {
  const remainder = stripQuotePrefix(line, container.quoteDepth);
  if (container.quoteDepth > 0 && remainder === null) {
    return true;
  }
  return (
    container.listContentIndent > 0 &&
    remainder !== null &&
    remainder.trim().length > 0 &&
    leadingIndentWidth(remainder) < container.listContentIndent
  );
}

function nextActiveListIndent(afterQuotes: string, current: number): number {
  const listMatch = listItemPrefixPattern.exec(afterQuotes);
  if (listMatch?.[1] && leadingIndentWidth(afterQuotes) < current + 4) {
    return columnWidth(listMatch[1]);
  }
  if (
    current > 0 &&
    afterQuotes.trim().length > 0 &&
    leadingIndentWidth(afterQuotes) < current
  ) {
    return 0;
  }
  return current;
}

interface BlockScanState {
  readonly blocks: MarkdownBlock[];
  buffer: string[];
  bufferKind: MarkdownBlockKind;
  activeFence: ActiveFence | null;
  activeHtml: ActiveHtmlBlock | null;
  activeListIndent: number;
  inParagraph: boolean;
}

function flushBlockState(
  state: BlockScanState,
  kind: MarkdownBlockKind = state.bufferKind
): void {
  if (state.buffer.length > 0) {
    state.blocks.push({
      text: state.buffer.join("\n"),
      fenced: kind !== "prose",
      kind,
    });
    state.buffer = [];
  }
  state.bufferKind = "prose";
}

function consumeActiveFenceLine(state: BlockScanState, line: string): boolean {
  const fence = state.activeFence;
  if (!fence) {
    return false;
  }
  if (didBlockContainerEnd(line, fence)) {
    flushBlockState(state, "fenced");
    state.activeFence = null;
    state.activeListIndent = 0;
    state.inParagraph = false;
    return false;
  }
  state.buffer.push(line);
  if (isFenceClose(line, fence)) {
    flushBlockState(state, "fenced");
    state.activeFence = null;
    state.inParagraph = false;
  }
  return true;
}

function consumeActiveHtmlLine(state: BlockScanState, line: string): boolean {
  const html = state.activeHtml;
  if (!html) {
    return false;
  }
  if (didBlockContainerEnd(line, html)) {
    flushBlockState(state, html.kind);
    state.activeHtml = null;
    state.activeListIndent = 0;
    state.inParagraph = false;
    return false;
  }
  const remainder = stripQuotePrefix(line, html.quoteDepth) ?? line;
  if (html.endPattern === null) {
    if (remainder.trim().length === 0) {
      flushBlockState(state, html.kind);
      state.activeHtml = null;
      state.inParagraph = false;
      return false;
    }
    state.buffer.push(line);
    return true;
  }
  state.buffer.push(line);
  if (html.endPattern.test(remainder)) {
    flushBlockState(state, html.kind);
    state.activeHtml = null;
    state.inParagraph = false;
  }
  return true;
}

function consumeActiveBlockLine(state: BlockScanState, line: string): boolean {
  if (state.activeFence) {
    return consumeActiveFenceLine(state, line);
  }
  if (state.activeHtml) {
    return consumeActiveHtmlLine(state, line);
  }
  return false;
}

function consumeSpecialBlockStart(
  state: BlockScanState,
  line: string,
  container: LineContainer
): boolean {
  const indentedCode =
    !state.inParagraph &&
    container.content.trim().length > 0 &&
    leadingIndentWidth(container.content) >= 4;
  if (indentedCode) {
    if (state.bufferKind !== "indented-code") {
      flushBlockState(state);
      state.bufferKind = "indented-code";
    }
    state.buffer.push(line);
    return true;
  }
  if (state.bufferKind === "indented-code") {
    flushBlockState(state, "indented-code");
  }
  const htmlMatch = matchHtmlBlockOpen(container, state.inParagraph);
  if (htmlMatch) {
    flushBlockState(state);
    state.bufferKind = htmlMatch.block.kind;
    state.buffer.push(line);
    if (htmlMatch.closedOnStartLine) {
      flushBlockState(state, htmlMatch.block.kind);
      state.inParagraph = false;
    } else {
      state.activeHtml = htmlMatch.block;
    }
    return true;
  }
  const opened = matchFenceOpen(line, state.activeListIndent);
  if (opened) {
    flushBlockState(state);
    state.activeFence = opened;
    state.bufferKind = "fenced";
    state.buffer.push(line);
    state.inParagraph = false;
    return true;
  }
  return false;
}

function endsParagraphAfterLine(
  content: string,
  inParagraph: boolean
): boolean {
  if (nonParagraphProseLinePattern.test(content)) {
    return true;
  }
  return inParagraph && setextUnderlinePattern.test(content);
}

/**
 * Partition Markdown into prose, fenced-code, indented-code, HTML-comment, and
 * HTML blocks (including blockquote and list containers).
 */
export function splitMarkdownBlocks(content: string): MarkdownBlock[] {
  const state: BlockScanState = {
    blocks: [],
    buffer: [],
    bufferKind: "prose",
    activeFence: null,
    activeHtml: null,
    activeListIndent: 0,
    inParagraph: false,
  };

  for (const line of content.split("\n")) {
    if (consumeActiveBlockLine(state, line)) {
      continue;
    }
    const container = extractLineContainer(line, state.activeListIndent);
    if (consumeSpecialBlockStart(state, line, container)) {
      continue;
    }
    state.activeListIndent = nextActiveListIndent(
      container.afterQuotes,
      state.activeListIndent
    );
    state.inParagraph = !endsParagraphAfterLine(
      container.content,
      state.inParagraph
    );
    state.buffer.push(line);
  }
  const finalKind: MarkdownBlockKind = state.activeFence
    ? "fenced"
    : state.activeHtml
      ? state.activeHtml.kind
      : state.bufferKind;
  flushBlockState(state, finalKind);
  return state.blocks;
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

function rewriteTargetToken(rawTarget: string): string {
  if (rawTarget.startsWith("<") && rawTarget.endsWith(">")) {
    const inner = rawTarget.slice(1, -1);
    const rewritten = rewriteMarkdownExportTarget(inner);
    return rewritten === inner ? rawTarget : `<${rewritten}>`;
  }
  return rewriteMarkdownExportTarget(rawTarget);
}

/**
 * Split a non-fenced Markdown prose block into alternating prose and inline-code
 * segments (including multiline code spans within a paragraph) so backtick code
 * spans are preserved byte-for-byte.
 */
export function splitInlineCodeSpans(
  text: string
): { readonly text: string; readonly code: boolean }[] {
  const segments: { text: string; code: boolean }[] = [];
  let cursor = 0;
  let proseStart = 0;
  while (cursor < text.length) {
    if (text[cursor] !== "`") {
      cursor += 1;
      continue;
    }
    let fenceLen = 0;
    while (text[cursor + fenceLen] === "`") {
      fenceLen += 1;
    }
    const fence = "`".repeat(fenceLen);
    let close = text.indexOf(fence, cursor + fenceLen);
    while (close !== -1) {
      const beforeOk = text[close - 1] !== "`";
      const afterOk = text[close + fenceLen] !== "`";
      if (beforeOk && afterOk) {
        break;
      }
      close = text.indexOf(fence, close + 1);
    }
    if (
      close === -1 ||
      /\n[ \t]*\n/.test(text.slice(cursor + fenceLen, close))
    ) {
      cursor += fenceLen;
      continue;
    }
    if (cursor > proseStart) {
      segments.push({ text: text.slice(proseStart, cursor), code: false });
    }
    const end = close + fenceLen;
    segments.push({ text: text.slice(cursor, end), code: true });
    cursor = end;
    proseStart = end;
  }
  if (proseStart < text.length) {
    segments.push({ text: text.slice(proseStart), code: false });
  }
  return segments;
}

const codeSpanPlaceholderPrefix = "\u0001HACKCODE";
const codeSpanPlaceholderPattern = /\u0001HACKCODE(\d+)\u0002/g;

export function maskInlineCodeSpans(text: string): {
  readonly masked: string;
  readonly codeSpans: readonly string[];
} {
  const codeSpans: string[] = [];
  const masked = splitInlineCodeSpans(text)
    .map((segment) => {
      if (!segment.code) {
        return segment.text;
      }
      const index = codeSpans.push(segment.text) - 1;
      return `${codeSpanPlaceholderPrefix}${index}\u0002`;
    })
    .join("");
  return { masked, codeSpans };
}

export function unmaskInlineCodeSpans(
  text: string,
  codeSpans: readonly string[]
): string {
  return text.replace(
    codeSpanPlaceholderPattern,
    (_, rawIndex: string) => codeSpans[Number(rawIndex)] ?? ""
  );
}

function rewriteProseChunk(chunk: string, patterns: readonly RegExp[]): string {
  let rewritten = chunk;
  for (const pattern of patterns) {
    rewritten = rewritten.replace(
      pattern,
      (full, prefix: string, rawTarget: string, suffix: string) => {
        if (!rawTarget) {
          return full;
        }
        const replacement = rewriteTargetToken(rawTarget);
        if (replacement === rawTarget) {
          return full;
        }
        return `${prefix}${replacement}${suffix}`;
      }
    );
  }
  return rewritten;
}

/** Rewrite internal docs links outside fenced and inline code to absolute `.md` URLs. */
export function rewriteMarkdownExportLinks(content: string): string {
  const patterns = [inlineLinkPattern, definitionLinkPattern, autolinkPattern];
  return splitMarkdownBlocks(content)
    .map((block) => {
      if (block.fenced) {
        return block.text;
      }
      const { masked, codeSpans } = maskInlineCodeSpans(block.text);
      const rewritten = rewriteProseChunk(masked, patterns);
      return unmaskInlineCodeSpans(rewritten, codeSpans);
    })
    .join("\n");
}

/** Extract all non-code Markdown link destinations, reference definitions, and hack.foo autolinks. */
export function extractMarkdownLinkTargets(content: string): string[] {
  const targets: string[] = [];
  for (const block of splitMarkdownBlocks(content)) {
    if (block.fenced) {
      continue;
    }
    const { masked } = maskInlineCodeSpans(block.text);
    for (const pattern of [
      inlineLinkPattern,
      definitionLinkPattern,
      autolinkPattern,
    ]) {
      for (const match of masked.matchAll(pattern)) {
        const raw = match[2] ?? "";
        if (!raw) {
          continue;
        }
        targets.push(
          raw.startsWith("<") && raw.endsWith(">") ? raw.slice(1, -1) : raw
        );
      }
    }
  }
  return targets;
}

const namedHtmlEntities: Readonly<Record<string, string>> = {
  amp: "&",
  lt: "<",
  gt: ">",
  quot: '"',
  apos: "'",
  nbsp: "\u00a0",
  mdash: "—",
  ndash: "–",
};

function decodeHtmlEntities(text: string): string {
  return text.replace(
    /&(?:#(\d+)|#x([0-9a-f]+)|([a-z]+));/gi,
    (full, dec?: string, hex?: string, named?: string) => {
      if (dec) {
        const code = Number.parseInt(dec, 10);
        return code > 0 && code <= 0x10_ff_ff
          ? String.fromCodePoint(code)
          : full;
      }
      if (hex) {
        const code = Number.parseInt(hex, 16);
        return code > 0 && code <= 0x10_ff_ff
          ? String.fromCodePoint(code)
          : full;
      }
      if (named) {
        return namedHtmlEntities[named.toLowerCase()] ?? full;
      }
      return full;
    }
  );
}

function unwrapCodeSpan(span: string): string {
  let fenceLen = 0;
  while (span[fenceLen] === "`") {
    fenceLen += 1;
  }
  let inner = span.slice(fenceLen, span.length - fenceLen);
  if (
    inner.length >= 2 &&
    inner.startsWith(" ") &&
    inner.endsWith(" ") &&
    /[^ ]/.test(inner)
  ) {
    inner = inner.slice(1, -1);
  }
  return inner;
}

function flattenHeadingText(raw: string): string {
  const { masked, codeSpans } = maskInlineCodeSpans(raw);
  const flattened = decodeHtmlEntities(masked)
    .replace(/!\[([^\]]*)\]\([^)]+\)/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/\*\*([^*]+)\*\*/g, "$1")
    .replace(/\*([^*]+)\*/g, "$1")
    .replace(/(?<!\w)__([^_]+)__(?!\w)/g, "$1")
    .replace(/(?<!\w)_([^_]+)_(?!\w)/g, "$1")
    .replace(/\\([!"#$%&'()*+,\-./:;<=>?@[\\\]^_`{|}~])/g, "$1");
  return flattened
    .replace(codeSpanPlaceholderPattern, (_, rawIndex: string) =>
      unwrapCodeSpan(codeSpans[Number(rawIndex)] ?? "")
    )
    .trim();
}

function githubSlug(value: string): string {
  return value
    .toLowerCase()
    .replace(/[^\p{L}\p{N}_ -]/gu, "")
    .replace(/ /g, "-");
}

/**
 * Compute Fumadocs / github-slugger heading anchor slugs present in a Markdown
 * document, covering ATX headings, Setext headings, custom `[#id]` overrides,
 * HTML entities, underscore preservation, and duplicate collision suffixes.
 */
export function extractMarkdownHeadingSlugs(content: string): Set<string> {
  const slugs = new Set<string>();
  const occurrences = new Map<string, number>();

  const recordHeading = (rawHeading: string) => {
    const customMatch = customHeadingIdPattern.exec(rawHeading);
    if (customMatch?.[1]) {
      const id = customMatch[1].trim();
      if (id) {
        slugs.add(id);
      }
      return;
    }
    const base = githubSlug(flattenHeadingText(rawHeading));
    if (!base) {
      return;
    }
    let result = base;
    while (occurrences.has(result)) {
      const next = (occurrences.get(base) ?? 0) + 1;
      occurrences.set(base, next);
      result = `${base}-${next}`;
    }
    occurrences.set(result, 0);
    slugs.add(result);
  };

  for (const block of splitMarkdownBlocks(content)) {
    if (block.fenced) {
      continue;
    }
    const lines = block.text.split("\n");
    for (let i = 0; i < lines.length; i += 1) {
      const line = lines[i] ?? "";
      const atx = atxHeadingPattern.exec(line);
      if (atx?.[1]) {
        recordHeading(atx[1]);
        continue;
      }
      const nextLine = lines[i + 1];
      if (
        nextLine !== undefined &&
        setextUnderlinePattern.test(nextLine) &&
        !nonSetextParagraphLinePattern.test(line)
      ) {
        recordHeading(line);
        i += 1;
      }
    }
  }
  return slugs;
}

export type DocsVersion = "v4" | "v5";

interface LeadingH1Location {
  readonly blockIndex: number;
  readonly startLine: number;
  readonly endLine: number;
  readonly text: string;
}

function trimBlankLines(content: string): string {
  return content.replace(/^(?:[ \t]*\n)+/, "").replace(/(?:\n[ \t]*)+$/, "");
}

function skipLeadingBlanks(lines: readonly string[]): number {
  let i = 0;
  while (i < lines.length && (lines[i] ?? "").trim().length === 0) {
    i += 1;
  }
  return i;
}

function matchSetextH1(
  lines: readonly string[],
  startLine: number,
  blockIndex: number
): LeadingH1Location | null {
  const firstLine = lines[startLine] ?? "";
  if (
    leadingIndentWidth(firstLine) >= 4 ||
    nonSetextParagraphLinePattern.test(firstLine)
  ) {
    return null;
  }
  let end = startLine;
  while (end + 1 < lines.length) {
    const nextLine = lines[end + 1] ?? "";
    if (setextH1UnderlinePattern.test(nextLine)) {
      return {
        blockIndex,
        startLine,
        endLine: end + 1,
        text: lines
          .slice(startLine, end + 1)
          .map((part) => part.trim())
          .join(" "),
      };
    }
    if (
      nextLine.trim().length === 0 ||
      nonSetextParagraphLinePattern.test(nextLine)
    ) {
      return null;
    }
    end += 1;
  }
  return null;
}

function findLeadingMarkdownH1(
  blocks: readonly MarkdownBlock[]
): LeadingH1Location | null {
  for (let blockIndex = 0; blockIndex < blocks.length; blockIndex += 1) {
    const block = blocks[blockIndex];
    if (!block || block.kind === "html-comment") {
      continue;
    }
    if (block.kind !== "prose") {
      return null;
    }
    const lines = block.text.split("\n");
    const startLine = skipLeadingBlanks(lines);
    if (startLine >= lines.length) {
      continue;
    }
    const line = lines[startLine] ?? "";
    if (leadingIndentWidth(line) >= 4) {
      return null;
    }
    const atx = atxH1Pattern.exec(line);
    if (atx?.[1]) {
      return {
        blockIndex,
        startLine,
        endLine: startLine,
        text: atx[1].trim(),
      };
    }
    return matchSetextH1(lines, startLine, blockIndex);
  }
  return null;
}

/** Return the leading top-level H1 text outside fenced and indented code blocks, if present. */
export function extractLeadingMarkdownH1(content: string): string | null {
  return findLeadingMarkdownH1(splitMarkdownBlocks(content))?.text ?? null;
}

/** Strip a leading top-level H1 outside fenced/indented code blocks without losing code indentation. */
export function stripLeadingMarkdownH1(content: string): string {
  const blocks = splitMarkdownBlocks(content);
  const location = findLeadingMarkdownH1(blocks);
  if (!location) {
    return trimBlankLines(content);
  }
  const updated = blocks.map((block, index) => {
    if (index !== location.blockIndex) {
      return block.text;
    }
    const lines = block.text.split("\n");
    lines.splice(location.startLine, location.endLine - location.startLine + 1);
    return lines.join("\n");
  });
  return trimBlankLines(updated.join("\n"));
}

/**
 * Align the document's leading H1 with the canonical manifest title so the
 * HTML page `<DocsTitle>`, `llms.txt` link text, and `.md` twin H1 agree,
 * without treating `# ` lines inside fenced or indented code blocks as headings.
 */
export function normalizeMarkdownTitle(content: string, title: string): string {
  const trimmed = trimBlankLines(content);
  const blocks = splitMarkdownBlocks(trimmed);
  const location = findLeadingMarkdownH1(blocks);
  if (!location) {
    return trimmed.trim().length > 0
      ? `# ${title}\n\n${trimmed}`
      : `# ${title}`;
  }
  const updated = blocks.map((block, index) => {
    if (index !== location.blockIndex) {
      return block.text;
    }
    const lines = block.text.split("\n");
    lines.splice(
      location.startLine,
      location.endLine - location.startLine + 1,
      `# ${title}`
    );
    return lines.join("\n");
  });
  return trimBlankLines(updated.join("\n"));
}

/** Extract inline backtick code span values from a short prose string such as an `llms.txt` description. */
export function extractBacktickCodeTokens(text: string): string[] {
  const tokens: string[] = [];
  for (const segment of splitInlineCodeSpans(text)) {
    if (!segment.code) {
      continue;
    }
    const token = unwrapCodeSpan(segment.text).trim();
    if (token) {
      tokens.push(token);
    }
  }
  return tokens;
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
    "Status and limitations for OpenAI Codex cloud (`hack up` unsupported without Docker; unverified slim env-only workflow).",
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

import { isColorEnabled } from "./terminal.ts";
import { createTextOutput, type StepStatus } from "./text-output.ts";

export type DisplayCell = string | number | boolean | null | undefined;

export type DisplayStatusItem = {
  readonly label: string;
  readonly status: StepStatus;
  readonly detail?: string;
  readonly meta?: string;
};

export interface Display {
  /**
   * Render a section heading. This is for UI output, not structured logs.
   */
  section(title: string): Promise<void>;

  /**
   * Render a table with consistent spacing in terminals and pipes.
   */
  table(input: {
    readonly columns: readonly string[];
    readonly rows: readonly (readonly DisplayCell[])[];
  }): Promise<void>;

  /**
   * Render aligned key/value lines inside a styled box when possible.
   */
  kv(input: {
    readonly title?: string;
    readonly entries: readonly (readonly [key: string, value: DisplayCell])[];
  }): Promise<void>;

  /**
   * Render a boxed panel (good for "next steps" or short guidance).
   */
  panel(input: {
    readonly title?: string;
    readonly lines: readonly string[];
    readonly tone?: "info" | "success" | "warn" | "error";
  }): Promise<void>;

  /**
   * Render compact diagnostic rows with optional indented detail.
   * Healthy rows stay terse while warnings and errors can explain themselves.
   */
  statusList(input: {
    readonly title?: string;
    readonly items: readonly DisplayStatusItem[];
  }): Promise<void>;

  /**
   * Render blocks side-by-side when possible.
   */
  columns(input: { readonly blocks: readonly string[] }): Promise<void>;
}

function writeLine(text: string): void {
  process.stdout.write(text.endsWith("\n") ? text : `${text}\n`);
}

const DEFAULT_TERMINAL_WIDTH = 80;
const MAX_READING_WIDTH = 100;
const LEADING_WHITESPACE_PATTERN = /^\s*/;
const LIST_PREFIX_PATTERN = /^(?:[-*]|\d+\.)\s+/;
const WHITESPACE_PATTERN = /\s+/;

function resolveReadingWidth(): number {
  const terminalWidth =
    typeof process.stdout.columns === "number" && process.stdout.columns > 0
      ? process.stdout.columns
      : DEFAULT_TERMINAL_WIDTH;
  return Math.max(40, Math.min(MAX_READING_WIDTH, terminalWidth - 2));
}

function wrapLine(input: {
  readonly text: string;
  readonly width: number;
}): string[] {
  if (input.text.length <= input.width) {
    return [input.text];
  }

  const words = input.text.trim().split(WHITESPACE_PATTERN);
  const lines: string[] = [];
  let current = "";
  for (const word of words) {
    if (current.length === 0) {
      current = word;
      continue;
    }
    if (current.length + word.length + 1 <= input.width) {
      current = `${current} ${word}`;
      continue;
    }
    lines.push(current);
    current = word;
  }
  if (current.length > 0) {
    lines.push(current);
  }
  return lines;
}

export function renderStatusList(input: {
  readonly title?: string;
  readonly items: readonly DisplayStatusItem[];
  readonly width: number;
  readonly output: ReturnType<typeof createTextOutput>;
}): void {
  const { output, items } = input;
  output.line();
  if (input.title) {
    output.line(input.title);
  }
  const render = output.stepRows(
    items.map(({ label }) => ({ name: label })),
    {
      markGap: 2,
    }
  );
  for (const item of items) {
    render({ name: item.label, status: item.status, result: item.meta });
    if (!item.detail) {
      continue;
    }
    const detailIndent = "   ";
    const detailWidth = Math.max(20, input.width - detailIndent.length);
    for (const paragraph of item.detail.split("\n")) {
      for (const detailLine of wrapLine({
        text: paragraph,
        width: detailWidth,
      })) {
        output.line(`${detailIndent}${detailLine}`, "dim");
      }
    }
  }
}

export function buildPanelLines(input: {
  readonly lines: readonly string[];
  readonly width: number;
}): readonly string[] {
  return input.lines.flatMap((line) => {
    if (line.length <= input.width) {
      return [line];
    }
    const leadingWhitespace = line.match(LEADING_WHITESPACE_PATTERN)?.[0] ?? "";
    const body = line.slice(leadingWhitespace.length);
    const bullet = body.match(LIST_PREFIX_PATTERN)?.[0] ?? "";
    const firstPrefix = `${leadingWhitespace}${bullet}`;
    const continuationPrefix = " ".repeat(firstPrefix.length);
    const content = body.slice(bullet.length);
    const contentWidth = Math.max(20, input.width - firstPrefix.length);
    return wrapLine({ text: content, width: contentWidth }).map(
      (part, index) =>
        `${index === 0 ? firstPrefix : continuationPrefix}${part}`
    );
  });
}

function sanitizeCell(value: string): string {
  return value.replaceAll("\t", " ").replaceAll("\n", " ");
}

function sectionWithAnsi(title: string): void {
  const enableColor = isColorEnabled();
  const RESET = "\x1b[0m";
  const BOLD = "\x1b[1m";
  const MAGENTA = "\x1b[35m";

  const line = enableColor ? `${BOLD}${MAGENTA}${title}${RESET}` : title;
  writeLine("");
  writeLine(line);
}

function tableWithAnsi(input: {
  readonly columns: readonly string[];
  readonly rows: readonly (readonly DisplayCell[])[];
}): void {
  const enableColor = isColorEnabled();
  const RESET = "\x1b[0m";
  const BOLD = "\x1b[1m";

  const rows = input.rows.map((r) =>
    r.map((c) => (c === null || c === undefined ? "" : String(c)))
  );
  const widths = input.columns.map((col, i) => {
    const cellMax = Math.max(0, ...rows.map((r) => (r[i] ?? "").length));
    return Math.max(col.length, cellMax);
  });

  const pad = (s: string, w: number) =>
    s.length >= w ? s : s + " ".repeat(w - s.length);
  const header = input.columns
    .map((c, i) => pad(c, widths[i] ?? c.length))
    .join("  ");
  const sep = widths.map((w) => "-".repeat(Math.max(1, w))).join("  ");

  writeLine(enableColor ? `${BOLD}${header}${RESET}` : header);
  writeLine(sep);
  for (const r of rows) {
    const line = r.map((c, i) => pad(c ?? "", widths[i] ?? 0)).join("  ");
    writeLine(line);
  }
}

function panelWithAnsi(input: {
  readonly title?: string;
  readonly lines: readonly string[];
}): void {
  const titleRaw = (input.title ?? "").trim();
  writeLine("");
  if (titleRaw.length > 0) {
    writeLine(titleRaw);
  }
  for (const line of buildPanelLines({
    lines: input.lines,
    width: resolveReadingWidth() - 2,
  })) {
    writeLine(`  ${line}`);
  }
}

function kvWithAnsi(input: {
  readonly title?: string;
  readonly entries: readonly (readonly [key: string, value: DisplayCell])[];
}): void {
  const titleRaw = (input.title ?? "").trim();
  const keyWidth = Math.max(0, ...input.entries.map(([k]) => k.length));
  const pad = (s: string, w: number) =>
    s.length >= w ? s : s + " ".repeat(w - s.length);
  writeLine("");
  if (titleRaw.length > 0) {
    writeLine(titleRaw);
  }
  for (const [key, value] of input.entries) {
    const v = value === null || value === undefined ? "" : String(value);
    writeLine(`${pad(key, keyWidth)}  ${sanitizeCell(v)}`);
  }
}

export const display: Display = {
  section: (title) => {
    sectionWithAnsi(title);
    return Promise.resolve();
  },
  table: (input) => {
    tableWithAnsi(input);
    return Promise.resolve();
  },
  kv: (input) => {
    kvWithAnsi(input);
    return Promise.resolve();
  },
  panel: (input) => {
    panelWithAnsi(input);
    return Promise.resolve();
  },
  statusList: (input) => {
    renderStatusList({
      ...input,
      width: resolveReadingWidth(),
      output: createTextOutput(),
    });
    return Promise.resolve();
  },
  columns: (input) => {
    for (const block of input.blocks) {
      writeLine(block.trimEnd());
      writeLine("");
    }
    return Promise.resolve();
  },
};

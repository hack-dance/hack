import { lstat, stat } from "node:fs/promises";
import { basename, dirname, join, resolve } from "node:path";
import { cliExecutable } from "../lib/cli-executable.ts";
import type { ProjectContext } from "../lib/project.ts";
import { logger } from "./logger.ts";

/** The source CLI and diagnostic invocations enter the same Rust dashboard as
 * the installed command. No project-local executable or PATH search. */
export async function runProjectDashboard({
  project,
}: {
  readonly project: ProjectContext;
}): Promise<number> {
  const compiled = Bun.main.startsWith("/$bunfs/") || Bun.main.includes("~BUN");
  const directory = dirname(process.execPath);
  const archive = compiled && basename(process.execPath) === "hack";
  const bin = compiled
    ? join(directory, archive ? "hack-rust" : basename(cliExecutable()))
    : resolve(import.meta.dir, "../../dist/hack");
  const current = await stat(process.execPath);
  if (
    !compiled ||
    archive ||
    basename(process.execPath) === "hack-cli-compat"
  ) {
    const executable = await lstat(bin).catch(() => null);
    if (
      executable?.isFile() &&
      (executable.ino !== current.ino || executable.dev !== current.dev)
    ) {
      // The outer process owns diagnostic descriptors. Never re-enter a
      // diagnostic launch or inherit its report destinations in the UI.
      const diagnostics = new Set([
        "HACK_NATIVE_CPU_REPORT_FD",
        "HACK_TIMINGS",
        "HACK_TIMINGS_FILE",
      ]);
      const env = Object.fromEntries(
        Object.entries(process.env).filter(([name]) => !diagnostics.has(name))
      );
      try {
        const child = Bun.spawn([bin, "tui", "--path", project.projectRoot], {
          stdin: "inherit",
          stdout: "inherit",
          stderr: "inherit",
          env,
        });
        return await child.exited;
      } catch {
        // Report the same bounded error for all launch failures.
      }
    }
  }
  logger.error({
    message: compiled
      ? "Cannot open the Rust dashboard. Reinstall the complete CLI bundle."
      : "Build the Rust dashboard with bun run build before running tui from source.",
  });
  return 1;
}

const ANSI = "\x1b[";
function safeLine(line: string, columns: number): string {
  const text = Bun.stripANSI(line).replace(/[\p{Cc}\p{Cf}]/gu, " ");
  let width = 0;
  let result = "";
  for (const ch of text) {
    width += Bun.stringWidth(ch);
    if (width >= columns) {
      break;
    }
    result += ch;
  }
  return result;
}

/** The retained remote monitor only needs status and a scrolling audit tail.
 * Keep this legacy reader separate from the supported project dashboard. */
export async function runTextMonitor(opts: {
  readonly title: string;
  readonly status: () => Promise<readonly string[]>;
  readonly tail: () => Promise<readonly string[]>;
}): Promise<number> {
  const { stdin, stdout } = process;
  if (!(stdin.isTTY && stdout.isTTY)) {
    logger.error({ message: "The monitor requires an interactive terminal." });
    return 1;
  }
  const wasRaw = stdin.isRaw;
  const wasPaused = stdin.isPaused();
  let offset = 0;
  let status: readonly string[] = ["Loading status…"];
  const lines: string[] = [];
  const paint = () => {
    const width = stdout.columns || 80;
    const height = stdout.rows || 24;
    const head = [opts.title, "Status", ...status, "Gateway audit log"];
    const capacity = Math.max(0, height - head.length - 1);
    offset = Math.min(offset, Math.max(0, lines.length - capacity));
    const end = lines.length - offset;
    const visible =
      lines.length === 0
        ? ["Waiting for gateway activity…"]
        : lines.slice(Math.max(0, end - capacity), end);
    const frame = [...head, ...visible, "[q] quit   [↑/↓] scroll"]
      .slice(0, height)
      .map((line) => safeLine(line, width));
    stdout.write(`${ANSI}H${ANSI}J${frame.join("\r\n")}`);
  };
  const quit = Promise.withResolvers<void>();
  let active = true;
  const stop = () => {
    active = false;
    quit.resolve();
  };
  const key = (data: Buffer) => {
    const value = data.toString();
    if (value === "q" || value === "\x03") {
      stop();
    }
    if (value === `${ANSI}A`) {
      offset++;
    }
    if (value === `${ANSI}B`) {
      offset = Math.max(0, offset - 1);
    }
    if (active) {
      paint();
    }
  };
  let due = 0;
  const refresh = async () => {
    while (active) {
      if (Date.now() >= due) {
        status = await opts.status();
        due = Date.now() + 2000;
      }
      if (!active) {
        return;
      }
      const fresh = await opts.tail();
      if (!active) {
        return;
      }
      if (offset > 0) {
        offset += fresh.length;
      }
      lines.push(...fresh.slice(-400));
      lines.splice(0, Math.max(0, lines.length - 400));
      paint();
      await Bun.sleep(800);
    }
  };
  const signals = ["SIGINT", "SIGTERM", "SIGHUP", "SIGQUIT"] as const;
  for (const signal of signals) {
    process.on(signal, stop);
  }
  try {
    stdin.setRawMode(true);
    stdout.write(`${ANSI}?1049h${ANSI}?25l`);
    stdin.on("data", key);
    stdout.on("resize", paint);
    stdin.resume();
    await Promise.race([quit.promise, refresh()]);
    return 0;
  } finally {
    active = false;
    stdin.off("data", key);
    stdout.off("resize", paint);
    if (wasPaused) {
      stdin.pause();
    }
    for (const signal of signals) {
      process.off(signal, stop);
    }
    try {
      stdin.setRawMode(wasRaw);
    } finally {
      stdout.write(`${ANSI}?25h${ANSI}?1049l`);
    }
  }
}

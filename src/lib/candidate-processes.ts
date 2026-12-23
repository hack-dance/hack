import { realpath } from "node:fs/promises";
import { dirname, join } from "node:path";
import { DAEMON_PROCESS_TITLE } from "../constants.ts";
import { readProcessImage } from "../daemon/process-image.ts";
import { bundleChannelLauncher } from "./candidate-launcher.ts";

export type CandidateProcess = {
  readonly pid: number;
  readonly version: string;
  /** Executable name only; never retain potentially secret command arguments. */
  readonly command: string;
};

export type CandidateProcessReport = {
  readonly selected: string | null;
  readonly installed: readonly string[];
  readonly running: readonly CandidateProcess[];
  /** False means process enumeration failed, never that no old processes exist. */
  readonly complete: boolean;
};

const VERSION = /^5\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)-next\.[1-9]\d*$/;
const PROCESS_LINE = /^\s*(\d+)\s+(.+)$/;
const EXECUTABLES = [
  "hack-cli",
  "hack-cli-compat",
  "hack-native",
  "hack-lifecycle-supervisor",
];
const INTERPRETERS = ["", "/bin/sh ", "/bin/bash "];

function processLine(
  line: string
): { readonly pid: number; readonly command: string } | null {
  const match = PROCESS_LINE.exec(line);
  if (!match) {
    return null;
  }
  const pid = Number(match[1]);
  return Number.isSafeInteger(pid) && pid > 0
    ? { pid, command: match[2] ?? "" }
    : null;
}

function systemProcessTable(): string | null {
  try {
    const result = Bun.spawnSync(["/bin/ps", "-axww", "-o", "pid=,args="], {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
      timeout: 2000,
      maxBuffer: 4 * 1024 * 1024,
    });
    return result.exitCode === 0 && result.stdout.length < 4 * 1024 * 1024
      ? result.stdout.toString()
      : null;
  } catch {
    return null;
  }
}

/** A bounded, read-only sample of candidate executables, including detached
 * daemons. This is diagnostic evidence, never authority to stop or remove one.
 * Match the executable position, not arbitrary arguments mentioning a bundle.
 */
export async function candidateProcesses(opts: {
  readonly root: string;
  readonly installed: readonly string[];
  readonly selected: string | null;
  /** Fixture-only process table; production always runs the system ps. */
  readonly processTable?: string | null;
  readonly readImage?: (
    pid: number
  ) => Promise<{ readonly executable: string } | null>;
}): Promise<CandidateProcessReport> {
  const installed = [...opts.installed].sort(Bun.semver.order);
  const table =
    opts.processTable === undefined ? systemProcessTable() : opts.processTable;
  const running: CandidateProcess[] = [];
  const candidates = installed.flatMap((version) =>
    EXECUTABLES.map((command) => ({
      path: join(opts.root, "versions", version, "bundle", command),
      version,
      command,
    }))
  );
  let complete = table !== null;
  let titledInspections = 0;
  for (const line of table?.split("\n") ?? []) {
    const parsed = processLine(line);
    if (!parsed) {
      continue;
    }
    const { pid, command } = parsed;
    if (command.includes(opts.root)) {
      const candidate = candidates.find(({ path }) =>
        INTERPRETERS.some(
          (prefix) =>
            command === `${prefix}${path}` ||
            command.startsWith(`${prefix}${path} `)
        )
      );
      if (candidate) {
        running.push({
          pid,
          version: candidate.version,
          command: candidate.command,
        });
      }
      continue;
    }
    if (
      !(
        command === DAEMON_PROCESS_TITLE ||
        command.startsWith(`${DAEMON_PROCESS_TITLE} `)
      )
    ) {
      continue;
    }
    // hackd replaces argv with its title. The kernel image still identifies its
    // retained version; never retain the potentially secret argv read by this API.
    if (titledInspections++ >= 256) {
      complete = false;
      continue;
    }
    const image = await (opts.readImage ?? readProcessImage)(pid).catch(
      () => null
    );
    if (!image) {
      complete = false;
      continue;
    }
    const candidate = candidates.find(({ path }) => path === image.executable);
    if (candidate) {
      running.push({
        pid,
        version: candidate.version,
        command: candidate.command,
      });
    }
  }
  return {
    selected: opts.selected,
    installed,
    running,
    complete,
  };
}

/** Inspect this channel (including custom roots), or the default channel from
 * stable Hack. A malformed or unreadable receipt is an explicit unknown result.
 */
export async function inspectCandidateProcesses(opts: {
  readonly homeDir: string;
  readonly execPath?: string;
}): Promise<CandidateProcessReport | null> {
  const launcher = bundleChannelLauncher(opts.execPath ?? process.execPath);
  const channelRoot = launcher
    ? dirname(dirname(launcher))
    : join(opts.homeDir, ".hack-next");
  const file = Bun.file(join(channelRoot, ".selection.json"));
  if (!(await file.exists())) {
    return null;
  }
  try {
    const root = await realpath(channelRoot);
    if (file.size > 256 * 1024) {
      throw new Error("Oversized receipt");
    }
    const state: unknown = await file.json();
    if (
      !state ||
      typeof state !== "object" ||
      !("installed" in state) ||
      !state.installed ||
      typeof state.installed !== "object" ||
      Array.isArray(state.installed) ||
      !("selected" in state)
    ) {
      throw new Error("Malformed receipt");
    }
    const installed = Object.keys(state.installed);
    if (
      installed.length > 256 ||
      !installed.every((version) => VERSION.test(version)) ||
      !(
        state.selected === null ||
        (typeof state.selected === "string" &&
          installed.includes(state.selected))
      )
    ) {
      throw new Error("Malformed selection");
    }
    return await candidateProcesses({
      root,
      installed,
      selected: state.selected,
    });
  } catch {
    return { selected: null, installed: [], running: [], complete: false };
  }
}

export function candidateProcessSummary(
  report: CandidateProcessReport
): string {
  const latest = report.installed.at(-1);
  if (!latest) {
    return report.complete
      ? "No candidate version installed."
      : "Candidate process versions could not be fully inspected; running versions are unknown.";
  }
  const groups = report.installed.flatMap((version) => {
    const processes = report.running.filter((item) => item.version === version);
    const label =
      version !== report.selected || version !== latest ? "still on" : "on";
    return processes.length
      ? [
          `${processes.length} process${processes.length === 1 ? "" : "es"} ${label} ${version} (PIDs ${processes.map((item) => item.pid).join(", ")})`,
        ]
      : [];
  });
  const fallback = report.complete
    ? "no older candidate processes observed"
    : "running versions are unknown";
  const observation = groups.length ? groups.join("; ") : fallback;
  return `${latest} installed; selected ${report.selected ?? "stable"}; ${observation}.${report.complete ? "" : " Some process versions could not be inspected."} Running processes keep their version until they exit.`;
}

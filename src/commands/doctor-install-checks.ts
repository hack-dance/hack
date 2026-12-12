import { lstat, realpath, stat } from "node:fs/promises";
import { basename, delimiter, dirname, isAbsolute, join } from "node:path";
import { CliUsageError } from "../cli/command.ts";
import {
  GLOBAL_CADDY_COMPOSE_FILENAME,
  GLOBAL_CADDY_DIR_NAME,
} from "../constants.ts";
import {
  isCandidateRun,
  probeDaemonApi,
  requestDaemonJson,
} from "../daemon/client.ts";
import { resolveExecutingCliPath } from "../daemon/executing-cli.ts";
import {
  type DaemonPaths,
  daemonRuntimeSocketDir,
  resolveActiveDaemonSocketPath,
  resolveDaemonPaths,
} from "../daemon/paths.ts";
import {
  isUnixSocketAccepting,
  removeDaemonFilesIfStale,
} from "../daemon/process.ts";
import { readProcessImage } from "../daemon/process-image.ts";
import { DAEMON_RECONCILE_ONLY_ENV } from "../daemon/reconcile.ts";
import { diagnoseDaemonPaths } from "../daemon/socket-permissions.ts";
import { buildDaemonStatusReport, readDaemonStatus } from "../daemon/status.ts";
import { currentCandidateLauncher } from "../lib/candidate-launcher.ts";
import {
  candidateProcessSummary,
  inspectCandidateProcesses,
} from "../lib/candidate-processes.ts";
import { resolveGlobalHackDir } from "../lib/config-paths.ts";
import { buildDoctorDaemonCheck } from "../lib/doctor-daemon.ts";
import { INSTALL_FIXES, type InstallId } from "../lib/doctor-metadata.ts";
import { globalInstallVersion } from "../lib/global-install-version.ts";
import { HACK_VERSION } from "../lib/hack-version.ts";
import { resolveUserHomeDir } from "../lib/home-dir.ts";
import { canPrompt, confirmSafe } from "../lib/interactivity.ts";
import { quoteShellWord } from "../lib/logs.ts";
import { isHomebrewManagedHackPath } from "../lib/self-update.ts";
import { exec } from "../lib/shell.ts";
import { withSystemdIncompatibleNextStep } from "./daemon-systemd.ts";

function finding(name: InstallId, problem: boolean, message: string) {
  return {
    name,
    status: problem ? ("warn" as const) : ("ok" as const),
    message,
    standaloneSummary: true as const,
    durationMs: 0,
  };
}

function installUserHome(): string | null {
  try {
    return resolveUserHomeDir();
  } catch {
    // A CLI with a separate HACK_HOME can still inspect its daemon.
    return null;
  }
}

/** Keep the selected install identifiable without printing the user's absolute home. */
function displayPath(path: string, home = installUserHome()): string {
  if (!home || home === "/") {
    return path;
  }
  if (path === home) {
    return "~";
  }
  return path.startsWith(`${home}/`) ? `~${path.slice(home.length)}` : path;
}

/** A quoted tilde stays literal in the shell. Expand HOME and quote only the suffix. */
function shellPath(path: string, home: string | null): string {
  const label = displayPath(path, home);
  if (label === path) {
    return quoteShellWord(path);
  }
  return label === "~" ? '"$HOME"' : `"$HOME"${quoteShellWord(label.slice(1))}`;
}

// Keep PATH order and collapse symlinks. Discovering another install must never execute it.
export async function installPathCheck(opts: {
  path: string;
  home: string | null;
  selected: string | null;
}) {
  const directories = opts.path.split(delimiter).filter(isAbsolute);
  const first = Bun.which("hack", {
    PATH: directories.join(delimiter) || "/dev/null",
  });
  const paths = [
    ...directories.map((dir) => join(dir, "hack")),
    ...(opts.home ? [join(opts.home, ".hack/bin/hack")] : []),
  ];
  const selected = opts.selected
    ? await realpath(opts.selected).catch(() => null)
    : null;
  const installs = new Map<string, string>();
  for (const path of paths) {
    const info = await stat(path).catch(() => null);
    if (info?.isFile() && (info.mode & 0o111) !== 0) {
      const target = await realpath(path).catch(() => null);
      if (target && !installs.has(target)) {
        installs.set(target, path);
      }
    }
  }
  const shadow =
    first && selected && (await realpath(first).catch(() => null)) !== selected;
  const inventory = [...installs]
    .map(([real, path]) => {
      const brew =
        isHomebrewManagedHackPath(real) || isHomebrewManagedHackPath(path);
      const label = displayPath(path, opts.home);
      return brew
        ? `${label} (Homebrew${real.includes("/Cellar/hack/") ? ` ${real.split("/Cellar/hack/")[1]?.split("/")[0]}` : ""})`
        : label;
    })
    .join(", ");
  const selection = opts.selected ?? "";
  const command =
    basename(selection) === "hack"
      ? `export PATH=${shellPath(dirname(selection), opts.home)}:"$PATH"`
      : `invoke ${shellPath(selection, opts.home)} directly`;
  const firstLabel = first ? displayPath(first, opts.home) : "none";
  return finding(
    "install-path",
    Boolean(shadow),
    shadow
      ? `PATH selects ${firstLabel}; the selected Hack ${HACK_VERSION} is ${displayPath(selection, opts.home)}. Desktop can use the selected CLI by path. In your shell, ${command}. Installs: ${inventory}.`
      : `Hack ${HACK_VERSION}; first hack on PATH: ${firstLabel}. Installs: ${inventory || "none on PATH"}.`
  );
}

export function daemonInstallChecks(opts: {
  cliVersion: string;
  daemonVersion: string | null;
  cliPath: string | null;
  daemonPath: string | null;
  home: string;
  live: boolean;
  stale: boolean;
}) {
  const { cliVersion, daemonVersion, cliPath, daemonPath, home } = opts;
  const shared =
    cliPath !== null && daemonPath !== null && cliPath !== daemonPath;
  return [
    finding(
      "install-daemon-version",
      opts.live && cliVersion !== daemonVersion,
      opts.live
        ? `CLI ${cliVersion}; hackd ${daemonVersion ?? "version unknown"} in ${displayPath(home)}. ${cliVersion === daemonVersion ? "" : "Select the matching install or stop hackd from its owning install before starting the selected CLI’s daemon."}`
        : "No running hackd observed."
    ),
    finding(
      "install-shared-home",
      shared,
      shared
        ? `hackd runs ${displayPath(daemonPath)}; CLI runs ${displayPath(cliPath)}. Both use ${displayPath(home)}. Choose ${displayPath(daemonPath)} in Desktop if it supports this app, or give the selected CLI its own HACK_HOME before starting hackd.`
        : `Selected home: ${displayPath(home)}. ${opts.live && !daemonPath ? "Daemon executable unavailable." : "No other daemon executable observed."}`
    ),
    finding(
      "install-leftovers",
      opts.stale,
      opts.stale
        ? `Leftover hackd PID or socket in ${displayPath(home)}. Preview clearing these entries, then confirm; active owners are preserved.`
        : "No leftover hackd state observed."
    ),
  ];
}

export async function globalStackCheck(home: string) {
  const path = join(home, GLOBAL_CADDY_DIR_NAME, GLOBAL_CADDY_COMPOSE_FILENAME);
  let text: string;
  try {
    const info = await lstat(path);
    if (!info.isFile()) {
      return {
        legacy: false,
        result: finding(
          "install-global-stack",
          true,
          `Inspect the global proxy file at ${displayPath(path)}. Its layout could not be confirmed.`
        ),
      };
    }
    text = await Bun.file(path)
      .slice(0, 128 * 1024)
      .text();
  } catch (error) {
    const missing = (error as NodeJS.ErrnoException).code === "ENOENT";
    return {
      legacy: false,
      result: finding(
        "install-global-stack",
        !missing,
        missing
          ? "No installed global proxy file."
          : `Could not read the global proxy file at ${displayPath(path)}.`
      ),
    };
  }
  // Both the v4 template and the file written by v4.3.1 use this combination.
  const legacy =
    text.startsWith("name: hack-dev-proxy\n") &&
    text.includes("\n    image: lucaslorentz/caddy-docker-proxy:2.10\n") &&
    text.includes("\n      caddy: schemas.hack\n");
  return {
    legacy,
    result: finding(
      "install-global-stack",
      legacy,
      legacy
        ? `The global stack in ${displayPath(home)} uses the v4 proxy layout. Preview hack global install --plan --json. Review host DNS and trust steps, then run global install from the selected CLI.`
        : "No v4 proxy layout detected."
    ),
  };
}

export async function homeVersionCheck(
  home: string,
  cliVersion = HACK_VERSION,
  legacyProxy = false
) {
  try {
    const recorded = await globalInstallVersion(home);
    const version = recorded ?? (legacyProxy ? "4.x" : null);
    const different = Boolean(
      version && version.split(".")[0] !== cliVersion.split(".")[0]
    );
    return finding(
      "install-home-version",
      different,
      version
        ? `${recorded ? `Hack ${recorded} last configured this home` : "The unmarked home contains v4 global setup files"} (${displayPath(home)}); selected CLI ${cliVersion}.${different ? " Preview hack upgrade check --json before migrating this home, or select a separate HACK_HOME." : ""}`
        : "No global setup version record; older installs may not record one."
    );
  } catch {
    return finding(
      "install-home-version",
      true,
      `Could not read a valid global setup version from ${displayPath(home)}. Inspect the home before running global install.`
    );
  }
}

export function capabilityCheck(
  options: readonly { long: string }[],
  version = HACK_VERSION
) {
  const required = ["--browser-url"];
  const missing = required.filter(
    (flag) => !options.some((option) => option.long === flag)
  );
  const compatible = version.split(".")[0] === "5" && missing.length === 0;
  return finding(
    "install-capabilities",
    !compatible,
    compatible
      ? `Hack ${version} supports doctor ${required.join(" and ")}.`
      : `Desktop needs Hack 5 with doctor ${required.join(" and ")}. This CLI is ${version}.${missing.length ? ` Missing: ${missing.join(", ")}.` : ""} Choose a compatible CLI in Setup or update this install.`
  );
}

export async function inspectInstallChecks(
  options: readonly { long: string }[]
) {
  const home = resolveGlobalHackDir();
  const executing = resolveExecutingCliPath();
  const cliPath = executing
    ? await realpath(executing).catch(() => executing)
    : null;
  const launcher = currentCandidateLauncher();
  const userHome = installUserHome();
  const candidates =
    userHome && process.env.HACK_HOST_PROBES_DISABLE !== "1"
      ? await inspectCandidateProcesses({ homeDir: userHome })
      : null;
  const { state, api, version, daemonPath } = await observeDaemon();
  const stack = await globalStackCheck(home);
  const homeVersion = await homeVersionCheck(home, HACK_VERSION, stack.legacy);
  return [
    await installPathCheck({
      path: process.env.PATH ?? "",
      home: userHome,
      selected: launcher.kind === "stable" ? cliPath : launcher.command,
    }),
    capabilityCheck(options),
    ...daemonInstallChecks({
      home,
      cliPath,
      daemonPath,
      cliVersion: HACK_VERSION,
      daemonVersion: typeof version === "string" ? version : null,
      live: state.running || Boolean(api),
      stale:
        !(state.running || api) && (state.pid !== null || state.socketExists),
    }),
    {
      ...homeVersion,
      message: candidates
        ? `${homeVersion.message} ${candidateProcessSummary(candidates)}`
        : homeVersion.message,
    },
    stack.result,
  ];
}

export async function repairInstallLeftovers(apply: boolean) {
  const paths = resolveDaemonPaths({});
  const state = await readDaemonStatus({ paths });
  const socketPath = resolveActiveDaemonSocketPath({ paths });
  if (
    state.running ||
    (state.socketExists && (await isUnixSocketAccepting(socketPath)))
  ) {
    return finding(
      "install-leftovers",
      true,
      "A process or socket is still live. No entries cleared."
    );
  }
  if (!state.socketExists && state.pid === null) {
    return finding("install-leftovers", false, "No stale entries to clear.");
  }
  if (!apply) {
    return finding(
      "install-leftovers",
      true,
      `Preview: clear stale PID/socket entries under ${displayPath(paths.root)}. Add --yes to recheck ownership and apply.`
    );
  }
  const result = await removeDaemonFilesIfStale({
    pidPath: paths.pidPath,
    socketPath,
    observedPid: state.pid,
    socketPathRecordPath: paths.socketPathRecordPath,
    runtimeSocketDir: daemonRuntimeSocketDir(paths),
  });
  return finding(
    "install-leftovers",
    result.newerOwner,
    result.newerOwner
      ? "A live or changed owner was observed; cleanup stopped."
      : "Cleared stale hackd state."
  );
}

export async function checkDaemonStatus(opts?: {
  readonly paths?: DaemonPaths;
  readonly platform?: NodeJS.Platform;
}) {
  const paths = opts?.paths ?? resolveDaemonPaths({});
  const status = await readDaemonStatus({ paths });
  const socketPath = resolveActiveDaemonSocketPath({ paths });
  const probe = status.socketExists
    ? await probeDaemonApi({ socketPath, timeoutMs: 500 })
    : { reachable: false, compatible: false, version: null };

  const report = await withSystemdIncompatibleNextStep({
    report: buildDaemonStatusReport({
      pid: status.pid,
      processRunning: status.running,
      socketExists: status.socketExists,
      logExists: status.logExists,
      apiReachable: probe.reachable,
      apiCompatible: probe.compatible,
    }),
  });

  return buildDoctorDaemonCheck({
    report,
    candidate: isCandidateRun(),
    startRefusal:
      report.status === "running"
        ? null
        : diagnoseDaemonPaths({ paths, platform: opts?.platform }),
  });
}

async function observeDaemon() {
  const paths = resolveDaemonPaths({});
  const state = await readDaemonStatus({ paths });
  const api = state.socketExists
    ? await requestDaemonJson({
        path: "/v1/status",
        allowIncompatible: true,
        autoStart: false,
        timeoutMs: 500,
      })
    : null;
  const version = api?.json?.version;
  const pid = api?.ok ? api.json?.pid : null;
  const image =
    typeof pid === "number" && pid === state.pid && state.running
      ? await readProcessImage(pid)
      : null;
  const daemonPath = image?.executable ?? null;
  return { state, api, version, daemonPath };
}

async function repairDaemonVersion(apply: boolean) {
  const executing = resolveExecutingCliPath();
  const cli = executing ? await realpath(executing).catch(() => null) : null;
  const { api, version, daemonPath } = await observeDaemon();
  if (api?.ok && version === HACK_VERSION) {
    return finding(
      "install-daemon-version",
      false,
      "hackd already matches the selected CLI."
    );
  }
  if (
    !cli ||
    daemonPath !== cli ||
    typeof version !== "string" ||
    !Bun.semver.satisfies(version, "* || >=0.0.0-0") ||
    Bun.semver.order(version, HACK_VERSION) >= 0
  ) {
    return finding(
      "install-daemon-version",
      true,
      "Select the matching CLI, or stop hackd from its owning install and start the selected install. Automatic restart needs an older hackd running this executable."
    );
  }
  if (!apply) {
    return finding(
      "install-daemon-version",
      true,
      `Preview: restart hackd ${version} from ${displayPath(cli)} to run ${HACK_VERSION}. Add --yes to recheck and apply.`
    );
  }
  const run = await exec([cli, "daemon", "start", "--json"], {
    env: { HACK_MCP_COMMAND: cli, [DAEMON_RECONCILE_ONLY_ENV]: "1" },
    stdin: "ignore",
    timeoutMs: 60_000,
  });
  const after = await observeDaemon();
  const confirmed =
    run.exitCode === 0 &&
    after.api?.ok &&
    after.version === HACK_VERSION &&
    after.daemonPath === cli;
  return finding(
    "install-daemon-version",
    !confirmed,
    confirmed
      ? `Verified hackd ${HACK_VERSION} from ${displayPath(cli)}.`
      : `Daemon restart exited ${run.exitCode}; the selected version and executable could not be confirmed. Check hack daemon status --json.`
  );
}

const INSTALL_REPAIRS = new Map([
  ["install-leftovers", repairInstallLeftovers],
  ["install-daemon-version", repairDaemonVersion],
]);

/** Install mode never enters broader project discovery or guided remediation. */
export async function installDoctorMode(
  opts: Readonly<Record<string, unknown>>,
  options: readonly { long: string }[]
) {
  const id = opts.only;
  const selected = typeof id === "string" && Object.hasOwn(INSTALL_FIXES, id);
  if (!(opts.installChecks || selected)) {
    return null;
  }
  const allowed = opts.installChecks
    ? ["installChecks", "json"]
    : ["only", "fix", "yes", "json"];
  if (
    Object.entries(opts).some(
      ([key, value]) =>
        value !== undefined && value !== false && !allowed.includes(key)
    ) ||
    (selected && !opts.fix)
  ) {
    throw new CliUsageError(
      "Use --install-checks [--json], or --fix --only <install repair> [--yes] [--json]."
    );
  }
  if (!selected) {
    return { results: await inspectInstallChecks(options), refused: false };
  }
  const repair = INSTALL_REPAIRS.get(id);
  if (!repair) {
    const checks = await inspectInstallChecks(options);
    const row = checks.find((check) => check.name === id);
    if (!row) {
      throw new CliUsageError("Unknown install check.");
    }
    // PATH, home selection and privileged or repository migration steps belong to the user.
    // Return the concrete choice and command discovered for this install.
    return {
      results: [row],
      refused: opts.yes === true && row.status !== "ok",
    };
  }
  let apply = opts.yes === true;
  let result = await repair(apply);
  if (
    !(apply || opts.json) &&
    canPrompt() &&
    result.message.startsWith("Preview:")
  ) {
    process.stdout.write(`${result.message}\n`);
    apply = await confirmSafe({
      message: "Apply this repair?",
      initialValue: false,
      nonInteractive: "decline",
    });
    if (apply) {
      result = await repair(true);
    }
  }
  return { results: [result], refused: apply && result.status !== "ok" };
}

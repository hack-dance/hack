import { access, rm } from "node:fs/promises";
import { basename, dirname, resolve } from "node:path";
import { confirm, isCancel } from "@clack/prompts";
import type { CommandHandlerFor } from "../cli/command.ts";
import {
  CliUsageError,
  defineCommand,
  defineOption,
  withHandler,
} from "../cli/command.ts";
import { optJson } from "../cli/options.ts";
import { archiveEntry } from "../lib/archive-entry.ts";
import {
  type CandidateLauncher,
  currentCandidateLauncher,
  launcherCommand,
} from "../lib/candidate-launcher.ts";
import { emitCliResult } from "../lib/cli-result.ts";
import { resolveGlobalHackDir } from "../lib/config-paths.ts";
import {
  formatCompanionRepairGuidance,
  type InstallCompanionName,
  inspectInstallCompanions,
} from "../lib/install-companions.ts";
import { canPrompt } from "../lib/interactivity.ts";
import { MACHINE_SCHEMAS, machineSuccess } from "../lib/machine-output.ts";
import {
  ensureBundledMutagenInstalled,
  getMutagenPath,
} from "../lib/mutagen.ts";
import {
  compareVersions,
  detectHackInstall,
  downloadAndExtractRelease,
  installExtractedRelease,
  resolveGithubRelease,
  resolveUpdateTarget,
  selectCliTarballAsset,
} from "../lib/self-update.ts";
import { escapeTerminalControls } from "../lib/terminal-text.ts";
import { observeUpdate } from "../lib/update-observe.ts";
import {
  type InstalledBinary,
  type PostUpdateDaemonResult,
  reconcileDaemonAfterUpdate,
} from "./daemon-upgrade.ts";

const optCheck = defineOption({
  name: "check",
  type: "boolean",
  long: "--check",
  description: "Check for updates (do not install)",
} as const);

const optYes = defineOption({
  name: "yes",
  type: "boolean",
  long: "--yes",
  description: "Apply update without prompting",
} as const);

const optTag = defineOption({
  name: "tag",
  type: "string",
  long: "--tag",
  valueHint: "<tag>",
  description: "Update to a specific release tag (e.g. v1.4.0)",
} as const);

const optObserve = defineOption({
  name: "observe",
  type: "boolean",
  long: "--observe",
  description:
    "With --check --json, report updates for any install kind without installing or refusing (one release read)",
} as const);

const optRepair = defineOption({
  name: "repair",
  type: "boolean",
  long: "--repair",
  description:
    "Reinstall verified release binaries and assets to repair missing or mismatched helpers",
} as const);

const options = [
  optCheck,
  optYes,
  optTag,
  optObserve,
  optRepair,
  optJson,
] as const;
const positionals = [] as const;

const spec = defineCommand({
  name: "update",
  summary: "Update hack to the latest release",
  group: "Diagnostics",
  description: [
    "Downloads and installs the latest stable hack release from GitHub.",
    "",
    "Refusals (installation left unchanged):",
    "- Refuses Homebrew installs (`brew upgrade hack-dance/tap/hack` or `brew reinstall hack-dance/tap/hack`), symlinks, local-dev wrappers, candidate launchers (`hack-next` / `hack-v5`), and non-writable binaries or directories.",
    "- Refuses downgrades via `--tag` (use `hack-install.sh` with `HACK_INSTALL_TAG`), missing platform assets, missing out-of-archive SHA-256 digests, checksum/version/companion handshake mismatches, and non-regular installation targets.",
    "- Use a real assets directory containing only directories and regular files. Move symlinks and special files outside it. Its parent must be writable for backups.",
    "",
    "Backups & retention:",
    "- Backups are written to private 0700 `.hack-update-backup-*` directories beside the assets directory (default `~/.hack/`, or `dirname(HACK_ASSETS_DIR)`), each with a 0600 `manifest.json`.",
    "- Keeps the 2 newest completed backups and all completed backups younger than 7 days; older completed backups beyond the newest 2, and incomplete backups (`staging`, `assets-published`, or already-recovered `assets-displaced`) older than 24 hours while the live assets directory exists, are reclaimed best-effort on subsequent updates.",
    "- Safety limits: never adopts or deletes legacy backups created before phase/identity tracking, `rollback-uncertain` backups, `assets-displaced` backups holding displaced assets, unrecognized/non-private/symlinked directories, or any backup holding `assets/` while the live assets directory is absent.",
    "",
    "Notes:",
    "- Updates the installed CLI, its companions and assets. A local-bin link to an extracted release updates that archive in place. Renamed copies cannot self-update.",
    "- `--repair` reinstalls the current (or `--tag`) release from verified archive bytes to restore missing or mismatched helpers and asset modes (v5 standalone installs only).",
    "- `--check --json --observe` only reports: current, latest, availability, install kind and the upgrade command for this install.",
  ].join("\n"),
  options,
  positionals,
  subcommands: [],
} as const);

type Spec = typeof spec;

/**
 * The refusal names how this install kind is updated (HACK-2251): `hack-next`
 * through its channel manager; a bundle run directly, by installing a newer
 * reviewed bundle (there is no command for that).
 */
export function candidateUpdateRefusal(launcher: CandidateLauncher): string {
  if (launcher.kind === "hack-next") {
    return `Refusing to self-update the opt-in native candidate. Upgrade it through its channel manager: ${launcherCommand(launcher, ["--manager", "upgrade", "--version"])} <newer prerelease> (${launcherCommand(launcher, ["--manager", "status"])} shows the selected version).`;
  }
  return "Refusing to self-update the opt-in native candidate. Install a separately reviewed candidate bundle to update it.";
}

// The Rust front end sets only its own basename for this invocation.
function updateExecutable(): string {
  if (basename(process.execPath) !== "hack-cli-compat") {
    return archiveEntry(process.execPath) ?? process.execPath;
  }
  const name = process.env.HACK_CLI_UPDATE_ENTRY;
  if (name === "hack" || name === "hack-real" || name === "hack-cli") {
    return resolve(dirname(process.execPath), name);
  }
  return process.execPath;
}

/** A compiled CLI must never search PATH for another install to replace.
 * Only source runs need discovery, and legacy native candidates must refuse
 * before that lookup even when they lack a launcher marker. */
function updateInvocation(
  version: string
):
  | { readonly ok: true; readonly executable: string }
  | { readonly ok: false; readonly error: string } {
  const compiled = Bun.main.startsWith("/$bunfs/");
  const executable = updateExecutable();
  const name = basename(executable);
  if (
    process.env.HACK_CANDIDATE_ENTRYPOINT ||
    (compiled
      ? name === "hack-cli" || version.includes("-")
      : process.env.HACK_RUNTIME_BACKEND === "native")
  ) {
    return {
      ok: false,
      error: candidateUpdateRefusal(currentCandidateLauncher()),
    };
  }
  if (!compiled) {
    return { ok: true, executable: resolveSourceUpdateTarget() };
  }
  // A v4 updater can install hack alone. In a split archive that same
  // executable is the companion and must never replace itself as the CLI.
  if (
    basename(process.execPath) === "hack" &&
    (process.env.HACK_CLI_UPDATE_ENTRY === "hack-rust" || name === "hack-rust")
  ) {
    return {
      ok: false,
      error:
        "Run the archive's hack-rust entry point to update or repair this installation. If it is missing, reinstall the archive.",
    };
  }
  if (name !== "hack" && name !== "hack-real") {
    return {
      ok: false,
      error: `Refusing to self-update a renamed executable: ${escapeTerminalControls(executable)}. Run the installed hack command instead.`,
    };
  }
  return { ok: true, executable };
}

const handleUpdate: CommandHandlerFor<Spec> = async ({
  ctx,
  args,
}): Promise<number> => {
  if (args.options.observe === true) {
    return await handleObserve({ ctx, args });
  }
  const invocation = updateInvocation(ctx.cli.version);
  if (!invocation.ok) {
    return writeResult({
      json: args.options.json === true,
      result: invocation,
    });
  }

  const target = resolveUpdateTarget();
  if (!target) {
    return writeResult({
      json: args.options.json === true,
      result: {
        ok: false,
        error: `Unsupported platform/arch: ${process.platform}/${process.arch}`,
      },
    });
  }

  const repair = args.options.repair === true;
  const bin = await resolveSelfUpdateBinaryPath({
    repair,
    executable: invocation.executable,
  });
  if (!bin.ok) {
    return writeResult({
      json: args.options.json === true,
      result: { ok: false, error: bin.error },
    });
  }

  const assetsDir = resolveAssetsDir();
  const explicitTag =
    typeof args.options.tag === "string" ? args.options.tag : undefined;
  const currentVersion = ctx.cli.version;
  const tag = explicitTag ?? (repair ? `v${currentVersion}` : undefined);

  const releaseRes = await resolveGithubRelease({ tag });
  if (!releaseRes.ok) {
    return writeResult({
      json: args.options.json === true,
      result: { ok: false, error: releaseRes.error },
    });
  }

  const latestVersion = releaseRes.version;

  const { cmp, updateAvailable } = compareVersions({
    current: currentVersion,
    latest: latestVersion,
  });
  if (cmp === null || updateAvailable === null) {
    return writeResult({
      json: args.options.json === true,
      result: {
        ok: false,
        error: `Unable to compare versions (current=${currentVersion}, latest=${latestVersion})`,
      },
    });
  }

  if (cmp === 1 && (repair || explicitTag !== undefined)) {
    return writeResult({
      json: args.options.json === true,
      result: {
        ok: false,
        error: `Refusing to downgrade v${currentVersion} to v${latestVersion} via \`hack update\`; installation unchanged. To install an older release, download and verify hack-install.sh with HACK_INSTALL_TAG=v${latestVersion}.`,
      },
    });
  }

  const shouldInspectCompanions =
    !updateAvailable || (repair && args.options.check === true);
  const companions = shouldInspectCompanions
    ? await inspectInstallCompanions({ binaryPath: bin.path })
    : null;
  const missingCompanions =
    companions?.problems.map((problem) => problem.name) ?? [];
  const repairNeeded = companions !== null && !companions.ok;

  if (!(updateAvailable || (repair && cmp === 0))) {
    if (repairNeeded && companions !== null) {
      const guidance = `Already on v${currentVersion}, but ${formatCompanionRepairGuidance({ installKind: "standalone", problems: companions.problems })}`;
      if (args.options.check === true) {
        return writeResult({
          json: args.options.json === true,
          result: {
            ok: true,
            current: currentVersion,
            latest: latestVersion,
            updateAvailable: false,
            installed: false,
            repairNeeded: true,
            missingCompanions,
            target,
            binaryPath: bin.path,
            assetsDir,
          },
          human: guidance,
        });
      }
      return writeResult({
        json: args.options.json === true,
        result: {
          ok: false,
          error: guidance,
        },
      });
    }
    return writeResult({
      json: args.options.json === true,
      result: {
        ok: true,
        current: currentVersion,
        latest: latestVersion,
        updateAvailable: false,
        installed: false,
        repairNeeded: false,
        target,
        binaryPath: bin.path,
        assetsDir,
      },
      human: `Already up to date (v${currentVersion}).`,
    });
  }

  const asset = selectCliTarballAsset({
    release: releaseRes.release,
    version: latestVersion,
    target,
  });
  if (!asset) {
    return writeResult({
      json: args.options.json === true,
      result: {
        ok: false,
        error: `Release assets incomplete; retry later (missing ${target.platform}/${target.arch} for v${latestVersion}).`,
      },
    });
  }

  // The archive's own SHA256SUMS cannot vouch for the archive. Without the
  // digest GitHub records for the asset there is no outside check: refuse.
  const archiveSha256 = asset.sha256;
  if (archiveSha256 === undefined && args.options.check !== true) {
    return writeResult({
      json: args.options.json === true,
      result: {
        ok: false,
        error: `Release metadata has no SHA-256 digest for ${asset.name}; installation unchanged. Retry later. To install it anyway, run the current hack-install.sh with HACK_INSTALL_VERSION=${latestVersion} and HACK_INSTALL_SHA256 set to the archive's SHA-256 from a source you trust.`,
      },
    });
  }

  const repairingSameVersion = repair && cmp === 0;
  const announce = repairingSameVersion
    ? `Repair available for v${latestVersion} (reinstall verified binaries and assets)`
    : `Update available: v${currentVersion} -> v${latestVersion}`;
  if (args.options.check === true) {
    return writeResult({
      json: args.options.json === true,
      result: {
        ok: true,
        current: currentVersion,
        latest: latestVersion,
        updateAvailable,
        installed: false,
        ...(companions !== null ? { repairNeeded } : {}),
        ...(repairNeeded ? { missingCompanions } : {}),
        target,
        binaryPath: bin.path,
        assetsDir,
      },
      human: announce,
    });
  }

  const wantsInstall = await confirmInstall({
    yes: args.options.yes === true,
    // canPrompt() covers stdin and stdout TTYs plus the explicit opt-outs; a
    // piped stdin alone would otherwise spin in the clack prompt (HACK-1385).
    isTty: canPrompt(),
    prompt: `${announce}. Install now?`,
  });
  if (!wantsInstall.ok) {
    return writeResult({
      json: args.options.json === true,
      result: { ok: false, error: wantsInstall.error },
    });
  }
  if (!wantsInstall.install) {
    return writeResult({
      json: args.options.json === true,
      result: {
        ok: true,
        current: currentVersion,
        latest: latestVersion,
        updateAvailable,
        installed: false,
        ...(companions !== null ? { repairNeeded } : {}),
        ...(repairNeeded ? { missingCompanions } : {}),
        target,
        binaryPath: bin.path,
        assetsDir,
      },
      human: "Aborted.",
    });
  }

  const extracted = await downloadAndExtractRelease({
    url: asset.url,
    version: latestVersion,
    // Present: the missing-digest case returned above, and --check never gets here.
    sha256: archiveSha256 ?? "",
  });
  if (!extracted.ok) {
    return writeResult({
      json: args.options.json === true,
      result: { ok: false, error: extracted.error },
    });
  }

  let backupManifest: string | undefined;
  let installedBinary: InstalledBinary | undefined;
  let backupCleanupWarnings:
    | readonly { readonly dir: string; readonly reason: string }[]
    | undefined;
  try {
    const install = await installExtractedRelease({
      version: latestVersion,
      extractedReleaseDir: extracted.extractedReleaseDir,
      binaryPath: bin.path,
      assetsDir,
    });
    if (!install.ok) {
      return writeResult({
        json: args.options.json === true,
        result: { ok: false, error: install.error },
      });
    }
    backupManifest = install.backupManifest;
    installedBinary = install.installedBinary;
    backupCleanupWarnings = install.backupCleanupWarnings;
  } finally {
    // Best-effort cleanup; avoid failing the update after a successful install.
    await rm(extracted.tmpDir, { recursive: true, force: true }).catch(
      () => undefined
    );
  }

  const mutagenProvision = await ensureMutagenAfterUpdate();
  // An installed login service still runs the old hackd: bring it up to
  // the new executable (best effort; never fails the update).
  const daemon = await reconcileDaemonAfterUpdate({
    binaryPath: bin.path,
    installed: installedBinary,
  });

  return writeResult({
    json: args.options.json === true,
    result: {
      ok: true,
      current: currentVersion,
      latest: latestVersion,
      updateAvailable,
      installed: true,
      ...(repairingSameVersion ? { repaired: true } : {}),
      target,
      binaryPath: bin.path,
      assetsDir,
      mutagen: mutagenProvision,
      backupManifest,
      ...(backupCleanupWarnings ? { backupCleanupWarnings } : {}),
      daemon,
    },
    human: [
      repairingSameVersion
        ? `Repaired v${latestVersion}. Backup manifest: ${backupManifest}`
        : `Updated to v${latestVersion}. Backup manifest: ${backupManifest}`,
      ...(backupCleanupWarnings ?? []).map(
        (warning) =>
          `Warning: skipped old update backup cleanup (${warning.dir}): ${warning.reason}`
      ),
      ...describePostUpdateDaemon(daemon),
    ].join("\n"),
  });
};

/** The human line for {@link reconcileDaemonAfterUpdate}, if any. */
function describePostUpdateDaemon(result: PostUpdateDaemonResult): string[] {
  if (result.status === "skipped") {
    return [];
  }
  if (result.status === "failed") {
    return [
      `hackd was not updated: ${result.message} | Run: ${result.next_step}`,
    ];
  }
  return result.action === "none"
    ? []
    : [`hackd ${result.action} (${result.manager}) on the new version.`];
}

/**
 * Read-only report for every install kind, including Homebrew and candidate
 * launchers that `hack update` refuses to modify (HACK-2218 R14).
 */
const handleObserve: CommandHandlerFor<Spec> = async ({ ctx, args }) => {
  if (!(args.options.check === true && args.options.json === true)) {
    throw new CliUsageError("--observe requires --check and --json.");
  }
  if (args.options.yes === true || typeof args.options.tag === "string") {
    throw new CliUsageError("--observe cannot use --yes or --tag.");
  }
  if (args.options.repair === true) {
    throw new CliUsageError("--observe cannot use --repair.");
  }
  const report = await observeUpdate({
    version: ctx.cli.version,
    executable: updateExecutable(),
    compiled: Bun.main.startsWith("/$bunfs/"),
    env: process.env,
  });
  emitCliResult({
    result: machineSuccess({
      schema: MACHINE_SCHEMAS.updateCheck,
      data: report,
    }),
  });
  return 0;
};

async function confirmInstall(opts: {
  readonly yes: boolean;
  readonly isTty: boolean;
  readonly prompt: string;
}): Promise<
  | { readonly ok: true; readonly install: boolean }
  | { readonly ok: false; readonly error: string }
> {
  if (opts.yes) {
    return { ok: true, install: true };
  }
  if (!opts.isTty) {
    return {
      ok: false,
      error: "Non-interactive shell; re-run with --yes to apply the update.",
    };
  }

  const res = await confirm({ message: opts.prompt, initialValue: true });
  if (isCancel(res)) {
    return { ok: true, install: false };
  }
  return { ok: true, install: res === true };
}

function resolveAssetsDir(): string {
  const env = (process.env.HACK_ASSETS_DIR ?? "").trim();
  if (env.length > 0) {
    return resolve(env);
  }

  return resolve(resolveGlobalHackDir(), "assets");
}

type MutagenProvisionResult = {
  readonly available: boolean;
  readonly installed: boolean;
  readonly path: string | null;
  readonly warning?: string;
};

async function ensureMutagenAfterUpdate(): Promise<MutagenProvisionResult> {
  const existing = getMutagenPath();
  if (existing) {
    return {
      available: true,
      installed: false,
      path: existing,
    };
  }

  const installed = await ensureBundledMutagenInstalled();
  if (installed.ok) {
    return {
      available: true,
      installed: installed.installed,
      path: installed.mutagenPath,
    };
  }

  const fallback = getMutagenPath();
  return {
    available: Boolean(fallback),
    installed: false,
    path: fallback,
    warning: installed.message
      ? `${installed.reason}: ${installed.message}`
      : installed.reason,
  };
}

async function resolveSelfUpdateBinaryPath(opts: {
  readonly repair: boolean;
  readonly executable: string;
}): Promise<
  | { readonly ok: true; readonly path: string }
  | { readonly ok: false; readonly error: string }
> {
  // The slim launcher is a shell script. Replace its running hack-real and
  // adjacent helpers without looking up a different hack or replacing the shim.
  const candidate = opts.executable;

  const install = await detectHackInstall({ path: candidate });
  if (install.status === "missing") {
    return { ok: false, error: `hack binary not found at: ${candidate}` };
  }

  if (install.kind === "homebrew") {
    return {
      ok: false,
      error: [
        "Refusing to self-update because hack is installed via Homebrew.",
        install.linkTarget
          ? `  ${install.path} -> ${install.linkTarget}`
          : `  ${install.path}`,
        "",
        opts.repair ? "Reinstall or upgrade it with:" : "Upgrade it with:",
        "  brew update",
        ...(opts.repair
          ? ["  brew reinstall hack-dance/tap/hack"]
          : ["  brew upgrade hack-dance/tap/hack"]),
      ].join("\n"),
    };
  }

  if (install.kind === "symlink") {
    return {
      ok: false,
      error: [
        "Refusing to self-update because hack is installed as a symlink.",
        `  ${install.path} -> ${install.linkTarget}`,
        "",
        "Install the release build using the installer script, then re-run:",
        "  curl -fsSL https://github.com/hack-dance/hack/releases/latest/download/hack-install.sh --output hack-install.sh && bash hack-install.sh",
      ].join("\n"),
    };
  }

  if (install.kind === "dev-wrapper") {
    return {
      ok: false,
      error: [
        "Refusing to self-update because hack is a local-dev wrapper install.",
        "",
        opts.repair
          ? "Rebuild local companions (`bun run build:config-compiler && bun run build:lifecycle-supervisor`) or install the release build with hack-install.sh."
          : "Install the release build with the installer script, then re-run `hack update`.",
      ].join("\n"),
    };
  }

  const writable =
    (await access(candidate, 2).then(
      () => true,
      () => false
    )) &&
    (await access(dirname(candidate), 2).then(
      () => true,
      () => false
    ));
  if (!writable) {
    return {
      ok: false,
      error: [
        "Refusing to self-update because the current hack binary or its directory is not writable:",
        `  ${candidate}`,
        "",
        "Reinstall hack with the release installer script and ensure it is on your PATH, then re-run.",
      ].join("\n"),
    };
  }

  return { ok: true, path: candidate };
}

function resolveSourceUpdateTarget(): string {
  if (basename(process.execPath) === "hack") {
    return process.execPath;
  }

  const which = Bun.which("hack");
  if (typeof which === "string" && which.trim().length > 0) {
    return which;
  }

  return resolve(resolveGlobalHackDir(), "bin", "hack");
}

type UpdateOutput =
  | {
      readonly ok: true;
      readonly current: string;
      readonly latest: string;
      readonly updateAvailable: boolean;
      readonly installed: boolean;
      readonly repaired?: boolean;
      readonly repairNeeded?: boolean;
      readonly missingCompanions?: readonly InstallCompanionName[];
      readonly target: {
        readonly platform: string;
        readonly arch: string;
      };
      readonly binaryPath: string;
      readonly assetsDir: string;
      readonly mutagen?: MutagenProvisionResult;
      readonly backupManifest?: string;
      readonly backupCleanupWarnings?: readonly {
        readonly dir: string;
        readonly reason: string;
      }[];
      readonly daemon?: PostUpdateDaemonResult;
    }
  | {
      readonly ok: false;
      readonly error: string;
    };

function writeResult(opts: {
  readonly json: boolean;
  readonly result: UpdateOutput;
  readonly human?: string;
}): number {
  if (opts.json) {
    process.stdout.write(`${JSON.stringify(opts.result, null, 2)}\n`);
    return opts.result.ok ? 0 : 1;
  }

  if (opts.result.ok) {
    process.stdout.write(`${opts.human ?? "OK"}\n`);
    return 0;
  }

  process.stderr.write(`${opts.result.error}\n`);
  return 1;
}

export const updateCommand = withHandler(spec, handleUpdate);

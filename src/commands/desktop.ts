import { confirm, isCancel } from "@clack/prompts";
import type { CommandHandlerFor } from "../cli/command.ts";
import { defineCommand, defineOption, withHandler } from "../cli/command.ts";
import { optJson } from "../cli/options.ts";
import { emitCliResult } from "../lib/cli-result.ts";
import {
  DESKTOP_SUMS_ASSET,
  type DesktopInstallInfo,
  detectDesktopInstall,
  downloadAndInstallDesktop,
  launchDesktopApp,
  launchMenuBarApp,
  normalizeDesktopPlatform,
  resolveDesktopReleaseSpec,
} from "../lib/desktop-install.ts";
import { canPrompt } from "../lib/interactivity.ts";
import { MACHINE_SCHEMAS, machineSuccess } from "../lib/machine-output.ts";

const optMenubar = defineOption({
  name: "menubar",
  type: "boolean",
  long: "--menubar",
  description: "Start the Hack menu bar app (macOS only)",
} as const);

const options = [optMenubar, optJson] as const;
const positionals = [] as const;

const desktopSpec = defineCommand({
  name: "desktop",
  summary: "Open or install Hack Desktop and its menu bar app",
  group: "Global",
  description: [
    "Opens the installed Hack Desktop app, starts the menu bar helper (`--menubar`),",
    "or inspects the current desktop installation (`--json`).",
    "",
    "If Hack Desktop is not installed, prints installation guidance and—when running",
    "interactively—offers to download, verify (SHA-256 against SHA256SUMS-desktop),",
    "and install the desktop release matching this CLI version after confirmation.",
  ].join("\n"),
  options,
  positionals,
  subcommands: [],
} as const);

type DesktopSpec = typeof desktopSpec;

export type DesktopCommandDeps = {
  readonly detect?: typeof detectDesktopInstall;
  readonly downloadAndInstall?: typeof downloadAndInstallDesktop;
  readonly launchDesktop?: typeof launchDesktopApp;
  readonly launchMenuBar?: typeof launchMenuBarApp;
  readonly promptConfirm?: (message: string) => Promise<boolean>;
  readonly canPrompt?: () => boolean;
  readonly platform?: NodeJS.Platform;
  readonly arch?: string;
  readonly stdout?: (line: string) => void;
  readonly stderr?: (line: string) => void;
};

function printInstallGuidance(opts: {
  readonly cliVersion: string;
  readonly platform: NodeJS.Platform;
  readonly arch: string;
  readonly reason: string;
  readonly write: (line: string) => void;
}): void {
  const spec = resolveDesktopReleaseSpec({
    version: opts.cliVersion,
    platform: opts.platform,
    arch: opts.arch,
  });
  opts.write(opts.reason);
  if (spec) {
    opts.write(`Release: ${spec.releasePageUrl}`);
    opts.write(
      `Asset:   ${spec.assetName} (verified against ${DESKTOP_SUMS_ASSET})`
    );
  } else {
    opts.write("Releases: https://github.com/hack-dance/hack/releases");
  }
  opts.write("Guide:   https://hack.foo/docs/v5/guides/install-desktop");
}

export async function runDesktopCommand(opts: {
  readonly cliVersion: string;
  readonly menubar: boolean;
  readonly json: boolean;
  readonly deps?: DesktopCommandDeps;
}): Promise<number> {
  const deps = opts.deps ?? {};
  const platform = deps.platform ?? process.platform;
  const arch = deps.arch ?? process.arch;
  const detect = deps.detect ?? detectDesktopInstall;
  const install = deps.downloadAndInstall ?? downloadAndInstallDesktop;
  const openDesktop = deps.launchDesktop ?? launchDesktopApp;
  const openMenuBar = deps.launchMenuBar ?? launchMenuBarApp;
  const writeOut =
    deps.stdout ?? ((line: string) => process.stdout.write(`${line}\n`));
  const writeErr =
    deps.stderr ?? ((line: string) => process.stderr.write(`${line}\n`));
  const allowPrompt = deps.canPrompt ?? canPrompt;
  const askConfirm =
    deps.promptConfirm ??
    (async (message: string) => {
      const answer = await confirm({
        message,
        initialValue: false,
      });
      return !isCancel(answer) && answer === true;
    });

  const info: DesktopInstallInfo = await detect({ platform, arch });

  if (opts.json) {
    emitCliResult({
      result: machineSuccess({
        schema: MACHINE_SCHEMAS.desktop,
        data: info,
      }),
    });
    return 0;
  }

  if (opts.menubar && normalizeDesktopPlatform(platform) !== "darwin") {
    writeErr(
      "The Hack menu bar app is macOS-only. Run `hack desktop` to open Hack Desktop on Linux."
    );
    return 1;
  }

  // Case 1: Installed and ready for the requested target.
  if (opts.menubar && info.menubar.installed && info.menubar.path) {
    const launched = openMenuBar({ path: info.menubar.path, platform });
    if (!launched.ok) {
      writeErr(launched.message);
      return 1;
    }
    writeOut(`Started Hack Menu Bar (${launched.path})`);
    return 0;
  }

  if (!opts.menubar && info.installed && info.path) {
    const launched = openDesktop({ path: info.path, platform });
    if (!launched.ok) {
      writeErr(launched.message);
      return 1;
    }
    writeOut(`Opened Hack Desktop (${launched.path})`);
    return 0;
  }

  // Case 2: Missing Hack Desktop (or older bundle without HackMenuBar.app).
  const missingReason =
    opts.menubar && info.installed
      ? `Installed Hack Desktop (${info.version ?? "unknown version"} at ${info.path}) does not include the menu bar helper.`
      : "Hack Desktop is not installed.";

  printInstallGuidance({
    cliVersion: opts.cliVersion,
    platform,
    arch,
    reason: missingReason,
    write: writeErr,
  });

  const spec = resolveDesktopReleaseSpec({
    version: opts.cliVersion,
    platform,
    arch,
  });

  if (!(spec && allowPrompt())) {
    if (spec) {
      writeErr(
        "Re-run `hack desktop` in an interactive terminal to download and install after confirmation."
      );
    }
    return 1;
  }

  const confirmed = await askConfirm(
    `Download, verify (${DESKTOP_SUMS_ASSET}), and install Hack Desktop v${spec.version}?`
  );
  if (!confirmed) {
    writeErr("Installation cancelled.");
    return 1;
  }

  try {
    const installed = await install({
      version: spec.version,
      platform,
      arch,
      onProgress: (msg) => writeErr(msg),
    });
    writeOut(
      `Installed Hack Desktop v${installed.version} at ${installed.path} (sha256: ${installed.sha256.slice(0, 12)}...)`
    );

    if (opts.menubar) {
      if (!installed.menubarPath) {
        writeErr(
          `Hack Desktop v${installed.version} does not include HackMenuBar.app.`
        );
        return 1;
      }
      const launched = openMenuBar({
        path: installed.menubarPath,
        platform,
      });
      if (!launched.ok) {
        writeErr(launched.message);
        return 1;
      }
      writeOut(`Started Hack Menu Bar (${launched.path})`);
      return 0;
    }

    const launched = openDesktop({ path: installed.path, platform });
    if (!launched.ok) {
      writeErr(launched.message);
      return 1;
    }
    writeOut(`Opened Hack Desktop (${launched.path})`);
    return 0;
  } catch (error) {
    writeErr(
      `Hack Desktop installation failed: ${error instanceof Error ? error.message : String(error)}`
    );
    return 1;
  }
}

const handleDesktop: CommandHandlerFor<DesktopSpec> = async ({
  ctx,
  args,
}): Promise<number> => {
  return await runDesktopCommand({
    cliVersion: ctx.cli.version,
    menubar: args.options.menubar,
    json: args.options.json,
  });
};

export const desktopCommand = withHandler(desktopSpec, handleDesktop);

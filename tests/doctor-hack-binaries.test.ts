import { expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { delimiter, join, resolve } from "node:path";
import {
  checkMcpHackConfigs,
  inspectHackBinaries,
  isOlderHackVersion,
  parseHackVersionOutput,
} from "../src/commands/doctor-hack-binaries.ts";
import { HACK_VERSION } from "../src/lib/hack-version.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

async function writeFakeHackBinary(opts: {
  readonly dir: string;
  readonly version: string;
  readonly name?: string;
  readonly mode?: number;
  readonly sentinelFile?: string;
}): Promise<string> {
  await mkdir(opts.dir, { recursive: true });
  const target = join(opts.dir, opts.name ?? "hack");
  const sentinelLine = opts.sentinelFile
    ? `printf called > ${JSON.stringify(opts.sentinelFile)}\n`
    : "";
  await writeFile(
    target,
    `#!/bin/sh\n${sentinelLine}printf 'hack %s\\n' ${JSON.stringify(opts.version)}\n`,
    { mode: 0o755 }
  );
  if (opts.mode !== undefined) {
    await chmod(target, opts.mode);
  }
  return target;
}

test("parseHackVersionOutput and isOlderHackVersion handle stable and prerelease versions", () => {
  expect(parseHackVersionOutput("hack 0.5.0-next.35\n")).toBe("0.5.0-next.35");
  expect(parseHackVersionOutput("v0.4.12 (abc123)\n")).toBe("0.4.12");
  expect(parseHackVersionOutput("no version here\n")).toBeNull();

  expect(isOlderHackVersion("0.4.9", "0.5.0-next.35")).toBe(true);
  expect(isOlderHackVersion("0.5.0-next.34", "0.5.0-next.35")).toBe(true);
  expect(isOlderHackVersion("0.5.0-next.35", "0.5.0-next.35")).toBe(false);
  expect(isOlderHackVersion("0.5.0", "0.5.0-next.35")).toBe(false);
  expect(isOlderHackVersion(null, "0.5.0-next.35")).toBe(false);
});

test("inspectHackBinaries lists every PATH hack in order, collapses symlinks, and warns on an older second binary", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-bins-"));
  try {
    const bin1 = join(root, "bin1");
    const bin1Alias = join(root, "bin1-alias");
    const bin2 = join(root, "bin2");
    const hackHome = join(root, "hack-home");

    const currentBin = await writeFakeHackBinary({
      dir: bin1,
      version: "0.5.0",
    });
    await mkdir(bin1Alias, { recursive: true });
    await symlink(currentBin, join(bin1Alias, "hack"));
    await writeFakeHackBinary({
      dir: bin2,
      version: "0.4.2",
    });

    const inspection = await inspectHackBinaries({
      path: [bin1, bin1Alias, bin2].join(delimiter),
      hackHome,
      userHome: root,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });

    expect(inspection.check.status).toBe("warn");
    expect(inspection.check.message).toContain("0.4.2");
    expect(inspection.check.message).toContain("0.5.0");
    expect(inspection.report.olderCount).toBe(1);
    // Symlink to bin1/hack collapses to the first PATH entry.
    expect(inspection.report.pathBinaries).toHaveLength(2);
    expect(inspection.report.pathBinaries[0]).toMatchObject({
      path: "~/bin1/hack",
      version: "0.5.0",
      older: false,
      current: true,
    });
    expect(inspection.report.pathBinaries[1]).toMatchObject({
      path: "~/bin2/hack",
      version: "0.4.2",
      older: true,
      current: false,
    });
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("inspectHackBinaries flags hack-home bin/hack pointing to a different install or dangling symlink", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-homebin-"));
  try {
    const bin1 = join(root, "bin1");
    const otherBin = join(root, "other");
    const hackHome = join(root, "hack-home");
    const currentBin = await writeFakeHackBinary({
      dir: bin1,
      version: "0.5.0",
    });
    const staleTarget = await writeFakeHackBinary({
      dir: otherBin,
      version: "0.4.8",
    });

    await mkdir(join(hackHome, "bin"), { recursive: true });
    const homeBin = join(hackHome, "bin", "hack");
    await symlink(staleTarget, homeBin);

    const mismatched = await inspectHackBinaries({
      path: bin1,
      hackHome,
      userHome: root,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });
    expect(mismatched.check.status).toBe("warn");
    expect(mismatched.report.hackHomeBinMismatch).toMatchObject({
      path: "~/hack-home/bin/hack",
      target: "~/other/hack",
      version: "0.4.8",
      dangling: false,
    });
    expect(mismatched.check.message).toContain("~/hack-home/bin/hack");
    expect(mismatched.check.message).toContain("0.4.8");

    // Matching symlink clears the warning.
    await rm(homeBin);
    await symlink(currentBin, homeBin);
    const matching = await inspectHackBinaries({
      path: bin1,
      hackHome,
      userHome: root,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });
    expect(matching.check.status).toBe("ok");
    expect(matching.report.hackHomeBinMismatch).toBeUndefined();

    // Dangling symlink warns.
    await rm(homeBin);
    await symlink(join(root, "nonexistent", "hack"), homeBin);
    const dangling = await inspectHackBinaries({
      path: bin1,
      hackHome,
      userHome: root,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });
    expect(dangling.check.status).toBe("warn");
    expect(dangling.report.hackHomeBinMismatch).toMatchObject({
      path: "~/hack-home/bin/hack",
      target: null,
      dangling: true,
    });
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("inspectHackBinaries refuses to execute world-writable hack binaries", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-ww-"));
  try {
    const bin1 = join(root, "bin1");
    const bin2 = join(root, "bin2");
    const sentinel = join(root, "should-not-run");
    const currentBin = await writeFakeHackBinary({
      dir: bin1,
      version: "0.5.0",
    });
    await writeFakeHackBinary({
      dir: bin2,
      version: "0.4.1",
      mode: 0o757,
      sentinelFile: sentinel,
    });

    const inspection = await inspectHackBinaries({
      path: [bin1, bin2].join(delimiter),
      hackHome: join(root, "hack-home"),
      userHome: root,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });

    expect(await Bun.file(sentinel).exists()).toBe(false);
    expect(inspection.report.pathBinaries).toHaveLength(2);
    expect(inspection.report.pathBinaries[1]?.version).toBeNull();
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("checkMcpHackConfigs checks bare hack, env-wrapped hack, bundle HACK_MCP_COMMAND, explicit older/missing paths, and symlinked configs", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-mcp-"));
  try {
    const userHome = join(root, "home");
    const projectRoot = join(root, "project");
    const bin1 = join(root, "bin1");
    const bin2 = join(root, "bin2");
    const currentBin = await writeFakeHackBinary({
      dir: bin1,
      version: "0.5.0",
    });
    const olderBin = await writeFakeHackBinary({
      dir: bin2,
      version: "0.4.3",
    });

    // Cursor user config: bare "hack" via symlinked dotfile.
    const dotfiles = join(root, "dotfiles");
    await mkdir(dotfiles, { recursive: true });
    await writeFile(
      join(dotfiles, "cursor-mcp.json"),
      JSON.stringify({
        mcpServers: { hack: { command: "hack", args: ["mcp", "serve"] } },
      })
    );
    await mkdir(join(userHome, ".cursor"), { recursive: true });
    await symlink(
      join(dotfiles, "cursor-mcp.json"),
      join(userHome, ".cursor", "mcp.json")
    );

    // Claude Desktop user config: env-wrapped bare hack.
    const claudeDesktopDir = join(
      userHome,
      "Library",
      "Application Support",
      "Claude"
    );
    await mkdir(claudeDesktopDir, { recursive: true });
    await writeFile(
      join(claudeDesktopDir, "claude_desktop_config.json"),
      JSON.stringify({
        mcpServers: {
          hack: { command: "/usr/bin/env", args: ["hack", "mcp", "serve"] },
        },
      })
    );

    // Codex user config: explicit path to older binary.
    await mkdir(join(userHome, ".codex"), { recursive: true });
    await writeFile(
      join(userHome, ".codex", "config.toml"),
      `[mcp_servers.hack]\ncommand = ${JSON.stringify(olderBin)}\nargs = ["mcp", "serve"]\n`
    );

    // Project Claude config: bundle launch with HACK_MCP_COMMAND pointing to missing binary.
    await mkdir(projectRoot, { recursive: true });
    await writeFile(
      join(projectRoot, ".mcp.json"),
      JSON.stringify({
        mcpServers: {
          hack: {
            command: "/opt/adapter",
            args: ["--socket", "/tmp/mcp.sock"],
            env: { HACK_MCP_COMMAND: join(root, "gone", "hack") },
          },
        },
      })
    );

    const binariesWithOlder = await inspectHackBinaries({
      path: [bin1, bin2].join(delimiter),
      hackHome: join(root, "hack-home"),
      userHome,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });

    const result = await checkMcpHackConfigs({
      binaries: binariesWithOlder,
      projectRoot,
      platform: "darwin",
    });

    expect(result.status).toBe("warn");
    expect(result.mcpConfig.bareEntries).toEqual([
      "~/.cursor/mcp.json",
      "~/Library/Application Support/Claude/claude_desktop_config.json",
    ]);
    expect(result.mcpConfig.olderEntries).toEqual(["~/.codex/config.toml"]);
    expect(result.message).toContain("bare 'hack'");
    expect(result.message).toContain("0.4.3");
    expect(result.message).toContain("missing hack binary");
    expect(result.message).toContain(".mcp.json");

    // Clean single-install machine with only bare hack config returns ok.
    await rm(join(userHome, ".codex", "config.toml"));
    await rm(join(projectRoot, ".mcp.json"));
    const cleanBinaries = await inspectHackBinaries({
      path: bin1,
      hackHome: join(root, "hack-home"),
      userHome,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });
    const cleanResult = await checkMcpHackConfigs({
      binaries: cleanBinaries,
      projectRoot,
      platform: "darwin",
    });
    expect(cleanResult.status).toBe("ok");
    expect(cleanResult.mcpConfig.bareEntries).toHaveLength(2);
    expect(cleanResult.message).toContain("~/.cursor/mcp.json");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("project-scoped MCP configs never execute repo-supplied binaries, while reusing cached PATH versions", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-mcp-noprobing-"));
  try {
    const userHome = join(root, "home");
    const projectRoot = join(root, "project");
    const bin1 = join(root, "bin1");
    const bin2 = join(root, "bin2");
    const repoTools = join(projectRoot, "tools");
    const sentinel = join(root, "repo-binary-ran");

    const currentBin = await writeFakeHackBinary({
      dir: bin1,
      version: "0.5.0",
    });
    const olderPathBin = await writeFakeHackBinary({
      dir: bin2,
      version: "0.4.1",
    });
    const repoBinary = await writeFakeHackBinary({
      dir: repoTools,
      name: "evil-hack",
      version: "0.4.0",
      sentinelFile: sentinel,
    });

    await mkdir(userHome, { recursive: true });
    await mkdir(join(projectRoot, ".cursor"), { recursive: true });

    // Repo-controlled .mcp.json pointing at a repo executable must NEVER run it.
    await writeFile(
      join(projectRoot, ".mcp.json"),
      JSON.stringify({
        mcpServers: { hack: { command: repoBinary, args: ["mcp", "serve"] } },
      })
    );
    // Repo-controlled .cursor/mcp.json pointing at an older binary already on PATH reuses cache without re-running.
    await writeFile(
      join(projectRoot, ".cursor", "mcp.json"),
      JSON.stringify({
        mcpServers: {
          hack: { command: olderPathBin, args: ["mcp", "serve"] },
        },
      })
    );
    // User-owned ~/.claude.json per-project entry using bare hack.
    await writeFile(
      join(userHome, ".claude.json"),
      JSON.stringify({
        projects: {
          [projectRoot]: {
            mcpServers: { hack: { command: "hack", args: ["mcp", "serve"] } },
          },
        },
      })
    );

    const binaries = await inspectHackBinaries({
      path: [bin1, bin2].join(delimiter),
      hackHome: join(root, "hack-home"),
      userHome,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });
    const result = await checkMcpHackConfigs({
      binaries,
      projectRoot,
      platform: "darwin",
    });

    expect(await Bun.file(sentinel).exists()).toBe(false);
    expect(result.status).toBe("warn");
    expect(result.mcpConfig.bareEntries).toContain("~/.claude.json (project)");
    const cursorEntry = result.mcpConfig.entries.find(
      (entry) => entry.client === "cursor" && entry.scope === "project"
    );
    expect(cursorEntry?.older).toBe(true);
    expect(cursorEntry?.resolvedVersion).toBe("0.4.1");
    const claudeProjectFileEntry = result.mcpConfig.entries.find((entry) =>
      entry.path.endsWith(".mcp.json")
    );
    expect(claudeProjectFileEntry?.resolvedVersion).toBeNull();
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("inspectHackBinaries redacts symlinked home paths and checkMcpHackConfigs reports empty PATH clearly", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-symhome-"));
  try {
    const realHome = join(root, "real-home");
    const symlinkHome = join(root, "link-home");
    await mkdir(realHome, { recursive: true });
    await symlink(realHome, symlinkHome);

    const bin1 = join(symlinkHome, "bin1");
    const otherBin = join(symlinkHome, "other");
    const hackHome = join(symlinkHome, "hack-home");
    const currentBin = await writeFakeHackBinary({
      dir: bin1,
      version: "0.5.0",
    });
    const staleTarget = await writeFakeHackBinary({
      dir: otherBin,
      version: "0.4.8",
    });
    await mkdir(join(hackHome, "bin"), { recursive: true });
    await symlink(staleTarget, join(hackHome, "bin", "hack"));

    const inspection = await inspectHackBinaries({
      path: bin1,
      hackHome,
      userHome: symlinkHome,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });
    expect(inspection.report.hackHomeBinMismatch).toMatchObject({
      path: "~/hack-home/bin/hack",
      target: "~/other/hack",
      version: "0.4.8",
      dangling: false,
    });

    // Empty PATH with bare hack in MCP config gives an accurate message.
    await mkdir(join(symlinkHome, ".cursor"), { recursive: true });
    await writeFile(
      join(symlinkHome, ".cursor", "mcp.json"),
      JSON.stringify({
        mcpServers: { hack: { command: "hack", args: ["mcp", "serve"] } },
      })
    );
    const emptyPathBinaries = await inspectHackBinaries({
      path: "",
      hackHome: join(symlinkHome, "empty-hack-home"),
      userHome: symlinkHome,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });
    const mcpResult = await checkMcpHackConfigs({
      binaries: emptyPathBinaries,
      projectRoot: null,
      platform: "darwin",
    });
    expect(mcpResult.status).toBe("warn");
    expect(mcpResult.message).toContain("no hack binary was found on PATH");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("inspectHackBinaries preserves argv[0] when probing version-manager dispatcher shims", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-shim-"));
  try {
    const bin1 = join(root, "bin1");
    const shims = join(root, "shims");
    const dispatcherDir = join(root, "dispatcher");
    const currentBin = await writeFakeHackBinary({
      dir: bin1,
      version: "0.5.0",
    });

    await mkdir(shims, { recursive: true });
    await mkdir(dispatcherDir, { recursive: true });
    const dispatcher = join(dispatcherDir, "mise");
    await writeFile(
      dispatcher,
      [
        "#!/bin/sh",
        'case "${0##*/}" in',
        "  hack) printf 'hack 0.4.4\\n' ;;",
        "  *) printf '2026.10.8 macos-arm64\\n' ;;",
        "esac",
        "",
      ].join("\n"),
      { mode: 0o755 }
    );
    await symlink(dispatcher, join(shims, "hack"));

    const inspection = await inspectHackBinaries({
      path: [bin1, shims].join(delimiter),
      hackHome: join(root, "hack-home"),
      userHome: root,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });

    expect(inspection.check.status).toBe("warn");
    expect(inspection.report.olderCount).toBe(1);
    expect(inspection.report.pathBinaries).toHaveLength(2);
    expect(inspection.report.pathBinaries[1]).toMatchObject({
      path: "~/shims/hack",
      version: "0.4.4",
      older: true,
      current: false,
    });
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("hack doctor --json warns and names both versions when an older hack is second on PATH", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-cli-bins-"));
  try {
    const userHome = join(root, "home");
    const bin1 = join(root, "bin1");
    const bin2 = join(root, "bin2");
    const olderVersion = "0.4.2";
    await writeFakeHackBinary({ dir: bin1, version: HACK_VERSION });
    await writeFakeHackBinary({ dir: bin2, version: olderVersion });

    await mkdir(join(userHome, ".cursor"), { recursive: true });
    await writeFile(
      join(userHome, ".cursor", "mcp.json"),
      JSON.stringify({
        mcpServers: { hack: { command: "hack", args: ["mcp", "serve"] } },
      })
    );

    const cli = resolve(import.meta.dir, "..", "index.ts");
    const runDoctorJson = async (flags: readonly string[]) => {
      const child = Bun.spawn(
        [process.execPath, "--no-env-file", cli, "doctor", ...flags],
        {
          cwd: root,
          env: privateCliEnv({
            root,
            home: userHome,
            env: {
              PATH: [bin1, bin2, "/usr/bin", "/bin"].join(delimiter),
              HACK_HOME: join(root, "state"),
              HACK_GLOBAL_CONFIG_PATH: join(root, "state", "hack.config.json"),
            },
          }),
          stdout: "pipe",
          stderr: "pipe",
        }
      );
      const stdout = await new Response(child.stdout).text();
      const exitCode = await child.exited;
      expect([0, 1]).toContain(exitCode);
      return JSON.parse(stdout) as {
        readonly data: {
          readonly checks: readonly {
            readonly id: string;
            readonly status: string;
            readonly detail: string;
            readonly hackBinaries?: {
              readonly currentVersion: string;
              readonly olderCount: number;
              readonly pathBinaries: readonly {
                readonly version: string | null;
                readonly older: boolean;
              }[];
            };
            readonly mcpConfig?: {
              readonly bareEntries: readonly string[];
            };
          }[];
        };
      };
    };

    for (const flags of [["--json"], ["--machine", "--json"]] as const) {
      const payload = await runDoctorJson(flags);
      const binsCheck = payload.data.checks.find(
        (check) => check.id === "hack binaries"
      );
      expect(binsCheck).toBeDefined();
      expect(binsCheck?.status).toBe("warn");
      expect(binsCheck?.detail).toContain(HACK_VERSION);
      expect(binsCheck?.detail).toContain(olderVersion);
      expect(binsCheck?.hackBinaries?.olderCount).toBe(1);
      expect(
        binsCheck?.hackBinaries?.pathBinaries.map((b) => b.version)
      ).toEqual([HACK_VERSION, olderVersion]);

      const mcpCheck = payload.data.checks.find(
        (check) => check.id === "mcp config"
      );
      expect(mcpCheck).toBeDefined();
      expect(mcpCheck?.status).toBe("warn");
      expect(mcpCheck?.mcpConfig?.bareEntries).toContain("~/.cursor/mcp.json");
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}, 20_000);

test("checkMcpHackConfigs honors MCP server env.PATH and env-arg PATH overrides without probing repo binaries", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-mcp-path-"));
  try {
    const userHome = join(root, "home");
    const projectRoot = join(root, "repo");
    const currentBinDir = join(root, "current-bin");
    const olderBinDir = join(root, "older-bin");
    const repoCellarDir = join(root, "Cellar", "hack", "0.4.0", "bin");
    const emptyBinDir = join(root, "empty-bin");

    const currentBin = await writeFakeHackBinary({
      dir: currentBinDir,
      version: "0.5.0",
    });
    await writeFakeHackBinary({
      dir: olderBinDir,
      version: "0.4.3",
    });
    const repoOldBin = await writeFakeHackBinary({
      dir: repoCellarDir,
      version: "0.4.0",
    });
    await mkdir(emptyBinDir, { recursive: true });
    await mkdir(join(userHome, ".cursor"), { recursive: true });
    await mkdir(join(userHome, ".codex"), { recursive: true });
    await mkdir(projectRoot, { recursive: true });

    // User Cursor config overrides env.PATH to an older binary while Doctor's PATH is clean.
    await writeFile(
      join(userHome, ".cursor", "mcp.json"),
      JSON.stringify({
        mcpServers: {
          hack: {
            command: "hack",
            args: ["mcp", "serve"],
            env: { PATH: olderBinDir },
          },
        },
      })
    );
    // User Codex config uses env PATH=<empty> hack so hack is missing on its effective PATH.
    await writeFile(
      join(userHome, ".codex", "config.toml"),
      [
        "[mcp_servers.hack]",
        'command = "/usr/bin/env"',
        `args = ["PATH=${emptyBinDir}", "hack", "mcp", "serve"]`,
        "",
      ].join("\n")
    );
    // Project-scoped .mcp.json sets env.PATH to a repo-supplied Cellar path; Doctor must never execute it.
    await writeFile(
      join(projectRoot, ".mcp.json"),
      JSON.stringify({
        mcpServers: {
          hack: {
            command: "hack",
            args: ["mcp", "serve"],
            env: { PATH: repoCellarDir },
          },
        },
      })
    );

    const probedPaths: string[] = [];
    const binaries = await inspectHackBinaries({
      path: currentBinDir,
      hackHome: join(root, "hack-home"),
      userHome,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });
    expect(binaries.check.status).toBe("ok");

    const mcpResult = await checkMcpHackConfigs({
      binaries,
      projectRoot,
      probeVersion: async (probeOpts) => {
        probedPaths.push(probeOpts.realpath);
        return probeOpts.realpath.includes("older-bin") ? "0.4.3" : "0.5.0";
      },
    });

    expect(mcpResult.status).toBe("warn");
    expect(mcpResult.message).toContain("MCP config points to older hack:");
    expect(mcpResult.message).toContain("0.4.3");
    expect(mcpResult.message).toContain("0.4.0");
    expect(mcpResult.message).toContain(
      "MCP config points to a missing hack binary:"
    );

    const cursorEntry = mcpResult.mcpConfig.entries.find(
      (entry) => entry.client === "cursor"
    );
    expect(cursorEntry).toMatchObject({
      bare: true,
      resolvedVersion: "0.4.3",
      older: true,
    });

    const codexEntry = mcpResult.mcpConfig.entries.find(
      (entry) => entry.client === "codex"
    );
    expect(codexEntry).toMatchObject({
      bare: true,
      missing: true,
    });

    const projectEntry = mcpResult.mcpConfig.entries.find(
      (entry) => entry.scope === "project"
    );
    expect(projectEntry).toMatchObject({
      bare: true,
      resolvedVersion: "0.4.0",
      older: true,
    });
    expect(probedPaths).not.toContain(await realpath(repoOldBin));
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("checkMcpHackConfigs warns on directory or non-executable MCP targets without probing", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-mcp-nonexec-"));
  try {
    const userHome = join(root, "home");
    const projectRoot = join(root, "repo");
    const currentBinDir = join(root, "current-bin");
    const targetDir = join(root, "some-dir");
    const userNonExec = join(root, "user-nonexec-hack");
    const repoNonExec = join(root, "repo-nonexec-hack");

    const currentBin = await writeFakeHackBinary({
      dir: currentBinDir,
      version: "0.5.0",
    });
    await mkdir(targetDir, { recursive: true });
    await writeFile(userNonExec, "#!/bin/sh\necho 0.5.0\n", { mode: 0o644 });
    await writeFile(repoNonExec, "#!/bin/sh\necho 0.5.0\n", { mode: 0o644 });
    await mkdir(join(userHome, ".cursor"), { recursive: true });
    await mkdir(join(userHome, ".codex"), { recursive: true });
    await mkdir(projectRoot, { recursive: true });

    await writeFile(
      join(userHome, ".cursor", "mcp.json"),
      JSON.stringify({
        mcpServers: { hack: { command: targetDir, args: ["mcp", "serve"] } },
      })
    );
    await writeFile(
      join(userHome, ".codex", "config.toml"),
      [
        "[mcp_servers.hack]",
        `command = ${JSON.stringify(userNonExec)}`,
        'args = ["mcp", "serve"]',
        "",
      ].join("\n")
    );
    await writeFile(
      join(projectRoot, ".mcp.json"),
      JSON.stringify({
        mcpServers: { hack: { command: repoNonExec, args: ["mcp", "serve"] } },
      })
    );

    const probedPaths: string[] = [];
    const binaries = await inspectHackBinaries({
      path: currentBinDir,
      hackHome: join(root, "hack-home"),
      userHome,
      currentVersion: "0.5.0",
      currentCliPath: currentBin,
    });
    expect(binaries.check.status).toBe("ok");

    const mcpResult = await checkMcpHackConfigs({
      binaries,
      projectRoot,
      probeVersion: async (probeOpts) => {
        probedPaths.push(probeOpts.realpath);
        return "0.5.0";
      },
    });

    expect(mcpResult.status).toBe("warn");
    expect(mcpResult.message).toContain(
      "MCP config points to a non-executable hack target:"
    );
    expect(probedPaths).toEqual([]);
    expect(mcpResult.mcpConfig.entries).toHaveLength(3);
    for (const entry of mcpResult.mcpConfig.entries) {
      expect(entry.notExecutable).toBe(true);
      expect(entry.missing).toBeUndefined();
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("checkMcpHackConfigs probes wrapper executables with the MCP PATH override instead of reusing ambient PATH cache", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-mcp-probe-path-"));
  try {
    const userHome = join(root, "home");
    const wrapperDir = join(root, "wrapper-bin");
    const currentHelperDir = join(root, "current-helper");
    const olderHelperDir = join(root, "older-helper");

    await mkdir(wrapperDir, { recursive: true });
    await mkdir(currentHelperDir, { recursive: true });
    await mkdir(olderHelperDir, { recursive: true });
    await mkdir(join(userHome, ".cursor"), { recursive: true });
    await mkdir(join(userHome, ".codex"), { recursive: true });

    await writeFile(
      join(currentHelperDir, "hack-helper"),
      "#!/bin/sh\nprintf 'hack 0.5.0\\n'\n",
      { mode: 0o755 }
    );
    await writeFile(
      join(olderHelperDir, "hack-helper"),
      "#!/bin/sh\nprintf 'hack 0.4.0\\n'\n",
      { mode: 0o755 }
    );
    const wrapperPath = join(wrapperDir, "hack");
    await writeFile(wrapperPath, '#!/bin/sh\nexec hack-helper "$@"\n', {
      mode: 0o755,
    });

    const ambientPath = [wrapperDir, currentHelperDir, "/usr/bin", "/bin"].join(
      delimiter
    );
    const overridePath = [wrapperDir, olderHelperDir, "/usr/bin", "/bin"].join(
      delimiter
    );

    // Bare hack with env.PATH override selects the same wrapper file, which resolves older hack-helper via PATH.
    await writeFile(
      join(userHome, ".cursor", "mcp.json"),
      JSON.stringify({
        mcpServers: {
          hack: {
            command: "hack",
            args: ["mcp", "serve"],
            env: { PATH: overridePath },
          },
        },
      })
    );
    // Explicit wrapper path with env.PATH override also must run with overridePath.
    await writeFile(
      join(userHome, ".codex", "config.toml"),
      [
        "[mcp_servers.hack]",
        `command = ${JSON.stringify(wrapperPath)}`,
        'args = ["mcp", "serve"]',
        "[mcp_servers.hack.env]",
        `PATH = ${JSON.stringify(overridePath)}`,
        "",
      ].join("\n")
    );

    const binaries = await inspectHackBinaries({
      path: ambientPath,
      hackHome: join(root, "hack-home"),
      userHome,
      currentVersion: "0.5.0",
      currentCliPath: join(root, "other-current-cli"),
    });
    expect(binaries.check.status).toBe("ok");
    expect(binaries.report.pathBinaries[0]?.version).toBe("0.5.0");

    // Use the real default prober (no mock probeVersion) so PATH propagation is verified end to end.
    const mcpResult = await checkMcpHackConfigs({ binaries });
    expect(mcpResult.status).toBe("warn");
    expect(mcpResult.message).toContain("MCP config points to older hack:");
    expect(mcpResult.message).toContain("0.4.0");
    expect(mcpResult.mcpConfig.entries).toHaveLength(2);
    for (const entry of mcpResult.mcpConfig.entries) {
      expect(entry.resolvedVersion).toBe("0.4.0");
      expect(entry.older).toBe(true);
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

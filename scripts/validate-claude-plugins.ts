import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const REPO_ROOT = resolve(import.meta.dir, "..");
const CLAUDE_CODE_PACKAGE = "@anthropic-ai/claude-code@2.1.336";

const TARGETS = [".", "plugins/hack", "plugins/hack-mcp"] as const;

async function main(): Promise<void> {
  const isolatedHome = await mkdtemp(join(tmpdir(), "hack-claude-validate-"));
  const claudeConfigDir = join(isolatedHome, "claude-config");
  const env = {
    ...process.env,
    HOME: isolatedHome,
    CLAUDE_CONFIG_DIR: claudeConfigDir,
    DISABLE_AUTOUPDATER: "1",
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC: "1",
  };

  try {
    for (const target of TARGETS) {
      const targetPath = resolve(REPO_ROOT, target);
      console.log(`\n=== claude plugin validate --strict ${target} ===`);
      const proc = Bun.spawn(
        [
          "bunx",
          CLAUDE_CODE_PACKAGE,
          "plugin",
          "validate",
          "--strict",
          targetPath,
        ],
        {
          cwd: REPO_ROOT,
          env,
          stdin: "ignore",
          stdout: "inherit",
          stderr: "inherit",
        }
      );
      const exitCode = await proc.exited;
      if (exitCode !== 0 || proc.signalCode !== null) {
        process.exitCode = exitCode !== 0 ? exitCode : 1;
        return;
      }
    }
  } finally {
    await rm(isolatedHome, { recursive: true, force: true });
  }
}

await main();

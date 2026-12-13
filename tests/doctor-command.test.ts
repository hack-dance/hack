import { expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { HACK_AGENT_INTEGRATION_CONTENT_REVISION } from "../src/agents/integration-revision.ts";
import {
  assertDoctorOptionCompatibility,
  buildDoctorRemediationPlanLines,
  buildDoctorSummaryLines,
  buildDoctorSummaryStatusItems,
  inspectDoctorAgentIntegrations,
} from "../src/commands/doctor.ts";
import {
  buildDoctorRecoveryGuidance,
  buildRecoveryNextSteps,
  buildRecoveryWorkflowLines,
} from "../src/commands/recovery-guidance.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

async function createDoctorTestProject(opts: {
  readonly modern?: boolean;
  readonly legacy?: boolean;
}): Promise<string> {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-"));
  const hackDir = join(root, ".hack");
  await mkdir(hackDir, { recursive: true });
  await writeFile(
    join(hackDir, "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:3.19\n"
  );
  if (opts.legacy) {
    await writeFile(
      join(hackDir, "hack.env.json"),
      '{"version":1,"vars":[]}\n'
    );
  }
  if (opts.modern) {
    await writeFile(
      join(hackDir, "hack.env.default.yaml"),
      "version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global: {}\n"
    );
  }
  return root;
}

// HACK-2923: a native-format project alone is a supported project (see
// doctor-native-format.test.ts); a native file next to Compose inputs is a
// conflict, which doctor still refuses before touching the global runtime.
test("doctor refuses conflicting native input before probing or repairing global runtime", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-native-"));
  try {
    const project = join(root, "project");
    const tools = join(root, "tools");
    await mkdir(join(project, ".hack"), { recursive: true });
    await mkdir(tools);
    const cache = join(root, "cache");
    await mkdir(cache);
    await writeFile(
      join(project, ".hack", "hack.project.json"),
      "{invalid-native"
    );
    await writeFile(
      join(project, ".hack", "docker-compose.yml"),
      "services: {}\n"
    );
    const sentinel = join(root, "runtime-called");
    await writeFile(
      join(tools, "docker"),
      '#!/bin/sh\nprintf called > "$RUNTIME_SENTINEL"\nexit 99\n',
      { mode: 0o700 }
    );
    const cli = resolve(import.meta.dir, "..", "index.ts");
    for (const flags of [[], ["--fix"], ["--migrate-env-config"], ["--json"]]) {
      const child = Bun.spawn(
        [process.execPath, cli, "doctor", "--path", project, ...flags],
        {
          cwd: project,
          env: privateCliEnv({
            root,
            home: root,
            env: {
              HACK_HOME: join(root, "state"),
              HACK_GLOBAL_CONFIG_PATH: join(root, "state", "hack.config.json"),
              HACK_NO_INTERACTIVE: "1",
              HACK_LOGGER: "console",
              XDG_CACHE_HOME: cache,
              PATH: `${tools}:/usr/bin:/bin`,
              RUNTIME_SENTINEL: sentinel,
            },
          }),
          stdout: "pipe",
          stderr: "pipe",
        }
      );
      const [exit, stdout, stderr] = await Promise.all([
        child.exited,
        new Response(child.stdout).text(),
        new Response(child.stderr).text(),
      ]);
      expect(exit).not.toBe(0);
      expect(stdout + stderr).toContain("E_NATIVE_PROJECT_CONFLICT");
      if (flags.includes("--json")) {
        expect(JSON.parse(stdout)).toMatchObject({
          ok: false,
          error: { code: "E_NATIVE_PROJECT_CONFLICT" },
        });
      }
      expect(await Bun.file(sentinel).exists()).toBe(false);
      // `docker-client` is the test's isolated Docker client config.
      expect((await readdir(root)).sort()).toEqual([
        "cache",
        "docker-client",
        "project",
        "tools",
      ]);
      expect((await readdir(join(project, ".hack"))).sort()).toEqual([
        "docker-compose.yml",
        "hack.project.json",
      ]);
    }
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("doctor guidance distinguishes restartable proxy drift from deeper repair", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "proxy ports",
        status: "warn",
        message: "Caddy not reachable (run: hack global up)",
      },
      {
        name: "caddy hosts",
        status: "warn",
        message: "No internal extra_hosts mapping found (run: hack restart)",
      },
      {
        name: "coredns forwarding",
        status: "warn",
        message: "SERVFAIL (run: hack doctor --fix)",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual([
    "hack global up",
    "hack restart",
  ]);
  expect(guidance.configurationRepair).toEqual(["hack doctor --fix"]);
  expect(guidance.verify).toEqual(["hack doctor"]);
  expect(guidance.capture).toEqual(["hack crash-capture --path <repo>"]);
});

test("doctor rejects mutating repair flags combined with json", () => {
  expect(() =>
    assertDoctorOptionCompatibility({
      json: true,
      fix: true,
      migrateEnvConfig: false,
    })
  ).toThrow("--json cannot be combined with --fix");
  expect(() =>
    assertDoctorOptionCompatibility({
      json: true,
      fix: false,
      migrateEnvConfig: false,
    })
  ).not.toThrow();
});

test("doctor accepts tracked env changes only with the env migration (HACK-1904)", () => {
  expect(() =>
    assertDoctorOptionCompatibility({
      json: false,
      fix: true,
      migrateEnvConfig: false,
      acceptTrackedEnvChanges: true,
    })
  ).toThrow(
    "--accept-tracked-env-changes applies only to --migrate-env-config"
  );
  expect(() =>
    assertDoctorOptionCompatibility({
      json: false,
      fix: false,
      migrateEnvConfig: true,
      acceptTrackedEnvChanges: true,
    })
  ).not.toThrow();
});

for (const form of ["dangling link", "malformed"] as const) {
  test(`doctor remediation plan says a ${form} contract refuses, and doesn't offer the migration`, async () => {
    const root = await createDoctorTestProject({ legacy: true });
    try {
      const contract = resolve(root, ".hack", "hack.env.json");
      await rm(contract);
      if (form === "dangling link") {
        await symlink(resolve(root, "contract-that-is-gone"), contract);
      } else {
        await writeFile(contract, "{not json\n");
      }

      const lines = await buildDoctorRemediationPlanLines({
        startDir: root,
        migrateEnvConfig: true,
      });

      expect(lines.at(-1)).toBe(
        "3. Refuse env migration (E_CONFIG_INVALID) because .hack/hack.env.json can't be read or parsed."
      );
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
}

test("doctor remediation plan mentions env migration when requested for a legacy project", async () => {
  const root = await createDoctorTestProject({ legacy: true });
  try {
    const lines = await buildDoctorRemediationPlanLines({
      startDir: root,
      migrateEnvConfig: true,
    });

    expect(lines).toEqual([
      "1. Review and repair global Docker networks, CoreDNS, CA, host TLS env, and daemon drift where needed.",
      "2. Reconcile lifecycle sessions and remove only ownership-proven sessions whose Compose instance is absent.",
      "3. Prompt to migrate legacy env config (.hack/hack.env.json) to hack.env.*.yaml.",
    ]);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("doctor remediation plan skips env migration when modern env files already exist", async () => {
  const root = await createDoctorTestProject({ modern: true });
  try {
    const lines = await buildDoctorRemediationPlanLines({
      startDir: root,
      migrateEnvConfig: true,
    });

    expect(lines).toEqual([
      "1. Review and repair global Docker networks, CoreDNS, CA, host TLS env, and daemon drift where needed.",
      "2. Reconcile lifecycle sessions and remove only ownership-proven sessions whose Compose instance is absent.",
      "3. Skip env migration because this project already uses hack.env.*.yaml.",
    ]);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("doctor plans migration when existing layers leave a legacy key undelivered", async () => {
  const root = await createDoctorTestProject({ modern: true });
  try {
    await writeFile(join(root, ".hack", ".env"), "EXTRA=synthetic\n");
    const lines = await buildDoctorRemediationPlanLines({
      startDir: root,
      migrateEnvConfig: true,
    });
    expect(lines.join("\n")).toContain("Prompt to migrate legacy env values");
    expect(lines.join("\n")).not.toContain("already uses");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("doctor guidance keeps CoreDNS restartable outages out of doctor --fix", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "coredns forwarding",
        status: "warn",
        message: "CoreDNS not running (run: hack global up)",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual(["hack global up"]);
  expect(guidance.configurationRepair).toEqual([]);
});

test("doctor guidance keeps dnsmasq restarts out of doctor --fix", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "dnsmasq:53",
        status: "warn",
        message:
          "No DNS response from 127.0.0.1:53 (run: sudo brew services restart dnsmasq)",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual([
    "sudo brew services restart dnsmasq",
  ]);
  expect(guidance.configurationRepair).toEqual([]);
});

test("doctor guidance includes daemon recovery for stale local api state", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "daemon",
        status: "warn",
        message: "hackd not running (stale pid/socket; run: hack daemon clear)",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual([
    "hack daemon clear",
    "hack daemon start",
  ]);
  expect(guidance.configurationRepair).toEqual([]);
});

test("doctor guidance keeps global integration recovery read-only", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "agent integrations",
        status: "warn",
        message:
          "Global agent integration review needed (inspect: hack setup sync --global --check; repair only affected, authorized targets; missing optional integrations need not be installed)",
      },
    ],
  });

  expect(guidance.configurationRepair).toEqual([]);
  expect(guidance.followUp).toEqual([]);
});

test("doctor audits global agent guidance without a project", async () => {
  const home = await mkdtemp(join(tmpdir(), "hack-doctor-global-agents-"));
  const marker = `Content revision: \`${HACK_AGENT_INTEGRATION_CONTENT_REVISION}\``;
  const paths = [
    join(home, ".cursor", "rules", "hack.mdc"),
    join(home, ".codex", "skills", "hack-cli", "SKILL.md"),
    join(home, ".ai", "skills", "hack-cli", "SKILL.md"),
  ];
  try {
    for (const path of paths) {
      await mkdir(join(path, ".."), { recursive: true });
      await writeFile(path, `${marker}\n`);
    }

    await expect(
      inspectDoctorAgentIntegrations({ projectRoot: null, homeDir: home })
    ).resolves.toEqual({ status: "current" });

    const legacySkillDir = join(home, ".codex", "skills", "hack-tickets");
    const legacySkill = join(legacySkillDir, "SKILL.md");
    await mkdir(legacySkillDir, { recursive: true });
    await writeFile(legacySkill, "---\nname: hack-tickets\n---\n");
    await expect(
      inspectDoctorAgentIntegrations({ projectRoot: null, homeDir: home })
    ).resolves.toEqual({ status: "stale" });
    await rm(legacySkillDir, { recursive: true, force: true });

    await writeFile(paths[0] ?? "", "stale\n");
    await expect(
      inspectDoctorAgentIntegrations({ projectRoot: null, homeDir: home })
    ).resolves.toEqual({ status: "stale" });
  } finally {
    await rm(home, { recursive: true, force: true });
  }
});

test("doctor treats absent optional agent integrations as current", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-absent-agents-"));
  const home = join(root, "home");
  const project = join(root, "repo");
  const marker = `Content revision: \`${HACK_AGENT_INTEGRATION_CONTENT_REVISION}\``;
  try {
    await mkdir(home, { recursive: true });
    await mkdir(project, { recursive: true });

    // Empty project plus empty HOME.
    await expect(
      inspectDoctorAgentIntegrations({ projectRoot: project, homeDir: home })
    ).resolves.toEqual({ status: "current" });

    // Plugin-only: client plugin state and user-authored docs, but no
    // standalone Hack rules, skills or managed doc sections.
    const pluginDir = join(home, ".claude", "plugins", "hack");
    await mkdir(pluginDir, { recursive: true });
    await writeFile(join(pluginDir, "plugin.json"), "{}\n");
    await writeFile(join(project, "AGENTS.md"), "# Team notes\n");
    await writeFile(join(project, "CLAUDE.md"), "Use bun.\n");
    await expect(
      inspectDoctorAgentIntegrations({ projectRoot: project, homeDir: home })
    ).resolves.toEqual({ status: "current" });

    // A current Hack-managed section stays current.
    await writeFile(
      join(project, "AGENTS.md"),
      `# Team notes\n<!-- hack:agent-docs:start -->\n${marker}\n<!-- hack:agent-docs:end -->\n`
    );
    await expect(
      inspectDoctorAgentIntegrations({ projectRoot: project, homeDir: home })
    ).resolves.toEqual({ status: "current" });

    // One present Hack-managed section without the current revision is stale.
    await writeFile(
      join(project, "AGENTS.md"),
      "# Team notes\n<!-- hack:agent-docs:start -->\nold\n<!-- hack:agent-docs:end -->\n"
    );
    await expect(
      inspectDoctorAgentIntegrations({ projectRoot: project, homeDir: home })
    ).resolves.toEqual({ status: "stale" });
    await writeFile(join(project, "AGENTS.md"), "# Team notes\n");

    // One present Hack-owned file without the current revision is stale.
    const projectRules = join(project, ".cursor", "rules", "hack.mdc");
    await mkdir(join(projectRules, ".."), { recursive: true });
    await writeFile(projectRules, "stale\n");
    await expect(
      inspectDoctorAgentIntegrations({ projectRoot: project, homeDir: home })
    ).resolves.toEqual({ status: "stale" });
    await writeFile(projectRules, `${marker}\n`);
    await expect(
      inspectDoctorAgentIntegrations({ projectRoot: project, homeDir: home })
    ).resolves.toEqual({ status: "current" });

    // A retired legacy project artifact is stale even when nothing else is.
    await writeFile(
      join(project, "CLAUDE.md"),
      "<!-- hack:tickets:start -->\nRetired\n<!-- hack:tickets:end -->\n"
    );
    await expect(
      inspectDoctorAgentIntegrations({ projectRoot: project, homeDir: home })
    ).resolves.toEqual({ status: "stale" });
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

/** Run a doctor agent-integration check against a fixture HOME and project. */
async function withDoctorAgentFixture(
  run: (paths: {
    readonly home: string;
    readonly project: string;
    readonly inspect: () => Promise<{ readonly status: string }>;
  }) => Promise<void>
): Promise<void> {
  const root = await mkdtemp(join(tmpdir(), "hack-doctor-agent-edge-"));
  const home = join(root, "home");
  const project = join(root, "repo");
  const savedHome = process.env.HOME;
  process.env.HOME = home;
  try {
    await mkdir(home, { recursive: true });
    await mkdir(project, { recursive: true });
    await run({
      home,
      project,
      inspect: () =>
        inspectDoctorAgentIntegrations({ projectRoot: project, homeDir: home }),
    });
  } finally {
    if (savedHome === undefined) {
      // biome-ignore lint/performance/noDelete: restoring an unset env var
      delete process.env.HOME;
    } else {
      process.env.HOME = savedHome;
    }
    await rm(root, { recursive: true, force: true });
  }
}

test("the upgrade audit distinguishes previous and current legacy guidance revisions", async () => {
  await withDoctorAgentFixture(async ({ project, inspect }) => {
    const path = join(project, ".cursor", "rules", "hack.mdc");
    await mkdir(join(path, ".."), { recursive: true });
    const render = (revision: string) => `Content revision: \`${revision}\`\n`;
    // Shipped immediately before the bounded startup guidance in #1559.
    await writeFile(path, render("5c6348ecce66"));
    await expect(inspect()).resolves.toEqual({ status: "stale" });
    await writeFile(path, render(HACK_AGENT_INTEGRATION_CONTENT_REVISION));
    await expect(inspect()).resolves.toEqual({ status: "current" });
  });
});

test("doctor treats a doc with only one Hack marker as stale", async () => {
  const marker = `Content revision: \`${HACK_AGENT_INTEGRATION_CONTENT_REVISION}\``;
  await withDoctorAgentFixture(async ({ project, inspect }) => {
    const doc = join(project, "AGENTS.md");

    // Start marker only, even with the current revision text inside.
    await writeFile(
      doc,
      `# notes\n<!-- hack:agent-docs:start -->\n${marker}\nno end marker\n`
    );
    await expect(inspect()).resolves.toEqual({ status: "stale" });

    // End marker only.
    await writeFile(
      doc,
      `# notes\n${marker}\nno start marker\n<!-- hack:agent-docs:end -->\n`
    );
    await expect(inspect()).resolves.toEqual({ status: "stale" });

    // Neither marker: user-owned doc, not stale.
    await writeFile(doc, "# notes\n");
    await expect(inspect()).resolves.toEqual({ status: "current" });
  });
});

// Root can read mode-000 files, so the unreadable fixture cannot be built.
const doctorRunsAsRoot = process.getuid?.() === 0;

test.skipIf(doctorRunsAsRoot)(
  "doctor treats a present but unreadable Hack-owned file as stale",
  async () => {
    const marker = `Content revision: \`${HACK_AGENT_INTEGRATION_CONTENT_REVISION}\``;
    await withDoctorAgentFixture(async ({ project, inspect }) => {
      const rules = join(project, ".cursor", "rules", "hack.mdc");
      await mkdir(join(rules, ".."), { recursive: true });
      await writeFile(rules, `${marker}\n`);
      await expect(inspect()).resolves.toEqual({ status: "current" });

      await chmod(rules, 0o000);
      try {
        await expect(inspect()).resolves.toEqual({ status: "stale" });
      } finally {
        await chmod(rules, 0o644);
      }
      await expect(inspect()).resolves.toEqual({ status: "current" });
    });
  }
);

test.skipIf(doctorRunsAsRoot)(
  "doctor treats a present but unreadable agent doc as stale",
  async () => {
    await withDoctorAgentFixture(async ({ project, inspect }) => {
      const doc = join(project, "CLAUDE.md");
      await writeFile(doc, "# notes\n");
      await expect(inspect()).resolves.toEqual({ status: "current" });

      await chmod(doc, 0o000);
      try {
        await expect(inspect()).resolves.toEqual({ status: "stale" });
      } finally {
        await chmod(doc, 0o644);
      }
    });
  }
);

test("doctor guidance routes runtime hygiene drift to projects prune", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "runtime hygiene",
        status: "warn",
        message:
          "1 missing registry entry; 2 orphaned runtime projects (run: hack projects prune)",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual(["hack projects prune"]);
  expect(guidance.configurationRepair).toEqual([]);
  expect(guidance.followUp).toEqual([]);
});

test("doctor guidance preserves project-scoped prune commands", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "runtime hygiene",
        status: "warn",
        message:
          "1 orphaned runtime project: sample--old (run: hack projects prune --project sample)",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual([
    "hack projects prune --project sample",
  ]);
});

test("doctor guidance routes stale lifecycle state to hack down", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "lifecycle hygiene",
        status: "warn",
        message:
          "1 stale lifecycle state entry; 2 orphaned lifecycle process groups (run: hack down)",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual(["hack down"]);
  expect(guidance.configurationRepair).toEqual([]);
  expect(guidance.followUp).toEqual([]);
});

test("doctor guidance routes owned orphan lifecycle sessions to doctor fix", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "lifecycle hygiene",
        status: "warn",
        message:
          "1 owned lifecycle session without a running instance (run: hack doctor --fix)",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual([]);
  expect(guidance.configurationRepair).toEqual(["hack doctor --fix"]);
  expect(guidance.followUp).toEqual([]);
});

test("doctor guidance routes env materialization drift to hack env materialize", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "env materialization",
        status: "warn",
        message:
          "1 env input file changed since materialization (run: hack env materialize)",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual([]);
  expect(guidance.configurationRepair).toEqual(["hack env materialize"]);
  expect(guidance.followUp).toEqual([]);
});

test("doctor guidance keeps unmatched failures as follow-up instead of guessing", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "custom check",
        status: "warn",
        message: "Needs manual attention",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual([]);
  expect(guidance.configurationRepair).toEqual([]);
  expect(guidance.followUp).toEqual(["custom check: Needs manual attention"]);
});

test("doctor guidance ignores optional dependency noise and inactive gateway tokens", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "caddy (optional)",
        status: "warn",
        message: "Not found (optional)",
      },
      {
        name: "asdf (optional)",
        status: "warn",
        message: "Not found (optional)",
      },
      {
        name: "gateway tokens",
        status: "warn",
        message: "No active tokens (run: hack x gateway token-create)",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual([]);
  expect(guidance.configurationRepair).toEqual([]);
  expect(guidance.followUp).toEqual([]);
});

test("doctor guidance ignores skipped and non-project warnings", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "project",
        status: "warn",
        message: "Missing .hack/ (run 'hack init' in a repo)",
      },
      {
        name: "env mode",
        status: "warn",
        message: "Skipped (no .hack/ found)",
      },
    ],
  });

  expect(guidance.temporaryBreakage).toEqual([]);
  expect(guidance.configurationRepair).toEqual([]);
  expect(guidance.followUp).toEqual([]);
});

test("doctor summary groups detailed checks into concise sections", () => {
  const lines = buildDoctorSummaryLines({
    results: [
      { name: "bun", status: "ok", message: "/usr/local/bin/bun" },
      {
        name: "caddy (optional)",
        status: "warn",
        message: "Not found (optional)",
      },
      { name: "docker daemon", status: "ok", message: "Docker is running" },
      { name: "gateway tokens", status: "warn", message: "No active tokens" },
      { name: "dns:hack", status: "ok", message: "logs.hack -> 127.0.0.1" },
      {
        name: "runtime hygiene",
        status: "warn",
        message:
          "1 missing registry entry; 1 orphaned runtime project (run: hack projects prune)",
      },
      {
        name: "lifecycle hygiene",
        status: "warn",
        message:
          "1 stale lifecycle state entry; 2 orphaned lifecycle process groups (run: hack down)",
      },
      {
        name: "env mode",
        status: "warn",
        message:
          "Legacy env format detected (.hack/hack.env.json). Run `hack doctor --migrate-env-config` to upgrade.",
      },
      {
        name: "env materialization",
        status: "warn",
        message:
          "1 env input file changed since materialization (run: hack env materialize)",
      },
    ],
  });

  expect(lines).toEqual([
    "Dependencies: ok",
    "Global runtime & agents: ok",
    "Resolver & DNS: ok",
    "Project & env: warn - runtime hygiene: 1 missing registry entry; 1 orphaned runtime project (run: hack projects prune); lifecycle hygiene: 1 stale lifecycle state entry; 2 orphaned lifecycle process groups (run: hack down); +2 more",
  ]);
});

test("doctor status summary separates health, counts, and wrapped detail", () => {
  const items = buildDoctorSummaryStatusItems({
    results: [
      { name: "bun", status: "ok", message: "/usr/local/bin/bun" },
      { name: "docker daemon", status: "ok", message: "Docker is running" },
      {
        name: "runtime hygiene",
        status: "warn",
        message:
          "3 projects have services stuck in Created (run: hack doctor --fix)",
      },
      {
        name: "lifecycle hygiene",
        status: "warn",
        message: "1 stale state entry; 1 session collision",
      },
    ],
  });

  expect(items).toEqual([
    {
      label: "Dependencies",
      status: "ok",
      meta: "1 checks",
      detail: undefined,
    },
    {
      label: "Global runtime & agents",
      status: "ok",
      meta: "1 checks",
      detail: undefined,
    },
    {
      label: "Project & env",
      status: "warn",
      meta: "2 warnings",
      detail:
        "runtime hygiene: 3 projects have services stuck in Created (run: hack doctor --fix); lifecycle hygiene: 1 stale state entry; 1 session collision",
    },
  ]);
});

test("temporary aliases appear after warnings without folding the image builder warning", () => {
  const message =
    "23 temporary aliases cannot be attributed · hack native temp-aliases";
  const results = [
    { name: "native temporary aliases", status: "ok", message },
    { name: "another advisory", status: "warn", message: "Check the setup" },
    {
      name: "native image builder",
      status: "warn",
      message: "Image builder is missing",
    },
  ] as const;
  const lines = buildDoctorSummaryLines({ results });
  expect(lines.at(-1)).toBe(message);
  expect(lines.join("\n")).toContain("Image builder is missing");
  expect(lines.join("\n")).not.toContain("+1 more");
  const items = buildDoctorSummaryStatusItems({ results });
  expect(items.at(-1)).toEqual({ label: message, status: "info" });
  expect(items[0]?.detail).toContain("Image builder is missing");
});

test("recovery next steps quote repo paths for copy-paste safety", () => {
  const nextSteps = buildRecoveryNextSteps({
    guidance: {
      temporaryBreakage: ["hack restart"],
      configurationRepair: ["hack doctor --fix"],
      followUp: [],
      verify: ["hack doctor"],
      capture: ["hack crash-capture --path <repo>"],
    },
    projectRoot: "/tmp/work repo",
    includeClassifyStep: true,
  });

  expect(nextSteps).toEqual([
    "Run `hack doctor --path '/tmp/work repo'` to classify restart versus repair work.",
    "Temporary breakage: `hack restart --path '/tmp/work repo'`.",
    "Configuration repair: `hack doctor --fix --path '/tmp/work repo'`.",
    "Verify with `hack doctor --path '/tmp/work repo'`.",
    "If it still fails, run `hack crash-capture --path '/tmp/work repo'` again after the next repro.",
  ]);
});

test("recovery next steps preserve already scoped projects prune", () => {
  const nextSteps = buildRecoveryNextSteps({
    guidance: {
      temporaryBreakage: ["hack projects prune --project sample", "hack down"],
      configurationRepair: ["hack doctor --fix", "hack env materialize"],
      followUp: [],
      verify: ["hack doctor"],
      capture: ["hack crash-capture --path <repo>"],
    },
    projectRoot: "/tmp/work repo",
    includeClassifyStep: true,
  });

  expect(nextSteps).toEqual([
    "Run `hack doctor --path '/tmp/work repo'` to classify restart versus repair work.",
    "Temporary breakage: `hack projects prune --project sample`.",
    "Temporary breakage: `hack down --path '/tmp/work repo'`.",
    "Configuration repair: `hack doctor --fix --path '/tmp/work repo'`.",
    "Configuration repair: `hack env materialize --path '/tmp/work repo'`.",
    "Verify with `hack doctor --path '/tmp/work repo'`.",
    "If it still fails, run `hack crash-capture --path '/tmp/work repo'` again after the next repro.",
  ]);
});

test("recovery workflow lines scope repo-specific commands for doctor output", () => {
  const lines = buildRecoveryWorkflowLines({
    guidance: {
      temporaryBreakage: ["hack restart"],
      configurationRepair: ["hack doctor --fix"],
      followUp: ["gateway tokens: No active tokens"],
      verify: ["hack doctor"],
      capture: ["hack crash-capture --path <repo>"],
    },
    projectRoot: "/tmp/work repo",
    includeClassifyStep: true,
  });

  expect(lines).toEqual([
    "1. Classify:",
    "   - `hack doctor --path '/tmp/work repo'`",
    "2. Fix now:",
    "   - `hack restart --path '/tmp/work repo'`",
    "3. Repair configuration:",
    "   - `hack doctor --fix --path '/tmp/work repo'`",
    "4. Investigate:",
    "   - gateway tokens: No active tokens",
    "5. Verify:",
    "   - `hack doctor --path '/tmp/work repo'`",
    "6. If it still fails:",
    "   - `hack crash-capture --path '/tmp/work repo'`",
  ]);
});

test("doctor does not turn an all-scope inventory into an automatic repair", () => {
  const guidance = buildDoctorRecoveryGuidance({
    results: [
      {
        name: "agent integrations",
        status: "warn",
        message:
          "Freshness audit unavailable (verify: hack setup sync --all-scopes --check)",
      },
    ],
  });
  expect(guidance.configurationRepair).toEqual([]);
  expect(guidance.followUp).toEqual([]);
});

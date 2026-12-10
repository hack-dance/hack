import {
  afterAll,
  afterEach,
  beforeAll,
  beforeEach,
  test as bunTest,
  expect,
  spyOn,
} from "bun:test";
import { X509Certificate } from "node:crypto";
import { chmod, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import type { AdminPlan } from "../src/commands/global-admin-plan.ts";
import {
  DEFAULT_CADDY_IP,
  DEFAULT_HOST_DNS_IP,
  GLOBAL_CADDY_COMPOSE_FILENAME,
  GLOBAL_CADDY_DIR_NAME,
  GLOBAL_COREDNS_FILENAME,
  GLOBAL_HACK_DIR_NAME,
  GLOBAL_LOGGING_COMPOSE_FILENAME,
  GLOBAL_LOGGING_DIR_NAME,
} from "../src/constants.ts";
import { resetNoInteractiveFlagForTests } from "../src/lib/interactivity.ts";
import { resetGumPathCacheForTests } from "../src/ui/gum.ts";
import { CURRENT_CA_PEM, OLD_CA_PEM } from "./helpers/ca-certificates.ts";
import { restoreEnv } from "./helpers/env.ts";
import { machineData, machineError } from "./helpers/machine-output.ts";
import { registerScopedModuleMock } from "./helpers/scoped-module-mock.ts";
import { asExecStdout, tarArchive } from "./helpers/tar.ts";

// These fixtures exercise macOS host commands and require that platform.
const test = bunTest.skipIf(process.platform !== "darwin");

const runCalls: string[][] = [];
const execCalls: string[][] = [];
let runResponder: ((cmd: readonly string[]) => number | null) | null = null;
let execMockResponder:
  | ((
      cmd: readonly string[]
    ) => { exitCode: number; stdout: string; stderr: string } | null)
  | null = null;

let tempDir: string | null = null;
const originalMcpCommand = process.env.HACK_MCP_COMMAND;
let originalHome: string | undefined;
let originalLogger: string | undefined;
let originalUser: string | undefined;
let originalNoInteractive: string | undefined;
const isolatedEnvKeys = [
  "XDG_CONFIG_HOME",
  "XDG_DATA_HOME",
  "XDG_STATE_HOME",
  "XDG_CACHE_HOME",
  "HACK_HOME",
  "HACK_CANDIDATE_ENTRYPOINT",
  "HACK_DAEMON_AUTOSTART_DISABLE",
  "HACK_LAUNCHD_DISABLE",
  "HACK_LAUNCHD_ALLOW_ISOLATED_HOME",
] as const;
let originalIsolatedEnv: Record<string, string | undefined> = {};
let reachabilityByHost: Record<string, boolean> = {};
let idUser = "mock-user";
let pathExistsOverrides = new Map<string, boolean>();
let readTextFileOverrides = new Map<string, string | null>();
let statMetadataByPath = new Map<string, string>();
let brewExecutablePath = "/opt/homebrew/bin/brew";
let confirmResponder: (() => boolean) | null = null;
/** Calls that reached the mocked clack confirm (an interactive prompt). */
let confirmCalls = 0;

const clackMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "@clack/prompts",
  overrides: {
    access: async () => true,
    autocompleteMultiselect: async () => [],
    cancel: () => {},
    confirm: async () => {
      confirmCalls += 1;
      return confirmResponder?.() ?? true;
    },
    multiselect: async () => [],
    isCancel: () => false,
    log: {
      error: () => {},
      info: () => {},
      message: () => {},
      success: () => {},
      step: () => {},
      warn: () => {},
    },
    note: () => {},
    password: async () => "",
    select: async () => "",
    spinner: () => ({
      start: () => {},
      stop: () => {},
    }),
    text: async () => "",
  },
});

const netMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "node:net",
  overrides: {
    createConnection: (opts: { host: string }) => {
      const handlers = new Map<string, () => void>();
      const reachable = reachabilityByHost[opts.host] ?? false;

      queueMicrotask(() => {
        const event = reachable ? "connect" : "error";
        handlers.get(event)?.();
      });

      return {
        destroy: () => {},
        on: (event: string, handler: () => void) => {
          handlers.set(event, handler);
        },
      };
    },
    createServer: () => ({
      close: () => {},
      listen: () => {},
      on: () => {},
    }),
  },
});

const fsMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "../src/lib/fs.ts",
  overrides: {
    ensureDir: async (absoluteDir: string) => {
      await mkdir(absoluteDir, { recursive: true });
    },
    ensureGitignoreEntry: async () => ({ changed: false }),
    pathExists: async (absolutePath: string) => {
      const override = pathExistsOverrides.get(absolutePath);
      if (override !== undefined) {
        return override;
      }
      try {
        await Bun.file(absolutePath).stat();
        return true;
      } catch {
        return false;
      }
    },
    readTextFile: async (absolutePath: string) => {
      if (readTextFileOverrides.has(absolutePath)) {
        return readTextFileOverrides.get(absolutePath) ?? null;
      }
      try {
        return await Bun.file(absolutePath).text();
      } catch {
        return null;
      }
    },
    writeTextFile: async (absolutePath: string, content: string) => {
      await Bun.write(absolutePath, content);
    },
    writeTextFileIfChanged: async (absolutePath: string, content: string) => {
      const existing = await Bun.file(absolutePath)
        .text()
        .catch(() => null);
      if (existing === content) {
        return { changed: false };
      }
      await Bun.write(absolutePath, content);
      return { changed: true };
    },
  },
});

const shellMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "../src/lib/shell.ts",
  overrides: {
    exec: async (cmd: readonly string[]) => {
      execCalls.push([...cmd]);
      const custom = execMockResponder?.(cmd) ?? null;
      if (custom) {
        return custom;
      }
      // The route probe's HTTPS request through the proxy: any status
      // means the route answered (src/lib/global-route-probe.ts).
      if (cmd.includes("--resolve")) {
        return { exitCode: 0, stdout: "404", stderr: "" };
      }
      if (cmd[0] === "docker" && cmd[1] === "info") {
        return { exitCode: 0, stdout: "", stderr: "" };
      }
      if (cmd[0] === "brew" && cmd[1] === "--prefix") {
        return {
          exitCode: 0,
          stdout: resolve(tempDir ?? "/tmp", "brew-prefix"),
          stderr: "",
        };
      }
      if (cmd[0] === "brew" && cmd[1] === "list" && cmd[2] === "dnsmasq") {
        return { exitCode: 0, stdout: "", stderr: "" };
      }
      if (cmd[0] === "docker" && cmd[1] === "network" && cmd[2] === "inspect") {
        return { exitCode: 0, stdout: "[]", stderr: "" };
      }
      if (cmd[0] === "id" && cmd[1] === "-un") {
        return { exitCode: 0, stdout: `${idUser}\n`, stderr: "" };
      }
      if (cmd[0] === "/usr/bin/stat" && cmd[1] === "-f") {
        const metadata = statMetadataByPath.get(cmd[3] ?? "");
        if (!metadata) {
          return { exitCode: 1, stdout: "", stderr: "missing" };
        }
        return { exitCode: 0, stdout: `${metadata}\n`, stderr: "" };
      }

      return { exitCode: 0, stdout: "", stderr: "" };
    },
    execOrThrow: async () => ({ exitCode: 0, stdout: "", stderr: "" }),
    run: async (cmd: readonly string[]) => {
      runCalls.push([...cmd]);
      return runResponder?.(cmd) ?? 0;
    },
    findExecutableInPath: (name?: string) => {
      if (name === "hack") {
        return "/usr/local/bin/hack";
      }
      if (name === "brew") {
        return brewExecutablePath;
      }
      return "/usr/bin/mock-bin";
    },
    CommandError: class CommandError extends Error {},
  },
});

const osMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "../src/lib/os.ts",
  overrides: {
    isMac: () => true,
    isLinux: () => false,
    openUrl: async () => 0,
  },
});

// HOME isolation does not isolate the per-user launchd service. Keep the
// install offer deterministic without inspecting the contributor's service.
const launchdMock = await registerScopedModuleMock({
  importerPath: import.meta.path,
  specifier: "../src/daemon/launchd.ts",
  overrides: {
    getLaunchdServiceStatus: async () => ({
      installed: false,
      loaded: false,
      running: false,
      pid: null,
      exitStatus: null,
    }),
  },
});

beforeAll(() => {
  clackMock.activate();
  netMock.activate();
  fsMock.activate();
  shellMock.activate();
  osMock.activate();
  launchdMock.activate();
});

beforeEach(async () => {
  originalIsolatedEnv = Object.fromEntries(
    isolatedEnvKeys.map((key) => [key, process.env[key]])
  );
  for (const key of isolatedEnvKeys) {
    restoreEnv(key, undefined);
  }
  process.env.HACK_MCP_COMMAND = "/usr/local/bin/hack";
  originalHome = process.env.HOME;
  originalLogger = process.env.HACK_LOGGER;
  originalUser = process.env.USER;
  originalNoInteractive = process.env.HACK_NO_INTERACTIVE;
  restoreEnv("HACK_NO_INTERACTIVE", undefined);
  resetNoInteractiveFlagForTests();
  tempDir = await mkdtemp(join(tmpdir(), "hack-global-macos-"));
  process.env.HOME = tempDir;
  process.env.HACK_HOME = join(tempDir, GLOBAL_HACK_DIR_NAME);
  process.env.XDG_CONFIG_HOME = join(tempDir, "config");
  process.env.XDG_DATA_HOME = join(tempDir, "data");
  process.env.XDG_STATE_HOME = join(tempDir, "state");
  process.env.XDG_CACHE_HOME = join(tempDir, "cache");
  process.env.USER = "env-user";
  process.env.HACK_LOGGER = "console";
  runCalls.length = 0;
  execCalls.length = 0;
  runResponder = null;
  execMockResponder = null;
  pathExistsOverrides = new Map([
    ["/etc/sudoers.d/dance.hack-dns-recovery", false],
    ["/usr/local/libexec/hack-dns-recovery", false],
    ["/System/Library/Keychains/SystemRootCertificates.keychain", true],
  ]);
  readTextFileOverrides = new Map();
  statMetadataByPath = new Map([
    ["/usr/local", "0:0:755"],
    ["/usr/local/libexec", "0:0:755"],
    ["/usr/local/libexec/hack-dns-recovery", "0:0:755"],
  ]);
  brewExecutablePath = "/opt/homebrew/bin/brew";
  reachabilityByHost = {};
  idUser = "mock-user";
  confirmResponder = null;
  confirmCalls = 0;
  // The clack confirm mock stands in for an interactive user, so the run must
  // look interactive: `confirmSafe` resolves TTY-less runs by policy without
  // entering the prompt (HACK-1385), and `bun test` has no TTY.
  restoreInteractiveTty = stubInteractiveTty();
});

afterEach(async () => {
  for (const key of isolatedEnvKeys) {
    restoreEnv(key, originalIsolatedEnv[key]);
  }
  restoreInteractiveTty?.();
  restoreInteractiveTty = null;
  if (originalMcpCommand === undefined) {
    Reflect.deleteProperty(process.env, "HACK_MCP_COMMAND");
  } else {
    process.env.HACK_MCP_COMMAND = originalMcpCommand;
  }
  resetNoInteractiveFlagForTests();
  if (tempDir) {
    await rm(tempDir, { recursive: true, force: true });
    tempDir = null;
  }
  restoreEnv("HOME", originalHome);
  restoreEnv("USER", originalUser);
  restoreEnv("HACK_LOGGER", originalLogger);
  if (originalNoInteractive === undefined) {
    Reflect.deleteProperty(process.env, "HACK_NO_INTERACTIVE");
  } else {
    process.env.HACK_NO_INTERACTIVE = originalNoInteractive;
  }
  resetGumPathCacheForTests();
});

afterAll(() => {
  clackMock.deactivate();
  netMock.deactivate();
  fsMock.deactivate();
  shellMock.deactivate();
  osMock.deactivate();
  launchdMock.deactivate();
});

async function writeExecutable(path: string): Promise<void> {
  await mkdir(dirname(path), { recursive: true });
  await writeFile(path, "#!/usr/bin/env sh\nexit 0\n");
  await chmod(path, 0o755);
}

async function prepareManagedTools(root: string): Promise<void> {
  await writeExecutable(join(root, GLOBAL_HACK_DIR_NAME, "bin", "gum"));
  await writeExecutable(join(root, GLOBAL_HACK_DIR_NAME, "bin", "mutagen"));
  await mkdir(join(root, GLOBAL_HACK_DIR_NAME, "libexec"), { recursive: true });
  await writeFile(
    join(root, GLOBAL_HACK_DIR_NAME, "libexec", "mutagen-agents.tar.gz"),
    "stub"
  );
}

async function readDnsmasqConf(root: string): Promise<string> {
  const dnsmasqConf = join(root, "brew-prefix", "etc", "dnsmasq.conf");
  return await Bun.file(dnsmasqConf).text();
}

async function fileExists(path: string): Promise<boolean> {
  try {
    await Bun.file(path).stat();
    return true;
  } catch {
    return false;
  }
}

async function writeComposeFile(path: string): Promise<void> {
  await mkdir(dirname(path), { recursive: true });
  await writeFile(path, "services: {}\n");
}

test("global install plan root argv equals the command's fake-root execution, including startup and recovery", async () => {
  await prepareManagedTools(tempDir!);
  process.env.HACK_DAEMON_AUTOSTART_DISABLE = "1";
  const certPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-local-authority.crt"
  );
  await mkdir(dirname(certPath), { recursive: true });
  await writeFile(certPath, CURRENT_CA_PEM);
  execMockResponder = (cmd) => {
    if (cmd[0] === "docker" && cmd[1] === "compose" && cmd[4] === "ps") {
      return { exitCode: 0, stdout: "fixture-caddy\n", stderr: "" };
    }
    if (cmd[0] === "docker" && cmd[1] === "cp" && cmd[3] === "-") {
      return {
        exitCode: 0,
        stdout: asExecStdout(
          tarArchive([{ name: "root.crt", content: CURRENT_CA_PEM }])
        ),
        stderr: "",
      };
    }
    if (cmd[0] === "security" && cmd[1] === "find-certificate") {
      return {
        exitCode: 0,
        stdout: runCalls.some((argv) => argv.includes("add-trusted-cert"))
          ? CURRENT_CA_PEM
          : OLD_CA_PEM,
        stderr: "",
      };
    }
    return null;
  };
  runResponder = (cmd) =>
    cmd[0] === "sudo" && cmd[1] === "-n" && cmd.at(-1) !== "check" ? 1 : 0;
  const chunks: string[] = [];
  const stdout = spyOn(process.stdout, "write").mockImplementation((chunk) => {
    chunks.push(String(chunk));
    return true;
  });
  const { runCli } = await import("../src/cli/run.ts");
  let planCode: number;
  Object.defineProperty(process.stdin, "isTTY", {
    configurable: true,
    value: false,
  });
  try {
    planCode = await runCli(["global", "install", "--plan", "--json"]);
  } finally {
    stdout.mockRestore();
    Object.defineProperty(process.stdin, "isTTY", {
      configurable: true,
      value: true,
    });
  }
  const planned = machineData(
    chunks.join(""),
    "hack.global-admin-plan.v1"
  ) as AdminPlan;
  expect(planCode).toBe(0);
  expect(planned.complete).toBe(true);
  expect(runCalls).toEqual([]);
  expect(confirmCalls).toBe(0);
  expect(await fileExists(join(tempDir!, GLOBAL_HACK_DIR_NAME, "tmp"))).toBe(
    false
  );
  const roots = planned.steps.filter((step) => step.privilege === "root");
  expect(roots.some((step) => step.id.startsWith("global-up-"))).toBe(false);
  expect(
    roots.filter((step) => step.id.startsWith("dns-bootstrap-restart-"))
  ).toHaveLength(2);
  expect(roots.some((step) => step.id === "recovery-helperDirectory")).toBe(
    true
  );
  const runCode = await runCli(["global", "install"]);
  expect(runCode).toBe(0);
  const sudoCalls = runCalls.filter((argv) => argv[0] === "sudo");
  expect(sudoCalls).toEqual(
    roots.flatMap((step) => (step.argv === undefined ? [] : [[...step.argv]]))
  );
  const dnsmasqRestartCalls = sudoCalls.filter((argv) =>
    argv.includes("dnsmasq")
  );
  expect(dnsmasqRestartCalls).toHaveLength(2);
});

test("global install plan keeps JSON stdout pure when helper ownership refuses recovery", async () => {
  process.env.HACK_LOGGER = "clack";
  process.env.HACK_DAEMON_AUTOSTART_DISABLE = "1";
  statMetadataByPath.set("/usr/local", "1000:0:755");
  const chunks: string[] = [];
  const stdout = spyOn(process.stdout, "write").mockImplementation((chunk) => {
    chunks.push(String(chunk));
    return true;
  });
  try {
    const { runCli } = await import("../src/cli/run.ts");
    await runCli(["global", "install", "--plan", "--json"]);
  } finally {
    stdout.mockRestore();
  }
  const planned: unknown = machineError(chunks.join(""), "E_PLAN_INCOMPLETE")
    .detail.plan;
  expect(planned).toMatchObject({
    command: "install",
    steps: expect.arrayContaining([
      expect.objectContaining({ id: "recovery-unavailable" }),
    ]),
  });
  expect(runCalls).toEqual([]);
  expect(confirmCalls).toBe(0);
});

bunTest.each([
  ["optional tools only", false, false, 0],
  ["dnsmasq needed", true, false, 1],
  ["dnsmasq unnecessary", true, true, 0],
] as const)(
  "headless global install: %s",
  async (_case, dnsmasqMissing, hasResolvers, expectedCode) => {
    process.env.HACK_NO_INTERACTIVE = "1";
    await prepareManagedTools(tempDir!);
    for (const domain of ["hack", "hack.local", "hack.gy"]) {
      pathExistsOverrides.set(`/etc/resolver/${domain}`, hasResolvers);
    }
    execMockResponder = (argv) =>
      argv[0] === "brew" && argv[1] === "list"
        ? {
            exitCode: argv[2] === "dnsmasq" && !dnsmasqMissing ? 0 : 1,
            stdout: "",
            stderr: "",
          }
        : null;
    const { runCli } = await import("../src/cli/run.ts");

    const { logger } = await import("../src/ui/logger.ts");
    const warnings = spyOn(logger, "warn");
    const errors = spyOn(logger, "error");
    try {
      expect(await runCli(["global", "install"])).toBe(expectedCode);
      const brewCommands = warnings.mock.calls
        .map(([input]) => input.message)
        .filter((message) => message.includes("Run: brew install"));
      expect(brewCommands).toEqual(
        expectedCode === 0
          ? [
              "Skipping chafa install. Run: brew install chafa",
              "Skipping mkcert install. Run: brew install mkcert",
            ]
          : []
      );
      if (expectedCode === 1) {
        expect(errors).toHaveBeenCalledWith({
          message:
            "E_INTERACTIVE_REQUIRED: Homebrew install requires consent. Run: brew install dnsmasq",
        });
      }
    } finally {
      warnings.mockRestore();
      errors.mockRestore();
    }
    expect(
      runCalls.some(([bin, action]) => bin === "brew" && action === "install")
    ).toBe(false);
    if (expectedCode === 1) {
      expect(runCalls).toEqual([]);
    } else {
      expect(runCalls.some(([bin]) => bin === "docker")).toBe(true);
    }
  }
);

test("global install keeps container ip host dns when bridge ip is reachable", async () => {
  await prepareManagedTools(tempDir!);
  reachabilityByHost = {
    [DEFAULT_CADDY_IP]: true,
    [DEFAULT_HOST_DNS_IP]: true,
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "install"]);

  expect(code).toBe(0);
  expect(await readDnsmasqConf(tempDir!)).toContain(
    `address=/.hack/${DEFAULT_CADDY_IP}`
  );
  expect(await readDnsmasqConf(tempDir!)).toContain(
    `address=/.hack.local/${DEFAULT_CADDY_IP}`
  );
  expect(await readDnsmasqConf(tempDir!)).toContain(
    `address=/.hack.gy/${DEFAULT_CADDY_IP}`
  );
  expect(
    runCalls.some(
      (cmd) =>
        cmd[0] === "sudo" &&
        cmd.some((arg) => arg.endsWith("> /etc/resolver/hack.local"))
    )
  ).toBe(true);
  expect(runCalls).toEqual(
    expect.arrayContaining([
      [
        "sudo",
        "install",
        "-d",
        "-o",
        "root",
        "-g",
        "wheel",
        "-m",
        "0755",
        "/etc/sudoers.d",
      ],
      [
        "sudo",
        "install",
        "-d",
        "-o",
        "root",
        "-g",
        "wheel",
        "-m",
        "0755",
        "/usr/local/libexec",
      ],
      [
        "sudo",
        "install",
        "-o",
        "root",
        "-g",
        "wheel",
        "-m",
        "0755",
        expect.stringContaining("hack-dns-recovery"),
        "/usr/local/libexec/hack-dns-recovery",
      ],
      [
        "sudo",
        "install",
        "-o",
        "root",
        "-g",
        "wheel",
        "-m",
        "0440",
        expect.stringContaining("dance.hack-dns-recovery.sudoers"),
        "/etc/sudoers.d/dance.hack-dns-recovery",
      ],
      ["/usr/local/bin/hack", "daemon", "install"],
    ])
  );
});

test("global install falls back to localhost host dns when bridge ip is unreachable", async () => {
  await prepareManagedTools(tempDir!);
  reachabilityByHost = {
    [DEFAULT_CADDY_IP]: false,
    [DEFAULT_HOST_DNS_IP]: true,
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "install"]);

  expect(code).toBe(0);
  expect(await readDnsmasqConf(tempDir!)).toContain(
    `address=/.hack/${DEFAULT_HOST_DNS_IP}`
  );
  expect(await readDnsmasqConf(tempDir!)).toContain(
    `address=/.hack.local/${DEFAULT_HOST_DNS_IP}`
  );
});

test("global authorize installs passwordless dns recovery sudoers rule", async () => {
  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "authorize"]);

  expect(code).toBe(0);
  expect(runCalls).toContainEqual([
    "sudo",
    "install",
    "-d",
    "-o",
    "root",
    "-g",
    "wheel",
    "-m",
    "0755",
    "/usr/local/libexec",
  ]);
  expect(runCalls).toContainEqual([
    "sudo",
    "install",
    "-d",
    "-o",
    "root",
    "-g",
    "wheel",
    "-m",
    "0755",
    "/etc/sudoers.d",
  ]);
  expect(runCalls).toContainEqual([
    "sudo",
    "install",
    "-o",
    "root",
    "-g",
    "wheel",
    "-m",
    "0755",
    expect.stringContaining("hack-dns-recovery"),
    "/usr/local/libexec/hack-dns-recovery",
  ]);
  expect(runCalls).toContainEqual([
    "sudo",
    "install",
    "-o",
    "root",
    "-g",
    "wheel",
    "-m",
    "0440",
    expect.stringContaining("dance.hack-dns-recovery.sudoers"),
    "/etc/sudoers.d/dance.hack-dns-recovery",
  ]);
  expect(runCalls).toContainEqual([
    "sudo",
    "/usr/bin/mock-bin",
    "-cf",
    "/etc/sudoers.d/dance.hack-dns-recovery",
  ]);
  expect(runCalls).toContainEqual(["sudo", "-k"]);
  expect(runCalls).toContainEqual([
    "sudo",
    "-n",
    "/usr/local/libexec/hack-dns-recovery",
    "check",
  ]);
  expect(execCalls).toContainEqual([
    "/usr/bin/stat",
    "-f",
    "%u:%g:%Lp",
    "/usr/local",
  ]);
  expect(execCalls).toContainEqual([
    "/usr/bin/stat",
    "-f",
    "%u:%g:%Lp",
    "/usr/local/libexec",
  ]);
  expect(execCalls).toContainEqual([
    "/usr/bin/stat",
    "-f",
    "%u:%g:%Lp",
    "/usr/local/libexec/hack-dns-recovery",
  ]);
});

test("global authorize declines without a TTY (decline policy) and never prompts", async () => {
  // HACK-1410: stdin and stdout are not TTYs and no opt-out is set. The
  // decline policy answers no although the prompt's default is yes.
  stubNoTty();
  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "authorize"]);

  expect(code).toBe(0);
  expect(confirmCalls).toBe(0);
  expect(runCalls).not.toEqual(
    expect.arrayContaining([expect.arrayContaining(["sudo", "install"])])
  );
});

test("global authorize refreshes an existing dns recovery sudoers rule", async () => {
  pathExistsOverrides.set("/etc/sudoers.d/dance.hack-dns-recovery", true);

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "authorize"]);

  expect(code).toBe(0);
  expect(runCalls).toEqual(
    expect.arrayContaining([
      [
        "/usr/bin/mock-bin",
        "-cf",
        expect.stringContaining("dance.hack-dns-recovery.sudoers"),
      ],
      [
        "sudo",
        "install",
        "-d",
        "-o",
        "root",
        "-g",
        "wheel",
        "-m",
        "0755",
        "/etc/sudoers.d",
      ],
      [
        "sudo",
        "install",
        "-d",
        "-o",
        "root",
        "-g",
        "wheel",
        "-m",
        "0755",
        "/usr/local/libexec",
      ],
      [
        "sudo",
        "install",
        "-o",
        "root",
        "-g",
        "wheel",
        "-m",
        "0755",
        expect.stringContaining("hack-dns-recovery"),
        "/usr/local/libexec/hack-dns-recovery",
      ],
      [
        "sudo",
        "install",
        "-o",
        "root",
        "-g",
        "wheel",
        "-m",
        "0440",
        expect.stringContaining("dance.hack-dns-recovery.sudoers"),
        "/etc/sudoers.d/dance.hack-dns-recovery",
      ],
      [
        "sudo",
        "/usr/bin/mock-bin",
        "-cf",
        "/etc/sudoers.d/dance.hack-dns-recovery",
      ],
      ["sudo", "-k"],
      ["sudo", "-n", "/usr/local/libexec/hack-dns-recovery", "check"],
    ])
  );
});

test("global authorize uses the OS account lookup instead of USER env", async () => {
  idUser = "real-login-user";
  process.env.USER = "spoofed-user";

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "authorize"]);

  expect(code).toBe(0);
  const sudoersPath = resolve(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    "tmp",
    "dance.hack-dns-recovery.sudoers"
  );
  const sudoersText = await Bun.file(sudoersPath).text();
  expect(sudoersText).toContain("real-login-user ALL = (root) NOPASSWD:");
  expect(sudoersText).not.toContain("spoofed-user ALL = (root) NOPASSWD:");
  expect(sudoersText).toContain("/usr/local/libexec/hack-dns-recovery check");
});

test("global authorize shell-escapes the embedded brew path in the helper", async () => {
  brewExecutablePath = "/tmp/$(touch /tmp/pwned)";

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "authorize"]);

  expect(code).toBe(0);
  const helperPath = resolve(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    "tmp",
    "hack-dns-recovery"
  );
  const helperText = await Bun.file(helperPath).text();
  expect(helperText).toContain(
    "exec '/tmp/$(touch /tmp/pwned)' services restart dnsmasq"
  );
  expect(helperText).toContain(
    "exec '/tmp/$(touch /tmp/pwned)' services stop dnsmasq"
  );
  expect(helperText).not.toContain("brew_path=");
});

test("global authorize refuses insecure helper path ownership", async () => {
  statMetadataByPath.set("/usr/local", "501:20:775");

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "authorize"]);

  expect(code).toBe(1);
  expect(runCalls).not.toContainEqual([
    "sudo",
    "install",
    "-o",
    "root",
    "-g",
    "wheel",
    "-m",
    "0755",
    expect.stringContaining("hack-dns-recovery"),
    "/usr/local/libexec/hack-dns-recovery",
  ]);
  expect(runCalls).not.toContainEqual([
    "sudo",
    "install",
    "-o",
    "root",
    "-g",
    "wheel",
    "-m",
    "0440",
    expect.stringContaining("dance.hack-dns-recovery.sudoers"),
    "/etc/sudoers.d/dance.hack-dns-recovery",
  ]);
});

test("global authorize creates missing libexec before post-install verification", async () => {
  statMetadataByPath.delete("/usr/local/libexec");
  statMetadataByPath.delete("/usr/local/libexec/hack-dns-recovery");
  runResponder = (cmd) => {
    if (
      cmd.join(" ") ===
      "sudo install -d -o root -g wheel -m 0755 /usr/local/libexec"
    ) {
      statMetadataByPath.set("/usr/local/libexec", "0:0:755");
      return 0;
    }
    if (
      cmd.join(" ") ===
      `sudo install -o root -g wheel -m 0755 ${resolve(
        tempDir!,
        GLOBAL_HACK_DIR_NAME,
        "tmp",
        "hack-dns-recovery"
      )} /usr/local/libexec/hack-dns-recovery`
    ) {
      statMetadataByPath.set("/usr/local/libexec/hack-dns-recovery", "0:0:755");
      return 0;
    }
    return 0;
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "authorize"]);

  expect(code).toBe(0);
  expect(runCalls).toContainEqual([
    "sudo",
    "install",
    "-d",
    "-o",
    "root",
    "-g",
    "wheel",
    "-m",
    "0755",
    "/usr/local/libexec",
  ]);
  expect(execCalls).toContainEqual([
    "/usr/bin/stat",
    "-f",
    "%u:%g:%Lp",
    "/usr/local/libexec",
  ]);
  expect(execCalls).toContainEqual([
    "/usr/bin/stat",
    "-f",
    "%u:%g:%Lp",
    "/usr/local/libexec/hack-dns-recovery",
  ]);
});

test("global authorize fails when passwordless sudo is still inactive after install", async () => {
  runResponder = (cmd) => {
    if (
      cmd.join(" ") === "sudo -n /usr/local/libexec/hack-dns-recovery check"
    ) {
      return 1;
    }
    return 0;
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "authorize"]);

  expect(code).toBe(1);
  expect(runCalls).toEqual(
    expect.arrayContaining([
      ["sudo", "-k"],
      ["sudo", "-n", "/usr/local/libexec/hack-dns-recovery", "check"],
    ])
  );
});

test("global up tries passwordless sudo before prompting for dnsmasq recovery", async () => {
  const caddyCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    GLOBAL_CADDY_COMPOSE_FILENAME
  );
  const loggingCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_LOGGING_DIR_NAME,
    GLOBAL_LOGGING_COMPOSE_FILENAME
  );
  await writeComposeFile(caddyCompose);
  await writeComposeFile(loggingCompose);

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "up"]);

  expect(code).toBe(0);
  expect(runCalls[0]).toEqual([
    "sudo",
    "-n",
    "/opt/homebrew/bin/brew",
    "services",
    "restart",
    "dnsmasq",
  ]);
});

test("global up uses the dns recovery helper when it is installed", async () => {
  pathExistsOverrides.set("/usr/local/libexec/hack-dns-recovery", true);
  const caddyCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    GLOBAL_CADDY_COMPOSE_FILENAME
  );
  const loggingCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_LOGGING_DIR_NAME,
    GLOBAL_LOGGING_COMPOSE_FILENAME
  );
  await writeComposeFile(caddyCompose);
  await writeComposeFile(loggingCompose);

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "up"]);

  expect(code).toBe(0);
  expect(runCalls[0]).toEqual([
    "sudo",
    "-n",
    "/usr/local/libexec/hack-dns-recovery",
    "restart-dnsmasq",
  ]);
});

test("global up falls back to brew when the helper restart fails", async () => {
  pathExistsOverrides.set("/usr/local/libexec/hack-dns-recovery", true);
  // Non-interactive sudo path: with a TTY on stdin the failed helper restart
  // retries with interactive sudo instead of falling back to brew. afterEach
  // restores the original descriptor.
  Object.defineProperty(process.stdin, "isTTY", {
    configurable: true,
    value: false,
  });
  const caddyCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    GLOBAL_CADDY_COMPOSE_FILENAME
  );
  const loggingCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_LOGGING_DIR_NAME,
    GLOBAL_LOGGING_COMPOSE_FILENAME
  );
  await writeComposeFile(caddyCompose);
  await writeComposeFile(loggingCompose);
  runResponder = (cmd) => {
    if (
      cmd.join(" ") ===
      "sudo -n /usr/local/libexec/hack-dns-recovery restart-dnsmasq"
    ) {
      return 1;
    }
    return 0;
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "up"]);

  expect(code).toBe(0);
  expect(runCalls).toEqual(
    expect.arrayContaining([
      ["sudo", "-n", "/usr/local/libexec/hack-dns-recovery", "restart-dnsmasq"],
      [
        "sudo",
        "-n",
        "/opt/homebrew/bin/brew",
        "services",
        "restart",
        "dnsmasq",
      ],
    ])
  );
});

test("global up falls back to interactive sudo when stdin is tty but stdout is redirected", async () => {
  const caddyCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    GLOBAL_CADDY_COMPOSE_FILENAME
  );
  const loggingCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_LOGGING_DIR_NAME,
    GLOBAL_LOGGING_COMPOSE_FILENAME
  );
  await writeComposeFile(caddyCompose);
  await writeComposeFile(loggingCompose);

  const stdinDescriptor = Object.getOwnPropertyDescriptor(
    process.stdin,
    "isTTY"
  );
  const stdoutDescriptor = Object.getOwnPropertyDescriptor(
    process.stdout,
    "isTTY"
  );
  Object.defineProperty(process.stdin, "isTTY", {
    configurable: true,
    value: true,
  });
  Object.defineProperty(process.stdout, "isTTY", {
    configurable: true,
    value: false,
  });
  runResponder = (cmd) => {
    if (
      cmd.join(" ") ===
      "sudo -n /opt/homebrew/bin/brew services restart dnsmasq"
    ) {
      return 1;
    }
    return 0;
  };

  try {
    const { runCli } = await import("../src/cli/run.ts");
    const code = await runCli(["global", "up"]);

    expect(code).toBe(0);
    expect(runCalls).toEqual(
      expect.arrayContaining([
        [
          "sudo",
          "-n",
          "/opt/homebrew/bin/brew",
          "services",
          "restart",
          "dnsmasq",
        ],
        ["sudo", "/opt/homebrew/bin/brew", "services", "restart", "dnsmasq"],
      ])
    );
  } finally {
    restoreIsTty({ stream: process.stdin, descriptor: stdinDescriptor });
    restoreIsTty({ stream: process.stdout, descriptor: stdoutDescriptor });
  }
});

let restoreInteractiveTty: (() => void) | null = null;

/**
 * Makes stdin and stdout report a TTY for one test so `canPrompt()` is true and
 * the mocked clack confirm is reached. Returns the restore function; a test
 * that stubs its own values on top restores to these and `afterEach` restores
 * the originals.
 */
function stubInteractiveTty(): () => void {
  const stdinDescriptor = Object.getOwnPropertyDescriptor(
    process.stdin,
    "isTTY"
  );
  const stdoutDescriptor = Object.getOwnPropertyDescriptor(
    process.stdout,
    "isTTY"
  );
  Object.defineProperty(process.stdin, "isTTY", {
    configurable: true,
    value: true,
  });
  Object.defineProperty(process.stdout, "isTTY", {
    configurable: true,
    value: true,
  });
  return () => {
    restoreIsTty({ stream: process.stdin, descriptor: stdinDescriptor });
    restoreIsTty({ stream: process.stdout, descriptor: stdoutDescriptor });
  };
}

/**
 * Makes stdin and stdout report no TTY for the rest of one test, on top of the
 * per-test TTY stub; `afterEach` restores the original descriptors. With no
 * opt-out set, `canPrompt()` is false only because there is no TTY.
 */
function stubNoTty(): void {
  for (const stream of [process.stdin, process.stdout]) {
    Object.defineProperty(stream, "isTTY", {
      configurable: true,
      value: false,
    });
  }
}

/**
 * Restores a stubbed isTTY property. When the stream had no own isTTY
 * descriptor before the stub, the stubbed own property must be deleted
 * (skipping the restore would leak the stubbed value into other test files).
 */
function restoreIsTty(opts: {
  readonly stream: NodeJS.ReadStream | NodeJS.WriteStream;
  readonly descriptor: PropertyDescriptor | undefined;
}): void {
  if (opts.descriptor) {
    Object.defineProperty(opts.stream, "isTTY", opts.descriptor);
    return;
  }
  Reflect.deleteProperty(opts.stream, "isTTY");
}

test("global down falls back to brew stop when the dns recovery helper is missing", async () => {
  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "down"]);

  expect(code).toBe(0);
  expect(runCalls).toEqual(
    expect.arrayContaining([
      ["sudo", "-n", "/opt/homebrew/bin/brew", "services", "stop", "dnsmasq"],
    ])
  );
});

test("global down falls back to brew stop when the helper stop fails", async () => {
  pathExistsOverrides.set("/usr/local/libexec/hack-dns-recovery", true);
  runResponder = (cmd) => {
    if (
      cmd.join(" ") ===
        "sudo -n /usr/local/libexec/hack-dns-recovery stop-dnsmasq" ||
      cmd.join(" ") === "sudo /usr/local/libexec/hack-dns-recovery stop-dnsmasq"
    ) {
      return 1;
    }
    return 0;
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "down"]);

  expect(code).toBe(0);
  expect(runCalls).toEqual(
    expect.arrayContaining([
      ["sudo", "-n", "/usr/local/libexec/hack-dns-recovery", "stop-dnsmasq"],
      ["sudo", "-n", "/opt/homebrew/bin/brew", "services", "stop", "dnsmasq"],
    ])
  );
});

test("global trust prepares host runtime trust env for future shells", async () => {
  const caddyCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    GLOBAL_CADDY_COMPOSE_FILENAME
  );
  await writeComposeFile(caddyCompose);

  const localCaPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-local-authority.crt"
  );
  await mkdir(dirname(localCaPath), { recursive: true });
  await writeFile(localCaPath, CURRENT_CA_PEM);

  execMockResponder = (cmd) => {
    if (
      cmd[0] === "docker" &&
      cmd[1] === "compose" &&
      cmd[2] === "-f" &&
      cmd[4] === "ps"
    ) {
      return { exitCode: 0, stdout: "caddy-123\n", stderr: "" };
    }
    if (
      cmd[0] === "security" &&
      cmd[1] === "find-certificate" &&
      cmd[4] === "/Library/Keychains/System.keychain"
    ) {
      return { exitCode: 0, stdout: CURRENT_CA_PEM, stderr: "" };
    }
    if (
      cmd[0] === "security" &&
      cmd[1] === "find-certificate" &&
      cmd[2] === "-a" &&
      cmd[3] === "-p"
    ) {
      return {
        exitCode: 0,
        stdout:
          "-----BEGIN CERTIFICATE-----\nSYSTEM\n-----END CERTIFICATE-----\n",
        stderr: "",
      };
    }
    return null;
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "trust"]);

  const bundlePath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-host-trust-bundle.pem"
  );
  const envScriptPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-host-trust-env.sh"
  );

  expect(code).toBe(0);
  expect(await Bun.file(bundlePath).text()).toContain(CURRENT_CA_PEM.trim());
  expect(await Bun.file(bundlePath).text()).toContain("SYSTEM");
  expect(await Bun.file(envScriptPath).text()).toContain("NODE_EXTRA_CA_CERTS");
  expect(execCalls).toEqual(
    expect.arrayContaining([
      [
        "security",
        "find-certificate",
        "-a",
        "-p",
        "/System/Library/Keychains/SystemRootCertificates.keychain",
      ],
    ])
  );
  expect(execCalls).not.toEqual(
    expect.arrayContaining([
      expect.arrayContaining([
        "security",
        "find-certificate",
        "-a",
        "-p",
        resolve(tempDir!, "Library", "Keychains", "login.keychain-db"),
      ]),
    ])
  );
  expect(runCalls).toEqual(
    expect.arrayContaining([
      [
        "docker",
        "cp",
        "caddy-123:/data/caddy/pki/authorities/local/root.crt",
        localCaPath,
      ],
      ["launchctl", "setenv", "NODE_EXTRA_CA_CERTS", localCaPath],
      ["launchctl", "setenv", "SSL_CERT_FILE", bundlePath],
      ["launchctl", "setenv", "CURL_CA_BUNDLE", bundlePath],
      ["launchctl", "setenv", "REQUESTS_CA_BUNDLE", bundlePath],
      ["launchctl", "setenv", "GIT_SSL_CAINFO", bundlePath],
    ])
  );
});

test("global trust still prepares host TLS env when keychain trust is declined", async () => {
  const caddyCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    GLOBAL_CADDY_COMPOSE_FILENAME
  );
  await writeComposeFile(caddyCompose);
  confirmResponder = () => false;

  const localCaPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-local-authority.crt"
  );
  await mkdir(dirname(localCaPath), { recursive: true });
  await writeFile(localCaPath, CURRENT_CA_PEM);

  execMockResponder = (cmd) => {
    if (
      cmd[0] === "docker" &&
      cmd[1] === "compose" &&
      cmd[2] === "-f" &&
      cmd[4] === "ps"
    ) {
      return { exitCode: 0, stdout: "caddy-123\n", stderr: "" };
    }
    if (
      cmd[0] === "security" &&
      cmd[1] === "find-certificate" &&
      cmd[2] === "-a" &&
      cmd[3] === "-p"
    ) {
      return {
        exitCode: 0,
        stdout:
          "-----BEGIN CERTIFICATE-----\nSYSTEM\n-----END CERTIFICATE-----\n",
        stderr: "",
      };
    }
    return null;
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "trust"]);

  const bundlePath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-host-trust-bundle.pem"
  );
  const envScriptPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-host-trust-env.sh"
  );

  expect(code).toBe(0);
  // Declining the System keychain step (browser trust) no longer blocks
  // Bun/Node/curl/git trust env, which is independent of the keychain.
  expect(await Bun.file(bundlePath).text()).toContain(CURRENT_CA_PEM.trim());
  expect(await fileExists(envScriptPath)).toBe(true);
  expect(runCalls).toEqual(
    expect.arrayContaining([
      [
        "docker",
        "cp",
        "caddy-123:/data/caddy/pki/authorities/local/root.crt",
        localCaPath,
      ],
      ["launchctl", "setenv", "NODE_EXTRA_CA_CERTS", localCaPath],
    ])
  );
  expect(runCalls).not.toEqual(
    expect.arrayContaining([
      expect.arrayContaining(["sudo", "security", "add-trusted-cert"]),
    ])
  );
});

test("global trust falls back to an existing exported CA when Caddy is unavailable", async () => {
  const caddyCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    GLOBAL_CADDY_COMPOSE_FILENAME
  );
  await writeComposeFile(caddyCompose);

  const localCaPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-local-authority.crt"
  );
  await mkdir(dirname(localCaPath), { recursive: true });
  await writeFile(localCaPath, CURRENT_CA_PEM);

  execMockResponder = (cmd) => {
    if (cmd[0] === "docker" && cmd[1] === "info") {
      return { exitCode: 1, stdout: "", stderr: "down" };
    }
    if (
      cmd[0] === "security" &&
      cmd[1] === "find-certificate" &&
      cmd[4] === "/Library/Keychains/System.keychain"
    ) {
      return { exitCode: 0, stdout: CURRENT_CA_PEM, stderr: "" };
    }
    if (
      cmd[0] === "security" &&
      cmd[1] === "find-certificate" &&
      cmd[2] === "-a" &&
      cmd[3] === "-p"
    ) {
      return {
        exitCode: 0,
        stdout:
          "-----BEGIN CERTIFICATE-----\nSYSTEM\n-----END CERTIFICATE-----\n",
        stderr: "",
      };
    }
    return null;
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "trust"]);

  const bundlePath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-host-trust-bundle.pem"
  );
  const envScriptPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-host-trust-env.sh"
  );

  expect(code).toBe(0);
  expect(await Bun.file(bundlePath).text()).toContain(CURRENT_CA_PEM.trim());
  expect(await Bun.file(bundlePath).text()).toContain("SYSTEM");
  expect(await Bun.file(envScriptPath).text()).toContain("NODE_EXTRA_CA_CERTS");
  expect(runCalls).toEqual(
    expect.arrayContaining([
      ["launchctl", "setenv", "NODE_EXTRA_CA_CERTS", localCaPath],
      ["launchctl", "setenv", "SSL_CERT_FILE", bundlePath],
    ])
  );
  expect(runCalls).not.toEqual(
    expect.arrayContaining([expect.arrayContaining(["docker", "cp"])])
  );
});

test.each([
  { mode: "under --no-interactive", flag: ["--no-interactive"], tty: true },
  // HACK-1410: a TTY-less run with no opt-out resolves the same way.
  { mode: "without a TTY", flag: [], tty: false },
])("global trust proceeds $mode when sudo is passwordless (accept-default policy)", async ({
  flag,
  tty,
}) => {
  if (!tty) {
    stubNoTty();
  }
  const caddyCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    GLOBAL_CADDY_COMPOSE_FILENAME
  );
  await writeComposeFile(caddyCompose);

  const localCaPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-local-authority.crt"
  );
  await mkdir(dirname(localCaPath), { recursive: true });
  await writeFile(localCaPath, CURRENT_CA_PEM);

  execMockResponder = (cmd) => {
    if (
      cmd[0] === "docker" &&
      cmd[1] === "compose" &&
      cmd[2] === "-f" &&
      cmd[4] === "ps"
    ) {
      return { exitCode: 0, stdout: "caddy-123\n", stderr: "" };
    }
    if (cmd[0] === "sudo" && cmd[1] === "-n" && cmd[2] === "true") {
      return { exitCode: 0, stdout: "", stderr: "" };
    }
    if (
      cmd[0] === "security" &&
      cmd[1] === "find-certificate" &&
      cmd[4] === "/Library/Keychains/System.keychain"
    ) {
      // A same-name old root must not bypass installation of the current CA.
      const installed = runCalls.some((call) =>
        call.includes("add-trusted-cert")
      );
      return {
        exitCode: 0,
        stdout: installed ? CURRENT_CA_PEM : OLD_CA_PEM,
        stderr: "",
      };
    }
    if (
      cmd[0] === "security" &&
      cmd[1] === "find-certificate" &&
      cmd[2] === "-a" &&
      cmd[3] === "-p"
    ) {
      return {
        exitCode: 0,
        stdout:
          "-----BEGIN CERTIFICATE-----\nSYSTEM\n-----END CERTIFICATE-----\n",
        stderr: "",
      };
    }
    return null;
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "trust", ...flag]);

  const bundlePath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-host-trust-bundle.pem"
  );

  expect(code).toBe(0);
  // Non-interactive proceeds with the documented default (trust): the sudo
  // keychain install runs without ever calling clack's confirm prompt.
  expect(confirmCalls).toBe(0);
  expect(runCalls).toEqual(
    expect.arrayContaining([
      [
        "sudo",
        "security",
        "add-trusted-cert",
        "-d",
        "-r",
        "trustRoot",
        "-k",
        "/Library/Keychains/System.keychain",
        localCaPath,
      ],
    ])
  );
  expect(await Bun.file(bundlePath).text()).toContain(CURRENT_CA_PEM.trim());
});

test("global trust skips the keychain step under --no-interactive when sudo needs a password, but still writes host trust env", async () => {
  const caddyCompose = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    GLOBAL_CADDY_COMPOSE_FILENAME
  );
  await writeComposeFile(caddyCompose);

  const localCaPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-local-authority.crt"
  );
  await mkdir(dirname(localCaPath), { recursive: true });
  await writeFile(localCaPath, CURRENT_CA_PEM);

  execMockResponder = (cmd) => {
    if (
      cmd[0] === "docker" &&
      cmd[1] === "compose" &&
      cmd[2] === "-f" &&
      cmd[4] === "ps"
    ) {
      return { exitCode: 0, stdout: "caddy-123\n", stderr: "" };
    }
    if (cmd[0] === "sudo" && cmd[1] === "-n" && cmd[2] === "true") {
      // sudo would prompt for a password; there is no TTY to answer it.
      return {
        exitCode: 1,
        stdout: "",
        stderr: "sudo: a password is required",
      };
    }
    if (
      cmd[0] === "security" &&
      cmd[1] === "find-certificate" &&
      cmd[4] === "/Library/Keychains/System.keychain"
    ) {
      return { exitCode: 1, stdout: "", stderr: "" };
    }
    if (
      cmd[0] === "security" &&
      cmd[1] === "find-certificate" &&
      cmd[2] === "-a" &&
      cmd[3] === "-p"
    ) {
      return {
        exitCode: 0,
        stdout:
          "-----BEGIN CERTIFICATE-----\nSYSTEM\n-----END CERTIFICATE-----\n",
        stderr: "",
      };
    }
    return null;
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "trust", "--no-interactive"]);

  const bundlePath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-host-trust-bundle.pem"
  );
  const envScriptPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-host-trust-env.sh"
  );

  expect(code).toBe(0);
  // The sudo-gated keychain install never runs (would have blocked on a
  // password prompt), but host trust env (Bun/Node/curl/git) is still
  // prepared so non-interactive runs get CLI-tool trust.
  expect(runCalls).not.toEqual(
    expect.arrayContaining([
      expect.arrayContaining(["sudo", "security", "add-trusted-cert"]),
    ])
  );
  expect(await Bun.file(bundlePath).text()).toContain(CURRENT_CA_PEM.trim());
  expect(await Bun.file(bundlePath).text()).toContain("SYSTEM");
  expect(await Bun.file(envScriptPath).text()).toContain("NODE_EXTRA_CA_CERTS");
  expect(runCalls).toEqual(
    expect.arrayContaining([
      ["launchctl", "setenv", "NODE_EXTRA_CA_CERTS", localCaPath],
    ])
  );
});

test("global install still prepares host TLS env when keychain trust is declined", async () => {
  await prepareManagedTools(tempDir!);
  reachabilityByHost = {
    [DEFAULT_CADDY_IP]: true,
    [DEFAULT_HOST_DNS_IP]: true,
  };
  confirmResponder = () => false;

  const localCaPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-local-authority.crt"
  );
  await mkdir(dirname(localCaPath), { recursive: true });
  await writeFile(localCaPath, CURRENT_CA_PEM);

  execMockResponder = (cmd) => {
    if (
      cmd[0] === "docker" &&
      cmd[1] === "compose" &&
      cmd[2] === "-f" &&
      cmd[4] === "ps"
    ) {
      return { exitCode: 0, stdout: "caddy-123\n", stderr: "" };
    }
    if (
      cmd[0] === "security" &&
      cmd[1] === "find-certificate" &&
      cmd[2] === "-a" &&
      cmd[3] === "-p"
    ) {
      return {
        exitCode: 0,
        stdout:
          "-----BEGIN CERTIFICATE-----\nSYSTEM\n-----END CERTIFICATE-----\n",
        stderr: "",
      };
    }
    return null;
  };

  const { runCli } = await import("../src/cli/run.ts");
  const code = await runCli(["global", "install"]);

  const bundlePath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-host-trust-bundle.pem"
  );
  const envScriptPath = join(
    tempDir!,
    GLOBAL_HACK_DIR_NAME,
    GLOBAL_CADDY_DIR_NAME,
    "pki",
    "caddy-host-trust-env.sh"
  );

  expect(code).toBe(0);
  // Same contract as `global trust`: declining the System keychain step
  // (browser trust) must not block the Bun/Node/curl/git host trust env.
  expect(await Bun.file(bundlePath).text()).toContain(CURRENT_CA_PEM.trim());
  expect(await fileExists(envScriptPath)).toBe(true);
});

for (const invalidCase of [
  "malformed",
  "expired",
  "not-yet-valid",
  "second-cert",
  "garbage",
  "oversized",
] as const) {
  test(`global trust never installs an ${invalidCase} CA`, async () => {
    const caddyCompose = join(
      tempDir!,
      GLOBAL_HACK_DIR_NAME,
      GLOBAL_CADDY_DIR_NAME,
      GLOBAL_CADDY_COMPOSE_FILENAME
    );
    await writeComposeFile(caddyCompose);
    const localCaPath = join(
      tempDir!,
      GLOBAL_HACK_DIR_NAME,
      GLOBAL_CADDY_DIR_NAME,
      "pki",
      "caddy-local-authority.crt"
    );
    await mkdir(dirname(localCaPath), { recursive: true });
    const contents = {
      malformed: "not a certificate",
      expired: CURRENT_CA_PEM,
      "not-yet-valid": CURRENT_CA_PEM,
      "second-cert": CURRENT_CA_PEM + OLD_CA_PEM,
      garbage: `${CURRENT_CA_PEM}unreviewed trailing payload`,
      oversized: CURRENT_CA_PEM + " ".repeat(64 * 1024),
    };
    await writeFile(localCaPath, contents[invalidCase]);
    const certificate = new X509Certificate(CURRENT_CA_PEM);
    let now = Date.parse(certificate.validFrom) + 1000;
    if (invalidCase === "expired") {
      now = Date.parse(certificate.validTo) + 1000;
    }
    if (invalidCase === "not-yet-valid") {
      now = Date.parse(certificate.validFrom) - 1000;
    }
    const clock = spyOn(Date, "now").mockReturnValue(now);
    execMockResponder = (cmd) =>
      cmd[0] === "docker" && cmd.includes("ps")
        ? { exitCode: 0, stdout: "caddy-123\n", stderr: "" }
        : null;
    try {
      const { runCli } = await import("../src/cli/run.ts");
      expect(await runCli(["global", "trust", "--no-interactive"])).toBe(1);
      expect(
        await Bun.file(
          join(dirname(localCaPath), "caddy-host-trust-bundle.pem")
        ).exists()
      ).toBe(false);
      expect(
        await Bun.file(
          join(dirname(localCaPath), "caddy-host-trust-env.sh")
        ).exists()
      ).toBe(false);
      expect(runCalls.some((cmd) => cmd[0] === "launchctl")).toBe(false);
      expect(runCalls.some((cmd) => cmd.includes("add-trusted-cert"))).toBe(
        false
      );
      expect(execCalls.some((cmd) => cmd[0] === "sudo")).toBe(false);
    } finally {
      clock.mockRestore();
    }
  });
}

test("global DNS setup adds hack.local while retaining legacy and custom domains", async () => {
  await prepareManagedTools(tempDir!);
  const conf = join(tempDir!, "brew-prefix", "etc", "dnsmasq.conf");
  await mkdir(dirname(conf), { recursive: true });
  await writeFile(
    conf,
    `# user configuration\naddress=/.custom.test/192.0.2.42\naddress=/.hack/${DEFAULT_CADDY_IP}\naddress=/.hack.gy/${DEFAULT_CADDY_IP}\n`
  );
  reachabilityByHost = {
    [DEFAULT_CADDY_IP]: true,
    [DEFAULT_HOST_DNS_IP]: true,
  };
  const { runCli } = await import("../src/cli/run.ts");
  expect(await runCli(["global", "install"])).toBe(0);
  const updated = await readDnsmasqConf(tempDir!);
  expect(updated).toContain(
    "# user configuration\naddress=/.custom.test/192.0.2.42"
  );
  for (const domain of ["hack", "hack.local", "hack.gy"]) {
    expect(
      updated.split(`address=/.${domain}/${DEFAULT_CADDY_IP}`)
    ).toHaveLength(2);
  }
});

test("global DNS setup adds a configured default domain alongside built-in roots", async () => {
  await prepareManagedTools(tempDir!);
  await writeFile(
    join(tempDir!, GLOBAL_HACK_DIR_NAME, "hack.config.json"),
    JSON.stringify({ default_domain: "project.example.test" })
  );
  reachabilityByHost = {
    [DEFAULT_CADDY_IP]: true,
    [DEFAULT_HOST_DNS_IP]: true,
  };
  const { runCli } = await import("../src/cli/run.ts");
  expect(await runCli(["global", "install"])).toBe(0);
  const conf = await readDnsmasqConf(tempDir!);
  for (const domain of [
    "hack",
    "hack.local",
    "hack.gy",
    "project.example.test",
  ]) {
    expect(conf).toContain(`address=/.${domain}/${DEFAULT_CADDY_IP}`);
  }
  const corefile = await Bun.file(
    join(
      tempDir!,
      GLOBAL_HACK_DIR_NAME,
      GLOBAL_CADDY_DIR_NAME,
      GLOBAL_COREDNS_FILENAME
    )
  ).text();
  expect(corefile).toContain("(.*)\\.project\\.example\\.test\\.?)$");
  expect(
    runCalls.some((cmd) =>
      cmd.some((arg) => arg.endsWith("> /etc/resolver/project.example.test"))
    )
  ).toBe(true);
});

test("global DNS setup refuses a foreign custom-domain claim before rewriting dnsmasq", async () => {
  await prepareManagedTools(tempDir!);
  await writeFile(
    join(tempDir!, GLOBAL_HACK_DIR_NAME, "hack.config.json"),
    JSON.stringify({ default_domain: "project.example.test" })
  );
  const confPath = join(tempDir!, "brew-prefix", "etc", "dnsmasq.conf");
  await mkdir(dirname(confPath), { recursive: true });
  const original = "# foreign\naddress=/.project.example.test/192.0.2.42\n";
  await writeFile(confPath, original);
  reachabilityByHost = {
    [DEFAULT_CADDY_IP]: true,
    [DEFAULT_HOST_DNS_IP]: true,
  };
  const { runCli } = await import("../src/cli/run.ts");
  expect(await runCli(["global", "install"])).not.toBe(0);
  expect(await readDnsmasqConf(tempDir!)).toBe(original);
  expect(runCalls.some((cmd) => cmd[0] === "docker")).toBe(false);
});

test("native global install refuses before touching the Docker global stack", async () => {
  const previousBackend = process.env.HACK_RUNTIME_BACKEND;
  const previousBinary = process.env.HACK_NATIVE_BINARY;
  const previousNativeHome = process.env.HACK_NATIVE_HOME;
  process.env.HACK_RUNTIME_BACKEND = "native";
  process.env.HACK_NATIVE_BINARY = "/nonexistent/hack-native";
  process.env.HACK_NATIVE_HOME = "/nonexistent/native-home";
  try {
    const { runCli } = await import("../src/cli/run.ts");
    expect(await runCli(["global", "install"])).toBe(1);
    expect(runCalls).toHaveLength(0);
    expect(execCalls).toHaveLength(0);
  } finally {
    restoreEnv("HACK_RUNTIME_BACKEND", previousBackend);
    restoreEnv("HACK_NATIVE_BINARY", previousBinary);
    restoreEnv("HACK_NATIVE_HOME", previousNativeHome);
  }
});

test("global install re-run batches older Hack-rendered files into one confirmation prompt and restarts dnsmasq once", async () => {
  await prepareManagedTools(tempDir!);
  process.env.HACK_DAEMON_AUTOSTART_DISABLE = "1";
  const hackDir = join(tempDir!, GLOBAL_HACK_DIR_NAME);
  const caddyDir = join(hackDir, GLOBAL_CADDY_DIR_NAME);
  const schemasDir = join(hackDir, "schemas");
  await mkdir(caddyDir, { recursive: true });
  await mkdir(schemasDir, { recursive: true });

  const olderCorefile = [
    ".:53 {",
    "  template IN A {",
    "    match (^|.*\\.)hack\\.?$",
    '    answer "{{ .Name }} 60 IN A 172.30.0.2"',
    "    fallthrough",
    "  }",
    "  forward . 127.0.0.11",
    "  cache 30",
    "}",
    "",
  ].join("\n");
  const olderConfigSchema = `${JSON.stringify(
    {
      $schema: "https://json-schema.org/draft/2020-12/schema",
      title: "hack.config.json",
      type: "object",
      additionalProperties: true,
      properties: { name: { type: "string" } },
    },
    null,
    2
  )}\n`;
  const olderEnvSchema = `${JSON.stringify(
    {
      $schema: "https://json-schema.org/draft/2020-12/schema",
      title: "hack.env.json",
      type: "object",
      additionalProperties: true,
      properties: {},
    },
    null,
    2
  )}\n`;

  await writeFile(join(caddyDir, GLOBAL_COREDNS_FILENAME), olderCorefile);
  await writeFile(
    join(schemasDir, "hack.config.schema.json"),
    olderConfigSchema
  );
  await writeFile(join(schemasDir, "hack.env.schema.json"), olderEnvSchema);

  // Skip resolver/recovery prompts by pre-populating resolvers and helper/sudoers,
  // and decline keychain/launchd prompts so we can count prompts cleanly.
  for (const domain of ["hack", "hack.local", "hack.gy"]) {
    pathExistsOverrides.set(`/etc/resolver/${domain}`, true);
  }
  pathExistsOverrides.set("/etc/sudoers.d/dance.hack-dns-recovery", true);
  const timeline: string[] = [];
  execMockResponder = (argv) => {
    if (argv[0] === "brew" && argv[1] === "services" && argv[2] === "list") {
      return { exitCode: 0, stdout: "dnsmasq stopped root\n", stderr: "" };
    }
    if (argv.includes("nslookup")) {
      timeline.push("nslookup");
    }
    return null;
  };
  const previousRunResponder = runResponder;
  runResponder = (argv) => {
    if (argv[0] === "sudo" && argv.includes("dnsmasq")) {
      timeline.push("dnsmasq-restart");
    }
    return previousRunResponder ? previousRunResponder(argv) : 0;
  };
  reachabilityByHost = {
    [DEFAULT_CADDY_IP]: true,
    [DEFAULT_HOST_DNS_IP]: true,
  };
  confirmResponder = () => true;

  try {
    const { runCli } = await import("../src/cli/run.ts");
    expect(await runCli(["global", "install"])).toBe(0);
  } finally {
    runResponder = previousRunResponder;
  }

  // All three older Hack files are updated, backed up, and covered by 1 batched prompt
  // (plus the 3 built-in resolver prompts, rather than 3 separate per-file prompts).
  const updatedCorefile = await Bun.file(
    join(caddyDir, GLOBAL_COREDNS_FILENAME)
  ).text();
  expect(updatedCorefile).not.toBe(olderCorefile);
  expect(updatedCorefile).toContain("rewrite name regex");

  const { readdir } = await import("node:fs/promises");
  const caddyEntries = await readdir(caddyDir);
  expect(
    caddyEntries.some((name) =>
      name.startsWith(`${GLOBAL_COREDNS_FILENAME}.bak-`)
    )
  ).toBe(true);
  const schemaEntries = await readdir(schemasDir);
  expect(
    schemaEntries.some((name) =>
      name.startsWith("hack.config.schema.json.bak-")
    )
  ).toBe(true);
  expect(
    schemaEntries.some((name) => name.startsWith("hack.env.schema.json.bak-"))
  ).toBe(true);

  // Confirm count: 1 batched older-hack prompt + 3 resolver prompts = 4
  // (would have been 6 with per-file prompts).
  expect(confirmCalls).toBe(4);

  // dnsmasq restart runs once across the whole install flow, not twice.
  const dnsmasqRestartCalls = runCalls.filter(
    (argv) => argv[0] === "sudo" && argv.includes("dnsmasq")
  );
  expect(dnsmasqRestartCalls).toHaveLength(1);

  // The proxy DNS check runs strictly after dnsmasq is restarted, never before.
  const restartIndex = timeline.indexOf("dnsmasq-restart");
  const firstNslookupIndex = timeline.indexOf("nslookup");
  expect(restartIndex).toBeGreaterThanOrEqual(0);
  expect(firstNslookupIndex).toBeGreaterThan(restartIndex);
});

test("global install logs one line and still verifies proxy routes without host-DNS lookup when resolvers are missing and declined", async () => {
  await prepareManagedTools(tempDir!);
  process.env.HACK_DAEMON_AUTOSTART_DISABLE = "1";
  pathExistsOverrides.set("/etc/sudoers.d/dance.hack-dns-recovery", true);
  for (const domain of ["hack", "hack.local", "hack.gy"]) {
    readTextFileOverrides.set(`/etc/resolver/${domain}`, null);
  }
  reachabilityByHost = {
    [DEFAULT_CADDY_IP]: true,
    [DEFAULT_HOST_DNS_IP]: true,
  };
  confirmResponder = () => false;

  const timeline: string[] = [];
  execMockResponder = (argv) => {
    if (argv.includes("nslookup")) {
      timeline.push("nslookup");
    }
    return null;
  };
  const previousRunResponder = runResponder;
  runResponder = (argv) => {
    if (argv[0] === "sudo" && argv.includes("dnsmasq")) {
      timeline.push("dnsmasq-restart");
    }
    return previousRunResponder ? previousRunResponder(argv) : 0;
  };

  let output = "";
  const errSpy = spyOn(process.stderr, "write").mockImplementation((chunk) => {
    output += typeof chunk === "string" ? chunk : chunk.toString();
    return true;
  });
  const outSpy = spyOn(process.stdout, "write").mockImplementation((chunk) => {
    output += typeof chunk === "string" ? chunk : chunk.toString();
    return true;
  });

  try {
    const { runCli } = await import("../src/cli/run.ts");
    expect(await runCli(["global", "install"])).toBe(0);
  } finally {
    runResponder = previousRunResponder;
    errSpy.mockRestore();
    outSpy.mockRestore();
  }

  expect(output).toContain(
    "Host DNS was not configured in this run; verifying proxy routes without host-DNS lookup."
  );
  expect(output).not.toContain("has no address on this machine yet");
  const restartIndex = timeline.indexOf("dnsmasq-restart");
  const firstNslookupIndex = timeline.indexOf("nslookup");
  expect(restartIndex).toBeGreaterThanOrEqual(0);
  expect(firstNslookupIndex).toBeGreaterThan(restartIndex);
});

test("non-interactive global install keeps existing /etc/resolver files and still runs full post-DNS route verification", async () => {
  await prepareManagedTools(tempDir!);
  process.env.HACK_DAEMON_AUTOSTART_DISABLE = "1";
  process.env.HACK_NO_INTERACTIVE = "1";
  resetNoInteractiveFlagForTests();
  pathExistsOverrides.set("/etc/sudoers.d/dance.hack-dns-recovery", true);
  for (const domain of ["hack", "hack.local", "hack.gy"]) {
    readTextFileOverrides.set(
      `/etc/resolver/${domain}`,
      "nameserver 127.0.0.1\n"
    );
  }
  reachabilityByHost = {
    [DEFAULT_CADDY_IP]: true,
    [DEFAULT_HOST_DNS_IP]: true,
  };

  const timeline: string[] = [];
  execMockResponder = (argv) => {
    if (argv.includes("nslookup")) {
      timeline.push("nslookup");
    }
    return null;
  };
  const previousRunResponder = runResponder;
  runResponder = (argv) => {
    if (argv[0] === "sudo" && argv.includes("dnsmasq")) {
      timeline.push("dnsmasq-restart");
    }
    return previousRunResponder ? previousRunResponder(argv) : 0;
  };

  let output = "";
  const errSpy = spyOn(process.stderr, "write").mockImplementation((chunk) => {
    output += typeof chunk === "string" ? chunk : chunk.toString();
    return true;
  });
  const outSpy = spyOn(process.stdout, "write").mockImplementation((chunk) => {
    output += typeof chunk === "string" ? chunk : chunk.toString();
    return true;
  });

  try {
    const { runCli } = await import("../src/cli/run.ts");
    expect(await runCli(["global", "install"])).toBe(0);
  } finally {
    runResponder = previousRunResponder;
    errSpy.mockRestore();
    outSpy.mockRestore();
  }

  expect(output).toContain("Kept existing /etc/resolver/hack");
  expect(output).not.toContain("Host DNS was not configured in this run");
  const restartIndex = timeline.indexOf("dnsmasq-restart");
  const firstNslookupIndex = timeline.indexOf("nslookup");
  expect(restartIndex).toBeGreaterThanOrEqual(0);
  expect(firstNslookupIndex).toBeGreaterThan(restartIndex);
});

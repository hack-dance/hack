import { stat } from "node:fs/promises";
import { resolve } from "node:path";
import type { CliContext, CommandArgs } from "../cli/command.ts";
import {
  CliUsageError,
  defineCommand,
  defineOption,
  withHandler,
} from "../cli/command.ts";
import { optPath, optProject } from "../cli/options.ts";
import {
  GLOBAL_CLOUDFLARE_DIR_NAME,
  HACK_PROJECT_DIR_PRIMARY,
} from "../constants.ts";
import type { GatewayAuditEntry } from "../control-plane/extensions/gateway/audit.ts";
import type { GatewayProject } from "../control-plane/extensions/gateway/config.ts";
import { resolveGatewayConfig } from "../control-plane/extensions/gateway/config.ts";
import { listGatewayTokensForStatus } from "../control-plane/extensions/gateway/tokens.ts";
import type { ControlPlaneConfig } from "../control-plane/sdk/config.ts";
import { readControlPlaneConfig } from "../control-plane/sdk/config.ts";
import { requestDaemonJson } from "../daemon/client.ts";
import { resolveDaemonPaths } from "../daemon/paths.ts";
import { isProcessRunning } from "../daemon/process.ts";
import type { DaemonStatus } from "../daemon/status.ts";
import { readDaemonStatus } from "../daemon/status.ts";
import { hackReexecEnvironment } from "../lib/child-environment.ts";
import {
  resolveGlobalConfigPath,
  resolveGlobalHackDir,
} from "../lib/config-paths.ts";
import { pathExists, readTextFile } from "../lib/fs.ts";
import { getString, isRecord } from "../lib/guards.ts";
import { resolveHackInvocation } from "../lib/hack-cli.ts";
import { canPrompt } from "../lib/interactivity.ts";
import type { ProjectContext } from "../lib/project.ts";
import {
  defaultProjectSlugFromPath,
  findProjectContext,
  readProjectConfig,
  sanitizeProjectSlug,
} from "../lib/project.ts";
import {
  resolveRegisteredProjectByName,
  upsertProjectRegistration,
} from "../lib/projects-registry.ts";
import { display } from "../ui/display.ts";
import { logger } from "../ui/logger.ts";
import { confirmPrompt } from "../ui/prompts.ts";
import {
  buildGatewayQrPayload,
  buildSshQrPayload,
  renderQrPayload,
} from "../ui/qr.ts";

const remoteOptions = [optPath, optProject] as const;

const optGatewayUrl = defineOption({
  name: "gatewayUrl",
  type: "string",
  long: "--gateway-url",
  valueHint: "<url>",
  description: "Gateway base URL to embed in QR output",
} as const);

const optToken = defineOption({
  name: "token",
  type: "string",
  long: "--token",
  valueHint: "<token>",
  description: "Gateway token to embed in QR output",
} as const);

const optSsh = defineOption({
  name: "ssh",
  type: "boolean",
  long: "--ssh",
  description: "Emit an SSH QR payload instead of a gateway payload",
} as const);

const optSshHost = defineOption({
  name: "sshHost",
  type: "string",
  long: "--ssh-host",
  valueHint: "<host>",
  description: "SSH host for QR payload (required with --ssh)",
} as const);

const optSshUser = defineOption({
  name: "sshUser",
  type: "string",
  long: "--ssh-user",
  valueHint: "<user>",
  description: "SSH user for QR payload (defaults to $USER)",
} as const);

const optSshPort = defineOption({
  name: "sshPort",
  type: "number",
  long: "--ssh-port",
  valueHint: "<port>",
  description: "SSH port for QR payload (defaults to 22)",
} as const);

const optYes = defineOption({
  name: "yes",
  type: "boolean",
  long: "--yes",
  description: "Skip confirmation before printing sensitive QR payloads",
} as const);

const optQr = defineOption({
  name: "qr",
  type: "boolean",
  long: "--qr",
  description: "Force QR output after setup (default)",
} as const);

const optNoQr = defineOption({
  name: "noQr",
  type: "boolean",
  long: "--no-qr",
  description: "Skip QR output after setup",
} as const);

const qrOptions = [
  optPath,
  optProject,
  optGatewayUrl,
  optToken,
  optSsh,
  optSshHost,
  optSshUser,
  optSshPort,
  optYes,
] as const;

const setupOptions = [optPath, optProject, optQr, optNoQr, optYes] as const;

const remoteSpec = defineCommand({
  name: "remote",
  summary: "Unsupported: guided remote access and gateway helpers",
  group: "Beta",
  options: remoteOptions,
  positionals: [],
  subcommands: [],
} as const);

const setupSpec = defineCommand({
  name: "setup",
  summary: "Run the guided gateway setup",
  group: "Beta",
  options: setupOptions,
  positionals: [],
  subcommands: [],
} as const);

const statusSpec = defineCommand({
  name: "status",
  summary: "Show remote/gateway status",
  group: "Beta",
  options: remoteOptions,
  positionals: [],
  subcommands: [],
} as const);

const monitorSpec = defineCommand({
  name: "monitor",
  summary: "Open a remote status TUI",
  group: "Beta",
  options: remoteOptions,
  positionals: [],
  subcommands: [],
} as const);

const qrSpec = defineCommand({
  name: "qr",
  summary: "Print a QR payload for remote access",
  group: "Beta",
  options: qrOptions,
  positionals: [],
  subcommands: [],
} as const);

type RemoteArgs = CommandArgs<typeof remoteOptions, readonly []>;
type RemoteQrArgs = CommandArgs<typeof qrOptions, readonly []>;
type RemoteSetupArgs = CommandArgs<typeof setupOptions, readonly []>;

export const remoteCommand = withHandler(
  defineCommand({
    ...remoteSpec,
    subcommands: [
      withHandler(setupSpec, handleRemoteSetup),
      withHandler(statusSpec, handleRemoteStatus),
      withHandler(monitorSpec, handleRemoteMonitor),
      withHandler(qrSpec, handleRemoteQr),
    ],
  } as const),
  handleRemoteDefault
);

async function handleRemoteDefault({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: RemoteArgs;
}): Promise<number> {
  const resolved = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });

  const status = await renderRemoteStatus({ project: resolved });

  if (!status.projectGatewayEnabled) {
    if (!canPrompt()) {
      logger.info({
        message:
          "Run `hack remote setup` to enable the gateway for this project.",
      });
      return 1;
    }

    const confirmed = await confirmPrompt({
      prompt: "Gateway not enabled for this project. Run setup now?",
      default: true,
    });
    if (!(confirmed.ok && confirmed.value)) {
      return 1;
    }
    const exitCode = await runGatewaySetup({
      cwd: ctx.cwd,
      pathOpt: args.options.path,
      projectOpt: args.options.project,
    });
    if (exitCode !== 0) {
      return exitCode;
    }
    await renderRemoteStatus({ project: resolved });
  }

  return 0;
}

async function handleRemoteSetup({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: RemoteSetupArgs;
}): Promise<number> {
  await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  return await runGatewaySetup({
    cwd: ctx.cwd,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
    qr: args.options.qr === true,
    noQr: args.options.noQr === true,
    yes: args.options.yes === true,
  });
}

async function handleRemoteStatus({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: RemoteArgs;
}): Promise<number> {
  const resolved = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  await renderRemoteStatus({ project: resolved });
  return 0;
}

async function handleRemoteMonitor({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: RemoteArgs;
}): Promise<number> {
  const resolved = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });
  return await runRemoteMonitor({ project: resolved });
}

async function handleRemoteQr({
  ctx,
  args,
}: {
  readonly ctx: CliContext;
  readonly args: RemoteQrArgs;
}): Promise<number> {
  const resolved = await resolveProjectForArgs({
    ctx,
    pathOpt: args.options.path,
    projectOpt: args.options.project,
  });

  if (args.options.ssh) {
    const host = (args.options.sshHost ?? "").trim();
    if (!host) {
      logger.error({ message: "Missing --ssh-host for SSH QR." });
      return 1;
    }

    const user = (args.options.sshUser ?? process.env.USER ?? "").trim();
    const port = args.options.sshPort;
    const payload = buildSshQrPayload({
      host,
      user: user.length > 0 ? user : undefined,
      port: typeof port === "number" ? port : undefined,
    });

    await renderQrPayload({
      label: "SSH",
      payload,
      sensitive: false,
      yes: args.options.yes === true,
    });
    return 0;
  }

  const token = (
    args.options.token ??
    process.env.HACK_GATEWAY_TOKEN ??
    ""
  ).trim();
  if (!token) {
    logger.error({
      message: "Missing gateway token. Set HACK_GATEWAY_TOKEN or pass --token.",
    });
    return 1;
  }

  const cloudflareStatus = await resolveCloudflareStatus({
    controlPlaneConfig: (await readControlPlaneConfig({})).config,
  });

  const gatewayUrl = await resolveGatewayUrl({
    override: args.options.gatewayUrl,
    cloudflareHostname: cloudflareStatus.hostname,
  });

  const payload = buildGatewayQrPayload({
    baseUrl: gatewayUrl,
    token,
    projectId: resolved.projectId,
  });

  const ok = await renderQrPayload({
    label: "Gateway",
    payload,
    sensitive: true,
    yes: args.options.yes === true,
  });
  return ok ? 0 : 1;
}

type ResolvedProject = {
  readonly project: ProjectContext;
  readonly projectName: string;
  readonly projectId?: string;
};

async function resolveProjectForArgs(opts: {
  readonly ctx: CliContext;
  readonly pathOpt?: string;
  readonly projectOpt?: string;
}): Promise<ResolvedProject> {
  if (opts.pathOpt && opts.projectOpt) {
    throw new CliUsageError("Use either --path or --project (not both).");
  }

  if (opts.projectOpt) {
    const name = sanitizeProjectSlug(opts.projectOpt);
    if (name.length === 0) {
      throw new CliUsageError("Invalid --project value.");
    }
    const fromRegistry = await resolveRegisteredProjectByName({ name });
    if (!fromRegistry) {
      throw new CliUsageError(
        `Unknown project "${name}". Run 'hack init' in that repo (or run 'hack projects' to see registered projects).`
      );
    }
    return await resolveProjectIdentity({ project: fromRegistry });
  }

  const startDir = opts.pathOpt
    ? resolve(opts.ctx.cwd, opts.pathOpt)
    : opts.ctx.cwd;
  const project = await findProjectContext(startDir);
  if (!project) {
    throw new Error(
      `No ${HACK_PROJECT_DIR_PRIMARY}/ (or legacy .dev/) found. Run: hack init`
    );
  }
  return await resolveProjectIdentity({ project });
}

async function resolveProjectIdentity(opts: {
  readonly project: ProjectContext;
}): Promise<ResolvedProject> {
  const cfg = await readProjectConfig(opts.project);
  const defaultName = defaultProjectSlugFromPath(opts.project.projectRoot);
  const projectName = (cfg.name ?? "").trim() || defaultName;

  const outcome = await upsertProjectRegistration({ project: opts.project });
  if (outcome.status === "conflict") {
    return { project: opts.project, projectName };
  }

  return {
    project: opts.project,
    projectId: outcome.project.id,
    projectName: outcome.project.name,
  };
}

type RemoteStatus = {
  readonly projectGatewayEnabled: boolean;
};

type TokenSummary = {
  readonly active: number;
  readonly revoked: number;
  readonly write: number;
  readonly read: number;
};

type RemoteStatusSnapshot = {
  readonly project: ResolvedProject;
  readonly projectGatewayEnabled: boolean;
  readonly gatewayEnabled: boolean;
  readonly gatewayConfig: ControlPlaneConfig["gateway"];
  readonly gatewayProjects: readonly GatewayProject[];
  readonly gatewayUrl: string;
  readonly daemonStatus: DaemonStatus;
  readonly streamsActive?: number;
  readonly cloudflare: CloudflareStatus;
  readonly tokens: TokenSummary;
  /** Why the token store is not used (HACK-2142), else null. */
  readonly tokenStoreWarning: string | null;
  readonly globalConfigExists: boolean;
};

async function collectRemoteStatusSnapshot(opts: {
  readonly project: ResolvedProject;
}): Promise<RemoteStatusSnapshot> {
  const projectConfig = await readControlPlaneConfig({
    projectDir: opts.project.project.projectDir,
  });
  const projectGatewayEnabled = projectConfig.config.gateway.enabled;

  const gatewayResolution = await resolveGatewayConfig();
  const gatewayEnabled = gatewayResolution.config.enabled;
  const gatewayUrl = buildGatewayUrl({
    bind: gatewayResolution.config.bind,
    port: gatewayResolution.config.port,
  });

  const globalConfigPath = resolveGlobalConfigPath();
  const globalConfigExists = await pathExists(globalConfigPath);

  const daemonPaths = resolveDaemonPaths({});
  const daemonStatus = await readDaemonStatus({ paths: daemonPaths });

  const { tokens: tokenRecords, untrusted: tokenStoreWarning } =
    await listGatewayTokensForStatus({ rootDir: daemonPaths.root });
  const activeTokens = tokenRecords.filter((token) => !token.revokedAt);
  const revokedTokens = tokenRecords.filter((token) => token.revokedAt);
  const writeTokens = activeTokens.filter((token) => token.scope === "write");
  const readTokens = activeTokens.filter((token) => token.scope === "read");

  let streamsActive: number | undefined;
  if (daemonStatus.running) {
    const metrics = await requestDaemonJson({ path: "/v1/metrics" });
    const raw = metrics?.ok ? metrics.json?.streams_active : undefined;
    if (typeof raw === "number") {
      streamsActive = raw;
    }
  }

  const cloudflareStatus = await resolveCloudflareStatus({
    controlPlaneConfig: (await readControlPlaneConfig({})).config,
  });

  return {
    project: opts.project,
    projectGatewayEnabled,
    gatewayEnabled,
    gatewayConfig: gatewayResolution.config,
    gatewayProjects: gatewayResolution.enabledProjects,
    gatewayUrl,
    daemonStatus,
    tokens: {
      active: activeTokens.length,
      revoked: revokedTokens.length,
      write: writeTokens.length,
      read: readTokens.length,
    },
    tokenStoreWarning,
    globalConfigExists,
    ...(streamsActive !== undefined ? { streamsActive } : {}),
    cloudflare: cloudflareStatus,
  };
}

function buildRemoteStatusEntries(opts: {
  readonly snapshot: RemoteStatusSnapshot;
}): Array<readonly [string, string | number | boolean]> {
  const snapshot = opts.snapshot;
  const entries: Array<readonly [string, string | number | boolean]> = [
    [
      "project",
      `${snapshot.project.projectName}${snapshot.project.projectId ? ` (${snapshot.project.projectId})` : ""}`,
    ],
    ["project_dir", snapshot.project.project.projectDir],
    ["project_gateway_enabled", snapshot.projectGatewayEnabled],
    ["gateway_enabled", snapshot.gatewayEnabled],
    ["gateway_config_path", resolveGlobalConfigPath()],
    ["gateway_config_exists", snapshot.globalConfigExists],
    ["gateway_projects_enabled", snapshot.gatewayProjects.length],
    ["gateway_url", snapshot.gatewayUrl],
    ["gateway_bind", snapshot.gatewayConfig.bind],
    ["gateway_port", snapshot.gatewayConfig.port],
    ["allow_writes", snapshot.gatewayConfig.allowWrites],
    ["tokens_active", snapshot.tokens.active],
    ["tokens_revoked", snapshot.tokens.revoked],
    ["tokens_write", snapshot.tokens.write],
    ["tokens_read", snapshot.tokens.read],
    ...(snapshot.tokenStoreWarning === null
      ? []
      : [["token_store_warning", snapshot.tokenStoreWarning] as const]),
    [
      "hackd_running",
      snapshot.daemonStatus.running
        ? `true (pid ${snapshot.daemonStatus.pid ?? "unknown"})`
        : "false",
    ],
  ];

  if (snapshot.gatewayProjects.length > 0) {
    const projects = snapshot.gatewayProjects.map(
      (project) => `${project.projectName} (${project.projectId})`
    );
    entries.push(["gateway_projects", projects.join(", ")]);
  }

  if (snapshot.streamsActive !== undefined) {
    entries.push(["streams_active", snapshot.streamsActive]);
  }

  const cloudflareStatus = snapshot.cloudflare;
  const hasCloudflareConfig =
    cloudflareStatus.enabled ||
    cloudflareStatus.hostname ||
    cloudflareStatus.tunnel ||
    cloudflareStatus.origin ||
    cloudflareStatus.running !== undefined;

  if (hasCloudflareConfig) {
    entries.push(["cloudflare_enabled", cloudflareStatus.enabled]);
    if (cloudflareStatus.hostname) {
      entries.push(["cloudflare_hostname", cloudflareStatus.hostname]);
      entries.push(["cloudflare_url", `https://${cloudflareStatus.hostname}`]);
    }
    if (cloudflareStatus.tunnel) {
      entries.push(["cloudflare_tunnel", cloudflareStatus.tunnel]);
    }
    if (cloudflareStatus.origin) {
      entries.push(["cloudflare_origin", cloudflareStatus.origin]);
    }
    if (cloudflareStatus.running !== undefined) {
      entries.push([
        "cloudflared_running",
        cloudflareStatus.running
          ? `true (pid ${cloudflareStatus.pid ?? "unknown"})`
          : "false",
      ]);
    }
  }

  return entries;
}

async function renderRemoteStatus(opts: {
  readonly project: ResolvedProject;
}): Promise<RemoteStatus> {
  const snapshot = await collectRemoteStatusSnapshot({ project: opts.project });
  const entries = buildRemoteStatusEntries({ snapshot });

  await display.kv({
    title: "Remote status",
    entries,
  });

  if (!snapshot.globalConfigExists) {
    await display.panel({
      title: "Global config",
      tone: "warn",
      lines: [
        "Global control plane config not found.",
        `Run: hack config set --global 'controlPlane.gateway.bind' '${snapshot.gatewayConfig.bind}'`,
      ],
    });
  }

  if (!snapshot.projectGatewayEnabled) {
    await display.panel({
      title: "Next step",
      tone: "warn",
      lines: [
        "Gateway not enabled for this project.",
        "Run: hack remote setup",
      ],
    });
  }

  if (snapshot.projectGatewayEnabled && !snapshot.daemonStatus.running) {
    await display.panel({
      title: "Daemon",
      tone: "warn",
      lines: ["hackd is not running.", "Run: hack daemon start"],
    });
  }

  if (snapshot.gatewayEnabled && !snapshot.gatewayConfig.allowWrites) {
    await display.panel({
      title: "Writes disabled",
      tone: "info",
      lines: [
        "Shells and job creation require allowWrites + a write token.",
        "Run: hack gateway setup",
        "Or: hack config set --global 'controlPlane.gateway.allowWrites' true && hack daemon stop && hack daemon start",
      ],
    });
  }

  const cloudflareStatus = snapshot.cloudflare;
  if (cloudflareStatus.enabled && !cloudflareStatus.hostname) {
    await display.panel({
      title: "Cloudflare",
      tone: "warn",
      lines: [
        "Cloudflare enabled but no hostname configured.",
        "Set:",
        "  hack config set --global 'controlPlane.extensions[\"dance.hack.cloudflare\"].config.hostname' gateway.example.com",
      ],
    });
  }

  if (
    cloudflareStatus.enabled &&
    cloudflareStatus.hostname &&
    cloudflareStatus.running === false
  ) {
    await display.panel({
      title: "Cloudflare",
      tone: "warn",
      lines: [
        "cloudflared is not running.",
        "Run: hack x cloudflare tunnel-start",
      ],
    });
  }

  if (
    cloudflareStatus.enabled &&
    cloudflareStatus.hostname &&
    cloudflareStatus.running === undefined
  ) {
    await display.panel({
      title: "Cloudflare",
      tone: "info",
      lines: [
        "cloudflared status unknown (no pid file).",
        "Run: hack x cloudflare tunnel-start",
      ],
    });
  }

  await display.panel({
    title: "Tokens",
    tone: "info",
    lines: [
      `Active: ${snapshot.tokens.active} (write ${snapshot.tokens.write}, read ${snapshot.tokens.read})`,
      `Revoked: ${snapshot.tokens.revoked}`,
      ...(snapshot.tokenStoreWarning === null
        ? []
        : [`Token store not used: ${snapshot.tokenStoreWarning}`]),
      "Export token: HACK_GATEWAY_TOKEN=...",
      "Create token: hack x gateway token-create --scope write",
      "List tokens: hack x gateway token-list",
      "Revoke token: hack x gateway token-revoke <token-id>",
    ],
  });

  return { projectGatewayEnabled: snapshot.projectGatewayEnabled };
}

async function runGatewaySetup(opts: {
  readonly cwd: string;
  readonly pathOpt?: string;
  readonly projectOpt?: string;
  readonly qr?: boolean;
  readonly noQr?: boolean;
  readonly yes?: boolean;
}): Promise<number> {
  const invocation = await resolveHackInvocation();
  const argv: string[] = ["gateway", "setup"];
  if (opts.pathOpt) {
    argv.push("--path", opts.pathOpt);
  }
  if (opts.projectOpt) {
    argv.push("--project", opts.projectOpt);
  }
  if (opts.qr) {
    argv.push("--qr");
  }
  if (opts.noQr) {
    argv.push("--no-qr");
  }
  if (opts.yes) {
    argv.push("--yes");
  }

  const proc = Bun.spawn([invocation.bin, ...invocation.args, ...argv], {
    env: hackReexecEnvironment(),
    stdin: "inherit",
    stdout: "inherit",
    stderr: "inherit",
    cwd: opts.cwd,
  });
  return await proc.exited;
}

function buildGatewayUrl(opts: {
  readonly bind: string;
  readonly port: number;
}): string {
  const host = opts.bind.includes(":") ? `[${opts.bind}]` : opts.bind;
  return `http://${host}:${opts.port}`;
}

async function resolveGatewayUrl(opts: {
  readonly override?: string;
  readonly cloudflareHostname?: string;
}): Promise<string> {
  const explicit = (opts.override ?? "").trim();
  if (explicit) {
    return explicit;
  }

  const env = (process.env.HACK_GATEWAY_URL ?? "").trim();
  if (env) {
    return env;
  }

  const hostname = (opts.cloudflareHostname ?? "").trim();
  if (hostname) {
    return `https://${hostname}`;
  }

  const gatewayResolution = await resolveGatewayConfig();
  return buildGatewayUrl({
    bind: gatewayResolution.config.bind,
    port: gatewayResolution.config.port,
  });
}

type CloudflareStatus = {
  readonly enabled: boolean;
  readonly hostname?: string;
  readonly tunnel?: string;
  readonly origin?: string;
  readonly running?: boolean;
  readonly pid?: number;
};

async function resolveCloudflareStatus(opts: {
  readonly controlPlaneConfig: ControlPlaneConfig;
}): Promise<CloudflareStatus> {
  const extension = opts.controlPlaneConfig.extensions["dance.hack.cloudflare"];
  const enabled = extension?.enabled ?? false;
  const config = extension?.config ?? {};
  const hostname = getString(config, "hostname");
  const tunnel = getString(config, "tunnel");
  const origin = getString(config, "origin");

  const pid = await readCloudflaredPid();
  const running = pid ? isProcessRunning({ pid }) : undefined;

  return {
    enabled,
    ...(hostname ? { hostname } : {}),
    ...(tunnel ? { tunnel } : {}),
    ...(origin ? { origin } : {}),
    ...(pid ? { pid } : {}),
    ...(running !== undefined ? { running } : {}),
  };
}

async function readCloudflaredPid(): Promise<number | null> {
  const pidPath = resolve(
    resolveGlobalHackDir(),
    GLOBAL_CLOUDFLARE_DIR_NAME,
    "cloudflared.pid"
  );
  const text = await readTextFile(pidPath);
  if (!text) {
    return null;
  }
  const parsed = Number.parseInt(text.trim(), 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
}

type AuditTailState = {
  offset: number;
  buffer: string;
};

async function runRemoteMonitor(opts: {
  readonly project: ResolvedProject;
}): Promise<number> {
  const { runTextMonitor } = await import("../ui/terminal-view.ts");
  const path = resolve(resolveDaemonPaths({}).root, "gateway", "audit.jsonl");
  const state: AuditTailState = { offset: 0, buffer: "" };
  await initializeAuditOffset({ path, state });
  return await runTextMonitor({
    title: `hack remote monitor \u2014 ${opts.project.projectName}`,
    status: async () =>
      buildStatusLines({
        snapshot: await collectRemoteStatusSnapshot({ project: opts.project }),
      }),
    tail: async () =>
      (await readAuditLines({ path, state })).map((raw) =>
        formatAuditLine({ raw })
      ),
  });
}

function buildStatusLines(opts: {
  readonly snapshot: RemoteStatusSnapshot;
}): string[] {
  const snapshot = opts.snapshot;
  const projectLabel = snapshot.project.projectId
    ? `${snapshot.project.projectName} (${snapshot.project.projectId})`
    : snapshot.project.projectName;
  const daemonLabel = snapshot.daemonStatus.running
    ? `running (pid ${snapshot.daemonStatus.pid ?? "unknown"})`
    : "stopped";

  const cloudflareLabel = formatCloudflareStatus({
    status: snapshot.cloudflare,
  });

  const lines = [
    `Project: ${projectLabel}`,
    `Gateway: ${snapshot.gatewayEnabled ? "enabled" : "disabled"}  ${snapshot.gatewayUrl}`,
    `Project gateway: ${snapshot.projectGatewayEnabled ? "enabled" : "disabled"}`,
    `Gateway projects: ${snapshot.gatewayProjects.length}`,
    `Allow writes: ${snapshot.gatewayConfig.allowWrites ? "yes" : "no"}`,
    `hackd: ${daemonLabel}`,
    `Cloudflare: ${cloudflareLabel}`,
  ];

  if (!snapshot.globalConfigExists) {
    lines.push(`Gateway config missing: ${resolveGlobalConfigPath()}`);
    lines.push(
      "Create config: hack config set --global 'controlPlane.gateway.port' 7788"
    );
  }

  if (snapshot.gatewayProjects.length > 0) {
    const projects = snapshot.gatewayProjects.map(
      (project) => `${project.projectName} (${project.projectId})`
    );
    lines.push(`Gateway routing: ${projects.join(", ")}`);
  }

  if (snapshot.streamsActive !== undefined) {
    lines.push(`Streams active: ${snapshot.streamsActive}`);
  }

  lines.push(`Audit log: ${auditPathHint()}`);
  return lines;
}

function formatCloudflareStatus(opts: {
  readonly status: CloudflareStatus;
}): string {
  const status = opts.status;
  if (!status.enabled) {
    return "disabled";
  }
  if (!status.hostname) {
    return "enabled (hostname missing)";
  }
  if (status.running === true) {
    return `https://${status.hostname} (running)`;
  }
  if (status.running === false) {
    return `https://${status.hostname} (stopped)`;
  }
  return `https://${status.hostname} (status unknown)`;
}

function auditPathHint(): string {
  const daemonPaths = resolveDaemonPaths({});
  return resolve(daemonPaths.root, "gateway", "audit.jsonl");
}

async function initializeAuditOffset(opts: {
  readonly path: string;
  readonly state: AuditTailState;
}): Promise<void> {
  const stats = await stat(opts.path).catch(() => null);
  if (!stats) {
    return;
  }
  opts.state.offset = stats.size;
  opts.state.buffer = "";
}

async function readAuditLines(opts: {
  readonly path: string;
  readonly state: AuditTailState;
}): Promise<string[]> {
  const stats = await stat(opts.path).catch(() => null);
  if (!stats) {
    return [];
  }
  if (stats.size < opts.state.offset) {
    opts.state.offset = 0;
    opts.state.buffer = "";
  }
  if (stats.size === opts.state.offset) {
    return [];
  }

  const file = Bun.file(opts.path);
  const slice = file.slice(opts.state.offset, stats.size);
  const text = await slice.text();
  opts.state.offset = stats.size;

  const combined = `${opts.state.buffer}${text}`;
  const lines = combined.split("\n");
  opts.state.buffer = lines.pop() ?? "";
  return lines.filter((line) => line.trim().length > 0);
}

function formatAuditLine(opts: { readonly raw: string }): string {
  const entry = parseAuditEntry({ raw: opts.raw });
  if (!entry) {
    return opts.raw;
  }
  const parts = [entry.ts, String(entry.status), entry.method, entry.path];
  if (entry.tokenId) {
    parts.push(`token=${entry.tokenId}`);
  }
  if (entry.remoteAddress) {
    parts.push(`ip=${entry.remoteAddress}`);
  }
  return parts.join(" ");
}

function parseAuditEntry(opts: {
  readonly raw: string;
}): GatewayAuditEntry | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(opts.raw);
  } catch {
    return null;
  }
  if (!isRecord(parsed)) {
    return null;
  }
  const ts = typeof parsed.ts === "string" ? parsed.ts : null;
  const method = typeof parsed.method === "string" ? parsed.method : null;
  const path = typeof parsed.path === "string" ? parsed.path : null;
  const status = typeof parsed.status === "number" ? parsed.status : null;
  if (!(ts && method && path) || status === null) {
    return null;
  }

  return {
    ts,
    method,
    path,
    status,
    ...(typeof parsed.tokenId === "string" ? { tokenId: parsed.tokenId } : {}),
    ...(typeof parsed.remoteAddress === "string"
      ? { remoteAddress: parsed.remoteAddress }
      : {}),
    ...(typeof parsed.userAgent === "string"
      ? { userAgent: parsed.userAgent }
      : {}),
  };
}

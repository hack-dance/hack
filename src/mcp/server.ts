import { createHash, randomUUID } from "node:crypto";
import { appendFile, chmod } from "node:fs/promises";
import { basename, dirname, isAbsolute, relative, resolve } from "node:path";
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import type { RequestHandlerExtra } from "@modelcontextprotocol/sdk/shared/protocol.js";
import {
  CallToolRequestSchema,
  type CallToolResult,
  ErrorCode,
  McpError,
  type ServerNotification,
  type ServerRequest,
  type ToolAnnotations,
} from "@modelcontextprotocol/sdk/types.js";
import * as z from "zod/v4";
import pkg from "../../package.json";
import {
  buildOnboardingPrompt,
  type OnboardingMode,
  onboardingContextWithoutInventory,
  renderOnboardingPrompt,
} from "../agents/onboarding-prompt.ts";
import { CALLER_ENV } from "../lib/background-command/launch.ts";
import { hackReexecEnvironment } from "../lib/child-environment.ts";
import {
  HACK_ERROR_CODES,
  HackCliError,
  type HackErrorCode,
} from "../lib/cli-result.ts";
import { ensureDir, pathExists } from "../lib/fs.ts";
import { isRecord } from "../lib/guards.ts";
import { resolveHackInvocation } from "../lib/hack-cli.ts";
import { HACK_VERSION } from "../lib/hack-version.ts";
import { holdProcessUntil } from "../lib/process-exit.ts";
import {
  discoverProjectInputs,
  inspectProjectInputsAtRoot,
} from "../lib/project-input-selection.ts";
import {
  AmbiguousProjectNameError,
  normalizeProjectName,
} from "../lib/project-name.ts";
import {
  AmbiguousProjectIdError,
  type RegisteredProject,
  readProjectsRegistry,
  selectRegisteredProjectByName,
} from "../lib/projects-registry.ts";
import {
  parseTargetInspectEnvelope,
  TARGET_GENERATION_PATTERN,
} from "../lib/target-inspect.ts";
import {
  parseTaskInspectEnvelope,
  parseTaskListEnvelope,
} from "../lib/task-catalog.ts";
import { TASK_ID_PATTERN } from "../lib/task-catalog-recipe.ts";
import { readLinesFromStream } from "../ui/lines.ts";
import type { McpCommandAdmission } from "./command-admission.ts";
import { superviseMcpCommand } from "./command-lifetime.ts";
import {
  buildCommandControlArgs,
  buildCommandStartArgs,
  MCP_COMMAND_CHILD_SLACK_MS,
  MCP_COMMAND_CONTROL_TIMEOUT_MS,
  MCP_COMMAND_WAIT_DEFAULT_MS,
  MCP_COMMAND_WAIT_MAX_MS,
  parseCliEnvelope,
  parseCommandReadOutput,
} from "./command-tools.ts";
import {
  MCP_ENV_KEY_PATTERN,
  MCP_ENV_OUTPUT_WITHHELD_MESSAGE,
  projectEnvExplain,
  projectEnvKeys,
  projectInstances,
} from "./inspect-projections.ts";
import {
  classifyLogCollection,
  MCP_LOG_BACKEND_ERROR,
  type McpLogCutoff,
  type McpLogOutcome,
  type McpLogStopReason,
  observeLogStreamEvent,
  toLogStopReason,
} from "./logs-contract.ts";
import {
  createMcpOutputBudget,
  MCP_OUTPUT_LIMIT_BYTES,
} from "./output-budget.ts";
import { boundMcpToolResult } from "./result-budget.ts";
import {
  captureMcpSessionContext,
  type McpSessionContext,
} from "./session-context.ts";

type PackageJsonType = {
  readonly name: string;
  readonly version: string;
} & Record<string, unknown>;

const packageJson = pkg as unknown as PackageJsonType;

type ProjectSelection = {
  readonly projectName?: string;
  readonly repoRoot?: string;
  readonly path?: string;
};

type HackCommandResult = {
  readonly outputTruncated?: boolean;
  /** The server stopped the command when its timeoutMs ran out. */
  readonly timedOut?: boolean;
  readonly command: string;
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
};

/** Existing CLI error codes reused for pre-spawn MCP refusals (no new codes). */
type McpRefusalCode = Extract<
  HackErrorCode,
  "E_USAGE" | "E_PROJECT_NOT_FOUND" | "E_CONFIG_INVALID"
>;

/**
 * Project selector descriptions shared by every project tool. Clients found
 * the registration requirement only from a refusal, so it is stated here,
 * together with the default of omitting all three.
 */
export const PROJECT_SELECTOR_DESCRIPTIONS = Object.freeze({
  projectName:
    "Registered project name (see hack.projects.list). Use at most one of projectName, repoRoot or path; with none, the project at the server's working directory is used, so check it is the one you mean.",
  repoRoot:
    "Root of a registered project (absolute, or relative to the server's working directory). Check hack.projects.list for registered roots.",
  path: "Path inside a registered project (absolute, or relative to the server's working directory).",
});

/**
 * Closed catalogue of pre-spawn refusals. Each reason maps to one existing
 * error code and one fixed message. Messages are value-free: they never repeat
 * caller-supplied project names, ids, paths, services or argv, nor registry
 * values derived from them. `invalid_arguments` may append the rejected schema
 * field names, which are drawn only from the tool's own input schema keys.
 */
export const MCP_REFUSALS = Object.freeze({
  invalid_arguments: {
    code: "E_USAGE",
    message: "Invalid arguments.",
  },
  conflicting_project_selection: {
    code: "E_USAGE",
    message: "Use only one of projectName, repoRoot, or path.",
  },
  invalid_project_name: {
    code: "E_USAGE",
    message: "Invalid projectName: use a name containing letters or digits.",
  },
  ambiguous_project: {
    code: "E_USAGE",
    message:
      "Ambiguous project selection: multiple registrations match. Select by path and inspect 'hack projects' before renaming or pruning an entry.",
  },
  project_not_found: {
    code: "E_PROJECT_NOT_FOUND",
    message:
      "No usable project registration. Check hack.projects.list and the files at the registered root. Run 'hack projects' for a running project or 'hack init' for a new one. Only tools that support unregistered projects can use the server directory without selectors. hack.project.instances requires registration.",
  },
  project_input_conflict: {
    code: "E_USAGE",
    message:
      "Conflicting Hack project files. Reconcile the project inputs before retrying. Run 'hack config validate' to check the native file.",
  },
  project_inspection_failed: {
    code: "E_CONFIG_INVALID",
    message:
      "Cannot select the project. Check access to the project files and registry, and check for an interrupted adoption before retrying.",
  },
  path_not_found: {
    code: "E_PROJECT_NOT_FOUND",
    message: "Path not found.",
  },
  path_not_registered: {
    code: "E_PROJECT_NOT_FOUND",
    message:
      "Path is outside registered Hack projects. Check hack.projects.list. Run 'hack projects' for a running project or 'hack init' for a new one. Only tools that support unregistered projects can use the server directory without selectors. hack.project.instances requires registration.",
  },
  no_project_context: {
    code: "E_PROJECT_NOT_FOUND",
    message:
      "No project context found. Provide a registered projectName or path from hack.projects.list.",
  },
  init_path_required: {
    code: "E_USAGE",
    message: "Provide repoRoot or path for initialization.",
  },
} as const satisfies Record<
  string,
  { readonly code: McpRefusalCode; readonly message: string }
>);

export type McpRefusalReason = keyof typeof MCP_REFUSALS;

/** Reasons whose message is exactly the catalogue text. */
type FixedRefusalReason = Exclude<McpRefusalReason, "invalid_arguments">;

const MCP_REFUSAL_REASONS = Object.keys(MCP_REFUSALS) as [
  McpRefusalReason,
  ...McpRefusalReason[],
];

/**
 * In-band result for a `tools/call` naming an unregistered tool. Matches the
 * SDK dispatcher's earlier shape (untyped `isError` text carrying the
 * InvalidParams code) but never repeats the requested tool name.
 */
export const MCP_UNKNOWN_TOOL_MESSAGE = `MCP error ${ErrorCode.InvalidParams}: Tool not found`;

type ToolResultPayload = HackCommandResult & {
  readonly ok: boolean;
  readonly data?: unknown;
  /** Present (and false) only on refusals returned before any child spawned. */
  readonly spawned?: false;
  readonly error?:
    | {
        readonly code: McpRefusalCode;
        readonly reason: McpRefusalReason;
        readonly message: string;
      }
    | typeof MCP_LOG_BACKEND_ERROR
    | {
        readonly code: HackErrorCode;
        readonly reason: typeof MCP_COMMAND_ERROR_REASON;
        readonly message: string;
      };
};

/** Reason for an error envelope reported by a background-command CLI child. */
const MCP_COMMAND_ERROR_REASON = "command_error";

type ProjectArgsResolution =
  | { readonly ok: true; readonly args: string[] }
  | { readonly ok: false; readonly reason: FixedRefusalReason };

type ProjectNameResolution =
  | { readonly ok: true; readonly name: string }
  | { readonly ok: false; readonly reason: FixedRefusalReason };

const DEFAULT_CMD_TIMEOUT_MS = 120_000;
const DEFAULT_LOG_TAIL_EVENTS = 200;
const DEFAULT_LOG_TAIL_MS = 5000;

/**
 * Hard ceilings for numeric MCP inputs. These are provisional F27 experiment
 * settings: values are refused above the ceiling (never clamped), and the
 * effective limits a call ran with are echoed in `data.limits`.
 */
export const MCP_INPUT_CEILINGS = Object.freeze({
  tail: 10_000,
  maxEvents: 10_000,
  maxMs: 60_000,
  timeoutMs: 600_000,
});

/**
 * Compose-style identifier: starts with an ASCII letter or digit, so a value
 * can never be read as an option (`-x`) or be empty. Applied to service,
 * services, profiles, logs service and open target.
 */
const COMPOSE_IDENTIFIER_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_.-]*$/;
/** Same rule for branch names, which may also carry `/` (the CLI slugs it). */
const BRANCH_IDENTIFIER_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_./-]*$/;
const IDENTIFIER_MAX_LENGTH = 253;
/** Longest path accepted by the target inspector tool. */
const TARGET_PATH_MAX_LENGTH = 4096;

const READ_ONLY_TOOL_ANNOTATIONS = Object.freeze({
  readOnlyHint: true,
  destructiveHint: false,
  openWorldHint: false,
}) satisfies ToolAnnotations;

/** Changes local runtime state without removing it (up, restart). */
const ADDITIVE_TOOL_ANNOTATIONS = Object.freeze({
  readOnlyHint: false,
  destructiveHint: false,
  idempotentHint: false,
  openWorldHint: false,
}) satisfies ToolAnnotations;

/** May stop, replace or overwrite local state (down, run, init). */
const DESTRUCTIVE_TOOL_ANNOTATIONS = Object.freeze({
  readOnlyHint: false,
  destructiveHint: true,
  idempotentHint: false,
  openWorldHint: false,
}) satisfies ToolAnnotations;

const toolOutputSchema = {
  ok: z.boolean(),
  outputTruncated: z.boolean().optional(),
  command: z.string(),
  exitCode: z.number(),
  stdout: z.string(),
  stderr: z.string(),
  data: z.unknown().optional(),
  spawned: z.literal(false).optional(),
  error: z
    .object({
      code: z.enum(HACK_ERROR_CODES),
      reason: z.enum([
        ...MCP_REFUSAL_REASONS,
        MCP_LOG_BACKEND_ERROR.reason,
        MCP_COMMAND_ERROR_REASON,
      ]),
      message: z.string(),
    })
    .optional(),
} as const;

function composeIdentifierInput(description: string) {
  return z
    .string()
    .max(IDENTIFIER_MAX_LENGTH)
    .regex(COMPOSE_IDENTIFIER_PATTERN)
    .describe(description);
}

function envKeyInput(description: string) {
  return z
    .string()
    .max(IDENTIFIER_MAX_LENGTH)
    .regex(MCP_ENV_KEY_PATTERN)
    .describe(description);
}

function branchIdentifierInput(description: string) {
  return z
    .string()
    .max(IDENTIFIER_MAX_LENGTH)
    .regex(BRANCH_IDENTIFIER_PATTERN)
    .describe(description);
}

function boundedLimitInput(opts: {
  readonly ceiling: number;
  readonly description: string;
}) {
  return z
    .number()
    .int()
    .positive()
    .max(opts.ceiling)
    .describe(`${opts.description} (1-${opts.ceiling})`);
}

/**
 * Child environment: the frozen session env plus forced non-interactivity,
 * and `HACK_ORIGIN=agent` unless the session already names an origin, so the
 * activity log attributes lifecycle tools to an agent (HACK-2218).
 */
function buildChildEnv(
  env: Readonly<Record<string, string>>
): Record<string, string> {
  return {
    HACK_ORIGIN: "agent",
    ...env,
    HACK_NO_INTERACTIVE: "1",
  };
}

/**
 * Start the hack MCP server on stdio for local tool clients.
 */
export async function startMcpServer(): Promise<void> {
  const server = createMcpServer({ cwd: process.cwd(), env: process.env });
  await connectStdioServer(server);
}

/** Build a transport-independent server whose project and command state belongs
 * only to this session. Creating it does not install process signal handlers.
 */
export function createMcpServer(opts: {
  readonly admission?: McpCommandAdmission;
  readonly cwd: string;
  readonly env: Readonly<Record<string, string | undefined>>;
}): McpServer {
  const context = captureMcpSessionContext(opts);
  const server = new McpServer(
    {
      name: packageJson.name,
      version: HACK_VERSION,
    },
    {
      capabilities: { tools: {}, prompts: {} },
    }
  );

  registerTools({ server, context });
  registerPrompts({ server, context });
  return server;
}

async function connectStdioServer(server: McpServer): Promise<void> {
  const transport = new StdioServerTransport();
  let closing = false;
  const close = (): void => {
    if (closing) {
      return;
    }
    closing = true;
    void server.close();
  };
  // Keep graceful signals handled while cancelled command groups finish draining.
  // Signal listeners alone do not prevent process exit.
  process.on("SIGTERM", close);
  process.on("SIGINT", close);
  process.stdin.once("end", close);
  process.stdin.once("close", close);
  const { promise: closed, resolve: markClosed } =
    Promise.withResolvers<void>();
  server.server.onclose = () => {
    process.stdin.off("end", close);
    process.stdin.off("close", close);
    markClosed();
  };
  try {
    await server.connect(transport);
    // `hack mcp serve` returns once connected; serve until the session closes.
    holdProcessUntil(closed);
  } catch (error) {
    process.off("SIGTERM", close);
    process.off("SIGINT", close);
    process.stdin.off("end", close);
    process.stdin.off("close", close);
    throw error;
  }
}

const ONBOARDING_MODES: ReadonlySet<string> = new Set([
  "new-project",
  "existing-project",
]);

const MCP_ONBOARDING_ENTRY_POINT = { kind: "mcp-hack-init" } as const;

/**
 * Register MCP prompts for no-shell clients.
 *
 * `hack-init` returns the canonical project-onboarding prompt from the shared
 * builder (same core as `hack agent onboard`, `hack agent init`, and
 * `hack init --with`). With `repoRoot` it inventories that repo, and mode,
 * project name and dev host come from the repo; without it no filesystem
 * scan runs (the server's working directory may be a home or root
 * directory) and the core states that no inventory was run.
 */
function registerPrompts(opts: {
  readonly server: McpServer;
  readonly context: McpSessionContext;
}): void {
  opts.server.registerPrompt(
    "hack-init",
    {
      title: "hack project onboarding",
      description:
        "Agent-assisted onboarding prompt: stand up or adopt hack in a project (repo inventory, compose + env setup, deps/ops container patterns, verification loop).",
      argsSchema: {
        repoRoot: z
          .string()
          .describe(
            "Repository root (or a directory inside it) to inventory; relative paths resolve against the server's working directory. When set, mode, projectName and devHost come from the repo and those arguments are ignored."
          )
          .optional(),
        mode: z
          .string()
          .describe(
            'Onboarding mode without repoRoot: "new-project" (no .hack/ yet) or "existing-project" (adopt/refine an existing setup). Default: existing-project.'
          )
          .optional(),
        projectName: z
          .string()
          .describe("Project slug, when known (without repoRoot)")
          .optional(),
        devHost: z
          .string()
          .describe(
            "Project dev host (e.g. myapp.hack.local), when known (without repoRoot)"
          )
          .optional(),
      },
    },
    async ({ repoRoot, mode, projectName, devHost }) => {
      // Trim once so the presence check and the resolved path agree.
      const requestedRoot = repoRoot?.trim();
      const prompt = requestedRoot
        ? await buildMcpOnboardingPrompt({
            startDir: resolve(opts.context.cwd, requestedRoot),
          })
        : renderOnboardingPrompt({
            context: onboardingContextWithoutInventory({
              mode: ONBOARDING_MODES.has(mode ?? "")
                ? (mode as OnboardingMode)
                : "existing-project",
              ...(projectName ? { projectName } : {}),
              ...(devHost ? { devHost } : {}),
              reason: "no-repo-root",
            }),
            entryPoint: MCP_ONBOARDING_ENTRY_POINT,
          });

      return {
        messages: [
          {
            role: "user" as const,
            content: { type: "text" as const, text: prompt },
          },
        ],
      };
    }
  );
}

/**
 * Build the `hack-init` prompt for a caller-named repo. Failures map to a
 * closed, value-free protocol error: only the Hack error code survives; the
 * caller's path, config values and the underlying message are never echoed.
 *
 * @param opts.build - Test seam for the shared builder; production omits it.
 */
export async function buildMcpOnboardingPrompt(opts: {
  readonly startDir: string;
  readonly build?: typeof buildOnboardingPrompt;
}): Promise<string> {
  if (!(await pathExists(opts.startDir))) {
    const refusal = MCP_REFUSALS.path_not_found;
    throw new McpError(
      ErrorCode.InvalidParams,
      `${refusal.code}: ${refusal.message}`
    );
  }
  const request = {
    startDir: opts.startDir,
    entryPoint: MCP_ONBOARDING_ENTRY_POINT,
  };
  try {
    return opts.build
      ? await opts.build(request)
      : await buildOnboardingPrompt(request);
  } catch (error) {
    const code: HackErrorCode =
      error instanceof HackCliError ? error.code : "E_UNEXPECTED";
    throw new McpError(
      code === "E_UNEXPECTED"
        ? ErrorCode.InternalError
        : ErrorCode.InvalidParams,
      `${code}: hack-init could not inventory the repo.`
    );
  }
}

function registerTools(opts: {
  readonly server: McpServer;
  readonly context: McpSessionContext;
}): void {
  const tools: HackToolRegistry = new Map();
  const register = <const Shape extends z.ZodRawShape>(
    tool: HackToolDefinition<Shape>
  ): void => {
    registerHackTool({ server: opts.server, tools, tool });
  };

  const projectSelectorInput = {
    projectName: z
      .string()
      .describe(PROJECT_SELECTOR_DESCRIPTIONS.projectName)
      .optional(),
    repoRoot: z
      .string()
      .describe(PROJECT_SELECTOR_DESCRIPTIONS.repoRoot)
      .optional(),
    path: z.string().describe(PROJECT_SELECTOR_DESCRIPTIONS.path).optional(),
  };

  const branchInput = {
    branch: branchIdentifierInput("Branch/worktree name").optional(),
  };

  const profileInput = {
    profiles: z
      .array(composeIdentifierInput("Compose profile name"))
      .describe("Compose profile names")
      .optional(),
  };

  const logSelectionInput = {
    service: composeIdentifierInput("Single service name").optional(),
    services: z
      .array(composeIdentifierInput("Service name"))
      .describe("Multiple service names")
      .optional(),
    query: z.string().describe("Raw LogQL selector/query").optional(),
    loki: z.boolean().describe("Force Loki backend").optional(),
    compose: z.boolean().describe("Force docker compose backend").optional(),
    tail: boundedLimitInput({
      ceiling: MCP_INPUT_CEILINGS.tail,
      description: "Tail last N log lines",
    }).optional(),
    since: z.string().describe("Start time (RFC3339 or duration)").optional(),
    until: z.string().describe("End time (RFC3339 or duration)").optional(),
  };

  const envSelectionInput = {
    env: composeIdentifierInput(
      "Env overlay name; 'base' or 'default' selects base layers only"
    ).optional(),
    service: composeIdentifierInput(
      "Env scope: 'global' or a compose service name"
    ).optional(),
  };

  register({
    name: "hack.projects.list",
    title: "List hack projects",
    description: "List registered hack projects and runtime status.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      filter: z.string().describe("Filter by project name").optional(),
      includeGlobal: z
        .boolean()
        .describe("Include global infra projects")
        .optional(),
      includeUnregistered: z
        .boolean()
        .describe("Include unregistered compose projects")
        .optional(),
    },
    handler: async (
      { filter, includeGlobal, includeUnregistered },
      extra
    ): Promise<CallToolResult> => {
      const args = [
        "projects",
        "--json",
        ...(filter ? [`--project=${filter}`] : []),
        ...(includeGlobal ? ["--include-global"] : []),
        ...(includeUnregistered ? ["--all"] : []),
      ];

      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.projects.list",
        args,
      });

      return buildToolResult({
        result,
        data: parseJson(result.stdout),
      });
    },
  });

  register({
    name: "hack.project.status",
    title: "Project status",
    description: "Get service status for a project.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...branchInput,
      ...profileInput,
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const args = [
        "ps",
        ...resolved.args,
        ...buildBranchArgs({ branch: input.branch }),
        ...buildProfileArgs({ profiles: input.profiles }),
        "--json",
      ];

      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.status",
        args,
      });

      return buildToolResult({
        result,
        data: parseJson(result.stdout),
      });
    },
  });

  register({
    name: "hack.project.up",
    title: "Start project",
    description: "Start project services in detached mode.",
    annotations: ADDITIVE_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...branchInput,
      ...profileInput,
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const args = [
        "up",
        ...resolved.args,
        ...buildBranchArgs({ branch: input.branch }),
        ...buildProfileArgs({ profiles: input.profiles }),
        "--detach",
      ];

      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.up",
        args,
      });

      return buildToolResult({ result });
    },
  });

  register({
    name: "hack.project.down",
    title: "Stop project",
    description: "Stop project services.",
    annotations: DESTRUCTIVE_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...branchInput,
      ...profileInput,
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const args = [
        "down",
        ...resolved.args,
        ...buildBranchArgs({ branch: input.branch }),
        ...buildProfileArgs({ profiles: input.profiles }),
      ];

      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.down",
        args,
      });

      return buildToolResult({ result });
    },
  });

  register({
    name: "hack.project.restart",
    title: "Restart project",
    description: "Restart project services.",
    annotations: ADDITIVE_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...branchInput,
      ...profileInput,
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const args = [
        "restart",
        ...resolved.args,
        ...buildBranchArgs({ branch: input.branch }),
        ...buildProfileArgs({ profiles: input.profiles }),
      ];

      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.restart",
        args,
      });

      return buildToolResult({ result });
    },
  });

  register({
    name: "hack.project.run",
    title: "Run command in service container",
    description:
      "Run a one-off command inside a service container. Command arguments are passed to the child after `--` and are never parsed as hack options.",
    annotations: DESTRUCTIVE_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...branchInput,
      ...profileInput,
      service: composeIdentifierInput("Compose service name"),
      cmd: z.array(z.string()).describe("Command arguments").optional(),
      workdir: z
        .string()
        .describe(
          "Working directory inside the container (default: the container's own working directory)"
        )
        .optional(),
      timeoutMs: boundedLimitInput({
        ceiling: MCP_INPUT_CEILINGS.timeoutMs,
        description:
          "Command timeout in ms (default 120000). When it runs out Hack stops the command and the result has timedOut: true; for anything longer than a few minutes use hack.project.command.start",
      }).optional(),
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const timeoutMs = input.timeoutMs ?? DEFAULT_CMD_TIMEOUT_MS;
      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.run",
        args: buildRunArgs({
          projectArgs: resolved.args,
          branch: input.branch,
          profiles: input.profiles,
          workdir: input.workdir,
          service: input.service,
          cmd: input.cmd ?? [],
        }),
        timeoutMs,
      });

      return buildToolResult({ result, data: { limits: { timeoutMs } } });
    },
  });

  register({
    name: "hack.project.logs.snapshot",
    title: "Snapshot logs",
    description: "Fetch a log snapshot and return structured log events.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...branchInput,
      ...profileInput,
      ...logSelectionInput,
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const args = [
        "logs",
        ...resolved.args,
        ...buildBranchArgs({ branch: input.branch }),
        ...buildProfileArgs({ profiles: input.profiles }),
        "--json",
        "--no-follow",
        ...buildLogSelectionArgs(input),
      ];

      const result = await runHackLogCollect({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.logs.snapshot",
        args,
        timeoutMs: DEFAULT_CMD_TIMEOUT_MS,
      });

      return buildLogToolResult({
        result,
        data: {
          events: result.events,
          count: result.events.length,
          cutoff: cutoffOf(result.outcome),
          limits: { tail: input.tail ?? null },
        },
      });
    },
  });

  register({
    name: "hack.project.logs.tail",
    title: "Tail logs",
    description: "Stream logs briefly and return the collected events.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...branchInput,
      ...profileInput,
      ...logSelectionInput,
      maxEvents: boundedLimitInput({
        ceiling: MCP_INPUT_CEILINGS.maxEvents,
        description:
          "Max type:log events to collect; start, heartbeat, error and end events do not count",
      }).optional(),
      maxMs: boundedLimitInput({
        ceiling: MCP_INPUT_CEILINGS.maxMs,
        description: "Max duration in ms",
      }).optional(),
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const args = [
        "logs",
        ...resolved.args,
        ...buildBranchArgs({ branch: input.branch }),
        ...buildProfileArgs({ profiles: input.profiles }),
        "--json",
        // The tool collects live events until maxEvents or maxMs. Its stdout is
        // a pipe, so `hack logs` follows only when asked (HACK-2938).
        "--follow",
        ...buildLogSelectionArgs(input),
      ];

      const maxEvents = input.maxEvents ?? DEFAULT_LOG_TAIL_EVENTS;
      const maxMs = input.maxMs ?? DEFAULT_LOG_TAIL_MS;
      const result = await runHackLogCollect({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.logs.tail",
        args,
        maxEvents,
        timeoutMs: maxMs,
      });

      return buildLogToolResult({
        result,
        data: {
          events: result.events,
          count: result.events.length,
          cutoff: cutoffOf(result.outcome),
          stop_reason: result.stopReason,
          duration_ms: result.durationMs,
          limits: { tail: input.tail ?? null, maxEvents, maxMs },
        },
      });
    },
  });

  register({
    name: "hack.project.open",
    title: "Resolve project URL",
    description: "Return a URL for the project without launching a browser.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...branchInput,
      target: composeIdentifierInput("Target host or subdomain").optional(),
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const args = [
        "open",
        ...resolved.args,
        ...buildBranchArgs({ branch: input.branch }),
        "--json",
        ...(input.target ? [input.target] : []),
      ];

      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.open",
        args,
      });

      return buildToolResult({
        result,
        data: parseJson(result.stdout),
      });
    },
  });

  register({
    name: "hack.project.init",
    title: "Initialize project",
    description: "Initialize a repo using non-interactive defaults.",
    annotations: DESTRUCTIVE_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      name: z.string().describe("Project slug").optional(),
      devHost: z.string().describe("DEV_HOST override").optional(),
      oauth: z.boolean().describe("Enable OAuth alias host").optional(),
      oauthTld: z.string().describe("OAuth alias TLD").optional(),
      manual: z
        .boolean()
        .describe("Skip discovery and generate a minimal compose")
        .optional(),
      noDiscovery: z
        .boolean()
        .describe("Skip discovery even if available")
        .optional(),
    },
    handler: async (input, extra) => {
      const selection = toProjectSelection(input);
      if (!(selection.path || selection.repoRoot)) {
        return buildToolError({ reason: "init_path_required" });
      }

      const resolved = await resolveProjectArgs({
        selection,
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
        allowUnregistered: true,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const args = [
        "init",
        ...resolved.args,
        "--auto",
        ...(input.name ? [`--name=${input.name}`] : []),
        ...(input.devHost ? [`--dev-host=${input.devHost}`] : []),
        ...(input.oauth ? ["--oauth"] : []),
        ...(input.oauthTld ? [`--oauth-tld=${input.oauthTld}`] : []),
        ...(input.manual ? ["--manual"] : []),
        ...(input.noDiscovery ? ["--no-discovery"] : []),
      ];

      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.init",
        args,
        timeoutMs: 180_000,
      });

      return buildToolResult({ result });
    },
  });

  register({
    name: "hack.project.exec",
    title: "Exec command in running service",
    description:
      "Run a command inside an already-running service container (hack exec). Unlike hack.project.run it never starts a new container. Command arguments are passed to the child after `--` and are never parsed as hack options. Output is bounded by the shared 8 MiB capture limit and timeoutMs.",
    annotations: DESTRUCTIVE_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...branchInput,
      ...profileInput,
      service: composeIdentifierInput("Running compose service name"),
      cmd: z
        .array(z.string())
        .min(1)
        .describe("Command and arguments (at least one entry)"),
      workdir: z
        .string()
        .describe(
          "Working directory inside the container (default: the container's own working directory)"
        )
        .optional(),
      timeoutMs: boundedLimitInput({
        ceiling: MCP_INPUT_CEILINGS.timeoutMs,
        description:
          "Command timeout in ms (default 120000). When it runs out Hack stops the command and the result has timedOut: true; for anything longer than a few minutes use hack.project.command.start",
      }).optional(),
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const timeoutMs = input.timeoutMs ?? DEFAULT_CMD_TIMEOUT_MS;
      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.exec",
        args: buildExecArgs({
          projectArgs: resolved.args,
          branch: input.branch,
          profiles: input.profiles,
          workdir: input.workdir,
          service: input.service,
          cmd: input.cmd,
        }),
        timeoutMs,
      });

      return buildToolResult({
        result,
        data: {
          limits: { timeoutMs, outputBytes: MCP_OUTPUT_LIMIT_BYTES },
        },
      });
    },
  });

  register({
    name: "hack.project.doctor",
    title: "Diagnose project setup",
    description:
      "Run read-only setup diagnostics (hack doctor --json). Never applies repairs: --fix and the migration or recovery modes are not reachable from MCP.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...branchInput,
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
        selectByPath: true,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.doctor",
        args: buildDoctorArgs({
          projectArgs: resolved.args,
          branch: input.branch,
        }),
      });

      return buildToolResult({ result, data: parseJson(result.stdout) });
    },
  });

  register({
    name: "hack.project.env.explain",
    title: "Explain env key",
    description:
      "Explain where one env key comes from: availability, secret flag, scope, source and precedence. Never returns the value; child stdout and stderr are withheld.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...envSelectionInput,
      key: envKeyInput("Env key name (letters, digits and _)"),
      target: z
        .enum(["host", "compose"])
        .describe("Env view: host (default) or compose")
        .optional(),
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.env.explain",
        args: buildEnvExplainArgs({
          projectArgs: resolved.args,
          env: input.env,
          service: input.service,
          target: input.target,
          key: input.key,
        }),
      });

      return buildValueFreeToolResult({
        result,
        data: projectEnvExplain(parseJson(result.stdout)),
      });
    },
  });

  register({
    name: "hack.project.env.keys",
    title: "List env keys",
    description:
      "List env key names with secret flag, source and scope metadata. Never returns values (never --show-secrets); child stdout and stderr are withheld.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
      ...envSelectionInput,
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.env.keys",
        args: buildEnvKeysArgs({
          projectArgs: resolved.args,
          env: input.env,
          service: input.service,
        }),
      });

      return buildValueFreeToolResult({
        result,
        data: projectEnvKeys(parseJson(result.stdout)),
      });
    },
  });

  register({
    name: "hack.project.instances",
    title: "List project instances",
    description:
      "List a registered project's runtime instances from `hack projects --json`: only the default and branch instances that currently have containers (running or stopped); a branch that was never started is not listed. Per-service `containers` and `running` counts include lifecycle-process containers.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      ...projectSelectorInput,
    },
    handler: async (input, extra) => {
      const resolved = await resolveRegisteredProjectName({
        selection: toProjectSelection(input),
        cwd: opts.context.cwd,
        registryPath: opts.context.registryPath,
      }).catch(projectSelectionRefusal);
      if (!resolved.ok) {
        return buildToolError(resolved);
      }

      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.instances",
        args: ["projects", "--json", `--project=${resolved.name}`],
      });

      // `data` replaces stdout: the raw listing covers every matching
      // project and carries container inspect data the projection omits.
      return buildToolResult({
        result: { ...result, stdout: "" },
        data: projectInstances({
          payload: parseJson(result.stdout),
          project: resolved.name,
        }),
      });
    },
  });

  register({
    name: "hack.project.target",
    title: "Inspect project target",
    description:
      "Resolve the exact project, checkout, runtime instance, optional service, env overlay and config generation that a command would target (hack project target --json). Read-only: no engine probe, registry write or repository change. Selection is resolved by the CLI, so refusals match the CLI exactly; data is the validated CLI envelope. Names and fields are provisional.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      projectName: z
        .string()
        .max(IDENTIFIER_MAX_LENGTH)
        .describe("Registered project name (exclusive with path)")
        .optional(),
      path: z
        .string()
        .max(TARGET_PATH_MAX_LENGTH)
        .describe(
          "Checkout path, absolute or relative (exclusive with projectName)"
        )
        .optional(),
      ...branchInput,
      service: composeIdentifierInput("Compose service to resolve").optional(),
      env: composeIdentifierInput(
        "Env overlay name; 'base' or 'default' selects base layers only"
      ).optional(),
      expectGeneration: z
        .string()
        .regex(TARGET_GENERATION_PATTERN)
        .describe("Refuse unless the config generation still equals this id")
        .optional(),
    },
    handler: async (input, extra) => {
      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.target",
        args: buildTargetInspectArgs(input),
      });

      // `data` replaces stdout: it is the same envelope, re-validated
      // against the provisional contract (null when it does not match).
      return buildToolResult({
        result: { ...result, stdout: "" },
        data: parseTargetInspectEnvelope(parseJson(result.stdout)),
      });
    },
  });

  const taskTargetInput = {
    projectName: z
      .string()
      .max(IDENTIFIER_MAX_LENGTH)
      .describe("Registered project name (exclusive with path)")
      .optional(),
    path: z
      .string()
      .max(TARGET_PATH_MAX_LENGTH)
      .describe(
        "Checkout path, absolute or relative (exclusive with projectName)"
      )
      .optional(),
    ...branchInput,
    env: composeIdentifierInput(
      "Env overlay name; 'base' or 'default' selects base layers only"
    ).optional(),
    expectGeneration: z
      .string()
      .regex(TARGET_GENERATION_PATTERN)
      .describe("Refuse unless the config generation still equals this id")
      .optional(),
  };

  register({
    name: "hack.project.task.list",
    title: "List reviewed tasks",
    description:
      "List the reviewed task recipes in the target project's .hack/tasks.json catalog, with closed refusals for stale, ambiguous, untrusted, out-of-scope or capability-missing recipes (hack project task list --json). Read-only: nothing is executed, there is no execution path, and results grant no authority. Refused recipes never echo their argv. Names and fields are provisional.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: taskTargetInput,
    handler: async (input, extra) => {
      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.task.list",
        args: buildTaskListArgs(input),
      });
      return buildToolResult({
        result: { ...result, stdout: "" },
        data: parseTaskListEnvelope(parseJson(result.stdout)),
      });
    },
  });

  register({
    name: "hack.project.task.inspect",
    title: "Inspect a reviewed task",
    description:
      "Show one reviewed task recipe: exact argv, Compose service, workdir, env scope, required capabilities, effects, prerequisites, checks, cleanup and pinned provenance (hack project task inspect --json). A refused recipe returns its closed refusal without echoing its argv. Read-only: nothing is executed and the result grants no authority. Names and fields are provisional.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      task: z
        .string()
        .regex(TASK_ID_PATTERN)
        .describe("Task id from hack.project.task.list"),
      ...taskTargetInput,
    },
    handler: async (input, extra) => {
      const result = await runHackCommand({
        context: opts.context,
        signal: extra.signal,
        tool: "hack.project.task.inspect",
        args: buildTaskInspectArgs(input),
      });
      return buildToolResult({
        result: { ...result, stdout: "" },
        data: parseTaskInspectEnvelope(parseJson(result.stdout)),
      });
    },
  });

  registerBackgroundCommandTools({ register, context: opts.context });

  installTypedToolDispatch({ server: opts.server, tools });
}

const REQUEST_KEY_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$/;
const COMMAND_ID_INPUT = z
  .string()
  .regex(/^cmd_[a-z0-9]{26}$/)
  .describe("Background command id from hack.project.command.start");

/**
 * `hack.project.command.start|read|inspect|cancel`: adapters over
 * `hack exec|run --detach` and `hack commands read|show|cancel`. Every call
 * re-checks project and instance scope in the CLI; an id grants nothing.
 */
function registerBackgroundCommandTools(opts: {
  readonly register: <const Shape extends z.ZodRawShape>(
    tool: HackToolDefinition<Shape>
  ) => void;
  readonly context: McpSessionContext;
}): void {
  const { register, context } = opts;
  // Admission limits count active background commands per MCP session.
  const caller = `mcp:${randomUUID()}`;
  const scopeInput = {
    projectName: z
      .string()
      .describe(PROJECT_SELECTOR_DESCRIPTIONS.projectName)
      .optional(),
    repoRoot: z
      .string()
      .describe(PROJECT_SELECTOR_DESCRIPTIONS.repoRoot)
      .optional(),
    path: z.string().describe(PROJECT_SELECTOR_DESCRIPTIONS.path).optional(),
    branch: branchIdentifierInput(
      "Branch/worktree instance the command was started on"
    ).optional(),
  };

  register({
    name: "hack.project.command.start",
    title: "Start a background command",
    description:
      'Start `exec` (in a running service container) or `run` (one-off container) in the background and return a commandId and cursor at once; then call hack.project.command.read with the cursor until it reports ended. Uses the same validation and argv handling as hack.project.exec/run. Output is stored in private files under the Hack home and is not readable after its retention time (at most 24 hours after the end; expiresAt is the planned expiry for a command that runs to its timeout, and storage limits can expire a result earlier; files are removed at a later sweep, not on a timer; capture: "metadata" stores none); redaction of values Hack injected is partial, not a safety guarantee. Unlike the foreground tools, reaching the 8 MiB capture limit stops capture but the command keeps running. requestKey makes retries safe: the same key with the same inputs returns the existing command and does not run it again while the key is remembered (see requestKey).',
    annotations: DESTRUCTIVE_TOOL_ANNOTATIONS,
    inputSchema: {
      ...scopeInput,
      branch: branchIdentifierInput(
        "Branch/worktree instance to start the command on"
      ).optional(),
      operation: z.enum(["exec", "run"]).describe("exec or run"),
      service: composeIdentifierInput("Compose service name"),
      cmd: z
        .array(z.string())
        .describe("Command and arguments (exec needs at least one entry)"),
      workdir: z
        .string()
        .describe(
          "Working directory inside the container (default: the container's own working directory)"
        )
        .optional(),
      timeoutMs: z
        .number()
        .int()
        .min(1000)
        .max(21_600_000)
        .describe("Stop the command after this long (default 1800000)")
        .optional(),
      stallAfterMs: z
        .number()
        .int()
        .min(0)
        .max(21_600_000)
        .describe(
          "Advisory stall after this long without output (default 120000, 0 off)"
        )
        .optional(),
      capture: z
        .enum(["full", "metadata"])
        .describe("Store output (full) or only events and outcome (metadata)")
        .optional(),
      requestKey: z
        .string()
        .regex(REQUEST_KEY_PATTERN)
        .describe(
          "Caller-chosen idempotency key, scoped to the project: the same key with the same inputs returns the existing command (reused: true) while its result is kept; after the result expires the key is refused (E_RESULT_EXPIRED) for 7 days, then forgotten. The same key with different inputs is refused (E_REQUEST_CONFLICT)"
        ),
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: context.cwd,
        registryPath: context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }
      const result = await runHackCommand({
        context,
        signal: extra.signal,
        tool: "hack.project.command.start",
        args: buildCommandStartArgs({
          operation: input.operation,
          projectArgs: resolved.args,
          branch: input.branch,
          workdir: input.workdir,
          requestKey: input.requestKey,
          timeoutMs: input.timeoutMs,
          stallAfterMs: input.stallAfterMs,
          capture: input.capture,
          service: input.service,
          cmd: input.cmd,
        }),
        // Starting includes project and env resolution, not the command.
        timeoutMs: DEFAULT_CMD_TIMEOUT_MS,
        // Background argv may hold literals that outlive the command's
        // retention in this log: record a value-free summary instead.
        auditCommand: summarizeBackgroundStart({
          operation: input.operation,
          service: input.service,
          cmd: input.cmd,
        }),
        extraEnv: { [CALLER_ENV]: caller },
      });
      return buildCommandToolResult({
        result,
        parsed: parseCliEnvelope(result.stdout),
      });
    },
  });

  register({
    name: "hack.project.command.read",
    title: "Read a background command",
    description: `Wait for events of a background command after a cursor: output (as text, cut on UTF-8 boundaries; non-UTF-8 output is withheld with its size), stalls (advisory) and the end with its outcome and exit code. Returns early when the command ends, a stall starts or maxBytes of output is reached; otherwise after waitMs (default ${MCP_COMMAND_WAIT_DEFAULT_MS}, at most ${MCP_COMMAND_WAIT_MAX_MS}). New output alone does not end the wait: pass a smaller waitMs to see output sooner. A wait that elapses is not an error: it returns timedOut: true with reason wait_elapsed. For the first read pass the cursor from hack.project.command.start as after, then each nextCursor. An expired or unknown cursor returns gap: true with the earliest cursor. Read-only.`,
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: {
      ...scopeInput,
      commandId: COMMAND_ID_INPUT,
      after: z
        .string()
        .max(128)
        .describe("Cursor from a previous result (default: from the start)")
        .optional(),
      waitMs: z
        .number()
        .int()
        .min(0)
        .max(MCP_COMMAND_WAIT_MAX_MS)
        .describe(`Longest wait in ms (0-${MCP_COMMAND_WAIT_MAX_MS})`)
        .optional(),
      maxBytes: z
        .number()
        .int()
        .min(16_384)
        .max(262_144)
        .describe("Output text budget in bytes (16384-262144, default 32768)")
        .optional(),
    },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: context.cwd,
        registryPath: context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }
      const waitMs = input.waitMs ?? MCP_COMMAND_WAIT_DEFAULT_MS;
      const result = await runHackCommand({
        context,
        signal: extra.signal,
        tool: "hack.project.command.read",
        args: buildCommandControlArgs({
          action: "read",
          commandId: input.commandId,
          projectArgs: resolved.args,
          branch: input.branch,
          after: input.after,
          waitMs,
          maxBytes: input.maxBytes,
        }),
        timeoutMs: waitMs + MCP_COMMAND_CHILD_SLACK_MS,
        audit: false,
      });
      return buildCommandToolResult({
        result,
        parsed: parseCommandReadOutput(result.stdout),
        extraData: { limits: { waitMs } },
      });
    },
  });

  register({
    name: "hack.project.command.inspect",
    title: "Inspect a background command",
    description:
      "Show a background command's state, stored argv, limits, capture and redaction settings (redaction.values: how many values were set up to be redacted; partial: redaction is not a guarantee), output sizes, supervisor and child identity, cursors and final outcome (hack commands show --json). Automatic env maps are omitted, but caller-supplied argv can contain sensitive expanded values and is not redacted. Read-only.",
    annotations: READ_ONLY_TOOL_ANNOTATIONS,
    inputSchema: { ...scopeInput, commandId: COMMAND_ID_INPUT },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: context.cwd,
        registryPath: context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }
      const result = await runHackCommand({
        context,
        signal: extra.signal,
        tool: "hack.project.command.inspect",
        args: buildCommandControlArgs({
          action: "show",
          commandId: input.commandId,
          projectArgs: resolved.args,
          branch: input.branch,
        }),
        timeoutMs: MCP_COMMAND_CONTROL_TIMEOUT_MS,
        audit: false,
      });
      return buildCommandToolResult({
        result,
        parsed: parseCliEnvelope(result.stdout),
      });
    },
  });

  register({
    name: "hack.project.command.cancel",
    title: "Cancel a background command",
    description:
      "Cancel a background command. The supervisor and the command's process group are signalled only after their pid, birth time and group are verified. The result says what was confirmed: supervisorSignalled and childGroupSignalled (who Hack signalled; a live supervisor stops the group itself), childExited, containerProcess ('stopped' only when what ran in the container is confirmed gone; stopping a docker compose exec or run client alone does not prove it) and descendants. alreadyEnded: true means the command had ended before this call; outcome is then its recorded outcome, not this call's doing. Read the end event for the outcome and exit code (exitCode is null and signal is set when the client died of the signal; a client that handles SIGTERM may exit 143).",
    annotations: DESTRUCTIVE_TOOL_ANNOTATIONS,
    inputSchema: { ...scopeInput, commandId: COMMAND_ID_INPUT },
    handler: async (input, extra) => {
      const resolved = await resolveProjectArgs({
        selection: toProjectSelection(input),
        cwd: context.cwd,
        registryPath: context.registryPath,
      });
      if (!resolved.ok) {
        return buildToolError(resolved);
      }
      const result = await runHackCommand({
        context,
        signal: extra.signal,
        tool: "hack.project.command.cancel",
        args: buildCommandControlArgs({
          action: "cancel",
          commandId: input.commandId,
          projectArgs: resolved.args,
          branch: input.branch,
        }),
        timeoutMs: MCP_COMMAND_CONTROL_TIMEOUT_MS,
      });
      return buildCommandToolResult({
        result,
        parsed: parseCliEnvelope(result.stdout),
      });
    },
  });
}

/**
 * Audit text for a background start: operation, service, argv[0], argument
 * count and a SHA-256 of the argv, never the arguments themselves.
 */
export function summarizeBackgroundStart(opts: {
  readonly operation: string;
  readonly service: string;
  readonly cmd: readonly string[];
}): string {
  const digest = createHash("sha256")
    .update(JSON.stringify(opts.cmd))
    .digest("hex");
  const program = opts.cmd[0] ? basename(opts.cmd[0]) : "";
  return `hack ${opts.operation} --detach service=${opts.service} argv0=${program} args=${opts.cmd.length} sha256=${digest}`;
}

/**
 * Result for the background command tools. A parsed CLI envelope becomes
 * `data` (success) or `error` with reason `command_error`; raw stdout is not
 * repeated, since `data` already carries it. Unparseable output falls back to
 * {@link buildToolResult}.
 */
function buildCommandToolResult(opts: {
  readonly result: HackCommandResult;
  readonly parsed:
    | { readonly ok: true; readonly data: unknown }
    | {
        readonly ok: false;
        readonly error: { readonly code: string; readonly message: string };
      }
    | null;
  readonly extraData?: Record<string, unknown>;
}): CallToolResult {
  const { result, parsed } = opts;
  if (!parsed || result.outputTruncated) {
    return buildToolResult({ result });
  }
  const base = {
    command: result.command,
    exitCode: result.exitCode,
    stdout: "",
    stderr: result.stderr,
  };
  const payload: ToolResultPayload = parsed.ok
    ? {
        ...base,
        ok: true,
        data:
          opts.extraData && isRecord(parsed.data)
            ? { ...parsed.data, ...opts.extraData }
            : parsed.data,
      }
    : {
        ...base,
        ok: false,
        error: {
          code: (HACK_ERROR_CODES as readonly string[]).includes(
            parsed.error.code
          )
            ? (parsed.error.code as HackErrorCode)
            : "E_UNEXPECTED",
          reason: MCP_COMMAND_ERROR_REASON,
          message: parsed.error.message,
        },
      };
  return {
    content: [{ type: "text", text: JSON.stringify(payload, null, 2) }],
    structuredContent: payload,
    ...(payload.ok ? {} : { isError: true }),
  };
}

type ToolExtra = RequestHandlerExtra<ServerRequest, ServerNotification>;

type ExplicitToolAnnotations = ToolAnnotations & {
  readonly readOnlyHint: boolean;
  readonly destructiveHint: boolean;
  readonly openWorldHint: boolean;
};

type HackToolDefinition<Shape extends z.ZodRawShape> = {
  readonly name: string;
  readonly title: string;
  readonly description: string;
  readonly annotations: ExplicitToolAnnotations;
  readonly inputSchema: Shape;
  readonly handler: (
    input: z.output<z.ZodObject<Shape>>,
    extra: ToolExtra
  ) => Promise<CallToolResult>;
};

type HackToolEntry = {
  /** Validates raw arguments and refuses before the handler can spawn. */
  readonly call: (args: unknown, extra: ToolExtra) => Promise<CallToolResult>;
};

type HackToolRegistry = Map<string, HackToolEntry>;

/**
 * Register one tool for discovery (`tools/list`) and keep its validating entry
 * point for {@link installTypedToolDispatch}. The schema advertised by the SDK
 * and the schema enforced at call time are the same object.
 */
function registerHackTool<const Shape extends z.ZodRawShape>(opts: {
  readonly server: McpServer;
  readonly tools: HackToolRegistry;
  readonly tool: HackToolDefinition<Shape>;
}): void {
  const { tool } = opts;
  const schema = z.object(tool.inputSchema);
  const schemaKeys: ReadonlySet<string> = new Set(
    Object.keys(tool.inputSchema)
  );
  const entry: HackToolEntry = {
    call: async (args, extra) => {
      const parsed = await schema.safeParseAsync(args ?? {});
      if (!parsed.success) {
        return buildToolError({
          reason: "invalid_arguments",
          message: describeInvalidArguments({
            error: parsed.error,
            schemaKeys,
          }),
        });
      }
      return await tool.handler(parsed.data, extra);
    },
  };
  opts.tools.set(tool.name, entry);
  const listedSchema: z.ZodObject = schema;
  opts.server.registerTool(
    tool.name,
    {
      title: tool.title,
      description: tool.description,
      annotations: { title: tool.title, ...tool.annotations },
      inputSchema: listedSchema,
      outputSchema: toolOutputSchema,
    },
    (args: unknown, extra: ToolExtra) => entry.call(args, extra)
  );
}

/**
 * Replace the SDK's generic `tools/call` dispatcher. The SDK rejects schema
 * failures with untyped text before a handler runs; this dispatcher keeps that
 * ordering (validation precedes any spawn) but returns the typed
 * `{error, spawned: false}` refusal. Thrown handler failures and output-schema
 * mismatches keep the SDK's untyped `isError` text result, because they may
 * occur after a child was spawned.
 *
 * An unknown tool name keeps the SDK 1.26 contract: an in-band `isError` text
 * result (not a JSON-RPC protocol error), with the fixed
 * {@link MCP_UNKNOWN_TOOL_MESSAGE} that omits the requested name.
 */
function installTypedToolDispatch(opts: {
  readonly server: McpServer;
  readonly tools: HackToolRegistry;
}): void {
  const outputSchema = z.object(toolOutputSchema);
  opts.server.server.setRequestHandler(
    CallToolRequestSchema,
    async (request, extra): Promise<CallToolResult> => {
      const dispatch = async (): Promise<CallToolResult> => {
        const entry = opts.tools.get(request.params.name);
        if (!entry) {
          return buildUntypedToolError(MCP_UNKNOWN_TOOL_MESSAGE);
        }
        try {
          const result = await entry.call(request.params.arguments, extra);
          if (
            !(
              result.isError ||
              outputSchema.safeParse(result.structuredContent).success
            )
          ) {
            return buildUntypedToolError(
              `Output validation error: Invalid structured content for tool ${request.params.name}`
            );
          }
          return result;
        } catch (error) {
          return buildUntypedToolError(
            error instanceof Error ? error.message : String(error)
          );
        }
      };
      // The one exit for every tool result: see boundMcpToolResult.
      return boundMcpToolResult(await dispatch());
    }
  );
}

/**
 * Closed, value-free summary: names the rejected fields, never echoes input.
 * Field names are kept only when they are keys of the tool's own schema, so a
 * caller-chosen key can never reach the message.
 */
function describeInvalidArguments(opts: {
  readonly error: z.ZodError;
  readonly schemaKeys: ReadonlySet<string>;
}): string {
  const fields = [
    ...new Set(
      opts.error.issues
        .map((issue) => issue.path[0])
        .filter(
          (key): key is string =>
            typeof key === "string" && opts.schemaKeys.has(key)
        )
    ),
  ];
  const subject =
    fields.length > 0
      ? `Invalid arguments: ${fields.join(", ")}.`
      : MCP_REFUSALS.invalid_arguments.message;
  return `${subject} Identifiers must match ${COMPOSE_IDENTIFIER_PATTERN.source} (branches may also contain "/"); limits must be positive integers within their documented ceiling.`;
}

function buildUntypedToolError(message: string): CallToolResult {
  return { content: [{ type: "text", text: message }], isError: true };
}

function buildToolResult(opts: {
  readonly result: HackCommandResult;
  readonly data?: unknown;
}): CallToolResult {
  const ok = opts.result.exitCode === 0 && opts.result.timedOut !== true;
  const payload: ToolResultPayload = {
    ok,
    command: opts.result.command,
    exitCode: opts.result.exitCode,
    stdout: opts.result.stdout,
    stderr: opts.result.stderr,
    ...(opts.result.outputTruncated ? { outputTruncated: true } : {}),
    ...(opts.result.timedOut ? { timedOut: true } : {}),
    ...(!opts.result.outputTruncated && opts.data !== undefined
      ? { data: opts.data }
      : {}),
  };

  return {
    content: [{ type: "text", text: JSON.stringify(payload, null, 2) }],
    structuredContent: payload,
    ...(ok ? {} : { isError: true }),
  };
}

/**
 * Result for the env tools. The child's stdout and stderr are never returned:
 * `stdout` is always empty, and `stderr` is empty on success or the fixed
 * {@link MCP_ENV_OUTPUT_WITHHELD_MESSAGE} on failure. Only `data`, already
 * projected onto allowlisted metadata, carries the child's answer. Exit status,
 * `outputTruncated` and the argv in `command` follow {@link buildToolResult}.
 */
function buildValueFreeToolResult(opts: {
  readonly result: HackCommandResult;
  readonly data: unknown;
}): CallToolResult {
  const ok = opts.result.exitCode === 0;
  return buildToolResult({
    result: {
      command: opts.result.command,
      exitCode: opts.result.exitCode,
      stdout: "",
      stderr: ok ? "" : MCP_ENV_OUTPUT_WITHHELD_MESSAGE,
      ...(opts.result.outputTruncated ? { outputTruncated: true } : {}),
    },
    data: opts.data,
  });
}

/**
 * Logs tools result. Unlike {@link buildToolResult}, success follows the
 * collection outcome rather than the child's exit status: a cutoff is `ok`
 * with `data.cutoff` set (the server stopped the child, so `exitCode` may be
 * non-zero), and `data` is kept after the byte bound so partial events
 * survive. A backend failure is `ok: false` with the closed `backend_error`.
 */
function buildLogToolResult(opts: {
  readonly result: HackLogCollection;
  readonly data: Record<string, unknown>;
}): CallToolResult {
  const { result } = opts;
  const ok =
    result.outcome.kind === "complete" || result.outcome.kind === "cutoff";
  const payload: ToolResultPayload = {
    ok,
    command: result.command,
    exitCode: result.exitCode,
    stdout: result.stdout,
    stderr: result.stderr,
    ...(result.outputTruncated ? { outputTruncated: true } : {}),
    data: opts.data,
    ...(result.outcome.kind === "backend_error"
      ? { error: MCP_LOG_BACKEND_ERROR }
      : {}),
  };

  return {
    content: [{ type: "text", text: JSON.stringify(payload, null, 2) }],
    structuredContent: payload,
    ...(ok ? {} : { isError: true }),
  };
}

function cutoffOf(outcome: McpLogOutcome): McpLogCutoff | null {
  return outcome.kind === "cutoff" ? outcome.cutoff : null;
}

/**
 * Typed refusal for a request rejected before any child process exists.
 * `spawned: false` is a guarantee: every caller returns before
 * `runHackCommand`/`runHackLogCollect`, so no argv, audit line or mutation occurs.
 * `stderr` repeats the message for clients reading the earlier contract.
 * The message is the reason's fixed text from {@link MCP_REFUSALS}; only
 * `invalid_arguments` may pass its schema-key-only summary instead.
 */
function buildToolError(
  opts:
    | { readonly reason: FixedRefusalReason }
    | { readonly reason: "invalid_arguments"; readonly message: string }
): CallToolResult {
  const { code } = MCP_REFUSALS[opts.reason];
  const message =
    opts.reason === "invalid_arguments"
      ? opts.message
      : MCP_REFUSALS[opts.reason].message;
  const payload: ToolResultPayload = {
    ok: false,
    command: "",
    exitCode: 1,
    stdout: "",
    stderr: message,
    spawned: false,
    error: { code, reason: opts.reason, message },
  };

  return {
    content: [{ type: "text", text: JSON.stringify(payload, null, 2) }],
    structuredContent: payload,
    isError: true,
  };
}

/**
 * `hack run` argv. Every option value is fused (`--opt=value`) and `--` ends
 * hack's option parsing, so nothing in `cmd` (for example `--branch other` or
 * `--version`) can be consumed by hack or retarget the instance.
 */
export function buildRunArgs(opts: {
  readonly projectArgs: readonly string[];
  readonly branch?: string;
  readonly profiles?: readonly string[];
  readonly workdir?: string;
  readonly service: string;
  readonly cmd: readonly string[];
}): string[] {
  return [
    "run",
    ...opts.projectArgs,
    ...buildBranchArgs({ branch: opts.branch }),
    ...buildProfileArgs({ profiles: opts.profiles }),
    ...(opts.workdir ? [`--workdir=${opts.workdir}`] : []),
    "--",
    opts.service,
    ...opts.cmd,
  ];
}

/**
 * `hack exec` argv: same boundary as {@link buildRunArgs}. Every option value
 * is fused and `--` precedes the service, so `cmd` entries such as `--branch`
 * or `--help` reach the container command, never hack's parser.
 */
export function buildExecArgs(opts: {
  readonly projectArgs: readonly string[];
  readonly branch?: string;
  readonly profiles?: readonly string[];
  readonly workdir?: string;
  readonly service: string;
  readonly cmd: readonly string[];
}): string[] {
  return [
    "exec",
    ...opts.projectArgs,
    ...buildBranchArgs({ branch: opts.branch }),
    ...buildProfileArgs({ profiles: opts.profiles }),
    ...(opts.workdir ? [`--workdir=${opts.workdir}`] : []),
    "--",
    opts.service,
    ...opts.cmd,
  ];
}

/**
 * `hack doctor` argv. The set is closed: project path, branch and `--json`.
 * `--fix`, `--migrate-env-config` and the migration and recovery modes are
 * never emitted, and the CLI also refuses `--json` with `--fix`.
 */
export function buildDoctorArgs(opts: {
  readonly projectArgs: readonly string[];
  readonly branch?: string;
}): string[] {
  return [
    "doctor",
    ...opts.projectArgs,
    ...buildBranchArgs({ branch: opts.branch }),
    "--json",
  ];
}

/**
 * `hack project target --json` argv. Project selection is passed through
 * unresolved (both selectors included when both are given) so the CLI owns
 * every resolution refusal, including `conflicting_selectors`.
 */
export function buildTargetInspectArgs(opts: {
  readonly projectName?: string;
  readonly path?: string;
  readonly branch?: string;
  readonly service?: string;
  readonly env?: string;
  readonly expectGeneration?: string;
}): string[] {
  return [
    "project",
    "target",
    "--json",
    ...(opts.projectName === undefined
      ? []
      : [`--project=${opts.projectName}`]),
    ...(opts.path === undefined ? [] : [`--path=${opts.path}`]),
    ...(opts.branch === undefined ? [] : [`--branch=${opts.branch}`]),
    ...(opts.service === undefined ? [] : [`--service=${opts.service}`]),
    ...(opts.env === undefined ? [] : [`--env=${opts.env}`]),
    ...(opts.expectGeneration === undefined
      ? []
      : [`--expect-generation=${opts.expectGeneration}`]),
  ];
}

type TaskTargetArgs = {
  readonly projectName?: string;
  readonly path?: string;
  readonly branch?: string;
  readonly env?: string;
  readonly expectGeneration?: string;
};

function taskTargetArgs(opts: TaskTargetArgs): string[] {
  return [
    ...(opts.projectName === undefined
      ? []
      : [`--project=${opts.projectName}`]),
    ...(opts.path === undefined ? [] : [`--path=${opts.path}`]),
    ...(opts.branch === undefined ? [] : [`--branch=${opts.branch}`]),
    ...(opts.env === undefined ? [] : [`--env=${opts.env}`]),
    ...(opts.expectGeneration === undefined
      ? []
      : [`--expect-generation=${opts.expectGeneration}`]),
  ];
}

/**
 * `hack project task list --json` argv. Like the target tool, selection is
 * passed through unresolved so the CLI owns every refusal.
 */
export function buildTaskListArgs(opts: TaskTargetArgs): string[] {
  return ["project", "task", "list", "--json", ...taskTargetArgs(opts)];
}

/** `hack project task inspect --json` argv; the task id follows `--`. */
export function buildTaskInspectArgs(
  opts: TaskTargetArgs & { readonly task: string }
): string[] {
  return [
    "project",
    "task",
    "inspect",
    "--json",
    ...taskTargetArgs(opts),
    "--",
    opts.task,
  ];
}

/** `hack env explain --json` argv; the validated key follows `--`. */
export function buildEnvExplainArgs(opts: {
  readonly projectArgs: readonly string[];
  readonly env?: string;
  readonly service?: string;
  readonly target?: "host" | "compose";
  readonly key: string;
}): string[] {
  return [
    "env",
    "explain",
    ...opts.projectArgs,
    ...buildEnvScopeArgs(opts),
    ...(opts.target ? [`--target=${opts.target}`] : []),
    "--json",
    "--",
    opts.key,
  ];
}

/** `hack env list --json` argv. `--show-secrets` is never emitted. */
export function buildEnvKeysArgs(opts: {
  readonly projectArgs: readonly string[];
  readonly env?: string;
  readonly service?: string;
}): string[] {
  return [
    "env",
    "list",
    ...opts.projectArgs,
    ...buildEnvScopeArgs(opts),
    "--json",
  ];
}

function buildEnvScopeArgs(opts: {
  readonly env?: string;
  readonly service?: string;
}): string[] {
  return [
    ...(opts.env ? [`--env=${opts.env}`] : []),
    ...(opts.service ? [`--service=${opts.service}`] : []),
  ];
}

function buildLogSelectionArgs(input: {
  readonly loki?: boolean;
  readonly compose?: boolean;
  readonly tail?: number;
  readonly query?: string;
  readonly services?: readonly string[];
  readonly since?: string;
  readonly until?: string;
  readonly service?: string;
}): string[] {
  return [
    ...(input.loki ? ["--loki"] : []),
    ...(input.compose ? ["--compose"] : []),
    ...(input.tail === undefined ? [] : [`--tail=${input.tail}`]),
    ...(input.query ? [`--query=${input.query}`] : []),
    ...(input.services ? buildServicesArgs({ services: input.services }) : []),
    ...(input.since ? [`--since=${input.since}`] : []),
    ...(input.until ? [`--until=${input.until}`] : []),
    ...(input.service ? [input.service] : []),
  ];
}

function buildBranchArgs(opts: { readonly branch?: string }): string[] {
  return opts.branch ? [`--branch=${opts.branch}`] : [];
}

function buildProfileArgs(opts: {
  readonly profiles?: readonly string[];
}): string[] {
  const profiles = opts.profiles ?? [];
  if (profiles.length === 0) {
    return [];
  }
  return [`--profile=${profiles.join(",")}`];
}

function buildServicesArgs(opts: {
  readonly services: readonly string[];
}): string[] {
  if (opts.services.length === 0) {
    return [];
  }
  return [`--services=${opts.services.join(",")}`];
}

function toProjectSelection(input: ProjectSelection): ProjectSelection {
  return {
    projectName: input.projectName,
    repoRoot: input.repoRoot,
    path: input.path,
  };
}

/** Only selection runs behind this boundary. A child failure must never claim spawned: false. */
function projectSelectionRefusal(error: unknown) {
  if (error instanceof HackCliError) {
    return { ok: false, reason: "project_inspection_failed" } as const;
  }
  throw error;
}

type ProjectArgsOptions = {
  readonly registryPath: string;
  readonly selection: ProjectSelection;
  readonly cwd: string;
  readonly allowUnregistered?: boolean;
  /**
   * Emit `--path=<repo root>` for a projectName selection, for commands
   * (doctor) that accept `--path` but not `--project`.
   */
  readonly selectByPath?: boolean;
};

function resolveProjectArgs(
  opts: ProjectArgsOptions
): Promise<ProjectArgsResolution> {
  return selectProjectArgs(opts).catch(projectSelectionRefusal);
}

async function selectProjectArgs(
  opts: ProjectArgsOptions
): Promise<ProjectArgsResolution> {
  const selection = opts.selection;
  const picked = [
    selection.projectName,
    selection.repoRoot,
    selection.path,
  ].filter((value) => value !== undefined);
  if (picked.length > 1) {
    return { ok: false, reason: "conflicting_project_selection" };
  }

  if (selection.projectName !== undefined) {
    return await resolveProjectNameArgs({
      projectName: selection.projectName,
      registryPath: opts.registryPath,
      selectByPath: opts.selectByPath === true,
    });
  }

  const pathLike = selection.repoRoot ?? selection.path;
  if (pathLike) {
    const absPath = resolve(opts.cwd, pathLike);
    if (!(await pathExists(absPath))) {
      return { ok: false, reason: "path_not_found" };
    }
    if (!opts.allowUnregistered) {
      const allowed = await isPathAllowed({
        absPath,
        registryPath: opts.registryPath,
      });
      if (!allowed) {
        return { ok: false, reason: "path_not_registered" };
      }
    }
    return { ok: true, args: [`--path=${absPath}`] };
  }

  // The CLI owns backend selection. Both input formats work without a
  // registration at the session cwd. A conflict must never select a parent.
  const selected = await discoverProjectInputs({ startDir: opts.cwd });
  if (selected?.kind === "conflict") {
    return { ok: false, reason: "project_input_conflict" };
  }
  if (selected) {
    return { ok: true, args: [] };
  }

  if (!opts.allowUnregistered) {
    const allowed = await isPathAllowed({
      absPath: opts.cwd,
      registryPath: opts.registryPath,
    });
    if (!allowed) {
      return { ok: false, reason: "no_project_context" };
    }
  }

  return { ok: true, args: [`--path=${opts.cwd}`] };
}

async function resolveProjectNameArgs(opts: {
  readonly projectName: string;
  readonly registryPath: string;
  readonly selectByPath: boolean;
}): Promise<ProjectArgsResolution> {
  const name = normalizeProjectName(opts.projectName);
  if (!name) {
    return { ok: false, reason: "invalid_project_name" };
  }
  try {
    const registry = await readProjectsRegistry({
      registryPath: opts.registryPath,
    });
    const project = selectRegisteredProjectByName({
      projects: registry.projects,
      name,
    });
    if (!project) {
      return { ok: false, reason: "project_not_found" };
    }
    // Resolve the registered root exactly as the CLI does. Discovery here
    // could run a stale child's command against its parent instead.
    const inputs = await inspectProjectInputsAtRoot({
      projectRoot: project.repoRoot,
    });
    if (inputs.kind === "conflict") {
      return { ok: false, reason: "project_input_conflict" };
    }
    if (
      inputs.kind !== "native" &&
      !inputs.composeDirectories.includes(project.projectDirName)
    ) {
      return { ok: false, reason: "project_not_found" };
    }
    return {
      ok: true,
      args: [
        opts.selectByPath
          ? `--path=${inputs.projectRoot}`
          : `--project=${name}`,
      ],
    };
  } catch (error) {
    if (
      error instanceof AmbiguousProjectNameError ||
      error instanceof AmbiguousProjectIdError
    ) {
      return { ok: false, reason: "ambiguous_project" };
    }
    throw error;
  }
}

/**
 * Resolve a selection to one registered project name, for commands that select
 * by name only (`hack projects --project`). A path (or, with no selection, the
 * session cwd) selects the registered project whose repo root or project dir
 * contains it; the deepest root wins, and two distinct registrations at that
 * depth are ambiguous. Unregistered paths are refused rather than guessed.
 */
async function resolveRegisteredProjectName(opts: {
  readonly registryPath: string;
  readonly selection: ProjectSelection;
  readonly cwd: string;
}): Promise<ProjectNameResolution> {
  const selection = opts.selection;
  const picked = [
    selection.projectName,
    selection.repoRoot,
    selection.path,
  ].filter((value) => value !== undefined);
  if (picked.length > 1) {
    return { ok: false, reason: "conflicting_project_selection" };
  }

  const registry = await readProjectsRegistry({
    registryPath: opts.registryPath,
  });
  if (selection.projectName !== undefined) {
    const name = normalizeProjectName(selection.projectName);
    if (!name) {
      return { ok: false, reason: "invalid_project_name" };
    }
    try {
      const match = selectRegisteredProjectByName({
        projects: registry.projects,
        name,
      });
      return match
        ? { ok: true, name }
        : { ok: false, reason: "project_not_found" };
    } catch (error) {
      if (
        error instanceof AmbiguousProjectNameError ||
        error instanceof AmbiguousProjectIdError
      ) {
        return { ok: false, reason: "ambiguous_project" };
      }
      throw error;
    }
  }

  const pathLike = selection.repoRoot ?? selection.path;
  const absPath = resolve(opts.cwd, pathLike ?? ".");
  if (pathLike && !(await pathExists(absPath))) {
    return { ok: false, reason: "path_not_found" };
  }
  const notFound: FixedRefusalReason = pathLike
    ? "path_not_registered"
    : "no_project_context";
  const containing = selectContainingRegistrations({
    projects: registry.projects,
    absPath,
  });
  const names = new Set(
    containing.map((project) => normalizeProjectName(project.name))
  );
  if (names.size > 1) {
    return { ok: false, reason: "ambiguous_project" };
  }
  const [name] = [...names];
  return name ? { ok: true, name } : { ok: false, reason: notFound };
}

/** Registrations at the deepest root that contains `absPath`. */
function selectContainingRegistrations(opts: {
  readonly projects: readonly RegisteredProject[];
  readonly absPath: string;
}): RegisteredProject[] {
  let best: RegisteredProject[] = [];
  let bestDepth = -1;
  for (const project of opts.projects) {
    for (const root of [project.repoRoot, project.projectDir]) {
      const resolvedRoot = resolve(root);
      if (!isPathWithin({ parent: resolvedRoot, child: opts.absPath })) {
        continue;
      }
      const depth = resolvedRoot.length;
      if (depth > bestDepth) {
        best = [project];
        bestDepth = depth;
      } else if (depth === bestDepth && !best.includes(project)) {
        best.push(project);
      }
    }
  }
  return best;
}

async function isPathAllowed(opts: {
  readonly registryPath: string;
  readonly absPath: string;
}): Promise<boolean> {
  const roots = await readAllowedRoots(opts.registryPath);
  if (roots.length === 0) {
    return false;
  }
  return roots.some((root) =>
    isPathWithin({ parent: root, child: opts.absPath })
  );
}

async function readAllowedRoots(registryPath: string): Promise<string[]> {
  const registry = await readProjectsRegistry({ registryPath });
  const roots = new Set<string>();
  for (const project of registry.projects) {
    roots.add(resolve(project.repoRoot));
    roots.add(resolve(project.projectDir));
  }
  return [...roots];
}

function isPathWithin(opts: {
  readonly parent: string;
  readonly child: string;
}): boolean {
  const rel = relative(opts.parent, opts.child);
  if (rel === "") {
    return true;
  }
  return !(rel.startsWith("..") || isAbsolute(rel));
}

async function runHackCommand(opts: {
  readonly context: McpSessionContext;
  readonly signal: AbortSignal;
  readonly tool: string;
  readonly args: readonly string[];
  readonly cwd?: string;
  readonly timeoutMs?: number;
  /** Reads are not audited; every other call is. */
  readonly audit?: boolean;
  /** Value-free text recorded in the audit log instead of the argv. */
  readonly auditCommand?: string;
  readonly extraEnv?: Readonly<Record<string, string>>;
}): Promise<HackCommandResult> {
  const work = async () => {
    const invocation = await resolveHackInvocation(opts.context);
    opts.signal.throwIfAborted();
    const cmd = [invocation.bin, ...invocation.args, ...opts.args];
    const proc = Bun.spawn(cmd, {
      detached: true,
      cwd: opts.cwd ?? opts.context.cwd,
      env: hackReexecEnvironment({
        ...buildChildEnv(opts.context.env),
        ...opts.extraEnv,
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });

    const timeoutMs = opts.timeoutMs ?? DEFAULT_CMD_TIMEOUT_MS;
    let stopReason: string | null = null;
    const lifetime = superviseMcpCommand({
      proc,
      signal: opts.signal,
      timeoutMs,
      onStop: (reason) => {
        stopReason = reason;
      },
    });
    const output = createMcpOutputBudget({
      onLimit: () => lifetime.stop("output_limit"),
    });
    let stdout: string;
    let stderr: string;
    let exitCode: number;
    try {
      [stdout, stderr, exitCode] = await Promise.all([
        streamToText(output.wrap(proc.stdout)),
        streamToText(output.wrap(proc.stderr)),
        proc.exited,
      ]);
    } finally {
      lifetime.dispose();
    }

    if (output.exceeded()) {
      exitCode = 1;
      stderr +=
        "\nMCP output exceeded the 8 MiB capture limit; use the CLI for full output.\n";
    }
    const timedOut = (stopReason as string | null) === "timeout";
    if (timedOut) {
      // A child that handles SIGTERM by exiting 0, or a leader that exited 0
      // while a descendant held the output open, did not finish its work:
      // a timeout is never a success. 124 is timeout(1)'s status.
      if (exitCode === 0) {
        exitCode = 124;
      }
      // Exit 143 alone does not say who stopped it: name the server's limit.
      stderr += `\nStopped by the MCP server after timeoutMs (${timeoutMs} ms). Pass a larger timeoutMs (at most ${MCP_INPUT_CEILINGS.timeoutMs}) or start it in the background with hack.project.command.start.\n`;
    }
    const command = formatCommand(cmd);
    if (opts.audit !== false) {
      await appendAuditLog({
        hackHome: opts.context.hackHome,
        tool: opts.tool,
        command: opts.auditCommand ?? command,
        exitCode,
      });
    }

    return {
      command,
      exitCode,
      stdout,
      stderr,
      ...(output.exceeded() ? { outputTruncated: true } : {}),
      ...(timedOut ? { timedOut: true } : {}),
    };
  };
  // A session that closes mid-call still drains the call: its process group
  // is stopped and its audit line written before the CLI exits.
  const call = opts.context.admission
    ? opts.context.admission.run(work)
    : work();
  holdProcessUntil(call);
  return await call;
}

type HackLogCollection = {
  readonly outputTruncated?: boolean;
  readonly command: string;
  readonly exitCode: number;
  readonly stdout: string;
  readonly stderr: string;
  readonly events: readonly Record<string, unknown>[];
  readonly stopReason: McpLogStopReason;
  readonly durationMs: number;
  readonly outcome: McpLogOutcome;
};

/**
 * Run `hack logs --json` and collect its stream events under the contract in
 * `logs-contract.ts`. `maxEvents` counts `type: "log"` events only; `timeoutMs`
 * bounds the whole collection; the shared byte budget cuts on a UTF-8 code
 * point boundary. Nothing outlives the call: a later call, in this session or
 * a reconnected one, starts a new backend stream (no cursor, no replay).
 */
async function runHackLogCollect(opts: {
  readonly context: McpSessionContext;
  readonly signal: AbortSignal;
  readonly tool: string;
  readonly args: readonly string[];
  readonly maxEvents?: number;
  readonly timeoutMs: number;
}): Promise<HackLogCollection> {
  const work = async (): Promise<HackLogCollection> => {
    const invocation = await resolveHackInvocation(opts.context);
    opts.signal.throwIfAborted();
    const cmd = [invocation.bin, ...invocation.args, ...opts.args];
    const proc = Bun.spawn(cmd, {
      detached: true,
      cwd: opts.context.cwd,
      env: hackReexecEnvironment(buildChildEnv(opts.context.env)),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    });

    const { maxEvents } = opts;
    const start = Date.now();

    const events: Record<string, unknown>[] = [];
    const stdoutLines: string[] = [];
    const stderrLines: string[] = [];

    let stopReason: McpLogStopReason = "eof";
    // Set once a server stop can have reached the child. Later failure events
    // may describe that stop. A byte cut is the exception: the retained prefix
    // was written before the child was signalled, and nothing is retained after
    // it, so failure evidence in that prefix still counts.
    let failureEvidenceClosed = false;
    let logCount = 0;
    let backendFailureObserved = false;

    const lifetime = superviseMcpCommand({
      proc,
      signal: opts.signal,
      timeoutMs: opts.timeoutMs,
      onStop: (reason) => {
        stopReason = toLogStopReason(reason);
        if (stopReason !== "output_limit") {
          failureEvidenceClosed = true;
        }
      },
    });

    const output = createMcpOutputBudget({
      codePointSafe: true,
      onLimit: () => lifetime.stop("output_limit"),
    });
    /** Record one stream event; true once the log-event bound is reached. */
    const recordEvent = (event: Record<string, unknown>): boolean => {
      events.push(event);
      const observed = observeLogStreamEvent(event);
      if (observed.backendFailure && !failureEvidenceClosed) {
        backendFailureObserved = true;
      }
      if (observed.isLog) {
        logCount += 1;
      }
      return maxEvents !== undefined && logCount >= maxEvents;
    };
    const stdoutTask = (async () => {
      for await (const line of readLinesFromStream(output.wrap(proc.stdout))) {
        stdoutLines.push(line);
        const parsed = parseJsonLine(line.trim());
        if (parsed && recordEvent(parsed)) {
          lifetime.stop("max_events");
          break;
        }
      }
    })();

    const stderrTask = (async () => {
      for await (const line of readLinesFromStream(output.wrap(proc.stderr))) {
        stderrLines.push(line);
      }
    })();

    let exitCode: number;
    try {
      [exitCode] = await Promise.all([proc.exited, stdoutTask, stderrTask]);
    } finally {
      lifetime.dispose();
    }

    if (output.exceeded()) {
      stderrLines.push(
        "MCP output exceeded the 8 MiB capture limit; narrow the request with tail, since, until or service, or use the CLI for full output."
      );
    }
    const command = formatCommand(cmd);
    await appendAuditLog({
      hackHome: opts.context.hackHome,
      tool: opts.tool,
      command,
      exitCode,
    });

    return {
      command,
      exitCode,
      stdout: joinLines(stdoutLines),
      stderr: joinLines(stderrLines),
      events,
      ...(output.exceeded() ? { outputTruncated: true } : {}),
      stopReason,
      durationMs: Date.now() - start,
      outcome: classifyLogCollection({
        stopReason,
        exitCode,
        backendFailureObserved,
        limits: {
          ...(maxEvents === undefined ? {} : { maxEvents }),
          timeMs: opts.timeoutMs,
          bytes: MCP_OUTPUT_LIMIT_BYTES,
        },
      }),
    };
  };
  // A session that closes mid-call still drains the call: its process group
  // is stopped and its audit line written before the CLI exits.
  const call = opts.context.admission
    ? opts.context.admission.run(work)
    : work();
  holdProcessUntil(call);
  return await call;
}

function formatCommand(parts: readonly string[]): string {
  return parts
    .map((part) => (part.includes(" ") ? JSON.stringify(part) : part))
    .join(" ");
}

function parseJson(text: string): Record<string, unknown> | null {
  const trimmed = text.trim();
  if (trimmed.length === 0) {
    return null;
  }
  try {
    const parsed: unknown = JSON.parse(trimmed);
    return isRecord(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

function parseJsonLine(line: string): Record<string, unknown> | null {
  if (line.length === 0) {
    return null;
  }
  try {
    const parsed: unknown = JSON.parse(line);
    return isRecord(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

function joinLines(lines: readonly string[]): string {
  if (lines.length === 0) {
    return "";
  }
  return `${lines.join("\n")}\n`;
}

async function streamToText(
  stream: ReadableStream<Uint8Array> | null
): Promise<string> {
  if (!stream) {
    return "";
  }
  return await new Response(stream).text();
}

async function appendAuditLog(opts: {
  readonly hackHome: string;
  readonly tool: string;
  readonly command: string;
  readonly exitCode: number;
}): Promise<void> {
  const logPath = resolve(opts.hackHome, "mcp-audit.log");
  try {
    await ensureDir(dirname(logPath));
    const payload = {
      ts: new Date().toISOString(),
      tool: opts.tool,
      command: opts.command,
      exit_code: opts.exitCode,
    };
    // Created 0600: audit lines can describe what ran.
    await appendFile(logPath, `${JSON.stringify(payload)}\n`, { mode: 0o600 });
    // A log created before this rule keeps its old mode until tightened.
    await chmod(logPath, 0o600).catch(() => undefined);
  } catch {
    return;
  }
}

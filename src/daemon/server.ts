// biome-ignore-all lint/complexity/noExcessiveCognitiveComplexity: The unsupported experimental gateway server keeps auth and route fan-out inline for traceability.

import { Buffer } from "node:buffer";
import { rmdir } from "node:fs/promises";
import { userInfo } from "node:os";
import { dirname, relative, resolve } from "node:path";
import type { ServerWebSocket } from "bun";
import {
  DAEMON_PROCESS_TITLE,
  GLOBAL_CONFIG_FILENAME,
  GLOBAL_DAEMON_DIR_NAME,
  GLOBAL_HACK_DIR_NAME,
} from "../constants.ts";
import { loadExtensionManagerForDaemon } from "../control-plane/extensions/daemon.ts";
import { appendGatewayAuditEntry } from "../control-plane/extensions/gateway/audit.ts";
import { authenticateGatewayRequest } from "../control-plane/extensions/gateway/auth.ts";
import type { GatewayProject } from "../control-plane/extensions/gateway/config.ts";
import { resolveGatewayConfig } from "../control-plane/extensions/gateway/config.ts";
import { createJobStore } from "../control-plane/extensions/supervisor/job-store.ts";
import { createSupervisorService } from "../control-plane/extensions/supervisor/service.ts";
import type {
  ShellAttachment,
  ShellMeta,
} from "../control-plane/extensions/supervisor/shell-service.ts";
import { createShellService } from "../control-plane/extensions/supervisor/shell-service.ts";
import {
  type ControlPlaneConfig,
  readControlPlaneConfig,
} from "../control-plane/sdk/config.ts";
import { ensureDir } from "../lib/fs.ts";
import { HACK_VERSION } from "../lib/hack-version.ts";
import { holdProcessUntil } from "../lib/process-exit.ts";
import { resolveRegisteredProjectById } from "../lib/projects-registry.ts";
import { runAutostartAtLogin } from "./autostart.ts";
import {
  evaluateGatewayRouteAccess,
  validateControlPlaneRouteTarget,
} from "./control-plane-route-validation.ts";
import {
  type DockerEventWatcher,
  dockerHealthChange,
  shouldRefreshForDockerEvent,
  startDockerEventWatcher,
} from "./docker-events.ts";
import { gatewayProjectsPayload } from "./gateway-projects-payload.ts";
import { createDaemonLogger } from "./logger.ts";
import {
  createLoginAutostart,
  isLoginServiceAutostart,
} from "./login-autostart.ts";
import { type DaemonPaths, daemonRuntimeSocketDir } from "./paths.ts";
import { removeFileIfExists, writeDaemonPid } from "./process.ts";
import {
  PROJECTS_WAIT_MAX_MS,
  parseProjectsWait,
  resolveProjectsPayload,
} from "./projects-wait.ts";
import { createRefreshScheduler } from "./refresh-scheduler.ts";
import {
  type RequestTargetProxy,
  startRequestTargetProxy,
} from "./request-target-proxy.ts";
import { handleEnvRoutes } from "./routes/env.ts";
import { handleNodeRoutes } from "./routes/node.ts";
import { handleSessionRoutes } from "./routes/sessions.ts";
import type { RuntimeHealth } from "./runtime-cache.ts";
import { createRuntimeCache } from "./runtime-cache.ts";
import {
  diagnoseDaemonSocketPathLengths,
  restrictSocketMode,
  secureDaemonDirectory,
  secureRuntimeSocketDirectory,
  writeSocketPathRecord,
} from "./socket-permissions.ts";

type DaemonMetrics = {
  readonly startedAtMs: number;
  lastEventAtMs: number | null;
  eventsSeen: number;
  eventsIgnored: number;
  eventsRelevant: number;
  streamsActive: number;
  lastRefreshAtMs: number | null;
  refreshCount: number;
  refreshRequests: number;
  refreshRequestsCoalesced: number;
  refreshFailures: number;
  lastProjectsSerializationMs: number | null;
  lastProjectsResponseBytes: number | null;
};

/**
 * A `/v1/projects?wait=` long-poll can last PROJECTS_WAIT_MAX_MS. Bun's default
 * 10 s idle limit closes it, and `server.timeout(request)` cannot raise that
 * limit (checked on Bun 1.4.4). Bun honours `idleTimeout` on unix sockets,
 * although its types declare it only for host/port servers, hence the helper.
 * The daemon socket is owner-only.
 */
function withLongPollIdleTimeout<T extends object>(options: T): T {
  return Object.assign(options, {
    idleTimeout: Math.ceil(PROJECTS_WAIT_MAX_MS / 1000) + 15,
  });
}

export async function runDaemon({
  paths,
  foreground,
}: {
  readonly paths: DaemonPaths;
  readonly foreground: boolean;
}): Promise<void> {
  process.title = DAEMON_PROCESS_TITLE;

  await ensureDir(paths.root);
  // Before any socket is bound: the local API is unauthenticated.
  await secureDaemonDirectory({ root: paths.root });
  const socketPathLengthError = diagnoseDaemonSocketPathLengths({ paths });
  if (socketPathLengthError !== null) {
    throw new Error(socketPathLengthError);
  }
  const runtimeSocketDir = daemonRuntimeSocketDir(paths);
  if (runtimeSocketDir !== null) {
    await secureRuntimeSocketDirectory({ socketDir: runtimeSocketDir });
  }
  const socketRedirected = dirname(paths.socketPath) !== paths.root;
  if (socketRedirected) {
    await writeSocketPathRecord({
      recordPath: paths.socketPathRecordPath,
      socketPath: paths.socketPath,
    });
  } else {
    await removeFileIfExists({ path: paths.socketPathRecordPath });
  }
  await removeFileIfExists({ path: paths.socketPath });
  await writeDaemonPid({ pidPath: paths.pidPath, pid: process.pid });

  const logger = createDaemonLogger({ logPath: paths.logPath, foreground });
  const controlPlane = await loadExtensionManagerForDaemon({ logger });
  if (controlPlane.configError) {
    logger.warn({
      message: `Control plane config error: ${controlPlane.configError}`,
    });
  }
  for (const warning of controlPlane.warnings) {
    logger.warn({ message: warning });
  }
  const supervisor = createSupervisorService({ logger });
  const shells = createShellService({ logger });
  const metrics: DaemonMetrics = {
    startedAtMs: Date.now(),
    lastEventAtMs: null,
    eventsSeen: 0,
    eventsIgnored: 0,
    eventsRelevant: 0,
    streamsActive: 0,
    lastRefreshAtMs: null,
    refreshCount: 0,
    refreshRequests: 0,
    refreshRequestsCoalesced: 0,
    refreshFailures: 0,
    lastProjectsSerializationMs: null,
    lastProjectsResponseBytes: null,
  };

  const loginAutostart = createLoginAutostart({
    enabled: isLoginServiceAutostart({ env: process.env }),
    run: async (signal) => {
      const home = userInfo().homedir;
      if (
        paths.root !==
        resolve(home, GLOBAL_HACK_DIR_NAME, GLOBAL_DAEMON_DIR_NAME)
      ) {
        throw new Error(
          "Login service daemon state root is not the default machine root."
        );
      }
      const config = await readControlPlaneConfig({
        globalConfigPath: resolve(dirname(paths.root), GLOBAL_CONFIG_FILENAME),
        strict: true,
      });
      if (config.parseError) {
        throw new Error(
          "Autostart service configuration is invalid; no project start ran."
        );
      }
      return await runAutostartAtLogin({
        signal,
        runtime: {
          home,
          hackHome: dirname(paths.root),
          serviceOrigin: true,
          platform: process.platform,
          engineWaitMs: config.config.daemon.autostartEngineWaitMs,
        },
      });
    },
    onError: () =>
      logger.warn({
        message:
          "Autostart could not complete; inspect hack autostart list or run hack autostart run --no-interactive. Values omitted.",
      }),
  });

  const cache = createRuntimeCache({
    onRefresh: (snapshot) => {
      loginAutostart.observeEngine(snapshot.health.ok);
      metrics.lastRefreshAtMs =
        snapshot.health.checkedAtMs ?? snapshot.updatedAtMs;
      metrics.refreshCount += 1;
      if (!snapshot.health.ok) {
        metrics.refreshFailures += 1;
      }
    },
  });

  await cache.refresh({ reason: "startup" });

  const gatewayResolution = await resolveGatewayConfig();
  for (const warning of gatewayResolution.warnings) {
    logger.warn({ message: warning });
  }

  const refreshScheduler = createRefreshScheduler({
    refresh: async ({ reason, forceInspect }) => {
      await cache.refresh({ reason, forceInspect });
    },
    onRequest: ({ coalesced }) => {
      metrics.refreshRequests += 1;
      if (coalesced) {
        metrics.refreshRequestsCoalesced += 1;
      }
    },
    onRefreshFinish: ({ error }) => {
      if (error) {
        metrics.refreshFailures += 1;
      }
    },
  });

  const dockerEventsDisabled = parseBoolean({
    value: process.env.HACK_DAEMON_DISABLE_DOCKER_EVENTS ?? null,
  });
  const watcher: DockerEventWatcher = dockerEventsDisabled
    ? createNoopDockerEventWatcher()
    : startDockerEventWatcher({
        onEvent: (event) => {
          metrics.eventsSeen += 1;
          metrics.lastEventAtMs = Date.now();
          if (!shouldRefreshForDockerEvent({ event })) {
            metrics.eventsIgnored += 1;
            return;
          }
          metrics.eventsRelevant += 1;
          const health = dockerHealthChange(event);
          if (health?.id) {
            cache.noteHealthChange(health.id);
          }
          refreshScheduler.request({
            reason: "event",
            // Without an exact ID, reconcile the whole inventory.
            urgency: health && !health.id ? "immediate" : "debounced",
          });
        },
        onError: (message) =>
          logger.warn({ message: `docker events: ${message}` }),
        onExit: (exitCode, info) => {
          if (!info?.hasError) {
            logger.warn({ message: `docker events exited (${exitCode})` });
          }
          refreshScheduler.request({
            reason: "events-exit",
            urgency: "immediate",
          });
        },
        onRecover: ({ failures }) => {
          logger.info({
            message: `docker events recovered after ${failures} failed attempt${failures === 1 ? "" : "s"}`,
          });
          refreshScheduler.request({
            reason: "events-recover",
            urgency: "immediate",
          });
        },
      });
  if (dockerEventsDisabled) {
    logger.info({
      message:
        "Docker event watcher disabled by HACK_DAEMON_DISABLE_DOCKER_EVENTS.",
    });
  }

  const refreshIntervalMs = 30_000;
  const refreshInterval = setInterval(() => {
    refreshScheduler.request({ reason: "interval", urgency: "immediate" });
  }, refreshIntervalMs);

  const requestContext = {
    metrics,
    version: HACK_VERSION,
    pid: process.pid,
    cache,
    supervisor,
    shells,
  };
  const { daemonInternalSocketPath, gatewayInternalSocketPath } = paths;
  await removeFileIfExists({ path: daemonInternalSocketPath });
  await removeFileIfExists({ path: gatewayInternalSocketPath });

  const websocketHandlers = {
    open: (ws: ServerWebSocket<unknown>) => {
      const state = ws.data as ControlPlaneWsState | undefined;
      if (!state) {
        ws.close(1008, "missing_state");
        return;
      }
      state.connectedAt = Date.now();
      metrics.streamsActive += 1;

      if (state.kind === "shell") {
        const decoder = new TextDecoder();
        const attachment = shells.attachShell({
          shellId: state.shellId,
          onData: (data) => {
            ws.send(
              JSON.stringify({
                type: "output",
                data: decoder.decode(data),
              })
            );
          },
          onExit: (exitCode, signal) => {
            ws.send(
              JSON.stringify({
                type: "exit",
                exitCode,
                signal,
              })
            );
          },
        });
        if (!attachment) {
          ws.close(1008, "shell_not_found");
          return;
        }
        state.attachment = attachment;
        ws.send(
          JSON.stringify(buildShellReadyMessage({ meta: attachment.meta }))
        );
      }
    },
    message: async (
      ws: ServerWebSocket<unknown>,
      message: string | Uint8Array
    ) => {
      await handleWebSocketMessage({ ws, message });
    },
    close: (ws: ServerWebSocket<unknown>) => {
      const state = ws.data as ControlPlaneWsState | undefined;
      if (!state) {
        return;
      }
      if (state.kind === "job") {
        stopJobStream({ state });
      } else if (state.attachment) {
        state.attachment.detach();
      }
      metrics.streamsActive = Math.max(0, metrics.streamsActive - 1);
    },
  };

  let server: ReturnType<typeof Bun.serve>;
  let daemonProxy: RequestTargetProxy | null = null;
  server = Bun.serve(
    withLongPollIdleTimeout({
      unix: daemonInternalSocketPath,
      fetch: (req) =>
        handleRequest({
          req,
          server,
          ...requestContext,
        }),
      websocket: websocketHandlers,
    })
  );
  await restrictSocketMode({ path: daemonInternalSocketPath });
  try {
    daemonProxy = await startRequestTargetProxy({
      listen: { unix: paths.socketPath },
      target: { unix: daemonInternalSocketPath },
    });
    await restrictSocketMode({ path: paths.socketPath });
  } catch (error) {
    server.stop();
    await removeFileIfExists({ path: daemonInternalSocketPath });
    if (socketRedirected) {
      await removeFileIfExists({ path: paths.socketPathRecordPath });
    }
    if (runtimeSocketDir !== null) {
      await rmdir(runtimeSocketDir).catch(() => undefined);
    }
    throw error;
  }

  let gatewayServer: ReturnType<typeof Bun.serve> | null = null;
  let gatewayProxy: RequestTargetProxy | null = null;
  if (gatewayResolution.config.enabled) {
    try {
      gatewayServer = Bun.serve({
        unix: gatewayInternalSocketPath,
        fetch: (req) => {
          if (!gatewayServer) {
            return jsonResponse({ error: "gateway_uninitialized" }, 500);
          }
          return handleGatewayRequest({
            req,
            server: gatewayServer,
            gatewayConfig: gatewayResolution.config,
            enabledProjects: gatewayResolution.enabledProjects,
            gatewayRoot: paths.root,
            ...requestContext,
          });
        },
        websocket: websocketHandlers,
      });
      await restrictSocketMode({ path: gatewayInternalSocketPath });
      gatewayProxy = await startRequestTargetProxy({
        listen: {
          host: gatewayResolution.config.bind,
          port: gatewayResolution.config.port,
        },
        target: { unix: gatewayInternalSocketPath },
      });
      logger.info({
        message: `Gateway listening on ${gatewayResolution.config.bind}:${gatewayResolution.config.port}`,
      });
      logger.info({
        message: `Gateway projects enabled: ${gatewayResolution.enabledProjects.length}`,
      });
    } catch (error: unknown) {
      gatewayServer?.stop();
      gatewayServer = null;
      gatewayProxy = null;
      await removeFileIfExists({ path: gatewayInternalSocketPath });
      const message = error instanceof Error ? error.message : String(error);
      logger.error({ message: `Failed to start gateway: ${message}` });
    }
  }

  const shutdown = async ({ reason }: { readonly reason: string }) => {
    logger.warn({ message: `Shutting down hackd (${reason})` });
    clearInterval(refreshInterval);
    await loginAutostart.stop();
    refreshScheduler.stop();
    watcher.stop();
    await daemonProxy?.close();
    await gatewayProxy?.close();
    server.stop();
    gatewayServer?.stop();
    await removeFileIfExists({ path: daemonInternalSocketPath });
    await removeFileIfExists({ path: gatewayInternalSocketPath });
    await removeFileIfExists({ path: paths.socketPath });
    await removeFileIfExists({ path: paths.socketPathRecordPath });
    await removeFileIfExists({ path: paths.pidPath });
    if (runtimeSocketDir !== null) {
      await rmdir(runtimeSocketDir).catch(() => undefined);
    }
    await logger.flush();
    process.exit(0);
  };

  process.on("SIGTERM", () => void shutdown({ reason: "SIGTERM" }));
  process.on("SIGINT", () => void shutdown({ reason: "SIGINT" }));

  logger.info({
    message: `hackd started (pid ${process.pid}, version ${HACK_VERSION})`,
  });
  loginAutostart.start();
  // The daemon serves until `shutdown` exits the process; the command that
  // started it returns now, so hold the CLI's explicit exit open forever.
  holdProcessUntil(new Promise<never>(() => undefined));
}

async function handleRequest({
  req,
  server,
  metrics,
  version,
  pid,
  cache,
  supervisor,
  shells,
}: {
  readonly req: Request;
  readonly server: ReturnType<typeof Bun.serve>;
  readonly metrics: DaemonMetrics;
  readonly version: string;
  readonly pid: number;
  readonly cache: ReturnType<typeof createRuntimeCache>;
  readonly supervisor: ReturnType<typeof createSupervisorService>;
  readonly shells: ReturnType<typeof createShellService>;
}): Promise<Response> {
  const allowedMethods = new Set(["GET", "POST"]);
  if (!allowedMethods.has(req.method)) {
    return jsonResponse({ error: "method_not_allowed" }, 405);
  }

  const url = new URL(req.url);
  const extensionResponse = await routeExtensionRequest({
    req,
    url,
    server,
    supervisor,
    shells,
    version,
    pid,
    startedAtMs: metrics.startedAtMs,
  });
  if (extensionResponse) {
    return extensionResponse;
  }

  if (url.pathname === "/v1/status") {
    return jsonResponse({
      status: "ok",
      version,
      pid,
      started_at: new Date(metrics.startedAtMs).toISOString(),
      uptime_ms: Date.now() - metrics.startedAtMs,
    });
  }

  if (url.pathname === "/v1/metrics") {
    const snapshot = cache.getSnapshot();
    const diagnostics = cache.getDiagnostics();
    const cacheUpdatedAtMs = snapshot?.updatedAtMs ?? null;
    const runtimeHealth = formatRuntimeHealth({
      health: snapshot?.health ?? null,
    });
    return jsonResponse({
      status: "ok",
      started_at: new Date(metrics.startedAtMs).toISOString(),
      uptime_ms: Date.now() - metrics.startedAtMs,
      cache_updated_at: cacheUpdatedAtMs
        ? new Date(cacheUpdatedAtMs).toISOString()
        : null,
      cache_age_ms: cacheUpdatedAtMs ? Date.now() - cacheUpdatedAtMs : null,
      last_refresh_at: metrics.lastRefreshAtMs
        ? new Date(metrics.lastRefreshAtMs).toISOString()
        : null,
      refresh_count: metrics.refreshCount,
      refresh_requests: metrics.refreshRequests,
      refresh_requests_coalesced: metrics.refreshRequestsCoalesced,
      refresh_failures: metrics.refreshFailures,
      refresh_in_flight: diagnostics.refreshInFlight,
      last_refresh_phases_ms: diagnostics.lastRefreshPhasesMs,
      last_projects_serialization_ms: metrics.lastProjectsSerializationMs,
      last_projects_response_bytes: metrics.lastProjectsResponseBytes,
      last_refresh_duration_ms: diagnostics.lastRefreshDurationMs,
      max_refresh_duration_ms: diagnostics.maxRefreshDurationMs,
      last_event_at: metrics.lastEventAtMs
        ? new Date(metrics.lastEventAtMs).toISOString()
        : null,
      events_seen: metrics.eventsSeen,
      events_relevant: metrics.eventsRelevant,
      events_ignored: metrics.eventsIgnored,
      inspect_calls: diagnostics.inspectCalls,
      inspect_ids: diagnostics.inspectIds,
      inspect_cache_hits: diagnostics.inspectCacheHits,
      inspect_cache_misses: diagnostics.inspectCacheMisses,
      inspect_full_refreshes: diagnostics.inspectFullRefreshes,
      streams_active: metrics.streamsActive,
      runtime_ok: runtimeHealth.ok,
      runtime_error: runtimeHealth.error,
      runtime_checked_at: runtimeHealth.checkedAt,
      runtime_last_ok_at: runtimeHealth.lastOkAt,
      runtime_reset_at: runtimeHealth.lastResetAt,
      runtime_reset_count: runtimeHealth.resetCount,
      runtime_reset_summary: runtimeHealth.lastResetSummary,
      runtime_reset_changes: runtimeHealth.lastResetChanges,
      runtime_last_repair_at: runtimeHealth.lastRepairAt,
      runtime_repair_action: runtimeHealth.lastRepairAction,
      runtime_repair_outcome: runtimeHealth.lastRepairOutcome,
      runtime_next_step: runtimeHealth.nextStep,
    });
  }

  if (url.pathname === "/v1/projects") {
    const filter = normalizeQueryParam({
      value: url.searchParams.get("filter"),
    });
    const includeGlobal = parseBoolean({
      value: url.searchParams.get("include_global"),
    });
    const includeUnregistered = parseBoolean({
      value: url.searchParams.get("include_unregistered"),
    });
    const includeMeta = parseBoolean({
      value: url.searchParams.get("include_meta"),
    });
    const summary = parseBoolean({ value: url.searchParams.get("summary") });
    if (summary && includeMeta) {
      return jsonResponse({ error: "summary_incompatible_with_meta" }, 400);
    }
    const wait = parseProjectsWait(url.searchParams);
    if (wait.kind === "invalid") {
      return jsonResponse({ error: wait.error }, 400);
    }
    const profile = parseBoolean({ value: url.searchParams.get("profile") });
    const payload = await resolveProjectsPayload({
      build: () =>
        cache.getProjectsPayload({
          filter,
          includeGlobal,
          includeUnregistered,
          includeMeta,
          summary,
          profile,
        }),
      wait,
      refreshGeneration: cache.refreshGeneration,
      nextRefresh: cache.nextRefresh,
      signal: req.signal,
    });
    const started = performance.now();
    const body = JSON.stringify(payload);
    metrics.lastProjectsSerializationMs = performance.now() - started;
    metrics.lastProjectsResponseBytes = Buffer.byteLength(body);
    const response = new Response(body, {
      headers: {
        "Content-Type": "application/json",
        "Cache-Control": "no-store",
      },
    });
    return response;
  }

  if (url.pathname === "/v1/ps") {
    const composeProject = normalizeQueryParam({
      value: url.searchParams.get("compose_project"),
    });
    if (!composeProject) {
      return jsonResponse({ error: "missing_compose_project" }, 400);
    }
    const project =
      normalizeQueryParam({ value: url.searchParams.get("project") }) ??
      composeProject;
    const branch = normalizeQueryParam({
      value: url.searchParams.get("branch"),
    });
    const payload = cache.getPsPayload({
      composeProject,
      project,
      branch,
    });
    return jsonResponse(payload);
  }

  return jsonResponse({ error: "not_found" }, 404);
}

async function routeExtensionRequest(input: {
  readonly req: Request;
  readonly url: URL;
  readonly server: ReturnType<typeof Bun.serve>;
  readonly supervisor: ReturnType<typeof createSupervisorService>;
  readonly shells: ReturnType<typeof createShellService>;
  readonly version: string;
  readonly pid: number;
  readonly startedAtMs: number;
}): Promise<Response | null> {
  const controlPlaneResponse = await handleControlPlaneRequest({
    req: input.req,
    url: input.url,
    server: input.server,
    supervisor: input.supervisor,
    shells: input.shells,
  });
  if (controlPlaneResponse) {
    return controlPlaneResponse;
  }

  const nodeResponse = await handleNodeRoutes({
    req: input.req,
    url: input.url,
    version: input.version,
    pid: input.pid,
    startedAtMs: input.startedAtMs,
  });
  if (nodeResponse) {
    return nodeResponse;
  }

  const sessionResponse = await handleSessionRoutes({
    req: input.req,
    url: input.url,
  });
  if (sessionResponse) {
    return sessionResponse;
  }
  return await handleEnvRoutes({ req: input.req, url: input.url });
}

async function handleGatewayRequest(opts: {
  readonly req: Request;
  readonly server: ReturnType<typeof Bun.serve>;
  readonly gatewayConfig: ControlPlaneConfig["gateway"];
  readonly enabledProjects: readonly GatewayProject[];
  readonly gatewayRoot: string;
  readonly metrics: DaemonMetrics;
  readonly version: string;
  readonly pid: number;
  readonly cache: ReturnType<typeof createRuntimeCache>;
  readonly supervisor: ReturnType<typeof createSupervisorService>;
  readonly shells: ReturnType<typeof createShellService>;
}): Promise<Response> {
  const url = new URL(opts.req.url);
  const isWebSocket =
    opts.req.headers.get("upgrade")?.toLowerCase() === "websocket";
  const auditPath = sanitizeGatewayAuditPath({ url });
  const auth = await authenticateGatewayRequest({
    rootDir: opts.gatewayRoot,
    headers: opts.req.headers,
    url,
    allowQueryToken: isWebSocket,
  });
  const remote = opts.server.requestIP(opts.req);
  const remoteAddress = remote?.address;
  const userAgent = opts.req.headers.get("user-agent") ?? undefined;
  let enabledProjectIds = new Set(
    opts.enabledProjects.map((project) => project.projectId)
  );

  if (!auth.ok) {
    const status = 401;
    const response = jsonResponse(
      { error: auth.reason === "missing" ? "missing_token" : "invalid_token" },
      status
    );
    void appendGatewayAuditEntry({
      rootDir: opts.gatewayRoot,
      entry: {
        ts: new Date().toISOString(),
        method: opts.req.method,
        path: auditPath,
        status,
        ...(remoteAddress ? { remoteAddress } : {}),
        ...(userAgent ? { userAgent } : {}),
      },
    });
    return response;
  }

  const routeTarget = validateControlPlaneRouteTarget({ url });
  if (!routeTarget.ok) {
    const response = jsonResponse(
      { error: routeTarget.error },
      routeTarget.status
    );
    void appendGatewayAuditEntry({
      rootDir: opts.gatewayRoot,
      entry: {
        ts: new Date().toISOString(),
        tokenId: auth.tokenId,
        method: opts.req.method,
        path: auditPath,
        status: routeTarget.status,
        ...(remoteAddress ? { remoteAddress } : {}),
        ...(userAgent ? { userAgent } : {}),
      },
    });
    return response;
  }

  const gatewayProjectId = routeTarget.target.projectId;

  if (gatewayProjectId && !enabledProjectIds.has(gatewayProjectId)) {
    const refreshed = await resolveGatewayConfig();
    enabledProjectIds = new Set(
      refreshed.enabledProjects.map((project) => project.projectId)
    );
  }

  const gatewayAccess = evaluateGatewayRouteAccess({
    method: opts.req.method,
    url,
    allowWrites: opts.gatewayConfig.allowWrites,
    enabledProjectIds,
    scope: auth.scope,
  });
  if (!gatewayAccess.ok) {
    const response = jsonResponse(
      { error: gatewayAccess.error },
      gatewayAccess.status
    );
    void appendGatewayAuditEntry({
      rootDir: opts.gatewayRoot,
      entry: {
        ts: new Date().toISOString(),
        tokenId: auth.tokenId,
        method: opts.req.method,
        path: auditPath,
        status: gatewayAccess.status,
        ...(remoteAddress ? { remoteAddress } : {}),
        ...(userAgent ? { userAgent } : {}),
      },
    });
    return response;
  }

  if (url.pathname === "/v1/projects") {
    const filter = normalizeQueryParam({
      value: url.searchParams.get("filter"),
    });
    const includeGlobal = parseBoolean({
      value: url.searchParams.get("include_global"),
    });
    const includeMeta = parseBoolean({
      value: url.searchParams.get("include_meta"),
    });
    const payload = await opts.cache.getProjectsPayload({
      filter,
      includeGlobal,
      includeUnregistered: false,
      includeMeta,
    });
    return jsonResponse(gatewayProjectsPayload({ payload, enabledProjectIds }));
  }

  const response = await handleRequest({
    req: opts.req,
    server: opts.server,
    metrics: opts.metrics,
    version: opts.version,
    pid: opts.pid,
    cache: opts.cache,
    supervisor: opts.supervisor,
    shells: opts.shells,
  });

  void appendGatewayAuditEntry({
    rootDir: opts.gatewayRoot,
    entry: {
      ts: new Date().toISOString(),
      tokenId: auth.tokenId,
      method: opts.req.method,
      path: auditPath,
      status: response.status,
      ...(remoteAddress ? { remoteAddress } : {}),
      ...(userAgent ? { userAgent } : {}),
    },
  });

  return response;
}

function sanitizeGatewayAuditPath(opts: { url: URL }): string {
  const params = new URLSearchParams(opts.url.searchParams);
  params.delete("token");
  params.delete("access_token");
  const search = params.toString();
  return `${opts.url.pathname}${search.length > 0 ? `?${search}` : ""}`;
}

async function handleControlPlaneRequest(opts: {
  readonly req: Request;
  readonly url: URL;
  readonly server: ReturnType<typeof Bun.serve>;
  readonly supervisor: ReturnType<typeof createSupervisorService>;
  readonly shells: ReturnType<typeof createShellService>;
}): Promise<Response | null> {
  const segments = opts.url.pathname.split("/").filter(Boolean);
  if (segments[0] !== "control-plane") {
    return null;
  }
  if (segments[1] !== "projects") {
    return jsonResponse({ error: "not_found" }, 404);
  }

  const routeTarget = validateControlPlaneRouteTarget({ url: opts.url });
  if (!routeTarget.ok) {
    return jsonResponse({ error: routeTarget.error }, routeTarget.status);
  }

  const projectId = routeTarget.target.projectId;
  if (!projectId) {
    return jsonResponse({ error: "missing_project_id" }, 400);
  }

  const project = await resolveRegisteredProjectById({ id: projectId });
  if (!project) {
    return jsonResponse({ error: "unknown_project" }, 404);
  }

  if (segments[3] === "jobs" && segments[4] && segments[5] === "stream") {
    if (opts.req.headers.get("upgrade")?.toLowerCase() !== "websocket") {
      return jsonResponse({ error: "upgrade_required" }, 426);
    }

    const jobId = routeTarget.target.jobId ?? segments[4];
    const upgraded = opts.server.upgrade(opts.req, {
      data: {
        kind: "job",
        jobId,
        projectDir: project.project.projectDir,
      } satisfies JobStreamState,
    });
    if (upgraded) {
      return new Response(null, { status: 101 });
    }
    return jsonResponse({ error: "upgrade_failed" }, 400);
  }

  if (segments[3] === "jobs" && segments.length === 4) {
    if (opts.req.method === "GET") {
      const jobs = await opts.supervisor.listJobs({
        projectDir: project.project.projectDir,
      });
      return jsonResponse({ jobs });
    }

    const body = await readJsonBody(opts.req);
    if (!body) {
      return jsonResponse({ error: "invalid_json" }, 400);
    }

    const payload = parseJobCreateInput(body);
    if (!payload.ok) {
      return jsonResponse({ error: payload.error }, 400);
    }

    const created = await opts.supervisor.createJob({
      projectDir: project.project.projectDir,
      projectId: project.registration.id,
      projectName: project.registration.name,
      runner: payload.value.runner,
      command: payload.value.command,
      ...(payload.value.cwd ? { cwd: payload.value.cwd } : {}),
      ...(payload.value.env ? { env: payload.value.env } : {}),
    });

    return jsonResponse({ job: created.meta }, 201);
  }

  if (segments[3] === "jobs" && segments[4]) {
    const jobId = routeTarget.target.jobId ?? segments[4];
    if (segments[5] === "cancel") {
      if (opts.req.method !== "POST") {
        return jsonResponse({ error: "method_not_allowed" }, 405);
      }
      const cancelled = await opts.supervisor.cancelJob({
        projectDir: project.project.projectDir,
        jobId,
      });
      if (!cancelled.ok && cancelled.status === "not_found") {
        return jsonResponse({ error: "job_not_found" }, 404);
      }
      if (!cancelled.ok && cancelled.status === "not_running") {
        return jsonResponse({ error: "job_not_running" }, 409);
      }
      return jsonResponse({ status: "cancelled" });
    }

    if (opts.req.method !== "GET") {
      return jsonResponse({ error: "method_not_allowed" }, 405);
    }
    const job = await opts.supervisor.getJob({
      projectDir: project.project.projectDir,
      jobId,
    });
    if (!job) {
      return jsonResponse({ error: "job_not_found" }, 404);
    }
    return jsonResponse({ job });
  }

  if (segments[3] === "shells" && segments[4] && segments[5] === "stream") {
    if (opts.req.headers.get("upgrade")?.toLowerCase() !== "websocket") {
      return jsonResponse({ error: "upgrade_required" }, 426);
    }

    const shellId = routeTarget.target.shellId ?? segments[4];
    const shell = opts.shells.getShell({ shellId });
    if (
      !shell ||
      (shell.projectId && shell.projectId !== project.registration.id)
    ) {
      return jsonResponse({ error: "shell_not_found" }, 404);
    }
    const upgraded = opts.server.upgrade(opts.req, {
      data: {
        kind: "shell",
        shellId,
        projectDir: project.project.projectDir,
      } satisfies ShellStreamState,
    });
    if (upgraded) {
      return new Response(null, { status: 101 });
    }
    return jsonResponse({ error: "upgrade_failed" }, 400);
  }

  if (segments[3] === "shells" && segments.length === 4) {
    if (opts.req.method !== "POST") {
      return jsonResponse({ error: "method_not_allowed" }, 405);
    }

    const body = await readJsonBody(opts.req);
    if (!body) {
      return jsonResponse({ error: "invalid_json" }, 400);
    }

    const payload = parseShellCreateInput(body);
    if (!payload.ok) {
      return jsonResponse({ error: payload.error }, 400);
    }

    const cwd = resolveShellCwd({
      projectRoot: project.project.projectRoot,
      cwd: payload.value.cwd,
    });
    if (!cwd) {
      return jsonResponse({ error: "invalid_cwd" }, 400);
    }

    const created = opts.shells.createShell({
      projectRoot: project.project.projectRoot,
      projectId: project.registration.id,
      projectName: project.registration.name,
      cwd,
      ...(payload.value.env ? { env: payload.value.env } : {}),
      ...(payload.value.shell ? { shell: payload.value.shell } : {}),
      ...(payload.value.cols ? { cols: payload.value.cols } : {}),
      ...(payload.value.rows ? { rows: payload.value.rows } : {}),
    });

    if (!created.ok) {
      return jsonResponse(
        { error: "shell_create_failed", message: created.error },
        500
      );
    }

    return jsonResponse({ shell: created.shell }, 201);
  }

  if (segments[3] === "shells" && segments[4] && segments.length === 5) {
    const shellId = routeTarget.target.shellId ?? segments[4];
    if (opts.req.method !== "GET") {
      return jsonResponse({ error: "method_not_allowed" }, 405);
    }

    const shell = opts.shells.getShell({ shellId });
    if (
      !shell ||
      (shell.projectId && shell.projectId !== project.registration.id)
    ) {
      return jsonResponse({ error: "shell_not_found" }, 404);
    }

    return jsonResponse({ shell });
  }

  return jsonResponse({ error: "not_found" }, 404);
}

async function readJsonBody(
  req: Request
): Promise<Record<string, unknown> | null> {
  try {
    const parsed: unknown = await req.json();
    return typeof parsed === "object" && parsed !== null
      ? (parsed as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

type JobCreateInputResult =
  | { readonly ok: true; readonly value: JobCreateInput }
  | { readonly ok: false; readonly error: string };

type JobCreateInput = {
  readonly runner: string;
  readonly command: readonly string[];
  readonly cwd?: string;
  readonly env?: Record<string, string>;
};

function parseJobCreateInput(
  value: Record<string, unknown>
): JobCreateInputResult {
  const runner = typeof value.runner === "string" ? value.runner : "generic";
  const commandRaw = value.command;
  const command = Array.isArray(commandRaw)
    ? commandRaw.filter((item) => typeof item === "string")
    : [];
  if (command.length === 0) {
    return { ok: false, error: "missing_command" };
  }

  const cwd = typeof value.cwd === "string" ? value.cwd : undefined;
  const env = parseEnv(value.env);

  return {
    ok: true,
    value: {
      runner,
      command,
      ...(cwd ? { cwd } : {}),
      ...(env ? { env } : {}),
    },
  };
}

type ShellCreateInputResult =
  | { readonly ok: true; readonly value: ShellCreateInput }
  | { readonly ok: false; readonly error: string };

type ShellCreateInput = {
  readonly shell?: string;
  readonly cwd?: string;
  readonly env?: Record<string, string>;
  readonly cols?: number;
  readonly rows?: number;
};

function parseShellCreateInput(
  value: Record<string, unknown>
): ShellCreateInputResult {
  const shell =
    typeof value.shell === "string" ? value.shell.trim() : undefined;
  const cwd = typeof value.cwd === "string" ? value.cwd : undefined;
  const cols =
    typeof value.cols === "number" && Number.isFinite(value.cols)
      ? value.cols
      : undefined;
  const rows =
    typeof value.rows === "number" && Number.isFinite(value.rows)
      ? value.rows
      : undefined;
  const env = parseEnv(value.env);

  if (cols !== undefined && cols <= 0) {
    return { ok: false, error: "invalid_cols" };
  }
  if (rows !== undefined && rows <= 0) {
    return { ok: false, error: "invalid_rows" };
  }

  return {
    ok: true,
    value: {
      ...(shell ? { shell } : {}),
      ...(cwd ? { cwd } : {}),
      ...(env ? { env } : {}),
      ...(cols !== undefined ? { cols } : {}),
      ...(rows !== undefined ? { rows } : {}),
    },
  };
}

function parseEnv(value: unknown): Record<string, string> | undefined {
  if (typeof value !== "object" || value === null) {
    return undefined;
  }
  const out: Record<string, string> = {};
  for (const [key, val] of Object.entries(value)) {
    if (typeof val === "string") {
      out[key] = val;
    }
  }
  return Object.keys(out).length > 0 ? out : undefined;
}

function resolveShellCwd(opts: {
  readonly projectRoot: string;
  readonly cwd?: string;
}): string | null {
  const raw = (opts.cwd ?? "").trim();
  if (raw.length === 0) {
    return opts.projectRoot;
  }
  const resolved = resolve(opts.projectRoot, raw);
  const relativePath = relative(opts.projectRoot, resolved);
  if (relativePath.startsWith("..")) {
    return null;
  }
  return resolved;
}

type JobStreamState = {
  kind: "job";
  jobId: string;
  projectDir: string;
  logsOffset?: number;
  eventsSeq?: number;
  logTimer?: ReturnType<typeof setInterval>;
  eventTimer?: ReturnType<typeof setInterval>;
  heartbeatTimer?: ReturnType<typeof setInterval>;
  connectedAt?: number;
};

type ShellStreamState = {
  kind: "shell";
  shellId: string;
  projectDir: string;
  attachment?: ShellAttachment;
  connectedAt?: number;
};

type ControlPlaneWsState = JobStreamState | ShellStreamState;

type JobStreamHello = {
  readonly type: "hello";
  readonly logsFrom?: number;
  readonly eventsFrom?: number;
};

type JobStreamMessage = JobStreamHello;

function parseWsMessage(opts: {
  readonly message: string | Uint8Array;
}): JobStreamMessage | null {
  const text =
    typeof opts.message === "string"
      ? opts.message
      : new TextDecoder().decode(opts.message);
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch {
    return null;
  }
  if (!parsed || typeof parsed !== "object") {
    return null;
  }
  const record = parsed as Record<string, unknown>;
  if (record.type !== "hello") {
    return null;
  }
  const logsFrom =
    typeof record.logsFrom === "number" ? record.logsFrom : undefined;
  const eventsFrom =
    typeof record.eventsFrom === "number" ? record.eventsFrom : undefined;
  return {
    type: "hello",
    ...(logsFrom !== undefined ? { logsFrom } : {}),
    ...(eventsFrom !== undefined ? { eventsFrom } : {}),
  };
}

async function handleWebSocketMessage(opts: {
  readonly ws: ServerWebSocket<unknown>;
  readonly message: string | Uint8Array;
}): Promise<void> {
  const state = opts.ws.data as ControlPlaneWsState | undefined;
  if (!state) {
    opts.ws.close(1008, "missing_state");
    return;
  }

  if (state.kind === "job") {
    await handleJobStreamWsMessage({
      ws: opts.ws,
      state,
      message: opts.message,
    });
    return;
  }

  const attachment = state.attachment;
  if (!attachment) {
    opts.ws.close(1008, "shell_detached");
    return;
  }

  handleShellStreamWsMessage({
    attachment,
    message: opts.message,
  });
}

async function handleJobStreamWsMessage(opts: {
  readonly ws: ServerWebSocket<unknown>;
  readonly state: JobStreamState;
  readonly message: string | Uint8Array;
}): Promise<void> {
  const parsed = parseWsMessage({ message: opts.message });
  if (!parsed) {
    opts.ws.send(JSON.stringify({ type: "error", message: "invalid_message" }));
    return;
  }

  await startJobStream({
    ws: opts.ws,
    state: opts.state,
    logsFrom: parsed.logsFrom,
    eventsFrom: parsed.eventsFrom,
  });
}

function handleShellStreamWsMessage(opts: {
  readonly attachment: ShellAttachment;
  readonly message: string | Uint8Array;
}): void {
  const parsed = parseShellClientMessage({ message: opts.message });
  if (!parsed) {
    if (typeof opts.message === "string" && opts.message.length > 0) {
      opts.attachment.write(opts.message);
    } else if (opts.message instanceof Uint8Array) {
      opts.attachment.write(opts.message);
    }
    return;
  }

  switch (parsed.type) {
    case "hello":
    case "resize": {
      if (typeof parsed.cols === "number" && typeof parsed.rows === "number") {
        opts.attachment.resize(parsed.cols, parsed.rows);
      }
      return;
    }
    case "input": {
      opts.attachment.write(parsed.data);
      return;
    }
    case "signal": {
      opts.attachment.signal(parsed.signal);
      return;
    }
    case "close": {
      opts.attachment.close();
      return;
    }
    default: {
      return;
    }
  }
}

type ShellClientMessage =
  | { readonly type: "hello"; readonly cols?: number; readonly rows?: number }
  | { readonly type: "input"; readonly data: string }
  | { readonly type: "resize"; readonly cols: number; readonly rows: number }
  | { readonly type: "signal"; readonly signal: NodeJS.Signals }
  | { readonly type: "close" };

type ShellReadyMessage = {
  readonly type: "ready";
  readonly shellId: string;
  readonly cols: number;
  readonly rows: number;
  readonly cwd: string;
  readonly shell: string;
  readonly status: string;
};

function parseShellClientMessage(opts: {
  readonly message: string | Uint8Array;
}): ShellClientMessage | null {
  if (typeof opts.message !== "string") {
    return null;
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(opts.message);
  } catch {
    return null;
  }
  if (!parsed || typeof parsed !== "object") {
    return null;
  }
  return parseShellClientRecord({
    record: parsed as Record<string, unknown>,
  });
}

function parseShellClientRecord(input: {
  readonly record: Record<string, unknown>;
}): ShellClientMessage | null {
  const type = input.record.type;
  if (type === "hello") {
    const cols =
      typeof input.record.cols === "number" ? input.record.cols : undefined;
    const rows =
      typeof input.record.rows === "number" ? input.record.rows : undefined;
    return {
      type: "hello",
      ...(cols !== undefined ? { cols } : {}),
      ...(rows !== undefined ? { rows } : {}),
    };
  }
  if (type === "input") {
    return parseShellInputMessage({ record: input.record });
  }
  if (type === "resize") {
    return parseShellResizeMessage({ record: input.record });
  }
  if (type === "signal") {
    return parseShellSignalMessage({ record: input.record });
  }
  if (type === "close") {
    return { type: "close" };
  }
  return null;
}

function parseShellInputMessage(input: {
  readonly record: Record<string, unknown>;
}): ShellClientMessage | null {
  const data = input.record.data;
  if (typeof data !== "string") {
    return null;
  }
  return { type: "input", data };
}

function parseShellResizeMessage(input: {
  readonly record: Record<string, unknown>;
}): ShellClientMessage | null {
  const cols = input.record.cols;
  const rows = input.record.rows;
  if (typeof cols !== "number" || typeof rows !== "number") {
    return null;
  }
  return { type: "resize", cols, rows };
}

function parseShellSignalMessage(input: {
  readonly record: Record<string, unknown>;
}): ShellClientMessage | null {
  const signal = input.record.signal;
  if (!isShellSignal(signal)) {
    return null;
  }
  return { type: "signal", signal };
}

const SHELL_SIGNALS: readonly NodeJS.Signals[] = [
  "SIGINT",
  "SIGTERM",
  "SIGKILL",
  "SIGHUP",
  "SIGQUIT",
  "SIGUSR1",
  "SIGUSR2",
  "SIGTSTP",
];

function isShellSignal(value: unknown): value is NodeJS.Signals {
  return (
    typeof value === "string" && SHELL_SIGNALS.includes(value as NodeJS.Signals)
  );
}

function buildShellReadyMessage(opts: {
  readonly meta: ShellMeta;
}): ShellReadyMessage {
  return {
    type: "ready",
    shellId: opts.meta.shellId,
    cols: opts.meta.cols,
    rows: opts.meta.rows,
    cwd: opts.meta.cwd,
    shell: opts.meta.shell,
    status: opts.meta.status,
  };
}

async function startJobStream(opts: {
  readonly ws: ServerWebSocket<unknown>;
  readonly state: JobStreamState;
  readonly logsFrom?: number;
  readonly eventsFrom?: number;
}): Promise<void> {
  stopJobStream({ state: opts.state });
  opts.state.logsOffset = opts.logsFrom ?? 0;
  opts.state.eventsSeq = opts.eventsFrom ?? 0;

  const store = await createJobStore({ projectDir: opts.state.projectDir });
  const meta = await store.readJobMeta({ jobId: opts.state.jobId });
  if (!meta) {
    opts.ws.send(JSON.stringify({ type: "error", message: "job_not_found" }));
    opts.ws.close(1008, "job_not_found");
    return;
  }

  sendJobReady(opts);
  await flushLogsOnce(opts);
  await flushEventsOnce(opts);

  opts.state.logTimer = setInterval(() => {
    void flushLogsOnce(opts);
  }, 500);
  opts.state.eventTimer = setInterval(() => {
    void flushEventsOnce(opts);
  }, 500);
  opts.state.heartbeatTimer = setInterval(() => {
    sendJobHeartbeat(opts);
  }, 5000);
}

function stopJobStream(opts: { readonly state: JobStreamState }): void {
  if (opts.state.logTimer) {
    clearInterval(opts.state.logTimer);
    opts.state.logTimer = undefined;
  }
  if (opts.state.eventTimer) {
    clearInterval(opts.state.eventTimer);
    opts.state.eventTimer = undefined;
  }
  if (opts.state.heartbeatTimer) {
    clearInterval(opts.state.heartbeatTimer);
    opts.state.heartbeatTimer = undefined;
  }
}

function sendJobReady(opts: {
  readonly ws: ServerWebSocket<unknown>;
  readonly state: JobStreamState;
}): void {
  opts.ws.send(
    JSON.stringify({
      type: "ready",
      logsOffset: opts.state.logsOffset ?? 0,
      eventsSeq: opts.state.eventsSeq ?? 0,
    })
  );
}

function sendJobHeartbeat(opts: {
  readonly ws: ServerWebSocket<unknown>;
  readonly state: JobStreamState;
}): void {
  opts.ws.send(
    JSON.stringify({
      type: "heartbeat",
      ts: new Date().toISOString(),
      logsOffset: opts.state.logsOffset ?? 0,
      eventsSeq: opts.state.eventsSeq ?? 0,
    })
  );
}

async function flushLogsOnce(opts: {
  readonly ws: ServerWebSocket<unknown>;
  readonly state: JobStreamState;
  readonly logsFrom?: number;
  readonly eventsFrom?: number;
}): Promise<void> {
  const store = await createJobStore({ projectDir: opts.state.projectDir });
  const paths = store.getJobPaths({ jobId: opts.state.jobId });
  const offset = opts.state.logsOffset ?? 0;
  const chunk = await readFileChunk({ path: paths.combinedPath, offset });
  if (!chunk) {
    return;
  }
  opts.state.logsOffset = chunk.nextOffset;
  opts.ws.send(
    JSON.stringify({
      type: "log",
      stream: "combined",
      offset: chunk.nextOffset,
      data: chunk.data,
    })
  );
}

async function flushEventsOnce(opts: {
  readonly ws: ServerWebSocket<unknown>;
  readonly state: JobStreamState;
  readonly logsFrom?: number;
  readonly eventsFrom?: number;
}): Promise<void> {
  const store = await createJobStore({ projectDir: opts.state.projectDir });
  const events = await store.readEvents({ jobId: opts.state.jobId });
  const next = events.filter(
    (event) => event.seq > (opts.state.eventsSeq ?? 0)
  );
  for (const event of next) {
    opts.state.eventsSeq = event.seq;
    opts.ws.send(
      JSON.stringify({
        type: "event",
        seq: event.seq,
        event,
      })
    );
  }
}

async function readFileChunk(opts: {
  readonly path: string;
  readonly offset: number;
}): Promise<{ readonly data: string; readonly nextOffset: number } | null> {
  try {
    const file = Bun.file(opts.path);
    const stat = await file.stat();
    const size = stat.size;
    if (size <= opts.offset) {
      return null;
    }
    const slice = file.slice(opts.offset, size);
    const data = await slice.text();
    return { data, nextOffset: size };
  } catch {
    return null;
  }
}

function jsonResponse(body: Record<string, unknown>, status = 200): Response {
  const payload = JSON.stringify(body, null, 2);
  return new Response(payload, {
    status,
    headers: {
      "content-type": "application/json",
      "content-length": `${Buffer.byteLength(payload)}`,
    },
  });
}

function formatRuntimeHealth(opts: { readonly health: RuntimeHealth | null }): {
  readonly ok: boolean;
  readonly error: string | null;
  readonly checkedAt: string | null;
  readonly lastOkAt: string | null;
  readonly lastResetAt: string | null;
  readonly resetCount: number;
  readonly lastResetSummary: string | null;
  readonly lastResetChanges: readonly string[];
  readonly lastRepairAt: string | null;
  readonly lastRepairAction: string | null;
  readonly lastRepairOutcome: "stabilized" | "manual_action_required" | null;
  readonly nextStep: string | null;
} {
  if (!opts.health) {
    return {
      ok: false,
      error: "runtime_not_checked",
      checkedAt: null,
      lastOkAt: null,
      lastResetAt: null,
      resetCount: 0,
      lastResetSummary: null,
      lastResetChanges: [],
      lastRepairAt: null,
      lastRepairAction: null,
      lastRepairOutcome: null,
      nextStep: null,
    };
  }
  return {
    ok: opts.health.ok,
    error: opts.health.error,
    checkedAt: toIso({ ms: opts.health.checkedAtMs }),
    lastOkAt: toIso({ ms: opts.health.lastOkAtMs }),
    lastResetAt: toIso({ ms: opts.health.lastResetAtMs }),
    resetCount: opts.health.resetCount,
    lastResetSummary: opts.health.lastResetSummary,
    lastResetChanges: opts.health.lastResetChanges,
    lastRepairAt: toIso({ ms: opts.health.lastRepairAtMs }),
    lastRepairAction: opts.health.lastRepairAction,
    lastRepairOutcome: opts.health.lastRepairOutcome,
    nextStep: opts.health.nextStep,
  };
}

function toIso(opts: { readonly ms: number | null }): string | null {
  if (typeof opts.ms !== "number") {
    return null;
  }
  return new Date(opts.ms).toISOString();
}

function parseBoolean(opts: { readonly value: string | null }): boolean {
  if (!opts.value) {
    return false;
  }
  const normalized = opts.value.trim().toLowerCase();
  return normalized === "1" || normalized === "true" || normalized === "yes";
}

function createNoopDockerEventWatcher(): DockerEventWatcher {
  return {
    stop() {
      // no-op
    },
    stopped: Promise.resolve(),
  };
}

function normalizeQueryParam(opts: {
  readonly value: string | null;
}): string | null {
  const trimmed = opts.value?.trim();
  return trimmed && trimmed.length > 0 ? trimmed : null;
}

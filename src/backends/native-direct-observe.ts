import { createHash } from "node:crypto";
import { ClosedCliError } from "../lib/cli-result.ts";
import {
  type DirectContext,
  type DirectStatus,
  directLogs,
  directRefused,
  directStatus,
} from "./native-direct-project.ts";
import type {
  NativeLogLine,
  NativeProjectPsResult,
} from "./native-project-observe.ts";
import {
  loadNativeProjectRun,
  type NativeProjectRun,
} from "./native-project-run.ts";

/** Scoped to this boot and container process. A name alone can outlive both. */
function containerId(run: NativeProjectRun, id: string, pid: number) {
  return createHash("sha256")
    .update(JSON.stringify([run.owner, run.run, run.direct?.boot, id, pid]))
    .digest("hex");
}

export function directReady(status: DirectStatus) {
  const observed = new Map(status.containers.map((c) => [c.id, c]));
  return (
    status.ready &&
    status.phase === "running" &&
    status.services.length > 0 &&
    status.services.every((name) => {
      const container = observed.get(name);
      if (status.completed.includes(name)) {
        return container?.state === "exited" && container.exit_code === 0;
      }
      return container?.state === "running";
    })
  );
}

type DirectPsResult = Omit<NativeProjectPsResult, "status"> & {
  readonly status:
    | "pending"
    | "not_started"
    | "runtime_not_running"
    | "runtime_degraded"
    | "observed";
};

/** Only the selected boot can vouch for a route. Keep this observation out
 * of public ps JSON, including the private run and runtime paths. */
export interface DirectPsObservation {
  readonly ctx: DirectContext;
  readonly run: NativeProjectRun;
  /** Startup has a saved selection, but no live VM status yet. */
  readonly view: DirectStatus | null;
}

export async function directPs(
  opts: DirectContext & {
    readonly includeReadiness?: boolean;
    readonly onDirectStatus?: (observation: DirectPsObservation) => void;
  },
  run: NativeProjectRun
): Promise<DirectPsResult> {
  const base = {
    backend: "native" as const,
    run: run.run,
    phase: null,
    items: [],
  };
  const { runtime, scope, signal, invoke } = opts;
  const ctx = { runtime, scope, signal, invoke };
  if (run.direct?.phase === "reserving" || run.direct?.phase === "starting") {
    opts.onDirectStatus?.({ ctx, run, view: null });
    return { ...base, status: "pending" };
  }
  const view = await directStatus(ctx, "ps", { run });
  opts.onDirectStatus?.({ ctx, run, view });
  if (view.phase === "idle") {
    return { ...base, status: "not_started", run: null };
  }
  if (!view.running) {
    return { ...base, status: "runtime_not_running" };
  }
  const ready = directReady(view);
  const observed = new Map(view.containers.map((c) => [c.id, c]));
  const items = view.services.map((service) => {
    const info = observed.get(service);
    const completed = view.completed.includes(service);
    return {
      service,
      container: info ? containerId(run, service, info.pid) : null,
      phase: info?.state === "running" ? "running" : "stopped",
      state: info?.state ?? "absent",
      health: null,
      exitCode: info?.state === "exited" ? info.exit_code : null,
      ...(opts.includeReadiness
        ? {
            readiness: completed
              ? ("completed" as const)
              : ("started" as const),
          }
        : {}),
    };
  });
  const ports = view.forwards
    .filter((p) => p.published)
    .map((p) => ({
      service: p.service_id,
      port: p.host_port,
      target: p.guest_port,
      state: "observed" as const,
    }));
  return {
    ...base,
    status: ready ? "observed" : "runtime_degraded",
    phase: ready ? "ready-observed" : view.phase,
    ...(ready ? { readiness: "ready" as const } : {}),
    items,
    ...(ports.length ? { ports } : {}),
  };
}

export async function directSnapshot(
  opts: DirectContext & { readonly service?: string; readonly tail: number },
  run: NativeProjectRun
) {
  return (await readDirectLogSnapshot(opts, run)).snapshot;
}

async function logStatus(opts: DirectContext, run: NativeProjectRun) {
  const view = await directStatus(opts, "ps", { run });
  if (
    view.phase !== "running" ||
    !view.running ||
    JSON.stringify(await loadNativeProjectRun(opts.scope)) !==
      JSON.stringify(run)
  ) {
    throw directRefused();
  }
  return view;
}

function snapshotLines(row: {
  stdout: string;
  stderr: string;
}): NativeLogLine[] {
  const lines: NativeLogLine[] = [];
  for (const stream of ["stdout", "stderr"] as const) {
    if (row[stream]) {
      lines.push({ stream, text: row[stream] });
    }
  }
  return lines;
}

export async function readDirectLogSnapshot(
  opts: DirectContext & { readonly service?: string; readonly tail: number },
  run: NativeProjectRun
) {
  if (run.direct?.phase !== "running") {
    throw new ClosedCliError("Direct VM logs require a running project.");
  }
  const before = await logStatus(opts, run);
  const containers = new Map(before.containers.map((c) => [c.id, c.pid]));
  const selected = opts.service ? [opts.service] : [...before.services].sort();
  const services: {
    service: string;
    container: string;
    stdout: string;
    stderr: string;
    truncated: boolean;
    lines: NativeLogLine[];
    bytesDropped: number;
  }[] = [];
  const skipped: string[] = [];
  for (const service of selected) {
    const pid = containers.get(service);
    if (pid === undefined) {
      if (opts.service) {
        throw directRefused();
      }
      skipped.push(service);
      continue;
    }
    const [row] = await directLogs(opts, { run, service, tail: opts.tail });
    if (!row) {
      throw directRefused();
    }
    services.push({
      service,
      container: containerId(run, service, pid),
      stdout: row.stdout,
      stderr: row.stderr,
      truncated: row.stdout_truncated || row.stderr_truncated,
      lines: snapshotLines(row),
      bytesDropped: row.stdout_dropped_bytes + row.stderr_dropped_bytes,
    });
  }
  const after = await logStatus(opts, run);
  if (
    JSON.stringify(before.services) !== JSON.stringify(after.services) ||
    skipped.some((id) => after.containers.some((row) => row.id === id))
  ) {
    throw directRefused();
  }
  for (const { service } of services) {
    if (
      containers.get(service) !==
      after.containers.find((c) => c.id === service)?.pid
    ) {
      throw directRefused();
    }
  }
  const exited =
    services.length > 0 &&
    services.every(({ service }) =>
      [before, after].every((view) =>
        view.containers.some((c) => c.id === service && c.state === "exited")
      )
    );
  return {
    snapshot: { backend: "native" as const, run: run.run, services, skipped },
    exited,
  };
}

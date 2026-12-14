import { type ChildProcess, spawn } from "node:child_process";
import { Duplex } from "node:stream";
import { ClosedCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import { keys } from "../lib/native-compose-private-state.ts";
import { openTerminalControl } from "../lib/tty-process-group.ts";
import { withPinnedRuntimeBinary } from "./native-authored-runtime-binary.ts";
import {
  nativeCommandLeaseRefusalMessage,
  nativeCommandLeaseWaitReporter,
  nativeOwnerPreEffectMessage,
} from "./native-command-lease.ts";
import {
  invokeNativeRuntime,
  NATIVE_EXEC_ENVIRONMENT_CHANGED_MESSAGE,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";
import { nativeLeaseHolderWords } from "./native-start-lease.ts";
import { nativeVmmBackendEnvironment } from "./native-vmm-backend.ts";

const UUID = /^[a-f0-9]{8}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{4}-[a-f0-9]{12}$/;
const CODE = /^[a-z][a-z0-9_]{0,63}$/;
/** The runtime's closed lease-holder token (`project-stop`, …). */
const HOLDER = /^[a-z][a-z-]{0,31}$/;
function refused(): never {
  throw new ClosedCliError(
    "Native interactive exec could not confirm its terminal or session; no request was replayed."
  );
}

/** Match Compose's terminal-driven exec selection; pipes retain finite exec. */
export function nativeInteractiveRequested(): boolean {
  if (
    !(process.stdin.isTTY && process.stdout.isTTY) ||
    process.env.HACK_NO_INTERACTIVE === "1"
  ) {
    return false;
  }
  try {
    const terminal = openTerminalControl();
    try {
      return terminal.foreground() === terminal.group();
    } finally {
      terminal.close();
    }
  } catch {
    return false;
  }
}

type Report = {
  code: number;
  session?: string;
  retained: boolean;
  failure?: string;
  /** The holder token an expired lease wait names (HACK-2742). */
  holder?: string;
};
export function parseInteractiveReport(value: unknown): Report {
  if (!isRecord(value) || value.version !== 1) {
    return refused();
  }
  if (
    value.outcome === "completed" &&
    keys(value, "completion,outcome,version")
  ) {
    const r = value.completion;
    if (
      !(isRecord(r) && keys(r, "exit_code,retained,session")) ||
      typeof r.exit_code !== "number" ||
      !Number.isInteger(r.exit_code) ||
      r.exit_code < 0 ||
      r.exit_code > 255 ||
      typeof r.retained !== "boolean" ||
      typeof r.session !== "string" ||
      !UUID.test(r.session)
    ) {
      return refused();
    }
    return { code: r.exit_code, session: r.session, retained: r.retained };
  }
  if (
    value.outcome === "refused" &&
    (keys(value, "code,outcome,session,version") ||
      // HACK-2742: an expired lease wait also names its holder's closed token.
      (keys(value, "code,holder,outcome,session,version") &&
        value.code === "provider_busy" &&
        typeof value.holder === "string" &&
        HOLDER.test(value.holder))) &&
    typeof value.code === "string" &&
    CODE.test(value.code) &&
    (value.session === null ||
      (typeof value.session === "string" && UUID.test(value.session)))
  ) {
    return {
      code: 1,
      retained: value.session !== null,
      ...(typeof value.session === "string" ? { session: value.session } : {}),
      failure: value.code,
      ...(typeof value.holder === "string" ? { holder: value.holder } : {}),
    };
  }
  return refused();
}

/**
 * The control channel's lease-wait event, which the runtime writes ahead of
 * its final report while it waits for the lock (HACK-2742): the holder's closed
 * token, or undefined when `line` is not that event.
 */
export function parseInteractiveLeaseWaitEvent(
  line: string
): string | undefined {
  try {
    const value: unknown = JSON.parse(line);
    if (
      isRecord(value) &&
      keys(value, "event,holder,version") &&
      value.version === 1 &&
      value.event === "lease-wait" &&
      typeof value.holder === "string" &&
      HOLDER.test(value.holder)
    ) {
      return value.holder;
    }
  } catch {
    // Not an event; the final report is parsed on its own.
  }
  return;
}
function quote(value: string): string {
  return `'${value.replaceAll("'", "'\\''")}'`;
}

/** The child stays in the foreground group. fd 3 is duplex: private envelope,
 * then lifetime leash on input; a bounded value-free result on output. The
 * frontend owns a second terminal snapshot for abrupt native-child death. */
type InteractiveOptions = {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly branch: string | null;
  readonly run: string;
  readonly owner: string;
  readonly plan: string;
  readonly namespace: string;
  readonly service: string;
  readonly command: readonly string[];
  readonly workdir?: string;
  readonly native: boolean;
  readonly payload?: Uint8Array;
  readonly expectedContainer?: string;
  readonly expectedGeneration?: string;
  readonly signal?: AbortSignal;
  /**
   * The lease-wait progress line of an authored (`native`) exec, printed once
   * (HACK-2742). A Compose exec's own 15 s wait prints none.
   */
  readonly onLeaseWait?: (holder: string) => void;
};

export async function nativeInteractiveExec(
  opts: InteractiveOptions
): Promise<number> {
  if (
    !nativeInteractiveRequested() ||
    (opts.payload?.length ?? 0) > 256 * 1024 ||
    opts.signal?.aborted
  ) {
    return refused();
  }
  const session = crypto.randomUUID();
  const remedy = `hack exec-sessions --reconcile; if still retained, hack down --path ${quote(opts.projectRoot)}${opts.branch ? ` --branch ${quote(opts.branch)}` : ""}`;
  // Cancellation closes the child leash; it must not suppress the subsequent
  // read-only receipt query that reports an uncertain admission.
  return await withPinnedRuntimeBinary(
    { binary: opts.runtime.binary, refused },
    async (pin) => {
      const terminal = openTerminalControl();
      const attributes = terminal.attributes();
      if (!attributes || terminal.foreground() !== terminal.group()) {
        terminal.close();
        return refused();
      }
      let report: Report | undefined;
      let exit = 1;
      let restorationFailed = false;
      try {
        pin.checkSync();
        if (opts.signal?.aborted) {
          return refused();
        }
        ({ report, exit } = await runInteractiveChild(
          spawnInteractiveChild(opts, session),
          opts
        ));
      } finally {
        const restored = terminal.restoreAttributes(attributes);
        terminal.close();
        if (!restored) {
          restorationFailed = true;
          process.stderr.write(
            "interactive_terminal_restore_failed: run stty sane in this terminal.\n"
          );
        }
      }
      return await finishInteractiveReport({
        opts,
        report:
          report?.session && report.session !== session ? undefined : report,
        session,
        exit,
        restorationFailed,
        remedy,
        check: () => pin.checkSync(),
      });
    }
  );
}

function spawnInteractiveChild(
  opts: InteractiveOptions,
  session: string
): ChildProcess {
  const env = nativeVmmBackendEnvironment(["graph", "exec-interactive"]);
  for (const key of ["PATH", "HOME", "TMPDIR", "USER", "LOGNAME"]) {
    const value = process.env[key];
    if (value !== undefined) {
      env[key] = value;
    }
  }
  return spawn(
    opts.runtime.binary,
    [
      "--candidate-root",
      opts.runtime.home,
      "graph",
      "exec-interactive",
      "--session-id",
      session,
      "--run-id",
      opts.run,
      "--service",
      opts.service,
      "--expect-owner",
      opts.owner,
      "--expect-plan",
      opts.plan,
      "--expect-namespace",
      opts.namespace,
      ...(opts.native ? ["--native"] : []),
      ...(opts.workdir ? ["--workdir", opts.workdir] : []),
      ...(opts.expectedContainer
        ? ["--expect-container", opts.expectedContainer]
        : []),
      ...(opts.expectedGeneration
        ? ["--expect-generation", opts.expectedGeneration]
        : []),
      "--",
      ...opts.command,
    ],
    {
      cwd: opts.projectRoot,
      env,
      stdio: ["inherit", "inherit", "inherit", "pipe"],
      detached: false,
    }
  );
}

async function runInteractiveChild(
  child: ChildProcess,
  opts: InteractiveOptions
): Promise<{ report?: Report; exit: number }> {
  let report: Report | undefined;
  let exit = 1;
  const control = child.stdio[3];
  if (!(control instanceof Duplex)) {
    child.kill("SIGKILL");
    await new Promise<void>((resolve) => child.once("close", () => resolve()));
    return refused();
  }
  // The final report is one line. Lease-wait event lines may come first
  // (HACK-2742); they are consumed as they arrive and never parsed as a report.
  let pending = "";
  let reportText = "";
  const onLeaseWait = opts.native
    ? nativeCommandLeaseWaitReporter({ given: opts.onLeaseWait })
    : undefined;
  const takeLines = (final: boolean) => {
    const lines = pending.split("\n");
    pending = final ? "" : (lines.pop() ?? "");
    for (const line of lines) {
      const holder = parseInteractiveLeaseWaitEvent(line);
      if (holder !== undefined) {
        onLeaseWait?.(holder);
      } else if (line.length > 0) {
        reportText += `${line}\n`;
      }
    }
  };
  let size = 0;
  let invalid = false;
  let killTimer: ReturnType<typeof setTimeout> | undefined;
  let deliveryTimer: ReturnType<typeof setTimeout> | undefined;
  const cancel = () => {
    control.destroy();
    child.kill("SIGTERM");
    killTimer ??= setTimeout(() => child.kill("SIGKILL"), 2000);
  };
  const ended = new Promise<number>((resolve) => {
    child.once("error", () => {
      invalid = true;
    });
    child.once("close", (code, signal) =>
      resolve(code ?? (signal === "SIGINT" ? 130 : 1))
    );
  });
  control.on("data", (chunk: Buffer) => {
    size += chunk.length;
    if (size > 4096) {
      invalid = true;
      cancel();
    } else {
      pending += chunk.toString("utf8");
      takeLines(false);
    }
  });
  control.on("error", () => {
    invalid = true;
    cancel();
  });
  opts.signal?.addEventListener("abort", cancel, { once: true });
  // Adopted exec has no enclosing authored signal scope.
  process.on("SIGINT", cancel);
  process.on("SIGTERM", cancel);
  const payload = Buffer.alloc(4 + (opts.payload?.length ?? 0));
  payload.writeUInt32BE(opts.payload?.length ?? 0);
  if (opts.payload) {
    payload.set(opts.payload, 4);
  }
  try {
    deliveryTimer = setTimeout(cancel, 5000);
    control.write(payload, () => {
      payload.fill(0);
      clearTimeout(deliveryTimer);
    });
    if (opts.signal?.aborted) {
      cancel();
    }
    exit = await ended;
    takeLines(true);
    if (!invalid) {
      try {
        report = parseInteractiveReport(JSON.parse(reportText));
      } catch {
        /* A lost child leaves durable evidence for the query below. */
      }
    }
  } finally {
    payload.fill(0);
    clearTimeout(deliveryTimer);
    clearTimeout(killTimer);
    opts.signal?.removeEventListener("abort", cancel);
    process.off("SIGINT", cancel);
    process.off("SIGTERM", cancel);
    control.destroy();
  }

  return { report, exit };
}

async function reportRetainedSessions(
  opts: InteractiveOptions,
  check: () => void,
  remedy: string,
  session: string
): Promise<void> {
  const retained = await (async () => {
    check();
    return await invokeNativeRuntime({
      runtime: opts.runtime,
      cwd: opts.projectRoot,
      args: [
        "graph",
        "interactive-sessions",
        "--session",
        session,
        "--run-id",
        opts.run,
        "--service",
        opts.service,
        "--json",
      ],
      timeoutMs: 5000,
    });
  })().catch(() => null);
  if (
    isRecord(retained) &&
    keys(retained, "reconciled,sessions,version") &&
    retained.version === 1 &&
    retained.reconciled === null &&
    Array.isArray(retained.sessions) &&
    retained.sessions.length <= 1 &&
    retained.sessions.every(
      (r: unknown) =>
        isRecord(r) &&
        keys(r, "has_exec,run,service,session") &&
        r.session === session &&
        r.run === opts.run &&
        r.service === opts.service &&
        typeof r.has_exec === "boolean"
    )
  ) {
    process.stderr.write(
      retained.sessions.length === 0
        ? `No receipt is currently retained for session ${session}.
`
        : `session_cleanup_uncertain: session ${session}; cleanup: ${remedy}
`
    );
  } else {
    process.stderr.write(
      `session_cleanup_uncertain: evidence unavailable for session ${session}; cleanup: ${remedy}
`
    );
  }
}

async function finishInteractiveReport({
  opts,
  report,
  session,
  exit,
  restorationFailed,
  remedy,
  check,
}: {
  opts: InteractiveOptions;
  report?: Report;
  session: string;
  exit: number;
  restorationFailed: boolean;
  remedy: string;
  check: () => void;
}): Promise<number> {
  if (report?.failure === "session_receipt_limit") {
    process.stderr.write(
      "session_receipt_limit: the native home has 1024 retained interactive sessions; list with hack exec-sessions, then try hack exec-sessions --reconcile. Use hack down for the affected project if evidence remains.\n"
    );
    return 1;
  }
  if (!report) {
    // SIGKILL cannot send a final report. Query only value-free receipts after
    // the child is reaped; never replay its start to recover an outcome.
    await reportRetainedSessions(opts, check, remedy, session);
    return exit === 0 ? 1 : exit;
  }
  // A completed report proves the exit. Bookkeeping may retain its receipt for
  // later reconciliation without turning that known result into a warning.
  if (report.retained && report.failure) {
    await reportRetainedSessions(opts, check, remedy, session);
  }
  if (report.failure) {
    process.stderr.write(
      `${interactiveRefusalMessage(report.failure, {
        native: opts.native,
        holder: report.holder,
        retained: report.retained,
      })}\n`
    );
  }
  return restorationFailed && report.code === 0 ? 1 : report.code;
}

/**
 * The terminal line for a refused interactive exec; the report carries only its
 * code (and, for an expired lease wait, the holder's token). For an authored
 * (`native`) exec refused before its session existed (`retained` false), the
 * requester's expired lease wait and the owner's pre-effect wait codes mean
 * nothing ran (HACK-2742).
 */
export function interactiveRefusalMessage(
  code: string,
  context: {
    readonly native?: boolean;
    readonly holder?: string;
    readonly retained?: boolean;
  } = {}
): string {
  if (context.native && !context.retained) {
    if (code === "provider_busy") {
      return nativeCommandLeaseRefusalMessage({
        command: "hack exec",
        stage: "authored",
        holder: nativeLeaseHolderWords(context.holder),
      });
    }
    const owner = nativeOwnerPreEffectMessage(code, "hack exec");
    if (owner) {
      return owner;
    }
  }
  if (code === "graph_service_exec_environment_changed") {
    // HACK-2740: fresh values for a service that started without them. No
    // command ran, so this is not an uncertain outcome.
    return NATIVE_EXEC_ENVIRONMENT_CHANGED_MESSAGE;
  }
  if (
    code === "interactive_exec_environment_required" ||
    code === "graph_service_exec_launcher"
  ) {
    return `Interactive exec needs the current managed-environment launcher (${code}). Use HACK_NO_INTERACTIVE=1 hack exec for finite exec, or restart the service.`;
  }
  return `Interactive exec could not confirm admission or completion (${code}); no request was replayed. Check hack ps, or use HACK_NO_INTERACTIVE=1 hack exec for a new finite invocation.`;
}

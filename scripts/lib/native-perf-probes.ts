import { connect } from "node:net";
import { isRecord } from "../../src/lib/guards.ts";

/** Keep the project selector on the host even when exec has a -- separator. */
export function hackComposeArgs(project: string, args: readonly string[]) {
  const [command, ...rest] = args;
  if (!command) {
    throw new Error("Missing benchmark command");
  }
  return [command, "--path", project, ...rest];
}

const COLUMNS = / {2,}|\t+/;
const LINES = /\r?\n/;
// Compose quotes the command column. Its arguments can themselves contain
// the spaces Docker uses to align columns, or even look like another row.
const QUOTED_COMMAND = /^(\S+\s+\S+\s+)"(?:[^"\\]|\\.)*"(?= {2,}|\t)/;
const UP =
  /^Up (?:Less than a second|About a minute|About an hour|\d+ (?:second|minute|hour|day|week|month|year)s?)(?: \(healthy\))?$/;
const LOG_RECORD = /^(\S+)[ \t]+\| (.*)$/;
const BOOT_ID =
  /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/;
const COMPOSE_TIMESTAMP =
  /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?(?:Z|[+-]\d{2}:\d{2}) /;

// Both Hack frontends request timestamps. Compose may keep the project
// prefix when reading by name alone. Only the selected replica qualifies.
function matchesWebBoot(line: string, boot: string, project?: string) {
  const record = LOG_RECORD.exec(line);
  if (!record) {
    return false;
  }
  const [, name, message] = record;
  if (
    name !== "web" &&
    name !== "web-1" &&
    !(project && name === `${project}-web-1`)
  ) {
    return false;
  }
  const payload = project ? message?.replace(COMPOSE_TIMESTAMP, "") : message;
  return payload === `hack-bench-boot ${boot}`;
}

// Read the same unstyled tables the timed commands display. Names inside a
// container name, address or quoted command cannot attest to a service.
function runningServices(opts: {
  readonly stdout: string;
  readonly services: readonly string[];
  readonly docker: boolean;
}): boolean {
  const rows = opts.stdout.split(LINES).map((row) => {
    const line = row.trim();
    return (
      opts.docker ? line.replace(QUOTED_COMMAND, "$1command") : line
    ).split(COLUMNS);
  });
  const header = rows.findIndex((cells) =>
    opts.docker
      ? cells.join("|") === "NAME|IMAGE|COMMAND|SERVICE|CREATED|STATUS|PORTS"
      : cells.join("|") === "SERVICE|ADDRESS|STATE"
  );
  const columns = rows[header];
  if (!(columns && opts.services.length)) {
    return false;
  }
  const name = columns.indexOf("SERVICE");
  const state = columns.indexOf(opts.docker ? "STATUS" : "STATE");
  const items = rows.slice(header + 1);
  return opts.services.every((service) => {
    const matches = items.filter((row) => row[name] === service);
    const row = matches[0];
    if (!row || matches.length !== 1) {
      return false;
    }
    const status = row[state] ?? "";
    return opts.docker
      ? (row.length === 6 || row.length === 7) && UP.test(status)
      : row.length === 3 && (status === "running" || status === "healthy");
  });
}

/** Only the verdict goes into a sample. Never persist command output. */
export function benchmarkOutputVerified(opts: {
  readonly command: string;
  readonly stdout: string;
  readonly services: readonly string[];
  readonly identity: string;
  readonly boot?: string;
  readonly docker: boolean;
  readonly hackComposeProject?: string;
}): boolean | undefined {
  switch (opts.command) {
    case "ps":
      return runningServices(opts);
    case "exec":
      return opts.stdout === `${opts.identity}\n`;
    case "logs": {
      const { boot, hackComposeProject } = opts;
      return (
        boot !== undefined &&
        BOOT_ID.test(boot) &&
        opts.stdout
          .split(LINES)
          .some((line) => matchesWebBoot(line, boot, hackComposeProject))
      );
    }
    default:
      return undefined;
  }
}

/** Independent ps readback must observe the same live containers transition to paused. */
export function verifiedSleep(opts: {
  readonly before: string;
  readonly after: string;
  readonly services: readonly string[];
}): boolean {
  try {
    const before: unknown = JSON.parse(opts.before);
    const after: unknown = JSON.parse(opts.after);
    if (
      !isRecord(before) ||
      before.ok !== true ||
      !isRecord(before.data) ||
      !isRecord(after) ||
      after.ok !== true ||
      !isRecord(after.data)
    ) {
      return false;
    }
    const b = before.data;
    const a = after.data;
    if (
      b.backend !== "native" ||
      a.backend !== "native" ||
      b.status !== "observed" ||
      a.status !== "observed" ||
      b.phase !== "ready-observed" ||
      a.phase !== "sleeping" ||
      typeof b.run !== "string" ||
      a.run !== b.run ||
      !Array.isArray(b.items) ||
      !Array.isArray(a.items) ||
      opts.services.length === 0
    ) {
      return false;
    }
    const beforeItems = b.items;
    const afterItems = a.items;
    return opts.services.every((service) => {
      const old = beforeItems.filter(
        (item: unknown) => isRecord(item) && item.service === service
      );
      const current = afterItems.filter(
        (item: unknown) => isRecord(item) && item.service === service
      );
      return (
        old.length === 1 &&
        current.length === 1 &&
        isRecord(old[0]) &&
        isRecord(current[0]) &&
        typeof old[0].container === "string" &&
        old[0].container.length > 0 &&
        old[0].container === current[0].container &&
        old[0].state === "running" &&
        current[0].state === "paused"
      );
    });
  } catch {
    return false;
  }
}

type ProbedCommand<T> = {
  readonly poll: (signal: AbortSignal) => Promise<number | null>;
  readonly start: () => Promise<T>;
  readonly succeeded: (result: T) => boolean;
};

/** Observe readiness during the command and settle the probe before teardown. */
async function runWithProbe<T>(opts: ProbedCommand<T>) {
  const controller = new AbortController();
  const poll = opts.poll(controller.signal).catch(() => null);
  try {
    const res = await opts.start();
    return { res, first200: opts.succeeded(res) ? await poll : null };
  } finally {
    controller.abort();
    await poll;
  }
}

/** Wake keeps its publisher open. Other starts require proven closure first. */
export async function startWithProbe<T>(
  opts: ProbedCommand<T> & {
    readonly requiredBoot?: string;
    readonly closed: () => Promise<boolean>;
  }
) {
  if (!(opts.requiredBoot || (await opts.closed()))) {
    throw new Error("endpoint already listening or closure uncertain");
  }
  return await runWithProbe(opts);
}

/** Restart begins with a live listener. Only a different boot can prove recovery. */
export async function restartWithProbe<
  T extends { readonly exitCode: number },
>(opts: {
  readonly port: number;
  readonly previousBoot: string | undefined;
  readonly restart: () => Promise<T>;
  readonly poll: (request: {
    readonly port: number;
    readonly previousBoot: string;
    readonly startedMs: number;
    readonly signal: AbortSignal;
  }) => Promise<number | null>;
}) {
  const { port, previousBoot } = opts;
  if (!previousBoot) {
    return { res: await opts.restart(), first200: null };
  }
  return await runWithProbe({
    start: opts.restart,
    succeeded: (res) => res.exitCode === 0,
    poll: (signal) =>
      opts.poll({ port, previousBoot, startedMs: performance.now(), signal }),
  });
}

/** Only an explicit TCP refusal proves closure. Timeout and other errors are unknown. */
export function portIsClosed(port: number): Promise<boolean> {
  return new Promise((resolve) => {
    const socket = connect({ host: "127.0.0.1", port });
    const finish = (closed: boolean) => {
      socket.destroy();
      resolve(closed);
    };
    socket.setTimeout(1000, () => finish(false));
    socket.once("connect", () => finish(false));
    socket.once("error", (error: NodeJS.ErrnoException) =>
      finish(error.code === "ECONNREFUSED")
    );
  });
}

/** Identity is installed only in the isolated copy; a fresh boot is required on restart. */
export function verifiedResponder(opts: {
  readonly status: number;
  readonly identity: string | null;
  readonly expected: string;
  readonly boot: string | null;
  readonly previousBoot?: string;
  readonly requiredBoot?: string;
}): boolean {
  return (
    opts.status === 200 &&
    opts.identity === opts.expected &&
    Boolean(opts.boot) &&
    opts.boot !== opts.previousBoot &&
    (opts.requiredBoot === undefined || opts.boot === opts.requiredBoot)
  );
}

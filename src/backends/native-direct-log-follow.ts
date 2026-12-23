import { setTimeout as delay } from "node:timers/promises";
import { CliUsageError } from "../cli/command.ts";
import { readDirectLogSnapshot } from "./native-direct-observe.ts";
import { isDirectServiceName } from "./native-direct-project.ts";
import {
  NativeLogError,
  type nativeLogLineDecoder,
  withNativeLogSession,
} from "./native-log-follow.ts";
import { abortableLogRead } from "./native-log-restart.ts";
import type { ProjectFollowOptions } from "./native-project-observe.ts";
import type { NativeProjectRun } from "./native-project-run.ts";

type Snapshot = Awaited<ReturnType<typeof readDirectLogSnapshot>>;
type Sample = Snapshot["snapshot"]["services"][number] & {
  readonly exited: boolean;
};
type StreamPosition = {
  readonly prefix: string;
  readonly skipped: number;
};
type Position = Pick<Sample, "container" | "exited"> & {
  readonly stdout: StreamPosition;
  readonly stderr: StreamPosition;
};
type Cursor = {
  readonly previous: Position;
  readonly decoder: ReturnType<typeof nativeLogLineDecoder>;
};

function initialOffset(text: string, tail: number) {
  if (!tail) {
    return text.length;
  }
  let end = text.endsWith("\n") ? text.length - 1 : text.length;
  for (let i = 0; i < tail; i++) {
    if (!end) {
      return 0;
    }
    end = text.lastIndexOf("\n", end - 1);
    if (end === -1) {
      return 0;
    }
  }
  return end + 1;
}

// The guest decodes each snapshot independently. An incomplete UTF-8 scalar
// can change at its end. Wait for the next sample before committing that suffix.
function stable(text: string) {
  let end = text.length;
  while (end && text.charCodeAt(end - 1) === 0xff_fd) {
    end--;
  }
  return text.slice(0, end);
}

function readStream(
  raw: string,
  prior: StreamPosition | undefined,
  tail: number | undefined,
  ended: boolean
) {
  const prefix = ended ? raw : stable(raw);
  if (!prior) {
    // Count lines before withholding the suffix. A split scalar can be
    // the only character on the last line.
    const offset = tail === undefined ? 0 : initialOffset(raw, tail);
    return {
      position: { prefix, skipped: Math.max(0, offset - prefix.length) },
      delta: prefix.slice(offset),
    };
  }
  if (!prefix.startsWith(prior.prefix)) {
    historyGap();
  }
  // --tail 0 skips historical replacement characters, even after an idle
  // poll. A completed scalar in their place is new output.
  let offset = prior.prefix.length;
  const limit = offset + prior.skipped;
  while (offset < limit && raw.charCodeAt(offset) === 0xff_fd) {
    offset++;
  }
  return {
    position: { prefix, skipped: Math.max(0, offset - prefix.length) },
    delta: prefix.slice(offset),
  };
}

/** The bounded guest rings have no offsets. Check both prefixes before
 * emitting either stream. Repeated messages cannot establish an overlap. */
function advance(next: Sample, previous: Position | undefined, tail: number) {
  if (next.truncated || next.bytesDropped !== 0) {
    historyGap();
  }
  const restarted = previous && previous.container !== next.container;
  const prior = restarted ? undefined : previous;
  const ended = prior?.exited === true && next.exited;
  const count = restarted ? undefined : tail;
  const stdout = readStream(next.stdout, prior?.stdout, count, ended);
  const stderr = readStream(next.stderr, prior?.stderr, count, ended);
  return {
    cursor: {
      container: next.container,
      exited: next.exited,
      stdout: stdout.position,
      stderr: stderr.position,
    },
    stdout: stdout.delta,
    stderr: stderr.delta,
    ended,
    restarted,
  };
}

function historyGap(): never {
  throw new NativeLogError("native_log_history_gap", {
    message:
      "Direct VM log history changed or reached its limit. Read the available tail with hack logs --no-follow.",
  });
}

// Check the whole snapshot before emitting even the first service. Comparing
// a cursor once per service also keeps all services on the same saved owner.
function updates(
  { snapshot, exited }: Snapshot,
  cursors: ReadonlyMap<string, Cursor>,
  tail: number
) {
  if (
    !snapshot.services.length ||
    snapshot.skipped.length ||
    (cursors.size && cursors.size !== snapshot.services.length)
  ) {
    historyGap();
  }
  return snapshot.services.map((row) => {
    const old = cursors.get(row.service);
    if (cursors.size && !old) {
      historyGap();
    }
    return {
      service: row.service,
      ...advance({ ...row, exited }, old?.previous, tail),
    };
  });
}

async function sample(
  opts: ProjectFollowOptions,
  run: NativeProjectRun,
  signal: AbortSignal
) {
  // A tail of zero at the guest means all retained bytes. Only a complete
  // prefix can tell a new line from a repeated line with identical text.
  const deadline = AbortSignal.any([signal, AbortSignal.timeout(30_000)]);
  try {
    return await abortableLogRead(
      () => readDirectLogSnapshot({ ...opts, tail: 0, signal: deadline }, run),
      deadline
    );
  } catch {
    signal.throwIfAborted();
    throw new NativeLogError("native_log_unavailable", {
      message: "The Direct VM could not confirm the log source. Check hack ps.",
    });
  }
}

export async function followDirectLogs(
  opts: ProjectFollowOptions,
  run: NativeProjectRun
) {
  const tail = opts.tail ?? 200;
  if (
    opts.since !== undefined ||
    opts.timestamps ||
    !Number.isSafeInteger(tail) ||
    tail < 0 ||
    tail > 1000 ||
    (opts.service !== undefined && !isDirectServiceName(opts.service))
  ) {
    throw new CliUsageError(
      "Direct VM follow accepts a service and --tail 0..1000. Use --no-follow for a bounded snapshot."
    );
  }
  const cursors = new Map<string, Cursor>();
  return await withNativeLogSession(
    { ...opts, branch: opts.scope.branch ?? undefined },
    async (signal, output) => {
      for (;;) {
        const next = await sample(opts, run, signal);
        signal.throwIfAborted();
        if (!cursors.size) {
          await output.start(next.snapshot.services.map((row) => row.service));
        }
        const changes = updates(next, cursors, tail);
        for (const { service, cursor, restarted, stdout, stderr } of changes) {
          const decoder =
            cursors.get(service)?.decoder ?? output.decoder(service);
          if (restarted) {
            await decoder.finish();
            await output.restarted(service);
          }
          await decoder.append("stdout", stdout);
          await decoder.append("stderr", stderr);
          cursors.set(service, { previous: cursor, decoder });
        }
        if (changes.every((change) => change.ended)) {
          for (const { decoder } of cursors.values()) {
            await decoder.finish();
          }
          await output.end(0, signal, "native_log_service_stopped");
          return 0;
        }
        await delay(500, undefined, { signal });
      }
    }
  );
}

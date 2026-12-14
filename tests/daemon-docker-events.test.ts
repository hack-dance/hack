import { afterEach, expect, test } from "bun:test";
import { writeFileSync } from "node:fs";
import { chmod, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  computeDockerEventsBackoffMs,
  DOCKER_EVENTS_MAX_BACKOFF_MS,
  sleepWithAbort,
  startDockerEventWatcher,
} from "../src/daemon/docker-events.ts";

const tempDirs: string[] = [];

afterEach(async () => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) {
      await rm(dir, { recursive: true, force: true });
    }
  }
});

async function makeTempDir(prefix: string): Promise<string> {
  const dir = await mkdtemp(join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

/**
 * hackd starts the Docker event watcher at boot. On a host without
 * `docker` on PATH (macOS CI, a service with a narrow PATH) Bun.spawn
 * throws synchronously; the watcher must report that and keep retrying,
 * not reject its loop and crash hackd (HACK-2052).
 */

test("a missing docker is reported, not thrown, and the watcher stops cleanly", async () => {
  const errors: string[] = [];
  let unhandled: unknown = null;
  const onUnhandled = (reason: unknown) => {
    unhandled = reason;
  };
  process.on("unhandledRejection", onUnhandled);
  try {
    const watcher = startDockerEventWatcher({
      onEvent: () => undefined,
      onError: (message) => {
        errors.push(message);
      },
      onExit: () => undefined,
      dockerCommand: "hack-test-no-such-docker",
    });
    await Bun.sleep(100);
    watcher.stop();
    await Bun.sleep(50);
  } finally {
    process.off("unhandledRejection", onUnhandled);
  }
  expect(unhandled).toBeNull();
  expect(errors.length).toBeGreaterThan(0);
  expect(errors[0]).toContain("docker events could not start");
});

test("computeDockerEventsBackoffMs ramps exponentially and caps at 30s without overflow (HACK-3247)", () => {
  expect(
    [1, 2, 3, 4, 5, 6, 7, 8, 9, 50, 2000].map((attempt) =>
      computeDockerEventsBackoffMs({ attempt })
    )
  ).toEqual([
    400,
    800,
    1600,
    3200,
    6400,
    12_800,
    25_600,
    DOCKER_EVENTS_MAX_BACKOFF_MS,
    DOCKER_EVENTS_MAX_BACKOFF_MS,
    DOCKER_EVENTS_MAX_BACKOFF_MS,
    DOCKER_EVENTS_MAX_BACKOFF_MS,
  ]);
});

test("10-minute Docker outage backs off to 30s and logs outage start only once (HACK-3247)", async () => {
  const dir = await makeTempDir("hack-docker-events-outage-");
  const stub = join(dir, "docker");
  await writeFile(
    stub,
    "#!/bin/sh\necho 'Cannot connect to the Docker daemon at unix:///var/run/docker.sock.' >&2\nexit 1\n",
    { mode: 0o755 }
  );
  await chmod(stub, 0o755);

  const errors: string[] = [];
  const exits: Array<{
    readonly code: number;
    readonly hasError: boolean | undefined;
  }> = [];
  const delays: number[] = [];
  let simulatedElapsedMs = 0;

  let doneResolve: (() => void) | null = null;
  const done = new Promise<void>((resolve) => {
    doneResolve = resolve;
  });

  const watcher = startDockerEventWatcher({
    dockerCommand: stub,
    onEvent: () => undefined,
    onError: (message) => {
      errors.push(message);
    },
    onExit: (code, info) => {
      exits.push({ code, hasError: info?.hasError });
    },
    sleepMs: async (ms) => {
      delays.push(ms);
      simulatedElapsedMs += ms;
      if (simulatedElapsedMs >= 10 * 60 * 1000) {
        watcher.stop();
        doneResolve?.();
      }
    },
  });

  await done;

  // Outage reported exactly once (with stderr error, never repeated across retries).
  expect(errors).toHaveLength(1);
  expect(errors[0]).toContain("exited (1)");
  expect(errors[0]).toContain("Cannot connect to the Docker daemon");
  expect(exits).toEqual([{ code: 1, hasError: true }]);

  // Backoff hits 30s cap and never spawns faster than once every 30s thereafter.
  expect(delays.slice(0, 8)).toEqual([
    400, 800, 1600, 3200, 6400, 12_800, 25_600, 30_000,
  ]);
  for (const ms of delays.slice(7)) {
    expect(ms).toBe(30_000);
  }
  // Over 10 minutes: 7 ramp-up attempts (~50.8s) + 19 steady-state 30s attempts = 26 total.
  expect(delays.length).toBeLessThanOrEqual(27);
});

test("outage recovery logs once on idle connection, resets backoff, and reports a subsequent outage (HACK-3247)", async () => {
  const dir = await makeTempDir("hack-docker-events-recover-");
  const countFile = join(dir, "count");
  const recoveredMarker = join(dir, "recovered");
  const stub = join(dir, "docker");
  await writeFile(
    stub,
    `#!/bin/sh
n=0
if [ -f "${countFile}" ]; then
  read n < "${countFile}"
fi
n=$((n + 1))
printf "%s" "$n" > "${countFile}"
if [ "$n" -le 3 ]; then
  echo "Cannot connect to the Docker daemon" >&2
  exit 1
fi
if [ "$n" -eq 4 ]; then
  # Stay connected until onRecover writes the marker, then simulate a second outage.
  while [ ! -f "${recoveredMarker}" ]; do
    sleep 0.02
  done
  echo "docker daemon stopped" >&2
  exit 1
fi
echo "Cannot connect to the Docker daemon" >&2
exit 1
`,
    { mode: 0o755 }
  );
  await chmod(stub, 0o755);

  const errors: string[] = [];
  const recoveries: number[] = [];
  const delays: number[] = [];

  let doneResolve: (() => void) | null = null;
  const done = new Promise<void>((resolve) => {
    doneResolve = resolve;
  });

  const watcher = startDockerEventWatcher({
    dockerCommand: stub,
    stableAfterMs: 1000,
    onEvent: () => undefined,
    onError: (message) => {
      errors.push(message);
    },
    onExit: () => undefined,
    onRecover: ({ failures }) => {
      recoveries.push(failures);
      writeFileSync(recoveredMarker, "1");
    },
    sleepMs: async (ms) => {
      delays.push(ms);
      // Stop after the second outage records two retries (showing reset to 400, 800).
      if (delays.length >= 5) {
        watcher.stop();
        doneResolve?.();
      }
    },
  });

  await done;

  // Outage 1 (3 failures) -> 1 recovery -> Outage 2 (2 failures) = 2 error logs, 1 recovery log.
  expect(recoveries).toEqual([3]);
  expect(errors).toHaveLength(2);
  expect(errors[0]).toContain("Cannot connect to the Docker daemon");
  expect(errors[1]).toContain("docker daemon stopped");
  // Backoff reset after recovery: 400, 800, 1600 -> recover -> 400, 800.
  expect(delays).toEqual([400, 800, 1600, 400, 800]);
});

test("outage recovery triggers immediately on the first valid Docker event (HACK-3247)", async () => {
  const dir = await makeTempDir("hack-docker-events-event-recover-");
  const countFile = join(dir, "count");
  const stub = join(dir, "docker");
  await writeFile(
    stub,
    `#!/bin/sh
n=0
if [ -f "${countFile}" ]; then
  read n < "${countFile}"
fi
n=$((n + 1))
printf "%s" "$n" > "${countFile}"
if [ "$n" -le 2 ]; then
  echo "Cannot connect to the Docker daemon" >&2
  exit 1
fi
echo '{"Action":"start","Type":"container"}'
echo '{"Action":"die","Type":"container"}'
sleep 10
`,
    { mode: 0o755 }
  );
  await chmod(stub, 0o755);

  const events: Record<string, unknown>[] = [];
  const recoveries: number[] = [];

  let doneResolve: (() => void) | null = null;
  const done = new Promise<void>((resolve) => {
    doneResolve = resolve;
  });

  const watcher = startDockerEventWatcher({
    dockerCommand: stub,
    stableAfterMs: 60_000,
    onEvent: (event) => {
      events.push(event);
      if (events.length >= 2) {
        watcher.stop();
        doneResolve?.();
      }
    },
    onError: () => undefined,
    onExit: () => undefined,
    onRecover: ({ failures }) => {
      recoveries.push(failures);
    },
    sleepMs: async () => undefined,
  });

  await done;

  expect(recoveries).toEqual([2]);
  expect(events).toHaveLength(2);
});

test("sleepWithAbort handles pre-aborted signals, immediate abort on 30s waits, and normal completion (HACK-3247)", async () => {
  const alreadyAborted = new AbortController();
  alreadyAborted.abort();
  const t0 = Date.now();
  await sleepWithAbort(DOCKER_EVENTS_MAX_BACKOFF_MS, alreadyAborted.signal);
  expect(Date.now() - t0).toBeLessThan(200);

  const active = new AbortController();
  const t1 = Date.now();
  const pending = sleepWithAbort(DOCKER_EVENTS_MAX_BACKOFF_MS, active.signal);
  setTimeout(() => active.abort(), 15);
  await pending;
  expect(Date.now() - t1).toBeLessThan(1000);

  const normal = new AbortController();
  const t2 = Date.now();
  await sleepWithAbort(20, normal.signal);
  expect(Date.now() - t2).toBeGreaterThanOrEqual(10);
});

test("stop cancels an active backoff wait immediately using production sleepWithAbort (HACK-3247)", async () => {
  const dir = await makeTempDir("hack-docker-events-stop-");
  const spawnsFile = join(dir, "spawns");
  const stub = join(dir, "docker");
  await writeFile(
    stub,
    `#!/bin/sh
echo "spawn" >> "${spawnsFile}"
echo "Cannot connect to the Docker daemon" >&2
exit 1
`,
    { mode: 0o755 }
  );
  await chmod(stub, 0o755);

  let errorResolve: (() => void) | null = null;
  const firstError = new Promise<void>((resolve) => {
    errorResolve = resolve;
  });

  const watcher = startDockerEventWatcher({
    dockerCommand: stub,
    stableAfterMs: 60_000,
    onEvent: () => undefined,
    onError: () => {
      errorResolve?.();
    },
    onExit: () => undefined,
  });

  await firstError;
  // Let the watcher enter the real 400ms sleepWithAbort wait, then stop it.
  await Bun.sleep(20);
  const start = Date.now();
  watcher.stop();
  await watcher.stopped;
  const settleMs = Date.now() - start;
  // Without stopController.abort(), waiting out the 400ms backoff would exceed 150ms.
  expect(settleMs).toBeLessThan(150);

  // Confirm no second spawn happens even after the original 400ms backoff window elapses.
  await Bun.sleep(450);
  const spawns = (await Bun.file(spawnsFile).text())
    .trim()
    .split("\n")
    .filter(Boolean);
  expect(spawns).toHaveLength(1);
});

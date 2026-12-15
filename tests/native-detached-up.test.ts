import { afterAll, expect, spyOn, test } from "bun:test";
import { constants } from "node:fs";
import * as fs from "node:fs/promises";
import {
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rename,
  rm,
  stat,
  writeFile,
} from "node:fs/promises";
import { basename, dirname, join } from "node:path";
import {
  nativeAuthoredRunMappingPath,
  prepareNativeAuthoredProjectRunStorage,
} from "../src/backends/native-authored-project-run.ts";
import { renderNativeHotReloadNotice } from "../src/backends/native-hot-reload-notice.ts";
import { nativeRunMappingPath } from "../src/backends/native-project-run.ts";
import { NATIVE_IDLE_POOL_RESTART_NOTICE } from "../src/backends/native-project-source-preflight.ts";
import {
  nativeIdlePoolNote,
  nativeProviderPinMessage,
} from "../src/backends/native-runtime-client.ts";
import {
  retireNativeOwnerStderr,
  saveNativeOwnerStderr,
} from "../src/lib/native-detached-stderr.ts";
import {
  NATIVE_DETACHED_UNCONFIRMED,
  NATIVE_HOOK_OUTPUT_TERMINAL_ONLY,
  nativeDetachedOwnerArgs,
  nativePrestartHookLines,
} from "../src/lib/native-detached-up.ts";
import { NATIVE_ROOT_DOTENV_IGNORED_NOTICE } from "../src/lib/native-environment-notices.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const fixture = join(import.meta.dir, "fixtures", "native-detached-owner.ts");
const dnsPreload = [
  "--preload",
  join(import.meta.dir, "helpers", "route-dns-timeout-preload.ts"),
];

const SERVICE_PROGRESS = "Service web: started\nService seed: started\n";

const fixtureProcesses = new Map<number, string>();
const fixtureRoots = new Set<string>();
async function fixtureRoot(prefix: string): Promise<string> {
  // The owner binds a Unix socket under this path. A caller-provided TMPDIR
  // can exceed the macOS socket path limit before the owner reports a phase.
  const root = await mkdtemp(join(await realpath("/tmp"), prefix));
  fixtureRoots.add(root);
  return root;
}

async function recordFixturePids(root: string): Promise<void> {
  for (const role of ["launcher", "owner", "channel-holder"]) {
    const marker = Bun.file(join(root, `${role}.fixture-pid`));
    if (await marker.exists()) {
      const pid = Number(await marker.text());
      fixtureProcesses.set(pid, root);
    }
  }
}

async function removeFixture(root: string): Promise<void> {
  await recordFixturePids(root);
  await rm(root, { recursive: true, force: true });
  fixtureRoots.delete(root);
}
const PS_SNAPSHOT_TIMEOUT_MS = 10_000;
const FIXTURE_EXIT_POLL_MS = 2 * PS_SNAPSHOT_TIMEOUT_MS + 2000;

function liveFixturePids(timeout: number): number[] | null {
  const snapshot = Bun.spawnSync(["/bin/ps", "-wwaxo", "pid=,stat=,args="], {
    timeout,
  });
  if (snapshot.exitedDueToTimeout) {
    return null;
  }
  expect(snapshot.exitCode).toBe(0);
  return snapshot.stdout
    .toString()
    .split("\n")
    .flatMap((line) => {
      const fields = line.trim().split(/\s+/, 3);
      const pid = Number(fields[0]);
      const root = fixtureProcesses.get(pid);
      return root && !fields[1]?.startsWith("Z") && line.includes(` ${root} `)
        ? [pid]
        : [];
    });
}

afterAll(async () => {
  await Promise.all([...fixtureRoots].map(recordFixturePids));
  const deadline = performance.now() + FIXTURE_EXIT_POLL_MS;
  let alive: number[] | null = null;
  for (
    let remaining = Math.floor(deadline - performance.now());
    remaining > 0;
    remaining = Math.floor(deadline - performance.now())
  ) {
    alive = liveFixturePids(Math.min(PS_SNAPSHOT_TIMEOUT_MS, remaining));
    if (alive?.length === 0) {
      return;
    }
    await Bun.sleep(25);
  }
  expect(
    alive,
    alive === null
      ? "Could not verify fixture exit: ps snapshot timed out"
      : "Fixture processes still alive"
  ).toEqual([]);
}, 30_000);

function fixtureEnv(root: string) {
  return privateCliEnv({
    root,
    env: {
      HACK_NO_INTERACTIVE: "1",
      XDG_CONFIG_HOME: join(root, "config"),
      XDG_STATE_HOME: join(root, "state"),
      XDG_CACHE_HOME: join(root, "cache"),
      XDG_DATA_HOME: join(root, "data"),
    },
  });
}

async function waitForFile(path: string): Promise<string> {
  const deadline = performance.now() + 5000;
  while (performance.now() < deadline) {
    const value = await readFile(path, "utf8").catch(() => null);
    if (value !== null) {
      return value;
    }
    await Bun.sleep(10);
  }
  throw new Error("Synthetic owner did not settle within its budget");
}

async function stop(root: string): Promise<void> {
  await fetch("http://localhost/stop", {
    unix: join(root, "control.sock"),
    signal: AbortSignal.timeout(1000),
  }).catch(() => undefined);
}

for (const mode of [
  "ready",
  "profile-notice",
  "pool-restart-notice",
  "branch-dropped",
  "hot-reload-off",
  "hot-reload-unsafe",
  "superseded-failure",
  "superseded-failure-unsafe",
  "restart-action",
  "shell-names",
  "shell-names-empty",
  "shell-names-root-dotenv",
  "unsafe-failure",
  "unsafe-prestart-refusal",
  "fail",
  "builder-missing",
  "build-registry-limit",
  "build-copy-private",
  "provider-pin",
  "wrapped-provider-pin",
  "timeout",
  "launcher-loss",
  "cancel-at-accept",
  "late-ready",
  "launcher-interrupt",
  "launcher-terminate",
] as const) {
  test(`native detached owner: ${mode}`, async () => {
    const root = await fixtureRoot("native-detached-");
    const launcher = Bun.spawn(
      [process.execPath, ...dnsPreload, fixture, "launcher", root, mode],
      {
        env: {
          ...fixtureEnv(root),
          FIXTURE_READY_ADDRESS: "https://sample.hack.local",
        },
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    try {
      const pid = Number(await waitForFile(join(root, "owner.pid")));
      expect(pid).toBeGreaterThan(0);
      if (mode === "launcher-loss") {
        launcher.kill("SIGKILL");
      } else if (mode === "launcher-interrupt") {
        launcher.kill("SIGINT");
      } else if (mode === "launcher-terminate") {
        launcher.kill("SIGTERM");
      }
      const code = await launcher.exited;
      const stdout = await new Response(launcher.stdout).text();
      const stderr = await new Response(launcher.stderr).text();
      const notices =
        mode === "profile-notice"
          ? "Not starting 1 service whose Compose profiles are not selected: jobs. Selected profiles: none (from no --profile or COMPOSE_PROFILES). Select others with --profile or COMPOSE_PROFILES.\n"
          : mode === "pool-restart-notice"
            ? `${NATIVE_IDLE_POOL_RESTART_NOTICE}\n`
            : mode === "branch-dropped"
              ? "Branch feature-a: service web label caddy drops 2 sites outside this project's route namespaces; they stay with the base instance.\n"
              : mode === "hot-reload-off"
                ? `${renderNativeHotReloadNotice({ state: "off", reason: "large_share", limit: 100_000 })}\n`
                : mode === "superseded-failure"
                  ? "The last start failed after up returned: api (and 1 more) not ready at 1970-01-01T00:00:01.000Z. Starting again.\n"
                  : mode === "shell-names"
                    ? "Forwarding shell variables: A_TOKEN, Z_TOKEN.\n"
                    : mode === "shell-names-empty"
                      ? "Forwarding shell variables: (none).\n"
                      : mode === "shell-names-root-dotenv"
                        ? `Forwarding shell variables: (none).\n${NATIVE_ROOT_DOTENV_IGNORED_NOTICE}\n`
                        : "";
      const settled = code === 0 || mode === "cancel-at-accept";
      expect(stderr).toBe(notices + (settled ? SERVICE_PROGRESS : ""));
      if (
        [
          "ready",
          "profile-notice",
          "pool-restart-notice",
          "branch-dropped",
          "hot-reload-off",
          "hot-reload-unsafe",
          "superseded-failure",
          "superseded-failure-unsafe",
          "restart-action",
          "shell-names",
          "shell-names-empty",
          "shell-names-root-dotenv",
          "unsafe-failure",
          "unsafe-prestart-refusal",
        ].includes(mode)
      ) {
        expect(code).toBe(0);
        // HACK native CLI gaps item 2: a detached restart reports the same
        // envelope as Compose's `restart --json`, with its own action.
        expect(JSON.parse(stdout)).toEqual({
          ok: true,
          data: {
            action: mode === "restart-action" ? "restart" : "up",
            project: "fixture",
            branch: null,
            composeProject: "fixture",
            services: {
              started: ["web"],
              completed: ["seed"],
              // The fixture owner predates `readiness`: it reads as ready.
              warming: [],
              stopped: [],
              failed: [],
            },
            readiness: "ready",
            routes: [
              {
                url: "https://sample.hack.local",
                host: "sample.hack.local",
                service: null,
                serving: true,
                dns: "unknown",
              },
            ],
            durationMs: expect.any(Number),
          },
        });
        // Launcher has exited. The independently addressed owner still serves
        // control from another process, rather than merely having emitted ready.
        process.kill(pid, 0);
        await stop(root);
      } else if (
        mode === "launcher-interrupt" ||
        mode === "launcher-terminate"
      ) {
        expect(code).toBe(mode === "launcher-interrupt" ? 130 : 143);
        expect(JSON.parse(stdout)).toMatchObject({
          ok: false,
          error: { code: "E_CANCELLED" },
        });
      } else if (mode === "build-registry-limit") {
        expect(code).toBe(1);
        expect(JSON.parse(stdout).error.message).toBe(
          "Image unavailable: could not resolve build base docker.io/library/python:3.12-alpine (registry rate limit reached).\nAlready present: docker.io/library/alpine:3.22.\nRetry hack up when the registry is reachable."
        );
      } else if (mode === "build-copy-private") {
        expect(code).toBe(1);
        const result = JSON.parse(stdout);
        expect(result).toMatchObject({
          ok: false,
          error: { code: "E_STARTUP_INCOMPLETE" },
        });
        expect(result.error.message).toContain("(native_build_copy_private)");
        expect(result.error.message).toContain("Remove COPY sources");
        expect(stdout).not.toContain("synthetic-private-value");
      } else if (mode === "builder-missing") {
        // A detached owner reports the code only; the launcher must still tell the
        // user what is wrong and the one command that fixes it.
        expect(code).toBe(1);
        const result = JSON.parse(stdout);
        expect(result).toMatchObject({
          ok: false,
          error: { code: "E_STARTUP_INCOMPLETE" },
        });
        expect(result.error.message).toContain("(builder_not_prepared)");
        expect(result.error.message).toContain(
          "the image builder is not installed in this native home"
        );
        expect(result.error.message).toContain(
          "native setup --accept-downloads"
        );
        expect(result.error.message).toContain("--builder");
        expect(result.error.message).not.toContain("os error");
        expect(stdout).not.toContain("synthetic-private-value");
      } else if (["provider-pin", "wrapped-provider-pin"].includes(mode)) {
        expect(code).toBe(1);
        const result = JSON.parse(stdout);
        expect(result).toMatchObject({
          ok: false,
          error: { code: "E_STARTUP_INCOMPLETE" },
        });
        expect(result.error.message).toContain("provider_pin_changed");
        expect(result.error.message).toContain(nativeProviderPinMessage());
        expect(stdout).not.toContain("synthetic-private-value");
      } else {
        expect(code).not.toBe(0);
        expect(stdout).toBe("");
      }
      if (
        ![
          "fail",
          "builder-missing",
          "build-registry-limit",
          "build-copy-private",
          "provider-pin",
          "wrapped-provider-pin",
        ].includes(mode)
      ) {
        expect(await waitForFile(join(root, "stopped"))).toBe(
          "down.before\nprocess.stop\ndown.after\n"
        );
        expect(await readFile(join(root, "stop-signals"), "utf8")).toBe(
          [
            "ready",
            "profile-notice",
            "pool-restart-notice",
            "branch-dropped",
            "hot-reload-off",
            "hot-reload-unsafe",
            "superseded-failure",
            "superseded-failure-unsafe",
            "restart-action",
            "shell-names",
            "shell-names-root-dotenv",
            "shell-names-empty",
            "unsafe-failure",
            "unsafe-prestart-refusal",
          ].includes(mode)
            ? "0"
            : "1"
        );
      }
    } finally {
      await stop(root);
      if (launcher.exitCode === null) {
        launcher.kill("SIGTERM");
        await launcher.exited;
      }
      await removeFixture(root);
    }
  }, 15_000);
}

for (const phase of ["static-preflight", "after-start"] as const) {
  test(`detached ${phase} failure keeps validated runtime detail through cleanup wrappers, never their text`, async () => {
    const root = await fixtureRoot("native-detached-failure-");
    const launcher = Bun.spawn(
      [
        process.execPath,
        fixture,
        "launcher",
        root,
        phase === "static-preflight"
          ? "wrapped-static-failure"
          : "wrapped-failure",
      ],
      {
        env: fixtureEnv(root),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    try {
      const [code, stdout, stderr] = await Promise.all([
        launcher.exited,
        new Response(launcher.stdout).text(),
        new Response(launcher.stderr).text(),
      ]);
      expect(code).toBe(1);
      expect(JSON.parse(stdout)).toMatchObject({
        ok: false,
        error: { message: expect.stringContaining("graph_port_publication") },
      });
      expect(stdout).toContain("Native publishes only TCP ports");
      if (phase === "static-preflight") {
        expect(stdout).toContain("nothing was started");
        expect(stdout).toContain("keep UDP publication on the Compose backend");
        expect(stdout).toContain("hack doctor --native-preflight");
        expect(stdout).not.toContain("retained owners and recovery evidence");
        expect(stdout).not.toContain("inspect hack ps");
      } else {
        expect(stdout).toContain("inspect hack ps before retrying");
        expect(stdout).toContain(
          "retained owners and recovery evidence are preserved"
        );
        expect(stdout).not.toContain("nothing was started");
      }
      expect(stdout + stderr).not.toContain("synthetic-private-value");
      expect(stderr).toBe("");
    } finally {
      if (launcher.exitCode === null) {
        launcher.kill("SIGTERM");
        await launcher.exited;
      }
      await removeFixture(root);
    }
  });
}

test("the detached CLI preserves the native authored attempt limit refusal", async () => {
  const root = await fixtureRoot("native-detached-attempt-limit-");
  const launcher = Bun.spawn(
    [process.execPath, fixture, "launcher", root, "authored-attempt-limit"],
    { env: fixtureEnv(root), stdin: "ignore", stdout: "pipe", stderr: "pipe" }
  );
  try {
    const [code, stdout, stderr] = await Promise.all([
      launcher.exited,
      new Response(launcher.stdout).text(),
      new Response(launcher.stderr).text(),
    ]);
    expect(code).toBe(1);
    expect(JSON.parse(stdout)).toMatchObject({
      ok: false,
      error: {
        code: "E_STARTUP_INCOMPLETE",
        message: expect.stringContaining(
          "native authored graph limit is 64 attempts"
        ),
        detail: { nativeCode: "native_graph_attempt_limit" },
      },
    });
    expect(stdout).toContain("private environment records");
    expect(stdout).toContain("hack doctor --native-cleanup inspect");
    expect(stderr).toBe("");
  } finally {
    if (launcher.exitCode === null) {
      launcher.kill("SIGTERM");
      await launcher.exited;
    }
    await removeFixture(root);
  }
});

test("the detached owner gets only the command and its selection options", () => {
  expect(
    nativeDetachedOwnerArgs({
      action: "restart",
      options: {
        path: "/work/app",
        branch: "feature-x",
        env: "qa",
        profile: "web,jobs",
      },
    })
  ).toEqual([
    "restart",
    "--path=/work/app",
    "--branch=feature-x",
    "--env=qa",
    "--profile=web,jobs",
  ]);
  expect(
    nativeDetachedOwnerArgs({ action: "restart", options: { env: null } })
  ).toEqual(["restart", "--env=base"]);
  expect(nativeDetachedOwnerArgs({ action: "up", options: {} })).toEqual([
    "up",
  ]);
});

test("detached failure names the services that failed during startup and how to see their output, never the output", async () => {
  const root = await fixtureRoot("native-detached-failed-services-");
  const launcher = Bun.spawn(
    [process.execPath, fixture, "launcher", root, "failed-services"],
    {
      env: fixtureEnv(root),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  try {
    const [code, stdout, stderr] = await Promise.all([
      launcher.exited,
      new Response(launcher.stdout).text(),
      new Response(launcher.stderr).text(),
    ]);
    expect(code).toBe(1);
    const message = JSON.parse(stdout).error.message as string;
    expect(message).toContain(
      "Native detached startup failed (engine_rejected)"
    );
    // Sorted, de-duplicated, and only names that pass the service-name rule.
    expect(message).toContain("Failed during startup: api, web.");
    expect(message).toContain("run hack up without -d in a terminal");
    expect(message).toContain("inspect hack ps before retrying");
    expect(stdout + stderr).not.toContain("synthetic-private-value");
    expect(stdout + stderr).not.toContain("synthetic private value");
    expect(stdout + stderr).not.toContain("break");
    expect(stderr).toBe("");
  } finally {
    if (launcher.exitCode === null) {
      launcher.kill("SIGTERM");
      await launcher.exited;
    }
    await removeFixture(root);
  }
});

test("HACK-2724: a start that waited on a project stop prints one progress line, then names the holder and a plain retry", async () => {
  const root = await fixtureRoot("native-detached-lease-busy-");
  const launcher = Bun.spawn(
    [process.execPath, fixture, "launcher", root, "lease-busy"],
    {
      env: fixtureEnv(root),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  try {
    const [code, stdout, stderr] = await Promise.all([
      launcher.exited,
      new Response(launcher.stdout).text(),
      new Response(launcher.stderr).text(),
    ]);
    expect(code).toBe(1);
    expect(stderr).toBe(
      "Waiting for the native runtime lock, held by a project stop. This start continues once it is released (up to 35 s).\n"
    );
    const error = JSON.parse(stdout).error;
    expect(error.code).toBe("E_STARTUP_INCOMPLETE");
    expect(error.message.split("\n")).toEqual([
      "Native startup could not acquire the native runtime lock (provider_busy); nothing was started.",
      "Holder: project stop.",
      "Retry hack up -d once that project stop finishes.",
    ]);
    // Neither hack ps nor a pool stop is the next step for a lock someone else holds.
    expect(error.message).not.toContain("hack ps");
    expect(error.message).not.toContain("runtime down");
    expect(stdout + stderr).not.toContain("synthetic-private-value");
  } finally {
    if (launcher.exitCode === null) {
      launcher.kill("SIGTERM");
      await launcher.exited;
    }
    await removeFixture(root);
  }
});

test("HACK-2724: a provider_busy another failure wraps keeps the general report, not the start-lease retry", async () => {
  const root = await fixtureRoot("native-detached-wrapped-busy-");
  const launcher = Bun.spawn(
    [process.execPath, fixture, "launcher", root, "wrapped-lease-busy"],
    {
      env: fixtureEnv(root),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  try {
    const [code, stdout] = await Promise.all([
      launcher.exited,
      new Response(launcher.stdout).text(),
      new Response(launcher.stderr).text(),
    ]);
    expect(code).toBe(1);
    const message = JSON.parse(stdout).error.message as string;
    expect(message).toContain("Native detached startup failed (provider_busy)");
    expect(message).not.toContain("nothing was started");
    expect(message).not.toContain("Retry hack up -d");
    expect(stdout).not.toContain("synthetic-private-value");
  } finally {
    if (launcher.exitCode === null) {
      launcher.kill("SIGTERM");
      await launcher.exited;
    }
    await removeFixture(root);
  }
});

for (const { mode, exitCode, phrase } of [
  {
    mode: "exited-service",
    exitCode: 1,
    phrase: "exited with code 1 during startup",
  },
  {
    mode: "exited-service-zero",
    exitCode: 0,
    phrase: "exited with code 0 before it was ready",
  },
]) {
  test(`detached failure reports a service that exits ${exitCode} as E_SERVICE_EXITED with its exit code`, async () => {
    const root = await fixtureRoot("native-detached-exited-service-");
    const launcher = Bun.spawn(
      [process.execPath, fixture, "launcher", root, mode],
      {
        env: fixtureEnv(root),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    try {
      const [code, stdout, stderr] = await Promise.all([
        launcher.exited,
        new Response(launcher.stdout).text(),
        new Response(launcher.stderr).text(),
      ]);
      expect(code).toBe(1);
      const error = JSON.parse(stdout).error;
      expect(error.code).toBe("E_SERVICE_EXITED");
      expect(error.detail).toEqual({
        reason: "service_exited",
        services: [{ name: "web", exitCode }],
        alsoFailed: ["api"],
        nativeCode: "engine_rejected",
      });
      expect(error.message).toBe(
        `Service web ${phrase}. Also failed during startup: api. The failed start was stopped. A detached start does not keep service output; run hack up without -d in a terminal to see the last lines (managed values redacted, not saved). ${nativeIdlePoolNote()}`
      );
      expect(stdout).not.toContain("retained owners");
      expect(stdout + stderr).not.toContain("synthetic-private-value");
      expect(stderr).toBe("");
    } finally {
      if (launcher.exitCode === null) {
        launcher.kill("SIGTERM");
        await launcher.exited;
      }
      await removeFixture(root);
    }
  });
}

test("a service-exited report that cannot cross IPC falls back to the runtime failure it replaced", async () => {
  const root = await fixtureRoot("native-detached-exited-inadmissible-");
  const launcher = Bun.spawn(
    [
      process.execPath,
      fixture,
      "launcher",
      root,
      "exited-service-inadmissible",
    ],
    {
      env: fixtureEnv(root),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  try {
    const [code, stdout, stderr] = await Promise.all([
      launcher.exited,
      new Response(launcher.stdout).text(),
      new Response(launcher.stderr).text(),
    ]);
    expect(code).toBe(1);
    const error = JSON.parse(stdout).error;
    // A validated failure, not an unconfirmed start.
    expect(error.code).toBe("E_STARTUP_INCOMPLETE");
    expect(error.message).toContain(
      "Native detached startup failed (engine_rejected)"
    );
    expect(error.message).toContain("Failed during startup: web.");
    expect(stdout + stderr).not.toContain("synthetic-private-value");
    expect(stdout + stderr).not.toContain("Not A Code");
    expect(stderr).toBe("");
  } finally {
    if (launcher.exitCode === null) {
      launcher.kill("SIGTERM");
      await launcher.exited;
    }
    await removeFixture(root);
  }
});

test("detached immediate exit drains its fixed failure before reporting an unconfirmed start", async () => {
  const modes = [
    "exit-first-failure",
    ...new Array<string>(8).fill("immediate-failure"),
  ];
  for (const mode of modes) {
    const root = await fixtureRoot("native-detached-exit-");
    const launcher = Bun.spawn(
      [process.execPath, fixture, "launcher", root, mode],
      {
        env: fixtureEnv(root),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    try {
      const [code, stdout, stderr] = await Promise.all([
        launcher.exited,
        new Response(launcher.stdout).text(),
        new Response(launcher.stderr).text(),
      ]);
      expect(code).toBe(1);
      expect(JSON.parse(stdout)).toMatchObject({
        ok: false,
        error: { code: "E_STARTUP_INCOMPLETE" },
      });
      expect(stdout).toContain("graph_port_publication");
      expect(stdout).toContain("Native publishes only TCP ports");
      expect(stdout).not.toContain("startup was not confirmed");
      expect(stdout + stderr).not.toContain("synthetic-private-value");
      expect(stderr).toBe("");
    } finally {
      if (launcher.exitCode === null) {
        launcher.kill("SIGTERM");
        await launcher.exited;
      }
      await removeFixture(root);
    }
  }
}, 30_000);

test("detached owner exit has a short grace even when its descendant holds the IPC descriptor", async () => {
  const root = await fixtureRoot("native-detached-channel-");
  const started = performance.now();
  const launcher = Bun.spawn(
    [process.execPath, fixture, "launcher", root, "held-channel"],
    {
      env: fixtureEnv(root),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      timeout: 6000,
    }
  );
  try {
    await waitForFile(join(root, "holder-ready"));
    const code = await launcher.exited;
    expect(code).toBe(1);
    expect(performance.now() - started).toBeGreaterThanOrEqual(1000);
    expect(performance.now() - started).toBeLessThan(5000);
    // The descendant still owns its endpoint when the launcher has returned.
    const held = await fetch("http://localhost/stop", {
      unix: join(root, "holder.sock"),
    });
    expect(await held.text()).toBe("held");
    await waitForFile(join(root, "holder-stopped"));
  } finally {
    if (launcher.exitCode === null) {
      launcher.kill("SIGTERM");
      await launcher.exited;
    }
    await fetch("http://localhost/stop", {
      unix: join(root, "holder.sock"),
    }).catch(() => undefined);
    if (await Bun.file(join(root, "holder-ready")).exists()) {
      await waitForFile(join(root, "holder-stopped"));
    }
    await removeFixture(root);
  }
}, 12_000);

test("HACK-2339: a refusal before VM work reaches the launcher as the foreground prints it, with the failed hook's lines on stderr", async () => {
  for (const mode of [
    "prestart-refusal",
    "prestart-after-runtime",
    "prestart-plain-error",
  ]) {
    const root = await fixtureRoot("native-detached-prestart-");
    const launcher = Bun.spawn(
      [process.execPath, fixture, "launcher", root, mode],
      {
        env: fixtureEnv(root),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    try {
      const [code, stdout, stderr] = await Promise.all([
        launcher.exited,
        new Response(launcher.stdout).text(),
        new Response(launcher.stderr).text(),
      ]);
      expect(code).toBe(1);
      const error = JSON.parse(stdout).error;
      if (mode === "prestart-refusal") {
        expect(error).toEqual({
          code: "E_LIFECYCLE_FAILED",
          message:
            "Lifecycle (native up before) failed (exit 3); values omitted.",
        });
        // stderr is not a terminal here: one fixed line, never the hook's.
        expect(stderr).toBe(`${NATIVE_HOOK_OUTPUT_TERMINAL_ONLY}\n`);
        expect(stdout + stderr).not.toContain("red hook line");
      } else {
        // After VM work starts, or for an error that is not a closed refusal,
        // nothing crosses: the start stays unconfirmed, as before.
        expect(error).toEqual({
          code: "E_STARTUP_INCOMPLETE",
          message: NATIVE_DETACHED_UNCONFIRMED,
        });
        expect(stderr).toBe("");
        expect(stdout + stderr).not.toContain("synthetic-private-value");
      }
    } finally {
      if (launcher.exitCode === null) {
        launcher.kill("SIGTERM");
        await launcher.exited;
      }
      await removeFixture(root);
    }
  }
}, 30_000);

for (const authored of [false, true]) {
  test(`concurrent diagnostic store creation waits for the complete ignore marker (authored=${authored})`, async () => {
    const root = await fixtureRoot("native-stderr-init-");
    const projectDir = join(root, ".hack");
    const scope = {
      projectRoot: root,
      projectDir,
      nativeHome: root,
      branch: null,
    };
    const store = join(
      projectDir,
      ".internal",
      authored ? "native-authored-runs" : "native-runs"
    );
    const marker = join(store, ".gitignore");
    const mappingPath = authored
      ? nativeAuthoredRunMappingPath
      : nativeRunMappingPath;
    const opened = Promise.withResolvers<void>();
    const release = Promise.withResolvers<void>();
    const open = fs.open;
    let paused = false;
    let observedEmpty = false;
    await mkdir(projectDir, { mode: 0o700 });
    const spy = spyOn(fs, "open").mockImplementation(
      async (...args: Parameters<typeof fs.open>) => {
        const file = await open(...args);
        if (args[0] !== marker) {
          return file;
        }
        if (
          !paused &&
          typeof args[1] === "number" &&
          (args[1] & constants.O_EXCL) !== 0
        ) {
          paused = true;
          opened.resolve();
          await release.promise;
        } else if (paused && (await file.stat()).size === 0) {
          const close = file.close.bind(file);
          file.close = async () => {
            await close();
            observedEmpty = true;
            release.resolve();
          };
        }
        return file;
      }
    );
    const timeout = setTimeout(() => release.resolve(), 4000);
    const first = mappingPath(scope, true);
    try {
      // Hold the first writer after O_EXCL, before its write. Release it only
      // after the rival has inspected and closed the still-empty marker.
      await Promise.race([opened.promise, first]);
      const second = mappingPath(scope, true);
      const [a, b] = await Promise.all([first, second]);
      expect(observedEmpty).toBe(true);
      expect(a).toBe(b);
      expect(await readFile(marker, "utf8")).toBe("*\n");
      expect(await readdir(store)).toEqual([".gitignore"]);
    } finally {
      clearTimeout(timeout);
      release.resolve();
      spy.mockRestore();
      await first.catch(() => undefined);
      await removeFixture(root);
    }
  });
}

test("a stalled diagnostic store initializer reports a lock timeout and preserves the marker", async () => {
  const root = await fixtureRoot("native-stderr-stall-");
  const projectDir = join(root, ".hack");
  try {
    const scope = {
      projectRoot: root,
      projectDir,
      nativeHome: root,
      branch: null,
    };
    await Promise.all(
      (
        [
          [nativeRunMappingPath, "native-runs", true],
          [nativeAuthoredRunMappingPath, "native-authored-runs", false],
        ] as const
      ).map(async ([mappingPath, name, create]) => {
        const store = join(projectDir, ".internal", name);
        await mkdir(store, { recursive: true, mode: 0o700 });
        const marker = join(store, ".gitignore");
        await writeFile(marker, "", { mode: 0o600 });
        await writeFile(`${marker}.init.lock`, `${process.pid}\n`, {
          mode: 0o600,
        });
        await expect(mappingPath(scope, create)).rejects.toMatchObject({
          code: "E_LOCKED",
          message: expect.stringContaining(
            "Retry when the other command finishes"
          ),
        });
        expect(await readFile(marker, "utf8")).toBe("");
      })
    );
  } finally {
    await removeFixture(root);
  }
}, 25_000);

test("overlapping failures keep the latest three run directories across the project", async () => {
  const root = await fixtureRoot("native-stderr-cap-");
  try {
    const projectDir = join(root, ".hack");
    await mkdir(projectDir, { mode: 0o700 });
    const scope = {
      projectRoot: root,
      projectDir,
      nativeHome: root,
      branch: null,
    };
    await prepareNativeAuthoredProjectRunStorage(scope);
    const paths = await Promise.all(
      Array.from({ length: 8 }, (_, i) =>
        saveNativeOwnerStderr(
          { ...scope, branch: `branch-${i}`, authored: i % 2 === 0 },
          Buffer.from(`attempt-${i}`)
        )
      )
    );
    const attempts = paths
      .flatMap((path, i) =>
        path ? [{ path, i, name: basename(dirname(path)) }] : []
      )
      .sort((a, b) => b.name.localeCompare(a.name));
    expect(attempts.length).toBeGreaterThanOrEqual(3);
    for (const [index, attempt] of attempts.entries()) {
      if (index < 3) {
        expect(await Bun.file(attempt.path).text()).toBe(
          `attempt-${attempt.i}`
        );
      } else {
        await expect(stat(dirname(attempt.path))).rejects.toHaveProperty(
          "code",
          "ENOENT"
        );
      }
    }

    // Model a late writer whose trim sees three newer UUIDv7 attempts. It
    // cannot offer a path to the file its own trim just removed.
    const internal = join(projectDir, ".internal");
    for (const [i, attempt] of attempts.slice(0, 3).entries()) {
      const directory = dirname(attempt.path);
      await rename(
        directory,
        join(
          dirname(directory),
          `failed-start-ffffffff-ffff-7000-8000-00000000000${i}`
        )
      );
    }
    expect(
      await saveNativeOwnerStderr(scope, Buffer.from("late"))
    ).toBeUndefined();
    const storeRoots = ["native-runs", "native-authored-runs"].map((name) =>
      join(internal, name)
    );
    const files = (
      await Promise.all(storeRoots.map((root) => readdir(root)))
    ).flat();
    expect(files.filter((name) => name !== ".gitignore")).toHaveLength(3);
    const legacy = `${"0".repeat(64)}.json.${"1".repeat(64)}.${crypto.randomUUID()}.owner-stderr`;
    await writeFile(join(internal, "native-authored-runs", legacy), "old", {
      mode: 0o600,
    });
    await retireNativeOwnerStderr(scope);
    for (const store of ["native-runs", "native-authored-runs"]) {
      expect(await readdir(join(internal, store))).toEqual([".gitignore"]);
    }
  } finally {
    await removeFixture(root);
  }
});

for (const json of [false, true]) {
  test(`first start, failed build and warm retry produce the detached output contract (json=${json})`, async () => {
    const root = await fixtureRoot("native-up-output-");
    const run = async (mode: string) => {
      const launcher = Bun.spawn(
        [process.execPath, fixture, "launcher", root, mode],
        {
          env: {
            ...fixtureEnv(root),
            HACK_LOGGER: "console",
            ...(json ? {} : { FIXTURE_TEXT_OUTPUT: "1" }),
          },
          stdout: "pipe",
          stderr: "pipe",
          timeout: 8000,
        }
      );
      const [code, stdout, stderr] = await Promise.all([
        launcher.exited,
        new Response(launcher.stdout).text(),
        new Response(launcher.stderr).text(),
      ]);
      expect(stdout + stderr).not.toContain("private-build-line");
      expect(stdout + stderr).not.toContain("private-fixture-tail");
      expect(stdout + stderr).not.toContain("private-post-cancel-tail");
      expect(stdout + stderr).not.toContain("synthetic hook output");
      return { code, stdout, stderr };
    };
    try {
      let diagnostic: string | undefined;
      for (const mode of ["first-build", "build-progress", "warm-build"]) {
        const result = await run(mode);
        if (mode === "build-progress") {
          expect(result.code).toBe(1);
          const progress =
            "Pool: ready\nBuild worker: failed in 1.5s\nBuild web: cancelled in 2.0s\n";
          const message = `Build failed for worker (stage: build). Native detached startup failed (native_build_failed); inspect hack ps before retrying; retained owners and recovery evidence are preserved. ${nativeIdlePoolNote()}`;
          const pathSource = json
            ? JSON.parse(result.stdout).error.message
            : result.stderr.trimEnd();
          diagnostic = pathSource.split("\nOwner stderr: ")[1];
          if (!diagnostic) {
            throw new Error("Missing detached owner diagnostic");
          }
          expect(diagnostic).toStartWith(
            `${join(root, ".hack", ".internal", "native-runs")}/`
          );
          const info = await stat(diagnostic);
          expect(info.mode & 0o777).toBe(0o600);
          expect(info.size).toBe(64 * 1024);
          const tail = await readFile(diagnostic, "utf8");
          expect(tail).toEndWith(
            "private-fixture-tail\nprivate-post-cancel-tail\n"
          );
          expect(tail).not.toContain("discard-prefix");
          const fullMessage = `${message}\nOwner stderr: ${diagnostic}`;
          if (json) {
            expect(result.stderr).toBe(progress);
            expect(JSON.parse(result.stdout)).toEqual({
              ok: false,
              error: {
                code: "E_STARTUP_INCOMPLETE",
                message: fullMessage,
                detail: {
                  stage: "build",
                  service: "worker",
                  failedServices: ["worker"],
                },
              },
            });
          } else {
            expect(result.stdout).toBe("");
            expect(result.stderr).toBe(
              `${progress}ERROR: E_STARTUP_INCOMPLETE: ${fullMessage}\n`
            );
          }
          continue;
        }
        expect(result.code).toBe(0);
        const build =
          mode === "first-build" ? "built in 2.4s" : "reused in 0.1s";
        expect(result.stderr).toBe(
          `Pool: ready\nBuild web: ${build}\nImage sample/cache:1: ready\n${SERVICE_PROGRESS}`
        );
        if (json) {
          expect(JSON.parse(result.stdout)).toEqual({
            ok: true,
            data: {
              action: "up",
              project: "fixture",
              branch: null,
              composeProject: "fixture",
              services: {
                started: ["web"],
                completed: ["seed"],
                warming: [],
                stopped: [],
                failed: [],
              },
              readiness: "ready",
              durationMs: expect.any(Number),
            },
          });
        } else {
          expect(result.stdout).toMatch(
            /^no address {2}up in \d+\.\ds · native\n$/
          );
        }
        if (diagnostic) {
          expect(await Bun.file(diagnostic).exists()).toBe(false);
        }
        await stop(root);
        await waitForFile(join(root, "stopped"));
        await rm(join(root, "stopped"));
      }
    } finally {
      await stop(root);
      await removeFixture(root);
    }
  }, 30_000);
}

test("detached restart prints the candidate launcher for all follow-up commands", async () => {
  for (const readiness of ["warming", "ready"]) {
    const root = await fixtureRoot("native-restart-guidance-");
    try {
      const launcher = Bun.spawn(
        [
          process.execPath,
          ...dnsPreload,
          fixture,
          "launcher",
          root,
          "restart-action",
        ],
        {
          env: {
            ...fixtureEnv(root),
            HACK_CANDIDATE_ENTRYPOINT: "hack-next",
            FIXTURE_TEXT_OUTPUT: "1",
            FIXTURE_READINESS: readiness,
            FIXTURE_READY_ADDRESS: "https://web-postgres.hack.local:18443",
          },
          stdout: "pipe",
          stderr: "pipe",
          timeout: 8000,
        }
      );
      const [code, stdout] = await Promise.all([
        launcher.exited,
        new Response(launcher.stdout).text(),
        new Response(launcher.stderr).text(),
      ]);
      expect(code).toBe(0);
      const command = "~/.hack-next/bin/hack-next";
      const status =
        readiness === "warming"
          ? "Project restarted; services and routes warm up now."
          : "Project restarted and is ready.";
      expect(stdout).toContain(
        `https://web-postgres.hack.local:18443  ${status} Use ${command} ps, ${command} logs SERVICE --no-follow, and ${command} down.`
      );
    } finally {
      await stop(root);
      await removeFixture(root);
    }
  }
}, 20_000);

test("detached native up closes with its served URL, published port or no address", async () => {
  for (const [address, warming] of [
    ["https://web-postgres.hack.local:18443", true],
    ["https://sample.hack.local:8443", false],
    ["127.0.0.1:18080", false],
    ["", false],
  ] as const) {
    const root = await fixtureRoot("native-detached-closing-");
    const launcher = Bun.spawn(
      [process.execPath, ...dnsPreload, fixture, "launcher", root, "ready"],
      {
        env: {
          ...fixtureEnv(root),
          FIXTURE_TEXT_OUTPUT: "1",
          FIXTURE_READY_ADDRESS: address,
          FIXTURE_READINESS: warming ? "warming" : "ready",
        },
        stdout: "pipe",
        stderr: "pipe",
        timeout: 8000,
      }
    );
    try {
      const [code, stdout, stderr] = await Promise.all([
        launcher.exited,
        new Response(launcher.stdout).text(),
        new Response(launcher.stderr).text(),
      ]);
      expect(code).toBe(0);
      expect(stderr).toBe(SERVICE_PROGRESS);
      expect(stdout).toStartWith(`${address || "no address"}  up in `);
      expect(stdout).toMatch(
        warming ? / · native · 1 route warming$/m : /\d+\.\ds · native$/m
      );
      await stop(root);
    } finally {
      await removeFixture(root);
    }
  }
}, 20_000);

test("a detached fixture owner exits when its root disappears", async () => {
  const root = await fixtureRoot("native-detached-root-");
  const launcher = Bun.spawn(
    [process.execPath, fixture, "launcher", root, "ready"],
    { env: fixtureEnv(root), stdout: "ignore", stderr: "ignore", timeout: 8000 }
  );
  try {
    expect(await launcher.exited).toBe(0);
    expect(await Bun.file(join(root, "owner.fixture-pid")).exists()).toBe(true);
  } finally {
    await removeFixture(root);
  }
}, 15_000);

/** The fixture's `prestart-long` refusal (the fixture runs on import, so it is not imported). */
const PRESTART_LONG_MESSAGE = `Selected source is too large. ${"assets/deeply/nested/".repeat(2100)}`;

/** Run one HACK-2339 fixture mode through a real launcher and owner. */
async function prestartRun(
  mode: string,
  terminal = false,
  env: Record<string, string> = {}
) {
  const root = await fixtureRoot("native-detached-prestart-");
  const launcher = Bun.spawn(
    [process.execPath, fixture, "launcher", root, mode],
    {
      env: {
        ...fixtureEnv(root),
        ...(terminal ? { FIXTURE_STDERR_TERMINAL: "1" } : {}),
        ...env,
      },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  try {
    const [code, stdout, stderr] = await Promise.all([
      launcher.exited,
      new Response(launcher.stdout).text(),
      new Response(launcher.stderr).text(),
    ]);
    return { code, stdout, stderr };
  } finally {
    if (launcher.exitCode === null) {
      launcher.kill("SIGTERM");
      await launcher.exited;
    }
    try {
      await stop(root);
      if (launcher.exitCode === 0) {
        await waitForFile(join(root, "stopped"));
      }
    } finally {
      await removeFixture(root);
    }
  }
}

test("HACK-2339: a refusal longer than one line, such as a long source-size list, crosses whole", async () => {
  const result = await prestartRun("prestart-long");
  expect(result.code).toBe(1);
  expect(JSON.parse(result.stdout).error).toEqual({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message: PRESTART_LONG_MESSAGE,
  });
}, 30_000);

test("HACK-2339: a real failed hook's output reaches a terminal launcher bounded per line", async () => {
  const result = await prestartRun("prestart-hook-long-line", true);
  expect(result.code).toBe(1);
  expect(JSON.parse(result.stdout).error.code).toBe("E_LIFECYCLE_FAILED");
  expect(result.stderr.split("\n")).toEqual([
    "Lifecycle (native up before): seed-check: head -c 3000000 /dev/zero | tr '\\000' x; echo; printf 'last line\\n'; exit 3",
    "x".repeat(500),
    "last line",
    "Lifecycle (native up before) failed (exit 3): seed-check: head -c 3000000 /dev/zero | tr '\\000' x; echo; printf 'last line\\n'; exit 3",
    "",
  ]);
}, 30_000);

test("HACK-2339: a persistent up.before command that cannot start shows its step and failure on a terminal", async () => {
  const result = await prestartRun("prestart-persistent-hook", true);
  expect(result.code).toBe(1);
  expect(JSON.parse(result.stdout).error.code).toBe("E_LIFECYCLE_FAILED");
  expect(result.stderr).toBe(
    "Lifecycle (native up before): session: run-session\nLifecycle session could not start.\n"
  );
}, 30_000);

test("HACK-2339: a failed hook's lines reach only a terminal stderr; otherwise one fixed line says how to see them", async () => {
  const terminal = await prestartRun("prestart-refusal", true);
  // Escape sequences dropped, each line bounded; never on stdout.
  expect(terminal.stderr).toBe(
    [
      "Lifecycle (native up before): seed-check: ./seed.sh",
      "[31mred hook line[0m",
      "x".repeat(500),
      "Lifecycle (native up before) failed (exit 3): seed-check: ./seed.sh",
      "",
    ].join("\n")
  );
  expect(terminal.stdout).not.toContain("red hook line");
  // A captured stderr (an agent tool, a pipe) never receives hook output.
  const captured = await prestartRun("prestart-hook-long-line");
  expect(captured.stderr).toBe(`${NATIVE_HOOK_OUTPUT_TERMINAL_ONLY}\n`);
  expect(captured.stdout + captured.stderr).not.toContain("last line");
  expect(JSON.parse(captured.stdout).error.code).toBe("E_LIFECYCLE_FAILED");
  expect(
    nativePrestartHookLines({ lines: undefined, terminal: false })
  ).toEqual([]);
  expect(nativePrestartHookLines({ lines: ["a"], terminal: true })).toEqual([
    "a",
  ]);
}, 60_000);

// HACK-3012: a native-format `up -d` whose graph owner failed after the pool
// was ready printed "startup was not confirmed" for an image that was not in
// the native VM and for a pool without capacity for a route, with no cause.
// The fixture's owner fails the way the command does and its launcher prints
// what the foreground prints.
const AUTHORED_OWNER_FAILURES = [
  {
    mode: "authored-image-missing",
    outcome: "removed",
    left: "exact native cleanup was confirmed",
    nativeCode: "graph_image_not_loaded",
    cause: {
      code: "graph_image_not_loaded",
      service: "web",
      image: `sha256:${"a".repeat(64)}`,
      reason: `Service web: image sha256:${"a".repeat(64)} is not loaded in the native VM, and an image named by its content ID cannot be pulled. Name the image by tag or as name@sha256:<digest> in the project configuration; the start then pulls it.`,
    },
  },
  {
    mode: "authored-bridge-capacity",
    outcome: "unreserved",
    left: "native runtime state was never reserved; the startup intent was retired and nothing is retained",
    nativeCode: "bridge_unavailable",
    cause: {
      code: "bridge_unavailable",
      reason: expect.stringMatching(
        /^Runtime: The pool has no application bridge capacity\. The native VM of this home was created without capacity for routes and published ports, and an existing VM is not given more\. To start with fresh volumes, .* Keep the original home for its data\.$/
      ),
    },
  },
  {
    mode: "authored-retained",
    outcome: "retained",
    left: "startup evidence is retained; inspect owned state before retrying",
    nativeCode: "graph_port_publication",
    cause: {
      code: "graph_port_publication",
      service: "web",
      reason:
        "Service web: Native publishes only TCP ports; keep UDP publication on the Compose backend.",
    },
  },
  {
    mode: "authored-no-cause",
    outcome: "removed",
    left: "exact native cleanup was confirmed",
    nativeCode: undefined,
    cause: undefined,
  },
] as const;

for (const failure of AUTHORED_OWNER_FAILURES) {
  test(`HACK-3012: a native-format owner that fails after the pool is ready sends its code and sentence (${failure.mode})`, async () => {
    const json = await prestartRun(failure.mode);
    expect(json.code).toBe(1);
    expect(json.stderr).toBe("Pool: ready\n");
    const { error } = JSON.parse(json.stdout) as {
      error: {
        code: string;
        message: string;
        detail: { cause?: { reason: string } };
      };
    };
    const head = `Native authored startup failed${failure.nativeCode ? ` (${failure.nativeCode})` : ""}; stage runtime; ${failure.left}. Values omitted.`;
    expect<unknown>(error).toEqual({
      code: "E_STARTUP_INCOMPLETE",
      message: failure.cause ? `${head}\n${error.detail.cause?.reason}` : head,
      detail: {
        outcome: failure.outcome,
        canceled: false,
        stage: "runtime",
        ...(failure.nativeCode ? { nativeCode: failure.nativeCode } : {}),
        ...(failure.cause ? { cause: failure.cause } : {}),
      },
    });
    expect(json.stdout).not.toContain("was not confirmed");
    expect(json.stdout).not.toContain("retained owners");

    // The text form: progress on stderr, then the code and the same
    // sentences as the CLI prints an error, and no stack.
    const text = await prestartRun(failure.mode, false, {
      FIXTURE_TEXT_OUTPUT: "1",
    });
    expect(text.code).toBe(1);
    expect(text.stderr).toBe("Pool: ready\n");
    const [first, ...rest] = error.message.split("\n");
    expect(text.stdout).toContain(`E_STARTUP_INCOMPLETE: ${first}`);
    for (const line of rest) {
      expect(text.stdout).toContain(line);
    }
    expect(text.stdout).not.toContain("was not confirmed");
    expect(text.stdout + text.stderr).not.toMatch(/^\s+at /m);
    expect(text.stdout + text.stderr).not.toContain("synthetic hook output");
  }, 30_000);
}

/**
 * HACK-3054: the detached refusal a native-format start sends when its pool
 * has no capacity for a route. `hack up -d` prints it once, with its code and
 * the runtime sentence, and no stack; `--json` prints one JSON error and only
 * the progress line on stderr. With HACK_DEBUG=1 the stack's frames follow,
 * but the refusal is still printed once (a real run with HACK_DEBUG=1 printed
 * it twice, the second time as `HackCliError:` and its stack).
 */
test("HACK-3054: a detached prestart refusal is printed once, with no stack unless HACK_DEBUG=1", async () => {
  const mode = "authored-bridge-capacity";
  const json = await prestartRun(mode);
  expect(json.code).toBe(1);
  expect(json.stderr).toBe("Pool: ready\n");
  // One JSON document on stdout, nothing else.
  const envelope = JSON.parse(json.stdout) as {
    ok: boolean;
    error: { code: string; message: string };
  };
  expect(envelope.ok).toBe(false);
  expect(envelope.error.code).toBe("E_STARTUP_INCOMPLETE");
  const [head, runtime] = envelope.error.message.split("\n");
  expect(head).toContain("(bridge_unavailable)");
  expect(runtime).toStartWith(
    "Runtime: The pool has no application bridge capacity."
  );

  const count = (text: string, part: string) => text.split(part).length - 1;
  for (const debug of [false, true]) {
    const text = await prestartRun(mode, false, {
      FIXTURE_TEXT_OUTPUT: "1",
      ...(debug ? { HACK_DEBUG: "1" } : {}),
    });
    const all = text.stdout + text.stderr;
    expect(text.code).toBe(1);
    expect(text.stderr).toBe("Pool: ready\n");
    expect(count(all, `E_STARTUP_INCOMPLETE: ${head}`)).toBe(1);
    expect(count(all, head ?? "")).toBe(1);
    expect(count(all, runtime ?? "")).toBe(1);
    expect(all).not.toContain("HackCliError:");
    expect(/^\W*\s+at /m.test(all)).toBe(debug);
  }
}, 60_000);

test("HACK-3012: only an owner that reports nothing is unconfirmed, and that text claims no kept evidence", async () => {
  const json = await prestartRun("authored-silent");
  expect(json.code).toBe(1);
  expect(json.stderr).toBe("Pool: ready\n");
  expect(json.stdout).not.toContain("synthetic-private-value");
  expect(JSON.parse(json.stdout)).toEqual({
    ok: false,
    error: {
      code: "E_STARTUP_INCOMPLETE",
      message: NATIVE_DETACHED_UNCONFIRMED,
    },
  });
  expect(NATIVE_DETACHED_UNCONFIRMED).toBe(
    "Native detached startup was not confirmed: the start ended without reporting a result. Run hack ps to see what it left. If hack ps shows a run or retained state of this project, run hack down first, then start again."
  );
  expect(NATIVE_DETACHED_UNCONFIRMED).not.toContain("preserved");
  expect(NATIVE_DETACHED_UNCONFIRMED).not.toContain("evidence");
}, 30_000);

test("detached JSON retains every image refusal and recovery action", async () => {
  const result = await prestartRun("image-batch-errors");
  expect(result.code).toBe(1);
  expect(JSON.parse(result.stdout)).toMatchObject({
    ok: false,
    error: {
      code: "E_LIFECYCLE_FAILED",
      detail: {
        images: [
          {
            reference: "fixture/image:a",
            code: "provider_busy",
            recovery:
              "Run hack up again after the current image work finishes.",
          },
          {
            reference: "fixture/image:b",
            code: "image_disk_space",
            recovery: "Free disk space and run hack up again.",
          },
          {
            reference: "fixture/image:c",
            code: "registry_image",
            reason:
              "Registry layer download from registry.example.test failed after 3 attempt(s): the transfer timed out",
            recovery:
              "Run hack pull when the registry is reachable, then retry hack up.",
          },
        ],
      },
    },
  });
}, 30_000);

test("HACK-2351: image work longer than the budget, with heartbeats, still completes", async () => {
  const result = await prestartRun("slow-images");
  expect(result.code, result.stdout || result.stderr).toBe(0);
  expect(JSON.parse(result.stdout)).toMatchObject({
    ok: true,
    data: { action: "up", services: { started: ["web"] } },
  });
}, 30_000);

for (const mode of ["slow-runtime", "images-ceiling", "images-wait-ceiling"]) {
  test(`HACK-2351: ${mode} times out naming its phase, and its owner has stopped when the launcher returns`, async () => {
    const root = await fixtureRoot("native-detached-deadline-");
    const launcher = Bun.spawn(
      [process.execPath, fixture, "launcher", root, mode],
      {
        env: fixtureEnv(root),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    try {
      const [code, stdout] = await Promise.all([
        launcher.exited,
        new Response(launcher.stdout).text(),
      ]);
      expect(code).toBe(1);
      const error = JSON.parse(stdout).error;
      if (mode === "images-wait-ceiling") {
        expect(error.message.split("\n")).toEqual([
          "Image unavailable: another start is downloading docker.io/fixture/image:stable.",
          "Already present: could not verify.",
          "Run hack up again after the download finishes.",
        ]);
      } else {
        expect(error.code).toBe("E_STARTUP_TIMEOUT");
        expect(error.message).toContain(
          mode === "slow-runtime"
            ? "it was starting the native runtime when its 1 s budget"
            : "it was building and loading service images when its 2 s ceiling"
        );
        expect(error.message).toContain("Run hack down for this instance next");
      }
      // The launcher waited for the owner to stop before it returned.
      expect(await readFile(join(root, "stopped"), "utf8")).toBe(
        "down.before\nprocess.stop\ndown.after\n"
      );
    } finally {
      await stop(root);
      if (launcher.exitCode === null) {
        launcher.kill("SIGTERM");
        await launcher.exited;
      }
      await removeFixture(root);
    }
  }, 30_000);
}

test("startup timing records cross the detached owner and match the JSONL file", async () => {
  const root = await fixtureRoot("native-detached-timing-");
  const runtime = join(root, "runtime");
  await writeFile(
    runtime,
    `#!${process.execPath}
import { writeSync } from "node:fs";
const [fd, trace, parent, anchor] = process.argv[2].split("=")[1].split(":");
for (const [index, step] of ["containers.started", "services.ready"].entries()) {
  writeSync(Number(fd), JSON.stringify({
    schema: "hack.timings/1", trace, parent, span: String(index + 1).repeat(16),
    proc: "runtime", clock: "host", origin_unix_us: Date.now() * 1000,
    origin_mono_us: Number(anchor), step, start_us: index * 1000, dur_us: 100,
    outcome: "ok", attrs: {},
  }) + "\\n");
}
`,
    { mode: 0o700 }
  );
  const child = Bun.spawn(
    [process.execPath, fixture, "launcher", root, "timings"],
    {
      env: fixtureEnv(root),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  try {
    const stdout = await new Response(child.stdout).text();
    expect(await new Response(child.stderr).text()).toBe(SERVICE_PROGRESS);
    expect(await child.exited).toBe(0);
    const records = JSON.parse(stdout).data.timings;
    expect(records.map((r: { step: string }) => r.step)).toEqual(
      expect.arrayContaining([
        "cli.owner.launch",
        "containers.started",
        "services.ready",
        "cli.owner.accept",
        "cli.result.prepare",
        "command.total",
      ])
    );
    const command = records.find(
      (r: { step: string }) => r.step === "command.total"
    );
    const owner = records.find(
      (r: { step: string }) => r.step === "cli.owner.launch"
    );
    expect(owner).toMatchObject({
      proc: "owner",
      parent: command.span,
      trace: command.trace,
      clock: "host",
    });
    expect(
      records
        .filter((r: { proc: string }) => r.proc === "runtime")
        .every(
          (r: { parent: string; trace: string }) =>
            r.parent === command.span && r.trace === command.trace
        )
    ).toBe(true);
    expect(
      (await readFile(join(root, "timings.jsonl"), "utf8"))
        .trim()
        .split("\n")
        .map((line) => JSON.parse(line))
    ).toEqual(records);
    process.kill(Number(await waitForFile(join(root, "owner.pid"))), 0);
  } finally {
    await stop(root);
    await removeFixture(root);
  }
}, 10_000);

import { afterEach, expect, setDefaultTimeout, test } from "bun:test";
import {
  chmod,
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  realpath,
  rm,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { withNativeAuthoredProjectAdmission } from "../src/backends/native-authored-project-run.ts";
import { nativeBetaNotice } from "../src/backends/native-beta.ts";
import {
  NATIVE_EXEC_SELECTION_REFUSAL,
  NATIVE_RUN_EMPTY_SELECTION_REFUSAL,
} from "../src/backends/native-project-one-off.ts";
import { isRecord } from "../src/lib/guards.ts";
import { NATIVE_AUTHORED_RESTART_NOTHING_RUNNING } from "../src/lib/native-authored-command.ts";
import { nativeSetupScriptReply } from "./helpers/native-setup-inspection.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

const roots: string[] = [];
const invocations = new Map<AbortController, Promise<unknown>>();
const PRIVATE = "synthetic-private-dispatch-diagnostic";
const CLI_TIMEOUT_MS = 15_000;
const FOREGROUND_ERROR = /^ERROR: (.+)$/m;
// The source CLI cases need time for fixture setup, subprocess exit and assertions.
// The setup inspection and Ctrl-C cases use their own deadlines.
setDefaultTimeout(CLI_TIMEOUT_MS + 5000);
const realCompiler = requireTestConfigCompiler();
afterEach(async () => {
  // Bun can stop awaiting a test without stopping its async work.
  for (const controller of invocations.keys()) {
    controller.abort(
      new Error("Source CLI test ended before its invocation completed")
    );
  }
  await Promise.allSettled(invocations.values());
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});
async function fixture(setup: "ready" | "not_set_up" = "ready") {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-authored-dispatch-"))
  );
  roots.push(root);
  await mkdir(join(root, ".hack"), { mode: 0o700 });
  if (setup === "ready") {
    await mkdir(join(root, "candidate"), { mode: 0o700 });
  }
  await Bun.write(
    join(root, ".hack/hack.project.json"),
    "{malformed authored input"
  );
  const native = join(root, "native");
  await Bun.write(
    native,
    `#!${process.execPath}
${nativeSetupScriptReply(setup)}
await Bun.write(${JSON.stringify(join(root, "runtime-called"))}, "unexpected-runtime-call");
process.exit(2);
`
  );
  await chmod(native, 0o700);
  const compiler = join(root, "compiler");
  await Bun.write(
    compiler,
    `#!${process.execPath}
await Bun.write(${JSON.stringify(join(root, "compiler-called"))}, "pure-compiler-call");
if(process.argv[2]==='--protocol')console.log(JSON.stringify({transport_version:1,authored_version:1,plan_version:1,resolve_version:1,local_version:1,env_plan_version:1,routing_plan_version:1,host_env_plan_version:1,endpoint_plan_version:1}));
else console.log(JSON.stringify({transport_version:1,ok:false,diagnostics:[{code:'invalid_json',pointer:'/',document:'project',message:${JSON.stringify(PRIVATE)}}]}));
`
  );
  await chmod(compiler, 0o700);
  return { root, native, compiler, setup };
}
test("timed setup inspection leaves the runtime effect marker absent", async () => {
  const selected = await fixture();
  const child = Bun.spawn(
    [
      selected.native,
      `--internal-timings=3:${"1".repeat(32)}:${"2".repeat(16)}:1:runtime`,
      "--candidate-root",
      join(selected.root, "candidate"),
      "runtime",
      "setup",
      "inspect",
      "--json",
    ],
    { stdout: "pipe", stderr: "pipe" }
  );
  const output = await new Response(child.stdout).text();
  expect(await child.exited).toBe(0);
  expect(JSON.parse(output)).toMatchObject({
    setup_only: true,
    state: "ready",
  });
  expect(await Bun.file(join(selected.root, "runtime-called")).exists()).toBe(
    false
  );
}, 5000);

type Invocation = {
  readonly selected: Awaited<ReturnType<typeof fixture>>;
  readonly args: readonly string[];
  readonly backend?: string;
  readonly logger?: "console";
  /**
   * `darwin` preloads tests/helpers/darwin-platform-preload.ts into the child,
   * so authored dispatch takes its macOS branches on any host (HACK-2950).
   */
  readonly platform?: Platform;
};

/** The platforms a platform-explicit row runs on. */
const PLATFORMS = ["host", "darwin"] as const;
type Platform = (typeof PLATFORMS)[number];
const DARWIN_PRELOAD = resolve(
  import.meta.dir,
  "helpers/darwin-platform-preload.ts"
);

function invoke(opts: Invocation) {
  const controller = new AbortController();
  const invocation = invokeSourceCli(opts, controller).finally(() => {
    invocations.delete(controller);
  });
  invocations.set(controller, invocation);
  return invocation;
}

async function invokeSourceCli(opts: Invocation, controller: AbortController) {
  const { root, native, compiler } = opts.selected;
  const { signal } = controller;
  const child = Bun.spawn(
    [
      process.execPath,
      ...(opts.platform === "darwin" ? ["--preload", DARWIN_PRELOAD] : []),
      resolve(import.meta.dir, "../index.ts"),
      "--path",
      root,
      ...opts.args,
    ],
    {
      cwd: root,
      env: {
        PATH: process.env.PATH ?? "",
        HOME: root,
        // Bun loads dotenv from the working directory even with an explicit
        // environment. Keep the launcher and its re-exec on fixture settings.
        BUN_OPTIONS: "--no-env-file",
        CI: "1",
        HACK_EXECUTION_MODE: "ci",
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
        HACK_NO_INTERACTIVE: "1",
        HACK_HOME: join(root, "home"),
        HACK_CONFIG_COMPILER_BINARY: compiler,
        HACK_NATIVE_BINARY: native,
        HACK_NATIVE_HOME: join(root, "candidate"),
        ...(opts.logger === undefined ? {} : { HACK_LOGGER: opts.logger }),
        ...(opts.backend === undefined
          ? {}
          : { HACK_RUNTIME_BACKEND: opts.backend }),
      },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      signal,
      killSignal: "SIGKILL",
    }
  );
  const timer = setTimeout(() => {
    controller.abort(
      new Error(`Source CLI timed out after ${CLI_TIMEOUT_MS}ms`)
    );
  }, CLI_TIMEOUT_MS);
  try {
    const [stdout, stderr, code] = await Promise.race([
      Promise.all([
        new Response(child.stdout).text(),
        new Response(child.stderr).text(),
        child.exited,
      ]),
      new Promise<never>((_, reject) => {
        signal.addEventListener("abort", () => reject(signal.reason), {
          once: true,
        });
      }),
    ]);
    signal.throwIfAborted();
    expect(stdout.length + stderr.length).toBeLessThan(64 * 1024);
    expect(stdout + stderr).not.toContain(PRIVATE);
    expect(await Bun.file(join(root, "runtime-called")).exists()).toBe(false);
    if (opts.selected.setup === "ready") {
      expect(await readdir(join(root, "candidate"))).toEqual([]);
    } else {
      expect(await readdir(root)).not.toContain("candidate");
    }
    signal.throwIfAborted();
    return { stdout, stderr, code };
  } finally {
    clearTimeout(timer);
    if (child.exitCode === null) {
      controller.abort();
    }
    await child.exited;
  }
}

test("authored logs refuses --since with --no-follow by name before input or runtime work", async () => {
  const selected = await fixture();
  const result = await invoke({
    selected,
    args: ["logs", "web", "--no-follow", "--since", "1m"],
    backend: "native",
    logger: "console",
  });
  expect(result.code).toBe(1);
  expect(result.stderr).toContain("See `hack logs --help` for usage.");
  expect(result.stderr).toContain("--since currently requires --follow");
  expect(await Bun.file(join(selected.root, "compiler-called")).exists()).toBe(
    false
  );
});

// HACK-2950: off macOS authored dispatch refuses every native-engine form as
// unsupported, so each row also runs in a darwin child: the argv itself must be
// refused on macOS too, not only by the off-macOS platform gate. `restart
// --json` is supported on macOS (HACK-2927);
// tests/native-authored-refusal-codes-cli.test.ts pins it.
// HACK-3003: the refusal names the flag or form on macOS, and the platform
// off macOS.
const RUN_NEEDS =
  "hack run: it needs one service and a command, as in hack run <service> -- <command>, and --workdir must be an absolute path.";
test.each(
  [
    { args: ["run", "web"], onMacos: RUN_NEEDS },
    {
      args: ["run", "--profile", "dev", "web", "--", "true"],
      onMacos:
        "hack run: --profile is not supported for a native-format project on the native engine yet.",
    },
    {
      args: ["run", "--env", "base", "web", "--", "true"],
      onMacos:
        "hack run: --env is not supported for a native-format project on the native engine yet.",
    },
    {
      args: ["run", "--workdir", "relative", "web", "--", "true"],
      onMacos: RUN_NEEDS,
    },
  ].flatMap((row) => PLATFORMS.map((platform) => ({ ...row, platform })))
)("source CLI native $args on $platform refuses before compiler or runtime work", async ({
  args,
  onMacos,
  platform,
}) => {
  const selected = await fixture();
  const value = await invoke({ selected, args, backend: "native", platform });
  expect(value.code).toBe(1);
  expect(value.stdout + value.stderr).toContain("E_NATIVE_PROJECT_UNSUPPORTED");
  const onDarwin = platform === "darwin" || process.platform === "darwin";
  expect(value.stdout + value.stderr).toContain(
    onDarwin
      ? onMacos
      : "hack run: a native-format project runs on the native engine on macOS only."
  );
  expect(value.stdout + value.stderr).toContain(
    "This request ran no input or runtime operation."
  );
  expect(await Bun.file(join(selected.root, "compiler-called")).exists()).toBe(
    false
  );
  expect(await readdir(join(selected.root, ".hack"))).toEqual([
    "hack.project.json",
  ]);
});

test("source CLI native restart <service> names the unsupported targeted restart before compiler or runtime work (HACK-2927)", async () => {
  const selected = await fixture();
  const value = await invoke({
    selected,
    args: ["restart", "web"],
    backend: "native",
  });
  expect(value.code).toBe(1);
  expect(value.stdout + value.stderr).toContain(
    "E_NATIVE_PROJECT_UNSUPPORTED: hack restart <service> restarts one service, which a native-format project does not support yet. Run hack restart to restart the whole project."
  );
  expect(await Bun.file(join(selected.root, "compiler-called")).exists()).toBe(
    false
  );
  expect(await readdir(join(selected.root, ".hack"))).toEqual([
    "hack.project.json",
  ]);
});

/**
 * HACK-1371: on the native backend an empty `run --env`/`--profile` is the
 * same closed E_USAGE refusal for an authored project as for a legacy one. It
 * is checked before authored dispatch, which would otherwise refuse it with
 * the broader E_NATIVE_PROJECT_UNSUPPORTED.
 *
 * HACK-1360: an authored project on the Compose backend (the default, or an
 * explicit `compose`) refuses the same way before any compiler work, instead
 * of reading `--env ""` as the base env and `--profile ""` as no profiles.
 */
const EMPTY_RUN_SELECTIONS = [
  ["--profile", ""],
  ["--profile", " , "],
  ["--env", ""],
  ["--env=  "],
] as const;
test.each(
  ["native", "compose", undefined].flatMap((backend) =>
    EMPTY_RUN_SELECTIONS.map((args) => ({ backend, args: [...args] }))
  )
)("source CLI run %j refuses as an empty selection before authored dispatch", async ({
  backend,
  args,
}) => {
  const selected = await fixture();
  const value = await invoke({
    selected,
    args: ["run", ...args, "web", "--", "true"],
    backend,
    logger: "console",
  });
  expect(value.code).toBe(1);
  expect(value.stdout).toBe("");
  expect(value.stderr).toBe(
    `ERROR: E_USAGE: ${NATIVE_RUN_EMPTY_SELECTION_REFUSAL}\n`
  );
  expect(await Bun.file(join(selected.root, "compiler-called")).exists()).toBe(
    false
  );
  expect(await readdir(join(selected.root, ".hack"))).toEqual([
    "hack.project.json",
  ]);
});

/**
 * HACK-1360: on the native backend an authored project's exec refuses an empty
 * `--env`/`--profile` with the same closed E_USAGE line as a legacy project,
 * before authored dispatch, compiler or runtime work. A non-empty value still
 * reaches authored dispatch and its E_NATIVE_PROJECT_UNSUPPORTED refusal.
 */
test.each(
  EMPTY_RUN_SELECTIONS.map((args) => ({ args: [...args] }))
)("source CLI native exec %j refuses as an empty selection before authored dispatch", async ({
  args,
}) => {
  const selected = await fixture();
  const value = await invoke({
    selected,
    args: ["exec", ...args, "web", "--", "true"],
    backend: "native",
    logger: "console",
  });
  expect(value.code).toBe(1);
  expect(value.stdout).toBe("");
  expect(value.stderr).toBe(
    `ERROR: E_USAGE: ${NATIVE_EXEC_SELECTION_REFUSAL}\n`
  );
  expect(await Bun.file(join(selected.root, "compiler-called")).exists()).toBe(
    false
  );
  expect(await readdir(join(selected.root, ".hack"))).toEqual([
    "hack.project.json",
  ]);
});

test.each(
  PLATFORMS
)("source CLI native exec with a named --env reaches authored dispatch on %s", async (platform) => {
  const selected = await fixture();
  const value = await invoke({
    selected,
    args: ["exec", "--env", "staging", "web", "--", "true"],
    backend: "native",
    logger: "console",
    platform,
  });
  expect(value.code).toBe(1);
  // HACK-2950: the darwin child shows macOS refuses it too.
  expect(value.stdout + value.stderr).toContain("E_NATIVE_PROJECT_UNSUPPORTED");
  expect(value.stderr).not.toContain(NATIVE_EXEC_SELECTION_REFUSAL);
});

test.each([
  { flags: ["--detach"] },
  { flags: ["-d"] },
  { flags: ["--detach", "--json"] },
  { flags: ["--json"] },
])("source CLI native up %j reports the foreground refusal for a start that started nothing", async ({
  flags,
}) => {
  const selected = await fixture();
  // If Bun loads this, the setup probe carries --step-store and misses the
  // fixture's exact setup argv, before any detached startup is attempted.
  await Bun.write(join(selected.root, ".env"), "HACK_STEP_STORE=on\n");
  // HACK-2909: the foreground refusal to compare with. It runs first: a later
  // command retires the detached start's failed-run diagnostic.
  const foreground = await invoke({
    selected,
    args: ["up"],
    backend: "native",
    logger: "console",
  });
  const refusal = FOREGROUND_ERROR.exec(foreground.stdout + foreground.stderr);
  if (!refusal?.[1]) {
    throw new Error("Missing foreground refusal");
  }
  const value = await invoke({
    selected,
    args: ["up", ...flags],
    backend: "native",
  });
  expect(value.code).toBe(1);
  expect(value.stdout + value.stderr).not.toContain(PRIVATE);
  expect(value.stdout + value.stderr).not.toMatch(/^\s+at /m);
  // Nothing was started or reserved, so the detached start reports the
  // foreground's own code and sentence, never "was not confirmed".
  // Off macOS the request is refused before input; on macOS the malformed
  // input fails admission. Both start nothing.
  expect(refusal[1]).toStartWith(
    process.platform === "darwin"
      ? "E_STARTUP_INCOMPLETE: Native authored startup failed"
      : "E_NATIVE_PROJECT_UNSUPPORTED: hack up: a native-format project runs on the native engine on macOS only."
  );
  const [code, ...sentence] = refusal[1].split(": ");
  expect(value.stdout + value.stderr).toContain(code ?? "missing");
  expect(value.stdout + value.stderr).toContain(sentence.join(": "));
  expect(value.stdout + value.stderr).not.toContain("was not confirmed");
  expect(await Bun.file(join(selected.root, "runtime-called")).exists()).toBe(
    false
  );
  // Admitted macOS startup acquires the existing private admission store before
  // parsing input. Failure releases its locks without publishing intent or run.
  expect((await readdir(join(selected.root, ".hack"))).sort()).toEqual(
    process.platform === "darwin"
      ? [".internal", "hack.project.json"]
      : ["hack.project.json"]
  );
  if (process.platform === "darwin") {
    const internal = join(selected.root, ".hack/.internal");
    expect(await readdir(internal)).toEqual(["native-authored-runs"]);
    const store = join(internal, "native-authored-runs");
    const entries = (await readdir(store)).sort();
    expect(await Bun.file(join(store, ".gitignore")).text()).toBe("*\n");
    const message = flags.some((flag) => flag === "--json")
      ? JSON.parse(value.stdout).error.message
      : value.stdout + value.stderr;
    // HACK-2909: a diagnostic is kept and named only when the owner wrote to
    // its stderr, so the message never points at an empty file.
    if (message.includes("Owner stderr: ")) {
      expect(entries).toEqual([
        ".gitignore",
        expect.stringMatching(/^failed-start-[a-f0-9-]{36}$/),
      ]);
      const failedRun = join(store, entries[1] ?? "missing");
      expect(await readdir(failedRun)).toEqual(["owner.stderr"]);
      const diagnostic = join(failedRun, "owner.stderr");
      const info = await lstat(diagnostic);
      expect(info.isFile()).toBe(true);
      expect(info.mode & 0o777).toBe(0o600);
      expect(info.size).toBeGreaterThan(0);
      expect(info.size).toBeLessThanOrEqual(64 * 1024);
      expect(message).toContain(`Owner stderr: ${diagnostic}`);
    } else {
      expect(entries).toEqual([".gitignore"]);
    }

    // No live owner or published run remains. Down retires the failed attempt.
    const down = await invoke({ selected, args: ["down"], backend: "native" });
    expect(down.code).toBe(0);
    expect(await readdir(store)).toEqual([".gitignore"]);
  }
});

test("source CLI omitted backend takes a foreground up to the Compose start, not the native runtime (HACK-3014)", async () => {
  const selected = await fixture();
  const value = await invoke({ selected, args: ["up"] });
  expect(value.code).toBe(1);
  expect(value.stdout + value.stderr).toContain("E_CONFIG_INVALID");
  expect(value.stdout + value.stderr).not.toContain(PRIVATE);
  // The start reads the project: the fixture's file is malformed, so it stops
  // there, as `hack up --detach` does.
  expect(await Bun.file(join(selected.root, "compiler-called")).exists()).toBe(
    true
  );
  expect(await Bun.file(join(selected.root, "runtime-called")).exists()).toBe(
    false
  );
  expect(await readdir(join(selected.root, ".hack"))).toEqual([
    "hack.project.json",
  ]);
});

test("source CLI mixed authored families refuse before native dispatch", async () => {
  const selected = await fixture();
  await Bun.write(
    join(selected.root, ".hack/docker-compose.yml"),
    "services: {}\n"
  );
  const value = await invoke({ selected, args: ["up"], backend: "native" });
  expect(value.code).toBe(1);
  expect(value.stdout + value.stderr).toContain("E_NATIVE_PROJECT_CONFLICT");
  expect(await Bun.file(join(selected.root, "compiler-called")).exists()).toBe(
    false
  );
});

const macTest = process.platform === "darwin" ? test : test.skip;
// HACK-2997: a project that was never started has no run folder, and its plain
// `hack down` says so and exits 0, as it does after an earlier stop. It used to
// exit 1 with the catch-all stop refusal, which failed a teardown step that
// runs `hack down` in every project. The stop reads no project input (the
// fixture's is malformed and the compiler is never called), so a routed and an
// unrouted project take this same path. The darwin child takes the macOS
// branches on any host; nothing here needs a runtime.
test("ordinary source CLI down in a project that was never started says nothing is retained, without compiler or runtime work", async () => {
  const selected = await fixture();
  const value = await invoke({
    selected,
    args: ["down"],
    backend: "native",
    logger: "console",
    platform: "darwin",
  });
  expect(value.stdout + value.stderr).toContain(
    "Nothing to recover: no native project state is retained for this selection; nothing was changed."
  );
  expect(value.stdout + value.stderr).not.toContain("ERROR:");
  expect(value.stdout + value.stderr).not.toContain("E_LIFECYCLE_FAILED");
  expect(value.code).toBe(0);
  expect(await Bun.file(join(selected.root, "compiler-called")).exists()).toBe(
    false
  );
  expect(await readdir(join(selected.root, ".hack"))).toEqual([
    "hack.project.json",
  ]);
});

test.each([
  false,
  true,
])("restart with no native home requires consent before a start or detached launch (json=%s)", async (json) => {
  const selected = await fixture("not_set_up");
  const result = await invoke({
    selected,
    args: json ? ["restart", "--json"] : ["restart"],
    backend: "native",
    platform: "darwin",
  });
  expect(result.code).toBe(1);
  if (json) {
    expect(JSON.parse(result.stdout).error).toMatchObject({
      code: "E_NATIVE_SETUP_REQUIRED",
      detail: { runtime_setup: "not_set_up" },
    });
  } else {
    expect(result.stdout + result.stderr).toContain("hack native setup");
  }
  for (const marker of ["compiler-called", "runtime-called"]) {
    expect(await Bun.file(join(selected.root, marker)).exists()).toBe(false);
  }
});

// The malformed project trips a marker in the start's real compiler path.
// A refusal from the stop half or launcher cannot satisfy that assertion.
macTest.each(["new", "retired"] as const)(
  "restart --json reaches startup from a %s run store and prints one result",
  async (state) => {
    const selected = await fixture();
    if (state === "retired") {
      // Leave the same empty store as a clean stop, through normal admission.
      await withNativeAuthoredProjectAdmission(
        {
          projectRoot: selected.root,
          projectDir: join(selected.root, ".hack"),
          nativeHome: join(selected.root, "candidate"),
          branch: null,
        },
        () => Promise.resolve()
      );
    }
    const reply = await invoke({
      selected,
      args: ["restart", "--json"],
      backend: "native",
    });
    expect(reply.code).toBe(1);
    // The detached owner knows why the start failed. A closed channel alone
    // also gives E_STARTUP_INCOMPLETE, but would lose the compiler refusal.
    expect(JSON.parse(reply.stdout)).toMatchObject({
      ok: false,
      error: {
        code: "E_STARTUP_INCOMPLETE",
        message: expect.stringContaining("Native authored startup failed"),
        detail: { outcome: "not-started", stage: "inputs" },
      },
    });
    expect(reply.stdout + reply.stderr).not.toContain("was not confirmed");
    expect(reply.stdout + reply.stderr).not.toContain(PRIVATE);
    expect(await Bun.file(join(selected.root, "compiler-called")).text()).toBe(
      "pure-compiler-call"
    );
    expect(await Bun.file(join(selected.root, "runtime-called")).exists()).toBe(
      false
    );
  }
);

// HACK-3004: this project was never started, so `restart` has nothing to stop
// and starts it. With this fixture's malformed project file the start fails,
// and it fails as `hack up` does: same exit code and same error line, never
// the stop refusal. Off macOS both commands get the platform refusal and no
// note. The darwin child shows macOS's dispatch branches on any host.
test.each(
  PLATFORMS
)("source CLI restart of a never-started project starts it on %s and reports what hack up reports", async (platform) => {
  const up = await invoke({
    selected: await fixture(),
    args: ["up"],
    backend: "native",
    logger: "console",
    platform,
  });
  const restart = await invoke({
    selected: await fixture(),
    args: ["restart"],
    backend: "native",
    logger: "console",
    platform,
  });
  const upOutput = up.stdout + up.stderr;
  const restartOutput = restart.stdout + restart.stderr;
  const upError = FOREGROUND_ERROR.exec(upOutput)?.[1];
  expect(upError).toBeDefined();
  expect(restart.code).toBe(up.code);
  expect(restart.code).toBe(1);
  // A platform refusal may name its command.
  expect(FOREGROUND_ERROR.exec(restartOutput)?.[1]).toBe(
    upError?.replace("hack up:", "hack restart:")
  );
  expect(restartOutput).not.toContain("E_LIFECYCLE_FAILED");
  expect(restartOutput).not.toContain("nothing was restarted");
  const darwin = platform === "darwin" || process.platform === "darwin";
  expect(restartOutput.includes(NATIVE_AUTHORED_RESTART_NOTHING_RUNNING)).toBe(
    darwin
  );
  expect(upOutput).not.toContain(NATIVE_AUTHORED_RESTART_NOTHING_RUNNING);
});

macTest.each([
  // HACK-1312: with nothing retained, omitted-profile recovery is a no-op.
  { name: "omitted", args: [], code: null },
  {
    name: "explicit-empty",
    args: ["--profile", ""],
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
  },
  {
    name: "explicit-named",
    args: ["--profile", "dev"],
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
  },
])(
  "source CLI recovery keeps $name profile selection without input or runtime work",
  async ({ args, code }) => {
    const selected = await fixture();
    await Bun.write(
      join(selected.root, ".hack/hack.env.default.yaml"),
      `values: [${PRIVATE}`
    );
    const value = await invoke({
      selected,
      args: ["down", "--recover", ...args],
      backend: "native",
      logger: "console",
    });
    if (code === null) {
      expect(value.code).toBe(0);
      expect(value.stdout + value.stderr).toContain("Nothing to recover");
      expect(value.stdout + value.stderr).not.toContain("ERROR:");
    } else {
      expect(value.code).toBe(1);
      expect(value.stdout + value.stderr).toMatch(
        new RegExp(`(?:^|\\n)ERROR: ${code}\\b`)
      );
      expect(value.stdout + value.stderr).not.toContain("E_LIFECYCLE_FAILED");
    }
    expect(
      await Bun.file(join(selected.root, "compiler-called")).exists()
    ).toBe(false);
    expect(await readdir(join(selected.root, ".hack"))).toEqual([
      "hack.env.default.yaml",
      "hack.project.json",
    ]);
  }
);
const unsupportedFiles = [
  { name: "configs-empty", files: { configs: {} } },
  { name: "secrets-empty", files: { secrets: {} } },
  {
    name: "files-inactive",
    files: { configs: { unused: { file: "must-not-read.txt" } } },
  },
] as const;
macTest.each(
  unsupportedFiles.flatMap((selection) =>
    ["malformed-metadata", "invalid-ciphertext"].map((managed) => ({
      ...selection,
      managed,
    }))
  )
)(
  "source CLI $name with $managed preserves early unsupported classification before environment acquisition",
  async ({ files, managed }) => {
    const selected = await fixture();
    await Bun.write(
      join(selected.root, ".hack/hack.project.json"),
      JSON.stringify({
        schema_version: 1,
        name: "file-refusal-control",
        worktree: { inherit_local: false, auto_branch: false },
        services: {
          web: {
            image: `sha256:${"a".repeat(64)}`,
            environment: { TOKEN: { env_ref: "TOKEN" } },
          },
        },
        ...files,
      })
    );
    // Neither metadata parsing nor value resolution may supersede the raw file fence.
    await Bun.write(
      join(selected.root, ".hack/hack.env.default.yaml"),
      managed === "malformed-metadata"
        ? `values: [${PRIVATE}`
        : JSON.stringify({
            version: 1,
            environment: "default",
            secretsprovider: "project_key",
            values: { global: { TOKEN: { secure: `v1:${PRIVATE}` } } },
          })
    );
    const value = await invoke({
      selected: { ...selected, compiler: realCompiler },
      args: ["up", "--env", "base"],
      backend: "native",
      logger: "console",
    });
    expect(value.code).toBe(1);
    // The one beta line (HACK-2026) comes first; the refusal is the only other line.
    expect(value.stdout + value.stderr).toStartWith(
      `INFO: ${nativeBetaNotice()}\nERROR: E_NATIVE_PROJECT_UNSUPPORTED:`
    );
    expect((value.stdout + value.stderr).trimEnd().split("\n")).toHaveLength(2);
    expect(value.stdout + value.stderr).not.toContain("E_STARTUP_INCOMPLETE");
    expect(value.stdout + value.stderr).toContain(
      "no native consumer was started"
    );
    expect(
      await readdir(join(selected.root, ".hack/.internal/native-authored-runs"))
    ).toEqual([".gitignore"]);
    // HACK-2909: the detached start reports the same code and sentence.
    const refusal = (value.stdout + value.stderr)
      .trimEnd()
      .split("\n")[1]
      ?.replace("ERROR: ", "");
    const detached = await invoke({
      selected: { ...selected, compiler: realCompiler },
      args: ["up", "-d", "--env", "base"],
      backend: "native",
      logger: "console",
    });
    expect(detached.code).toBe(1);
    expect(detached.stdout + detached.stderr).toContain(refusal ?? "missing");
    expect(detached.stdout + detached.stderr).not.toContain(
      "E_STARTUP_INCOMPLETE"
    );
    expect(detached.stdout + detached.stderr).not.toContain(
      "was not confirmed"
    );
  }
);
macTest.each([
  { option: "base", overlay: "base", metadata: null },
  { option: undefined, overlay: "inherit", metadata: "qa" },
  { option: " qa ", overlay: { named: "qa" }, metadata: "qa" },
])(
  "source CLI env $option binds the documented selection into the native source before values",
  async ({ option, overlay, metadata }) => {
    const selected = await fixture();
    await Bun.write(
      join(selected.root, ".hack/hack.project.json"),
      JSON.stringify({
        schema_version: 1,
        name: "overlay-control",
        environment: { default_overlay: "qa" },
        worktree: { inherit_local: false, auto_branch: false },
        services: { web: { image: `sha256:${"a".repeat(64)}` } },
      })
    );
    const ciphertext = "v1:synthetic-unread-overlay-secret";
    for (const name of ["default", "qa"]) {
      await Bun.write(
        join(selected.root, `.hack/hack.env.${name}.yaml`),
        JSON.stringify({
          version: 1,
          environment: name,
          secretsprovider: "project_key",
          values: {
            global:
              name === "default"
                ? { TOKEN: { secure: ciphertext } }
                : { QA_ONLY: { secure: ciphertext } },
          },
        })
      );
    }
    const captured = join(selected.root, "native-source-captured.json");
    await Bun.write(
      selected.native,
      `#!${process.execPath}
${nativeSetupScriptReply()}
const args=process.argv.slice(2);
if(args.length!==8||args[0]!=='--candidate-root'||args[2]!=='graph'||args[3]!=='native'||args[4]!=='plan'||args[5]!=='--source-file'||args[7]!=='--json') {
 await Bun.write(${JSON.stringify(join(selected.root, "runtime-called"))}, 'unexpected-effect'); process.exit(2);
}
await Bun.write(${JSON.stringify(captured)}, await Bun.file(args[6]).text(), {mode:0o600});
console.error(JSON.stringify({code:'native_graph_subset'}));process.exit(1);
`
    );
    const value = await invoke({
      selected: { ...selected, compiler: realCompiler },
      args: ["up", ...(option === undefined ? [] : ["--env", option])],
      backend: "native",
    });
    expect(value.code).toBe(1);
    expect(value.stdout + value.stderr).toContain(
      "E_NATIVE_PROJECT_UNSUPPORTED"
    );
    const text = await Bun.file(captured).text();
    expect(text).not.toContain(ciphertext);
    const envelope: unknown = JSON.parse(text);
    if (
      !(
        isRecord(envelope) &&
        isRecord(envelope.env_metadata) &&
        isRecord(envelope.env_metadata.workloads) &&
        isRecord(envelope.env_metadata.workloads.web)
      )
    ) {
      throw new Error("Fixture requires the captured symbolic source envelope");
    }
    expect(envelope.project).toBe(selected.root);
    expect(envelope.overlay).toEqual(overlay);
    expect(envelope.env_metadata.overlay).toBe(metadata);
    expect(envelope.env_metadata.workloads.web.TOKEN).toEqual({
      scope: "global",
      secret: true,
    });
    expect(Object.hasOwn(envelope.env_metadata.workloads.web, "QA_ONLY")).toBe(
      metadata !== null
    );
    expect(
      await readdir(join(selected.root, ".hack/.internal/native-authored-runs"))
    ).toEqual([".gitignore"]);
  }
);

macTest(
  "source CLI foreground native up reaches pure compilation and redacts refusal before runtime",
  async () => {
    const selected = await fixture();
    const value = await invoke({ selected, args: ["up"], backend: "native" });
    expect(value.code).toBe(1);
    expect(value.stdout + value.stderr).toContain(
      "no native consumer was started"
    );
    expect(value.stdout + value.stderr).toContain("E_STARTUP_INCOMPLETE");
    expect(value.stdout + value.stderr).not.toContain(
      "E_NATIVE_PROJECT_UNSUPPORTED"
    );
    expect(
      await Bun.file(join(selected.root, "compiler-called")).exists()
    ).toBe(true);
    const files = await readdir(
      join(selected.root, ".hack/.internal/native-authored-runs")
    );
    expect(files.filter((file) => file.endsWith(".json"))).toEqual([]);
    expect(files.filter((file) => file.endsWith(".lock"))).toEqual([]);
  }
);

macTest(
  "source CLI Ctrl-C during authored preflight reports a cancellation and exits 130",
  async () => {
    const selected = await fixture();
    await Bun.write(
      join(selected.root, ".hack/hack.project.json"),
      JSON.stringify({
        schema_version: 1,
        name: "cancel-control",
        worktree: { inherit_local: false, auto_branch: false },
        services: { web: { image: `sha256:${"a".repeat(64)}` } },
      })
    );
    // The native plan request hangs until the CLI's cancellation kills it, so
    // SIGINT lands in preflight, before any startup intent is reserved.
    const planning = join(selected.root, "native-plan-started");
    await Bun.write(
      selected.native,
      `#!${process.execPath}
${nativeSetupScriptReply()}
const args=process.argv.slice(2);
if(args[2]!=='graph'||args[3]!=='native'||args[4]!=='plan'){
 await Bun.write(${JSON.stringify(join(selected.root, "runtime-called"))}, 'unexpected-effect'); process.exit(2);
}
await Bun.write(${JSON.stringify(planning)}, 'planning');
await Bun.sleep(20_000);
process.exit(2);
`
    );
    const child = Bun.spawn(
      [
        process.execPath,
        resolve(import.meta.dir, "../index.ts"),
        "--path",
        selected.root,
        "up",
      ],
      {
        env: privateCliEnv({
          root: selected.root,
          env: {
            CI: "1",
            HACK_EXECUTION_MODE: "ci",
            HACK_HOME: join(selected.root, "home"),
            HACK_LOGGER: "console",
            HACK_CONFIG_COMPILER_BINARY: realCompiler,
            HACK_NATIVE_BINARY: selected.native,
            HACK_NATIVE_HOME: join(selected.root, "candidate"),
            HACK_RUNTIME_BACKEND: "native",
          },
        }),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    const timer = setTimeout(() => child.kill("SIGKILL"), 20_000);
    try {
      const deadline = performance.now() + 15_000;
      while (!(await Bun.file(planning).exists())) {
        if (performance.now() > deadline || child.exitCode !== null) {
          throw new Error("native plan was never requested");
        }
        await Bun.sleep(20);
      }
      child.kill("SIGINT");
      const [stdout, stderr, code] = await Promise.all([
        new Response(child.stdout).text(),
        new Response(child.stderr).text(),
        child.exited,
      ]);
      const output = stdout + stderr;
      expect({ code, output }).toMatchObject({ code: 130 });
      expect(output).toContain(
        "Native project start was canceled; nothing was started and no startup intent was reserved."
      );
      expect(output).not.toContain("E_STARTUP_INCOMPLETE");
      expect(output).not.toContain("Native authored startup failed");
      expect(output).not.toMatch(/^\s+at /m);
      expect(
        await Bun.file(join(selected.root, "runtime-called")).exists()
      ).toBe(false);
      const files = await readdir(
        join(selected.root, ".hack/.internal/native-authored-runs")
      );
      expect(files.filter((file) => file.endsWith(".json"))).toEqual([]);
    } finally {
      clearTimeout(timer);
      if (child.exitCode === null) {
        child.kill("SIGKILL");
        await child.exited;
      }
    }
  },
  30_000
);

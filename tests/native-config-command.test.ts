import { afterEach, beforeEach, expect, test } from "bun:test";
import { chmod, mkdir, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { waitForFileContent } from "./helpers/wait-for-file-content.ts";

let directory = "";
const root = resolve(import.meta.dir, "..");
/**
 * Every case spawns the source CLI, which compiles index.ts before it answers.
 * That cold start alone can exceed bun's 5000 ms default on the slower hosted
 * macOS Intel runner, so each case carries an explicit budget.
 */
const CLI_TIMEOUT_MS = 30_000;
beforeEach(async () => {
  directory = await mkdtemp(join(tmpdir(), "hack-native-config-command-"));
});
afterEach(async () => {
  await rm(directory, { recursive: true, force: true });
});

async function startCli(opts: {
  compilerBody: string;
  operation?: "validate" | "plan";
  json?: boolean;
  project?: boolean;
  args?: readonly string[];
}) {
  const compiler = join(directory, "compiler");
  const file = join(directory, "input.json");
  await Bun.write(file, '{"schema_version":1,"name":"example"}');
  if (opts.project) {
    await mkdir(join(directory, ".hack"));
    await Bun.write(
      join(directory, ".hack/hack.project.json"),
      '{"schema_version":1,"name":"example"}'
    );
  }
  await Bun.write(
    compiler,
    `#!${process.execPath}\nif (process.argv[2] === '--protocol') { console.log('{"transport_version":1,"authored_version":1,"plan_version":1,"resolve_version":1,"local_version":1,"env_plan_version":1}'); } else { ${opts.compilerBody} }`
  );
  await chmod(compiler, 0o755);
  return Bun.spawn(
    [
      process.execPath,
      join(root, "index.ts"),
      "config",
      opts.operation ?? "validate",
      ...(opts.project || opts.operation === "plan" ? [] : ["--file", file]),
      ...(opts.args ?? []),
      ...(opts.json ? ["--json"] : []),
    ],
    {
      cwd: directory,
      env: {
        PATH: "/usr/bin:/bin",
        HOME: directory,
        HACK_LOGGER: "console",
        HACK_CONFIG_COMPILER_BINARY: compiler,
      },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
}

test(
  "project diagnostics preserve the document role and escaped pointer",
  async () => {
    const child = await startCli({
      project: true,
      compilerBody: `console.log(JSON.stringify({transport_version:1,ok:false,diagnostics:[{code:"duplicate_key",pointer:"/name\\u001b[2J",message:"Duplicate JSON object keys are not allowed.",line:2,column:3}]})); process.exitCode=1;`,
    });
    const [stdout, stderr, exit] = await Promise.all([
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
      child.exited,
    ]);
    expect(exit).toBe(1);
    expect(stdout).toBe("");
    expect(stderr).toContain('project duplicate_key "/name\\u001b[2J" (2:3)');
    expect(stderr).not.toContain("\u001b[2J");
  },
  CLI_TIMEOUT_MS
);

test.each([
  ["--env", "base"],
  ["--path", "."],
])(
  "explicit-file mode refuses project-selection flags %s",
  async (flag, value) => {
    const child = await startCli({
      compilerBody: "throw new Error('compiler must not run');",
      args: [flag, value],
    });
    const [stderr, exit] = await Promise.all([
      new Response(child.stderr).text(),
      child.exited,
    ]);
    expect(exit).not.toBe(0);
    expect(stderr).toContain("cannot be combined with --path or --env");
  },
  CLI_TIMEOUT_MS
);

test(
  "human diagnostics escape authored control characters",
  async () => {
    const response = {
      transport_version: 1,
      ok: false,
      diagnostics: [
        {
          code: "invalid_name",
          pointer: "/services/\u001b[2J\nforged",
          message: "Invalid name.",
          line: 1,
          column: 1,
        },
      ],
    };
    const child = await startCli({
      compilerBody: `console.log(${JSON.stringify(JSON.stringify(response))}); process.exitCode = 1;`,
    });
    const [stderr, exit] = await Promise.all([
      new Response(child.stderr).text(),
      child.exited,
    ]);
    expect(exit).toBe(1);
    expect(stderr).toContain('"/services/\\u001b[2J\\nforged"');
    expect(stderr).not.toContain("\u001b[2J");
    expect(stderr).not.toContain("\nforged");
  },
  CLI_TIMEOUT_MS
);

const PLAN_SUCCESS = {
  transport_version: 1,
  ok: true,
  plan: {
    plan_version: 1,
    worktree: { auto_branch: true, inherit_local: true },
    services: {},
    jobs: {},
  },
  semantic_hash: "a".repeat(64),
  declared_workloads: {},
  local_resolution: {
    overlay: null,
    origin: "project",
    auto_branch: true,
    inherit_local: true,
    resolution_hash: "b".repeat(64),
  },
};

test(
  "plan human report identifies incomplete bindings and escapes diagnostic pointers",
  async () => {
    const response = {
      ...PLAN_SUCCESS,
      environment_plan: {
        plan_version: 1,
        overlay: null,
        overlay_exists: false,
        complete: false,
        workloads: {},
        warnings: [],
        diagnostics: [
          {
            document: "project",
            code: "missing_env_reference",
            pointer: "/services/\u001b[2J\nforged",
            message: "Required managed env reference is absent.",
            line: 2,
            column: 3,
          },
        ],
      },
    };
    const child = await startCli({
      operation: "plan",
      project: true,
      compilerBody: `const planning=process.argv[2]==='plan'; console.log(JSON.stringify(planning ? ${JSON.stringify(response)} : ${JSON.stringify(PLAN_SUCCESS)})); process.exitCode=planning ? 1 : 0;`,
    });
    const [stdout, stderr, exit] = await Promise.all([
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
      child.exited,
    ]);
    expect(exit).toBe(1);
    expect(stdout).toContain("bindings are incomplete");
    expect(stdout).toContain("does not establish runtime admission");
    expect(stderr).toContain(
      'project missing_env_reference "/services/\\u001b[2J\\nforged" (2:3)'
    );
    expect(stderr).not.toContain("\u001b[2J");
    expect(stderr).not.toContain("\nforged");
  },
  CLI_TIMEOUT_MS
);

const COMPILER_START_MS = 20_000;
const REAP_MS = 5000;

async function expectCompilerReaped(opts: {
  operation: "validate" | "plan";
  signal: "SIGINT" | "SIGTERM";
}) {
  const pidPath = join(directory, "pid");
  // Poll for CLI exit even before the compiler writes its newline-terminated PID.
  await Bun.write(pidPath, "");
  const block = `await Bun.write(${JSON.stringify(pidPath)}, process.pid + "\\n"); await Bun.sleep(10000);`;
  const child = await startCli({
    operation: opts.operation,
    project: opts.operation === "plan",
    json: true,
    compilerBody:
      opts.operation === "plan"
        ? `if(process.argv[2]==='plan') { ${block} } else { console.log(${JSON.stringify(JSON.stringify(PLAN_SUCCESS))}); }`
        : block,
  });
  const result = Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    const compilerPid = await waitForFileContent({
      path: pidPath,
      what: `${opts.operation} compiler PID`,
      budgetMs: COMPILER_START_MS,
      complete: (text) => {
        if (child.exitCode !== null || child.signalCode !== null) {
          throw new Error("CLI exited before compiler readiness");
        }
        const pid = Number(text);
        return text.endsWith("\n") && Number.isSafeInteger(pid) && pid > 1
          ? pid
          : undefined;
      },
    }).catch(async (cause: unknown) => {
      const status = child.signalCode ?? child.exitCode ?? "still running";
      if (status === "still running") {
        child.kill("SIGKILL");
      }
      const [stdout, stderr] = await result;
      throw new Error(
        `Compiler startup failed (CLI status: ${status}, stderr: ${stderr}, stdout: ${stdout})`,
        { cause }
      );
    });
    child.kill(opts.signal);
    const timeout = Promise.withResolvers<never>();
    timer = setTimeout(() => {
      timeout.reject(
        new Error(`CLI did not exit within ${REAP_MS} ms of ${opts.signal}`)
      );
    }, REAP_MS);
    const [stdout, , exit] = await Promise.race([result, timeout.promise]);
    expect(exit).toBe(1);
    expect(JSON.parse(stdout).error.code).toBe("E_COMPILER_CANCELLED");
    expect(() => process.kill(compilerPid, 0)).toThrow();
  } finally {
    clearTimeout(timer);
    if (child.exitCode === null && child.signalCode === null) {
      child.kill("SIGKILL");
    }
    await child.exited;
  }
}

test.each(["SIGINT", "SIGTERM"] as const)(
  "CLI %s reaps its owned compiler",
  (signal) => expectCompilerReaped({ operation: "validate", signal }),
  CLI_TIMEOUT_MS
);

test.each(["SIGINT", "SIGTERM"] as const)(
  "plan CLI %s reaps its owned planning child",
  (signal) => expectCompilerReaped({ operation: "plan", signal }),
  CLI_TIMEOUT_MS
);

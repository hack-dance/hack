import { afterAll, beforeAll, expect, test } from "bun:test";
import {
  mkdir,
  mkdtemp,
  readdir,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * HACK-2621. The authored command reference keeps two stable refusal codes
 * apart (docs/reference/native-authored-commands.md, "Support matrix"):
 *
 * - `E_USAGE`: a command form no native project accepts, refused by the
 *   shared option checks before the CLI knows the project is authored, with
 *   the same code image and Compose-file projects get;
 * - `E_NATIVE_PROJECT_UNSUPPORTED`: a well-formed command authored dispatch
 *   does not support yet.
 *
 * HACK-2950: off macOS authored dispatch refuses every native-engine form as
 * unsupported, so a host run alone cannot tell a form macOS refuses from one
 * it supports (#1422 listed `restart --json` here). Every row therefore also
 * runs in a child whose `process.platform` reads `darwin` (the shared
 * tests/helpers/darwin-platform-preload.ts, passed with `--preload` to that
 * child only), which ties the argv itself to its macOS outcome.
 *
 * Each row runs the source CLI with `--json` against an authored project whose
 * runtime is `/bin/false`, so no form may reach the runtime. The reference
 * used to document the `E_USAGE` rows as `E_NATIVE_PROJECT_UNSUPPORTED`.
 */

let root = "";
let project = "";

/** The child's private environment, built at each spawn from the fixture root. */
function cliEnv(): Record<string, string> {
  return privateCliEnv({
    root,
    env: {
      HACK_RUNTIME_BACKEND: "native",
      HACK_NATIVE_BINARY: "/bin/false",
      HACK_NATIVE_HOME: join(root, "native-home"),
      HACK_CONFIG_COMPILER_BINARY: "/must-not-compile",
      HACK_NO_INTERACTIVE: "1",
      HACK_LOGGER: "console",
      XDG_CONFIG_HOME: join(root, "xdg-config"),
      XDG_STATE_HOME: join(root, "xdg-state"),
      XDG_CACHE_HOME: join(root, "xdg-cache"),
      XDG_DATA_HOME: join(root, "xdg-data"),
    },
  });
}

beforeAll(async () => {
  root = await realpath(
    await mkdtemp(join(tmpdir(), "native-authored-refusal-codes-"))
  );
  project = join(root, "project");
  await mkdir(join(project, ".hack"), { recursive: true });
  // HACK-3034: no native home folder, as on a machine that selected the native
  // engine but never ran `hack native setup`. The supported `down` rows find
  // nothing retained without creating it.
  await writeFile(
    join(project, ".hack", "hack.project.json"),
    JSON.stringify({ name: "refusal-codes" })
  );
});

afterAll(async () => {
  await rm(root, { recursive: true, force: true });
});

// The shared parser's own option errors print no code in text mode; in JSON
// mode they are `E_USAGE` (the `--json` rows below pin that).
const PARSER_USAGE =
  /^ERROR: (Option\(s\) not valid for|Unexpected arguments)/m;

const DARWIN_PRELOAD = resolve(
  import.meta.dir,
  "helpers/darwin-platform-preload.ts"
);

/** The platforms each row runs on: this host, and macOS's dispatch branches. */
const PLATFORMS = ["host", "darwin"] as const;
type Platform = (typeof PLATFORMS)[number];

/**
 * Runs the source CLI in the authored project. With `darwin`, the child
 * preloads the platform override before the CLI.
 */
async function runCli(
  args: readonly string[],
  platform: Platform = "host"
): Promise<{
  readonly stdout: string;
  readonly stderr: string;
  readonly exitCode: number;
}> {
  const child = Bun.spawn(
    [
      process.execPath,
      ...(platform === "darwin" ? ["--preload", DARWIN_PRELOAD] : []),
      resolve(import.meta.dir, "../index.ts"),
      ...args,
    ],
    {
      cwd: project,
      env: cliEnv(),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const timer = setTimeout(() => child.kill("SIGKILL"), 30_000);
  try {
    const [stdout, stderr, exitCode] = await Promise.all([
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
      child.exited,
    ]);
    return { stdout, stderr, exitCode };
  } finally {
    clearTimeout(timer);
  }
}

/** The refusal code: the JSON error's code, or in text mode the printed one. */
async function refusalCode(
  args: readonly string[],
  platform: Platform = "host"
): Promise<unknown> {
  const { stdout, stderr, exitCode } = await runCli(args, platform);
  expect(exitCode).not.toBe(0);
  for (const stream of [stdout, stderr]) {
    const text = stream.trim();
    if (text.startsWith("{")) {
      const reply: unknown = JSON.parse(text);
      return (reply as { error?: { code?: unknown } }).error?.code;
    }
  }
  const plain = Bun.stripANSI(stderr);
  const printed = /^ERROR: (E_[A-Z_]+):/m.exec(plain)?.[1];
  if (printed) {
    return printed;
  }
  return PARSER_USAGE.test(plain) ? "E_USAGE" : `unrecognized: ${plain}`;
}

// One row per refused form in the reference's two refusal columns.
const usage: readonly (readonly string[])[] = [
  // up
  ["up", "--recover"],
  ["up", "--workdir", "/srv"],
  ["up", "--follow"],
  ["up", "--target", "local"],
  ["up", "--progress"],
  // down
  ["down", "--detach"],
  ["down", "web"],
  ["down", "--workdir", "/srv"],
  ["down", "--timeout", "5"],
  // down --recover
  ["down", "--recover", "--detach"],
  ["down", "--recover", "web"],
  ["down", "--recover", "--timeout", "5"],
  // ps
  ["ps", "--env", "staging"],
  ["ps", "web"],
  ["ps", "--recover"],
  ["ps", "--detach"],
  ["ps", "--workdir", "/srv"],
  // logs
  ["logs", "web", "worker"],
  ["logs", "web", "--tail", "many"],
  ["logs", "web", "--pretty"],
  ["logs", "web", "--until", "1m"],
  ["logs", "web", "--profile", "jobs"],
  ["logs", "web", "--env", "staging"],
  ["logs", "web", "--recover"],
  ["logs", "web", "--detach"],
  // exec and run
  ["exec", "web", "--detach", "--", "true"],
  ["exec", "web", "--recover", "--", "true"],
  ["exec", "web", "--follow", "--", "true"],
  ["run", "web", "--detach", "--", "true"],
  ["run", "web", "--recover", "--", "true"],
  // restart
  ["restart", "--detach"],
  ["restart", "--target", "nowhere"],
  ["restart", "--recover"],
];

const unsupported: readonly (readonly string[])[] = [
  // `up SERVICE` passes native setup inspection first, which `/bin/false`
  // cannot answer; tests/native-up-already-running-authored-cli.test.ts pins it.
  ["down", "--profile", "jobs"],
  ["down", "--env", "staging"],
  ["down", "--remove-data"],
  ["down", "--prune-caches"],
  ["down", "--yes"],
  ["down", "--target", "local"],
  ["down", "--recover", "--profile", "jobs"],
  ["down", "--recover", "--env", "staging"],
  ["ps", "--profile", "jobs"],
  ["logs"],
  ["logs", "web", "--tail", "5000"],
  ["exec", "web", "--profile", "jobs", "--", "true"],
  ["exec", "web", "--env", "staging", "--", "true"],
  ["exec", "web", "--workdir", "relative", "--", "true"],
  ["run", "web", "--env", "staging", "--", "true"],
  ["restart", "web"],
  ["restart", "--target", "local"],
];

// Forms whose own `--json` is the refused option.
const jsonForms = {
  usage: [["exec", "web", "--json", "--", "true"]],
} as const;

/** `--json`, except for exec and run, where `--json` is itself a refused option. */
function withJson(args: readonly string[]): string[] {
  return args[0] === "exec" || args[0] === "run"
    ? [...args]
    : [...args, "--json"];
}

/** Every row, named, on each platform. */
function cases(rows: readonly (readonly string[])[]) {
  return rows.flatMap((args) =>
    PLATFORMS.map((platform) => [args.join(" "), platform, args] as const)
  );
}

test.each(cases(usage))(
  "authored %s refuses with E_USAGE on %s, as on every native project",
  async (_name, platform, args) => {
    expect(await refusalCode(withJson(args), platform)).toBe("E_USAGE");
  },
  45_000
);

test.each(cases(unsupported))(
  "authored %s refuses with E_NATIVE_PROJECT_UNSUPPORTED on %s",
  async (_name, platform, args) => {
    expect(await refusalCode(withJson(args), platform)).toBe(
      "E_NATIVE_PROJECT_UNSUPPORTED"
    );
  },
  45_000
);

test.each(cases(jsonForms.usage))(
  "authored %s refuses with E_USAGE on %s: --json requires --detach",
  async (_name, platform, args) => {
    expect(await refusalCode(args, platform)).toBe("E_USAGE");
  },
  45_000
);

// HACK-3003: `down --json` and `down --recover --json` are supported forms.
// This project was never started, so on macOS's dispatch branches each exits 0
// and prints one result with nothing stopped, in the shape the Compose engine
// prints for a stop; nothing reaches the `/bin/false` runtime and nothing is
// written to the project. Off macOS the platform gate refuses the form, and
// its sentence names the reason instead of listing the supported commands.
test.each(
  cases([
    ["down", "--json"],
    ["down", "--recover", "--json"],
  ])
)(
  "authored %s is supported: on %s a never-started project reports nothing retained",
  async (_name, platform, args) => {
    const darwin = platform === "darwin" || process.platform === "darwin";
    const { stdout, exitCode } = await runCli(args, platform);
    const reply = JSON.parse(stdout) as {
      readonly ok: boolean;
      readonly data?: Record<string, unknown>;
      readonly error?: { readonly code: string; readonly message: string };
    };
    if (!darwin) {
      expect(exitCode).toBe(1);
      expect(reply.error?.code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
      expect(reply.error?.message).toBe(
        `hack ${args.slice(0, -1).join(" ")}: a native-format project runs on the native engine on macOS only. This request ran no input or runtime operation.`
      );
      return;
    }
    expect(exitCode).toBe(0);
    expect(reply.ok).toBe(true);
    expect(typeof reply.data?.durationMs).toBe("number");
    const data: Record<string, unknown> = { ...reply.data, durationMs: 0 };
    expect(data).toEqual({
      action: "down",
      project: "refusal-codes",
      branch: null,
      composeProject: "refusal-codes",
      services: { started: [], completed: [], stopped: [], failed: [] },
      outcome: "nothing_retained",
      durationMs: 0,
    });
    expect(await readdir(join(project, ".hack"))).toEqual([
      "hack.project.json",
    ]);
    expect(await readdir(root)).not.toContain("native-home");
  },
  45_000
);

// HACK-3034: the plain `hack down` and `hack down --recover` of a never-started
// project on a machine without a native home print the nothing-retained line
// and exit 0, as with an existing empty home (HACK-2997), instead of the
// unconfirmed-stop refusal. Neither creates the home or writes to the project.
test.each([
  "down",
  "down --recover",
])("authored %s with no native home reports nothing retained on darwin", async (form) => {
  const { stdout, stderr, exitCode } = await runCli(form.split(" "), "darwin");
  const output = Bun.stripANSI(stdout + stderr);
  expect(output).not.toContain("E_LIFECYCLE_FAILED");
  expect(output).toContain(
    "Nothing to recover: no native project state is retained for this selection; nothing was changed."
  );
  expect(exitCode).toBe(0);
  expect(await readdir(join(project, ".hack"))).toEqual(["hack.project.json"]);
  expect(await readdir(root)).not.toContain("native-home");
}, 45_000);

// HACK-3003: a refused form names the flag that is not supported.
test.each([
  {
    args: ["down", "--env", "staging", "--json"],
    names: "hack down: --env is not supported",
  },
  {
    args: ["down", "--recover", "--profile", "jobs", "--json"],
    names: "hack down --recover: --profile is not supported",
  },
  {
    args: ["ps", "--profile", "jobs", "--json"],
    names: "hack ps: --profile is not supported",
  },
  {
    args: ["logs", "--json"],
    names: "hack logs: it needs one service, as in hack logs <service>",
  },
])("authored $args names what is refused on macOS's dispatch branches", async ({
  args,
  names,
}) => {
  const { stdout, exitCode } = await runCli(args, "darwin");
  expect(exitCode).toBe(1);
  const message = String(JSON.parse(stdout).error.message);
  expect(message).toStartWith(names);
  expect(message).toEndWith("This request ran no input or runtime operation.");
  expect(message).not.toContain("Native authored execution requires");
}, 45_000);

// HACK-2927: `restart --json` is a supported form. On macOS it passes the
// unsupported-form checks and dispatches to the detached restart, which this
// fixture (no saved generation, `/bin/false` runtime) ends as an incomplete
// startup. Off macOS the platform gate refuses every native-engine form, this
// one included, as unsupported (HACK-2950: #1422 listed it in the table above).
// The darwin child fakes only the platform check, so on this host it pins that
// the argv passes macOS's form checks and reaches the detached restart.
test.each(
  PLATFORMS
)("authored restart --json is supported: on %s it gives macOS's detached-restart outcome", async (platform) => {
  const darwin = platform === "darwin" || process.platform === "darwin";
  expect(await refusalCode(["restart", "--json"], platform)).toBe(
    darwin ? "E_STARTUP_INCOMPLETE" : "E_NATIVE_PROJECT_UNSUPPORTED"
  );
}, 45_000);

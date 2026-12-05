import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  type AuthoredForm,
  supportedOnMacos,
  unsupportedEverywhere,
} from "./helpers/native-authored-platform.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * HACK-2621. The authored command reference keeps two stable refusal codes
 * apart (docs/reference/native-authored-commands.md, "Support matrix"):
 *
 * - `E_USAGE`: a command form no native project accepts, refused by the
 *   shared option checks before the CLI knows the project is authored, with
 *   the same code image and Compose-file projects get;
 * - `E_NATIVE_PROJECT_UNSUPPORTED`: a well-formed command authored dispatch
 *   does not support yet. Off macOS that is every native-engine form, so each
 *   such row also names its options and is checked against macOS's form
 *   checks (tests/helpers/native-authored-platform.ts, HACK-2950).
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

/** The refusal code: the JSON error's code, or in text mode the printed one. */
async function refusalCode(args: readonly string[]): Promise<unknown> {
  const child = Bun.spawn(
    [process.execPath, resolve(import.meta.dir, "../index.ts"), ...args],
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
  } finally {
    clearTimeout(timer);
  }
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

/**
 * HACK-2950: each unsupported row names the options its argv reaches authored
 * dispatch with, as run here (with `--json` where `withJson` adds it).
 * `unsupportedEverywhere` checks that macOS's form checks refuse it too: off
 * macOS every authored native-engine form refuses as unsupported, so this
 * table alone would pass on Linux for a form macOS supports. Such a form gets
 * its own case below through `supportedOnMacos`.
 */
type UnsupportedRow = {
  readonly args: readonly string[];
  readonly form: AuthoredForm;
};
const OPTION_ONLY = { unsupportedOptions: true } as const;
const LOGS_JSON = { operation: "logs", json: true, logFormat: "json" } as const;
const unsupported: readonly UnsupportedRow[] = [
  // `up SERVICE` passes native setup inspection first, which `/bin/false`
  // cannot answer; tests/native-up-already-running-authored-cli.test.ts pins it.
  {
    args: ["down", "--profile", "jobs"],
    form: { operation: "down", profiles: ["jobs"], json: true },
  },
  {
    args: ["down", "--env", "staging"],
    form: { operation: "down", overlay: "staging", json: true },
  },
  {
    args: ["down", "--remove-data"],
    form: { operation: "down", ...OPTION_ONLY, json: true },
  },
  {
    args: ["down", "--prune-caches"],
    form: { operation: "down", ...OPTION_ONLY, json: true },
  },
  {
    args: ["down", "--yes"],
    form: { operation: "down", ...OPTION_ONLY, json: true },
  },
  {
    args: ["down", "--target", "local"],
    form: { operation: "down", ...OPTION_ONLY, json: true },
  },
  {
    args: ["down", "--recover", "--profile", "jobs"],
    form: { operation: "down", recover: true, profiles: ["jobs"], json: true },
  },
  {
    args: ["down", "--recover", "--env", "staging"],
    form: { operation: "down", recover: true, overlay: "staging", json: true },
  },
  {
    args: ["ps", "--profile", "jobs"],
    form: { operation: "ps", profiles: ["jobs"], json: true },
  },
  { args: ["logs"], form: LOGS_JSON },
  {
    args: ["logs", "web", "--tail", "5000"],
    form: { ...LOGS_JSON, service: "web", tail: 5000 },
  },
  {
    args: ["exec", "web", "--profile", "jobs", "--", "true"],
    form: {
      operation: "exec",
      service: "web",
      command: ["true"],
      profiles: ["jobs"],
    },
  },
  {
    args: ["exec", "web", "--env", "staging", "--", "true"],
    form: {
      operation: "exec",
      service: "web",
      command: ["true"],
      overlay: "staging",
    },
  },
  {
    args: ["exec", "web", "--workdir", "relative", "--", "true"],
    form: {
      operation: "exec",
      service: "web",
      command: ["true"],
      workdir: "relative",
    },
  },
  {
    args: ["run", "web", "--env", "staging", "--", "true"],
    form: {
      operation: "run",
      service: "web",
      command: ["true"],
      overlay: "staging",
    },
  },
  {
    args: ["restart", "web"],
    form: { operation: "restart", services: ["web"], json: true },
  },
  {
    args: ["restart", "--target", "local"],
    form: { operation: "restart", ...OPTION_ONLY, json: true },
  },
];

// Forms whose own `--json` is the refused option.
const jsonForms = {
  usage: [["exec", "web", "--json", "--", "true"]],
  unsupported: [
    { args: ["down", "--json"], form: { operation: "down", json: true } },
    {
      args: ["down", "--recover", "--json"],
      form: { operation: "down", recover: true, json: true },
    },
  ] satisfies readonly UnsupportedRow[],
} as const;

/** `--json`, except for exec and run, where `--json` is itself a refused option. */
function withJson(args: readonly string[]): string[] {
  return args[0] === "exec" || args[0] === "run"
    ? [...args]
    : [...args, "--json"];
}

test.each(usage.map((args) => [args.join(" "), args] as const))(
  "authored %s refuses with E_USAGE, as on every native project",
  async (_name, args) => {
    expect(await refusalCode(withJson(args))).toBe("E_USAGE");
  },
  45_000
);

test.each(unsupported.map((row) => [row.args.join(" "), row] as const))(
  "authored %s refuses with E_NATIVE_PROJECT_UNSUPPORTED on every platform",
  async (_name, { args, form }) => {
    expect(await refusalCode(withJson(args))).toBe(unsupportedEverywhere(form));
  },
  45_000
);

test.each(jsonForms.usage.map((args) => [args.join(" "), args] as const))(
  "authored %s refuses with E_USAGE: --json requires --detach",
  async (_name, args) => {
    expect(await refusalCode(args)).toBe("E_USAGE");
  },
  45_000
);

test.each(
  jsonForms.unsupported.map((row) => [row.args.join(" "), row] as const)
)(
  "authored %s refuses with E_NATIVE_PROJECT_UNSUPPORTED on every platform",
  async (_name, { args, form }) => {
    expect(await refusalCode(args)).toBe(unsupportedEverywhere(form));
  },
  45_000
);

// HACK-2927: `restart --json` is a supported form. On macOS it passes the
// unsupported-form checks and dispatches to the detached restart, which this
// fixture (no saved generation, `/bin/false` runtime) ends as an incomplete
// startup. Off macOS the platform gate refuses every native-engine form, this
// one included, as unsupported (HACK-2950: #1422 listed it in the table above).
test("authored restart --json is supported: it dispatches to the detached restart on macOS", async () => {
  expect(await refusalCode(["restart", "--json"])).toBe(
    supportedOnMacos(
      { operation: "restart", json: true },
      { darwin: "E_STARTUP_INCOMPLETE" }
    )
  );
}, 45_000);

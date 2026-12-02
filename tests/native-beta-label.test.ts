import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  NATIVE_BETA_DOCS_URL,
  nativeBetaNotice,
  nativePlatformRefusal,
} from "../src/backends/native-beta.ts";
import { resolveNativeRuntimeSelection } from "../src/backends/native-runtime-client.ts";
import { noteNativeBackendBeta } from "../src/commands/native-beta-notice.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const repoRoot = join(import.meta.dir, "..");
const LABEL = "Native engine (preview)";
let root = "";
let project = "";
let outside = "";

beforeAll(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-native-beta-")));
  project = join(root, "project");
  outside = join(root, "outside");
  await mkdir(join(project, ".hack"), { recursive: true });
  await mkdir(outside, { recursive: true });
  await mkdir(join(root, "native-home"), { mode: 0o700 });
  await Bun.write(
    join(project, ".hack", "hack.config.json"),
    '{"name":"beta-fixture"}\n'
  );
  await Bun.write(
    join(project, ".hack", "docker-compose.yml"),
    "services:\n  web:\n    image: example/web:1\n"
  );
});

afterAll(async () => {
  await rm(root, { recursive: true, force: true });
});

async function hack(opts: {
  readonly args: readonly string[];
  readonly cwd: string;
  readonly env: Record<string, string>;
}) {
  const child = Bun.spawn(
    [process.execPath, join(repoRoot, "index.ts"), ...opts.args],
    {
      cwd: opts.cwd,
      env: privateCliEnv({
        root,
        env: { HACK_LOGGER: "console", NO_COLOR: "1", ...opts.env },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const timer = setTimeout(() => child.kill("SIGKILL"), 60_000);
  try {
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    return { code, stdout, stderr };
  } finally {
    clearTimeout(timer);
  }
}

function count(text: string, needle: string): number {
  return text.split(needle).length - 1;
}

test("native selection without a bundled runtime names the supported install", () => {
  expect(() =>
    resolveNativeRuntimeSelection({ HACK_RUNTIME_BACKEND: "native" })
  ).toThrow("Apple Silicon macOS");
  expect(() =>
    resolveNativeRuntimeSelection({
      HACK_RUNTIME_BACKEND: "native",
      HACK_NATIVE_BINARY: "hack-native",
      HACK_NATIVE_HOME: "/tmp/native-home",
    })
  ).toThrow("standard Apple Silicon macOS Hack install");
  expect(resolveNativeRuntimeSelection({})).toBeNull();
});

test("the preview links to the standard install guide", () => {
  expect(NATIVE_BETA_DOCS_URL).toEndWith(
    "/docs/versions/v5/install.md#turn-on-the-native-engine-preview"
  );
});

test("the beta notice is one line and stays out of --json output", () => {
  expect(nativeBetaNotice()).toStartWith(`${LABEL}: `);
  expect(nativeBetaNotice()).not.toContain("\n");
  expect(nativeBetaNotice()).toContain("Apple Silicon macOS");
  expect(nativeBetaNotice()).toContain(NATIVE_BETA_DOCS_URL);
  // An injected sink, not a spy on the shared logger: with every test file
  // in one process, the logger this file imports is not always the object
  // the command module calls, and the spy then sees nothing.
  const lines: { readonly message: string }[] = [];
  const info = (line: { readonly message: string }) => {
    lines.push(line);
  };
  noteNativeBackendBeta({ json: true, info });
  expect(lines).toEqual([]);
  noteNativeBackendBeta({ json: false, info });
  expect(lines).toEqual([{ message: nativeBetaNotice() }]);
});

for (const command of ["up", "status", "doctor"] as const) {
  test(`stable hack ${command} without a native runtime refuses with the install guidance`, async () => {
    const result = await hack({
      args: [command],
      cwd: project,
      env: { HACK_RUNTIME_BACKEND: "native" },
    });
    expect(result.code).toBe(1);
    expect(result.stderr).toContain("Apple Silicon macOS");
    expect(result.stderr).not.toContain("hack-next");
    // A closed refusal: no stack frames.
    expect(result.stderr).not.toContain("    at ");
  }, 90_000);
}

for (const [command, cwd] of [
  ["up", "outside"],
  ["status", "project"],
  ["doctor", "project"],
] as const) {
  test(`hack ${command} under native selection prints one native preview line`, async () => {
    const result = await hack({
      args: [command],
      cwd: cwd === "project" ? project : outside,
      env: {
        HACK_RUNTIME_BACKEND: "native",
        // Selected, but nothing is installed there: no VM or engine can start.
        HACK_NATIVE_BINARY: join(root, "candidate", "hack-native"),
        HACK_NATIVE_HOME: join(root, "native-home"),
      },
    });
    expect(count(result.stderr + result.stdout, LABEL)).toBe(1);
    expect(result.stderr).toContain(`INFO: ${nativeBetaNotice()}\n`);
  }, 90_000);
}

test("hack status --json under native selection keeps stdout a single JSON document", async () => {
  const result = await hack({
    args: ["status", "--json"],
    cwd: project,
    env: {
      HACK_RUNTIME_BACKEND: "native",
      HACK_NATIVE_BINARY: join(root, "candidate", "hack-native"),
      HACK_NATIVE_HOME: join(root, "native-home"),
    },
  });
  expect(result.stdout + result.stderr).not.toContain(LABEL);
  expect(() => JSON.parse(result.stdout)).not.toThrow();
}, 90_000);

test("without native selection nothing mentions the native backend", async () => {
  const result = await hack({
    args: ["status"],
    cwd: project,
    env: {},
  });
  expect(result.stdout + result.stderr).not.toContain(LABEL);
}, 90_000);

describe("nativePlatformRefusal (HACK-2329)", () => {
  test("is null on Apple Silicon macOS and with an explicit HACK_NATIVE_BINARY", () => {
    expect(
      nativePlatformRefusal({ platform: "darwin", arch: "arm64", env: {} })
    ).toBeNull();
    expect(
      nativePlatformRefusal({
        platform: "linux",
        arch: "x64",
        env: { HACK_NATIVE_BINARY: "/opt/hack-native" },
      })
    ).toBeNull();
  });

  test("names the supported platform and this host first", () => {
    expect(
      nativePlatformRefusal({ platform: "linux", arch: "x64", env: {} })
    ).toBe(
      "Native (preview) supports Apple Silicon macOS only. This host is linux x64. Run with HACK_RUNTIME_BACKEND=compose."
    );
    expect(
      nativePlatformRefusal({
        platform: "darwin",
        arch: "x64",
        env: { HACK_RUNTIME_BACKEND: "native" },
      })
    ).toBe(
      "Native (preview) supports Apple Silicon macOS only. This host is macOS x64. Run with HACK_RUNTIME_BACKEND=compose."
    );
  });
});

test.skipIf(process.platform === "darwin" && process.arch === "arm64")(
  "native setup --json refuses with E_UNSUPPORTED_PLATFORM before anything else",
  async () => {
    const { code: exit, stdout } = await hack({
      args: ["native", "setup", "--json"],
      cwd: outside,
      env: {},
    });
    expect(exit).not.toBe(0);
    const payload = JSON.parse(stdout) as {
      ok: boolean;
      error: { code: string; message: string };
    };
    expect(payload.ok).toBe(false);
    expect(payload.error.code).toBe("E_UNSUPPORTED_PLATFORM");
    expect(
      payload.error.message.startsWith(
        "Native (preview) supports Apple Silicon macOS only"
      )
    ).toBe(true);
  },
  60_000
);

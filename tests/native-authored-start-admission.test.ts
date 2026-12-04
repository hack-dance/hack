import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  NATIVE_START_SUBSET_CODE,
  nativeStartPreview,
  nativeStartRefusedSettings,
} from "../src/lib/native-authored-start-admission.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

/**
 * HACK-2908: with the native engine selected, `config validate` says that a
 * valid native-format configuration will not start there, before `hack up`
 * refuses it. CLI cases run the real compiler on a discovered project with a
 * temporary HOME; nothing reaches a runtime or the real home directory.
 */
const root = resolve(import.meta.dir, "..");
const CLI_TIMEOUT_MS = 30_000;
const compiler = requireTestConfigCompiler();
const IMAGE = `sha256:${"d".repeat(64)}`;
const ROUTES = {
  http: { web: { service: "web", port: 80, hostname: "project" } },
};
let directory = "";

beforeEach(async () => {
  // The routing policy read refuses a global config path with a symlinked
  // ancestor, and macOS reaches its temp directory through one.
  directory = await realpath(
    await mkdtemp(join(tmpdir(), "hack-native-validate-start-"))
  );
});
afterEach(async () => {
  await rm(directory, { recursive: true, force: true });
});

function plan(extra: Readonly<Record<string, unknown>> = {}) {
  return {
    plan_version: 1,
    worktree: { auto_branch: true, inherit_local: true },
    services: { web: { image: IMAGE } },
    jobs: {},
    ...extra,
  };
}

test("only the settings the native adapter refuses whole are listed", () => {
  expect(nativeStartRefusedSettings(plan())).toEqual([]);
  expect(nativeStartPreview(plan())).toBeUndefined();
  expect(nativeStartRefusedSettings(plan({ routes: ROUTES }))).toEqual([
    "routes",
  ]);
  expect(
    nativeStartRefusedSettings(
      plan({ open: { prefer: "dev" }, routes: ROUTES })
    )
  ).toEqual(["routes", "open"]);
  // Not whole-setting refusals of the adapter: left to `hack up`.
  expect(
    nativeStartRefusedSettings(plan({ oauth: { enabled: true } }))
  ).toEqual([]);
  for (const malformed of [null, [], "plan", { routes: null }]) {
    expect(nativeStartRefusedSettings(malformed)).toEqual([]);
  }
  expect(nativeStartPreview(plan({ routes: ROUTES }))).toEqual({
    supported: false,
    code: "native_graph_subset",
    unsupported: ["routes"],
    message:
      "This project will not start on the native engine yet: it sets routes, which the native engine does not support for a native-format project. hack up refuses it with E_NATIVE_PROJECT_UNSUPPORTED (native_graph_subset).",
  });
});

test("each listed setting is still refused by the native graph adapter", async () => {
  const source = await Bun.file(
    join(root, "packages/runtime-core/src/project/native.rs")
  ).text();
  expect(source).toContain(`"${NATIVE_START_SUBSET_CODE}",`);
  // Remove a setting from the TypeScript list in the change that admits it.
  for (const setting of nativeStartRefusedSettings(
    plan({ routes: ROUTES, open: { prefer: "dev" } })
  )) {
    expect(source).toContain(`|| plan.${setting}.is_some()`);
  }
});

/** The authored project of the HACK-2908 report, with or without its route. */
function authored(routed: boolean) {
  return {
    schema_version: 1,
    name: "routed-example",
    services: {
      web: { image: IMAGE, command: { exec: ["/bin/true"] } },
    },
    ...(routed ? { routes: ROUTES } : {}),
  };
}

async function runValidate(opts: {
  readonly backend?: string;
  readonly routed: boolean;
  readonly json?: boolean;
  /** Validate with --file instead of discovering the project. */
  readonly file?: boolean;
  /** Select the native engine in the global configuration only. */
  readonly globalNative?: boolean;
}) {
  const home = join(directory, "home");
  const globalPath = join(directory, "global.json");
  if (opts.globalNative) {
    await Bun.write(globalPath, '{"runtime":{"engine":"native"}}\n');
  }
  await mkdir(home, { recursive: true });
  await mkdir(join(directory, ".hack"), { recursive: true });
  await Bun.write(
    join(directory, ".hack/hack.config.json"),
    JSON.stringify(authored(opts.routed))
  );
  const child = Bun.spawn(
    [
      process.execPath,
      join(root, "index.ts"),
      "config",
      "validate",
      ...(opts.file
        ? ["--file", join(directory, ".hack/hack.config.json")]
        : []),
      ...(opts.json === false ? [] : ["--json"]),
    ],
    {
      cwd: directory,
      env: privateCliEnv({
        root: directory,
        home,
        env: {
          PATH: "/usr/bin:/bin",
          HACK_LOGGER: "console",
          HACK_CONFIG_COMPILER_BINARY: compiler,
          ...(opts.globalNative ? { HACK_GLOBAL_CONFIG_PATH: globalPath } : {}),
          ...(opts.backend === undefined
            ? {}
            : { HACK_RUNTIME_BACKEND: opts.backend }),
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const [stdout, stderr, exit] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  return { stdout, stderr, exit };
}

test(
  "native engine: a routed project validates and reports that it will not start",
  async () => {
    const json = await runValidate({ backend: "native", routed: true });
    expect(json.stderr).toBe("");
    expect(json.exit).toBe(0);
    const value = JSON.parse(json.stdout);
    expect(value.ok).toBe(true);
    // The routing preview is unchanged: the configuration itself is valid.
    expect(value.routing_resolution.project_origin).toBe(
      "https://routed-example.hack.local"
    );
    expect(value.native_start).toEqual(nativeStartPreview(value.plan));
    expect(value.native_start.unsupported).toEqual(["routes"]);
    const text = await runValidate({
      backend: "native",
      routed: true,
      json: false,
    });
    expect(text.exit).toBe(0);
    expect(text.stdout).toContain("Native configuration is valid.");
    expect(text.stdout).toContain(
      "This project will not start on the native engine yet: it sets routes"
    );
    expect(text.stdout).toContain(
      "E_NATIVE_PROJECT_UNSUPPORTED (native_graph_subset)"
    );
  },
  CLI_TIMEOUT_MS
);

test(
  "no start report without a refused setting or on the Compose backend",
  async () => {
    const supported = await runValidate({ backend: "native", routed: false });
    expect(supported.exit).toBe(0);
    expect(JSON.parse(supported.stdout)).not.toHaveProperty("native_start");
    for (const backend of ["compose", undefined]) {
      const json = await runValidate({ backend, routed: true });
      expect(json.exit).toBe(0);
      expect(JSON.parse(json.stdout)).not.toHaveProperty("native_start");
      const text = await runValidate({ backend, routed: true, json: false });
      expect(text.exit).toBe(0);
      expect(text.stdout).not.toContain("will not start");
    }
  },
  CLI_TIMEOUT_MS * 2
);

test(
  "the report follows a native engine selected only in the global configuration",
  async () => {
    for (const file of [false, true]) {
      const json = await runValidate({
        routed: true,
        globalNative: true,
        file,
      });
      expect(json.exit).toBe(0);
      expect(JSON.parse(json.stdout).native_start?.unsupported).toEqual([
        "routes",
      ]);
    }
    // An explicit Compose backend overrides the global selection.
    const compose = await runValidate({
      backend: "compose",
      routed: true,
      globalNative: true,
      file: true,
    });
    expect(compose.exit).toBe(0);
    expect(JSON.parse(compose.stdout)).not.toHaveProperty("native_start");
  },
  CLI_TIMEOUT_MS * 2
);

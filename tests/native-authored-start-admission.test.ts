import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { NativeAuthoredProjectStartError } from "../src/backends/native-authored-project-start.ts";
import { errorResultFromUnknown } from "../src/lib/cli-result.ts";
import { nativeAuthoredStartRefusal } from "../src/lib/native-authored-command.ts";
import {
  NATIVE_START_SUBSET_CODE,
  type NativeStartContext,
  nativeAuthoredRoute,
  nativeStartPreview,
  nativeStartRefusals,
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

/** The compiler's resolution of {@link ROUTES} for a project named `example`. */
function resolution(extra: Readonly<Record<string, unknown>> = {}) {
  return {
    domain: "hack.local",
    domain_origin: "default",
    project_origin: "https://example.hack.local",
    aliases: {},
    oauth_alias: null,
    open_preference: "auto",
    open_preference_origin: "default",
    open_origin: "https://example.hack.local",
    routes: {
      web: {
        service: "web",
        port: 80,
        protocol: "http",
        origin: "https://example.hack.local",
        aliases: {},
      },
    },
    ...extra,
  };
}

test("the one served route shape is admitted, and every other shape is reported", () => {
  const routed = plan({ routes: ROUTES });
  expect(
    nativeAuthoredRoute({ plan: routed, resolution: resolution() })
  ).toEqual({ service: "web", hostname: "example.hack.local", port: 80 });
  expect(nativeStartRefusedSettings(routed, resolution())).toEqual([]);
  expect(nativeStartPreview(routed, resolution())).toBeUndefined();
  const web = resolution().routes.web;
  const refused: readonly [unknown, unknown][] = [
    // A second route, another hostname, an HTTPS upstream, a job target.
    [
      plan({
        routes: {
          http: {
            ...ROUTES.http,
            api: { service: "web", port: 81, hostname: "api" },
          },
        },
      }),
      resolution(),
    ],
    [
      plan({
        routes: { http: { web: { ...ROUTES.http.web, hostname: "web" } } },
      }),
      resolution(),
    ],
    [
      plan({
        routes: { http: { web: { ...ROUTES.http.web, protocol: "https" } } },
      }),
      resolution({ routes: { web: { ...web, protocol: "https" } } }),
    ],
    [plan({ routes: ROUTES, services: {} }), resolution()],
    // Aliases, authored or derived from oauth; a local open preference; a branch.
    [
      plan({ routes: { ...ROUTES, aliases: { p: { domain: "p.test" } } } }),
      resolution(),
    ],
    [routed, resolution({ aliases: { p: "https://example.p.test" } })],
    [routed, resolution({ derived_oauth_alias: "https://example.hack.gy" })],
    [routed, resolution({ oauth_alias: "oauth" })],
    [routed, resolution({ open_preference_origin: "checkout_local" })],
    [routed, resolution({ branch: "b1" })],
    // Not the project origin, not HTTPS, a port, an address, a disagreeing pair.
    [
      routed,
      resolution({
        routes: { web: { ...web, origin: "https://web.example.hack.local" } },
      }),
    ],
    [
      routed,
      resolution({
        project_origin: "http://example.hack.local",
        routes: { web: { ...web, origin: "http://example.hack.local" } },
      }),
    ],
    [
      routed,
      resolution({
        project_origin: "https://example.hack.local:8443",
        routes: { web: { ...web, origin: "https://example.hack.local:8443" } },
      }),
    ],
    [
      routed,
      resolution({
        project_origin: "https://127.0.0.1",
        routes: { web: { ...web, origin: "https://127.0.0.1" } },
      }),
    ],
    [routed, resolution({ routes: { web: { ...web, port: 81 } } })],
    [routed, resolution({ routes: {} })],
  ];
  for (const [candidate, resolved] of refused) {
    expect(
      nativeAuthoredRoute({ plan: candidate, resolution: resolved })
    ).toBeUndefined();
    expect(nativeStartRefusedSettings(candidate, resolved)).toEqual(["routes"]);
  }
  // `open` is refused whole, with or without a route.
  expect(
    nativeStartRefusedSettings(
      plan({ open: { prefer: "dev" }, routes: ROUTES }),
      resolution()
    )
  ).toEqual(["routes", "open"]);
  expect(nativeStartRefusedSettings(plan({ open: {} }))).toEqual(["open"]);
  // Without a resolution (one explicit file) the route shape is not judged.
  expect(nativeStartRefusedSettings(routed)).toEqual([]);
  expect(nativeStartRefusedSettings(plan())).toEqual([]);
  for (const malformed of [null, [], "plan", { routes: null }]) {
    expect(nativeStartRefusedSettings(malformed, resolution())).toEqual([]);
  }
  expect(nativeStartPreview(routed, resolution({ branch: "b1" }))).toEqual({
    supported: false,
    code: "native_graph_subset",
    unsupported: ["routes"],
    message:
      "This project will not start on the native engine yet: its routes are not the one shape the native engine serves yet (one HTTP route on the project hostname, with no alias, oauth, open preference or branch instance). hack up refuses it with E_NATIVE_PROJECT_UNSUPPORTED (native_graph_subset).",
  });
});

test("the adapter still refuses what is listed, and admits a route only with its permit", async () => {
  const source = await Bun.file(
    join(root, "packages/runtime-core/src/project/native.rs")
  ).text();
  expect(source).toContain(`"${NATIVE_START_SUBSET_CODE}",`);
  // Remove a whole setting from the TypeScript list in the change that admits it.
  expect(nativeStartRefusedSettings(plan({ open: {} }))).toEqual(["open"]);
  expect(source).toContain("|| plan.open.is_some()");
  // Routes are refused unless the publishing owner's route review admitted one.
  expect(source).toContain("|| plan.routes.is_some() != route.is_some()");
  // The frontend asks for that permit only with native HTTPS selected and no
  // host processes (HACK-2960, HACK-2963): the two reasons mirror these gates.
  const start = await Bun.file(
    join(root, "src/backends/native-authored-project-start.ts")
  ).text();
  const gate = start.slice(
    start.indexOf("function routeSource("),
    start.indexOf("return {};", start.indexOf("function routeSource("))
  );
  expect(gate).toContain("hostProcesses ||");
  expect(gate).toContain("options.https === undefined ||");
  // HACK-2947: lifecycle hooks alone no longer refuse a route. The start asks
  // for it on the preflight source and again on the execution source, and
  // reports the host-process refusal from the same fact.
  expect(
    start.match(/\.\.\.routeSource\(inputs, opts, persistent\),/g)
  ).toHaveLength(2);
  expect(start).toContain("hostProcesses: persistent,");
  // The adapter refuses a route for an owner with host processes, and a
  // host-process source (version 5) never carries the route fields.
  expect(source).toContain(
    "if publishing.is_some() && frontend.is_some_and(|owner| owner.processes.is_some()) {"
  );
  const selection = await Bun.file(
    join(root, "packages/runtime-core/src/provider/graph/native/selection.rs")
  ).text();
  expect(selection).toContain("&& input.version != 3");
});

/** A native-format project with no route, the served route shape, or an unserved one. */
type Shape = "unrouted" | "served" | "oauth" | "open";
function authored(shape: Shape) {
  return {
    schema_version: 1,
    name: "routed-example",
    services: {
      web: { image: IMAGE, command: { exec: ["/bin/true"] } },
    },
    ...(shape === "unrouted" ? {} : { routes: ROUTES }),
    ...(shape === "oauth" ? { oauth: { enabled: true } } : {}),
    ...(shape === "open" ? { open: { prefer: "dev" } } : {}),
  };
}

async function runValidate(opts: {
  readonly backend?: string;
  readonly shape: Shape;
  readonly json?: boolean;
  /** Validate with --file instead of discovering the project. */
  readonly file?: boolean;
  /** Select the native engine in the global configuration only. */
  readonly globalNative?: boolean;
  /** Configure native HTTPS for the machine through the environment. */
  readonly https?: boolean;
  /** Run from a subdirectory of the project instead of its root. */
  readonly subdirectory?: boolean;
}) {
  const home = join(directory, "home");
  const globalPath = join(directory, "global.json");
  if (opts.globalNative) {
    await Bun.write(globalPath, '{"runtime":{"engine":"native"}}\n');
  }
  await mkdir(home, { recursive: true });
  await mkdir(join(directory, ".hack"), { recursive: true });
  await mkdir(join(directory, "nested"), { recursive: true });
  await Bun.write(
    join(directory, ".hack/hack.config.json"),
    JSON.stringify(authored(opts.shape))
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
      cwd: opts.subdirectory ? join(directory, "nested") : directory,
      env: privateCliEnv({
        root: directory,
        home,
        env: {
          PATH: "/usr/bin:/bin",
          HACK_LOGGER: "console",
          HACK_CONFIG_COMPILER_BINARY: compiler,
          ...(opts.https
            ? {
                HACK_NATIVE_CADDY_BINARY: "/fixture/caddy",
                HACK_NATIVE_CADDY_SHA256: "c".repeat(64),
                HACK_NATIVE_HTTPS_PORT: "18443",
              }
            : {}),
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
  "native engine: the served route shape validates clean, and an unserved one is reported",
  async () => {
    const served = await runValidate({
      backend: "native",
      shape: "served",
      https: true,
    });
    expect(served.stderr).toBe("");
    expect(served.exit).toBe(0);
    const clean = JSON.parse(served.stdout);
    expect(clean.routing_resolution.project_origin).toBe(
      "https://routed-example.hack.local"
    );
    expect(clean).not.toHaveProperty("native_start");
    // HACK-2960: the same project on a machine without native HTTPS does
    // not start, and validate says so before `hack up`.
    const bare = await runValidate({ backend: "native", shape: "served" });
    expect(bare.exit).toBe(0);
    const reported = JSON.parse(bare.stdout);
    expect(reported.ok).toBe(true);
    expect(reported.native_start.unsupported).toEqual(["routes"]);
    expect(reported.native_start.message).toContain(
      "its route needs native HTTPS, which is not configured on this machine"
    );
    // The answer does not depend on where in the project the command runs.
    const nested = await runValidate({
      backend: "native",
      shape: "served",
      subdirectory: true,
    });
    expect(nested.exit).toBe(0);
    expect(JSON.parse(nested.stdout).native_start).toEqual(
      reported.native_start
    );
    const json = await runValidate({ backend: "native", shape: "oauth" });
    expect(json.exit).toBe(0);
    const value = JSON.parse(json.stdout);
    expect(value.ok).toBe(true);
    // The routing preview is unchanged: the configuration itself is valid.
    expect(value.routing_resolution.derived_oauth_alias).toBe(
      "https://routed-example.hack.gy"
    );
    expect(value.native_start).toEqual(
      nativeStartPreview(value.plan, value.routing_resolution)
    );
    expect(value.native_start.unsupported).toEqual(["routes"]);
    const text = await runValidate({
      backend: "native",
      shape: "oauth",
      json: false,
    });
    expect(text.exit).toBe(0);
    expect(text.stdout).toContain("Native configuration is valid.");
    expect(text.stdout).toContain(
      "This project will not start on the native engine yet: its routes are not the one shape"
    );
    expect(text.stdout).toContain(
      "E_NATIVE_PROJECT_UNSUPPORTED (native_graph_subset)"
    );
  },
  CLI_TIMEOUT_MS * 2
);

test(
  "no start report without a refused setting or on the Compose backend",
  async () => {
    const supported = await runValidate({
      backend: "native",
      shape: "unrouted",
    });
    expect(supported.exit).toBe(0);
    expect(JSON.parse(supported.stdout)).not.toHaveProperty("native_start");
    for (const backend of ["compose", undefined]) {
      const json = await runValidate({ backend, shape: "oauth" });
      expect(json.exit).toBe(0);
      expect(JSON.parse(json.stdout)).not.toHaveProperty("native_start");
      const text = await runValidate({ backend, shape: "oauth", json: false });
      expect(text.exit).toBe(0);
      expect(text.stdout).not.toContain("will not start");
    }
  },
  CLI_TIMEOUT_MS * 2
);

test(
  "the report follows a native engine selected only in the global configuration",
  async () => {
    const discovered = await runValidate({
      shape: "oauth",
      globalNative: true,
    });
    expect(discovered.exit).toBe(0);
    expect(JSON.parse(discovered.stdout).native_start?.unsupported).toEqual([
      "routes",
    ]);
    // One explicit file has no routing resolution: only whole settings are judged.
    const file = await runValidate({
      shape: "open",
      globalNative: true,
      file: true,
    });
    expect(file.exit).toBe(0);
    expect(JSON.parse(file.stdout).native_start?.unsupported).toEqual(["open"]);
    // An explicit Compose backend overrides the global selection.
    const compose = await runValidate({
      backend: "compose",
      shape: "open",
      globalNative: true,
      file: true,
    });
    expect(compose.exit).toBe(0);
    expect(JSON.parse(compose.stdout)).not.toHaveProperty("native_start");
  },
  CLI_TIMEOUT_MS * 2
);

test("HACK-2960, HACK-2963, HACK-2947: a served route still needs native HTTPS and a project without host processes, each with its own reason", () => {
  const routed = plan({ routes: ROUTES });
  // What the caller does not know is not reported.
  expect(nativeStartPreview(routed, resolution(), {})).toBeUndefined();
  expect(
    nativeStartPreview(routed, resolution(), {
      https: true,
      hostProcesses: false,
    })
  ).toBeUndefined();
  const noHttps = nativeStartPreview(routed, resolution(), { https: false });
  expect(noHttps?.unsupported).toEqual(["routes"]);
  expect(noHttps?.message).toContain(
    "its route needs native HTTPS, which is not configured on this machine"
  );
  const hosted = nativeStartPreview(routed, resolution(), {
    hostProcesses: true,
  });
  expect(hosted?.message).toContain(
    "its route cannot be published yet while the project has host processes or host bindings (lifecycle hooks alone are supported)"
  );
  // Both causes are named, and the setting is listed once.
  const both = nativeStartPreview(routed, resolution(), {
    https: false,
    hostProcesses: true,
  });
  expect(both?.unsupported).toEqual(["routes"]);
  expect(both?.message).toContain("native HTTPS");
  expect(both?.message).toContain("host processes or host bindings");
  // A shape the engine does not serve is reported as that, not as HTTPS.
  const shaped = nativeStartPreview(
    plan({ routes: ROUTES, open: {} }),
    resolution(),
    { https: false }
  );
  expect(shaped?.unsupported).toEqual(["routes", "open"]);
  expect(shaped?.message).not.toContain("native HTTPS");
  // Without a route none of this applies.
  expect(
    nativeStartPreview(plan({}), resolution(), {
      https: false,
      hostProcesses: true,
    })
  ).toBeUndefined();
});

/**
 * HACK-2963: with `--json`, a `hack up` the native engine refuses carries its
 * cause as data. Each case goes the way the start does: the causes from the
 * plan, the start's error, then the CLI's error envelope.
 */
test.each([
  {
    name: "a route shape the engine does not serve",
    plan: () => plan({ routes: ROUTES }),
    resolution: () => resolution({ branch: "b1" }),
    context: { https: true, hostProcesses: false },
    unsupported: ["routes"],
    reasons: [
      "its routes are not the one shape the native engine serves yet (one HTTP route on the project hostname, with no alias, oauth, open preference or branch instance)",
    ],
  },
  {
    name: "no native HTTPS on the machine",
    plan: () => plan({ routes: ROUTES }),
    resolution: () => resolution(),
    context: { https: false, hostProcesses: false },
    unsupported: ["routes"],
    reasons: [
      "its route needs native HTTPS, which is not configured on this machine",
    ],
  },
  {
    name: "host processes or host bindings",
    plan: () => plan({ routes: ROUTES }),
    resolution: () => resolution(),
    context: { https: true, hostProcesses: true },
    unsupported: ["routes"],
    reasons: [
      "its route cannot be published yet while the project has host processes or host bindings (lifecycle hooks alone are supported)",
    ],
  },
  {
    name: "two causes and a second setting",
    plan: () => plan({ routes: ROUTES, open: {} }),
    resolution: () => resolution(),
    context: { https: false, hostProcesses: true },
    unsupported: ["routes", "open"],
    reasons: [
      "its routes are not the one shape the native engine serves yet (one HTTP route on the project hostname, with no alias, oauth, open preference or branch instance)",
      "it sets open, which the native engine does not support for a native-format project",
    ],
  },
] satisfies readonly {
  name: string;
  plan: () => unknown;
  resolution: () => unknown;
  context: NativeStartContext;
  unsupported: readonly string[];
  reasons: readonly string[];
}[])("HACK-2963: hack up --json names the cause of a subset refusal as data: $name", (selected) => {
  const refusals = nativeStartRefusals(
    selected.plan(),
    selected.resolution(),
    selected.context
  );
  const envelope = errorResultFromUnknown({
    error: nativeAuthoredStartRefusal(
      new NativeAuthoredProjectStartError({
        outcome: "not-started",
        canceled: false,
        stage: "native-plan",
        nativeCode: NATIVE_START_SUBSET_CODE,
        subsetRefusals: refusals,
      })
    ),
  });
  // What the CLI prints is JSON: read it back as a reader would.
  const printed: unknown = JSON.parse(JSON.stringify(envelope));
  expect(printed).toMatchObject({
    ok: false,
    error: {
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      detail: {
        outcome: "not-started",
        stage: "native-plan",
        nativeCode: "native_graph_subset",
        unsupported: selected.unsupported,
        reasons: selected.reasons,
      },
    },
  });
  // The same list `config validate --json` gives in `native_start`.
  expect(selected.unsupported).toEqual([
    ...(nativeStartPreview(
      selected.plan(),
      selected.resolution(),
      selected.context
    )?.unsupported ?? []),
  ]);
  // The message still says it in words, one sentence per cause.
  for (const reason of selected.reasons) {
    expect(envelope.error.message).toContain(reason);
  }
});

test("HACK-2963: a start refusal with no cause named here carries neither member", () => {
  for (const error of [
    // A subset refusal this frontend cannot explain (an image, a mount).
    new NativeAuthoredProjectStartError({
      outcome: "not-started",
      canceled: false,
      stage: "native-plan",
      nativeCode: NATIVE_START_SUBSET_CODE,
      subsetRefusals: [],
    }),
    // Another refusal never takes the causes worked out for a subset one.
    new NativeAuthoredProjectStartError({
      outcome: "not-started",
      canceled: false,
      stage: "native-plan",
      nativeCode: "native_graph_admission",
      subsetRefusals: nativeStartRefusals(
        plan({ routes: ROUTES }),
        resolution(),
        { https: false }
      ),
    }),
  ]) {
    const detail = nativeAuthoredStartRefusal(error).detail;
    expect(detail).not.toHaveProperty("unsupported");
    expect(detail).not.toHaveProperty("reasons");
  }
});

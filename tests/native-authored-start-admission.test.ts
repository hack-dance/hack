import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { NativeAuthoredProjectStartError } from "../src/backends/native-authored-project-start.ts";
import { errorResultFromUnknown } from "../src/lib/cli-result.ts";
import { nativeAuthoredStartRefusal } from "../src/lib/native-authored-command.ts";
import {
  NATIVE_ROUTE_SHAPE_REASONS,
  NATIVE_START_SUBSET_CODE,
  type NativeStartContext,
  nativeAuthoredOpenHostname,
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

const ALIAS = "https://example.hack.gy";

/** The compiler's resolution of {@link ROUTES} with `oauth.enabled`. */
function aliasedResolution(extra: Readonly<Record<string, unknown>> = {}) {
  return resolution({
    derived_oauth_alias: ALIAS,
    aliases: { oauth: ALIAS },
    oauth_alias: "oauth",
    open_origin: ALIAS,
    routes: { web: { ...resolution().routes.web, aliases: { oauth: ALIAS } } },
    ...extra,
  });
}

function preview(reasons: readonly string[]) {
  return `This project will not start on the native engine yet: ${reasons.join("; and ")}. hack up refuses it with E_NATIVE_PROJECT_UNSUPPORTED (native_graph_subset).`;
}

test("the served route shapes are admitted: the project host alone, or with the alias oauth derives (HACK-3048)", () => {
  const routed = plan({ routes: ROUTES });
  expect(
    nativeAuthoredRoute({ plan: routed, resolution: resolution() })
  ).toEqual({
    service: "web",
    hostname: "example.hack.local",
    hostnames: ["example.hack.local"],
    port: 80,
  });
  expect(nativeStartRefusedSettings(routed, resolution())).toEqual([]);
  expect(nativeStartPreview(routed, resolution())).toBeUndefined();

  const aliased = plan({ routes: ROUTES, oauth: { enabled: true } });
  const route = nativeAuthoredRoute({
    plan: aliased,
    resolution: aliasedResolution(),
  });
  expect(route).toEqual({
    service: "web",
    hostname: "example.hack.local",
    oauthHostname: "example.hack.gy",
    hostnames: ["example.hack.gy", "example.hack.local"],
    port: 80,
  });
  expect(nativeStartRefusals(aliased, aliasedResolution())).toEqual([]);
  expect(nativeStartPreview(aliased, aliasedResolution())).toBeUndefined();
  // `open` prefers the OAuth host; `dev` is the project host.
  if (!route) {
    throw new Error("expected a route");
  }
  expect(nativeAuthoredOpenHostname(route, "auto")).toBe("example.hack.gy");
  expect(nativeAuthoredOpenHostname(route, "alias")).toBe("example.hack.gy");
  expect(nativeAuthoredOpenHostname(route, "dev")).toBe("example.hack.local");

  // An alias equal to the project origin is the same host, claimed once.
  const shared = nativeAuthoredRoute({
    plan: aliased,
    resolution: resolution({
      derived_oauth_alias: "https://example.hack.local",
    }),
  });
  expect(shared).toEqual({
    service: "web",
    hostname: "example.hack.local",
    oauthHostname: "example.hack.local",
    hostnames: ["example.hack.local"],
    port: 80,
  });
  // oauth that derives nothing leaves the project host alone, with no alias
  // address to prefer.
  const plain = nativeAuthoredRoute({
    plan: aliased,
    resolution: resolution(),
  });
  expect(plain?.hostnames).toEqual(["example.hack.local"]);
  if (!plain) {
    throw new Error("expected a route");
  }
  expect(nativeAuthoredOpenHostname(plain, "auto")).toBe("example.hack.local");
  expect(nativeAuthoredOpenHostname(plain, "alias")).toBeUndefined();
});

test("HACK-3048: an instance named with --branch is admitted on its own branch-qualified hosts; a resolution for another branch is refused", () => {
  const origin = "https://b1.example.hack.local";
  const alias = "https://b1.example.hack.gy";
  const branched = resolution({
    branch: "b1",
    project_origin: origin,
    open_origin: origin,
    routes: { web: { ...resolution().routes.web, origin } },
  });
  const routed = plan({ routes: ROUTES });
  expect(
    nativeAuthoredRoute({ plan: routed, resolution: branched, instance: "b1" })
  ).toEqual({
    service: "web",
    hostname: "b1.example.hack.local",
    hostnames: ["b1.example.hack.local"],
    port: 80,
  });
  expect(
    nativeStartRefusals(routed, branched, { https: true, instance: "b1" })
  ).toEqual([]);

  // With oauth the derived alias is branch-qualified too.
  const aliased = plan({ routes: ROUTES, oauth: { enabled: true } });
  const aliasedBranch = resolution({
    branch: "b1",
    project_origin: origin,
    derived_oauth_alias: alias,
    aliases: { oauth: alias },
    oauth_alias: "oauth",
    open_origin: alias,
    routes: {
      web: { ...resolution().routes.web, origin, aliases: { oauth: alias } },
    },
  });
  expect(
    nativeAuthoredRoute({
      plan: aliased,
      resolution: aliasedBranch,
      instance: "b1",
    })
  ).toEqual({
    service: "web",
    hostname: "b1.example.hack.local",
    oauthHostname: "b1.example.hack.gy",
    hostnames: ["b1.example.hack.gy", "b1.example.hack.local"],
    port: 80,
  });

  // The base instance beside it keeps its own host.
  expect(
    nativeAuthoredRoute({
      plan: routed,
      resolution: resolution(),
      instance: null,
    })?.hostnames
  ).toEqual(["example.hack.local"]);

  // A resolution that does not belong to the instance being started is
  // refused: a linked worktree's own branch (no --branch), another branch,
  // or a --branch start whose resolution names none.
  for (const [resolved, instance] of [
    [branched, null],
    [branched, undefined],
    [branched, "b2"],
    [resolution(), "b1"],
  ] as const) {
    expect(
      nativeAuthoredRoute({ plan: routed, resolution: resolved, instance })
    ).toBeUndefined();
    expect(
      nativeStartRefusals(routed, resolved, { https: true, instance }).map(
        (refusal) => refusal.reason
      )
    ).toEqual([NATIVE_ROUTE_SHAPE_REASONS.branch]);
  }
  expect(NATIVE_ROUTE_SHAPE_REASONS.branch).toContain("linked worktree");
  // Authored aliases stay refused on a branch instance.
  expect(
    nativeStartRefusals(
      plan({ routes: { ...ROUTES, aliases: { p: { domain: "p.test" } } } }),
      resolution({
        branch: "b1",
        project_origin: origin,
        open_origin: origin,
        aliases: { p: "https://b1.example.p.test" },
        routes: { web: { ...resolution().routes.web, origin } },
      }),
      { https: true, instance: "b1" }
    ).map((refusal) => refusal.reason)
  ).toEqual([NATIVE_ROUTE_SHAPE_REASONS.alias]);
});

test("every shape that is still refused is named by its own sentence, and none lists the derived alias (HACK-3048)", () => {
  const routed = plan({ routes: ROUTES });
  const aliased = plan({ routes: ROUTES, oauth: { enabled: true } });
  const web = resolution().routes.web;
  const R = NATIVE_ROUTE_SHAPE_REASONS;
  const refused: readonly [unknown, unknown, readonly string[]][] = [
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
      [R.routes],
    ],
    [
      plan({
        routes: { http: { web: { ...ROUTES.http.web, hostname: "web" } } },
      }),
      resolution(),
      [R.hostname],
    ],
    [
      plan({
        routes: { http: { web: { ...ROUTES.http.web, protocol: "https" } } },
      }),
      resolution({ routes: { web: { ...web, protocol: "https" } } }),
      [R.upstream],
    ],
    [plan({ routes: ROUTES, services: {} }), resolution(), [R.other]],
    // Authored aliases, with and without oauth.
    [
      plan({ routes: { ...ROUTES, aliases: { p: { domain: "p.test" } } } }),
      resolution({ aliases: { p: "https://example.p.test" } }),
      [R.alias],
    ],
    [
      plan({ routes: { ...ROUTES, oauth_alias: "p" } }),
      resolution(),
      [R.alias],
    ],
    [
      plan({
        oauth: { enabled: true },
        routes: { ...ROUTES, aliases: { oauth: { domain: "login.test" } } },
      }),
      resolution({
        aliases: { oauth: "https://example.login.test" },
        oauth_alias: "oauth",
      }),
      [R.alias],
    ],
    // A local open preference; a branch instance; both with an alias.
    [
      routed,
      resolution({ open_preference_origin: "checkout_local" }),
      [R["local-open"]],
    ],
    [routed, resolution({ branch: "b1" }), [R.branch]],
    [
      aliased,
      aliasedResolution({
        branch: "b1",
        open_preference_origin: "primary_local",
      }),
      [R["local-open"], R.branch],
    ],
    // An alias the plan does not derive, or one that disagrees with itself.
    [
      routed,
      resolution({ aliases: { p: "https://example.p.test" } }),
      [R.other],
    ],
    [routed, aliasedResolution(), [R.other]],
    [routed, resolution({ oauth_alias: "oauth" }), [R.other]],
    [aliased, aliasedResolution({ oauth_alias: null }), [R.other]],
    [aliased, aliasedResolution({ aliases: {} }), [R.other]],
    [
      aliased,
      aliasedResolution({
        aliases: { oauth: ALIAS, p: "https://example.p.test" },
      }),
      [R.other],
    ],
    [
      aliased,
      aliasedResolution({ routes: { web: { ...web, aliases: {} } } }),
      [R.other],
    ],
    [
      aliased,
      aliasedResolution({
        derived_oauth_alias: "https://example.hack.gy:8443",
      }),
      [R.other],
    ],
    // Not the project origin, not HTTPS, a port, an address, a disagreeing pair.
    [
      routed,
      resolution({
        routes: { web: { ...web, origin: "https://web.example.hack.local" } },
      }),
      [R.other],
    ],
    [
      routed,
      resolution({
        project_origin: "http://example.hack.local",
        routes: { web: { ...web, origin: "http://example.hack.local" } },
      }),
      [R.other],
    ],
    [
      routed,
      resolution({
        project_origin: "https://example.hack.local:8443",
        routes: { web: { ...web, origin: "https://example.hack.local:8443" } },
      }),
      [R.other],
    ],
    [
      routed,
      resolution({
        project_origin: "https://127.0.0.1",
        routes: { web: { ...web, origin: "https://127.0.0.1" } },
      }),
      [R.other],
    ],
    [routed, resolution({ routes: { web: { ...web, port: 81 } } }), [R.other]],
    [routed, resolution({ routes: {} }), [R.other]],
  ];
  for (const [candidate, resolved, reasons] of refused) {
    expect(
      nativeAuthoredRoute({ plan: candidate, resolution: resolved })
    ).toBeUndefined();
    const found = nativeStartRefusals(candidate, resolved);
    expect(found.map((refusal) => refusal.reason)).toEqual([...reasons]);
    expect(nativeStartRefusedSettings(candidate, resolved)).toEqual(["routes"]);
    expect(nativeStartPreview(candidate, resolved)).toEqual({
      supported: false,
      code: "native_graph_subset",
      unsupported: ["routes"],
      message: preview(reasons),
    });
  }
  // No sentence says that an alias from oauth is unsupported any more.
  for (const reason of Object.values(R)) {
    expect(reason).not.toMatch(/no alias|, oauth,/);
  }
  expect(R.alias).toContain("the one oauth.enabled derives");
  // `open` is refused whole, with or without a route, and reported once.
  const opened = plan({ open: { prefer: "dev" }, routes: ROUTES });
  expect(nativeAuthoredRoute({ plan: opened, resolution: resolution() })).toBe(
    undefined
  );
  expect(
    nativeStartRefusals(opened, resolution()).map((refusal) => refusal.reason)
  ).toEqual([
    "it sets open, which the native engine does not support for a native-format project",
  ]);
  expect(nativeStartRefusedSettings(opened, resolution())).toEqual(["open"]);
  expect(nativeStartRefusedSettings(plan({ open: {} }))).toEqual(["open"]);
  // Without a resolution (one explicit file) the route shape is not judged.
  expect(nativeStartRefusedSettings(routed)).toEqual([]);
  expect(nativeStartRefusedSettings(plan())).toEqual([]);
  for (const malformed of [null, [], "plan", { routes: null }]) {
    expect(nativeStartRefusedSettings(malformed, resolution())).toEqual([]);
  }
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
  // A pool process permit cannot publish. Only Direct can combine a
  // process receipt with an admitted route. The Rust adapter tests cover
  // both permits on the same input.
  expect(source).toContain("owner.processes.is_some()");
  expect(source).toContain("|| (host_lifecycle");
  expect(source).toContain(
    "publishing.is_some() && (!direct || route.is_none())"
  );
  // A version 5 pool source still cannot carry route fields.
  const selection = await Bun.file(
    join(root, "packages/runtime-core/src/provider/graph/native/selection.rs")
  ).text();
  expect(selection).toContain("&& input.version != 3");
});

/** A native-format project with no route, the served route shape, or an unserved one. */
type Shape = "unrouted" | "served" | "oauth" | "alias" | "open";
function authored(shape: Shape) {
  return {
    schema_version: 1,
    name: "routed-example",
    services: {
      web: { image: IMAGE, command: { exec: ["/bin/true"] } },
    },
    ...(shape === "unrouted" ? {} : { routes: ROUTES }),
    ...(shape === "alias"
      ? {
          routes: {
            ...ROUTES,
            aliases: { preview: { domain: "preview.test" } },
          },
        }
      : {}),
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
    // HACK-3048: the alias that oauth derives is served with the project host.
    const aliased = await runValidate({
      backend: "native",
      shape: "oauth",
      https: true,
    });
    expect(aliased.exit).toBe(0);
    const derived = JSON.parse(aliased.stdout);
    expect(derived.ok).toBe(true);
    expect(derived.routing_resolution.derived_oauth_alias).toBe(
      "https://routed-example.hack.gy"
    );
    expect(derived.routing_resolution.open_origin).toBe(
      "https://routed-example.hack.gy"
    );
    expect(derived).not.toHaveProperty("native_start");
    expect(
      nativeAuthoredRoute({
        plan: derived.plan,
        resolution: derived.routing_resolution,
      })?.hostnames
    ).toEqual(["routed-example.hack.gy", "routed-example.hack.local"]);
    // An authored alias is not served yet, and the report names it.
    const json = await runValidate({
      backend: "native",
      shape: "alias",
      https: true,
    });
    expect(json.exit).toBe(0);
    const value = JSON.parse(json.stdout);
    expect(value.ok).toBe(true);
    // The routing preview is unchanged: the configuration itself is valid.
    expect(value.routing_resolution.aliases).toEqual({
      preview: "https://routed-example.preview.test",
    });
    expect(value.native_start).toEqual(
      nativeStartPreview(value.plan, value.routing_resolution)
    );
    expect(value.native_start.unsupported).toEqual(["routes"]);
    expect(value.native_start.message).toBe(
      preview([NATIVE_ROUTE_SHAPE_REASONS.alias])
    );
    const text = await runValidate({
      backend: "native",
      shape: "alias",
      https: true,
      json: false,
    });
    expect(text.exit).toBe(0);
    expect(text.stdout).toContain("Native configuration is valid.");
    expect(text.stdout).toContain(
      `This project will not start on the native engine yet: ${NATIVE_ROUTE_SHAPE_REASONS.alias}`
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
  expect(shaped?.unsupported).toEqual(["open"]);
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
    reasons: [NATIVE_ROUTE_SHAPE_REASONS.branch],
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
    resolution: () => resolution({ branch: "b1" }),
    context: { https: false, hostProcesses: true },
    unsupported: ["routes", "open"],
    reasons: [
      NATIVE_ROUTE_SHAPE_REASONS.branch,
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

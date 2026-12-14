import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { nativeAuthoredRouteAddress } from "../src/backends/native-authored-graph-protocol.ts";
import { CliUsageError } from "../src/cli/command.ts";
import { HackCliError } from "../src/lib/cli-result.ts";
import { LOCAL_NETWORK_HINT_MESSAGE } from "../src/lib/local-network-hint.ts";
import { nativeAuthoredUpReadyData } from "../src/lib/native-authored-command.ts";
import {
  NATIVE_AUTHORED_OPEN_NO_ROUTE,
  NATIVE_AUTHORED_OPEN_TARGET,
  nativeAuthoredOpen,
  nativeAuthoredOpenAddress,
} from "../src/lib/native-authored-open.ts";
import { NATIVE_ROUTE_SHAPE_REASONS } from "../src/lib/native-authored-start-admission.ts";
import { NativeConfigCompilerError } from "../src/lib/native-config-compiler.ts";
import { expectOpenPayload } from "./helpers/open-payload.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

/**
 * HACK-3024: `hack open` for a native-format project on the native engine.
 * The address comes from the configuration and the machine's native HTTPS
 * port. The CLI cases run the real compiler on a discovered project with a
 * temporary HOME; nothing reaches a runtime, a VM or the real home directory.
 */
const root = resolve(import.meta.dir, "..");
const CLI_TIMEOUT_MS = 30_000;
const compiler = requireTestConfigCompiler();
const IMAGE = `sha256:${"d".repeat(64)}`;
const ROUTES = {
  http: { web: { service: "web", port: 80, hostname: "project" } },
};
const R = NATIVE_ROUTE_SHAPE_REASONS;
const OPEN_REASON =
  "it sets open, which the native engine does not support for a native-format project";
const ALIAS = "https://example.hack.gy";
const HTTPS_REASON =
  "its route needs native HTTPS, which is not configured on this machine";
let directory = "";

beforeEach(async () => {
  // The routing policy read refuses a global config path with a symlinked
  // ancestor, and macOS reaches its temp directory through one.
  directory = await realpath(
    await mkdtemp(join(tmpdir(), "hack-native-authored-open-"))
  );
});
afterEach(async () => {
  await rm(directory, { recursive: true, force: true });
});

function plan(extra: Readonly<Record<string, unknown>> = {}) {
  return {
    plan_version: 1,
    name: "example",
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

/** The compiler's resolution of {@link ROUTES} with `oauth.enabled`. */
function aliasedResolution() {
  return resolution({
    derived_oauth_alias: ALIAS,
    aliases: { oauth: ALIAS },
    oauth_alias: "oauth",
    open_origin: ALIAS,
    routes: { web: { ...resolution().routes.web, aliases: { oauth: ALIAS } } },
  });
}

/** The refusal a call throws, or a failure when it returns. */
function refusal(run: () => unknown): { code: string; message: string } {
  try {
    run();
  } catch (error: unknown) {
    if (error instanceof HackCliError) {
      return { code: error.code, message: error.message };
    }
    if (error instanceof CliUsageError) {
      return { code: "E_USAGE", message: error.message };
    }
    throw error;
  }
  throw new Error("Expected a refusal.");
}

test("HACK-3024: the address is the route's hostname on the machine's native HTTPS port, as up and ps write it", () => {
  const routed = plan({ routes: ROUTES });
  const address = nativeAuthoredOpenAddress({
    plan: routed,
    resolution: resolution(),
    httpsPort: 18_443,
  });
  expect(address).toBe("https://example.hack.local:18443");
  // Port 443 is not written out.
  expect(
    nativeAuthoredOpenAddress({
      plan: routed,
      resolution: resolution(),
      httpsPort: 443,
    })
  ).toBe("https://example.hack.local");
  // The value a ready run shows: `ps` and the `up` closing line build it from
  // the receipt's route, whose first hostname is this one.
  const route = { hostnames: ["example.hack.local"], port: 80 };
  expect(address).toBe(
    nativeAuthoredRouteAddress({ route, httpsPort: 18_443 }) ?? ""
  );
  expect(address).toBe(
    nativeAuthoredUpReadyData({
      projectName: "example",
      branch: null,
      readiness: { web: "started" },
      route,
      httpsPort: 18_443,
    }).address ?? ""
  );
});

test("HACK-3024: the target is nothing, www or the route's name, and --prefer has no alias to choose", () => {
  const routed = plan({ routes: ROUTES });
  const open = (target?: string, prefer?: string) =>
    nativeAuthoredOpenAddress({
      plan: routed,
      resolution: resolution(),
      httpsPort: 18_443,
      target,
      prefer,
    });
  for (const target of [undefined, "", "  ", "www", "web", " web "]) {
    expect(open(target)).toBe("https://example.hack.local:18443");
  }
  for (const prefer of ["auto", "dev"]) {
    expect(open(undefined, prefer)).toBe("https://example.hack.local:18443");
  }
  // Another service, the log viewer and a full URL are not this project's route.
  for (const target of ["api", "logs", "https://example.com", "constructor"]) {
    expect(refusal(() => open(target))).toEqual({
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message: NATIVE_AUTHORED_OPEN_TARGET,
    });
  }
  expect(refusal(() => open(undefined, "alias"))).toEqual({
    code: "E_USAGE",
    message:
      "This project has no OAuth alias address. Use --prefer dev or leave --prefer out.",
  });
  expect(refusal(() => open(undefined, "other"))).toEqual({
    code: "E_USAGE",
    message: "--prefer must be 'auto', 'alias', or 'dev'",
  });
  // A wrong --prefer is a usage error before anything else is judged.
  expect(
    refusal(() =>
      nativeAuthoredOpenAddress({
        plan: plan(),
        resolution: undefined,
        httpsPort: undefined,
        prefer: "other",
      })
    ).code
  ).toBe("E_USAGE");
});

test("HACK-3048: with the alias oauth derives, open gives the alias, --prefer dev the project host, and a ready run shows the open address", () => {
  const aliased = plan({ routes: ROUTES, oauth: { enabled: true } });
  const open = (prefer?: string, httpsPort = 18_443) =>
    nativeAuthoredOpenAddress({
      plan: aliased,
      resolution: aliasedResolution(),
      httpsPort,
      prefer,
    });
  expect(open()).toBe("https://example.hack.gy:18443");
  expect(open("auto")).toBe("https://example.hack.gy:18443");
  expect(open("alias")).toBe("https://example.hack.gy:18443");
  expect(open("dev")).toBe("https://example.hack.local:18443");
  expect(open("dev", 443)).toBe("https://example.hack.local");
  // The open address is the compiler's open origin.
  expect(open()).toBe(`${aliasedResolution().open_origin}:18443`);
  // A ready run's receipt lists its hosts sorted. `up` and `ps` show the one
  // `open` gives when they know it, and never a host the run does not serve.
  const route = {
    hostnames: ["example.hack.gy", "example.hack.local"],
    port: 80,
  };
  const shown = (preferred?: string) =>
    nativeAuthoredRouteAddress({ route, httpsPort: 18_443, preferred });
  expect(shown("example.hack.local")).toBe("https://example.hack.local:18443");
  expect(shown("example.hack.gy")).toBe("https://example.hack.gy:18443");
  expect(shown("other.hack.gy")).toBe("https://example.hack.gy:18443");
  expect(shown()).toBe("https://example.hack.gy:18443");
  expect(
    nativeAuthoredUpReadyData({
      projectName: "example",
      branch: null,
      readiness: { web: "started" },
      route,
      httpsPort: 18_443,
      preferredHostname: "example.hack.local",
    }).address
  ).toBe("https://example.hack.local:18443");
  // An alias that is the project host is one address for every preference.
  for (const prefer of ["auto", "alias", "dev"]) {
    expect(
      nativeAuthoredOpenAddress({
        plan: aliased,
        resolution: resolution({
          derived_oauth_alias: "https://example.hack.local",
        }),
        httpsPort: 18_443,
        prefer,
      })
    ).toBe("https://example.hack.local:18443");
  }
});

test("HACK-3024: a project without a route, an unserved route and a machine without native HTTPS are each refused with their reason", () => {
  const routed = plan({ routes: ROUTES });
  // No route: one line, whatever the machine has.
  for (const unrouted of [
    plan(),
    plan({ routes: {} }),
    plan({ routes: { http: {} } }),
  ]) {
    for (const httpsPort of [18_443, undefined]) {
      expect(
        refusal(() =>
          nativeAuthoredOpenAddress({
            plan: unrouted,
            resolution: undefined,
            httpsPort,
          })
        )
      ).toEqual({
        code: "E_NATIVE_PROJECT_UNSUPPORTED",
        message: NATIVE_AUTHORED_OPEN_NO_ROUTE,
      });
    }
  }
  // A route the native engine does not serve has no address there: the
  // reason is the one `hack up` and `config validate` give.
  const unserved: readonly [unknown, unknown, string][] = [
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
      R.routes,
    ],
    [routed, resolution({ branch: "feature" }), R.branch],
    [routed, undefined, R.other],
    [
      plan({ routes: { ...ROUTES, aliases: { p: { domain: "p.test" } } } }),
      resolution({ aliases: { p: "https://example.p.test" } }),
      R.alias,
    ],
    [
      plan({ routes: ROUTES, open: { prefer: "dev" } }),
      resolution(),
      OPEN_REASON,
    ],
    [
      plan({ routes: ROUTES, open: { prefer: "dev" } }),
      resolution({ branch: "feature" }),
      `${R.branch}; and ${OPEN_REASON}`,
    ],
  ];
  for (const [candidate, resolved, reason] of unserved) {
    expect(
      refusal(() =>
        nativeAuthoredOpenAddress({
          plan: candidate,
          resolution: resolved,
          httpsPort: 18_443,
        })
      )
    ).toEqual({
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message: `This project has no address on the native engine yet: ${reason}.`,
    });
  }
  // The served route on a machine without native HTTPS.
  expect(
    refusal(() =>
      nativeAuthoredOpenAddress({
        plan: routed,
        resolution: resolution(),
        httpsPort: undefined,
      })
    )
  ).toEqual({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message: `This project has no address on the native engine yet: ${HTTPS_REASON}.`,
  });
  // A port that is not one: no address is written with it.
  for (const httpsPort of [0, 65_536, 1.5]) {
    expect(
      refusal(() =>
        nativeAuthoredOpenAddress({
          plan: routed,
          resolution: resolution(),
          httpsPort,
        })
      )
    ).toEqual({
      code: "E_NATIVE_PROJECT_UNSUPPORTED",
      message: `This project has no address on the native engine yet: ${HTTPS_REASON}.`,
    });
  }
});

const RESOLVED = {
  transport_version: 1,
  ok: true,
  semantic_hash: "a".repeat(64),
  local_resolution: {
    overlay: null,
    origin: "project",
    auto_branch: true,
    inherit_local: true,
    resolution_hash: "b".repeat(64),
  },
} as const;
const HTTPS = {
  caddyBinary: "/fixture/caddy",
  caddySha256: "c".repeat(64),
  httpsPort: 18_443,
};

test("HACK-3024: open resolves the configuration and the machine's HTTPS selection as a start does, and nothing else", async () => {
  const asked: unknown[] = [];
  const address = await nativeAuthoredOpen({
    projectRoot: "/fixture/project",
    target: "web",
    env: { HACK_NATIVE_HOME: "/fixture/native" },
    resolve: (selection) => {
      asked.push(["resolve", selection]);
      return Promise.resolve({
        ...RESOLVED,
        plan: plan({ routes: ROUTES }),
        routing_resolution: resolution(),
      } as never);
    },
    https: (selection) => {
      asked.push(["https", selection]);
      return Promise.resolve(HTTPS);
    },
  });
  expect(address).toBe("https://example.hack.local:18443");
  expect(asked).toEqual([
    ["resolve", { startDir: "/fixture/project" }],
    [
      "https",
      {
        env: { HACK_NATIVE_HOME: "/fixture/native" },
        projectName: "example",
        projectRoot: "/fixture/project",
      },
    ],
  ]);

  // --branch reaches the compiler as a start passes it; the resolution then
  // carries the branch and the branch-qualified origins (HACK-3048), and the
  // address is the branch instance's own host.
  const branchOrigin = "https://feature.example.hack.local";
  const branchResolution = resolution({
    branch: "feature",
    project_origin: branchOrigin,
    open_origin: branchOrigin,
    routes: { web: { ...resolution().routes.web, origin: branchOrigin } },
  });
  const branches: unknown[] = [];
  const branched = await nativeAuthoredOpen({
    projectRoot: "/fixture/project",
    instance: "feature",
    env: {},
    resolve: (selection) => {
      branches.push(selection);
      return Promise.resolve({
        ...RESOLVED,
        plan: plan({ routes: ROUTES }),
        routing_resolution: branchResolution,
      } as never);
    },
    https: () => Promise.resolve(HTTPS),
  });
  expect(branches).toEqual([
    { startDir: "/fixture/project", compilerBranch: "feature" },
  ]);
  expect(branched).toBe("https://feature.example.hack.local:18443");

  // A resolution made for a branch the open did not name (a linked worktree's
  // own branch) is refused: its hosts are not this instance's.
  const worktree = await nativeAuthoredOpen({
    projectRoot: "/fixture/project",
    env: {},
    resolve: () =>
      Promise.resolve({
        ...RESOLVED,
        plan: plan({ routes: ROUTES }),
        routing_resolution: branchResolution,
      } as never),
    https: () => Promise.resolve(HTTPS),
  }).catch((error: unknown) => error);
  expect(worktree).toBeInstanceOf(HackCliError);
  expect(worktree).toHaveProperty(
    "message",
    `This project has no address on the native engine yet: ${R.branch}.`
  );

  // A project without a route does not read the machine's settings.
  const unrouted = await nativeAuthoredOpen({
    projectRoot: "/fixture/project",
    env: {},
    resolve: () => Promise.resolve({ ...RESOLVED, plan: plan() } as never),
    https: () => {
      throw new Error("No settings read for a project without a route.");
    },
  }).catch((error: unknown) => error);
  expect(unrouted).toHaveProperty("message", NATIVE_AUTHORED_OPEN_NO_ROUTE);
});

test("HACK-3024: a configuration that cannot be read or is not valid is refused without its values", async () => {
  const open = (resolve: () => Promise<never>) =>
    nativeAuthoredOpen({
      projectRoot: "/fixture/project",
      env: {},
      resolve,
      https: () => {
        throw new Error("No settings read for an unreadable configuration.");
      },
    }).catch((error: unknown) => error);
  const invalid = await open(() =>
    Promise.resolve({
      transport_version: 1,
      ok: false,
      diagnostics: [
        {
          code: "E_SCHEMA",
          pointer: "/services/web/private-canary",
          line: 1,
          column: 1,
          message: "private-canary",
        },
      ],
    } as never)
  );
  expect(invalid).toBeInstanceOf(HackCliError);
  expect(invalid).toHaveProperty("code", "E_CONFIG_INVALID");
  expect(invalid).toHaveProperty(
    "message",
    "The project configuration is not valid. Run hack config validate to see why. Values omitted."
  );
  const compilerFailure = await open(() =>
    Promise.reject(
      new NativeConfigCompilerError("E_COMPILER_MISSING", "private-canary")
    )
  );
  expect(compilerFailure).toHaveProperty("code", "E_CONFIG_INVALID");
  expect(compilerFailure).toHaveProperty(
    "message",
    "The project configuration could not be read (E_COMPILER_MISSING). Run hack config validate to see why. Values omitted."
  );
  const unknown = await open(() => Promise.reject(new Error("private-canary")));
  expect(unknown).toHaveProperty(
    "message",
    "The project configuration could not be read. Run hack config validate to see why. Values omitted."
  );
  // A closed CLI refusal passes through unchanged.
  const closed = new HackCliError({ code: "E_USAGE", message: "Closed." });
  expect(await open(() => Promise.reject(closed))).toBe(closed);
});

/** A native-format project with no route, the served route shape, or an unserved one. */
type Shape = "unrouted" | "served" | "oauth" | "alias";
function authored(shape: Shape) {
  return {
    schema_version: 1,
    name: "routed-example",
    services: {
      web: { image: IMAGE, command: { exec: ["/bin/true"] } },
    },
    ...(shape === "unrouted" ? {} : { routes: ROUTES }),
    ...(shape === "oauth" ? { oauth: { enabled: true } } : {}),
    ...(shape === "alias"
      ? {
          routes: {
            ...ROUTES,
            aliases: { preview: { domain: "preview.test" } },
          },
        }
      : {}),
  };
}

async function runOpen(opts: {
  readonly backend: string;
  readonly shape: Shape;
  /** Configure native HTTPS for the machine through the environment. */
  readonly https?: boolean;
  readonly args?: readonly string[];
  /** Run from a subdirectory of the project instead of its root. */
  readonly subdirectory?: boolean;
  readonly json?: boolean;
}) {
  const home = join(directory, "home");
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
      "open",
      ...(opts.args ?? []),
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
          HACK_RUNTIME_BACKEND: opts.backend,
          ...(opts.https
            ? {
                HACK_NATIVE_CADDY_BINARY: "/fixture/caddy",
                HACK_NATIVE_CADDY_SHA256: "c".repeat(64),
                HACK_NATIVE_HTTPS_PORT: "18443",
              }
            : {}),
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

function expectNativeOpenJson(stdout: string, url: string): void {
  expectOpenPayload(stdout, url);
  const parsed = JSON.parse(stdout) as Record<string, unknown>;
  expect([false, "unknown"] as readonly unknown[]).toContain(parsed.serving);
  expect([
    "resolves",
    "unconfigured",
    "wrong_address",
    "unknown",
  ] as readonly unknown[]).toContain(parsed.dns);
}

test(
  "HACK-3024: hack open --json prints the address of a routed native-format project on the native engine, started or not",
  async () => {
    // Nothing was ever started here and no runtime exists: the address is
    // read from the configuration and the machine's native HTTPS port.
    for (const args of [[], ["web"], ["www"]]) {
      const opened = await runOpen({
        backend: "native",
        shape: "served",
        https: true,
        args,
      });
      // On macOS a `.local` address adds the one-line Local Network hint on
      // stderr; stdout stays the result alone.
      expect(opened.stderr).toBe(
        process.platform === "darwin" ? `${LOCAL_NETWORK_HINT_MESSAGE}\n` : ""
      );
      expect(opened.exit).toBe(0);
      expectNativeOpenJson(
        opened.stdout,
        "https://routed-example.hack.local:18443"
      );
    }
    // From a subdirectory of the project, the same address.
    const nested = await runOpen({
      backend: "native",
      shape: "served",
      https: true,
      subdirectory: true,
    });
    expect(nested.exit).toBe(0);
    expectNativeOpenJson(
      nested.stdout,
      "https://routed-example.hack.local:18443"
    );
    // No private state was written for the lookup.
    expect(await Bun.file(join(directory, ".hack", ".internal")).exists()).toBe(
      false
    );
  },
  CLI_TIMEOUT_MS
);

test(
  "HACK-3048: hack open --json gives the alias of a project with oauth.enabled, and --prefer dev its project host",
  async () => {
    const cases: readonly [readonly string[], string][] = [
      [[], "https://routed-example.hack.gy:18443"],
      [["--prefer", "auto"], "https://routed-example.hack.gy:18443"],
      [["--prefer", "alias"], "https://routed-example.hack.gy:18443"],
      [["--prefer", "dev"], "https://routed-example.hack.local:18443"],
      [["web", "--prefer", "dev"], "https://routed-example.hack.local:18443"],
    ];
    for (const [args, url] of cases) {
      const opened = await runOpen({
        backend: "native",
        shape: "oauth",
        https: true,
        args: [...args],
      });
      expect(opened.exit).toBe(0);
      expectNativeOpenJson(opened.stdout, url);
    }
    // Without an alias, --prefer alias is a usage error that says so.
    const plain = await runOpen({
      backend: "native",
      shape: "served",
      https: true,
      args: ["--prefer", "alias"],
    });
    expect(plain.exit).not.toBe(0);
    expect(plain.stdout + plain.stderr).toContain(
      "This project has no OAuth alias address. Use --prefer dev or leave --prefer out."
    );
    expect(await Bun.file(join(directory, ".hack", ".internal")).exists()).toBe(
      false
    );
  },
  CLI_TIMEOUT_MS * 2
);

test(
  "HACK-3048: hack open --branch gives the branch instance's own host, and its alias with oauth.enabled",
  async () => {
    const cases: readonly [Shape, readonly string[], string][] = [
      [
        "served",
        ["--branch", "feature"],
        "https://feature.routed-example.hack.local:18443",
      ],
      [
        "oauth",
        ["--branch", "feature"],
        "https://feature.routed-example.hack.gy:18443",
      ],
      [
        "oauth",
        ["--branch", "feature", "--prefer", "dev"],
        "https://feature.routed-example.hack.local:18443",
      ],
      // The base instance keeps its own host beside the branch instance.
      ["served", [], "https://routed-example.hack.local:18443"],
    ];
    for (const [shape, args, url] of cases) {
      const opened = await runOpen({
        backend: "native",
        shape,
        https: true,
        args: [...args],
      });
      expect(opened.exit).toBe(0);
      expectNativeOpenJson(opened.stdout, url);
    }
    expect(await Bun.file(join(directory, ".hack", ".internal")).exists()).toBe(
      false
    );
  },
  CLI_TIMEOUT_MS * 2
);

test(
  "HACK-3024: hack open names why a native-format project has no address, and never says to switch to the Compose backend",
  async () => {
    const cases: readonly [Parameters<typeof runOpen>[0], string, string][] = [
      [
        { backend: "native", shape: "unrouted", https: true },
        "E_NATIVE_PROJECT_UNSUPPORTED",
        NATIVE_AUTHORED_OPEN_NO_ROUTE,
      ],
      [
        { backend: "native", shape: "served" },
        "E_NATIVE_PROJECT_UNSUPPORTED",
        `This project has no address on the native engine yet: ${HTTPS_REASON}.`,
      ],
      [
        { backend: "native", shape: "alias", https: true },
        "E_NATIVE_PROJECT_UNSUPPORTED",
        `This project has no address on the native engine yet: ${R.alias}.`,
      ],
      [
        { backend: "native", shape: "served", https: true, args: ["api"] },
        "E_NATIVE_PROJECT_UNSUPPORTED",
        NATIVE_AUTHORED_OPEN_TARGET,
      ],
    ];
    for (const [input, code, message] of cases) {
      const refused = await runOpen(input);
      expect(refused.exit).toBe(1);
      expect(JSON.parse(refused.stdout)).toEqual({
        ok: false,
        error: { code, message },
      });
      expect(refused.stdout + refused.stderr).not.toContain(
        "HACK_RUNTIME_BACKEND=compose"
      );
    }
    // The text form of the one-line refusal.
    const text = await runOpen({
      backend: "native",
      shape: "unrouted",
      https: true,
      json: false,
    });
    expect(text.exit).toBe(1);
    expect(text.stdout + text.stderr).toContain(
      `E_NATIVE_PROJECT_UNSUPPORTED: ${NATIVE_AUTHORED_OPEN_NO_ROUTE}`
    );
  },
  CLI_TIMEOUT_MS * 2
);

test(
  "HACK-3024: on the Compose backend a native-format project still opens from its saved run only",
  async () => {
    const compose = await runOpen({
      backend: "compose",
      shape: "served",
      https: true,
    });
    expect(compose.exit).toBe(1);
    // Never started on that backend: there is no saved routing to read, and
    // the native engine's address is not offered in its place.
    expect(JSON.parse(compose.stdout)).toEqual({
      ok: false,
      error: {
        code: "E_CONFIG_INVALID",
        message:
          "This Compose instance has no saved start. From the project root, run HACK_RUNTIME_BACKEND=compose hack up -d with the same --branch if you selected one. Then retry open.",
        detail: { reason: "not_started" },
      },
    });
    expect(compose.stdout).not.toContain("routed-example.hack.local");
  },
  CLI_TIMEOUT_MS
);

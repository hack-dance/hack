import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { nativeAuthoredRuntimeMetadata } from "../src/lib/native-authored-runtime-metadata.ts";
import { resolveNativeComposeOpenOrigin } from "../src/lib/native-compose-open.ts";
import {
  compileNativeConfig,
  NativeConfigCompilerError,
  resolveNativeConfig,
} from "../src/lib/native-config-compiler.ts";
import {
  nativeRoutingSelectionMatches,
  parseNativeRoutingResolution,
} from "../src/lib/native-routing-plan-protocol.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

// HACK-2854: `oauth` derives the same OAuth alias host as v4: <p>.hack and
// <p>.hack.local map to <p>.hack.<tld> (default gy); other hosts get none.
const CLI_TEST_TIMEOUT_MS = 240_000;
const COMPILER = requireTestConfigCompiler();
const IMAGE = `sha256:${"a".repeat(64)}`;
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

/** A project directory named acme-web, so v4's default host is acme-web.hack. */
async function project(opts: {
  readonly format: "legacy" | "hack.project.json";
  readonly devHost?: string;
}): Promise<string> {
  const parent = await realpath(await mkdtemp(join(tmpdir(), "hack-oauth-")));
  roots.push(parent);
  const root = join(parent, "acme-web");
  await mkdir(join(root, ".hack"), { recursive: true, mode: 0o755 });
  await chmod(root, 0o755);
  const settings = {
    name: "acme-web",
    ...(opts.devHost === undefined ? {} : { dev_host: opts.devHost }),
    oauth: { enabled: true },
  };
  if (opts.format === "legacy") {
    await writeFile(
      join(root, ".hack/docker-compose.yml"),
      "services:\n  web:\n    image: acme/web:1\n"
    );
    await writeFile(
      join(root, ".hack/hack.config.json"),
      JSON.stringify(settings)
    );
  } else {
    await writeFile(
      join(root, ".hack/hack.project.json"),
      JSON.stringify({
        schema_version: 1,
        ...settings,
        services: { web: { image: IMAGE } },
        routes: {
          http: { web: { service: "web", port: 3000, hostname: "project" } },
        },
      })
    );
  }
  return root;
}

function run(root: string, argv: readonly string[]) {
  const result = spawnSyncBounded(
    [process.execPath, resolve(import.meta.dir, "../index.ts"), ...argv],
    {
      cwd: root,
      timeout: 60_000,
      env: privateCliEnv({
        root,
        env: {
          HACK_NO_INTERACTIVE: "1",
          HACK_DAEMON_AUTOSTART_DISABLE: "1",
          HACK_RUNTIME_BACKEND: "compose",
          HACK_CONFIG_COMPILER_BINARY: COMPILER,
        },
      }),
    }
  );
  return {
    exit: result.exitCode,
    stdout: result.stdout.toString(),
  };
}

test(
  "a native project's oauth gives the same URL as the legacy file, with and without dev_host",
  async () => {
    for (const devHost of [
      undefined,
      "acme-web.hack",
      "acme-web.example.test",
    ]) {
      const legacy = run(await project({ format: "legacy", devHost }), [
        "open",
        "--json",
      ]);
      expect(legacy.exit).toBe(0);
      const url = (JSON.parse(legacy.stdout) as { url: string }).url;
      const native = run(
        await project({ format: "hack.project.json", devHost }),
        ["config", "validate", "--json"]
      );
      expect(native.exit).toBe(0);
      const routing = (
        JSON.parse(native.stdout) as {
          routing_resolution: Record<string, unknown>;
        }
      ).routing_resolution;
      // auto open prefers the alias, as v4's `hack open` does.
      expect(routing.open_origin).toBe(url);
      expect(routing.derived_oauth_alias).toBe(
        devHost === "acme-web.example.test" ? undefined : url
      );
    }
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "validate says the alias came from oauth",
  async () => {
    const native = run(await project({ format: "hack.project.json" }), [
      "config",
      "validate",
    ]);
    expect(native.stdout).toContain(
      "OAuth alias: https://acme-web.hack.gy from oauth, as in v4."
    );
  },
  CLI_TEST_TIMEOUT_MS
);

async function resolved(project: Record<string, unknown>, branch?: string) {
  const result = await resolveNativeConfig({
    input: new TextEncoder().encode(
      JSON.stringify({
        schema_version: 1,
        name: "acme-web",
        services: { web: { image: IMAGE } },
        ...project,
      })
    ),
    binary: COMPILER,
    branch,
    requireRoutingPlanning: branch !== undefined,
  });
  if (!(result.ok && result.declared_workloads)) {
    throw new Error("fixture did not resolve");
  }
  return result;
}

const ROUTES = {
  http: { web: { service: "web", port: 3000, hostname: "project" } },
};

function matches(
  result: Awaited<ReturnType<typeof resolved>>,
  resolution: unknown,
  branch?: string
): boolean {
  const parsed = parseNativeRoutingResolution(resolution);
  return (
    parsed !== null &&
    nativeRoutingSelectionMatches({
      plan: result.plan as Record<string, unknown>,
      declared: result.declared_workloads,
      resolution: parsed,
      ...(branch === undefined ? {} : { branch }),
    })
  );
}

test("the TS cross-check accepts the derived alias and refuses a consistent resolution derived differently", async () => {
  for (const branch of [undefined, "feature"]) {
    const result = await resolved(
      { oauth: { enabled: true }, routes: ROUTES },
      branch
    );
    expect(matches(result, result.routing_resolution, branch)).toBe(true);
    // Internally consistent resolutions from other plans: only recomputing
    // the derivation from this plan can refuse them.
    const otherTld = await resolved(
      { oauth: { enabled: true, tld: "dev" }, routes: ROUTES },
      branch
    );
    expect(matches(result, otherTld.routing_resolution, branch)).toBe(false);
    const noOauth = await resolved({ routes: ROUTES }, branch);
    expect(matches(result, noOauth.routing_resolution, branch)).toBe(false);
  }
});

test("the TS cross-check agrees with the compiler on branch suffixes, unusable tlds and a declared oauth alias", async () => {
  const suffixed = await resolved(
    {
      dev_host: "acme.hack",
      oauth: { enabled: true },
      routes: {
        http: { api: { service: "web", port: 3000, hostname: "api.feature" } },
      },
    },
    "feature"
  );
  expect(suffixed.routing_resolution?.routes.api?.aliases.oauth).toBe(
    "https://api.feature.acme.hack.gy"
  );
  expect(matches(suffixed, suffixed.routing_resolution, "feature")).toBe(true);
  for (const tld of ["dev-", "123"]) {
    const unusable = await resolved({
      oauth: { enabled: true, tld },
      routes: ROUTES,
    });
    expect(unusable.routing_resolution?.derived_oauth_alias).toBeUndefined();
    expect(matches(unusable, unusable.routing_resolution)).toBe(true);
  }
  const declared = await resolved({
    oauth: { enabled: true },
    routes: {
      ...ROUTES,
      aliases: { oauth: { origin: "https://login.example.test" } },
    },
  });
  expect(declared.routing_resolution?.oauth_alias).toBe("oauth");
  expect(matches(declared, declared.routing_resolution)).toBe(true);
});

test("an explicit --prefer auto opens the OAuth alias over a saved dev preference, as v4", async () => {
  const result = await resolved({
    oauth: { enabled: true },
    open: { prefer: "dev" },
    routes: ROUTES,
  });
  const resolution = parseNativeRoutingResolution(result.routing_resolution);
  if (!resolution) {
    throw new Error("expected a resolution");
  }
  expect(resolveNativeComposeOpenOrigin({ resolution })).toBe(
    "https://acme-web.hack.local"
  );
  expect(resolveNativeComposeOpenOrigin({ resolution, prefer: "auto" })).toBe(
    "https://acme-web.hack.gy"
  );
});

test("without routes, the OAuth alias still reaches runtime metadata, as in v4", async () => {
  for (const [branch, alias] of [
    [null, "acme-web.hack.gy"],
    ["feature", "feature.acme-web.hack.gy"],
  ] as const) {
    const result = await resolved({ oauth: { enabled: true } });
    expect(result.routing_resolution).toBeUndefined();
    const runtime = nativeAuthoredRuntimeMetadata({
      projectName: "acme-web",
      oauth: result.plan.oauth,
      declaredWorkloads: result.declared_workloads ?? {},
      routing: undefined,
      selection: { branch, httpsPort: null },
    });
    expect(runtime.web?.HACK_ALIAS_HOST).toBe(alias);
  }
});

test("a compiler that drops an authored oauth is refused", async () => {
  const dir = await realpath(
    await mkdtemp(join(tmpdir(), "hack-old-compiler-"))
  );
  roots.push(dir);
  const wrapper = join(dir, "compiler");
  await writeFile(
    wrapper,
    `#!${process.execPath}
const child=Bun.spawn([${JSON.stringify(COMPILER)},...process.argv.slice(2)],{stdin:"inherit",stdout:"pipe",stderr:"inherit"});
const text=await new Response(child.stdout).text();
const code=await child.exited;
let out=text;
try{const v=JSON.parse(text);if(v&&v.plan){delete v.plan.oauth;out=JSON.stringify(v);}}catch{}
process.stdout.write(out);
process.exit(code);
`
  );
  await chmod(wrapper, 0o700);
  const error = await compileNativeConfig({
    input: new TextEncoder().encode(
      JSON.stringify({
        schema_version: 1,
        name: "acme-web",
        oauth: { enabled: true },
        services: { web: { image: IMAGE } },
      })
    ),
    binary: wrapper,
  }).catch((caught: unknown) => caught);
  expect(error).toBeInstanceOf(NativeConfigCompilerError);
  expect((error as Error).message).toContain("does not apply oauth");
});

test("the TS cross-check agrees with the compiler on the same-host, trim and branch-length edges", async () => {
  const sameHost = await resolveNativeConfig({
    input: new TextEncoder().encode(
      JSON.stringify({
        schema_version: 1,
        name: "acme-web",
        oauth: { enabled: true },
        services: { web: { image: IMAGE } },
        routes: ROUTES,
      })
    ),
    binary: COMPILER,
    explicitDomain: "hack.gy",
    requireRoutingPlanning: true,
  });
  if (!(sameHost.ok && sameHost.declared_workloads)) {
    throw new Error("fixture did not resolve");
  }
  // One host serves both: the alias is reported as the project origin and
  // adds no second alias; it is still the OAuth origin.
  expect(sameHost.routing_resolution?.derived_oauth_alias).toBe(
    "https://acme-web.hack.gy"
  );
  expect(sameHost.routing_resolution?.aliases).toEqual({});
  const shared = parseNativeRoutingResolution(sameHost.routing_resolution);
  if (!shared) {
    throw new Error("expected a resolution");
  }
  expect(
    resolveNativeComposeOpenOrigin({ resolution: shared, prefer: "alias" })
  ).toBe("https://acme-web.hack.gy");
  const runtime = nativeAuthoredRuntimeMetadata({
    projectName: "acme-web",
    oauth: sameHost.plan.oauth,
    declaredWorkloads: sameHost.declared_workloads,
    routing: shared,
    selection: { branch: null, httpsPort: null },
  });
  expect(runtime.web?.HACK_ALIAS_HOST).toBe("acme-web.hack.gy");
  expect(
    nativeRoutingSelectionMatches({
      plan: sameHost.plan as Record<string, unknown>,
      declared: sameHost.declared_workloads,
      resolution:
        parseNativeRoutingResolution(sameHost.routing_resolution) ?? undefined,
      explicitDomain: "hack.gy",
    })
  ).toBe(true);
  for (const [tld, alias] of [
    ["\uFEFFdev", "https://acme-web.hack.dev"],
    ["\u0085dev", "https://acme-web.hack.gy"],
  ] as const) {
    const result = await resolved({
      oauth: { enabled: true, tld },
      routes: ROUTES,
    });
    expect(result.routing_resolution?.derived_oauth_alias).toBe(alias);
    expect(matches(result, result.routing_resolution)).toBe(true);
  }
  const host = `${"a".repeat(63)}.${"a".repeat(63)}.${"a".repeat(63)}.${"b".repeat(50)}.hack`;
  const long = await resolved(
    { dev_host: host, oauth: { enabled: true }, routes: ROUTES },
    "abcde"
  );
  expect(long.routing_resolution?.derived_oauth_alias).toBeUndefined();
  expect(matches(long, long.routing_resolution, "abcde")).toBe(true);
});

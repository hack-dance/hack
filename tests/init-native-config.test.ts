import { expect, test } from "bun:test";

import {
  INIT_DEFAULT_SERVICE_IMAGE,
  TODO_IMAGE_PLACEHOLDER,
  TODO_IMAGE_SENTINEL,
} from "../src/init/compose.ts";
import {
  type NativeInitConfigInput,
  renderNativeProjectConfigJson,
} from "../src/init/native-config.ts";
import { nativeAuthoredImageReferences } from "../src/lib/native-authored-image-references.ts";
import {
  nativeStartPreview,
  nativeStartRefusals,
} from "../src/lib/native-authored-start-admission.ts";
import { renderNativeCompose } from "../src/lib/native-compose-renderer.ts";
import {
  NativeComposeRoutingError,
  planNativeComposeRouting,
} from "../src/lib/native-compose-routing.ts";
import { resolveNativeConfig } from "../src/lib/native-config-compiler.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

/**
 * HACK-2854: the native-format project file `hack init` drafts. Every shape
 * init produces goes through the real config compiler, so a rendered file
 * that the native format refuses fails here and not on the first
 * `hack config validate` in a new project.
 */

const binary = requireTestConfigCompiler();
const COMPILER_TEST_TIMEOUT_MS = 60_000;
const COMPOSE_CHECKOUT_MOUNT = {
  source: ".",
  target: "/app",
  access: "read-write",
};
const NATIVE_CHECKOUT_MOUNT = {
  source: ".",
  target: "/app",
  access: "read-only",
};

/** `hack init --auto` in a repo with one package and a `dev` script. */
const SINGLE_APP: NativeInitConfigInput = {
  name: "acme-web",
  devHost: "acme-web.hack.local",
  oauth: { enabled: false, tld: "gy" },
  services: [
    {
      name: "www",
      role: "http",
      port: 3000,
      subdomain: "",
      workingDir: "/app",
      command: "bun run dev -- --port 3000 --host 0.0.0.0",
    },
  ],
};

/** A workspace with a routed web app, a routed API and an unrouted worker. */
const WORKSPACE: NativeInitConfigInput = {
  name: "acme-shop",
  devHost: "acme-shop.hack.local",
  oauth: { enabled: false, tld: "gy" },
  services: [
    {
      name: "web",
      role: "http",
      port: 3000,
      subdomain: "",
      workingDir: "/app/apps/web",
      command: "bun run dev -- -p 3000 -H 0.0.0.0",
    },
    {
      name: "api",
      role: "http",
      port: 4000,
      subdomain: "api",
      workingDir: "/app/apps/api",
      command: "bun run dev -- --port 4000 --host 0.0.0.0",
    },
    {
      name: "worker",
      role: "internal",
      workingDir: "/app/apps/worker",
      command: "bun run dev",
    },
  ],
};

/** The one placeholder service of `hack init --auto --manual`. */
const MANUAL_PLACEHOLDER: NativeInitConfigInput = {
  name: "acme-blank",
  devHost: "acme-blank.hack.local",
  oauth: { enabled: false, tld: "gy" },
  services: [
    {
      name: "app",
      role: "http",
      port: 3000,
      subdomain: "",
      workingDir: "/app",
      command: "bun run dev -- --port 3000 --host 0.0.0.0",
    },
  ],
};

function service(name: string): NativeInitConfigInput["services"][number] {
  return {
    name,
    role: "http",
    workingDir: "/app",
    command: "bun run dev",
  };
}

function rendered(input: NativeInitConfigInput): Record<string, unknown> {
  return JSON.parse(renderNativeProjectConfigJson(input)) as Record<
    string,
    unknown
  >;
}

/** Compile a rendered file; a refusal fails with the compiler diagnostics. */
async function compiled(input: NativeInitConfigInput) {
  const text = renderNativeProjectConfigJson(input);
  const result = await resolveNativeConfig({
    input: new TextEncoder().encode(text),
    binary,
    // As `hack config validate` does: routing is planned only for a file
    // that has routes.
    requireRoutingPlanning: Object.hasOwn(JSON.parse(text), "routes"),
  });
  if (!result.ok) {
    throw new Error(
      `the compiler refused the rendered file: ${JSON.stringify(result.diagnostics)}`
    );
  }
  return result;
}

function routeOrigins(
  result: Awaited<ReturnType<typeof compiled>>
): Record<string, string> {
  return Object.fromEntries(
    Object.entries(result.routing_resolution?.routes ?? {}).map(
      ([name, route]) => [name, route.origin]
    )
  );
}

test("a single app renders the whole project in one native-format file", () => {
  const text = renderNativeProjectConfigJson(SINGLE_APP);

  expect(text.endsWith("}\n")).toBe(true);
  expect(JSON.parse(text)).toEqual({
    schema_version: 1,
    name: "acme-web",
    dev_host: "acme-web.hack.local",
    services: {
      www: {
        image: INIT_DEFAULT_SERVICE_IMAGE,
        working_directory: "/app",
        command: { shell: "bun run dev -- --port 3000 --host 0.0.0.0" },
        mounts: [COMPOSE_CHECKOUT_MOUNT],
      },
    },
    routes: {
      http: { www: { service: "www", port: 3000, hostname: "project" } },
    },
  });
  // Settings first, then services and routes, as a person reads the file.
  expect(Object.keys(JSON.parse(text))).toEqual([
    "schema_version",
    "name",
    "dev_host",
    "services",
    "routes",
  ]);
});

test("the file leaves out what the native format or engines refuse or default", () => {
  for (const input of [SINGLE_APP, WORKSPACE, MANUAL_PLACEHOLDER]) {
    const config = rendered(input);
    // `$schema` is an unknown field to the compiler; `open` defaults to `auto`
    // and is refused by the native engine when set explicitly; disabled `oauth`
    // defaults to disabled; `logs` and `internal` are accepted but not applied
    // and print a line on every start.
    for (const key of ["$schema", "open", "oauth", "logs", "internal"]) {
      expect(Object.hasOwn(config, key)).toBe(false);
    }
    // The Compose backend refuses http and tcp readiness, so none is written.
    expect(JSON.stringify(config)).not.toContain("readiness");
  }
});

test(
  "the Compose default keeps /app writable when lowered, and the native backend emits read-only mounts admitted by native start",
  async () => {
    const composeResult = await compiled(SINGLE_APP);

    expect(composeResult.declared_workloads).toEqual({ www: "service" });
    expect(composeResult.plan).toMatchObject({
      dev_host: "acme-web.hack.local",
      services: {
        www: {
          working_directory: "/app",
          command: { shell: "bun run dev -- --port 3000 --host 0.0.0.0" },
          mounts: [COMPOSE_CHECKOUT_MOUNT],
        },
      },
    });
    expect(composeResult.routing_resolution?.project_origin).toBe(
      "https://acme-web.hack.local"
    );
    expect(routeOrigins(composeResult)).toEqual({
      www: "https://acme-web.hack.local",
    });
    const lowered = renderNativeCompose({
      plan: composeResult.plan,
      environmentPlan: {
        plan_version: 1,
        overlay: null,
        overlay_exists: false,
        complete: true,
        workloads: { www: {} },
        warnings: [],
        diagnostics: [],
      },
      projectRoot: "/verified/checkout",
      runtimeIdentity: "nc03-acme-web-a",
      ownerToken: "c".repeat(32),
      generationIdentity: "a".repeat(32),
      routingResolution: composeResult.routing_resolution,
      declaredWorkloads: composeResult.declared_workloads,
      managedValues: { www: {} },
    });
    expect(lowered.document.services.www?.volumes).toEqual([
      expect.objectContaining({
        type: "bind",
        source: "/verified/checkout",
        target: "/app",
        read_only: false,
      }),
    ]);

    const nativeResult = await compiled({
      ...SINGLE_APP,
      backend: "native",
    });
    expect(nativeResult.plan).toMatchObject({
      dev_host: "acme-web.hack.local",
      services: {
        www: {
          working_directory: "/app",
          command: { shell: "bun run dev -- --port 3000 --host 0.0.0.0" },
          mounts: [NATIVE_CHECKOUT_MOUNT],
        },
      },
    });
    expect(
      nativeStartRefusals(nativeResult.plan, nativeResult.routing_resolution, {
        https: true,
      })
    ).toEqual([]);
    expect(
      nativeStartPreview(nativeResult.plan, nativeResult.routing_resolution, {
        https: true,
      })
    ).toBeUndefined();
    expect(nativeAuthoredImageReferences(nativeResult.plan).refused).toEqual(
      []
    );
  },
  COMPILER_TEST_TIMEOUT_MS
);

test(
  "the compiler accepts a workspace: the primary at the dev host, the other route on its subdomain, the worker unrouted",
  async () => {
    const config = rendered(WORKSPACE);
    expect(config.routes).toEqual({
      http: {
        web: { service: "web", port: 3000, hostname: "project" },
        api: { service: "api", port: 4000, hostname: "api" },
      },
    });

    const result = await compiled(WORKSPACE);
    expect(result.declared_workloads).toEqual({
      web: "service",
      api: "service",
      worker: "service",
    });
    expect(result.plan).toMatchObject({
      services: { api: { working_directory: "/app/apps/api" } },
    });
    expect(routeOrigins(result)).toEqual({
      web: "https://acme-shop.hack.local",
      api: "https://api.acme-shop.hack.local",
    });
  },
  COMPILER_TEST_TIMEOUT_MS
);

test(
  "the compiler accepts the manual placeholder",
  async () => {
    const result = await compiled(MANUAL_PLACEHOLDER);

    expect(result.declared_workloads).toEqual({ app: "service" });
    expect(routeOrigins(result)).toEqual({
      app: "https://acme-blank.hack.local",
    });
  },
  COMPILER_TEST_TIMEOUT_MS
);

test(
  "a project with no routed service has no routes and no open preference, and the Compose backend plans no routing for it",
  async () => {
    const input: NativeInitConfigInput = {
      ...WORKSPACE,
      services: WORKSPACE.services.filter((draft) => draft.role === "internal"),
    };

    const config = rendered(input);
    expect(Object.hasOwn(config, "routes")).toBe(false);
    expect(Object.hasOwn(config, "open")).toBe(false);
    const result = await compiled(input);
    expect(result.declared_workloads).toEqual({ worker: "service" });
    expect(routeOrigins(result)).toEqual({});
    expect(
      planNativeComposeRouting({
        plan: result.plan,
        resolution: result.routing_resolution,
        declared: result.declared_workloads,
      })
    ).toBeNull();

    // Hand-written files can keep a preference after the last route is removed.
    const withOpen = await resolveNativeConfig({
      input: new TextEncoder().encode(
        JSON.stringify({ ...config, open: { prefer: "auto" } })
      ),
      binary,
      requireRoutingPlanning: true,
    });
    if (!withOpen.ok) {
      throw new Error("the compiler refused the control file");
    }
    const preferenceOnly = {
      plan: withOpen.plan,
      resolution: withOpen.routing_resolution,
      declared: withOpen.declared_workloads,
    };
    expect(withOpen.routing_resolution?.routes).toEqual({});
    expect(planNativeComposeRouting(preferenceOnly)).toBeNull();
    // Omitted or inconsistent resolution must still fail before ingress.
    for (const resolution of [
      undefined,
      { ...withOpen.routing_resolution, routes: null },
      { ...withOpen.routing_resolution, open_origin: "https://stale.test" },
    ]) {
      expect(() =>
        planNativeComposeRouting({ ...preferenceOnly, resolution })
      ).toThrow(NativeComposeRoutingError);
    }
  },
  COMPILER_TEST_TIMEOUT_MS
);

test(
  "an enabled OAuth alias compiles, passes native start admission, and a blank tld falls back to the default",
  async () => {
    const result = await compiled({
      ...SINGLE_APP,
      backend: "native",
      oauth: { enabled: true, tld: "  " },
    });

    expect(result.plan.oauth).toEqual({ enabled: true, tld: "gy" });
    expect(result.routing_resolution?.derived_oauth_alias).toBe(
      "https://acme-web.hack.gy"
    );
    expect(
      nativeStartRefusals(result.plan, result.routing_resolution, {
        https: true,
      })
    ).toEqual([]);
    expect(
      nativeStartPreview(result.plan, result.routing_resolution, {
        https: true,
      })
    ).toBeUndefined();
  },
  COMPILER_TEST_TIMEOUT_MS
);

test(
  "routed services without a subdomain do not collide: the first takes the dev host, the rest their own name",
  async () => {
    const result = await compiled({
      ...WORKSPACE,
      services: [
        service("admin"),
        service("docs"),
        // An explicit subdomain is kept, so the unnamed `api` is numbered.
        { ...service("gateway"), subdomain: "api" },
        service("api"),
        // `project` as a route hostname would mean the dev host again.
        service("project"),
      ],
    });

    expect(routeOrigins(result)).toEqual({
      admin: "https://acme-shop.hack.local",
      docs: "https://docs.acme-shop.hack.local",
      gateway: "https://api.acme-shop.hack.local",
      api: "https://api-2.acme-shop.hack.local",
      project: "https://project-2.acme-shop.hack.local",
    });
  },
  COMPILER_TEST_TIMEOUT_MS
);

test(
  "a secondary service that asks for the subdomain project does not collide with the dev host",
  async () => {
    // `hostname: "project"` means the dev host in the native format, so the
    // subdomain itself cannot be written: the route is numbered instead.
    const input: NativeInitConfigInput = {
      ...WORKSPACE,
      services: [
        { ...service("web"), subdomain: "" },
        { ...service("project"), subdomain: "project" },
        { ...service("docs"), subdomain: "project" },
      ],
    };

    expect(rendered(input).routes).toEqual({
      http: {
        web: { service: "web", port: 3000, hostname: "project" },
        project: { service: "project", port: 3000, hostname: "project-2" },
        docs: { service: "docs", port: 3000, hostname: "project-3" },
      },
    });
    const result = await compiled(input);
    expect(routeOrigins(result)).toEqual({
      web: "https://acme-shop.hack.local",
      project: "https://project-2.acme-shop.hack.local",
      docs: "https://project-3.acme-shop.hack.local",
    });
  },
  COMPILER_TEST_TIMEOUT_MS
);

test("the service marked primary takes the dev host even when it is not first", () => {
  const config = rendered({
    ...WORKSPACE,
    services: [
      { ...service("docs"), subdomain: "docs" },
      { ...service("web"), subdomain: "" },
    ],
  });

  expect(config.routes).toEqual({
    http: {
      docs: { service: "docs", port: 3000, hostname: "docs" },
      web: { service: "web", port: 3000, hostname: "project" },
    },
  });
});

test("a draft image is kept, and the unknown-runtime marker becomes the visible placeholder image", () => {
  const config = rendered({
    ...SINGLE_APP,
    services: [
      { ...service("api"), subdomain: "", image: "acme/api:1" },
      { ...service("jobs"), role: "internal", image: TODO_IMAGE_SENTINEL },
    ],
  }) as { services: Record<string, { image: string }> };

  expect(config.services.api?.image).toBe("acme/api:1");
  expect(config.services.jobs?.image).toBe(TODO_IMAGE_PLACEHOLDER);
});

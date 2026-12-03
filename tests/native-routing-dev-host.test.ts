import { expect, test } from "bun:test";
import { isRecord } from "../src/lib/guards.ts";
import { nativeAuthoredRuntimeMetadata } from "../src/lib/native-authored-runtime-metadata.ts";
import { resolveNativeConfig } from "../src/lib/native-config-compiler.ts";
import {
  nativeRoutingSelectionMatches,
  parseNativeRoutingResolution,
} from "../src/lib/native-routing-plan-protocol.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

// HACK-2854: dev_host in native routing resolutions, read by the TS side.
const binary = requireTestConfigCompiler();
const IMAGE = `sha256:${"a".repeat(64)}`;

async function resolved(opts: {
  readonly project: Record<string, unknown>;
  readonly branch?: string;
}) {
  const result = await resolveNativeConfig({
    input: new TextEncoder().encode(
      JSON.stringify({
        schema_version: 1,
        name: "acme-web",
        services: { web: { image: IMAGE } },
        ...opts.project,
      })
    ),
    binary,
    branch: opts.branch,
    requireRoutingPlanning: opts.branch !== undefined,
  });
  if (!(result.ok && result.declared_workloads)) {
    throw new Error("fixture project did not resolve");
  }
  return result;
}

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

function without(value: unknown, ...keys: string[]): Record<string, unknown> {
  if (!isRecord(value)) {
    throw new Error("expected a resolution");
  }
  return Object.fromEntries(
    Object.entries(value).filter(([key]) => !keys.includes(key))
  );
}

const ROUTES = {
  http: {
    web: { service: "web", port: 3000, hostname: "project" },
    pinned: { service: "web", port: 3001, hostname: "api.feature" },
  },
};

test("a project without dev_host keeps the earlier resolution shape, so older saved generations still match", async () => {
  const result = await resolved({ project: { routes: ROUTES } });
  const resolution = result.routing_resolution;
  expect(resolution).toBeDefined();
  expect(Object.hasOwn(resolution ?? {}, "project_origin_source")).toBe(false);
  expect(Object.hasOwn(resolution ?? {}, "overridden_dev_host")).toBe(false);
  expect(matches(result, resolution)).toBe(true);
});

test("a dev_host resolution carries its source and matches its plan; without the source it does not", async () => {
  const result = await resolved({
    project: { dev_host: "Acme-Web.Example.Test", routes: ROUTES },
  });
  expect(result.plan.dev_host).toBe("acme-web.example.test");
  const resolution = result.routing_resolution;
  expect(resolution?.project_origin_source).toBe("dev_host");
  expect(matches(result, resolution)).toBe(true);
  // A resolution saved without the source cannot describe a dev_host plan.
  expect(matches(result, without(resolution, "project_origin_source"))).toBe(
    false
  );
  // A resolution whose origin ignores dev_host is refused.
  expect(
    matches(result, {
      ...resolution,
      project_origin: "https://acme-web.hack.local",
    })
  ).toBe(false);
});

test("on a branch, a dev_host route already ending in .<branch> is not qualified again, and the cross-check agrees", async () => {
  const result = await resolved({
    project: { dev_host: "acme-web.example.test", routes: ROUTES },
    branch: "feature",
  });
  const resolution = result.routing_resolution;
  expect(resolution?.project_origin).toBe(
    "https://feature.acme-web.example.test"
  );
  expect(resolution?.routes.pinned?.origin).toBe(
    "https://api.feature.acme-web.example.test"
  );
  expect(matches(result, resolution, "feature")).toBe(true);
  const doubled = {
    ...resolution,
    routes: {
      ...resolution?.routes,
      pinned: {
        ...resolution?.routes.pinned,
        origin: "https://api.feature.feature.acme-web.example.test",
      },
    },
  };
  expect(matches(result, doubled, "feature")).toBe(false);
});

test("without routes, dev_host is still the development host in runtime metadata, as in legacy", async () => {
  for (const [branch, host] of [
    [null, "acme-web.example.test"],
    ["feature", "feature.acme-web.example.test"],
  ] as const) {
    const result = await resolved({
      project: { dev_host: "acme-web.example.test" },
    });
    expect(result.routing_resolution).toBeUndefined();
    const runtime = nativeAuthoredRuntimeMetadata({
      projectName: "acme-web",
      devHost: "acme-web.example.test",
      declaredWorkloads: result.declared_workloads ?? {},
      routing: result.routing_resolution,
      selection: { branch, httpsPort: null },
    });
    expect(runtime.web?.HACK_DEV_HOST).toBe(host);
  }
});

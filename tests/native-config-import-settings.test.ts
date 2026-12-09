import { expect, test } from "bun:test";
import {
  mapLegacyNativeAdoptionBaseline,
  mapLegacyNativeImport,
  mapLegacyNativeRetainedRouting,
} from "../src/lib/native-config-import-plan.ts";
import { NATIVE_APPLICATION_PENDING } from "../src/lib/native-config-import-settings.ts";

const COMPOSE = { services: { web: { image: "acme/web:1" } } };

function map(config: Record<string, unknown>) {
  return mapLegacyNativeImport({
    configText: JSON.stringify({ name: "acme-web", ...config }),
    composeText: JSON.stringify(COMPOSE),
  });
}

function row(
  result: ReturnType<typeof mapLegacyNativeImport>,
  pointer: string
) {
  return result.report.fields.find(
    (field) => field.document === "config" && field.pointer === pointer
  );
}

test("each setting maps to the same native key and is held as pending until native applies it", () => {
  for (const [key, value] of Object.entries({
    internal: {
      dns: true,
      tls: false,
      extra_hosts: { "db.example.test": "10.0.0.5" },
    },
    sessions: { mux: "tmux" },
    logs: { follow_backend: "loki", clear_on_down: true },
    native: { sourceLimitMiB: 256, startTimeoutSeconds: 120 },
    localDirectories: ["node_modules"],
  })) {
    const result = map({ [key]: value });
    const top = row(result, `/${key}`);
    expect(top).toMatchObject({
      status: "refused",
      code: NATIVE_APPLICATION_PENDING,
      target: `/${key}`,
    });
    // Never a partial conversion: a pending setting blocks the whole Convert.
    expect(result.report.complete).toBe(false);
    expect(result.candidate).toBeUndefined();
  }
});

test("known sub-keys map exactly; unknown legacy passthrough keys stay refused one by one", () => {
  const result = map({
    internal: {
      dns: true,
      proxy: "x",
      extra_hosts: { "db.example.test": "10.0.0.5" },
    },
    logs: { follow_backend: "loki", colour: "red" },
  });
  expect(row(result, "/internal/dns")).toMatchObject({
    status: "exact",
    target: "/internal/dns",
  });
  // Descendant rows carry their mapped parent's target (planner convention).
  expect(row(result, "/internal/extra_hosts/db.example.test")).toMatchObject({
    status: "exact",
    target: "/internal/extra_hosts",
  });
  expect(row(result, "/internal/proxy")).toMatchObject({
    status: "refused",
    code: "unsupported_field",
  });
  expect(row(result, "/logs/colour")).toMatchObject({
    status: "refused",
    code: "unsupported_field",
  });
  expect(row(result, "/logs/follow_backend")).toMatchObject({
    status: "exact",
  });
});

test("tools, requires and min_cli_version convert whole: native checks them like legacy", () => {
  const settings = {
    min_cli_version: "0.1.0",
    tools: { node: { bins: ["node"] } },
    requires: {
      vpn: { check: ["vpn", "status"], login: ["vpn", "up"], tools: ["node"] },
    },
  };
  const result = map(settings);
  for (const pointer of ["/tools", "/requires", "/min_cli_version"]) {
    expect(row(result, pointer)).toMatchObject({
      status: "exact",
      target: pointer,
    });
  }
  expect(row(result, "/tools/node/bins/0")).toMatchObject({
    status: "exact",
    target: "/tools",
  });
  expect(result.report.complete).toBe(true);
  expect(result.candidate).toMatchObject(settings);
});

test("compose start/stop budgets refuse rather than being dropped", () => {
  for (const compose of [
    { startupTimeoutMs: 90_000 },
    { downTimeoutSeconds: 600 },
    { futureSetting: 1 },
  ]) {
    const result = map({ compose });
    expect(row(result, "/compose")).toMatchObject({
      status: "refused",
      code: "compose_budgets_not_carried",
    });
    expect(result.report.complete).toBe(false);
    expect(result.candidate).toBeUndefined();
  }
});

test("adoption purposes keep their existing refusals for settings keys", () => {
  for (const extra of [
    { compose: { startupTimeoutMs: 90_000 } },
    { remotes: {} },
  ]) {
    const result = mapLegacyNativeAdoptionBaseline({
      configText: JSON.stringify({ name: "acme-web", ...extra }),
      composeText: JSON.stringify(COMPOSE),
    });
    const key = Object.keys(extra)[0];
    expect(row(result, `/${key}`)).toMatchObject({
      status: "refused",
      code: "unsupported_field",
    });
  }
});

test("remotes are refused because v5 does not support them; an empty map is dropped", () => {
  const refused = map({
    min_cli_version: "0.1.0",
    remotes: { prod: { default: "a", targets: {} } },
  });
  expect(row(refused, "/remotes")).toMatchObject({
    status: "refused",
    code: "remotes_unsupported",
  });
  const empty = map({ remotes: {} });
  expect(row(empty, "/remotes")).toMatchObject({
    status: "normalized",
    code: "empty_remotes_dropped",
  });
  expect(empty.report.complete).toBe(true);
});

test("the routing purpose keeps owning dev_host and oauth", () => {
  const result = mapLegacyNativeRetainedRouting({
    configText: JSON.stringify({
      name: "acme-web",
      dev_host: "acme-web.example.test",
      oauth: { enabled: true },
    }),
    composeText: JSON.stringify(COMPOSE),
  });
  for (const pointer of ["/dev_host", "/oauth"]) {
    expect(row(result, pointer)?.code).not.toBe(NATIVE_APPLICATION_PENDING);
  }
});

test("a project without settings converts exactly as before", () => {
  const result = map({});
  expect(result.report.complete).toBe(true);
  expect(Object.keys(result.candidate ?? {}).sort()).toEqual([
    "name",
    "schema_version",
    "services",
  ]);
});

test("dev_host converts as the same top-level key, since native projects apply it", () => {
  const result = map({ dev_host: "acme-web.example.test" });
  expect(row(result, "/dev_host")).toMatchObject({
    status: "exact",
    target: "/dev_host",
  });
  expect(result.report.complete).toBe(true);
  expect(result.candidate).toMatchObject({ dev_host: "acme-web.example.test" });
  expect(result.candidate).not.toHaveProperty("routes");
});

test("oauth converts as the same top-level key, since native projects apply it", () => {
  const result = map({ oauth: { enabled: true, tld: "gy" } });
  expect(row(result, "/oauth")).toMatchObject({
    status: "exact",
    target: "/oauth",
  });
  expect(result.report.complete).toBe(true);
  expect(result.candidate).toMatchObject({
    oauth: { enabled: true, tld: "gy" },
  });
});

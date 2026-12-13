import { expect, test } from "bun:test";
import { renderCompose } from "../src/init/compose.ts";
import {
  planLegacyComposeAdoption,
  planLegacyComposeRetainedRoutingAdoption,
  planLegacyComposeSourceBindAdoption,
} from "../src/lib/native-compose-adoption-plan.ts";
import {
  mapLegacyNativeImport,
  mapLegacyNativeRetainedRouting,
  mapLegacyNativeRetainedSourceBind,
  mapLegacyNativeStorageAdoption,
} from "../src/lib/native-config-import-plan.ts";
import {
  legacyFoldedRoutingCandidate,
  mapLegacyComposeRouting,
} from "../src/lib/native-config-import-routing.ts";
import { renderProjectConfigJson } from "../src/templates.ts";

const CANARY = "private-route-source-canary";
function starter(backend: "native" | "compose") {
  const name = "starter";
  const devHost = "starter.hack.local";
  return {
    configText: renderProjectConfigJson({ name, devHost }),
    composeText: renderCompose({
      name,
      backend,
      services: [
        {
          name: "app",
          role: "http",
          image: CANARY,
          workingDir: "/app",
          command: "bun run dev",
          env: new Map(),
          labels: new Map([
            ["caddy", devHost],
            ["caddy.reverse_proxy", "{{upstreams 3000}}"],
            ["caddy.tls", "internal"],
          ]),
          networks: ["hack-dev", "default"],
          httpPort: 3000,
        },
      ],
    }),
  };
}

test.each([
  "compose",
  "native",
] as const)("the %s starter maps its literal route and root bind but preserves every blocker", (backend) => {
  const source = starter(backend);
  const result = mapLegacyNativeImport(source);
  expect(result.candidate).toBeUndefined();
  expect(result.report.adoption).toBe("not_performed");
  expect(JSON.stringify(result)).not.toContain(CANARY);
  const row = (pointer: string) =>
    result.report.fields.find((item) => item.pointer === pointer);
  expect(row("/services/app/labels")).toMatchObject({
    status: "normalized",
    target: "/routes/http/app",
  });
  expect(row("/open/prefer")?.target).toBe("/open");
  expect(row("/services/app/volumes/0")?.target).toBe("/services/app/mounts");
  for (const pointer of ["/internal", "/logs"]) {
    expect(row(pointer)?.code).toBe("native_application_pending");
  }
  if (backend === "native") {
    expect(row("/networks")?.code).toBe("isolated_ingress_unsupported");
    expect(row("/services/app/healthcheck")?.code).toBe(
      "http_probe_contract_unsupported"
    );
    expect(
      row("/services/app/healthcheck/x-hack-http/start_period_ms")
    ).toMatchObject({
      status: "refused",
      code: "http_probe_contract_unsupported",
    });
    expect(row("/networks/hack-dev/x-hack-isolated")).toMatchObject({
      status: "refused",
      code: "isolated_ingress_unsupported",
    });
    expect(
      result.report.fields.some((item) => item.code === "unsupported_field")
    ).toBe(false);
  } else {
    expect(
      result.report.fields.filter((item) => item.status === "refused")
    ).toHaveLength(2);
  }
  expect(mapLegacyNativeRetainedRouting(source).candidate).toBeUndefined();
  expect(mapLegacyNativeRetainedSourceBind(source).candidate).toBeUndefined();
});

test("an edited probe keeps its unknown key and source location", () => {
  const source = starter("native");
  const composeText = source.composeText.replace(
    "x-hack-http:",
    "x-hack-http:\n        custom_probe: true"
  );
  const result = mapLegacyNativeImport({ ...source, composeText });
  expect(result.candidate).toBeUndefined();
  expect(
    result.report.fields.find(
      (item) =>
        item.pointer === "/services/app/healthcheck/x-hack-http/custom_probe"
    )
  ).toMatchObject({
    status: "refused",
    code: "unsupported_field",
    line:
      composeText
        .split("\n")
        .findIndex((line) => line.includes("custom_probe")) + 1,
  });
});

test("an edited probe never masks malformed settings or their locations", () => {
  const source = starter("native");
  for (const [from, to] of [
    ["path: /", "path:\n          custom: true"],
    ["port: 3000", "port: [3000]"],
    ["port: 3000", "port: bad"],
    ["retries: 60", "retries: 0"],
    ["start_period_ms: 120000", "start_period_ms: -1"],
  ] as const) {
    const composeText = source.composeText.replace(from, to);
    expect(composeText).not.toBe(source.composeText);
    const result = mapLegacyNativeImport({ ...source, composeText });
    expect(result.candidate).toBeUndefined();
    expect(
      result.report.fields.some(
        (item) => item.code === "http_probe_contract_unsupported"
      )
    ).toBe(false);
    if (to.includes("custom")) {
      expect(
        result.report.fields.find(
          (item) =>
            item.pointer === "/services/app/healthcheck/x-hack-http/path/custom"
        )
      ).toMatchObject({
        status: "refused",
        code: "unsupported_field",
        line:
          composeText
            .split("\n")
            .findIndex((line) => line.includes("custom: true")) + 1,
      });
    }
  }
  const empty = source.composeText.replace(
    /x-hack-http:\n(?: {8}[^\n]+\n)+/,
    "x-hack-http: {}\n"
  );
  expect(empty).not.toBe(source.composeText);
  const result = mapLegacyNativeImport({ ...source, composeText: empty });
  expect(result.candidate).toBeUndefined();
  expect(
    result.report.fields.find(
      (item) => item.pointer === "/services/app/healthcheck"
    )?.code
  ).toBe("dependency_or_health_contract_unsupported");
});

test.each([
  "123",
  "0xff",
  "gy",
])("a checkout preserves only OAuth aliases the router can use (%s)", (tld) => {
  const source = starter("compose");
  const configText = JSON.stringify({
    name: "starter",
    dev_host: "starter.hack.local",
    oauth: { enabled: true, tld },
    open: { prefer: "alias" },
  });
  const composeText = source.composeText.replace(
    "starter.hack.local",
    `starter.hack.local, starter.hack.${tld}`
  );
  const result = mapLegacyNativeImport({ configText, composeText });
  expect(result.report.complete).toBe(tld === "gy");
  if (tld === "gy") {
    expect(result.candidate).toMatchObject({
      oauth: { enabled: true, tld },
      open: { prefer: "alias" },
    });
  } else {
    expect(result.candidate).toBeUndefined();
  }
});

test("a supported checkout route preserves port, host, open preference and write access", () => {
  const { composeText } = starter("compose");
  const configText = JSON.stringify({
    name: "starter",
    dev_host: "starter.hack.local",
    open: { prefer: "dev" },
  });
  const result = mapLegacyNativeImport({ configText, composeText });
  expect(result.report.complete).toBe(true);
  expect(result.candidate).toMatchObject({
    name: "starter",
    dev_host: "starter.hack.local",
    open: { prefer: "dev" },
    routes: {
      http: { app: { service: "app", port: 3000, hostname: "project" } },
    },
    services: {
      app: { mounts: [{ source: ".", target: "/app", access: "read-write" }] },
    },
  });
  for (const [from, to] of [
    ["..:/app", "../missing:/app"],
    ["..:/app", "..:/app:ro"],
    ["caddy.tls: internal", "caddy.tls: external"],
    ["starter.hack.local", "changed.hack.local"],
    ["external: true", "external: true\n    custom_option: true"],
    ["external: true", "external: true\n    x-hack-isolated: true"],
    ["external: true", "external: true\n    x-hack-isolated: false"],
    ["external: true", "external: true\n    x-hack-isolated: invalid"],
  ] as const) {
    const edited = composeText.replace(from, to);
    expect(edited).not.toBe(composeText);
    const changed = mapLegacyNativeImport({ configText, composeText: edited });
    expect(changed.report.complete).toBe(false);
    expect(changed.candidate).toBeUndefined();
  }
});
function fixture() {
  return {
    config: {
      name: "fixture",
      dev_host: "original.hack.local",
      oauth: { enabled: true, tld: "gy" },
      open: { prefer: "alias" },
      worktree: { auto_branch: false },
    },
    compose: {
      name: "fixture",
      networks: { "hack-dev": { external: true } },
      services: {
        web: {
          image: CANARY,
          networks: ["hack-dev", "default"],
          labels: {
            caddy: "original.hack.local,original.hack.gy",
            "caddy.reverse_proxy": "{{upstreams 3000}}",
            "caddy.tls": "internal",
          },
        },
        db: { image: "db:1", volumes: ["data:/data"] },
      },
      volumes: { data: {} },
    },
  };
}
function inputs(config: unknown, compose: unknown) {
  return {
    configText: JSON.stringify(config),
    composeText: JSON.stringify(compose),
  };
}
test("retained route and source-bind planners keep their separate positive families", () => {
  const { config, compose } = fixture();
  const routed = inputs(config, compose);
  expect(
    planLegacyComposeRetainedRoutingAdoption(routed).intent?.routing
  ).toBeDefined();
  expect(planLegacyComposeSourceBindAdoption(routed).intent).toBeUndefined();
  expect(mapLegacyNativeRetainedSourceBind(routed).candidate).toBeUndefined();
  const bound = inputs(
    { name: "fixture", worktree: { auto_branch: false } },
    {
      name: "fixture",
      services: {
        db: {
          image: "db:1",
          volumes: [
            "data:/data",
            {
              type: "bind",
              source: "../src",
              target: "/work",
              read_only: true,
              bind: { create_host_path: false },
            },
          ],
        },
      },
      volumes: { data: {} },
    }
  );
  expect(mapLegacyNativeRetainedSourceBind(bound).candidate).toBeDefined();
  expect(planLegacyComposeSourceBindAdoption(bound).intent).toMatchObject({
    sourceBinds: [
      { service: "db", source: "src", target: "/work", readOnly: true },
    ],
  });
  expect(
    planLegacyComposeRetainedRoutingAdoption(bound).intent
  ).toBeUndefined();
  expect(mapLegacyNativeRetainedRouting(bound).candidate).toBeUndefined();
});
test("a routed source with a directory bind cannot collapse into either retained family", () => {
  const { config, compose } = fixture();
  const mixed = inputs(config, {
    ...compose,
    services: {
      ...compose.services,
      db: {
        ...compose.services.db,
        volumes: [
          ...compose.services.db.volumes,
          {
            type: "bind",
            source: "../src",
            target: "/work",
            read_only: true,
            bind: { create_host_path: false },
          },
        ],
      },
    },
  });
  for (const planned of [
    planLegacyComposeRetainedRoutingAdoption(mixed),
    planLegacyComposeSourceBindAdoption(mixed),
  ]) {
    expect(planned.report.supported).toBe(false);
    expect(planned.intent).toBeUndefined();
  }
});
test("v14 preserves the literal legacy host, existing alias, open preference and named storage without changing old families", () => {
  const { config, compose } = fixture();
  const source = inputs(config, compose);
  const before = JSON.stringify({ config, compose });
  const mapped = mapLegacyNativeRetainedRouting(source);
  const planned = planLegacyComposeRetainedRoutingAdoption(source);
  expect(mapped.report.complete).toBe(true);
  expect(mapped.candidate).toMatchObject({
    dev_host: "original.hack.local",
    oauth: { enabled: true, tld: "gy" },
    routes: {
      http: { web: { service: "web", port: 3000, hostname: "project" } },
    },
    open: { prefer: "alias" },
    storage: { data: { kind: "persistent", scope: "worktree" } },
  });
  expect(planned.report.supported).toBe(true);
  expect(planned.intent?.routing?.openOrigin).toBe("https://original.hack.gy");
  expect(planned.intent?.volumes).toEqual([
    { name: "fixture_data", storage: "data" },
  ]);
  expect(planned.intent?.ownedNetwork).toBeUndefined();
  expect(JSON.stringify({ config, compose })).toBe(before);
  for (const older of [
    mapLegacyNativeImport(source),
    mapLegacyNativeStorageAdoption(source),
  ]) {
    expect(older.report.complete).toBe(false);
  }
  expect(planLegacyComposeAdoption(source).report.supported).toBe(false);
  expect(JSON.stringify(mapped)).not.toContain(CANARY);
  expect(JSON.stringify(planned)).not.toContain("original.hack");
  expect(Object.isFrozen(planned.intent?.routing?.routes[0]?.labels)).toBe(
    true
  );
});
test("custom existing hosts keep their exact primary origin without inventing an OAuth alias", () => {
  const { config, compose } = fixture();
  const selected = {
    ...config,
    dev_host: "app.example.test",
    open: { prefer: "auto" },
  };
  compose.services.web.labels.caddy = "app.example.test";
  const mapped = mapLegacyComposeRouting({ config: selected, compose });
  expect(mapped?.intent.aliasHost).toBeNull();
  expect(mapped?.intent.openOrigin).toBe("https://app.example.test");
  expect(mapped?.candidate.dev_host).toBe("app.example.test");
  expect(mapped?.candidate.routes).toEqual({
    http: { web: { service: "web", port: 3000, hostname: "project" } },
  });
  expect(
    mapLegacyComposeRouting({
      config: { ...selected, open: { prefer: "alias" } },
      compose,
    })
  ).toBeUndefined();
});
test("closed literal label-list syntax and one relative service route preserve paired hosts", () => {
  const { config, compose } = fixture();
  const selected = {
    ...compose,
    services: {
      ...compose.services,
      api: {
        image: "api:1",
        networks: ["default", "hack-dev"],
        labels: [
          "caddy=api.original.hack.local,api.original.hack.gy",
          "caddy.reverse_proxy={{upstreams http 8080}}",
          "caddy.tls=internal",
          "caddy_ingress_network=hack-dev",
        ],
      },
    },
  };
  expect(
    planLegacyComposeRetainedRoutingAdoption(inputs(config, selected)).intent
      ?.routing?.routes[0]
  ).toMatchObject({ service: "api", hostname: "api", port: 8080 });
});
test.each([
  { dev_host: "${PRIVATE}" },
  { dev_host: "UPPER.hack" },
  { dev_host: "https://original.hack.local" },
  { oauth: { enabled: true, tld: "../private" } },
  { oauth: { enabled: true, extra: CANARY } },
  { open: { prefer: "unknown" } },
  { open: { prefer: "dev", service: CANARY } },
  { domain: CANARY },
  { routes: { origin: CANARY } },
  { branch: CANARY },
])("unsupported config cannot mint a routing candidate: %j", (change) => {
  const { config, compose } = fixture();
  const result = mapLegacyNativeRetainedRouting(
    inputs({ ...config, ...change }, compose)
  );
  expect(result.report.complete).toBe(false);
  expect(result.candidate).toBeUndefined();
  expect(JSON.stringify(result)).not.toContain(CANARY);
});
test.each([
  { "caddy.tls": "external" },
  { caddy: "original.hack.local" },
  { caddy: "*.original.hack.local,original.hack.gy" },
  { caddy: "original.hack.local,original.hack.gy,extra.example.test" },
  { "caddy.reverse_proxy": "{{upstreams 0}}" },
  { "caddy.reverse_proxy": "{{upstreams 65536}}" },
  { "caddy.reverse_proxy": "http://foreign:3000" },
  { caddy_ingress_network: "foreign" },
  { caddy_1: CANARY },
  { private: CANARY },
])("unknown label or changed host/upstream refuses the full source: %j", (change) => {
  const { config, compose } = fixture();
  const selected = {
    ...compose,
    services: {
      ...compose.services,
      web: {
        ...compose.services.web,
        labels: { ...compose.services.web.labels, ...change },
      },
    },
  };
  expect(
    planLegacyComposeRetainedRoutingAdoption(inputs(config, selected)).intent
  ).toBeUndefined();
});
test.each([
  { networks: ["hack-dev"] },
  { networks: ["hack-dev", "default", "foreign"] },
  { networks: { "hack-dev": {}, default: {} } },
  { ports: ["3000:3000"] },
  { build: "." },
  { profiles: ["inactive"] },
  { healthcheck: { test: ["true"] } },
  { configs: [] },
  { secrets: [] },
  { volumes: ["./source:/app:ro"] },
])("unqualified capability intersections stay refused: %j", (change) => {
  const { config, compose } = fixture();
  const selected = {
    ...compose,
    services: {
      ...compose.services,
      web: { ...compose.services.web, ...change },
    },
  };
  const result = planLegacyComposeRetainedRoutingAdoption(
    inputs(config, selected)
  );
  expect(result.report.supported).toBe(false);
  expect(result.intent).toBeUndefined();
});
test("extra inactive fields, duplicate host ownership and external network options never disappear from refusal", () => {
  const { config, compose } = fixture();
  for (const selected of [
    {
      ...compose,
      networks: { "hack-dev": { external: true, name: "foreign" } },
    },
    {
      ...compose,
      services: { ...compose.services, other: { ...compose.services.web } },
    },
    { ...compose, "x-private": CANARY },
    {
      ...compose,
      services: {
        ...compose.services,
        db: { ...compose.services.db, network_mode: "host" },
      },
    },
  ]) {
    expect(
      planLegacyComposeRetainedRoutingAdoption(inputs(config, selected)).intent
    ).toBeUndefined();
  }
});
test("the compiler apex sentinel cannot stand in for a literal project prefix", () => {
  const { config, compose } = fixture();
  const prefixed = {
    ...compose.services.web,
    labels: {
      ...compose.services.web.labels,
      caddy: "project.original.hack.local,project.original.hack.gy",
    },
  };
  for (const services of [
    { ...compose.services, web: prefixed },
    { ...compose.services, prefixed },
  ]) {
    const source = inputs(config, { ...compose, services });
    expect(mapLegacyNativeRetainedRouting(source).report.complete).toBe(false);
    expect(
      planLegacyComposeRetainedRoutingAdoption(source).intent
    ).toBeUndefined();
  }
});
test("an explicit routing mapper never upgrades a non-routing source", () => {
  const source = inputs(
    { name: "fixture" },
    {
      name: "fixture",
      services: { db: { image: "db:1", volumes: ["data:/data"] } },
      volumes: { data: {} },
    }
  );
  expect(mapLegacyNativeStorageAdoption(source).report.complete).toBe(true);
  expect(mapLegacyNativeRetainedRouting(source).report.complete).toBe(false);
  expect(
    planLegacyComposeRetainedRoutingAdoption(source).intent
  ).toBeUndefined();
});
test("private non-enumerable preparation bytes reach the exact routing mapper", () => {
  const { config, compose } = fixture();
  const source = inputs(config, compose);
  const privateSource = Object.defineProperties(
    {},
    {
      configText: { value: source.configText },
      composeText: { value: source.composeText },
    }
  ) as typeof source;
  expect(Object.keys(privateSource)).toEqual([]);
  expect(mapLegacyNativeRetainedRouting(privateSource).candidate).toEqual(
    mapLegacyNativeRetainedRouting(source).candidate
  );
  expect(
    planLegacyComposeRetainedRoutingAdoption(privateSource).intent
  ).toEqual(planLegacyComposeRetainedRoutingAdoption(source).intent);
});

// Bytes the retained-routing mapper produced before HACK-2854, as saved in a
// prepared generation's candidate.json. The fold must reproduce them exactly
// so a generation prepared by an earlier CLI keeps matching.
const SAVED_BEFORE_HACK_2854 = [
  '{"schema_version":1,"name":"fixture","worktree":{"auto_branch":false,"inherit_local":false},"services":{"db":{"image":"db:1","mounts":[{"storage":"data","target":"/data","access":"read-write"}]},"web":{"image":"web:1"}},"routes":{"origin":"https://original.hack.local","aliases":{"oauth":{"origin":"https://original.hack.gy"}},"oauth_alias":"oauth","http":{"web":{"service":"web","port":3000,"hostname":"project"}}},"open":{"prefer":"alias"},"storage":{"data":{"kind":"persistent","scope":"worktree"}}}',
  '{"schema_version":1,"name":"fixture","worktree":{"auto_branch":false},"services":{"db":{"image":"db:1","mounts":[{"storage":"data","target":"/data","access":"read-write"}]},"web":{"image":"web:1"}},"routes":{"origin":"https://original.hack","http":{"web":{"service":"web","port":3000,"hostname":"project"}}},"open":{"prefer":"auto"},"storage":{"data":{"kind":"persistent","scope":"worktree"}}}',
  '{"schema_version":1,"name":"fixture","services":{"db":{"image":"db:1","mounts":[{"storage":"data","target":"/data","access":"read-write"}]},"web":{"image":"web:1"}},"routes":{"origin":"https://app.example.test","http":{"web":{"service":"web","port":3000,"hostname":"project"}}},"open":{"prefer":"dev"},"storage":{"data":{"kind":"persistent","scope":"worktree"}}}',
];
test("the folded shape reproduces candidates saved before dev_host and oauth kept their own keys", () => {
  const cases = [
    [
      {
        name: "fixture",
        dev_host: "original.hack.local",
        oauth: { enabled: true },
        open: { prefer: "alias" },
        worktree: { auto_branch: false, inherit_local: false },
      },
      "original.hack.local,original.hack.gy",
    ],
    [
      {
        name: "fixture",
        dev_host: "original.hack",
        oauth: { enabled: false, tld: "dev" },
        worktree: { auto_branch: false },
      },
      "original.hack",
    ],
    [
      {
        name: "fixture",
        dev_host: "app.example.test",
        open: { prefer: "dev" },
      },
      "app.example.test",
    ],
  ] as const;
  cases.forEach(([config, caddy], index) => {
    const compose = {
      name: "fixture",
      networks: { "hack-dev": { external: true } },
      services: {
        db: { image: "db:1", volumes: ["data:/data"] },
        web: {
          image: "web:1",
          networks: ["default", "hack-dev"],
          labels: {
            caddy,
            "caddy.reverse_proxy": "{{upstreams 3000}}",
            "caddy.tls": "internal",
          },
        },
      },
      volumes: { data: {} },
    };
    const candidate = mapLegacyNativeRetainedRouting(
      inputs(config, compose)
    ).candidate;
    const saved = SAVED_BEFORE_HACK_2854[index];
    if (!(candidate && saved)) {
      throw new Error("expected a retained-routing candidate");
    }
    expect(JSON.stringify(legacyFoldedRoutingCandidate(candidate))).toBe(saved);
    expect(JSON.stringify(candidate)).not.toBe(saved);
  });
  expect(
    legacyFoldedRoutingCandidate({ routes: { origin: "https://a.hack" } })
  ).toBeUndefined();
});

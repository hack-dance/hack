import { afterEach, beforeEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  stat,
  writeFile,
} from "node:fs/promises";
import { createServer, type Server, type ServerResponse } from "node:http";
import type { Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createNativeComposeEngineAdmissions } from "../src/lib/native-compose-engine-identity.ts";
import {
  createNativeComposeEngineReads,
  NATIVE_COMPOSE_API_VERSION_QUERY,
  NATIVE_COMPOSE_ID_LIST_FORMAT,
  NATIVE_COMPOSE_INGRESS_FORMATS,
  NATIVE_COMPOSE_OWNERSHIP_FORMATS,
  NATIVE_COMPOSE_PROXY_ROUTE_FORMAT,
  NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT,
  planNativeComposeEngineRead,
} from "../src/lib/native-compose-engine-reads.ts";
import { observeNativeComposeIngress } from "../src/lib/native-compose-ingress.ts";
import {
  createNativeComposeProbe,
  NativeComposeOwnershipError,
  nativeComposeProbeFailure,
} from "../src/lib/native-compose-ownership.ts";
import { nativeComposeReadTimeout } from "../src/lib/native-compose-read-timeout.ts";
import { nativeComposeStorageIdentityProbe } from "../src/lib/native-compose-storage-witness-docker-identity.ts";
import { restoreEnv } from "./helpers/env.ts";

const ENGINE = "synthetic-engine";
const A = "a".repeat(64);
const B = "b".repeat(64);
const NETWORK = "1".repeat(64);
const OWNERSHIP = NATIVE_COMPOSE_OWNERSHIP_FORMATS;
const INGRESS = NATIVE_COMPOSE_INGRESS_FORMATS;
const ALL_IDS = [
  "container",
  "ls",
  "--all",
  "--no-trunc",
  "--format",
  NATIVE_COMPOSE_ID_LIST_FORMAT,
];

function plan(args: readonly string[]) {
  const planned = planNativeComposeEngineRead(args);
  if (planned === null) {
    throw new Error("missing plan");
  }
  return planned;
}
function rows(output: string): unknown[] {
  return output
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
}
function inspected(change: Record<string, unknown> = {}) {
  return {
    Id: A,
    Name: "/project-web-1",
    Created: "2026-12-01T10:00:00Z",
    Config: { Labels: { "com.docker.compose.project": "project" } },
    State: { Status: "running", Running: true, ExitCode: 0 },
    NetworkSettings: {
      Networks: { "hack-dev": { NetworkID: NETWORK, IPAddress: "172.18.0.5" } },
    },
    ...change,
  };
}

test("each routing and ownership read is planned as the requests the Docker CLI sends", () => {
  const filter = "label=com.docker.compose.project=hack-dev-proxy";
  const service = "label=com.docker.compose.service=caddy";
  const filters = encodeURIComponent(
    JSON.stringify({
      label: { [filter.slice(6)]: true, [service.slice(6)]: true },
    })
  );
  expect(
    [
      ALL_IDS,
      [
        "container",
        "ls",
        "--all",
        "--no-trunc",
        "--format",
        OWNERSHIP.container.list,
      ],
      [
        "container",
        "ls",
        "--no-trunc",
        "--filter",
        filter,
        "--filter",
        service,
        "--format",
        NATIVE_COMPOSE_ID_LIST_FORMAT,
      ],
      ["volume", "ls", "--format", OWNERSHIP.volume.list],
      ["network", "ls", "--no-trunc", "--format", OWNERSHIP.network.list],
      ["container", "inspect", "--format", INGRESS.proxy, A],
      ["container", "inspect", "--format", INGRESS.proxyBirth, A],
      [
        "container",
        "inspect",
        "--format",
        NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT,
        A,
        B,
      ],
      [
        "container",
        "inspect",
        "--format",
        NATIVE_COMPOSE_PROXY_ROUTE_FORMAT,
        B,
        A,
      ],
      ["container", "inspect", "--format", OWNERSHIP.container.inspect, A],
      ["network", "inspect", "--format", INGRESS.network, "hack-dev"],
      ["network", "inspect", "--format", INGRESS.networkBirth, "hack-dev"],
      ["network", "inspect", "--format", OWNERSHIP.network.inspect, NETWORK],
      [
        "volume",
        "inspect",
        "--format",
        OWNERSHIP.volume.inspect,
        "project_data",
      ],
    ].map((args) => plan(args).paths)
  ).toEqual([
    ["/containers/json?all=1"],
    ["/containers/json?all=1"],
    [`/containers/json?filters=${filters}`],
    ["/volumes"],
    ["/networks"],
    [`/containers/${A}/json`],
    [`/containers/${A}/json`],
    [`/containers/${A}/json`, `/containers/${B}/json`],
    [`/containers/${B}/json`, `/containers/${A}/json`],
    [`/containers/${A}/json`],
    ["/networks/hack-dev"],
    ["/networks/hack-dev"],
    [`/networks/${NETWORK}`],
    ["/volumes/project_data"],
  ]);
});

test("every other argument list has no plan and keeps the Docker CLI", () => {
  for (const args of [
    [],
    ["info", "--format", "{{json .ID}}"],
    ["exec", A, "true"],
    ["compose", "ls"],
    // Another template, or a recognized template on another kind.
    ["container", "ls", "--all", "--no-trunc", "--format", "{{.ID}}"],
    ["container", "inspect", "--format", "{{json .}}", A],
    ["network", "inspect", "--format", INGRESS.proxy, "hack-dev"],
    ["volume", "ls", "--format", OWNERSHIP.network.list],
    ["network", "ls", "--format", OWNERSHIP.network.list],
    // Flags the callers never send, or in another order.
    ["container", "ls", "--all", "--format", NATIVE_COMPOSE_ID_LIST_FORMAT],
    [
      "container",
      "ls",
      "--no-trunc",
      "--all",
      "--format",
      NATIVE_COMPOSE_ID_LIST_FORMAT,
    ],
    [...ALL_IDS, "--size"],
    [
      "container",
      "ls",
      "--no-trunc",
      "--filter",
      "name=web",
      "--format",
      NATIVE_COMPOSE_ID_LIST_FORMAT,
    ],
    [
      "container",
      "ls",
      "--no-trunc",
      "--filter",
      "label=a b=c",
      "--format",
      NATIVE_COMPOSE_ID_LIST_FORMAT,
    ],
    [
      "container",
      "ls",
      "--no-trunc",
      "--filter",
      "--format",
      NATIVE_COMPOSE_ID_LIST_FORMAT,
    ],
    [
      "volume",
      "ls",
      "--filter",
      "dangling=true",
      "--format",
      OWNERSHIP.volume.list,
    ],
    // References that are not whole IDs or plain names, and none at all.
    ["container", "inspect", "--format", INGRESS.proxy],
    ["container", "inspect", "--format", INGRESS.proxy, A.slice(0, 12)],
    ["container", "inspect", "--format", INGRESS.proxy, "project-web-1"],
    ["container", "inspect", "--format", INGRESS.proxy, A, "--size"],
    ["network", "inspect", "--format", INGRESS.network, "../containers/json"],
    [
      "network",
      "inspect",
      "--format",
      INGRESS.network,
      "hack-dev?verbose=true",
    ],
    ["volume", "inspect", "--format", OWNERSHIP.volume.inspect, "-f"],
    [
      "container",
      "inspect",
      "--format",
      INGRESS.proxy,
      ...new Array(257).fill(A),
    ],
    // Names of inherited object members are not kinds.
    ["constructor", "inspect", "--format", INGRESS.proxy, A],
    ["__proto__", "ls", "--format", OWNERSHIP.volume.list],
    ["container", "top", A],
  ]) {
    expect({ args, plan: planNativeComposeEngineRead(args) }).toEqual({
      args,
      plan: null,
    });
  }
});

test("inspect rows are the decoded response under the CLI's raw template rules", () => {
  const render = (format: string, value: unknown) =>
    rows(plan(["container", "inspect", "--format", format, A]).render([value]));
  // An absent label is null, an absent or empty endpoint is null.
  expect(render(INGRESS.proxy, inspected())).toEqual([
    {
      id: A,
      project: "project",
      service: null,
      running: true,
      network: NETWORK,
      ip: "172.18.0.5",
    },
  ]);
  for (const Networks of [{}, { "hack-dev": {} }, { "hack-dev": null }]) {
    expect(
      render(INGRESS.proxyBirth, inspected({ NetworkSettings: { Networks } }))
    ).toEqual([
      {
        id: A,
        project: "project",
        service: null,
        running: true,
        network: null,
        ip: null,
        created: "2026-12-01T10:00:00Z",
      },
    ]);
  }
  // Health: absent and null are null; a present check gives its status.
  const owned = (State: Record<string, unknown>) =>
    render(OWNERSHIP.container.inspect, inspected({ State }));
  const base = { Status: "exited", Running: false, ExitCode: 137 };
  expect(owned(base)).toEqual([
    {
      id: A,
      name: "/project-web-1",
      project: "project",
      version: null,
      instance: null,
      owner: null,
      generation: null,
      service: null,
      oneoff: null,
      state: "exited",
      exitCode: 137,
      health: null,
      networks: { "hack-dev": { NetworkID: NETWORK, IPAddress: "172.18.0.5" } },
    },
  ]);
  expect(owned({ ...base, Health: null })).toMatchObject([{ health: null }]);
  expect(owned({ ...base, Health: { Status: "healthy" } })).toMatchObject([
    { health: "healthy" },
  ]);
  // Site labels: the root keys only, in byte order of the keys, then null.
  expect(
    render(
      NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT,
      inspected({
        Config: {
          Labels: {
            caddy_é: "two-byte key",
            caddy_1: "second",
            caddy: "first",
            "caddy_1.reverse_proxy": "directive",
            caddy_ingress_network: "hack-dev",
            caddy_: "six bytes",
            caddyx: "no underscore",
            "io.hack.native-config.owner": "token",
          },
        },
      })
    )
  ).toEqual([
    {
      id: A,
      project: null,
      owner: "token",
      instance: null,
      generation: null,
      sites: ["first", "second", "two-byte key", null],
    },
  ]);
});

test("a response the CLI's template fails on is refused, never rendered with a default", () => {
  const container = (format: string, value: unknown) => () =>
    plan(["container", "inspect", "--format", format, A]).render([value]);
  for (const format of [
    INGRESS.proxy,
    NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT,
    NATIVE_COMPOSE_PROXY_ROUTE_FORMAT,
    OWNERSHIP.container.inspect,
  ]) {
    for (const value of [
      null,
      [],
      "text",
      inspected({ Id: undefined }),
      inspected({ Config: null }),
      inspected({ Config: {} }),
      inspected({ Config: { Labels: null } }),
      inspected({ Config: { Labels: [] } }),
      // The route inventory template reads labels only.
      ...(format === NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT
        ? []
        : [inspected({ State: null }), inspected({ NetworkSettings: {} })]),
    ]) {
      expect(container(format, JSON.parse(JSON.stringify(value)))).toThrow();
    }
  }
  expect(
    container(INGRESS.proxy, inspected({ NetworkSettings: { Networks: null } }))
  ).toThrow();
  expect(
    container(
      INGRESS.proxy,
      inspected({
        NetworkSettings: { Networks: { "hack-dev": { IPAddress: "" } } },
      })
    )
  ).toThrow();
  expect(container(INGRESS.proxy, inspected({ State: {} }))).toThrow();
  expect(
    container(
      OWNERSHIP.container.inspect,
      inspected({ State: { Status: "x" } })
    )
  ).toThrow();
  expect(
    container(
      OWNERSHIP.container.inspect,
      inspected({ State: { Status: "x", ExitCode: 0, Health: "text" } })
    )
  ).toThrow();
  const network = (value: unknown) => () =>
    plan([
      "network",
      "inspect",
      "--format",
      OWNERSHIP.network.inspect,
      NETWORK,
    ]).render([value]);
  const full = {
    Id: NETWORK,
    Name: "project_default",
    Labels: {},
    Driver: "bridge",
    Internal: false,
    Containers: {},
  };
  expect(rows(network(full)())).toEqual([
    {
      id: NETWORK,
      name: "project_default",
      project: null,
      version: null,
      instance: null,
      owner: null,
      driver: "bridge",
      internal: false,
      containers: {},
    },
  ]);
  for (const key of Object.keys(full)) {
    expect(network({ ...full, [key]: undefined })).toThrow();
  }
  expect(network({ ...full, Labels: null })).toThrow();
});

test("list rows and the volume inspect follow the CLI's typed rules", () => {
  expect(
    rows(
      plan([
        "container",
        "ls",
        "--all",
        "--no-trunc",
        "--format",
        OWNERSHIP.container.list,
      ]).render([
        [
          {
            Id: A,
            Names: ["/web", "/other/alias"],
            Labels: { "com.docker.compose.project": "p" },
          },
          { Id: B, Names: null, Labels: null },
        ],
      ])
    )
  ).toEqual([
    { id: A, name: "web,other/alias", project: "p" },
    { id: B, name: "", project: "" },
  ]);
  expect(plan(ALL_IDS).render([[{ Id: A }, { Id: B }]])).toBe(
    `"${A}"\n"${B}"\n`
  );
  expect(plan(ALL_IDS).render([null])).toBe("");
  expect(
    rows(
      plan(["volume", "ls", "--format", OWNERSHIP.volume.list]).render([
        { Volumes: [{ Name: "data", Labels: null }], Warnings: null },
      ])
    )
  ).toEqual([{ id: "data", name: "data", project: "" }]);
  expect(
    plan(["volume", "ls", "--format", OWNERSHIP.volume.list]).render([
      { Volumes: null },
    ])
  ).toBe("");
  expect(
    rows(
      plan([
        "network",
        "ls",
        "--no-trunc",
        "--format",
        OWNERSHIP.network.list,
      ]).render([[{ Id: NETWORK, Name: "bridge", Labels: {} }]])
    )
  ).toEqual([{ id: NETWORK, name: "bridge", project: "" }]);
  expect(
    rows(
      plan([
        "volume",
        "inspect",
        "--format",
        OWNERSHIP.volume.inspect,
        "data",
      ]).render([{ Name: "data", Labels: null }])
    )
  ).toEqual([
    {
      id: "data",
      name: "data",
      project: "",
      version: "",
      instance: "",
      owner: "",
      storage: "",
      createdAt: "",
    },
  ]);
  for (const render of [
    () => plan(ALL_IDS).render([{}]),
    () => plan(ALL_IDS).render([[{ Id: 7 }]]),
    () => plan(ALL_IDS).render([[null]]),
    () =>
      plan([
        "container",
        "ls",
        "--all",
        "--no-trunc",
        "--format",
        OWNERSHIP.container.list,
      ]).render([[{ Id: A, Names: ["web"], Labels: {} }]]),
    () =>
      plan([
        "container",
        "ls",
        "--all",
        "--no-trunc",
        "--format",
        OWNERSHIP.container.list,
      ]).render([
        [{ Id: A, Names: [], Labels: { "com.docker.compose.project": 1 } }],
      ]),
    () =>
      plan(["volume", "ls", "--format", OWNERSHIP.volume.list]).render([[]]),
    () =>
      plan([
        "volume",
        "inspect",
        "--format",
        OWNERSHIP.volume.inspect,
        "data",
      ]).render([{ Labels: {} }]),
  ]) {
    expect(render).toThrow();
  }
});

type Get = (path: string) => Promise<{ value: unknown; bytes: number }>;
function fakeReads(reader: (() => { key: string; get: Get } | null) | null) {
  const commands: (readonly string[])[] = [];
  const paths: string[] = [];
  let version: () => Promise<string> = () => Promise.resolve('"1.47"\n');
  const reads = createNativeComposeEngineReads({
    reader: () => {
      const bound = reader?.() ?? null;
      return bound === null
        ? null
        : {
            key: bound.key,
            get: (path) => {
              paths.push(path);
              return bound.get(path);
            },
          };
    },
  });
  return {
    commands,
    paths,
    setVersion: (next: () => Promise<string>) => {
      version = next;
    },
    read: (args: readonly string[]) =>
      reads({
        plan: plan(args),
        cli: (command) => {
          commands.push(command);
          return version();
        },
        environment: {},
        timeoutMs: 5000,
      }),
  };
}
const listed: Get = () => Promise.resolve({ value: [{ Id: A }], bytes: 1 });

test("a selection this command does not trust keeps the CLI without running anything", async () => {
  const fake = fakeReads(null);
  expect(await fake.read(ALL_IDS)).toBeUndefined();
  expect({ commands: fake.commands, paths: fake.paths }).toEqual({
    commands: [],
    paths: [],
  });
});

test("a trusted binding reads its API version once and sends versioned requests in order", async () => {
  let key = "first";
  const responses: unknown[] = [];
  const fake = fakeReads(() => ({
    key,
    get: () =>
      Promise.resolve({ value: responses.shift() ?? [{ Id: A }], bytes: 1 }),
  }));
  expect(await fake.read(ALL_IDS)).toBe(`"${A}"\n`);
  responses.push(inspected(), inspected({ Id: B }));
  expect(
    rows(
      (await fake.read([
        "container",
        "inspect",
        "--format",
        INGRESS.proxy,
        A,
        B,
      ])) ?? ""
    )
  ).toMatchObject([{ id: A }, { id: B }]);
  // One version read per binding, however many reads follow.
  expect(fake.commands).toEqual([NATIVE_COMPOSE_API_VERSION_QUERY]);
  expect(fake.paths).toEqual([
    "/v1.47/containers/json?all=1",
    `/v1.47/containers/${A}/json`,
    `/v1.47/containers/${B}/json`,
  ]);
  // Another binding is another engine socket: its version is read again.
  key = "second";
  fake.setVersion(() => Promise.resolve('"1.52"\n'));
  expect(await fake.read(ALL_IDS)).toBe(`"${A}"\n`);
  expect(fake.commands).toHaveLength(2);
  expect(fake.paths.at(-1)).toBe("/v1.52/containers/json?all=1");
});

test("a binding whose version read fails keeps the CLI and is not asked again", async () => {
  for (const version of [
    () => Promise.reject(new Error("version failed")),
    () => Promise.resolve("not json"),
    () => Promise.resolve('"latest"\n'),
    () => Promise.resolve('"1.47/../.."\n'),
    () => Promise.resolve("1.47\n"),
    () => Promise.resolve('{"version":"1.47"}\n'),
  ]) {
    const fake = fakeReads(() => ({ key: "binding", get: listed }));
    fake.setVersion(version);
    expect(await fake.read(ALL_IDS)).toBeUndefined();
    fake.setVersion(() => Promise.resolve('"1.47"\n'));
    expect(await fake.read(ALL_IDS)).toBeUndefined();
    expect({ commands: fake.commands.length, paths: fake.paths }).toEqual({
      commands: 1,
      paths: [],
    });
  }
});

test("a failed request or an unrenderable response rejects without a CLI fallback", async () => {
  const failing = fakeReads(() => ({
    key: "binding",
    get: () => Promise.reject(new Error("engine refused")),
  }));
  await expect(failing.read(ALL_IDS)).rejects.toThrow();
  const malformed = fakeReads(() => ({
    key: "binding",
    get: () => Promise.resolve({ value: { not: "a list" }, bytes: 1 }),
  }));
  await expect(malformed.read(ALL_IDS)).rejects.toThrow();
  // A multi-object inspect stops at its first failed request.
  let sent = 0;
  const partial = fakeReads(() => ({
    key: "binding",
    get: () =>
      sent++ === 0
        ? Promise.resolve({ value: inspected(), bytes: 1 })
        : Promise.reject(new Error("gone")),
  }));
  await expect(
    partial.read(["container", "inspect", "--format", INGRESS.proxy, A, B, A])
  ).rejects.toThrow();
  expect(sent).toBe(2);
  for (const fake of [failing, malformed, partial]) {
    expect(fake.commands).toEqual([NATIVE_COMPOSE_API_VERSION_QUERY]);
  }
});

// Real Unix engine, the real probe and a recording `docker` executable.
const KEYS = [
  "PATH",
  "HOME",
  "DOCKER_HOST",
  "DOCKER_CONTEXT",
  "DOCKER_CONFIG",
  "DOCKER_TLS",
  "DOCKER_TLS_VERIFY",
  "DOCKER_CUSTOM_HEADERS",
  "DOCKER_CERT_PATH",
  "DOCKER_API_VERSION",
] as const;
let root: string;
let socket: string;
let before: (string | undefined)[];
let requests: string[];
let respond: (path: string, res: ServerResponse) => void;
let server: Server;
let peers: Set<Socket>;
const PROXY_ROW = {
  Id: A,
  Config: {
    Labels: {
      "com.docker.compose.project": "hack-dev-proxy",
      "com.docker.compose.service": "caddy",
    },
  },
  State: { Running: true },
  NetworkSettings: {
    Networks: { "hack-dev": { NetworkID: NETWORK, IPAddress: "172.29.0.2" } },
  },
};
function engine(path: string, res: ServerResponse): void {
  const send = (value: unknown) => res.end(JSON.stringify(value));
  if (path === "/info") {
    send({ ID: ENGINE });
  } else if (path.startsWith("/v1.47/containers/json")) {
    send([{ Id: A }]);
  } else if (path === `/v1.47/containers/${A}/json`) {
    send(PROXY_ROW);
  } else if (path === "/v1.47/networks/hack-dev") {
    send({ Id: NETWORK, Name: "hack-dev" });
  } else {
    res.statusCode = 404;
    send({ message: "No such object" });
  }
}
/** A `docker` that records its arguments and answers the three CLI-only queries. */
async function docker(opts: { readonly info?: string } = {}): Promise<void> {
  const path = join(root, "docker");
  await writeFile(
    path,
    `#!${process.execPath}
import { appendFileSync } from "node:fs";
const args = process.argv.slice(2);
appendFileSync(${JSON.stringify(join(root, "commands"))}, JSON.stringify(args) + "\\n");
if (args[0] === "version") console.log(JSON.stringify("1.47"));
else if (args[0] === "info") console.log(JSON.stringify(${JSON.stringify(opts.info ?? ENGINE)}));
else if (args[0] === "network") console.log(JSON.stringify({ id: ${JSON.stringify(NETWORK)}, name: "hack-dev" }));
else if (args[1] === "ls") console.log(JSON.stringify("cli-row"));
else if (args[1] === "inspect") console.log(JSON.stringify({ id: ${JSON.stringify(A)}, project: "hack-dev-proxy", service: "caddy", running: true, network: ${JSON.stringify(NETWORK)}, ip: "172.29.0.2" }));
else process.exit(99);
`
  );
  await chmod(path, 0o700);
}
async function commands(): Promise<string[][]> {
  try {
    return (await readFile(join(root, "commands"), "utf8"))
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line));
  } catch {
    return [];
  }
}
/** Select the test engine through a named Docker context instead of DOCKER_HOST. */
async function selectByContext(host = `unix://${socket}`): Promise<void> {
  const config = join(root, "client");
  const id = createHash("sha256").update("synthetic").digest("hex");
  await mkdir(join(config, "contexts", "meta", id), { recursive: true });
  await writeFile(
    join(config, "contexts", "meta", id, "meta.json"),
    JSON.stringify({
      Name: "synthetic",
      Metadata: {},
      Endpoints: { docker: { Host: host, SkipTLSVerify: false } },
    })
  );
  await writeFile(
    join(config, "config.json"),
    JSON.stringify({ currentContext: "synthetic" })
  );
  restoreEnv("DOCKER_HOST", undefined);
}
beforeEach(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "engine-reads-")));
  socket = join(root, "engine.sock");
  requests = [];
  peers = new Set();
  respond = engine;
  server = createServer((req, res) => {
    requests.push(`${req.method} ${req.url}`);
    respond(req.url ?? "", res);
  });
  server.on("connection", (peer) => peers.add(peer));
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socket, resolve);
  });
  await docker();
  before = KEYS.map((key) => process.env[key]);
  for (const key of KEYS) {
    restoreEnv(key, undefined);
  }
  process.env.PATH = root;
  process.env.HOME = root;
  process.env.DOCKER_CONFIG = join(root, "client");
  process.env.DOCKER_HOST = `unix://${socket}`;
});
afterEach(async () => {
  for (const [index, key] of KEYS.entries()) {
    restoreEnv(key, before[index]);
  }
  for (const peer of peers) {
    peer.destroy();
  }
  await new Promise<void>((resolve) => server.close(() => resolve()));
  await rm(root, { recursive: true, force: true });
});
async function refusal(
  read: Promise<string>,
  code: NativeComposeOwnershipError["code"],
  failure: NonNullable<ReturnType<typeof nativeComposeProbeFailure>>
) {
  try {
    await read;
    throw new Error("unexpected read");
  } catch (error: unknown) {
    expect(error).toBeInstanceOf(NativeComposeOwnershipError);
    expect({
      code: (error as NativeComposeOwnershipError).code,
      failure: nativeComposeProbeFailure(error),
    }).toEqual({ code, failure });
    expect(String(error)).not.toContain(root);
  }
}

test("the probe sends a planned read to an explicit Unix engine and every other read to the CLI", async () => {
  const probe = createNativeComposeProbe({});
  expect(await probe(ALL_IDS)).toBe(`"${A}"\n`);
  expect(
    rows(
      await probe([
        "network",
        "inspect",
        "--format",
        INGRESS.network,
        "hack-dev",
      ])
    )
  ).toEqual([{ id: NETWORK, name: "hack-dev" }]);
  expect(await createNativeComposeProbe({})(ALL_IDS)).toBe(`"${A}"\n`);
  expect(requests).toEqual([
    "GET /v1.47/containers/json?all=1",
    "GET /v1.47/networks/hack-dev",
    "GET /v1.47/containers/json?all=1",
  ]);
  // The one CLI run is the version read; an unplanned read is a CLI run.
  expect(await commands()).toEqual([[...NATIVE_COMPOSE_API_VERSION_QUERY]]);
  const unplanned = [
    "container",
    "ls",
    "--all",
    "--no-trunc",
    "--format",
    "{{json .Names}}",
  ];
  expect(await probe(unplanned)).toBe('"cli-row"\n');
  expect(await commands()).toEqual([
    [...NATIVE_COMPOSE_API_VERSION_QUERY],
    unplanned,
  ]);
  expect(requests).toHaveLength(3);
});

test("a direct read fails as the CLI child would, and never falls back to it", async () => {
  const probe = createNativeComposeProbe({});
  await refusal(
    probe(["container", "inspect", "--format", INGRESS.proxy, A, B]),
    "E_NATIVE_COMPOSE_PROBE",
    "child"
  );
  expect(requests).toEqual([
    `GET /v1.47/containers/${A}/json`,
    `GET /v1.47/containers/${B}/json`,
  ]);
  respond = (_path, res) => res.end("not json");
  await refusal(probe(ALL_IDS), "E_NATIVE_COMPOSE_PROBE", "child");
  respond = (_path, res) => res.end(JSON.stringify({ not: "a list" }));
  await refusal(probe(ALL_IDS), "E_NATIVE_COMPOSE_PROBE", "child");
  expect(await commands()).toEqual([[...NATIVE_COMPOSE_API_VERSION_QUERY]]);
});

test("a direct read keeps the probe's timeout and cancellation", async () => {
  const pending: ServerResponse[] = [];
  respond = (path, res) => {
    if (path.startsWith("/v1.47/containers/json")) {
      pending.push(res);
    } else {
      engine(path, res);
    }
  };
  // Read the version first, so that the short deadline covers the request only.
  await createNativeComposeProbe({})([
    "network",
    "inspect",
    "--format",
    INGRESS.network,
    "hack-dev",
  ]);
  await refusal(
    createNativeComposeProbe({ timeoutMs: 150 })(ALL_IDS),
    "E_NATIVE_COMPOSE_PROBE_TIMEOUT",
    "timeout"
  );
  const controller = new AbortController();
  const read = createNativeComposeProbe({ signal: controller.signal })(ALL_IDS);
  setTimeout(() => controller.abort(), 50);
  await refusal(read, "E_NATIVE_COMPOSE_PROBE_CANCELLED", "cancel");
  expect(pending).toHaveLength(2);
  expect(await commands()).toEqual([[...NATIVE_COMPOSE_API_VERSION_QUERY]]);
});

test("a direct container inspection can use most of the retry window but cannot spend the final reserve", async () => {
  // Warm the API version read before timing the Unix socket alone.
  await createNativeComposeProbe({})(ALL_IDS);
  const args = ["container", "inspect", "--format", INGRESS.proxy, A];
  const timeoutMs = 4200;
  // 2450 ms is past the old half-window cut. The second delayed response
  // would finish inside the full window but beyond the 2800 ms retry cut.
  for (const delay of [2450, 3500]) {
    let timer: ReturnType<typeof setTimeout> | undefined;
    respond = (path, res) => {
      timer = setTimeout(() => engine(path, res), delay);
      res.once("close", () => clearTimeout(timer));
    };
    const deadline = Date.now() + timeoutMs;
    try {
      const read = createNativeComposeProbe({
        timeoutMs,
        reserveTimeoutRetry: "container inspect",
        readiness: {
          deadline,
          clock: { now: Date.now, sleep: (ms) => Bun.sleep(ms) },
          attempt: 1,
        },
      })(args);
      if (delay === 2450) {
        expect(rows(await read)).toMatchObject([{ id: A, running: true }]);
      } else {
        const error = await read.catch((cause: unknown) => cause);
        expect(nativeComposeProbeFailure(error)).toBe("timeout");
        const detail = nativeComposeReadTimeout(error);
        expect(detail).toMatchObject({
          read: "container inspect",
          targets: [A.slice(0, 12)],
          target_count: 1,
          attempt: 1,
        });
        expect(detail?.remaining_ms).toBeGreaterThan(0);
      }
    } finally {
      clearTimeout(timer);
    }
  }
  expect(requests.slice(1)).toEqual(
    new Array(2).fill(`GET /v1.47/containers/${A}/json`)
  );
  expect(await commands()).toEqual([[...NATIVE_COMPOSE_API_VERSION_QUERY]]);
}, 15_000);

test("a Docker context selection reads directly only after its engine ID matched the CLI's", async () => {
  await selectByContext();
  const admissions = createNativeComposeEngineAdmissions({
    defaultSocketPath: join(root, "unused-default.sock"),
  });
  const reads = createNativeComposeEngineReads(admissions);
  const environment = { ...process.env };
  const cli = createNativeComposeProbe({});
  const read = () =>
    reads({ plan: plan(ALL_IDS), cli, environment, timeoutMs: 5000 });
  const fence = () =>
    admissions.identity({
      cli: () => cli(["info", "--format", "{{json .ID}}"]),
      timeoutMs: 5000,
      environment,
    });
  // Not yet compared: nothing is sent and nothing is run.
  expect(await read()).toBeUndefined();
  expect({ requests, commands: await commands() }).toEqual({
    requests: [],
    commands: [],
  });
  expect(await fence()).toBe(`"${ENGINE}"\n`);
  expect(await read()).toBe(`"${A}"\n`);
  expect(requests).toEqual(["GET /info", "GET /v1.47/containers/json?all=1"]);
  // A changed selection is another binding, which no fence has compared.
  expect(
    await reads({
      plan: plan(ALL_IDS),
      cli,
      environment: {
        ...environment,
        DOCKER_CONFIG: join(root, "other-client"),
      },
      timeoutMs: 5000,
    })
  ).toBeUndefined();
  expect(requests).toHaveLength(2);
});

test("a Docker context whose engine ID differs from the CLI's keeps every read on the CLI", async () => {
  await selectByContext();
  await docker({ info: "another-engine" });
  const admissions = createNativeComposeEngineAdmissions({
    defaultSocketPath: join(root, "unused-default.sock"),
  });
  const reads = createNativeComposeEngineReads(admissions);
  const environment = { ...process.env };
  const cli = createNativeComposeProbe({});
  expect(
    await admissions.identity({
      cli: () => cli(["info", "--format", "{{json .ID}}"]),
      timeoutMs: 5000,
      environment,
    })
  ).toBe('"another-engine"\n');
  expect(
    await reads({ plan: plan(ALL_IDS), cli, environment, timeoutMs: 5000 })
  ).toBeUndefined();
  expect(requests).toEqual(["GET /info"]);
  expect(await commands()).toEqual([["info", "--format", "{{json .ID}}"]]);
});

test("the ingress observation of a Docker context runs the CLI for its first engine ID and its API version only", async () => {
  await selectByContext();
  // The command table's default context is the real default socket; this test
  // selects a named context, so that socket is never resolved.
  const binding = await observeNativeComposeIngress();
  expect(binding).toEqual({
    engineId: ENGINE,
    networkId: NETWORK,
    proxyId: A,
    proxyIp: "172.29.0.2",
  });
  expect(await commands()).toEqual([
    ["info", "--format", "{{json .ID}}"],
    [...NATIVE_COMPOSE_API_VERSION_QUERY],
  ]);
  const filters = encodeURIComponent(
    JSON.stringify({
      label: {
        "com.docker.compose.project=hack-dev-proxy": true,
        "com.docker.compose.service=caddy": true,
      },
    })
  );
  const pass = [
    "GET /v1.47/networks/hack-dev",
    `GET /v1.47/containers/json?filters=${filters}`,
    `GET /v1.47/containers/${A}/json`,
  ];
  expect(requests).toEqual(["GET /info", ...pass, "GET /info", ...pass]);
  // A later observation runs no CLI at all.
  requests.length = 0;
  await observeNativeComposeIngress({ expected: binding });
  expect(requests).toEqual(["GET /info", ...pass]);
  expect(await commands()).toHaveLength(2);
});

/** A socket file that nothing listens on: its one listener was killed. */
async function refusingSocket(): Promise<string> {
  const path = join(root, "refusing.sock");
  const bound = () =>
    stat(path).then(
      (entry) => entry.isSocket(),
      () => false
    );
  const listener = Bun.spawn(
    [
      process.execPath,
      "-e",
      `require("node:net").createServer().listen(${JSON.stringify(path)}); setInterval(() => {}, 1 << 30);`,
    ],
    { stdin: "ignore", stdout: "ignore", stderr: "ignore" }
  );
  for (let attempt = 0; attempt < 200; attempt += 1) {
    if (await bound()) {
      break;
    }
    await Bun.sleep(10);
  }
  listener.kill("SIGKILL");
  await listener.exited;
  expect(await bound()).toBe(true);
  return path;
}

test("a selection without a trusted local socket keeps every read on the CLI, with the CLI's rows", async () => {
  const stale = await refusingSocket();
  const missing = join(root, "missing.sock");
  const cases: readonly {
    readonly name: string;
    readonly select: () => Promise<void> | void;
    /** Direct requests the engine-ID comparison itself may send. */
    readonly compared?: readonly string[];
  }[] = [
    {
      name: "explicit Unix host, socket missing",
      select: () => {
        process.env.DOCKER_HOST = `unix://${missing}`;
      },
    },
    {
      name: "explicit TCP host",
      select: () => {
        process.env.DOCKER_HOST = "tcp://127.0.0.1:2375";
      },
    },
    {
      name: "explicit SSH host",
      select: () => {
        process.env.DOCKER_HOST = "ssh://operator@remote.invalid";
      },
    },
    {
      name: "context, socket missing",
      select: () => selectByContext(`unix://${missing}`),
    },
    {
      name: "context, socket refuses",
      select: () => selectByContext(`unix://${stale}`),
    },
    {
      name: "context, another engine ID",
      select: async () => {
        await selectByContext();
        await docker({ info: "another-engine" });
      },
      compared: ["GET /info"],
    },
    {
      name: "context, SSH endpoint",
      select: () => selectByContext("ssh://operator@remote.invalid"),
    },
    {
      name: "context, TCP endpoint",
      select: () => selectByContext("tcp://127.0.0.1:2375"),
    },
  ];
  const identity = ["info", "--format", "{{json .ID}}"];
  for (const item of cases) {
    await rm(join(root, "client"), { recursive: true, force: true });
    await rm(join(root, "commands"), { force: true });
    await docker();
    requests.length = 0;
    process.env.DOCKER_HOST = `unix://${socket}`;
    await item.select();
    const cli = createNativeComposeProbe({});
    // The command's engine-ID check, as the ingress observation and the storage
    // fences make it: its answer is the CLI's, and it admits nothing here.
    const fence = nativeComposeStorageIdentityProbe({
      probe: cli,
      timeoutMs: 5000,
    });
    const id = JSON.parse(await fence(identity));
    expect({ name: item.name, id: typeof id }).toEqual({
      name: item.name,
      id: "string",
    });
    const probe = createNativeComposeProbe({});
    expect({ name: item.name, rows: await probe(ALL_IDS) }).toEqual({
      name: item.name,
      rows: '"cli-row"\n',
    });
    expect(await fence(identity)).toBe(`${JSON.stringify(id)}\n`);
    expect({ name: item.name, rows: await probe(ALL_IDS) }).toEqual({
      name: item.name,
      rows: '"cli-row"\n',
    });
    // No planned request was sent, and the version was never asked for.
    expect({ name: item.name, requests }).toEqual({
      name: item.name,
      requests: [...(item.compared ?? [])],
    });
    expect({ name: item.name, commands: await commands() }).toEqual({
      name: item.name,
      commands: [identity, ALL_IDS, identity, ALL_IDS],
    });
  }
});

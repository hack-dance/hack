import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdtemp, realpath, rm, stat } from "node:fs/promises";
import { createServer, type Server } from "node:http";
import type { Socket } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import {
  NATIVE_COMPOSE_API_VERSION_QUERY,
  NATIVE_COMPOSE_ID_LIST_FORMAT,
  NATIVE_COMPOSE_INGRESS_FORMATS,
  NATIVE_COMPOSE_OWNERSHIP_FORMATS,
  NATIVE_COMPOSE_PROXY_ROUTE_FORMAT,
  NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT,
  planNativeComposeEngineRead,
} from "../src/lib/native-compose-engine-reads.ts";

/**
 * Real Docker CLI agreement for the direct engine reads. Opt-in
 * (HACK_TEST_DOCKER_CLI=1): the installed `docker` runs each routing and
 * ownership read against one fake Unix engine, with an isolated HOME and
 * DOCKER_CONFIG, and never contacts a real engine. For every read the plan must
 * name the requests the CLI sent, and render the rows the CLI printed.
 */
const dockerCliTest =
  process.env.HACK_TEST_DOCKER_CLI === "1" ? test : test.skip;
const API = "1.47";
const A = "a".repeat(64);
const B = "b".repeat(64);
const C = "c".repeat(64);
const D = "d".repeat(64);
const E = "e".repeat(64);
const NETWORK = "1".repeat(64);
const OTHER_NETWORK = "2".repeat(64);
const OWNED = {
  "com.docker.compose.project": "hack-nc-0123",
  "com.docker.compose.service": "web",
  "com.docker.compose.oneoff": "False",
  "io.hack.native-config.version": "1",
  "io.hack.native-config.instance": "hack-nc-0123",
  "io.hack.native-config.owner": "owner-token",
  "io.hack.native-config.generation": "0".repeat(32),
};
const ENDPOINT = {
  IPAMConfig: null,
  Links: null,
  Aliases: ["web", "hack-nc-0123-web-1"],
  MacAddress: "02:42:ac:12:00:05",
  DriverOpts: null,
  NetworkID: NETWORK,
  EndpointID: "3".repeat(64),
  Gateway: "172.18.0.1",
  IPAddress: "172.18.0.5",
  IPPrefixLen: 16,
  IPv6Gateway: "",
  GlobalIPv6Address: "",
  GlobalIPv6PrefixLen: 0,
  DNSNames: ["hack-nc-0123-web-1", "web"],
};
function container(
  id: string,
  change: {
    readonly labels?: unknown;
    readonly state?: Record<string, unknown>;
    readonly networks?: unknown;
  } = {}
): Record<string, unknown> {
  return {
    Id: id,
    Created: "2026-12-01T10:00:00.123456789Z",
    Path: "/bin/sh",
    Args: ["-c", "sleep 1"],
    State: {
      Status: "running",
      Running: true,
      Paused: false,
      Restarting: false,
      OOMKilled: false,
      Dead: false,
      Pid: 4242,
      ExitCode: 0,
      Error: "",
      StartedAt: "2026-12-01T10:00:01.000000000Z",
      FinishedAt: "0001-01-01T00:00:00Z",
      ...change.state,
    },
    Image: `sha256:${"4".repeat(64)}`,
    Name: "/hack-nc-0123-web-1",
    RestartCount: 0,
    Driver: "overlay2",
    Platform: "linux",
    HostConfig: { NetworkMode: "hack-dev" },
    Mounts: [],
    Config: {
      Hostname: "host",
      Image: "example:latest",
      Labels: change.labels === undefined ? OWNED : change.labels,
    },
    NetworkSettings: {
      Bridge: "",
      SandboxID: "5".repeat(64),
      Ports: {},
      Networks:
        change.networks === undefined
          ? {
              "hack-dev": ENDPOINT,
              other: { ...ENDPOINT, NetworkID: OTHER_NETWORK },
            }
          : change.networks,
    },
  };
}
const CONTAINERS: Record<string, unknown> = {
  // Every label present, a health check, and site labels in every spelling.
  [A]: container(A, {
    labels: {
      ...OWNED,
      caddy: "a.hack.local",
      caddy_1: "b.hack.local, c.hack.local",
      "caddy_1.reverse_proxy": "{{upstreams 3000}}",
      caddy_ingress_network: "hack-dev",
      caddy_é: "utf8-two-bytes",
      "caddy_~": "after-digits",
      caddy_: "six-bytes",
      cadd: "short",
      caddyx: "no-underscore",
    },
    state: { Health: { Status: "healthy", FailingStreak: 0, Log: [] } },
  }),
  // No labels, no health key, on no network.
  [B]: container(B, {
    labels: {},
    state: { Status: "exited", Running: false, ExitCode: 137 },
    networks: {},
  }),
  // A null health and an endpoint with no fields.
  [C]: container(C, {
    state: { Health: null },
    networks: { "hack-dev": {} },
  }),
  // Labels the engine reports as null.
  [D]: container(D, { labels: null }),
  // Networks the engine reports as null.
  [E]: container(E, { networks: null }),
};
const SUMMARIES = [
  {
    Id: A,
    Names: ["/hack-nc-0123-web-1"],
    Image: "example:latest",
    Labels: OWNED,
    State: "running",
    Status: "Up 2 minutes",
  },
  {
    Id: B,
    Names: ["/bare", "/other/alias"],
    Image: "example:latest",
    Labels: {},
    State: "exited",
    Status: "Exited (137)",
  },
  { Id: C, Names: ["/unlabelled"], Image: "example:latest", Labels: null },
];
const NETWORKS: Record<string, Record<string, unknown>> = {
  [NETWORK]: {
    Name: "hack-dev",
    Id: NETWORK,
    Created: "2026-11-30T09:00:00.5Z",
    Scope: "local",
    Driver: "bridge",
    EnableIPv6: false,
    Internal: false,
    Attachable: false,
    Ingress: false,
    Containers: {
      [A]: {
        Name: "hack-nc-0123-web-1",
        EndpointID: "3".repeat(64),
        MacAddress: "02:42:ac:12:00:05",
        IPv4Address: "172.18.0.5/16",
        IPv6Address: "",
      },
    },
    Options: {},
    Labels: {
      "com.docker.compose.project": "hack-nc-0123",
      "io.hack.native-config.version": "1",
      "io.hack.native-config.instance": "hack-nc-0123",
      "io.hack.native-config.owner": "owner-token",
    },
  },
  [OTHER_NETWORK]: {
    Name: "plain",
    Id: OTHER_NETWORK,
    Created: "2026-11-30T09:00:00Z",
    Scope: "local",
    Driver: "bridge",
    EnableIPv6: false,
    Internal: true,
    Attachable: false,
    Ingress: false,
    Containers: {},
    Options: {},
    Labels: {},
  },
};
const VOLUMES: Record<string, Record<string, unknown>> = {
  "hack-nc-0123_data": {
    CreatedAt: "2026-12-01T09:59:58Z",
    Driver: "local",
    Labels: {
      "com.docker.compose.project": "hack-nc-0123",
      "io.hack.native-config.version": "1",
      "io.hack.native-config.instance": "hack-nc-0123",
      "io.hack.native-config.owner": "owner-token",
      "io.hack.native-config.storage": "data",
    },
    Mountpoint: "/var/lib/docker/volumes/hack-nc-0123_data/_data",
    Name: "hack-nc-0123_data",
    Options: null,
    Scope: "local",
  },
  plain: {
    Driver: "local",
    Labels: null,
    Mountpoint: "/var/lib/docker/volumes/plain/_data",
    Name: "plain",
    Options: null,
    Scope: "local",
  },
};

/** The fake engine's answer for one unversioned request path, or undefined for 404. */
function answer(path: string): unknown {
  const url = new URL(path, "http://engine.invalid");
  const [, kind, reference, tail] = url.pathname.split("/");
  if (kind === "containers" && reference === "json") {
    const filters: unknown = JSON.parse(
      url.searchParams.get("filters") ?? "{}"
    );
    const wanted = Object.keys(
      (filters as { label?: Record<string, boolean> }).label ?? {}
    );
    return SUMMARIES.filter(
      (summary) =>
        (url.searchParams.get("all") === "1" || summary.State === "running") &&
        wanted.every((entry) => {
          const [key, value] = entry.split("=");
          const labels: Record<string, string> = summary.Labels ?? {};
          return key !== undefined && labels[key] === value;
        })
    );
  }
  if (kind === "containers" && tail === "json") {
    return CONTAINERS[reference ?? ""];
  }
  if (kind === "networks") {
    return reference
      ? Object.values(NETWORKS).find(
          (network) => network.Id === reference || network.Name === reference
        )
      : Object.values(NETWORKS);
  }
  if (kind === "volumes") {
    return reference
      ? VOLUMES[reference]
      : { Volumes: Object.values(VOLUMES), Warnings: null };
  }
  return;
}

let root: string;
let socket: string;
let served: string[];
let server: Server;
let peers: Set<Socket>;
beforeEach(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "engine-reads-")));
  socket = join(root, "engine.sock");
  served = [];
  peers = new Set();
  server = createServer((req, res) => {
    res.setHeader("Api-Version", API);
    res.setHeader("Ostype", "linux");
    const url = req.url ?? "";
    if (url.endsWith("/_ping")) {
      res.end("OK");
      return;
    }
    const path = url.replace(`/v${API}`, "");
    served.push(path);
    const body = url.endsWith("/version")
      ? { Version: "27.5.1", ApiVersion: API, MinAPIVersion: "1.24" }
      : answer(path);
    res.setHeader("Content-Type", "application/json");
    if (body === undefined) {
      res.statusCode = 404;
      res.end(JSON.stringify({ message: "No such object" }));
    } else {
      res.end(JSON.stringify(body));
    }
  });
  server.on("connection", (peer) => peers.add(peer));
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socket, resolve);
  });
});
afterEach(async () => {
  for (const peer of peers) {
    peer.destroy();
  }
  await new Promise<void>((resolve) => server.close(() => resolve()));
  await rm(root, { recursive: true, force: true });
});

async function docker(
  args: readonly string[],
  host = `unix://${socket}`
): Promise<{ readonly stdout: string; readonly code: number }> {
  const binary = Bun.which("docker");
  if (!binary) {
    throw new Error("HACK_TEST_DOCKER_CLI=1 requires the docker CLI on PATH");
  }
  const child = Bun.spawn([binary, ...args], {
    env: {
      PATH: dirname(binary),
      HOME: root,
      DOCKER_CONFIG: join(root, "client"),
      DOCKER_HOST: host,
    },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, code] = await Promise.all([
    new Response(child.stdout).text(),
    child.exited,
  ]);
  return { stdout, code };
}
function rows(output: string): unknown[] {
  return output
    .split("\n")
    .filter(Boolean)
    .map((line) => JSON.parse(line));
}
/** A request path with its query decoded and ordered, so encodings compare equal. */
function request(path: string): unknown {
  const url = new URL(path, "http://engine.invalid");
  return [url.pathname, [...url.searchParams].sort()];
}

const list = (kind: string, flags: readonly string[], format: string) => [
  kind,
  "ls",
  ...flags,
  "--format",
  format,
];
const inspect = (kind: string, format: string, ...references: string[]) => [
  kind,
  "inspect",
  "--format",
  format,
  ...references,
];
const OWNERSHIP = NATIVE_COMPOSE_OWNERSHIP_FORMATS;
const INGRESS = NATIVE_COMPOSE_INGRESS_FORMATS;
const PROXY_FILTERS = [
  "--no-trunc",
  "--filter",
  "label=com.docker.compose.project=hack-nc-0123",
  "--filter",
  "label=com.docker.compose.service=web",
];
/** Reads whose rows the CLI prints; `unordered` lists are name-sorted by the CLI. */
const ACCEPTED: readonly {
  readonly args: readonly string[];
  readonly unordered?: true;
}[] = [
  {
    args: list(
      "container",
      ["--all", "--no-trunc"],
      NATIVE_COMPOSE_ID_LIST_FORMAT
    ),
  },
  {
    args: list("container", ["--all", "--no-trunc"], OWNERSHIP.container.list),
  },
  { args: list("container", PROXY_FILTERS, NATIVE_COMPOSE_ID_LIST_FORMAT) },
  {
    args: list(
      "container",
      PROXY_FILTERS.slice(0, 3),
      NATIVE_COMPOSE_ID_LIST_FORMAT
    ),
  },
  { args: list("volume", [], OWNERSHIP.volume.list), unordered: true },
  {
    args: list("network", ["--no-trunc"], OWNERSHIP.network.list),
    unordered: true,
  },
  { args: inspect("container", INGRESS.proxy, A) },
  { args: inspect("container", INGRESS.proxy, B) },
  { args: inspect("container", INGRESS.proxy, C) },
  { args: inspect("container", INGRESS.proxyBirth, A) },
  {
    args: inspect(
      "container",
      NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT,
      A,
      B,
      C,
      E
    ),
  },
  { args: inspect("container", NATIVE_COMPOSE_PROXY_ROUTE_FORMAT, A, B, C) },
  { args: inspect("container", OWNERSHIP.container.inspect, A, B, C, E) },
  { args: inspect("network", INGRESS.network, "hack-dev") },
  { args: inspect("network", INGRESS.networkBirth, "hack-dev") },
  {
    args: inspect("network", OWNERSHIP.network.inspect, NETWORK, OTHER_NETWORK),
  },
  {
    args: inspect(
      "volume",
      OWNERSHIP.volume.inspect,
      "hack-nc-0123_data",
      "plain"
    ),
  },
];
/** Reads the CLI fails: a template error, or an object that is gone. */
const REFUSED: readonly (readonly string[])[] = [
  inspect("container", INGRESS.proxy, D),
  inspect("container", INGRESS.proxy, E),
  inspect("container", NATIVE_COMPOSE_ROUTE_INVENTORY_FORMAT, A, D),
  inspect("container", NATIVE_COMPOSE_PROXY_ROUTE_FORMAT, D),
  inspect("container", NATIVE_COMPOSE_PROXY_ROUTE_FORMAT, E),
  inspect("container", OWNERSHIP.container.inspect, D),
  inspect("container", OWNERSHIP.container.inspect, A, "f".repeat(64)),
  inspect("network", OWNERSHIP.network.inspect, "3".repeat(64)),
  inspect("volume", OWNERSHIP.volume.inspect, "absent"),
];

dockerCliTest(
  "every direct read sends the Docker CLI's requests and renders the Docker CLI's rows",
  async () => {
    for (const { args, unordered } of ACCEPTED) {
      served.length = 0;
      const cli = await docker(args);
      const plan = planNativeComposeEngineRead(args);
      if (plan === null) {
        throw new Error("a caller's read has no plan");
      }
      const order = (values: unknown[]) =>
        unordered
          ? values.map((value) => JSON.stringify(value)).sort()
          : values;
      expect({
        args,
        code: cli.code,
        requests: served.map(request),
        rows: order(rows(cli.stdout)),
      }).toEqual({
        args,
        code: 0,
        requests: plan.paths.map(request),
        rows: order(rows(plan.render(plan.paths.map(answer)))),
      });
      expect(rows(cli.stdout).length).toBeGreaterThan(0);
    }
  },
  120_000
);

dockerCliTest(
  "a read the Docker CLI fails is a read the direct transport fails",
  async () => {
    for (const args of REFUSED) {
      const cli = await docker(args);
      const plan = planNativeComposeEngineRead(args);
      if (plan === null) {
        throw new Error("a caller's read has no plan");
      }
      let direct: "rendered" | "refused" = "refused";
      const values = plan.paths.map(answer);
      if (values.every((value) => value !== undefined)) {
        try {
          plan.render(values);
          direct = "rendered";
        } catch {
          direct = "refused";
        }
      }
      expect({ args, failed: cli.code !== 0, direct }).toEqual({
        args,
        failed: true,
        direct: "refused",
      });
    }
  },
  120_000
);

dockerCliTest(
  "the version query reports the API version the Docker CLI negotiated",
  async () => {
    const cli = await docker(NATIVE_COMPOSE_API_VERSION_QUERY);
    expect({ code: cli.code, version: JSON.parse(cli.stdout) }).toEqual({
      code: 0,
      version: API,
    });
  },
  30_000
);

dockerCliTest(
  "the version query fails when the selected socket is missing or refuses",
  async () => {
    // A binding whose version read fails keeps every read on the CLI
    // (native-compose-engine-reads.test.ts), so an explicit Unix host that
    // does not answer gets the CLI's own failure, not a direct one.
    const refusing = join(root, "refusing.sock");
    const bound = () =>
      stat(refusing).then(
        (entry) => entry.isSocket(),
        () => false
      );
    const listener = Bun.spawn(
      [
        process.execPath,
        "-e",
        `require("node:net").createServer().listen(${JSON.stringify(refusing)}); setInterval(() => {}, 1 << 30);`,
      ],
      { stdin: "ignore", stdout: "ignore", stderr: "ignore" }
    );
    for (let attempt = 0; attempt < 200 && !(await bound()); attempt += 1) {
      await Bun.sleep(10);
    }
    listener.kill("SIGKILL");
    await listener.exited;
    expect(await bound()).toBe(true);
    for (const host of [
      `unix://${refusing}`,
      `unix://${join(root, "missing.sock")}`,
    ]) {
      const cli = await docker(NATIVE_COMPOSE_API_VERSION_QUERY, host);
      expect(cli.code).not.toBe(0);
    }
    expect(served).toEqual([]);
  },
  30_000
);

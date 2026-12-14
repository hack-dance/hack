import { afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { nativeAuthoredRouteAddress } from "../src/backends/native-authored-graph-protocol.ts";
import type { nativeAuthoredProjectPs } from "../src/backends/native-authored-project-observe.ts";
import { tryNativeAuthoredCommand } from "../src/lib/native-authored-command.ts";
import { restoreEnv } from "./helpers/env.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

/**
 * HACK-3048: a native-format project with `oauth.enabled` serves two hosts,
 * the project host and the OAuth alias host. `hack ps` shows the one
 * `hack open` gives. These cases run the real `ps` command on every host with
 * the runtime observation as its seam; the hosts of the run are the ones a
 * ready run's receipt lists.
 */

const compiler = requireTestConfigCompiler();
const IMAGE = `sha256:${"d".repeat(64)}`;
const KEYS = [
  "HACK_HOME",
  "HACK_GLOBAL_CONFIG_PATH",
  "HACK_CONFIG_COMPILER_BINARY",
] as const;
let saved: Record<string, string | undefined> = {};
let root = "";

beforeEach(async () => {
  saved = Object.fromEntries(KEYS.map((key) => [key, process.env[key]]));
  for (const key of KEYS) {
    Reflect.deleteProperty(process.env, key);
  }
  root = await realpath(
    await mkdtemp(join(tmpdir(), "native-authored-alias-address-"))
  );
  process.env.HACK_HOME = join(root, "home");
  process.env.HACK_CONFIG_COMPILER_BINARY = compiler;
});
afterEach(async () => {
  for (const key of KEYS) {
    restoreEnv(key, saved[key]);
  }
  await rm(root, { recursive: true, force: true });
});

async function onDarwin<T>(body: () => Promise<T>): Promise<T> {
  const original = Object.getOwnPropertyDescriptor(process, "platform");
  if (!original) {
    throw new Error("process.platform has no property descriptor");
  }
  Object.defineProperty(process, "platform", { ...original, value: "darwin" });
  try {
    return await body();
  } finally {
    Object.defineProperty(process, "platform", original);
  }
}

/** A native-format project; `domain` puts the project host on its own domain. */
async function project(opts: {
  readonly oauth: boolean;
  readonly domain?: string;
}): Promise<string> {
  const projectRoot = join(root, `project-${opts.oauth}-${opts.domain ?? "x"}`);
  await mkdir(join(projectRoot, ".hack"), { recursive: true, mode: 0o700 });
  await mkdir(join(projectRoot, "candidate"), { mode: 0o700 });
  await Bun.write(
    join(projectRoot, ".hack/hack.config.json"),
    JSON.stringify({
      schema_version: 1,
      name: "routed-example",
      services: { web: { image: IMAGE, command: { exec: ["/bin/true"] } } },
      routes: {
        ...(opts.domain === undefined ? {} : { domain: opts.domain }),
        http: { web: { service: "web", port: 80, hostname: "project" } },
      },
      ...(opts.oauth ? { oauth: { enabled: true } } : {}),
    })
  );
  return projectRoot;
}

type Observed = Parameters<typeof nativeAuthoredProjectPs>[0];
type Seams = Pick<
  Parameters<typeof tryNativeAuthoredCommand>[0],
  "httpsSelection" | "openHostname"
>;

const HTTPS = () =>
  Promise.resolve({
    caddyBinary: "/opt/caddy",
    caddySha256: "0".repeat(64),
    httpsPort: 8443,
  });

/**
 * Runs `hack ps --json` of the project with a ready run that serves
 * `hostnames`. Returns the exit code, what the observation was asked with,
 * and the address `ps` printed for the routed service.
 */
async function ps(
  projectRoot: string,
  hostnames: readonly string[],
  seams: Seams
) {
  const asked: Pick<Observed, "httpsPort" | "preferredHostname">[] = [];
  const written: string[] = [];
  const write = spyOn(process.stdout, "write").mockImplementation(
    (chunk: string | Uint8Array) => {
      written.push(String(chunk));
      return true;
    }
  );
  try {
    const exit = await onDarwin(() =>
      tryNativeAuthoredCommand({
        selected: { kind: "native" as const, projectRoot },
        options: { cwd: projectRoot, operation: "ps", json: true },
        env: {
          HACK_RUNTIME_BACKEND: "native",
          HACK_NATIVE_BINARY: join(projectRoot, "explicit-native"),
          HACK_NATIVE_HOME: join(projectRoot, "candidate"),
          HACK_COMPOSE_STARTUP_TIMEOUT_MS: "1500",
        },
        ...seams,
        observe: ({ httpsPort, preferredHostname }) => {
          asked.push({ httpsPort, preferredHostname });
          const address = nativeAuthoredRouteAddress({
            route: { hostnames: [...hostnames], port: 80 },
            httpsPort,
            preferred: preferredHostname,
          });
          return Promise.resolve({
            backend: "native",
            status: "observed",
            run: "a".repeat(32),
            phase: "ready-observed",
            items: [
              {
                service: "web",
                ...(address === undefined ? {} : { address }),
                container: "2".repeat(64),
                state: "running",
                health: "healthy",
                exitCode: null,
              },
            ],
          });
        },
        frontendLost: () => Promise.resolve(false),
      })
    );
    const printed: unknown = JSON.parse(written.join(""));
    return { exit, asked, printed };
  } finally {
    write.mockRestore();
  }
}

function address(printed: unknown): unknown {
  return (printed as { data: { items: readonly { address?: string }[] } }).data
    .items[0]?.address;
}

test("ps of a project with oauth.enabled shows the alias host that hack open gives, read through the real compiler", async () => {
  // Default domain: the alias host sorts first among the run's hosts.
  const plain = await ps(
    await project({ oauth: true }),
    ["routed-example.hack.gy", "routed-example.hack.local"],
    { httpsSelection: HTTPS }
  );
  expect(plain.exit).toBe(0);
  expect(plain.asked).toEqual([
    { httpsPort: 8443, preferredHostname: "routed-example.hack.gy" },
  ]);
  expect(address(plain.printed)).toBe("https://routed-example.hack.gy:8443");
  // A project on its own domain: the alias host sorts last, and is still shown.
  const owned = await ps(
    await project({ oauth: true, domain: "acme.test" }),
    ["routed-example.acme.test", "routed-example.hack.gy"],
    { httpsSelection: HTTPS }
  );
  expect(owned.exit).toBe(0);
  expect(owned.asked).toEqual([
    { httpsPort: 8443, preferredHostname: "routed-example.hack.gy" },
  ]);
  expect(address(owned.printed)).toBe("https://routed-example.hack.gy:8443");
});

test("ps reads the open host only for a project that asks for an alias and a machine with native HTTPS", async () => {
  let reads = 0;
  const openHostname = () => {
    reads += 1;
    return Promise.resolve("routed-example.hack.local");
  };
  // No oauth: one host, no configuration read.
  const single = await ps(
    await project({ oauth: false }),
    ["routed-example.hack.local"],
    { httpsSelection: HTTPS, openHostname }
  );
  expect(single.exit).toBe(0);
  expect(single.asked).toEqual([
    { httpsPort: 8443, preferredHostname: undefined },
  ]);
  expect(address(single.printed)).toBe(
    "https://routed-example.hack.local:8443"
  );
  expect(reads).toBe(0);
  // No native HTTPS on this machine: no address, no configuration read.
  const aliased = await project({ oauth: true });
  const hosts = ["routed-example.hack.gy", "routed-example.hack.local"];
  const portless = await ps(aliased, hosts, {
    httpsSelection: () => Promise.resolve(undefined),
    openHostname,
  });
  expect(portless.exit).toBe(0);
  expect(portless.asked).toEqual([
    { httpsPort: undefined, preferredHostname: undefined },
  ]);
  expect(address(portless.printed)).toBeUndefined();
  expect(reads).toBe(0);
  // With both, the host the read gives is the one asked for.
  const read = await ps(aliased, hosts, {
    httpsSelection: HTTPS,
    openHostname,
  });
  expect(read.asked).toEqual([
    { httpsPort: 8443, preferredHostname: "routed-example.hack.local" },
  ]);
  expect(address(read.printed)).toBe("https://routed-example.hack.local:8443");
  expect(reads).toBe(1);
});

test("ps still answers with a host the run serves when the open host cannot be read or is not served", async () => {
  const aliased = await project({ oauth: true });
  const hosts = ["routed-example.hack.gy", "routed-example.hack.local"];
  const unreadable = await ps(aliased, hosts, {
    httpsSelection: HTTPS,
    openHostname: () => Promise.reject(new Error("unreadable configuration")),
  });
  expect(unreadable.exit).toBe(0);
  expect(unreadable.asked).toEqual([
    { httpsPort: 8443, preferredHostname: undefined },
  ]);
  expect(address(unreadable.printed)).toBe(
    "https://routed-example.hack.gy:8443"
  );
  // The configuration changed since the run started.
  const moved = await ps(aliased, hosts, {
    httpsSelection: HTTPS,
    openHostname: () => Promise.resolve("renamed.hack.gy"),
  });
  expect(moved.exit).toBe(0);
  expect(address(moved.printed)).toBe("https://routed-example.hack.gy:8443");
});

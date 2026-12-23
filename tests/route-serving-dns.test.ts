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
import type { NativeProjectPsResult } from "../src/backends/native-project-observe.ts";
import { __testOnlyProjectsCommand } from "../src/commands/projects.ts";
import { DEFAULT_NEW_PROJECT_TLD } from "../src/constants.ts";
import { daemonSocketsFitInDir } from "../src/daemon/paths.ts";
import { inspectNativeDetachedReadyRoutes } from "../src/lib/native-detached-up.ts";
import type { ProjectView } from "../src/lib/project-views.ts";
import {
  buildRouteHint,
  createRouteDnsLookupPool,
  extractComposeServiceLoopbackPublications,
  extractComposeServiceRouteUpstreams,
  extractLoopbackPublicationsFromComposePsEntry,
  extractLoopbackPublicationsFromDockerPorts,
  formatRouteDnsState,
  formatRouteStatusLines,
  inspectRouteStatus,
  inspectRoutesStatus,
  type RouteStatus,
  resolveRouteUpstream,
  selectDirectLoopbackEndpoint,
} from "../src/lib/route-status.ts";
import { HOST_LOOPBACK } from "../src/lib/vetted-env.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const PROJECT_HOST = `route-demo.${DEFAULT_NEW_PROJECT_TLD}`;
const COPY_HOST = `feat.${PROJECT_HOST}`;

const CLI = resolve(import.meta.dir, "../index.ts");
const SHELL_MODULE = resolve(import.meta.dir, "../src/lib/shell.ts");
const NATIVE_OBSERVE_MODULE = resolve(
  import.meta.dir,
  "../src/backends/native-project-observe.ts"
);
const NATIVE_AUTHORED_OBSERVE_MODULE = resolve(
  import.meta.dir,
  "../src/backends/native-authored-project-observe.ts"
);
const NATIVE_CLIENT_MODULE = resolve(
  import.meta.dir,
  "../src/backends/native-runtime-client.ts"
);
const NATIVE_AUTHORED_OPEN_MODULE = resolve(
  import.meta.dir,
  "../src/lib/native-authored-open.ts"
);
const NATIVE_COMPOSE_OPEN_MODULE = resolve(
  import.meta.dir,
  "../src/lib/native-compose-open.ts"
);
const tempRoots: string[] = [];

afterEach(async () => {
  for (const dir of tempRoots.splice(0)) {
    await rm(dir, { recursive: true, force: true });
  }
});

test("route-status classifies resolves, unconfigured, wrong_address, and unknown across compose and native", async () => {
  const resolving = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local",
      service: "web",
      serving: true,
      directLoopback: { host: "127.0.0.1", port: 3000 },
    },
    backend: "compose",
    lookup: async () => ({ state: "resolved", addresses: ["127.0.0.1"] }),
  });
  expect(resolving).toEqual({
    url: "https://app.hack.local",
    host: "app.hack.local",
    service: "web",
    serving: true,
    dns: "resolves",
  });
  expect(buildRouteHint(resolving)).toBeNull();

  const unconfiguredServing = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local",
      service: "web",
      serving: true,
      directLoopback: { host: "127.0.0.1", port: 3000 },
    },
    backend: "compose",
    lookup: async () => ({ state: "no-answer" }),
  });
  expect(unconfiguredServing).toEqual({
    url: "https://app.hack.local",
    host: "app.hack.local",
    service: "web",
    serving: true,
    dns: "unconfigured",
    dns_fix_command: "hack global install",
    loopback_url: "http://127.0.0.1:3000",
  });

  const unconfiguredProxyOnly = await inspectRouteStatus({
    route: {
      url: "https://api.app.hack.local",
      service: "api",
      serving: true,
    },
    backend: "compose",
    lookup: async () => ({ state: "no-answer" }),
  });
  expect(unconfiguredProxyOnly.loopback_url).toBeUndefined();
  expect(unconfiguredProxyOnly.dns_fix_command).toBe("hack global install");

  const unconfiguredStopped = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local",
      service: "web",
      serving: false,
      directLoopback: { host: "127.0.0.1", port: 3000 },
    },
    backend: "compose",
    lookup: async () => ({ state: "no-answer" }),
  });
  expect(unconfiguredStopped.serving).toBe(false);
  expect(unconfiguredStopped.dns).toBe("unconfigured");
  expect(unconfiguredStopped.dns_fix_command).toBe("hack global install");
  expect(unconfiguredStopped.loopback_url).toBeUndefined();
  expect(buildRouteHint(unconfiguredStopped)).toContain("hack ps");
  expect(buildRouteHint(unconfiguredStopped)).not.toContain(
    "project is stopped"
  );

  const unknownDns = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local",
      service: "web",
      serving: true,
      directLoopback: { host: "127.0.0.1", port: 3000 },
    },
    backend: "compose",
    lookup: async () => ({ state: "unknown" }),
  });
  expect(unknownDns).toEqual({
    url: "https://app.hack.local",
    host: "app.hack.local",
    service: "web",
    serving: true,
    dns: "unknown",
  });
  expect(buildRouteHint(unknownDns)).toBeNull();

  const unknownServing = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local",
      service: "web",
      serving: "unknown",
      directLoopback: { host: "127.0.0.1", port: 3000 },
    },
    backend: "compose",
    lookup: async () => ({ state: "no-answer" }),
  });
  expect(unknownServing.serving).toBe("unknown");
  expect(unknownServing.loopback_url).toBeUndefined();
  expect(unknownServing.dns_fix_command).toBe("hack global install");
  const unknownServingHint = buildRouteHint(unknownServing);
  expect(unknownServingHint).not.toContain("not serving");
  expect(unknownServingHint).toContain("hack global install");
  expect(formatRouteStatusLines([unknownServing])[0]).toContain(
    "serving unknown · dns: unconfigured"
  );

  const wrongAddressNative = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local:18443",
      service: "web",
      serving: true,
      directLoopback: { host: "127.0.0.1", port: 3456 },
    },
    backend: "native",
    lookup: async () => ({
      state: "resolved",
      addresses: ["198.51.100.42"],
    }),
  });
  expect(wrongAddressNative).toEqual({
    url: "https://app.hack.local:18443",
    host: "app.hack.local",
    service: "web",
    serving: true,
    dns: "wrong_address",
    resolved_addresses: ["198.51.100.42"],
    dns_fix_command: "hack doctor --fix",
    loopback_url: "http://127.0.0.1:3456",
  });
  expect(formatRouteDnsState(wrongAddressNative.dns)).toBe("wrong address");
  const lines = formatRouteStatusLines([wrongAddressNative]);
  expect(lines[0]).toContain("serving · dns: wrong address");
  expect(lines[0]).toContain("loopback: http://127.0.0.1:3456");
  expect(lines[1]).toBe("  Fix DNS: hack doctor --fix");

  const customNative = await inspectRouteStatus({
    route: {
      url: "https://api.feat.myapp.test:18443",
      service: "api",
      serving: true,
      devHost: "myapp.test",
    },
    backend: "native",
    lookup: async () => ({ state: "no-answer" }),
  });
  expect(customNative.dns_fix_command).toBe(
    "hack global dns activate --domain test"
  );
  expect(customNative.loopback_url).toBeUndefined();

  const ipv6Loopback = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local/dashboard?tab=1",
      service: "web",
      serving: true,
      directLoopback: { host: "::1", port: 8080 },
    },
    backend: "compose",
    lookup: async () => ({ state: "no-answer" }),
  });
  expect(ipv6Loopback.loopback_url).toBe("http://[::1]:8080/dashboard?tab=1");

  const altLoopback = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local",
      service: "web",
      serving: true,
      directLoopback: { host: "127.0.0.2", port: 8080 },
    },
    backend: "compose",
    lookup: async () => ({ state: "no-answer" }),
  });
  expect(altLoopback.loopback_url).toBe("http://127.0.0.2:8080");
});

test("route-status preserves loopback bind addresses and matches published TCP ports to route upstreams", () => {
  expect(
    extractLoopbackPublicationsFromDockerPorts(
      "[::1]:8080->80/tcp, 127.0.0.2:8081->81/tcp, 10.0.0.2:9000->9000/tcp, 53/udp"
    )
  ).toEqual([
    { host: "::1", port: 8080, targetPort: 80 },
    { host: "127.0.0.2", port: 8081, targetPort: 81 },
  ]);

  const multiPortDocker = extractLoopbackPublicationsFromDockerPorts(
    "127.0.0.1:9229->9229/tcp, 0.0.0.0:3456->3000/tcp"
  );
  expect(
    selectDirectLoopbackEndpoint({
      publications: multiPortDocker,
      upstream: { port: 3000, protocol: "http" },
    })
  ).toEqual({ host: "127.0.0.1", port: 3456 });
  expect(
    selectDirectLoopbackEndpoint({
      publications: multiPortDocker,
      upstream: { port: 4000, protocol: "http" },
    })
  ).toBeNull();
  expect(
    selectDirectLoopbackEndpoint({
      publications: multiPortDocker,
      upstream: null,
    })
  ).toBeNull();

  const composeYaml = `
services:
  web:
    ports:
      - "127.0.0.1:9229:9229"
      - "[::1]:3456:3000"
    labels:
      caddy: app.hack.local
      caddy.reverse_proxy: "{{upstreams 3000}}"
      caddy_1: admin.app.hack.local
      caddy_1.reverse_proxy: "{{upstreams 4000}}"
  tls_api:
    ports:
      - "127.0.0.1:3443:3443"
    labels:
      caddy: tls.app.hack.local
      caddy.reverse_proxy: "{{upstreams https 3443}}"
  grpc:
    ports:
      - "127.0.0.1:50051:50051"
    labels:
      caddy: grpc.app.hack.local
      caddy.reverse_proxy: "{{upstreams h2c 50051}}"
  api:
    ports:
      - target: 8080
        published: 8444
        host_ip: 127.0.0.2
        protocol: tcp
  udp_only:
    ports:
      - "5353:5353/udp"
`;
  const composePorts = extractComposeServiceLoopbackPublications(composeYaml);
  expect(composePorts.get("web")).toEqual([
    { host: "127.0.0.1", port: 9229, targetPort: 9229 },
    { host: "::1", port: 3456, targetPort: 3000 },
  ]);
  expect(composePorts.get("api")).toEqual([
    { host: "127.0.0.2", port: 8444, targetPort: 8080 },
  ]);
  expect(composePorts.has("udp_only")).toBe(false);

  const upstreams = extractComposeServiceRouteUpstreams(composeYaml);
  const webUpstream = resolveRouteUpstream({
    upstreams,
    service: "web",
    url: "https://app.hack.local",
  });
  expect(webUpstream).toEqual({ port: 3000, protocol: "http" });
  expect(
    selectDirectLoopbackEndpoint({
      publications: composePorts.get("web") ?? [],
      upstream: webUpstream,
    })
  ).toEqual({ host: "::1", port: 3456 });

  const adminUpstream = resolveRouteUpstream({
    upstreams,
    service: "web",
    url: "https://admin.app.hack.local",
  });
  expect(adminUpstream).toEqual({ port: 4000, protocol: "http" });
  expect(
    selectDirectLoopbackEndpoint({
      publications: composePorts.get("web") ?? [],
      upstream: adminUpstream,
    })
  ).toBeNull();

  const tlsUpstream = resolveRouteUpstream({
    upstreams,
    service: "tls_api",
    url: "https://tls.app.hack.local",
  });
  expect(tlsUpstream).toEqual({ port: 3443, protocol: "https" });
  const tlsEndpoint = selectDirectLoopbackEndpoint({
    publications: composePorts.get("tls_api") ?? [],
    upstream: tlsUpstream,
  });
  expect(tlsEndpoint).toEqual({
    host: "127.0.0.1",
    port: 3443,
    protocol: "https",
  });

  const grpcUpstream = resolveRouteUpstream({
    upstreams,
    service: "grpc",
    url: "https://grpc.app.hack.local",
  });
  expect(grpcUpstream).toEqual({ port: 50_051, protocol: "h2c" });
  expect(
    selectDirectLoopbackEndpoint({
      publications: composePorts.get("grpc") ?? [],
      upstream: grpcUpstream,
    })
  ).toBeNull();
});

test("route-status preserves https scheme in loopback_url for HTTPS upstreams", async () => {
  const httpsRoute = await inspectRouteStatus({
    route: {
      url: "https://tls.app.hack.local/status",
      service: "tls_api",
      serving: true,
      directLoopback: { host: "127.0.0.1", port: 3443, protocol: "https" },
    },
    backend: "compose",
    lookup: async () => ({ state: "no-answer" }),
  });
  expect(httpsRoute.loopback_url).toBe("https://127.0.0.1:3443/status");
});

test("inspectRoutesStatus and createRouteDnsLookupPool cache lookups and bound concurrency", async () => {
  let lookups = 0;
  const routes = await inspectRoutesStatus({
    routes: [
      { url: "https://app.hack.local", service: "web", serving: true },
      { url: "http://app.hack.local", service: "web", serving: true },
    ],
    backend: "compose",
    lookup: async () => {
      lookups += 1;
      return { state: "no-answer" };
    },
  });
  expect(lookups).toBe(1);
  expect(routes).toHaveLength(2);

  let active = 0;
  let maxActive = 0;
  let calls = 0;
  const pool = createRouteDnsLookupPool({
    concurrency: 2,
    lookup: async () => {
      calls += 1;
      active += 1;
      maxActive = Math.max(maxActive, active);
      await Bun.sleep(15);
      active -= 1;
      return { state: "no-answer" };
    },
  });
  await Promise.all([
    pool("a.hack.local"),
    pool("b.hack.local"),
    pool("c.hack.local"),
    pool("d.hack.local"),
    pool("A.hack.local"),
  ]);
  expect(calls).toBe(4);
  expect(maxActive).toBeLessThanOrEqual(2);
});

type FixtureDnsMode = "unconfigured" | "wrong_address" | "resolves";

async function createRouteCliFixture(opts: {
  readonly running: boolean;
  readonly dnsMode: FixtureDnsMode;
  readonly composeYaml?: string;
  readonly nativePs?: NativeProjectPsResult;
  readonly webPublishedPorts?: boolean;
  readonly branchOnly?: boolean;
}) {
  const root = await realpath(await mkdtemp("/tmp/hack-route-dns-"));
  tempRoots.push(root);
  const home = join(root, "home");
  const hackHome = join(home, ".hack");
  const binDir = join(root, "bin");
  expect(
    daemonSocketsFitInDir({ dir: join(hackHome, "daemon"), platform: "darwin" })
  ).toBe(true);
  const projectRoot = join(root, "route-demo");
  const projectDir = join(projectRoot, ".hack");
  await mkdir(hackHome, { recursive: true });
  await mkdir(binDir, { recursive: true });
  await mkdir(projectDir, { recursive: true });

  await writeFile(
    join(projectDir, "hack.config.json"),
    JSON.stringify(
      {
        name: "route-demo",
        dev_host: "route-demo.hack.local",
      },
      null,
      2
    )
  );
  await writeFile(
    join(projectDir, "docker-compose.yml"),
    opts.composeYaml ??
      [
        "name: route-demo",
        "services:",
        "  web:",
        "    image: example/web:1",
        "    ports:",
        '      - "127.0.0.1:3456:3000"',
        "    labels:",
        "      caddy: route-demo.hack.local",
        "  api:",
        "    image: example/api:1",
        "    labels:",
        "      caddy: api.route-demo.hack.local",
        "",
      ].join("\n")
  );

  await writeFile(
    join(hackHome, "projects.json"),
    JSON.stringify(
      {
        version: 1,
        projects: [
          {
            id: "proj-route-demo",
            name: "route-demo",
            devHost: "route-demo.hack.local",
            repoRoot: projectRoot,
            projectDir,
            projectDirName: ".hack",
            createdAt: "2026-01-01T00:00:00Z",
          },
        ],
      },
      null,
      2
    )
  );

  const webPortsValue =
    opts.webPublishedPorts === false ? "" : "127.0.0.1:3456->3000/tcp";
  const dockerStub = `#!/bin/sh
if [ "$1" = "info" ]; then
  printf 'docker-desktop\\n'
  exit 0
fi
if [ "$1" = "ps" ]; then
  ${
    opts.branchOnly
      ? `printf '%s\\n' '{"ID":"cid-exited","Names":"route-demo--feat-web-2","Image":"example/web:1","State":"exited","Status":"Exited (0)","Ports":"${HOST_LOOPBACK}:9999->3000/tcp","Labels":"com.docker.compose.project=route-demo--feat,com.docker.compose.service=web,com.docker.compose.project.working_dir=${projectDir},caddy=retired.${COPY_HOST},caddy.reverse_proxy=web:3000,caddy_1=extra.${COPY_HOST},caddy_1.reverse_proxy=web:3000"}'
  printf '%s\\n' '{"ID":"cid-branch","Names":"route-demo--feat-web-1","Image":"example/web:1","State":"running","Status":"Up 2 minutes","Ports":"${HOST_LOOPBACK}:3456->3000/tcp, ${HOST_LOOPBACK}:4443->8443/tcp","Labels":"com.docker.compose.project=route-demo--feat,com.docker.compose.service=web,com.docker.compose.project.working_dir=${projectDir},caddy=${COPY_HOST},caddy.reverse_proxy=https://web:8443,caddy_1=extra.${COPY_HOST},caddy_1.reverse_proxy=web:3000,caddy_2=http://${COPY_HOST}:8088,caddy_2.reverse_proxy=web:3000,caddy_3=grpc.${COPY_HOST},caddy_3.reverse_proxy=h2c://web:3000"}'`
      : opts.running
        ? `printf '%s\\n' '{"ID":"cid-web","Names":"route-demo-web-1","Image":"example/web:1","State":"running","Status":"Up 2 minutes","Ports":"${webPortsValue}","Labels":"com.docker.compose.project=route-demo,com.docker.compose.service=web,com.docker.compose.project.working_dir=${projectDir},caddy=${PROJECT_HOST}"}'
  printf '%s\\n' '{"ID":"cid-api","Names":"route-demo-api-1","Image":"example/api:1","State":"running","Status":"Up 2 minutes","Ports":"","Labels":"com.docker.compose.project=route-demo,com.docker.compose.service=api,com.docker.compose.project.working_dir=${projectDir},caddy=api.route-demo.hack.local"}'`
        : ":"
  }
  exit 0
fi
if [ "$1" = "inspect" ]; then
  printf '[]\\n'
  exit 0
fi
if [ "$1" = "compose" ]; then
  case " $* " in
    *" up "*)
      exit 0
      ;;
    *" ps "*" --format "*)
      ${
        opts.running
          ? `printf '%s\\n' '{"ID":"cid-web","Service":"web","Name":"route-demo-web-1","State":"running","Health":"healthy","Status":"Up 2 minutes","ExitCode":0,"Ports":"${webPortsValue}","Labels":"com.docker.compose.project=route-demo,com.docker.compose.project.working_dir=${projectDir}"}'
      printf '%s\\n' '{"ID":"cid-api","Service":"api","Name":"route-demo-api-1","State":"running","Health":"healthy","Status":"Up 2 minutes","ExitCode":0,"Ports":"","Labels":"com.docker.compose.project=route-demo,com.docker.compose.project.working_dir=${projectDir}"}'`
          : ":"
      }
      exit 0
      ;;
  esac
fi
exit 0
`;
  const dockerPath = join(binDir, "docker");
  await writeFile(dockerPath, dockerStub);
  await chmod(dockerPath, 0o755);

  const preload = join(root, "dns-preload.ts");
  const resolverReply =
    opts.dnsMode === "resolves"
      ? `{ exitCode: 0, stdout: command[0] === "getent" ? "127.0.0.1 STREAM route\\n" : "name: route\\nip_address: 127.0.0.1\\n", stderr: "" }`
      : opts.dnsMode === "wrong_address"
        ? `{ exitCode: 0, stdout: command[0] === "getent" ? "198.51.100.42 STREAM route\\n" : "name: route\\nip_address: 198.51.100.42\\n", stderr: "" }`
        : `{ exitCode: command[0] === "getent" ? 2 : 0, stdout: "", stderr: "" }`;
  const nativePreloadBlock = opts.nativePs
    ? `
const nativeClient = { ...await import(${JSON.stringify(NATIVE_CLIENT_MODULE)}) };
mock.module(${JSON.stringify(NATIVE_CLIENT_MODULE)}, () => ({
  ...nativeClient,
  resolveNativeRuntimeSelection: () => ({
    binary: "/opt/candidate/hack-native",
    home: ${JSON.stringify(join(root, "native-home"))},
  }),
}));
const nativeObserve = { ...await import(${JSON.stringify(NATIVE_OBSERVE_MODULE)}) };
mock.module(${JSON.stringify(NATIVE_OBSERVE_MODULE)}, () => ({
  ...nativeObserve,
  nativeProjectPs: async () => (${JSON.stringify(opts.nativePs)}),
}));
`
    : "";
  await writeFile(
    preload,
    `import { mock } from "bun:test";
const shell = { ...await import(${JSON.stringify(SHELL_MODULE)}) };
const execute = shell.exec;
mock.module(${JSON.stringify(SHELL_MODULE)}, () => ({
  ...shell,
  exec: async (command, options) => {
    if (command[0] === "getent" || command[0] === "/usr/bin/dscacheutil") {
      return ${resolverReply};
    }
    return execute(command, options);
  },
}));
${nativePreloadBlock}
`
  );

  const env: Record<string, string> = {
    HOME: home,
    HACK_HOME: hackHome,
    HACK_DAEMON_AUTOSTART_DISABLE: "1",
    HACK_RUNTIME_BACKEND: opts.nativePs ? "native" : "compose",
    NO_COLOR: "1",
    PATH: `${binDir}:${process.env.PATH ?? "/usr/bin:/bin"}`,
  };

  const runCli = async (args: readonly string[]) => {
    const child = Bun.spawn(
      [process.execPath, "--preload", preload, CLI, ...args],
      {
        cwd: projectRoot,
        env,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    return { code, stdout, stderr };
  };

  return { root, projectRoot, runCli };
}

test("branch status reports the serving copy's routes without claiming a stopped base", async () => {
  const fixture = await createRouteCliFixture({
    running: true,
    branchOnly: true,
    dnsMode: "unconfigured",
  });
  const status = async (extra: readonly string[]) => {
    const result = await fixture.runCli([
      "status",
      "--project",
      "route-demo",
      "--json",
      ...extra,
    ]);
    expect(result.code, result.stderr).toBe(0);
    const parsed = JSON.parse(result.stdout) as {
      readonly projects: readonly {
        readonly status: string;
        readonly routes: readonly RouteStatus[];
      }[];
    };
    expect(parsed.projects).toHaveLength(1);
    return parsed.projects[0];
  };

  const base = await status([]);
  expect(base?.status).toBe("stopped");
  expect(base?.routes.map((route) => route.host).sort()).toEqual([
    `api.${PROJECT_HOST}`,
    PROJECT_HOST,
  ]);
  expect(base?.routes.every((route) => route.serving === false)).toBe(true);

  const copy = await status(["--branch", "feat"]);
  expect(copy?.status).toBe("running");
  const routes = new Map(copy?.routes.map((route) => [route.url, route]));
  expect(copy?.routes).toHaveLength(5);
  expect([...routes.keys()].sort()).toEqual([
    `http://${COPY_HOST}:8088`,
    `https://extra.${COPY_HOST}`,
    `https://${COPY_HOST}`,
    `https://grpc.${COPY_HOST}`,
    `https://retired.${COPY_HOST}`,
  ]);
  expect(routes.get(`https://${COPY_HOST}`)).toMatchObject({
    serving: true,
    loopback_url: `https://${HOST_LOOPBACK}:4443`,
  });
  for (const url of [
    `https://extra.${COPY_HOST}`,
    `http://${COPY_HOST}:8088`,
  ]) {
    expect(routes.get(url)).toMatchObject({
      serving: true,
      loopback_url: `http://${HOST_LOOPBACK}:3456`,
    });
  }
  const grpc = routes.get(`https://grpc.${COPY_HOST}`);
  expect(grpc?.serving).toBe(true);
  expect(grpc?.loopback_url).toBeUndefined();
  const retired = routes.get(`https://retired.${COPY_HOST}`);
  expect(retired?.serving).toBe(false);
  expect(retired?.loopback_url).toBeUndefined();
  const details = await fixture.runCli([
    "status",
    "--project",
    "route-demo",
    "--branch",
    "feat",
  ]);
  expect(details.code, details.stderr).toBe(0);
  expect(details.stdout).toContain(`https://${COPY_HOST}`);
  expect(details.stdout).toContain(`https://extra.${COPY_HOST}`);
  expect(details.stdout).toContain(`http://${COPY_HOST}:8088`);
  expect(details.stdout).not.toContain(`${HOST_LOOPBACK}:9999`);
  expect(details.stdout).not.toContain(`https://${PROJECT_HOST}`);
  expect(details.stdout).not.toContain(`https://api.${PROJECT_HOST}`);
}, 90_000);

test("HACK-3261: with the project stopped, status and open never show any route as live", async () => {
  const fixture = await createRouteCliFixture({
    running: false,
    dnsMode: "unconfigured",
  });

  const statusJson = await fixture.runCli([
    "status",
    "--project",
    "route-demo",
    "--json",
  ]);
  expect(statusJson.code, statusJson.stderr).toBe(0);
  const statusParsed = JSON.parse(statusJson.stdout) as {
    readonly projects: readonly {
      readonly name: string;
      readonly status: string;
      readonly routes?: readonly RouteStatus[];
    }[];
  };
  const project = statusParsed.projects.find(
    (entry) => entry.name === "route-demo"
  );
  expect(project?.status).toBe("stopped");
  expect(project?.routes?.length).toBeGreaterThanOrEqual(2);
  for (const route of project?.routes ?? []) {
    expect(route.serving).toBe(false);
    expect(route.dns).toBe("unconfigured");
    expect(route.dns_fix_command).toBe("hack global install");
    expect(route.loopback_url).toBeUndefined();
  }

  const statusHuman = await fixture.runCli([
    "status",
    "--project",
    "route-demo",
  ]);
  expect(statusHuman.code, statusHuman.stderr).toBe(0);
  expect(statusHuman.stdout).toContain("Routes");
  expect(statusHuman.stdout).toContain("not serving");
  expect(statusHuman.stdout).toContain("unconfigured");
  expect(statusHuman.stdout).toContain("hack global install");
  expect(statusHuman.stdout).not.toContain("http://127.0.0.1:3456");

  const openJson = await fixture.runCli(["open", "--json"]);
  expect(openJson.code, openJson.stderr).toBe(0);
  const openParsed = JSON.parse(openJson.stdout) as Record<string, unknown>;
  expect(openParsed.url).toBe("https://route-demo.hack.local");
  expect(openParsed.serving).toBe(false);
  expect(openParsed.dns).toBe("unconfigured");
  expect(openParsed.dns_fix_command).toBe("hack global install");
  expect(openParsed.loopback_url).toBeUndefined();

  const externalOpen = await fixture.runCli([
    "open",
    "https://example.com",
    "--json",
  ]);
  expect(externalOpen.code, externalOpen.stderr).toBe(0);
  const externalParsed = JSON.parse(externalOpen.stdout) as Record<
    string,
    unknown
  >;
  expect(externalParsed.url).toBe("https://example.com");
  expect(externalParsed.serving).toBeUndefined();
  expect(externalParsed.dns_fix_command).toBeUndefined();
  expect(externalParsed.loopback_url).toBeUndefined();
}, 90_000);

test("HACK-3261: with DNS unconfigured on a running project, up, status, and open include DNS state, fix command, and loopback URL", async () => {
  const fixture = await createRouteCliFixture({
    running: true,
    dnsMode: "unconfigured",
  });

  const upJson = await fixture.runCli(["up", "--json"]);
  expect(upJson.code, upJson.stderr).toBe(0);
  const upParsed = JSON.parse(upJson.stdout) as {
    readonly ok: boolean;
    readonly data: {
      readonly routes?: readonly RouteStatus[];
    };
  };
  expect(upParsed.ok).toBe(true);
  const webRoute = upParsed.data.routes?.find(
    (route) => route.url === "https://route-demo.hack.local"
  );
  expect(webRoute).toEqual({
    url: "https://route-demo.hack.local",
    host: "route-demo.hack.local",
    service: "web",
    serving: true,
    dns: "unconfigured",
    dns_fix_command: "hack global install",
    loopback_url: "http://127.0.0.1:3456",
  });
  const apiRoute = upParsed.data.routes?.find(
    (route) => route.url === "https://api.route-demo.hack.local"
  );
  expect(apiRoute).toEqual({
    url: "https://api.route-demo.hack.local",
    host: "api.route-demo.hack.local",
    service: "api",
    serving: true,
    dns: "unconfigured",
    dns_fix_command: "hack global install",
  });

  const upText = await fixture.runCli(["up", "--detach"]);
  expect(upText.code, upText.stderr).toBe(0);
  expect(upText.stdout).toContain(
    "https://route-demo.hack.local [web]  serving · dns: unconfigured -> loopback: http://127.0.0.1:3456"
  );
  expect(upText.stdout).toContain("Fix DNS: hack global install");

  const statusJson = await fixture.runCli([
    "status",
    "--project",
    "route-demo",
    "--json",
  ]);
  expect(statusJson.code, statusJson.stderr).toBe(0);
  const statusParsed = JSON.parse(statusJson.stdout) as {
    readonly projects: readonly {
      readonly name: string;
      readonly routes?: readonly RouteStatus[];
    }[];
  };
  const statusWeb = statusParsed.projects
    .find((entry) => entry.name === "route-demo")
    ?.routes?.find((route) => route.url === "https://route-demo.hack.local");
  expect(statusWeb).toEqual({
    url: "https://route-demo.hack.local",
    host: "route-demo.hack.local",
    service: "web",
    serving: true,
    dns: "unconfigured",
    dns_fix_command: "hack global install",
    loopback_url: "http://127.0.0.1:3456",
  });

  const openJson = await fixture.runCli(["open", "--json"]);
  expect(openJson.code, openJson.stderr).toBe(0);
  const openParsed = JSON.parse(openJson.stdout) as Record<string, unknown>;
  expect(openParsed.url).toBe("https://route-demo.hack.local");
  expect(openParsed.serving).toBe(true);
  expect(openParsed.dns).toBe("unconfigured");
  expect(openParsed.dns_fix_command).toBe("hack global install");
  expect(openParsed.loopback_url).toBe("http://127.0.0.1:3456");
}, 90_000);

test("HACK-3261: wrong DNS address reports resolved_addresses, fix command, and loopback URL across up and status", async () => {
  const wrongFixture = await createRouteCliFixture({
    running: true,
    dnsMode: "wrong_address",
  });

  const wrongUp = await wrongFixture.runCli(["up", "--json"]);
  expect(wrongUp.code, wrongUp.stderr).toBe(0);
  const wrongUpParsed = JSON.parse(wrongUp.stdout) as {
    readonly data: { readonly routes?: readonly RouteStatus[] };
  };
  const wrongWeb = wrongUpParsed.data.routes?.find(
    (route) => route.url === "https://route-demo.hack.local"
  );
  expect(wrongWeb).toEqual({
    url: "https://route-demo.hack.local",
    host: "route-demo.hack.local",
    service: "web",
    serving: true,
    dns: "wrong_address",
    resolved_addresses: ["198.51.100.42"],
    dns_fix_command: "hack global install",
    loopback_url: "http://127.0.0.1:3456",
  });

  const wrongStatusText = await wrongFixture.runCli([
    "status",
    "--project",
    "route-demo",
  ]);
  expect(wrongStatusText.code, wrongStatusText.stderr).toBe(0);
  expect(wrongStatusText.stdout).toContain("wrong address");
  expect(wrongStatusText.stdout).toContain("http://127.0.0.1:3456");
  expect(wrongStatusText.stdout).toContain("hack global install");

  const externalOpen = await wrongFixture.runCli([
    "open",
    "https://example.com",
    "--json",
  ]);
  expect(externalOpen.code, externalOpen.stderr).toBe(0);
  expect(JSON.parse(externalOpen.stdout)).toEqual({
    url: "https://example.com",
  });
}, 90_000);

test("HACK-3261: resolving DNS reports clean routes across up and open without fix commands or loopback fallback", async () => {
  const okFixture = await createRouteCliFixture({
    running: true,
    dnsMode: "resolves",
  });

  const okOpen = await okFixture.runCli(["open", "--json"]);
  expect(okOpen.code, okOpen.stderr).toBe(0);
  expect(JSON.parse(okOpen.stdout)).toEqual({
    url: "https://route-demo.hack.local",
    serving: true,
    dns: "resolves",
  });

  const okUp = await okFixture.runCli(["up", "--json"]);
  expect(okUp.code, okUp.stderr).toBe(0);
  const okUpParsed = JSON.parse(okUp.stdout) as {
    readonly data: { readonly routes?: readonly RouteStatus[] };
  };
  const okWeb = okUpParsed.data.routes?.find(
    (route) => route.url === "https://route-demo.hack.local"
  );
  expect(okWeb).toEqual({
    url: "https://route-demo.hack.local",
    host: "route-demo.hack.local",
    service: "web",
    serving: true,
    dns: "resolves",
  });
}, 90_000);

test("HACK-3261: native status routes preserve the configured native HTTPS port", async () => {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "hack-native-route-port-"))
  );
  tempRoots.push(root);
  const projectDir = join(root, ".hack");
  const nativeHome = join(root, "native-home");
  await mkdir(projectDir, { recursive: true, mode: 0o700 });
  await mkdir(nativeHome, { recursive: true, mode: 0o700 });
  await writeFile(
    join(projectDir, "hack.config.json"),
    JSON.stringify({
      name: "native-port-demo",
      dev_host: "native-port-demo.hack.local",
    })
  );
  await writeFile(
    join(projectDir, "docker-compose.yml"),
    [
      "services:",
      "  web:",
      "    image: example/web:1",
      "    labels:",
      "      caddy: native-port-demo.hack.local",
      "      caddy.reverse_proxy: '{{upstreams 3000}}'",
      "",
    ].join("\n")
  );

  const observed: NativeProjectPsResult = {
    backend: "native",
    status: "observed",
    run: "a".repeat(32),
    phase: "ready-observed",
    items: [
      {
        service: "web",
        container: "1".repeat(64),
        phase: "started",
        state: "running",
        health: "healthy",
        exitCode: null,
      },
    ],
    ports: [
      {
        service: "web",
        port: 9229,
        target: 9229,
        state: "observed",
      },
      {
        service: "web",
        port: 3456,
        target: 3000,
        state: "observed",
      },
    ],
  };

  const prevBinary = process.env.HACK_NATIVE_CADDY_BINARY;
  const prevSha = process.env.HACK_NATIVE_CADDY_SHA256;
  const prevPort = process.env.HACK_NATIVE_HTTPS_PORT;
  process.env.HACK_NATIVE_CADDY_BINARY = "/opt/candidate/caddy";
  process.env.HACK_NATIVE_CADDY_SHA256 = "a".repeat(64);
  process.env.HACK_NATIVE_HTTPS_PORT = "18443";

  let out = "";
  const originalWrite = process.stdout.write;
  process.stdout.write = ((chunk: string | Uint8Array) => {
    out += typeof chunk === "string" ? chunk : new TextDecoder().decode(chunk);
    return true;
  }) as typeof process.stdout.write;

  try {
    const code = await __testOnlyProjectsCommand.runNativeStatus({
      serviceReady: async () => false,
      readRegistry: async () => ({ version: 1, projects: [] }),
      cwd: root,
      native: { binary: "/opt/candidate/hack-native", home: nativeHome },
      projectOpt: undefined,
      json: true,
      authored: async () => null,
      ps: async () => observed,
    });
    expect(code).toBe(0);
  } finally {
    process.stdout.write = originalWrite;
    if (prevBinary === undefined) {
      Reflect.deleteProperty(process.env, "HACK_NATIVE_CADDY_BINARY");
    } else {
      process.env.HACK_NATIVE_CADDY_BINARY = prevBinary;
    }
    if (prevSha === undefined) {
      Reflect.deleteProperty(process.env, "HACK_NATIVE_CADDY_SHA256");
    } else {
      process.env.HACK_NATIVE_CADDY_SHA256 = prevSha;
    }
    if (prevPort === undefined) {
      Reflect.deleteProperty(process.env, "HACK_NATIVE_HTTPS_PORT");
    } else {
      process.env.HACK_NATIVE_HTTPS_PORT = prevPort;
    }
  }

  const parsed = JSON.parse(out) as {
    readonly ok: boolean;
    readonly data: { readonly routes?: readonly RouteStatus[] };
  };
  expect(parsed.ok).toBe(true);
  expect(parsed.data.routes).toHaveLength(1);
  expect(parsed.data.routes?.[0]?.url).toBe(
    "https://native-port-demo.hack.local:18443"
  );
  expect(parsed.data.routes?.[0]?.service).toBe("web");
  expect(parsed.data.routes?.[0]?.serving).toBe(true);
});

test("HACK-3261: hack open never reports serving: false for include-only or unparseable compose files", async () => {
  const includeFixture = await createRouteCliFixture({
    running: true,
    dnsMode: "resolves",
    composeYaml: "name: route-demo\ninclude:\n  - ./base.yml\n",
  });
  const includeOpen = await includeFixture.runCli(["open", "--json"]);
  expect(includeOpen.code, includeOpen.stderr).toBe(0);
  expect(JSON.parse(includeOpen.stdout)).toEqual({
    url: "https://route-demo.hack.local",
    serving: true,
    dns: "resolves",
  });

  const brokenFixture = await createRouteCliFixture({
    running: true,
    dnsMode: "resolves",
    composeYaml: "name: route-demo\nservices: [unclosed\n",
  });
  const brokenOpen = await brokenFixture.runCli(["open", "--json"]);
  expect(brokenOpen.code, brokenOpen.stderr).toBe(0);
  expect(JSON.parse(brokenOpen.stdout)).toEqual({
    url: "https://route-demo.hack.local",
    serving: "unknown",
    dns: "resolves",
  });
}, 90_000);

test("HACK-3261: hack open inspects explicit project URLs with the native backend when native runtime is selected", async () => {
  const nativeFixture = await createRouteCliFixture({
    running: false,
    dnsMode: "unconfigured",
    nativePs: {
      backend: "native",
      status: "observed",
      run: "b".repeat(32),
      phase: "ready-observed",
      items: [
        {
          service: "web",
          container: "2".repeat(64),
          phase: "started",
          state: "running",
          health: "healthy",
          exitCode: null,
        },
      ],
      ports: [
        {
          service: "web",
          port: 3456,
          target: 3000,
          state: "observed",
        },
      ],
    },
  });

  const explicitOpen = await nativeFixture.runCli([
    "open",
    "https://route-demo.hack.local:18443",
    "--json",
  ]);
  expect(explicitOpen.code, explicitOpen.stderr).toBe(0);
  const parsed = JSON.parse(explicitOpen.stdout) as Record<string, unknown>;
  expect(parsed.url).toBe("https://route-demo.hack.local:18443");
  expect(parsed.serving).toBe(true);
  expect(parsed.dns).toBe("unconfigured");
  expect(parsed.dns_fix_command).toBe("hack doctor --fix");
  expect(parsed.loopback_url).toBe("http://127.0.0.1:3456");
}, 90_000);

test("HACK-3261: loopback_url requires an observed runtime publication and never falls back to unapplied Compose YAML ports", async () => {
  expect(
    extractLoopbackPublicationsFromComposePsEntry({
      Publishers: [
        { URL: "::1", TargetPort: 3000, PublishedPort: 3456, Protocol: "tcp" },
        {
          URL: "10.0.0.2",
          TargetPort: 80,
          PublishedPort: 8080,
          Protocol: "tcp",
        },
        {
          URL: "127.0.0.1",
          TargetPort: 53,
          PublishedPort: 5353,
          Protocol: "udp",
        },
      ],
    })
  ).toEqual([{ host: "::1", port: 3456, targetPort: 3000 }]);

  const fixture = await createRouteCliFixture({
    running: true,
    dnsMode: "unconfigured",
    webPublishedPorts: false,
  });

  const upJson = await fixture.runCli(["up", "--json"]);
  expect(upJson.code, upJson.stderr).toBe(0);
  const upParsed = JSON.parse(upJson.stdout) as {
    readonly data: { readonly routes?: readonly RouteStatus[] };
  };
  const upWeb = upParsed.data.routes?.find(
    (route) => route.url === "https://route-demo.hack.local"
  );
  expect(upWeb?.serving).toBe(true);
  expect(upWeb?.dns).toBe("unconfigured");
  expect(upWeb?.loopback_url).toBeUndefined();

  const statusJson = await fixture.runCli([
    "status",
    "--project",
    "route-demo",
    "--json",
  ]);
  expect(statusJson.code, statusJson.stderr).toBe(0);
  const statusParsed = JSON.parse(statusJson.stdout) as {
    readonly projects: readonly {
      readonly name: string;
      readonly routes?: readonly RouteStatus[];
    }[];
  };
  const statusWeb = statusParsed.projects
    .find((entry) => entry.name === "route-demo")
    ?.routes?.find((route) => route.url === "https://route-demo.hack.local");
  expect(statusWeb?.serving).toBe(true);
  expect(statusWeb?.dns).toBe("unconfigured");
  expect(statusWeb?.loopback_url).toBeUndefined();

  const openJson = await fixture.runCli(["open", "--json"]);
  expect(openJson.code, openJson.stderr).toBe(0);
  const openParsed = JSON.parse(openJson.stdout) as Record<string, unknown>;
  expect(openParsed.serving).toBe(true);
  expect(openParsed.dns).toBe("unconfigured");
  expect(openParsed.loopback_url).toBeUndefined();
}, 90_000);

test("HACK-3261: hack open inspects native-format routes for stopped, running, and unavailable observation states", async () => {
  const runNativeAuthoredOpenCase = async (opts: {
    readonly observation: "stopped" | "running" | "unavailable";
    readonly dnsMode: "resolves" | "unconfigured";
    readonly args: readonly string[];
  }) => {
    const root = await realpath(
      await mkdtemp(join(tmpdir(), "hack-native-authored-route-"))
    );
    tempRoots.push(root);
    const home = join(root, "home");
    const hackHome = join(home, ".hack");
    const binDir = join(root, "bin");
    const projectRoot = join(root, "project");
    const openedMarker = join(root, "opened-url.txt");
    await mkdir(hackHome, { recursive: true });
    await mkdir(binDir, { recursive: true });
    await mkdir(join(projectRoot, ".hack"), { recursive: true });

    const openerStub = `#!/bin/sh
printf '%s' "$1" > ${JSON.stringify(openedMarker)}
exit 0
`;
    for (const name of ["open", "xdg-open"]) {
      const stubPath = join(binDir, name);
      await writeFile(stubPath, openerStub);
      await chmod(stubPath, 0o755);
    }

    const resolverReply =
      opts.dnsMode === "resolves"
        ? `{ exitCode: 0, stdout: command[0] === "getent" ? "127.0.0.1 STREAM route\\n" : "name: route\\nip_address: 127.0.0.1\\n", stderr: "" }`
        : `{ exitCode: command[0] === "getent" ? 2 : 0, stdout: "", stderr: "" }`;
    const runtimeSelectionExpr =
      opts.observation === "unavailable"
        ? `() => { throw new Error("native runtime binary unavailable"); }`
        : `() => ({ binary: "/opt/candidate/hack-native", home: ${JSON.stringify(join(root, "native-home"))} })`;
    const authoredPsBody =
      opts.observation === "running"
        ? {
            backend: "native",
            status: "observed",
            run: "c".repeat(32),
            phase: "ready-observed",
            items: [
              {
                service: "web",
                container: "3".repeat(64),
                state: "running",
                health: "healthy",
                exitCode: null,
              },
            ],
          }
        : {
            backend: "native",
            status: "not_started",
            run: null,
            phase: null,
            items: [],
          };

    const preload = join(root, "native-authored-open-preload.ts");
    await writeFile(
      preload,
      `import { mock } from "bun:test";
const shell = { ...await import(${JSON.stringify(SHELL_MODULE)}) };
const execute = shell.exec;
mock.module(${JSON.stringify(SHELL_MODULE)}, () => ({
  ...shell,
  exec: async (command, options) => {
    if (command[0] === "getent" || command[0] === "/usr/bin/dscacheutil") {
      return ${resolverReply};
    }
    return execute(command, options);
  },
}));
const nativeOpen = { ...await import(${JSON.stringify(NATIVE_COMPOSE_OPEN_MODULE)}) };
mock.module(${JSON.stringify(NATIVE_COMPOSE_OPEN_MODULE)}, () => ({
  ...nativeOpen,
  tryNativeComposeOpenResult: async () => ({
    kind: "authored",
    url: "https://native-app.hack.local:18443",
    projectRoot: ${JSON.stringify(projectRoot)},
    service: "web",
    devHost: "native-app.hack.local",
    httpsPort: 18443,
    preferredHostname: "native-app.hack.local",
  }),
}));
const nativeClient = { ...await import(${JSON.stringify(NATIVE_CLIENT_MODULE)}) };
mock.module(${JSON.stringify(NATIVE_CLIENT_MODULE)}, () => ({
  ...nativeClient,
  resolveNativeRuntimeSelection: ${runtimeSelectionExpr},
}));
const nativeAuthoredObserve = { ...await import(${JSON.stringify(NATIVE_AUTHORED_OBSERVE_MODULE)}) };
mock.module(${JSON.stringify(NATIVE_AUTHORED_OBSERVE_MODULE)}, () => ({
  ...nativeAuthoredObserve,
  nativeAuthoredProjectPs: async () => (${JSON.stringify(authoredPsBody)}),
}));
`
    );

    const child = Bun.spawn(
      [process.execPath, "--preload", preload, CLI, "open", ...opts.args],
      {
        cwd: projectRoot,
        env: {
          HOME: home,
          HACK_HOME: hackHome,
          HACK_DAEMON_AUTOSTART_DISABLE: "1",
          HACK_RUNTIME_BACKEND: "native",
          NO_COLOR: "1",
          PATH: `${binDir}:${process.env.PATH ?? "/usr/bin:/bin"}`,
        },
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    const opened = await Bun.file(openedMarker).exists();
    const openedUrl = opened ? await Bun.file(openedMarker).text() : null;
    return { code, stdout, stderr, opened, openedUrl };
  };

  const stoppedJson = await runNativeAuthoredOpenCase({
    observation: "stopped",
    dnsMode: "unconfigured",
    args: ["--json"],
  });
  expect(stoppedJson.code, stoppedJson.stderr).toBe(0);
  expect(JSON.parse(stoppedJson.stdout)).toMatchObject({
    url: "https://native-app.hack.local:18443",
    serving: false,
    dns: "unconfigured",
    dns_fix_command: "hack doctor --fix",
  });

  const stoppedHuman = await runNativeAuthoredOpenCase({
    observation: "stopped",
    dnsMode: "resolves",
    args: [],
  });
  expect(stoppedHuman.code, stoppedHuman.stderr).toBe(0);
  expect(stoppedHuman.opened).toBe(false);
  expect(stoppedHuman.stdout).toContain("not serving");

  const runningJson = await runNativeAuthoredOpenCase({
    observation: "running",
    dnsMode: "resolves",
    args: ["--json"],
  });
  expect(runningJson.code, runningJson.stderr).toBe(0);
  expect(JSON.parse(runningJson.stdout)).toEqual({
    url: "https://native-app.hack.local:18443",
    serving: true,
    dns: "resolves",
  });

  const runningHuman = await runNativeAuthoredOpenCase({
    observation: "running",
    dnsMode: "resolves",
    args: [],
  });
  expect(runningHuman.code, runningHuman.stderr).toBe(0);
  expect(runningHuman.opened).toBe(true);
  expect(runningHuman.openedUrl).toBe("https://native-app.hack.local:18443");

  const unavailableJson = await runNativeAuthoredOpenCase({
    observation: "unavailable",
    dnsMode: "unconfigured",
    args: ["--json"],
  });
  expect(unavailableJson.code, unavailableJson.stderr).toBe(0);
  expect(JSON.parse(unavailableJson.stdout)).toMatchObject({
    url: "https://native-app.hack.local:18443",
    serving: "unknown",
    dns: "unconfigured",
    dns_fix_command: "hack doctor --fix",
  });
}, 90_000);

test("HACK-3261: hack status inspects routes for native-format projects on the native backend", async () => {
  const runNativeAuthoredStatusCase = async (opts: {
    readonly observation: "running" | "stopped";
    readonly dnsMode: "resolves" | "unconfigured";
    readonly args: readonly string[];
  }) => {
    const root = await realpath(await mkdtemp("/tmp/hack-routes-"));
    tempRoots.push(root);
    const home = join(root, "home");
    const hackHome = join(home, ".hack");
    expect(
      daemonSocketsFitInDir({
        dir: join(hackHome, "daemon"),
        platform: "darwin",
      })
    ).toBe(true);
    const projectRoot = join(root, "project");
    await mkdir(hackHome, { recursive: true });
    await mkdir(join(projectRoot, ".hack"), { recursive: true });
    await writeFile(
      join(projectRoot, ".hack", "hack.project.json"),
      JSON.stringify({ schema_version: 1, name: "native-app" })
    );

    const resolverReply =
      opts.dnsMode === "resolves"
        ? `{ exitCode: 0, stdout: command[0] === "getent" ? "127.0.0.1 STREAM route\\n" : "name: route\\nip_address: 127.0.0.1\\n", stderr: "" }`
        : `{ exitCode: command[0] === "getent" ? 2 : 0, stdout: "", stderr: "" }`;
    const authoredPsBody =
      opts.observation === "running"
        ? {
            backend: "native",
            status: "observed",
            run: "d".repeat(32),
            phase: "ready-observed",
            items: [
              {
                service: "web",
                container: "4".repeat(64),
                state: "running",
                health: "healthy",
                exitCode: null,
                address: "https://native-app.hack.local:18443",
              },
            ],
          }
        : {
            backend: "native",
            status: "not_started",
            run: null,
            phase: null,
            items: [],
          };

    const preload = join(root, "native-authored-status-preload.ts");
    await writeFile(
      preload,
      `import { mock } from "bun:test";
const shell = { ...await import(${JSON.stringify(SHELL_MODULE)}) };
const execute = shell.exec;
mock.module(${JSON.stringify(SHELL_MODULE)}, () => ({
  ...shell,
  exec: async (command, options) => {
    if (command[0] === "getent" || command[0] === "/usr/bin/dscacheutil") {
      return ${resolverReply};
    }
    return execute(command, options);
  },
}));
const nativeClient = { ...await import(${JSON.stringify(NATIVE_CLIENT_MODULE)}) };
mock.module(${JSON.stringify(NATIVE_CLIENT_MODULE)}, () => ({
  ...nativeClient,
  resolveNativeRuntimeSelection: () => ({
    binary: "/opt/candidate/hack-native",
    home: ${JSON.stringify(join(root, "native-home"))},
  }),
}));
const nativeAuthoredObserve = { ...await import(${JSON.stringify(NATIVE_AUTHORED_OBSERVE_MODULE)}) };
mock.module(${JSON.stringify(NATIVE_AUTHORED_OBSERVE_MODULE)}, () => ({
  ...nativeAuthoredObserve,
  nativeAuthoredProjectPs: async () => { await Bun.write(${JSON.stringify(join(root, "observed"))}, "ps"); return (${JSON.stringify(authoredPsBody)}); },
}));
const nativeAuthoredOpen = { ...await import(${JSON.stringify(NATIVE_AUTHORED_OPEN_MODULE)}) };
mock.module(${JSON.stringify(NATIVE_AUTHORED_OPEN_MODULE)}, () => ({
  ...nativeAuthoredOpen,
  nativeAuthoredOpenTarget: async () => ({
    url: "https://native-app.hack.local:18443",
    service: "web",
    devHost: "native-app.hack.local",
    httpsPort: 18443,
    preferredHostname: "native-app.hack.local",
  }),
}));
`
    );

    const child = Bun.spawn(
      // The observed graph and DNS are fakes. Enter the same macOS dispatch
      // on Linux, where a production native request is correctly refused.
      [
        process.execPath,
        "--preload",
        resolve(import.meta.dir, "helpers/darwin-platform-preload.ts"),
        "--preload",
        preload,
        CLI,
        "status",
        ...opts.args,
      ],
      {
        cwd: projectRoot,
        env: privateCliEnv({
          root,
          home,
          env: {
            HACK_HOME: hackHome,
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
            HACK_RUNTIME_BACKEND: "native",
            NO_COLOR: "1",
            PATH: "/usr/bin:/bin",
          },
        }),
        timeout: 15_000,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    expect(await Bun.file(join(root, "observed")).text()).toBe("ps");
    return { code, stdout, stderr };
  };

  const runningJson = await runNativeAuthoredStatusCase({
    observation: "running",
    dnsMode: "unconfigured",
    args: ["--json"],
  });
  expect(runningJson.code, runningJson.stderr).toBe(0);
  const runningParsed = JSON.parse(runningJson.stdout) as {
    readonly ok: boolean;
    readonly data: { readonly routes?: readonly RouteStatus[] };
  };
  expect(runningParsed.ok).toBe(true);
  expect(runningParsed.data.routes).toEqual([
    {
      url: "https://native-app.hack.local:18443",
      host: "native-app.hack.local",
      service: "web",
      serving: true,
      dns: "unconfigured",
      dns_fix_command: "hack doctor --fix",
    },
  ]);

  const stoppedJson = await runNativeAuthoredStatusCase({
    observation: "stopped",
    dnsMode: "unconfigured",
    args: ["--json"],
  });
  expect(stoppedJson.code, stoppedJson.stderr).toBe(0);
  const stoppedParsed = JSON.parse(stoppedJson.stdout) as {
    readonly ok: boolean;
    readonly data: { readonly routes?: readonly RouteStatus[] };
  };
  expect(stoppedParsed.ok).toBe(true);
  expect(stoppedParsed.data.routes).toEqual([
    {
      url: "https://native-app.hack.local:18443",
      host: "native-app.hack.local",
      service: "web",
      serving: false,
      dns: "unconfigured",
      dns_fix_command: "hack doctor --fix",
    },
  ]);

  const stoppedHuman = await runNativeAuthoredStatusCase({
    observation: "stopped",
    dnsMode: "unconfigured",
    args: [],
  });
  expect(stoppedHuman.code, stoppedHuman.stderr).toBe(0);
  expect(stoppedHuman.stdout).toContain("https://native-app.hack.local:18443");
  expect(stoppedHuman.stdout).toContain("not serving");
  expect(stoppedHuman.stdout).toContain("dns: unconfigured");
  expect(stoppedHuman.stdout).toContain("hack doctor --fix");
}, 90_000);

function makeBaseProjectView(
  overrides: Partial<ProjectView> = {}
): ProjectView {
  return {
    name: "sample-app",
    devHost: "sample-app.hack.local",
    repoRoot: "/tmp/sample-app",
    projectDir: "/tmp/sample-app/.hack",
    ownership: null,
    definedServices: ["web", "api"],
    extensionsEnabled: null,
    features: null,
    serviceHosts: {
      web: ["sample-app.hack.local"],
      api: ["api.sample-app.hack.local"],
    },
    runtimeConfigured: true,
    runtimeStatus: "stopped",
    runtime: null,
    branchRuntime: [],
    sessions: [],
    lifecycle: null,
    worktrees: null,
    kind: "registered",
    status: "stopped",
    ...overrides,
  };
}

test("global status route inspection derives native serving from native observation even when Docker status is stopped", async () => {
  const legacyOnNative = makeBaseProjectView({
    engineSelection: { engine: "native", engine_source: "project" },
    status: "stopped",
    runtimeStatus: "stopped",
    observation: {
      backend: "native",
      state: "running",
      state_reason: null,
      started_at: "2026-04-20T00:00:00.000Z",
      services: [
        {
          name: "web",
          state: "running",
          ready: true,
          completed: null,
          health: null,
          exit_code: null,
          started_at: "2026-04-20T00:00:00.000Z",
        },
        {
          name: "api",
          state: "stopped",
          ready: false,
          completed: null,
          health: null,
          exit_code: 0,
          started_at: null,
        },
      ],
    },
  });

  const serviceRoutes =
    await __testOnlyProjectsCommand.inspectProjectViewRoutes({
      view: legacyOnNative,
      runtimeOk: true,
      caddyIp: null,
      nativeHttpsPort: null,
      lookup: async () => ({ state: "no-answer" }),
    });
  expect(serviceRoutes).toEqual([
    {
      url: "https://sample-app.hack.local",
      host: "sample-app.hack.local",
      service: "web",
      serving: true,
      dns: "unconfigured",
      dns_fix_command: "hack doctor --fix",
    },
    {
      url: "https://api.sample-app.hack.local",
      host: "api.sample-app.hack.local",
      service: "api",
      serving: false,
      dns: "unconfigured",
      dns_fix_command: "hack doctor --fix",
    },
  ]);

  const fallbackRoutes =
    await __testOnlyProjectsCommand.inspectProjectViewRoutes({
      view: {
        ...legacyOnNative,
        serviceHosts: null,
        openUrl: { url: "https://sample-app.hack.local:18443", host: "dev" },
      },
      runtimeOk: true,
      caddyIp: null,
      nativeHttpsPort: null,
      lookup: async () => ({ state: "no-answer" }),
    });
  expect(fallbackRoutes).toEqual([
    {
      url: "https://sample-app.hack.local:18443",
      host: "sample-app.hack.local",
      service: null,
      serving: true,
      dns: "unconfigured",
      dns_fix_command: "hack doctor --fix",
    },
  ]);

  const unknownNativeRoutes =
    await __testOnlyProjectsCommand.inspectProjectViewRoutes({
      view: {
        ...legacyOnNative,
        observation: {
          backend: "native",
          state: "unknown",
          state_reason: "native-observer-required",
          started_at: null,
          services: [],
        },
      },
      runtimeOk: true,
      caddyIp: null,
      nativeHttpsPort: null,
      lookup: async () => ({ state: "no-answer" }),
    });
  expect(unknownNativeRoutes.map((route) => route.serving)).toEqual([
    "unknown",
    "unknown",
  ]);

  const serializedNativeRoutes =
    await __testOnlyProjectsCommand.inspectSerializedStatusRowRoutes({
      row: {
        engine: "native",
        backend: "native",
        state: "running",
        status: "stopped",
        runtime_status: "stopped",
        dev_host: "sample-app.hack.local",
        service_hosts: {
          web: ["sample-app.hack.local"],
          api: ["api.sample-app.hack.local"],
        },
        services: [
          { name: "web", state: "running" },
          { name: "api", state: "stopped" },
        ],
      },
      caddyIp: null,
      nativeHttpsPort: null,
      lookup: async () => ({ state: "no-answer" }),
    });
  expect(serializedNativeRoutes).toEqual(serviceRoutes);

  const degradedUnobservedView: ProjectView = {
    ...legacyOnNative,
    observation: {
      backend: "native",
      state: "degraded",
      state_reason: "native-runtime-degraded",
      started_at: null,
      services: [],
    },
  };
  const degradedServiceRoutes =
    await __testOnlyProjectsCommand.inspectProjectViewRoutes({
      view: degradedUnobservedView,
      runtimeOk: true,
      caddyIp: null,
      lookup: async () => ({ state: "no-answer" }),
    });
  expect(degradedServiceRoutes.map((route) => route.serving)).toEqual([
    "unknown",
    "unknown",
  ]);

  const degradedFallbackRoutes =
    await __testOnlyProjectsCommand.inspectProjectViewRoutes({
      view: {
        ...degradedUnobservedView,
        serviceHosts: null,
        openUrl: { url: "https://sample-app.hack.local:18443", host: "dev" },
      },
      runtimeOk: true,
      caddyIp: null,
      lookup: async () => ({ state: "no-answer" }),
    });
  expect(degradedFallbackRoutes.map((route) => route.serving)).toEqual([
    "unknown",
  ]);

  const serializedDegradedRoutes =
    await __testOnlyProjectsCommand.inspectSerializedStatusRowRoutes({
      row: {
        engine: "native",
        backend: "native",
        state: "degraded",
        state_reason: "native-runtime-degraded",
        status: "stopped",
        runtime_status: "stopped",
        dev_host: "sample-app.hack.local",
        service_hosts: {
          web: ["sample-app.hack.local"],
          api: ["api.sample-app.hack.local"],
        },
        services: [],
      },
      caddyIp: null,
      lookup: async () => ({ state: "no-answer" }),
    });
  expect(serializedDegradedRoutes.map((route) => route.serving)).toEqual([
    "unknown",
    "unknown",
  ]);

  const serializedDegradedFallback =
    await __testOnlyProjectsCommand.inspectSerializedStatusRowRoutes({
      row: {
        engine: "native",
        backend: "native",
        state: "degraded",
        state_reason: "native-runtime-degraded",
        status: "stopped",
        runtime_status: "stopped",
        dev_host: "sample-app.hack.local",
        open_url: "https://sample-app.hack.local:18443",
        services: [],
      },
      caddyIp: null,
      lookup: async () => ({ state: "no-answer" }),
    });
  expect(serializedDegradedFallback.map((route) => route.serving)).toEqual([
    "unknown",
  ]);

  const observedPartialDegraded =
    await __testOnlyProjectsCommand.inspectProjectViewRoutes({
      view: {
        ...legacyOnNative,
        observation: {
          backend: "native",
          state: "degraded",
          state_reason: null,
          started_at: "2026-04-20T00:00:00.000Z",
          services: [
            {
              name: "web",
              state: "running",
              ready: true,
              completed: null,
              health: null,
              exit_code: null,
              started_at: "2026-04-20T00:00:00.000Z",
            },
            {
              name: "api",
              state: "failed",
              ready: false,
              completed: null,
              health: null,
              exit_code: 1,
              started_at: null,
            },
          ],
        },
      },
      runtimeOk: true,
      caddyIp: null,
      lookup: async () => ({ state: "no-answer" }),
    });
  expect(observedPartialDegraded.map((route) => route.serving)).toEqual([
    true,
    false,
  ]);
});

test("global status route inspection selects Compose backend for native-format projects running on Compose", async () => {
  const nativeFormatOnCompose = makeBaseProjectView({
    projectFormat: "native",
    engineSelection: { engine: "compose", engine_source: "default" },
    status: "running",
    runtimeStatus: "running",
    serviceHosts: {
      web: ["sample-app.hack.local"],
    },
    runtime: {
      project: "sample-app",
      workingDir: "/tmp/sample-app",
      isGlobal: false,
      services: new Map([
        [
          "web",
          {
            service: "web",
            containers: [
              {
                id: "c1",
                project: "sample-app",
                service: "web",
                image: "sample-web:latest",
                state: "running",
                status: "Up 2 minutes",
                name: "sample-app-web-1",
                ports: "127.0.0.1:4321->3000/tcp",
                workingDir: "/tmp/sample-app",
                mounts: [],
                networks: [],
                labels: {},
              },
            ],
          },
        ],
      ]),
    },
    observation: {
      backend: "compose",
      state: "running",
      state_reason: null,
      started_at: "2026-04-20T00:00:00.000Z",
      services: [
        {
          name: "web",
          state: "running",
          ready: true,
          completed: null,
          health: null,
          exit_code: null,
          started_at: "2026-04-20T00:00:00.000Z",
        },
      ],
    },
  });

  const directRoutes = await __testOnlyProjectsCommand.inspectProjectViewRoutes(
    {
      view: nativeFormatOnCompose,
      runtimeOk: true,
      caddyIp: null,
      lookup: async () => ({ state: "no-answer" }),
    }
  );
  expect(directRoutes).toEqual([
    {
      url: "https://sample-app.hack.local",
      host: "sample-app.hack.local",
      service: "web",
      serving: true,
      dns: "unconfigured",
      dns_fix_command: "hack global install",
      loopback_url: "http://127.0.0.1:4321",
    },
  ]);

  const serializedComposeRoutes =
    await __testOnlyProjectsCommand.inspectSerializedStatusRowRoutes({
      row: {
        engine: "compose",
        backend: "compose",
        state: "running",
        status: "running",
        runtime_status: "running",
        dev_host: "sample-app.hack.local",
        service_hosts: {
          web: ["sample-app.hack.local"],
        },
        runtime: {
          project: "sample-app",
          services: [
            {
              service: "web",
              containers: [
                {
                  id: "c1",
                  state: "running",
                  ports: "127.0.0.1:4321->3000/tcp",
                },
              ],
            },
          ],
        },
      },
      caddyIp: null,
      lookup: async () => ({ state: "no-answer" }),
    });
  expect(serializedComposeRoutes).toEqual(directRoutes);
});

test("detached native up route inspection preserves unknown serving when warming and normalizes published loopback endpoints", async () => {
  const warmingRoutes = await inspectNativeDetachedReadyRoutes({
    readyUrl: "https://web-postgres.hack.local:18443",
    started: [],
    readiness: "warming",
    warming: ["web"],
    lookup: async () => ({ state: "no-answer" }),
  });
  expect(warmingRoutes).toEqual([
    {
      url: "https://web-postgres.hack.local:18443",
      host: "web-postgres.hack.local",
      service: null,
      serving: "unknown",
      dns: "unconfigured",
      dns_fix_command: "hack doctor --fix",
    },
  ]);
  expect(buildRouteHint(warmingRoutes[0] as RouteStatus)).not.toContain(
    "not serving"
  );

  let lookedUp = false;
  const loopbackRoutes = await inspectNativeDetachedReadyRoutes({
    readyUrl: "127.0.0.1:18080",
    started: ["web"],
    readiness: "ready",
    warming: [],
    lookup: async () => {
      lookedUp = true;
      return { state: "no-answer" };
    },
  });
  expect(lookedUp).toBe(false);
  expect(loopbackRoutes).toEqual([
    {
      url: "http://127.0.0.1:18080",
      host: "127.0.0.1",
      service: null,
      serving: true,
      dns: "resolves",
    },
  ]);

  let bareLookedUp = false;
  const bareDirect = await inspectRouteStatus({
    route: {
      url: "127.0.0.1:18080",
      service: null,
      serving: true,
    },
    backend: "native",
    lookup: async () => {
      bareLookedUp = true;
      return { state: "no-answer" };
    },
  });
  expect(bareLookedUp).toBe(false);
  expect(bareDirect).toEqual({
    url: "127.0.0.1:18080",
    host: "127.0.0.1",
    service: null,
    serving: true,
    dns: "resolves",
  });

  let localhostLookedUp = false;
  const bareLocalhost = await inspectRouteStatus({
    route: {
      url: "localhost:3000",
      service: null,
      serving: true,
    },
    backend: "native",
    lookup: async () => {
      localhostLookedUp = true;
      return { state: "no-answer" };
    },
  });
  expect(localhostLookedUp).toBe(false);
  expect(bareLocalhost).toEqual({
    url: "localhost:3000",
    host: "localhost",
    service: null,
    serving: true,
    dns: "resolves",
  });
});

test("native DNS validation requires the native HTTPS frontend bind address 127.0.0.1", async () => {
  const ipv6OnlyNative = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local:18443",
      service: "web",
      serving: true,
      directLoopback: { host: "127.0.0.1", port: 3456 },
    },
    backend: "native",
    lookup: async () => ({ state: "resolved", addresses: ["::1"] }),
  });
  expect(ipv6OnlyNative).toEqual({
    url: "https://app.hack.local:18443",
    host: "app.hack.local",
    service: "web",
    serving: true,
    dns: "wrong_address",
    resolved_addresses: ["::1"],
    dns_fix_command: "hack doctor --fix",
    loopback_url: "http://127.0.0.1:3456",
  });

  const altLoopbackNative = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local:18443",
      service: "web",
      serving: true,
    },
    backend: "native",
    lookup: async () => ({ state: "resolved", addresses: ["127.0.0.2"] }),
  });
  expect(altLoopbackNative.dns).toBe("wrong_address");
  expect(altLoopbackNative.resolved_addresses).toEqual(["127.0.0.2"]);
  expect(altLoopbackNative.dns_fix_command).toBe("hack doctor --fix");

  const ipv4Native = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local:18443",
      service: "web",
      serving: true,
    },
    backend: "native",
    lookup: async () => ({ state: "resolved", addresses: ["127.0.0.1"] }),
  });
  expect(ipv4Native.dns).toBe("resolves");
  expect(ipv4Native.dns_fix_command).toBeUndefined();

  const ipv6Compose = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local",
      service: "web",
      serving: true,
    },
    backend: "compose",
    lookup: async () => ({ state: "resolved", addresses: ["::1"] }),
  });
  expect(ipv6Compose.dns).toBe("resolves");
});

test("global status route discovery includes numbered Caddy site labels on both direct and serialized paths", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-numbered-caddy-"));
  tempRoots.push(root);
  const projectDir = join(root, ".hack");
  await mkdir(projectDir, { recursive: true });
  await writeFile(
    join(projectDir, "docker-compose.yml"),
    `services:
  web:
    image: nginx:alpine
    labels:
      caddy: app.hack.local
      caddy.reverse_proxy: "{{upstreams 3000}}"
      caddy_1: admin.app.hack.local
      caddy_1.reverse_proxy: "{{upstreams 4000}}"
`
  );

  const view = makeBaseProjectView({
    name: "numbered-app",
    devHost: "app.hack.local",
    repoRoot: root,
    projectDir,
    definedServices: ["web"],
    serviceHosts: {
      web: ["app.hack.local"],
    },
    status: "running",
    runtimeStatus: "running",
    runtime: {
      project: "numbered-app",
      workingDir: root,
      isGlobal: false,
      services: new Map([
        [
          "web",
          {
            service: "web",
            containers: [
              {
                id: "c-web",
                project: "numbered-app",
                service: "web",
                image: "nginx:alpine",
                state: "running",
                status: "Up 1 minute",
                name: "numbered-app-web-1",
                ports: "127.0.0.1:13000->3000/tcp, 127.0.0.1:14000->4000/tcp",
                workingDir: root,
                mounts: [],
                networks: [],
                labels: {},
              },
            ],
          },
        ],
      ]),
    },
  });

  const expected: readonly RouteStatus[] = [
    {
      url: "https://app.hack.local",
      host: "app.hack.local",
      service: "web",
      serving: true,
      dns: "unconfigured",
      dns_fix_command: "hack global install",
      loopback_url: "http://127.0.0.1:13000",
    },
    {
      url: "https://admin.app.hack.local",
      host: "admin.app.hack.local",
      service: "web",
      serving: true,
      dns: "unconfigured",
      dns_fix_command: "hack global install",
      loopback_url: "http://127.0.0.1:14000",
    },
  ];

  const directRoutes = await __testOnlyProjectsCommand.inspectProjectViewRoutes(
    {
      view,
      runtimeOk: true,
      caddyIp: null,
      lookup: async () => ({ state: "no-answer" }),
    }
  );
  expect(directRoutes).toEqual(expected);

  const serializedRoutes =
    await __testOnlyProjectsCommand.inspectSerializedStatusRowRoutes({
      row: {
        engine: "compose",
        backend: "compose",
        state: "running",
        status: "running",
        runtime_status: "running",
        dev_host: "app.hack.local",
        project_dir: projectDir,
        service_hosts: {
          web: ["app.hack.local"],
        },
        runtime: {
          project: "numbered-app",
          services: [
            {
              service: "web",
              containers: [
                {
                  id: "c-web",
                  state: "running",
                  ports: "127.0.0.1:13000->3000/tcp, 127.0.0.1:14000->4000/tcp",
                },
              ],
            },
          ],
        },
      },
      caddyIp: null,
      lookup: async () => ({ state: "no-answer" }),
    });
  expect(serializedRoutes).toEqual(expected);
});

test("global status keeps Compose caddyIp out of native DNS validation and preserves native HTTPS ports", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-global-native-port-"));
  tempRoots.push(root);
  const projectDir = join(root, ".hack");
  await mkdir(projectDir, { recursive: true });
  await writeFile(
    join(projectDir, "docker-compose.yml"),
    `services:
  web:
    image: nginx:alpine
    labels:
      caddy: native-global.hack.local
      caddy_1: admin.native-global.hack.local
`
  );

  const prevBinary = process.env.HACK_NATIVE_CADDY_BINARY;
  const prevSha = process.env.HACK_NATIVE_CADDY_SHA256;
  const prevPort = process.env.HACK_NATIVE_HTTPS_PORT;
  process.env.HACK_NATIVE_CADDY_BINARY = "/opt/candidate/caddy";
  process.env.HACK_NATIVE_CADDY_SHA256 = "a".repeat(64);
  process.env.HACK_NATIVE_HTTPS_PORT = "18443";

  const view = makeBaseProjectView({
    name: "native-global",
    devHost: "native-global.hack.local",
    repoRoot: root,
    projectDir,
    definedServices: ["web"],
    serviceHosts: {
      web: ["native-global.hack.local"],
    },
    engineSelection: { engine: "native", engine_source: "project" },
    status: "stopped",
    runtimeStatus: "stopped",
    observation: {
      backend: "native",
      state: "running",
      state_reason: null,
      started_at: "2026-04-20T00:00:00.000Z",
      services: [
        {
          name: "web",
          state: "running",
          ready: true,
          completed: null,
          health: null,
          exit_code: null,
          started_at: "2026-04-20T00:00:00.000Z",
        },
      ],
    },
  });

  const serializedRow = {
    name: "native-global",
    engine: "native",
    backend: "native",
    state: "running",
    status: "stopped",
    runtime_status: "stopped",
    dev_host: "native-global.hack.local",
    repo_root: root,
    project_dir: projectDir,
    service_hosts: {
      web: ["native-global.hack.local"],
    },
    services: [{ name: "web", state: "running" }],
  };

  try {
    const directResolving =
      await __testOnlyProjectsCommand.inspectProjectViewRoutes({
        view,
        runtimeOk: true,
        caddyIp: "172.30.0.2",
        lookup: async () => ({ state: "resolved", addresses: ["127.0.0.1"] }),
      });
    expect(directResolving).toEqual([
      {
        url: "https://native-global.hack.local:18443",
        host: "native-global.hack.local",
        service: "web",
        serving: true,
        dns: "resolves",
      },
      {
        url: "https://admin.native-global.hack.local:18443",
        host: "admin.native-global.hack.local",
        service: "web",
        serving: true,
        dns: "resolves",
      },
    ]);

    const serializedResolving =
      await __testOnlyProjectsCommand.inspectSerializedStatusRowRoutes({
        row: serializedRow,
        caddyIp: "172.30.0.2",
        lookup: async () => ({ state: "resolved", addresses: ["127.0.0.1"] }),
      });
    expect(serializedResolving).toEqual(directResolving);

    const directWrongCaddyIp =
      await __testOnlyProjectsCommand.inspectProjectViewRoutes({
        view,
        runtimeOk: true,
        caddyIp: "172.30.0.2",
        lookup: async () => ({ state: "resolved", addresses: ["172.30.0.2"] }),
      });
    expect(directWrongCaddyIp.map((route) => route.dns)).toEqual([
      "wrong_address",
      "wrong_address",
    ]);
    expect(directWrongCaddyIp[0]?.dns_fix_command).toBe("hack doctor --fix");

    const serializedWrongCaddyIp =
      await __testOnlyProjectsCommand.inspectSerializedStatusRowRoutes({
        row: serializedRow,
        caddyIp: "172.30.0.2",
        lookup: async () => ({ state: "resolved", addresses: ["172.30.0.2"] }),
      });
    expect(serializedWrongCaddyIp).toEqual(directWrongCaddyIp);

    const fallbackNativePort =
      await __testOnlyProjectsCommand.inspectProjectViewRoutes({
        view: {
          ...view,
          projectDir: null,
          serviceHosts: null,
          openUrl: { url: "https://native-global.hack.local", host: "dev" },
        },
        runtimeOk: true,
        caddyIp: "172.30.0.2",
        lookup: async () => ({ state: "resolved", addresses: ["127.0.0.1"] }),
      });
    expect(fallbackNativePort).toEqual([
      {
        url: "https://native-global.hack.local:18443",
        host: "native-global.hack.local",
        service: null,
        serving: true,
        dns: "resolves",
      },
    ]);

    const serializedFallbackNativePort =
      await __testOnlyProjectsCommand.inspectSerializedStatusRowRoutes({
        row: {
          ...serializedRow,
          project_dir: null,
          service_hosts: null,
          open_url: "https://native-global.hack.local",
        },
        caddyIp: "172.30.0.2",
        lookup: async () => ({ state: "resolved", addresses: ["127.0.0.1"] }),
      });
    expect(serializedFallbackNativePort).toEqual(fallbackNativePort);
  } finally {
    if (prevBinary === undefined) {
      Reflect.deleteProperty(process.env, "HACK_NATIVE_CADDY_BINARY");
    } else {
      process.env.HACK_NATIVE_CADDY_BINARY = prevBinary;
    }
    if (prevSha === undefined) {
      Reflect.deleteProperty(process.env, "HACK_NATIVE_CADDY_SHA256");
    } else {
      process.env.HACK_NATIVE_CADDY_SHA256 = prevSha;
    }
    if (prevPort === undefined) {
      Reflect.deleteProperty(process.env, "HACK_NATIVE_HTTPS_PORT");
    } else {
      process.env.HACK_NATIVE_HTTPS_PORT = prevPort;
    }
  }
});

test("global status filters wildcard and interpolated Caddy labels before merging routes", async () => {
  const root = await mkdtemp(join(tmpdir(), "hack-global-concrete-sites-"));
  tempRoots.push(root);
  const projectDir = join(root, ".hack");
  await mkdir(projectDir, { recursive: true });
  await writeFile(
    join(projectDir, "docker-compose.yml"),
    `services:
  web:
    image: nginx:alpine
    labels:
      caddy: "*.app.hack.local, \${APP_HOST}, {{ .Host }}, :80, app.hack.local"
      caddy_1: "admin.app.hack.local *.admin.app.hack.local"
  wildcard_only:
    image: nginx:alpine
    labels:
      caddy: "*.wild.hack.local, \${WILD_HOST}"
`
  );

  const webContainer = {
    id: "c-web",
    project: "concrete-sites",
    service: "web",
    workingDir: projectDir,
    image: "nginx:alpine",
    state: "running",
    status: "Up 1 minute",
    name: "concrete-web-1",
    ports: "",
    mounts: [],
    networks: [],
    labels: {},
  };
  const wildContainer = {
    id: "c-wild",
    project: "concrete-sites",
    service: "wildcard_only",
    workingDir: projectDir,
    image: "nginx:alpine",
    state: "running",
    status: "Up 1 minute",
    name: "concrete-wildcard_only-1",
    ports: "",
    mounts: [],
    networks: [],
    labels: {},
  };

  const lookedUpHosts: string[] = [];
  const lookup = async (hostname: string) => {
    lookedUpHosts.push(hostname);
    return { state: "resolved" as const, addresses: ["172.30.0.2"] };
  };

  const view = makeBaseProjectView({
    name: "concrete-sites",
    devHost: null,
    repoRoot: root,
    projectDir,
    definedServices: ["web", "wildcard_only"],
    serviceHosts: {
      web: [
        "*.app.hack.local",
        "${APP_HOST}",
        "{{ .Host }}",
        ":80",
        "app.hack.local",
      ],
      wildcard_only: ["*.wild.hack.local", "${WILD_HOST}"],
    },
    status: "running",
    runtimeStatus: "running",
    runtime: {
      project: "concrete-sites",
      workingDir: projectDir,
      isGlobal: false,
      services: new Map([
        ["web", { service: "web", containers: [webContainer] }],
        [
          "wildcard_only",
          { service: "wildcard_only", containers: [wildContainer] },
        ],
      ]),
    },
  });

  const directRoutes = await __testOnlyProjectsCommand.inspectProjectViewRoutes(
    {
      view,
      runtimeOk: true,
      caddyIp: "172.30.0.2",
      lookup,
    }
  );
  const expected = [
    {
      url: "https://app.hack.local",
      host: "app.hack.local",
      service: "web",
      serving: true,
      dns: "resolves" as const,
    },
    {
      url: "https://admin.app.hack.local",
      host: "admin.app.hack.local",
      service: "web",
      serving: true,
      dns: "resolves" as const,
    },
  ];
  expect(directRoutes).toEqual(expected);
  expect(lookedUpHosts).toEqual(["app.hack.local", "admin.app.hack.local"]);

  lookedUpHosts.length = 0;
  const serializedRoutes =
    await __testOnlyProjectsCommand.inspectSerializedStatusRowRoutes({
      row: {
        name: "concrete-sites",
        status: "running",
        runtime_status: "running",
        dev_host: null,
        repo_root: root,
        project_dir: projectDir,
        service_hosts: {
          web: [
            "*.app.hack.local",
            "${APP_HOST}",
            "{{ .Host }}",
            ":80",
            "app.hack.local",
          ],
          wildcard_only: ["*.wild.hack.local", "${WILD_HOST}"],
        },
        runtime: {
          project: "concrete-sites",
          services: [
            { service: "web", containers: [webContainer] },
            { service: "wildcard_only", containers: [wildContainer] },
          ],
        },
      },
      caddyIp: "172.30.0.2",
      lookup,
    });
  expect(serializedRoutes).toEqual(expected);
  expect(lookedUpHosts).toEqual(["app.hack.local", "admin.app.hack.local"]);

  // A project with only wildcard/template service labels and no concrete fallback emits no routes.
  lookedUpHosts.length = 0;
  const wildcardOnlyRoutes =
    await __testOnlyProjectsCommand.inspectProjectViewRoutes({
      view: {
        ...view,
        projectDir: null,
        devHost: "*.wild.hack.local",
        serviceHosts: {
          wildcard_only: ["*.wild.hack.local", "${WILD_HOST}"],
        },
      },
      runtimeOk: true,
      caddyIp: "172.30.0.2",
      lookup,
    });
  expect(wildcardOnlyRoutes).toEqual([]);
  expect(lookedUpHosts).toEqual([]);
});

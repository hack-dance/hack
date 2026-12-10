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
import {
  buildRouteHint,
  extractComposeServiceLoopbackPorts,
  extractLoopbackPortFromDockerPorts,
  formatRouteDnsState,
  formatRouteStatusLines,
  inspectRouteStatus,
  inspectRoutesStatus,
  type RouteStatus,
} from "../src/lib/route-status.ts";

const CLI = resolve(import.meta.dir, "../index.ts");
const SHELL_MODULE = resolve(import.meta.dir, "../src/lib/shell.ts");
const tempRoots: string[] = [];

afterEach(async () => {
  for (const dir of tempRoots.splice(0)) {
    await rm(dir, { recursive: true, force: true });
  }
});

test("route-status classifies resolves, unconfigured, and wrong_address across compose and native", async () => {
  const resolving = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local",
      service: "web",
      serving: true,
      directLoopbackPort: 3000,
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
      directLoopbackPort: 3000,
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
      directLoopbackPort: 3000,
    },
    backend: "compose",
    lookup: async () => ({ state: "no-answer" }),
  });
  expect(unconfiguredStopped.serving).toBe(false);
  expect(unconfiguredStopped.dns).toBe("unconfigured");
  expect(unconfiguredStopped.dns_fix_command).toBe("hack global install");
  expect(unconfiguredStopped.loopback_url).toBeUndefined();

  const wrongAddressNative = await inspectRouteStatus({
    route: {
      url: "https://app.hack.local:18443",
      service: "web",
      serving: true,
      directLoopbackPort: 3456,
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
      url: "https://app.v5.hack.gy:18443",
      service: "web",
      serving: true,
    },
    backend: "native",
    lookup: async () => ({ state: "no-answer" }),
  });
  expect(customNative.dns_fix_command).toBe(
    "hack global dns activate --domain v5.hack.gy"
  );
  expect(customNative.loopback_url).toBeUndefined();
});

test("route-status extracts loopback TCP ports from docker Ports and compose YAML", () => {
  expect(
    extractLoopbackPortFromDockerPorts(
      "0.0.0.0:3456->3000/tcp, [::]:3456->3000/tcp"
    )
  ).toBe(3456);
  expect(
    extractLoopbackPortFromDockerPorts("10.0.0.2:8080->80/tcp, 53/udp")
  ).toBeNull();
  expect(extractLoopbackPortFromDockerPorts("127.0.0.1:4100->4000/tcp")).toBe(
    4100
  );

  const composePorts = extractComposeServiceLoopbackPorts(`
services:
  web:
    ports:
      - "127.0.0.1:3456:3000"
  api:
    ports:
      - target: 8080
        published: 8444
        host_ip: 0.0.0.0
        protocol: tcp
  udp_only:
    ports:
      - "5353:5353/udp"
`);
  expect(composePorts.get("web")).toBe(3456);
  expect(composePorts.get("api")).toBe(8444);
  expect(composePorts.has("udp_only")).toBe(false);
});

test("inspectRoutesStatus caches DNS lookups per hostname", async () => {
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
});

type FixtureDnsMode = "unconfigured" | "wrong_address" | "resolves";

async function createRouteCliFixture(opts: {
  readonly running: boolean;
  readonly dnsMode: FixtureDnsMode;
}) {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-route-dns-")));
  tempRoots.push(root);
  const home = join(root, "home");
  const hackHome = join(home, ".hack");
  const binDir = join(root, "bin");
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

  const dockerStub = `#!/bin/sh
if [ "$1" = "info" ]; then
  printf 'docker-desktop\\n'
  exit 0
fi
if [ "$1" = "ps" ]; then
  ${
    opts.running
      ? `printf '%s\\n' '{"ID":"cid-web","Names":"route-demo-web-1","Image":"example/web:1","State":"running","Status":"Up 2 minutes","Ports":"127.0.0.1:3456->3000/tcp","Labels":"com.docker.compose.project=route-demo,com.docker.compose.service=web,com.docker.compose.project.working_dir=${projectDir},caddy=route-demo.hack.local"}'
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
          ? `printf '%s\\n' '{"ID":"cid-web","Service":"web","Name":"route-demo-web-1","State":"running","Health":"healthy","Status":"Up 2 minutes","ExitCode":0,"Ports":"127.0.0.1:3456->3000/tcp","Labels":"com.docker.compose.project=route-demo,com.docker.compose.project.working_dir=${projectDir}"}'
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
`
  );

  const env: Record<string, string> = {
    HOME: home,
    HACK_HOME: hackHome,
    HACK_DAEMON_AUTOSTART_DISABLE: "1",
    HACK_RUNTIME_BACKEND: "compose",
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
        container: "1".repeat(64),
        protocol: "tcp",
        port: 3456,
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

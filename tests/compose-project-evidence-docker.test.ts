import { expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm } from "node:fs/promises";
import { join, resolve } from "node:path";
import { resolveDaemonPaths } from "../src/daemon/paths.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

// Exercise the Docker client's own template engine and HTTP filters. The only
// endpoint is a test-owned Unix socket. No Docker service or VM is required.
test.skipIf(!Bun.which("docker"))(
  "Docker renders retained volume and stopped container labels",
  async () => {
    const root = await realpath(await mkdtemp("/tmp/hcd-"));
    const socket = join(root, "d.sock");
    expect(Buffer.byteLength(socket)).toBeLessThan(96);
    const cwd = join(root, "repo");
    const dir = join(cwd, ".hack");
    const project = "fixture";
    const label = "com.docker.compose.project";
    const calls: string[] = [];
    let mode = "volume";
    const server = Bun.serve({
      unix: socket,
      fetch(req) {
        const url = new URL(req.url);
        const path = url.pathname.replace(/^\/v[0-9.]+/, "");
        const filters = JSON.parse(url.searchParams.get("filters") ?? "{}");
        calls.push(path);
        if (path === "/_ping") {
          return new Response("OK", { headers: { "API-Version": "1.48" } });
        }
        if (req.method !== "GET") {
          return new Response(null, { status: 405 });
        }
        if (path === "/info") {
          return Response.json({ ID: "daemon-1" });
        }
        const match = filters.label?.[`${label}=${project}`] === true;
        if (
          path === "/containers/json" &&
          match &&
          url.searchParams.get("all") === "1"
        ) {
          return Response.json(
            mode === "container"
              ? [
                  {
                    Id: "a".repeat(64),
                    State: "exited",
                    Names: ["/fixture-db-1"],
                    Labels: {
                      [label]: project,
                      [`${label}.working_dir`]: dir,
                      "com.docker.compose.service": "db",
                    },
                  },
                ]
              : []
          );
        }
        if (path === "/volumes" && match) {
          return Response.json({
            Volumes:
              mode === "volume"
                ? [
                    {
                      Name: "fixture_db",
                      Driver: "local",
                      Labels: {
                        [label]: project,
                        "com.docker.compose.volume": "db",
                      },
                    },
                  ]
                : [],
          });
        }
        if (path === "/volumes" && filters.name?.fixture_db === true) {
          return Response.json({ Volumes: [] });
        }
        return new Response(null, { status: 400 });
      },
    });
    try {
      await mkdir(dir, { recursive: true, mode: 0o700 });
      await Bun.write(
        join(dir, "docker-compose.yml"),
        "name: fixture\nservices: {}\nvolumes:\n  db: {}\n"
      );
      const env = privateCliEnv({
        root,
        env: { DOCKER_HOST: `unix://${socket}` },
      });
      const paths = resolveDaemonPaths({ home: env.HOME });
      for (const path of [paths.socketPath, paths.daemonInternalSocketPath]) {
        expect(path.startsWith(root)).toBe(true);
        expect(Buffer.byteLength(path)).toBeLessThan(96);
      }
      const run = async (phase: string, command: string[]) => {
        calls.length = 0;
        const child = Bun.spawn(command, {
          cwd,
          env,
          stdin: "ignore",
          stdout: "pipe",
          stderr: "pipe",
          timeout: 10_000,
        });
        const [exit, stdout, stderr] = await Promise.all([
          child.exited,
          new Response(child.stdout).text(),
          new Response(child.stderr).text(),
        ]);
        expect(exit, `${phase} ${JSON.stringify(calls)} ${stderr}`).toBe(0);
        return stdout.trim();
      };
      // Start the real client once outside the selector's short read deadline.
      // A broken client or socket must fail setup. Each case must reach it again.
      const identity = await run("client setup", [
        "docker",
        "info",
        "--format",
        "{{.ID}}",
      ]);
      expect(identity).toBe("daemon-1");
      expect(calls).toContain("/info");
      const script = `
      import {resolveCliEngine,selectEngineProject} from ${JSON.stringify(resolve(import.meta.dir, "../src/cli/runtime-engine-selection.ts"))};
      const selected=await resolveCliEngine({selectProject:()=>selectEngineProject({cwd:process.cwd()}),defaultEngine:"native"});
      console.log(selected.engine);
    `;
      for (const scenario of ["volume", "container", "new"] as const) {
        mode = scenario;
        const engine = await run(scenario, [process.execPath, "-e", script]);
        expect(engine).toBe(scenario === "new" ? "native" : "compose");
        expect(calls.filter((path) => path === "/info")).toHaveLength(
          scenario === "new" ? 2 : 1
        );
        expect(calls).toContain("/containers/json");
        expect(calls.filter((path) => path === "/volumes")).toHaveLength(
          { new: 2, volume: 1, container: 0 }[scenario]
        );
      }
    } finally {
      await server.stop(true);
      await rm(root, { recursive: true, force: true });
    }
  },
  30_000
);

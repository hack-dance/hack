import {
  afterAll,
  afterEach,
  beforeAll,
  beforeEach,
  expect,
  test,
} from "bun:test";
import {
  appendFile,
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { readLinesFromStream } from "../src/ui/lines.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * HACK-1277: `hack logs --no-follow` reads Loki by default. A one-shot service
 * that exited before Alloy discovered it has no Loki entries, while
 * `docker compose logs` still has its output. The CLI must answer from compose
 * (implicit Loki) or hint at `--compose` (explicit Loki). A stub `docker` and an
 * in-process fake Loki stand in for the engine and the global logging stack.
 */
const CLI = resolve(import.meta.dir, "..", "index.ts");
const COMPOSE_LINE = "migrate-1  | migrations applied (from compose)";

const STUB = [
  "#!/bin/sh",
  'printf "%s\\n" "$*" >> "${0%/*}/../capture/docker-args.log"',
  'if [ "$1" = "compose" ]; then',
  '  case " $* " in',
  `    *" logs "*) printf "%s\\n" "${COMPOSE_LINE}"; exit 0 ;;`,
  "    *) exit 0 ;;",
  "  esac",
  "fi",
  "exit 0",
  "",
].join("\n");

let root: string;
let projectRoot: string;
let capture: string;
let lokiStreams: unknown[] = [];
/** When set, query_range answers with this failure instead of streams. */
let lokiFailure: "http-500" | "malformed-json" | "not-ready" | null = null;
const lokiQueries: string[] = [];
const tailQueries: string[] = [];
const tailSockets: { close: () => void }[] = [];
let onTailOpen: (() => void) | undefined;
const liveChildren: Bun.Subprocess[] = [];
let fakeLoki: ReturnType<typeof Bun.serve> | null = null;

beforeAll(() => {
  fakeLoki = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch(request, server) {
      const url = new URL(request.url);
      if (url.pathname === "/ready") {
        return new Response("ready", {
          status: lokiFailure === "not-ready" ? 503 : 200,
        });
      }
      if (url.pathname === "/loki/api/v1/tail") {
        tailQueries.push(url.searchParams.get("query") ?? "");
        if (server.upgrade(request, { data: undefined })) {
          return;
        }
        return new Response("upgrade failed", { status: 400 });
      }
      if (url.pathname === "/loki/api/v1/query_range") {
        lokiQueries.push(url.searchParams.get("query") ?? "");
        if (lokiFailure === "http-500") {
          return new Response("boom", { status: 500 });
        }
        if (lokiFailure === "malformed-json") {
          return new Response('{"status":"succ', {
            headers: { "content-type": "application/json" },
          });
        }
        return Response.json({
          status: "success",
          data: { resultType: "streams", result: lokiStreams },
        });
      }
      return new Response("not found", { status: 404 });
    },
    websocket: {
      // A quiet tail: Loki has nothing for the selector.
      open(ws) {
        tailSockets.push(ws);
        onTailOpen?.();
      },
      message() {
        // The tail endpoint ignores client messages.
      },
    },
  });
});

afterAll(() => {
  fakeLoki?.stop(true);
});

beforeEach(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-loki-empty-")));
  projectRoot = join(root, "project");
  capture = join(root, "capture");
  const hackDir = join(projectRoot, ".hack");
  await mkdir(hackDir, { recursive: true });
  await mkdir(capture);
  await mkdir(join(root, "bin"));
  await writeFile(join(root, "bin", "docker"), STUB);
  await chmod(join(root, "bin", "docker"), 0o755);
  await writeFile(
    join(hackDir, "hack.config.json"),
    `${JSON.stringify({
      name: "oneshot",
      dev_host: "oneshot.hack",
      internal: { dns: false, tls: false },
    })}\n`
  );
  await writeFile(
    join(hackDir, "docker-compose.yml"),
    [
      "services:",
      "  migrate:",
      "    image: alpine:3.22",
      '    command: ["echo", "migrations applied"]',
      "",
    ].join("\n")
  );
});

afterEach(async () => {
  lokiStreams = [];
  lokiFailure = null;
  lokiQueries.length = 0;
  tailQueries.length = 0;
  onTailOpen = undefined;
  for (const socket of tailSockets) {
    socket.close();
  }
  tailSockets.length = 0;
  // A follow test that fails early must not leave its CLI running.
  for (const child of liveChildren) {
    child.kill();
  }
  await Promise.all(liveChildren.map((child) => child.exited));
  liveChildren.length = 0;
  await rm(root, { recursive: true, force: true });
});

function spawnLogs(args: readonly string[], opts: { readonly cwd: string }) {
  const child = Bun.spawn([process.execPath, CLI, "logs", ...args], {
    cwd: opts.cwd,
    env: privateCliEnv({
      root,
      env: {
        PATH: `${join(root, "bin")}:/usr/bin:/bin`,
        HACK_NO_INTERACTIVE: "1",
        HACK_LOKI_URL: `http://127.0.0.1:${fakeLoki?.port ?? 0}`,
      },
    }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  liveChildren.push(child);
  return child;
}

async function runLogs(
  args: readonly string[],
  opts: { readonly cwd: string } = { cwd: projectRoot }
) {
  const child = spawnLogs(args, opts);
  const [exitCode, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  return { exitCode, stdout, stderr };
}

async function composeLogsCalls(): Promise<string[]> {
  const log = await readFile(join(capture, "docker-args.log"), "utf8").catch(
    () => ""
  );
  return log.split("\n").filter((line) => / logs( |$)/.test(line));
}

test("implicit Loki snapshot with no entries answers from docker compose logs", async () => {
  const result = await runLogs(["--no-follow", "migrate"]);

  expect(result.exitCode).toBe(0);
  expect(lokiQueries).toEqual(['{project="oneshot",service="migrate"}']);
  expect(result.stderr).toContain(
    'Loki returned no log entries for {project="oneshot",service="migrate"}; showing docker compose logs instead'
  );
  expect(result.stdout).toContain("migrations applied (from compose)");
  expect(await composeLogsCalls()).toHaveLength(1);
}, 60_000);

test("explicit --loki snapshot with no entries hints at --compose and stays on Loki", async () => {
  const result = await runLogs(["--loki", "--no-follow", "migrate"]);

  expect(result.exitCode).toBe(0);
  expect(lokiQueries).toHaveLength(1);
  expect(result.stderr).toContain(
    "try `hack logs --compose --no-follow migrate`."
  );
  expect(result.stdout).not.toContain("from compose");
  expect(await composeLogsCalls()).toEqual([]);
}, 60_000);

test("explicit --loki snapshot hint repeats --path and --branch", async () => {
  const result = await runLogs(
    [
      "--loki",
      "--no-follow",
      "--path",
      projectRoot,
      "--branch",
      "feat-x",
      "migrate",
    ],
    { cwd: root }
  );

  expect(result.exitCode).toBe(0);
  expect(lokiQueries).toEqual([
    '{project="oneshot--feat-x",service="migrate"}',
  ]);
  expect(result.stderr).toContain(
    `try \`hack logs --compose --no-follow --path ${projectRoot} --branch feat-x migrate\`.`
  );
  expect(await composeLogsCalls()).toEqual([]);
}, 60_000);

// HACK-1379: the hint carries every selector the user passed, and names the
// ones `--compose` cannot apply instead of dropping them.
test("explicit --loki snapshot hint carries --tail and --profile and names --services and --since", async () => {
  const result = await runLogs([
    "--loki",
    "--no-follow",
    "--services",
    "api,migrate",
    "--tail",
    "5",
    "--since",
    "15m",
    "--profile",
    "jobs",
    "migrate",
  ]);

  expect(result.exitCode).toBe(0);
  expect(lokiQueries).toEqual([
    '{project="oneshot",service=~"^(api|migrate)$"}',
  ]);
  expect(result.stderr).toContain(
    "try `hack logs --compose --no-follow --tail 5 --profile jobs`. The compose backend has no equivalent for --services api,migrate and --since 15m."
  );
  expect(await composeLogsCalls()).toEqual([]);
}, 60_000);

test("explicit --loki snapshot hint turns a single --services value into the positional and keeps --json", async () => {
  const result = await runLogs([
    "--loki",
    "--no-follow",
    "--services",
    "migrate",
    "--json",
  ]);

  expect(result.exitCode).toBe(0);
  expect(lokiQueries).toEqual(['{project="oneshot",service="migrate"}']);
  expect(result.stderr).toContain(
    "try `hack logs --compose --no-follow --json migrate`."
  );
  expect(result.stderr).not.toContain("no equivalent");
  const types = result.stdout
    .trim()
    .split("\n")
    .map((line) => (JSON.parse(line) as { type: string }).type);
  expect(types).toEqual(["start", "end"]);
  expect(await composeLogsCalls()).toEqual([]);
}, 60_000);

// HACK-1425: `--pretty` reaches the hint through the CLI wiring, not only
// through the renderer's unit tests.
test("explicit --loki snapshot hint repeats --pretty", async () => {
  const result = await runLogs([
    "--loki",
    "--no-follow",
    "--pretty",
    "migrate",
  ]);

  expect(result.exitCode).toBe(0);
  expect(lokiQueries).toEqual(['{project="oneshot",service="migrate"}']);
  expect(result.stderr).toContain(
    "try `hack logs --compose --no-follow --pretty migrate`."
  );
  expect(await composeLogsCalls()).toEqual([]);
}, 60_000);

// HACK-1425: a custom `--query` selects the Loki stream and, with `--until`,
// is named in the hint as a selector `--compose` cannot apply.
test("explicit --query snapshot hint names --query and --until", async () => {
  const query = '{project="oneshot",service="migrate"} |= "applied"';
  const result = await runLogs([
    "--no-follow",
    "--query",
    query,
    "--until",
    "1m",
  ]);

  expect(result.exitCode).toBe(0);
  expect(lokiQueries).toEqual([query]);
  expect(result.stderr).toContain(
    `try \`hack logs --compose --no-follow\`. The compose backend has no equivalent for --query '${query}' and --until 1m.`
  );
  expect(await composeLogsCalls()).toEqual([]);
}, 60_000);

test("Loki follow backend notices an empty tail on stderr and keeps following", async () => {
  await writeFile(
    join(projectRoot, ".hack", "hack.config.json"),
    `${JSON.stringify({
      name: "oneshot",
      dev_host: "oneshot.hack",
      internal: { dns: false, tls: false },
      logs: { follow_backend: "loki" },
    })}\n`
  );
  // `--tail` is a selector the follow hint must carry (HACK-1379).
  // Without a terminal, plain `hack logs` no longer follows (HACK-2938).
  const child = spawnLogs(["--follow", "--tail", "5", "migrate"], {
    cwd: projectRoot,
  });
  const stdoutText = new Response(child.stdout).text();
  const reader = child.stderr.getReader();
  const decoder = new TextDecoder();
  let stderr = "";
  const deadline = Date.now() + 30_000;
  while (!stderr.includes("still following")) {
    const remaining = deadline - Date.now();
    if (remaining <= 0) {
      break;
    }
    const chunk = await Promise.race([
      reader.read(),
      Bun.sleep(remaining).then(() => null),
    ]);
    if (chunk === null || chunk.done) {
      break;
    }
    stderr += decoder.decode(chunk.value, { stream: true });
  }
  // The notice arrived while the tail was still open; end it from Loki's side.
  expect(tailSockets).toHaveLength(1);
  for (const socket of tailSockets) {
    socket.close();
  }
  for (;;) {
    const chunk = await reader.read();
    if (chunk.done) {
      break;
    }
    stderr += decoder.decode(chunk.value, { stream: true });
  }

  expect(await child.exited).toBe(0);
  expect(tailQueries).toEqual(['{project="oneshot",service="migrate"}']);
  expect(stderr).toContain(
    'Loki has sent no log entries for {project="oneshot",service="migrate"} yet'
  );
  expect(stderr).toContain("Try `hack logs --compose --tail 5 migrate`.");
  expect(stderr).not.toContain("no equivalent");
  expect(stderr.match(/Loki has sent no log entries/g)).toHaveLength(1);
  expect(await stdoutText).toBe("");
  expect(await composeLogsCalls()).toEqual([]);
}, 60_000);

test("implicit Loki snapshot with entries prints Loki and skips compose", async () => {
  lokiStreams = [
    {
      stream: { project: "oneshot", service: "migrate" },
      values: [["1792584000000000000", "migrations applied (from loki)"]],
    },
  ];
  const result = await runLogs(["--no-follow", "migrate"]);

  expect(result.exitCode).toBe(0);
  expect(result.stdout).toContain(
    "oneshot/migrate | 2026-10-21T12:00:00.000Z migrations applied (from loki)"
  );
  expect(result.stderr).not.toContain("Loki returned no log entries");
  expect(await composeLogsCalls()).toEqual([]);
}, 60_000);

for (const failure of ["http-500", "malformed-json"] as const) {
  test(`a failed Loki snapshot is still one framed --json stream (${failure})`, async () => {
    lokiFailure = failure;
    const result = await runLogs([
      "--loki",
      "--json",
      "--no-follow",
      "migrate",
    ]);

    expect(result.exitCode).toBe(1);
    const lines = result.stdout
      .split("\n")
      .filter((line) => line.length > 0)
      .map((line) => JSON.parse(line) as Record<string, unknown>);
    expect(lines.map((line) => line.type)).toEqual(["start", "error", "end"]);
    expect(lines[0]?.schema).toBe("hack.logs.v1");
    expect(lines[2]?.reason).toBe("error");
    expect(await composeLogsCalls()).toEqual([]);
  }, 60_000);
}

test("an HTTP error whose body breaks mid-read still ends the --json stream last", async () => {
  // Raw TCP: /ready answers, query_range sends 500 headers promising more body
  // than it writes, then closes, so reading the error body rejects.
  const broken = Bun.listen({
    hostname: "127.0.0.1",
    port: 0,
    socket: {
      data(socket, chunk) {
        const request = Buffer.from(chunk).toString("latin1");
        if (request.startsWith("GET /ready")) {
          socket.end(
            "HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nready"
          );
          return;
        }
        socket.end(
          "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 1000\r\nconnection: close\r\n\r\npartial"
        );
      },
    },
  });
  try {
    const child = Bun.spawn(
      [
        process.execPath,
        CLI,
        "logs",
        "--loki",
        "--json",
        "--no-follow",
        "migrate",
      ],
      {
        cwd: projectRoot,
        env: privateCliEnv({
          root,
          env: {
            PATH: `${join(root, "bin")}:/usr/bin:/bin`,
            HACK_NO_INTERACTIVE: "1",
            HACK_LOKI_URL: `http://127.0.0.1:${broken.port}`,
          },
        }),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    liveChildren.push(child);
    const [exitCode, stdout] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
    ]);

    expect(exitCode).toBe(1);
    const lines = stdout
      .split("\n")
      .filter((line) => line.length > 0)
      .map((line) => JSON.parse(line) as Record<string, unknown>);
    expect(lines.map((line) => line.type)).toEqual(["start", "error", "end"]);
  } finally {
    broken.stop(true);
  }
}, 60_000);

async function configureUnreadableDriver() {
  const composeFile = join(projectRoot, ".hack", "docker-compose.yml");
  await writeFile(
    composeFile,
    `name: oneshot\n${await readFile(composeFile, "utf8")}`
  );

  await writeFile(
    join(projectRoot, ".hack", "hack.config.json"),
    JSON.stringify({
      name: "oneshot",
      logs: { snapshot_backend: "compose" },
    })
  );
  await writeFile(
    join(root, "bin", "docker"),
    STUB.replace(
      `printf "%s\\n" "${COMPOSE_LINE}"; exit 0`,
      'echo "Error response from daemon: configured logging driver does not support reading" >&2; exit 1'
    )
  );
}

test("an unreadable Compose driver falls back to the same Loki service in one JSON stream", async () => {
  await configureUnreadableDriver();
  lokiStreams = [
    {
      stream: { project: "oneshot", service: "migrate" },
      values: [[String(BigInt(Date.now()) * 1_000_000n), "found in Loki"]],
    },
  ];
  const result = await runLogs(["--json", "--no-follow", "migrate"]);
  expect(result.exitCode, result.stderr).toBe(0);
  expect(result.stderr).toContain("Reading from Loki instead");
  expect(await composeLogsCalls()).toHaveLength(1);
  expect(lokiQueries).toEqual(['{project="oneshot",service="migrate"}']);
  const events = result.stdout
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
  expect(events.map((event) => event.type)).toEqual(["start", "log", "end"]);
  expect(events[1]).toMatchObject({
    backend: "loki",
    entry: { message: "found in Loki" },
  });
}, 60_000);

test("an unreadable driver with no matching Loki entries explains the empty snapshot", async () => {
  await configureUnreadableDriver();
  const result = await runLogs(["--json", "--no-follow", "migrate"]);
  expect(result.exitCode, result.stderr).toBe(0);
  expect(result.stderr).toContain("Loki has no matching entries");
  expect(
    result.stdout
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line).type)
  ).toEqual(["start", "end"]);
});

test("an unreadable driver with Loki down names the global recovery command", async () => {
  await configureUnreadableDriver();
  lokiFailure = "not-ready";
  const result = await runLogs(["--json", "--no-follow", "migrate"]);
  const events = result.stdout
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
  expect(events.map((e) => e.type)).toEqual(["start", "error", "end"]);
  expect(events[1].message).toContain("hack global up");
  expect(result.exitCode).toBe(1);
  expect(result.stderr).toContain("Loki is unreachable");
  expect(result.stderr).toContain("hack global up");
  expect(await composeLogsCalls()).toHaveLength(1);
  expect(lokiQueries).toEqual([]);
}, 60_000);

test("forced Compose reports the driver error directly", async () => {
  await configureUnreadableDriver();
  const result = await runLogs(["--compose", "--no-follow", "migrate"]);
  expect(result.exitCode).toBe(1);
  expect(result.stderr).toContain(
    "configured logging driver does not support reading"
  );
  expect(lokiQueries).toEqual([]);
}, 60_000);

for (const format of ["plain", "--pretty", "--json"]) {
  test(`Compose fallback preserves live lifecycle logs in ${format} mode`, async () => {
    await configureUnreadableDriver();
    const dir = join(projectRoot, ".hack", ".internal", "lifecycle");
    await mkdir(dir, { recursive: true });
    const path = join(dir, "oneshot.log");
    await writeFile(path, "");
    const opened = Promise.withResolvers<void>();
    onTailOpen = opened.resolve;
    // Without a terminal, plain `hack logs` no longer follows (HACK-2938).
    const child = spawnLogs(
      format === "plain" ? ["--follow"] : ["--follow", format],
      {
        cwd: projectRoot,
      }
    );
    const marker = "host follow after Loki connected";
    let output = "";
    const seen = Promise.withResolvers<void>();
    const drain = (async () => {
      for await (const line of readLinesFromStream(child.stdout)) {
        output += `${line}\n`;
        if (output.includes(marker)) {
          seen.resolve();
        }
      }
    })();
    const deadline = Bun.sleep(10_000).then(() => {
      throw new Error("Timed out waiting for mixed follow");
    });
    try {
      await Promise.race([opened.promise, deadline]);
      await appendFile(
        path,
        `2026-01-02T03:04:08.000Z\tworker\tstdout\t${marker}\n`
      );
      await Promise.race([seen.promise, deadline]);
    } finally {
      for (const socket of tailSockets) {
        socket.close();
      }
    }
    expect(await child.exited).toBe(0);
    await drain;
    expect(output).toContain(marker);
    if (format === "--json") {
      expect(
        output
          .trim()
          .split("\n")
          .map((line) => JSON.parse(line).type)
      ).toEqual(["start", "log", "end"]);
    }
  }, 20_000);
}

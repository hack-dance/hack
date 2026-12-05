import { readFileSync } from "node:fs";
import { chmod, mkdir, writeFile } from "node:fs/promises";
import { join, relative } from "node:path";
import { isRecord } from "../../../src/lib/guards.ts";
import { recordOwnedFixture } from "../docker-ownership.ts";
import {
  diffFileHashes,
  type FileHashSnapshot,
  gitInitAndCommit,
  randomProjectName,
  snapshotFileHashes,
} from "../fixture.ts";
import {
  type CliResult,
  expect,
  expectExit,
  runCommand,
  type Scenario,
  type ScenarioContext,
} from "../harness.ts";
import { requireDockerPreconditions } from "./docker-shared.ts";

/**
 * Routed conversion through the real global proxy (HACK-2853).
 *
 * A Compose-format project with one Caddy route goes through the same steps
 * the desktop app's Convert action runs, on the Compose backend and with this
 * scenario's own isolated home:
 *
 * 1. `global install` starts this home's Caddy and CoreDNS, then `up`.
 * 2. `config import --dry-run --json` and `config adopt --dry-run --stop --json`
 *    report their verdicts and write nothing. The import preview refuses
 *    routes by design and must match its fixture exactly.
 * 3. Today the adoption preview refuses this project
 *    (`unsafe_changed_or_unavailable_binding`, before mapping any field), and
 *    must match that fixture exactly; the scenario stops there. When the
 *    preview is complete instead, it goes on:
 * 4. `config adopt --stop`, `up`, then an HTTPS request to the route through
 *    the proxy, with TLS verified against this home's Caddy CA, answers 200.
 * 5. `down` and `config adopt --rollback` leave the tree byte-identical to the
 *    pre-adoption snapshot apart from the adoption record.
 *
 * Any other adoption preview fails, so a change in either direction is seen.
 *
 * The scenario owns the global proxy it starts: it skips when the engine
 * already has one (a developer machine), and removes the proxy containers and
 * volume it made when it finishes. The fixture's own containers, volume and
 * network are swept by name, and the harness network check must report none
 * left.
 */

const PROXY_PROJECT = "hack-dev-proxy";
const PROXY_VOLUME = `${PROXY_PROJECT}_caddy_data`;
const LOGGING_NETWORK = "hack-logging";
const WEB_PORT = 8080;
const BODY = "ok routed conversion";
const LONG_TIMEOUT_MS = 420_000;
const DOCKER_TIMEOUT_MS = 60_000;
const ROUTE_ATTEMPTS = 24;
const ROUTE_RETRY_MS = 5000;
const ADOPTION_RECORD = "legacy-compose-adoption-v1";
/** Today's previews of this fixture, captured from the CLI (no paths, no
 * project name). Line numbers depend only on the fixture's shape. */
const IMPORT_FIXTURE_PATH = join(
  import.meta.dir,
  "../../fixtures/config-adopt-routed/import-preview.json"
);
const ADOPT_FIXTURE_PATH = join(
  import.meta.dir,
  "../../fixtures/config-adopt-routed/adopt-preview.json"
);
const IMPORT_FIXTURE = readFixture(IMPORT_FIXTURE_PATH);
const ADOPT_REFUSAL_FIXTURE = readFixture(ADOPT_FIXTURE_PATH);
const ENV = {
  HACK_RUNTIME_BACKEND: "compose",
  CI: "",
  HACK_EXECUTION_MODE: "",
} as const;

export const configAdoptRoutedScenario: Scenario = {
  name: "config-adopt-routed",
  tier: "docker",
  summary:
    "routed Compose project converts with config adopt, serves HTTPS through the global proxy, and rolls back byte-identical",
  run: async (ctx) => {
    // `global install` also bootstraps host DNS. On macOS that writes
    // Homebrew's dnsmasq config outside HACK_HOME; on Linux, without a
    // prompt, it only reports the plan and changes nothing on the host.
    if (process.platform !== "linux") {
      ctx.skip(
        "global install changes host DNS outside HACK_HOME on this platform; runs on Linux only"
      );
    }
    // The harness never forwards DOCKER_CONTEXT to the CLI, so with it set
    // this scenario's own Docker checks and cleanup could look at another
    // engine than the one `hack global install` changes.
    if (process.env.DOCKER_CONTEXT?.trim()) {
      ctx.skip(
        "DOCKER_CONTEXT is set; the CLI does not receive it, so ownership checks would target another engine"
      );
    }
    await requireDockerPreconditions({ ctx });
    if ((await proxyContainers(ctx)).length > 0) {
      ctx.skip(
        "a global proxy already runs on this engine; this scenario installs and removes its own"
      );
    }
    if (await dockerOk(ctx, ["volume", "inspect", PROXY_VOLUME])) {
      ctx.skip(
        "the global proxy data volume already exists on this engine; this scenario creates and removes its own"
      );
    }
    const loggingNetworkBefore = await dockerOk(ctx, [
      "network",
      "inspect",
      LOGGING_NETWORK,
    ]);

    const name = randomProjectName();
    recordOwnedFixture({ name });
    const devHost = `${name}.hack`;
    const root = join(ctx.tempRoot, name);
    const cli = async (args: readonly string[]): Promise<CliResult> =>
      await ctx.cli({ args, cwd: root, env: ENV, timeoutMs: LONG_TIMEOUT_MS });

    let failed = false;
    try {
      await writeRoutedFixture({ root, name, devHost });

      const install = await cli(["global", "install"]);
      expectExit({
        result: install,
        codes: [0],
        message: "hack global install should start this home's proxy",
      });
      expect({
        that: (await proxyContainers(ctx)).length > 0,
        message: "global install should leave the hack-dev-proxy containers",
        result: install,
      });

      expectExit({
        result: await cli(["up", "--detach"]),
        codes: [0],
        message: "hack up --detach should start the Compose-format fixture",
      });

      // Neither preview may write: the tree is compared before and after.
      const unpreviewed = await snapshotTree(root);
      const imported = await cli(["config", "import", "--dry-run", "--json"]);
      const importReport = reportOf(imported);
      ctx.log(`import preview: ${summarize(importReport)}`);
      expectExit({
        result: imported,
        codes: [1],
        message:
          "the import preview refuses a Caddy route (adoption converts it)",
      });
      expect({
        that: sameJson(importReport, IMPORT_FIXTURE),
        message: `the import preview should match ${relative(ctx.repoRoot, IMPORT_FIXTURE_PATH)}`,
        result: imported,
      });

      const preview = await cli([
        "config",
        "adopt",
        "--dry-run",
        "--stop",
        "--json",
      ]);
      const previewReport = reportOf(preview);
      ctx.log(`adoption preview: ${summarize(previewReport)}`);
      expectUnchanged({
        root,
        before: unpreviewed,
        after: await snapshotTree(root),
        what: "the import and adoption previews",
      });
      // Today the adoption preview refuses a routed project before mapping
      // any field: binding the running containers fails as
      // unsafe_changed_or_unavailable_binding, with the global proxy up.
      // That refusal is pinned; a complete preview runs the conversion.
      if (
        preview.exitCode === 1 &&
        sameJson(previewReport, ADOPT_REFUSAL_FIXTURE)
      ) {
        ctx.log(
          "routed adoption is refused today (unsafe_changed_or_unavailable_binding); conversion steps not run"
        );
        return;
      }
      expectExit({
        result: preview,
        codes: [0],
        message: `the adoption preview should be complete, or match ${relative(ctx.repoRoot, ADOPT_FIXTURE_PATH)}`,
      });
      expect({
        that: previewReport?.complete === true,
        message: "the adoption preview should report complete: true",
        result: preview,
      });

      const before = await snapshotTree(root);

      expectExit({
        result: await cli(["config", "adopt", "--stop", "--json"]),
        codes: [0],
        message: "hack config adopt --stop should convert the project",
      });
      expectExit({
        result: await cli(["up", "--detach"]),
        codes: [0],
        message: "hack up --detach should start the converted project",
      });

      const ca = await cli(["global", "ca", "--print"]);
      expect({
        that: ca.exitCode === 0 && ca.stdout.includes("BEGIN CERTIFICATE"),
        message: "hack global ca --print should export this home's Caddy CA",
        result: ca,
      });
      const caFile = join(ctx.tempRoot, "caddy-local-ca.pem");
      await writeFile(caFile, ca.stdout, { mode: 0o600 });
      const status = await routeStatus({ ctx, devHost, caFile });
      expect({
        that: status === "200",
        message: `HTTPS to https://${devHost}/ through the proxy should answer 200 with "${BODY}", got ${status}`,
      });
      ctx.log(`verified https://${devHost}/ through the global proxy`);

      expectExit({
        result: await cli(["down"]),
        codes: [0],
        message: "hack down should stop the converted project",
      });
      expectExit({
        result: await cli(["config", "adopt", "--rollback", "--json"]),
        codes: [0],
        message: "hack config adopt --rollback should restore the originals",
      });

      expectUnchanged({
        root,
        before,
        after: await snapshotTree(root),
        what: "rollback, apart from the adoption record",
        ignore: ADOPTION_RECORD,
      });
    } catch (error: unknown) {
      failed = true;
      throw error;
    } finally {
      const left = await cleanup({ ctx, root, name, loggingNetworkBefore });
      if (left.length > 0) {
        ctx.log(`cleanup left: ${left.join(", ")}`);
        // A body failure is the primary result; it is not replaced here.
        expect({
          that: failed,
          message: `cleanup should remove the proxy and fixture resources; left: ${left.join(", ")}`,
        });
      }
    }
  },
};

/**
 * The strict routed shape the adoption converter accepts: one route labelled
 * `<dev_host>,<dev_host>.<tld>` on `hack-dev` with `tls internal`, and one
 * service holding a named volume. Images are the ones Docker CI pre-pulls.
 */
async function writeRoutedFixture(opts: {
  readonly root: string;
  readonly name: string;
  readonly devHost: string;
}): Promise<void> {
  const hackDir = join(opts.root, ".hack");
  await mkdir(hackDir, { recursive: true });
  await writeFile(
    join(hackDir, "hack.config.json"),
    `${JSON.stringify(
      {
        name: opts.name,
        dev_host: opts.devHost,
        oauth: { enabled: true, tld: "gy" },
        worktree: { auto_branch: false },
      },
      null,
      2
    )}\n`
  );
  const app = `Bun.serve({hostname:"0.0.0.0",port:${WEB_PORT},fetch(){return new Response("${BODY}")}})`;
  await writeFile(
    join(hackDir, "docker-compose.yml"),
    [
      `name: ${opts.name}`,
      "services:",
      "  web:",
      "    image: oven/bun:1.4.4-slim",
      `    command: ["bun", "-e", ${JSON.stringify(app)}]`,
      "    labels:",
      `      caddy: "${opts.devHost},${opts.devHost}.gy"`,
      `      caddy.reverse_proxy: "{{upstreams ${WEB_PORT}}}"`,
      "      caddy.tls: internal",
      "    networks: [hack-dev, default]",
      "  db:",
      "    image: alpine:3.20",
      '    command: ["sleep", "86400"]',
      '    volumes: ["data:/data"]',
      "networks:",
      "  hack-dev:",
      "    external: true",
      "volumes:",
      "  data: {}",
      "",
    ].join("\n")
  );
  await gitInitAndCommit({ root: opts.root });
  // Adoption refuses group- or world-writable inputs.
  await runCommand({
    argv: ["chmod", "-R", "go-w", opts.root],
    cwd: opts.root,
    timeoutMs: DOCKER_TIMEOUT_MS,
  });
  await chmod(opts.root, 0o755);
}

/** Every path under the fixture except `.git`, which the CLI never writes. */
async function snapshotTree(root: string) {
  const entries = await Array.fromAsync(
    new Bun.Glob("*").scan({ cwd: root, dot: true, onlyFiles: false })
  );
  return await snapshotFileHashes({
    roots: entries
      .filter((entry) => entry !== ".git")
      .map((e) => join(root, e)),
  });
}

/**
 * The route answers once Caddy's 5 s poll picks up the label and issues the
 * internal certificate, so a bounded retry covers that window. Name
 * resolution is pinned to the published loopback port with `--resolve`; TLS
 * is verified against this home's CA, never skipped.
 */
async function routeStatus(opts: {
  readonly ctx: ScenarioContext;
  readonly devHost: string;
  readonly caFile: string;
}): Promise<string> {
  let last = "no attempt";
  for (let attempt = 0; attempt < ROUTE_ATTEMPTS; attempt += 1) {
    const result = await runCommand({
      argv: [
        "curl",
        "--silent",
        "--show-error",
        "--max-time",
        "10",
        "--cacert",
        opts.caFile,
        "--resolve",
        `${opts.devHost}:443:127.0.0.1`,
        "--write-out",
        "\n%{http_code}",
        `https://${opts.devHost}/`,
      ],
      cwd: opts.ctx.tempRoot,
      timeoutMs: 20_000,
    });
    const lines = result.stdout.trimEnd().split("\n");
    const code = lines.at(-1) ?? "";
    const body = lines.slice(0, -1).join("\n");
    if (result.exitCode === 0 && code === "200" && body === BODY) {
      return code;
    }
    last = `exit ${result.exitCode}, status ${code || "none"}, ${result.stderr.trim().slice(0, 200)}`;
    await Bun.sleep(ROUTE_RETRY_MS);
  }
  return last;
}

/** Byte-level tree comparison; `ignore` names one directory to skip. */
function expectUnchanged(opts: {
  readonly root: string;
  readonly before: FileHashSnapshot;
  readonly after: FileHashSnapshot;
  readonly what: string;
  readonly ignore?: string;
}): void {
  const diff = diffFileHashes({ before: opts.before, after: opts.after });
  const changed = [...diff.changed, ...diff.added, ...diff.removed]
    .map((path) => relative(opts.root, path))
    .filter((path) => !(opts.ignore && path.split("/").includes(opts.ignore)))
    .sort();
  expect({
    that: changed.length === 0,
    message: `${opts.what} should leave the tree byte-identical; differs: ${changed.join(", ")}`,
  });
}

function readFixture(path: string): unknown {
  return JSON.parse(readFileSync(path, "utf8"));
}

function sameJson(a: unknown, b: unknown): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

function reportOf(result: CliResult): Record<string, unknown> | null {
  try {
    const value: unknown = JSON.parse(result.stdout);
    return isRecord(value) ? value : null;
  } catch {
    return null;
  }
}

/** Verdict plus refused field codes, for the CI log; carries no values. */
function summarize(report: Record<string, unknown> | null): string {
  if (!report) {
    return "no JSON report";
  }
  const fields = Array.isArray(report.fields) ? report.fields : [];
  const refused = fields
    .filter((field) => isRecord(field) && field.status === "refused")
    .map((field) => (isRecord(field) ? String(field.code) : ""));
  return `complete=${String(report.complete)} refused=[${refused.join(", ")}]`;
}

async function docker(
  ctx: ScenarioContext,
  args: readonly string[]
): Promise<CliResult> {
  return await runCommand({
    argv: ["docker", ...args],
    cwd: ctx.tempRoot,
    timeoutMs: DOCKER_TIMEOUT_MS,
  });
}

async function dockerOk(
  ctx: ScenarioContext,
  args: readonly string[]
): Promise<boolean> {
  return (await docker(ctx, args)).exitCode === 0;
}

async function proxyContainers(
  ctx: ScenarioContext
): Promise<readonly string[]> {
  const result = await docker(ctx, [
    "container",
    "ls",
    "--all",
    "--quiet",
    "--no-trunc",
    "--filter",
    `label=com.docker.compose.project=${PROXY_PROJECT}`,
  ]);
  expect({
    that: result.exitCode === 0,
    message: "docker container ls for the global proxy should succeed",
    result,
  });
  return result.stdout.split(/\s+/).filter(Boolean);
}

/**
 * Stop the fixture, then remove what this scenario made: the fixture's
 * containers, volume and network (by its owned Compose project name), and
 * the global proxy containers and data volume, which did not exist before
 * the scenario started. The shared `hack-dev` network is left in place.
 */
async function cleanup(opts: {
  readonly ctx: ScenarioContext;
  readonly root: string;
  readonly name: string;
  readonly loggingNetworkBefore: boolean;
}): Promise<readonly string[]> {
  const { ctx } = opts;
  const quiet = async (args: readonly string[]) => {
    try {
      const result = await ctx.cli({
        args,
        cwd: opts.root,
        env: ENV,
        timeoutMs: LONG_TIMEOUT_MS,
      });
      if (result.exitCode !== 0) {
        ctx.log(`cleanup: hack ${args.join(" ")} exited ${result.exitCode}`);
      }
    } catch (error: unknown) {
      ctx.log(
        `cleanup: hack ${args.join(" ")} threw (${error instanceof Error ? error.message : String(error)})`
      );
    }
  };
  await quiet(["down"]);
  await quiet(["global", "down"]);

  const fixtureContainers = (
    await docker(ctx, [
      "container",
      "ls",
      "--all",
      "--quiet",
      "--filter",
      `label=com.docker.compose.project=${opts.name}`,
    ])
  ).stdout
    .split(/\s+/)
    .filter(Boolean);
  if (fixtureContainers.length > 0) {
    await docker(ctx, ["container", "rm", "--force", ...fixtureContainers]);
  }
  await docker(ctx, ["volume", "rm", `${opts.name}_data`]);
  await docker(ctx, ["network", "rm", `${opts.name}_default`]);

  const proxy = await proxyContainers(ctx);
  if (proxy.length > 0) {
    await docker(ctx, ["container", "rm", "--force", ...proxy]);
  }
  await docker(ctx, ["volume", "rm", PROXY_VOLUME]);
  if (!opts.loggingNetworkBefore) {
    await docker(ctx, ["network", "rm", LOGGING_NETWORK]);
  }

  return [
    ...(await proxyContainers(ctx)),
    ...((await dockerOk(ctx, ["volume", "inspect", PROXY_VOLUME]))
      ? [PROXY_VOLUME]
      : []),
    ...((await dockerOk(ctx, ["volume", "inspect", `${opts.name}_data`]))
      ? [`${opts.name}_data`]
      : []),
  ];
}

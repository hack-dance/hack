import { spyOn } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import type { DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS } from "../../src/lib/compose-startup-budget.ts";
import { isRecord } from "../../src/lib/guards.ts";
import { openLegacyComposeAdoptedGenerationStore } from "../../src/lib/native-compose-adoption-generation.ts";
import { legacyAdoptionInternalOverridePath } from "../../src/lib/native-compose-adoption-projection.ts";
import { parseLegacyComposeAdoptionReceipt } from "../../src/lib/native-compose-adoption-receipt.ts";
import { runLegacyComposeRetainedRoutingOperation } from "../../src/lib/native-compose-adoption-routing-execution.ts";
import * as engine from "../../src/lib/native-compose-engine-identity.ts";
import * as ownership from "../../src/lib/native-compose-ownership.ts";
import { mapLegacyNativeRetainedRouting } from "../../src/lib/native-config-import-plan.ts";
import type { NativeRoutingResolution } from "../../src/lib/native-routing-plan-protocol.ts";
import * as shell from "../../src/lib/shell.ts";
import { restoreEnv } from "./env.ts";
import { optionalFixtureNode } from "./optional-fixture-node.ts";
import { mkdirOwnedFixture, writeOwnedFixture } from "./owned-fixture.ts";
import { installStaticFixtureNode } from "./static-fixture-node.ts";

let fixtureNode: Promise<string | null> | undefined;

export const ROUTING_CANARY = "synthetic-retained-sql-row";
/** Closed set: the product's 15 s default proof deadline or its 60 s cap. */
export type RetainedRoutingStoreTimeoutMs = 15_000 | 60_000;
/** Closed set of caller deadlines for one `operation()`: the harness's 15 s
 * default, kept by the deadline-refusal controls, or the product's own default
 * caller deadline for a retained operation (`hack up`/`down` pass the 90 s
 * Compose startup budget to `withMutation`). */
export type RetainedRoutingOperationDeadlineMs =
  | 15_000
  | typeof DEFAULT_COMPOSE_STARTUP_TIMEOUT_MS;
/** Value-free timing of the most recent `operation()` call. A retained mutation
 * refuses as `E_LEGACY_ADOPTION_CHANGED` when its observed binding differs from
 * the recorded one and as `E_LEGACY_ADOPTION_DEADLINE` when only its caller
 * deadline expires (the product's fail-closed deadline guard, HACK-1340).
 * `deadlineExpired` and `bindingUnchanged` (whether every synthetic binding fact
 * except the running state still equals the fixture's original) tell the two
 * apart without exposing any value. */
export interface RetainedRoutingOperationTiming {
  readonly operation: "start" | "stop";
  readonly preparation: boolean;
  readonly deadlineMs: RetainedRoutingOperationDeadlineMs;
  readonly elapsedMs: number;
  readonly outcome: "returned" | "refused";
  readonly code?: string;
  readonly deadlineExpired: boolean;
  readonly bindingUnchanged: boolean;
}
export const ROUTING_IDS = {
  db: "a".repeat(64),
  web: "b".repeat(64),
  network: "c".repeat(64),
  ingress: "d".repeat(64),
  proxy: "e".repeat(64),
  foreign: "f".repeat(64),
};
const CREATED = "2026-01-01T01:02:03Z",
  HASH = "1".repeat(64),
  GROUP = 987_654;
const LABELS = {
  caddy: "original.hack.local,original.hack.gy",
  "caddy.reverse_proxy": "{{upstreams 3000}}",
  "caddy.tls": "internal",
};
const LIST_FORMATS: Readonly<Record<string, string>> = {
  container:
    '{"id":{{json .ID}},"name":{{json .Names}},"project":{{json (.Label "com.docker.compose.project")}}}',
  network:
    '{"id":{{json .ID}},"name":{{json .Name}},"project":{{json (.Label "com.docker.compose.project")}}}',
  volume:
    '{"id":{{json .Name}},"name":{{json .Name}},"project":{{json (.Label "com.docker.compose.project")}}}',
};
function refuse(): never {
  throw new Error(
    "Synthetic retained route transport refused; values omitted."
  );
}
function identity(value: unknown) {
  if (
    !(
      isRecord(value) &&
      typeof value.dev === "number" &&
      typeof value.ino === "number"
    )
  ) {
    return refuse();
  }
  return { dev: value.dev, ino: value.ino };
}

/** A timeout or unfinished continuation permanently retains the fixture's global
 * doubles and private environment. Late settlement cannot grant teardown. */
export function retainedRoutingFixtureLifetime(deadline: number) {
  let unknown = false;
  const pending = new Set<Promise<unknown>>();
  const canRestore = () => {
    if (Date.now() >= deadline || pending.size !== 0) {
      unknown = true;
    }
    return !unknown;
  };
  return {
    retain: () => {
      unknown = true;
    },
    canRestore,
    track: <T>(work: Promise<T>): Promise<T> => {
      pending.add(work);
      work.then(
        () => pending.delete(work),
        () => pending.delete(work)
      );
      return work;
    },
  };
}

/** Private-store model only. Docker metadata and child effects are injected;
 * this does not qualify Go formatting, compiler semantics, TLS, SQL or a daemon. */
export async function retainedRoutingFixture(
  lifetime: ReturnType<typeof retainedRoutingFixtureLifetime>,
  options: { readonly lightweightCompiler?: boolean } = {}
) {
  const node = options.lightweightCompiler
    ? await (fixtureNode ??= optionalFixtureNode())
    : null;
  const outer = await realpath(
    await mkdtemp(join(tmpdir(), "retained-routing-owner-"))
  );
  const root = join(outer, "checkout"),
    home = join(outer, "hack-home");
  await chmod(outer, 0o700);
  await mkdir(join(root, ".hack"), { recursive: true, mode: 0o700 });
  await mkdir(join(root, ".git"), { mode: 0o700 });
  await mkdir(home, { mode: 0o700 });
  const config = JSON.stringify({
    name: "fixture",
    dev_host: "original.hack.local",
    oauth: { enabled: true },
    open: { prefer: "alias" },
    worktree: { auto_branch: false, inherit_local: false },
  });
  const compose = JSON.stringify({
    name: "fixture",
    networks: { "hack-dev": { external: true } },
    services: {
      db: { image: "synthetic/db:1", volumes: ["data:/data"] },
      web: {
        image: "synthetic/web:1",
        networks: ["default", "hack-dev"],
        labels: LABELS,
      },
    },
    volumes: { data: {} },
  });
  await writeFile(join(root, ".hack/hack.config.json"), config, {
    mode: 0o600,
  });
  await writeFile(join(root, ".hack/docker-compose.yml"), compose, {
    mode: 0o600,
  });
  const candidate = mapLegacyNativeRetainedRouting({
    configText: config,
    composeText: compose,
  }).candidate;
  if (!candidate) {
    return refuse();
  }
  const compiler = join(outer, "compiler");
  const resolution: NativeRoutingResolution = {
    domain: "hack.local",
    domain_origin: "default",
    project_origin: "https://original.hack.local",
    project_origin_source: "dev_host",
    derived_oauth_alias: "https://original.hack.gy",
    aliases: { oauth: "https://original.hack.gy" },
    oauth_alias: "oauth",
    open_preference: "alias",
    open_preference_origin: "project",
    open_origin: "https://original.hack.gy",
    routes: {
      web: {
        service: "web",
        port: 3000,
        protocol: "http",
        origin: "https://original.hack.local",
        aliases: { oauth: "https://original.hack.gy" },
      },
    },
  };
  const plan = {
    plan_version: 1,
    name: "fixture",
    services: { db: {}, web: {} },
    jobs: {},
    // The real compiler's plan for this candidate: dev_host and oauth keep
    // their own keys, and the OAuth alias is derived, not declared.
    dev_host: "original.hack.local",
    oauth: { enabled: true },
    routes: {
      aliases: {},
      http: {
        web: {
          service: "web",
          port: 3000,
          protocol: "http",
          hostname: "project",
        },
      },
    },
    open: { prefer: "alias" },
    worktree: { auto_branch: false, inherit_local: false },
  };
  const implementation = join(outer, "compiler-implementation");
  await writeFile(
    implementation,
    `#!${process.execPath}
const operation=process.argv[2];

 const raw=JSON.parse(await Bun.stdin.text()), request=operation==='compile'?{}:raw, project=operation==='compile'?raw:JSON.parse(request.project);
 if(JSON.stringify(project)!==${JSON.stringify(JSON.stringify(candidate))})process.exit(97);
 const result={transport_version:1,ok:true,semantic_hash:'a'.repeat(64),declared_workloads:{db:'service',web:'service'},plan:${JSON.stringify(plan)}};
 if(operation!=='compile') {result.local_resolution={overlay:null,origin:'project',auto_branch:false,inherit_local:false,resolution_hash:'b'.repeat(64)};if(request.routing_probe===true)result.routing_inputs_required=true;else result.routing_resolution=${JSON.stringify(resolution)};}
 if(operation==='plan')result.environment_plan={plan_version:1,overlay:null,overlay_exists:false,complete:true,workloads:{db:{},web:{}},warnings:[],diagnostics:[]};
 console.log(JSON.stringify(result));
`,
    { mode: 0o700 }
  );
  await installStaticFixtureNode({ binary: implementation, node });
  // Every admission starts a real compiler. Its fixed protocol needs only
  // the shell builtin; project and planning requests still parse stdin.
  const protocol = {
    transport_version: 1,
    authored_version: 1,
    plan_version: 1,
    resolve_version: 1,
    local_version: 1,
    env_plan_version: 1,
    routing_plan_version: 1,
  };
  await writeFile(
    compiler,
    `#!/bin/sh
if [ "$1" = --protocol ]; then
  printf '%s\\n' '${JSON.stringify(protocol)}'
  exit $?
fi
exec "\${0%/*}/compiler-implementation" "$@"
`,
    { mode: 0o700 }
  );
  const previousHome = process.env.HACK_HOME;
  process.env.HACK_HOME = home;
  const model = {
    running: false,
    foreign: false,
    wrongDial: false,
    partial: false,
    proxyAccess: true,
    volumeBirth: CREATED,
    webBirth: CREATED,
    /** The shared proxy's and ingress network's identity facts. */
    proxyBirth: CREATED,
    ingressBirth: CREATED,
    proxyIp: "172.28.0.2",
    engine: "synthetic-retained-routing",
    sqlRow: ROUTING_CANARY,
  };
  /** The Compose files both containers record, in Compose's label form. */
  let configFiles = join(root, ".hack/docker-compose.yml");
  const commands: string[][] = [],
    effects: string[][] = [];
  const hooks: {
    afterProbe?: (args: readonly string[]) => Promise<void>;
    beforeProbeOwner?: (
      opts: Parameters<typeof ownership.createNativeComposeProbe>[0]
    ) => void;
    afterEffect?: () => Promise<void>;
  } = {};
  const json = (value: unknown) => JSON.stringify(value);
  const names = ["db", "web"] as const;
  const service = (id: string | undefined) =>
    names.find((name) => ROUTING_IDS[name] === id) ?? refuse();
  const probe: ReturnType<typeof ownership.createNativeComposeProbe> = async (
    input
  ) => {
    const args = [...input];
    if (
      args[1] === "inspect" &&
      args[0] === "container" &&
      args.length > 5 &&
      (!args[3]?.includes('"sites"') || args[3]?.includes('"created"'))
    ) {
      const start = commands.length;
      const rows: string[] = [];
      for (const id of args.slice(4)) {
        rows.push(await probe([...args.slice(0, 4), id]));
      }
      commands.splice(start);
      commands.push(args);
      return rows.join("\n");
    }
    commands.push(args);
    const [kind, action] = args,
      format = args[args.indexOf("--format") + 1] ?? "",
      id = args.at(-1);
    let result: string;
    if (kind === "info" && action === "--format") {
      result =
        format === "{{json .ID}}"
          ? json(model.engine)
          : json({ id: model.engine, os: "linux" });
    } else if (
      kind === "exec" &&
      args[1] === ROUTING_IDS.proxy &&
      args.at(-1) === "http://127.0.0.1:2019/config/apps/http/servers"
    ) {
      if (!model.proxyAccess) {
        return refuse();
      }
      const routes = model.running
        ? [
            {
              match: [{ host: LABELS.caddy.split(",") }],
              handle: [
                {
                  handler: "reverse_proxy",
                  upstreams: [
                    {
                      dial: `${model.wrongDial ? "172.28.0.99" : "172.28.0.3"}:3000`,
                    },
                  ],
                },
              ],
              terminal: true,
            },
          ]
        : [];
      result = `${json({
        srv0: { listen: [":443"], tls_connection_policies: [{}], routes },
      })}\n200`;
    } else if (kind === "compose" && args.at(-2) === "--hash" && id === "*") {
      const file = args[args.indexOf("--file") + 1];
      if (!file || (await readFile(file, "utf8")) !== compose) {
        return refuse();
      }
      result = `db ${HASH}\nweb ${HASH}`;
    } else if (
      action === "ls" &&
      kind === "container" &&
      format === "{{json .ID}}" &&
      args.includes("label=com.docker.compose.project=hack-dev-proxy")
    ) {
      result = json(ROUTING_IDS.proxy);
    } else if (
      action === "ls" &&
      ["container", "network", "volume"].includes(kind ?? "")
    ) {
      if (args.some((arg) => arg.startsWith("label=io.hack.native-config."))) {
        result = "";
      } else if (kind === "container" && format === '{"id":{{json .ID}}}') {
        result = [
          ROUTING_IDS.db,
          ROUTING_IDS.web,
          ROUTING_IDS.proxy,
          ...(model.foreign ? [ROUTING_IDS.foreign] : []),
        ]
          .map((value) => json({ id: value }))
          .join("\n");
      } else if (
        kind !== undefined &&
        format === LIST_FORMATS[kind] &&
        json(args) ===
          json([
            kind,
            "ls",
            ...(kind === "container" ? ["--all"] : []),
            ...(kind === "volume" ? [] : ["--no-trunc"]),
            "--format",
            format,
          ])
      ) {
        result = (
          kind === "container"
            ? names.map((name) => ({
                id: ROUTING_IDS[name],
                name: `fixture-${name}-1`,
                project: "fixture",
              }))
            : kind === "network"
              ? [
                  {
                    id: ROUTING_IDS.network,
                    name: "fixture_default",
                    project: "fixture",
                  },
                ]
              : [
                  {
                    id: "fixture_data",
                    name: "fixture_data",
                    project: "fixture",
                  },
                ]
        )
          .map(json)
          .join("\n");
      } else {
        return refuse();
      }
    } else if (kind === "network" && action === "inspect") {
      if (id === "hack-dev") {
        result = json({
          id: ROUTING_IDS.ingress,
          name: "hack-dev",
          ...(format.includes('"created"')
            ? { created: model.ingressBirth }
            : {}),
        });
      } else if (id === ROUTING_IDS.ingress && format.includes("created")) {
        result = json({ id, created: model.ingressBirth });
      } else if (id === ROUTING_IDS.network) {
        result = json({
          id,
          name: "fixture_default",
          project: "fixture",
          native: "",
          logical: "default",
          createdAt: CREATED,
          driver: "bridge",
          scope: "local",
          internal: false,
          containers: model.running ? [ROUTING_IDS.db, ROUTING_IDS.web] : [],
        });
      } else {
        return refuse();
      }
    } else if (
      kind === "volume" &&
      action === "inspect" &&
      id === "fixture_data"
    ) {
      result = json({
        id,
        name: id,
        project: "fixture",
        native: "",
        storage: "data",
        createdAt: model.volumeBirth,
        driver: "local",
        scope: "local",
        mountpoint: "/var/lib/docker/volumes/fixture_data/_data",
        options: null,
      });
    } else if (kind === "container" && action === "inspect") {
      if (format.includes('"sites"') && !format.includes('"created"')) {
        result = args
          .slice(4)
          .map((selected) =>
            json({
              id: selected,
              sites:
                selected === ROUTING_IDS.web || selected === ROUTING_IDS.foreign
                  ? [LABELS.caddy, null]
                  : [null],
            })
          )
          .join("\n");
      } else if (id === ROUTING_IDS.proxy) {
        const birth = format.includes('"created"')
          ? { created: model.proxyBirth }
          : {};
        result = format.includes('"project"')
          ? json({
              id,
              project: "hack-dev-proxy",
              service: "caddy",
              running: true,
              network: ROUTING_IDS.ingress,
              ip: model.proxyIp,
              ...birth,
            })
          : json({ id, ...birth });
      } else {
        const name = service(id);
        if (format.includes('"sites"')) {
          result = json({
            id,
            created: name === "web" ? model.webBirth : CREATED,
            project: "fixture",
            native: "",
            service: name,
            number: "1",
            oneoff: "False",
            running: model.running,
            paused: false,
            sites:
              name === "web"
                ? [
                    ...Object.entries(LABELS).map(([key, value]) => ({
                      key,
                      value,
                    })),
                    null,
                  ]
                : [null],
            networks: [
              {
                name: "fixture_default",
                id: ROUTING_IDS.network,
                ip: model.running ? "172.27.0.3" : "",
              },
              ...(name === "web"
                ? [
                    {
                      name: "hack-dev",
                      id: ROUTING_IDS.ingress,
                      ip: model.running ? "172.28.0.3" : "",
                    },
                  ]
                : []),
              null,
            ],
          });
        } else if (format.includes("config-hash")) {
          result = json({ id, hash: HASH });
        } else if (format.includes(".Mounts")) {
          result = json({
            id,
            name: `/fixture-${name}-1`,
            project: "fixture",
            native: "",
            service: name,
            number: "1",
            oneoff: "False",
            running: model.running,
            workingDir: join(root, ".hack"),
            configFiles,
            mounts:
              name === "db"
                ? [
                    {
                      type: "volume",
                      name: "fixture_data",
                      source: "/var/lib/docker/volumes/fixture_data/_data",
                      target: "/data",
                      rw: true,
                    },
                  ]
                : [],
            networks: [
              { name: "fixture_default", id: ROUTING_IDS.network },
              ...(name === "web"
                ? [{ name: "hack-dev", id: ROUTING_IDS.ingress }]
                : []),
            ],
          });
        } else if (format.includes(".State.Running")) {
          result = json({
            id,
            running: model.running,
            paused: false,
            status: model.running ? "running" : "exited",
            ...(format.includes("Health") ? { health: "" } : {}),
            ...(format.includes("ExitCode") ? { exitCode: 0 } : {}),
          });
        } else {
          return refuse();
        }
      }
    } else {
      return refuse();
    }
    await hooks.afterProbe?.(args);
    return result;
  };
  const originalKill = process.kill;
  const spies = [
    spyOn(ownership, "createNativeComposeProbe").mockImplementation((opts) => {
      hooks.beforeProbeOwner?.(opts);
      return probe;
    }),
    spyOn(engine, "createNativeComposeEngineIdentityObserver").mockReturnValue(
      null
    ),
    spyOn(shell, "run").mockImplementation(async (args, opts = {}) => {
      opts.beforeSpawn?.();
      if (
        JSON.stringify(args) !==
          json([
            "docker",
            "container",
            args[2],
            ROUTING_IDS.db,
            ROUTING_IDS.web,
          ]) ||
        !["start", "restart", "stop"].includes(args[2] ?? "")
      ) {
        return refuse();
      }
      await opts.onSpawn?.({
        pid: GROUP,
        ownsProcessGroup: true,
        processGroupId: GROUP,
      });
      effects.push([...args]);
      model.running = args[2] !== "stop";
      await hooks.afterEffect?.();
      return model.partial ? 7 : 0;
    }),
    spyOn(process, "kill").mockImplementation((pid, signal) => {
      if (pid === -GROUP && signal === 0) {
        throw Object.assign(new Error("synthetic absent"), { code: "ESRCH" });
      }
      return originalKill.call(process, pid, signal);
    }),
  ];
  const restoreDoubles = () => {
    for (const spy of spies) {
      spy.mockRestore();
    }
  };
  const receiptPath = join(
    root,
    ".hack/.internal/legacy-compose-adoption-v1/receipt.json"
  );
  let lastOperation: RetainedRoutingOperationTiming | undefined;
  /** Every synthetic binding fact except the running state, which lifecycle
   * operations legitimately change. Compared, never reported. */
  const bindingFacts = () => {
    const { running: _running, ...facts } = model;
    return JSON.stringify(facts);
  };
  const originalBinding = bindingFacts();
  return {
    root,
    outer,
    home,
    compiler,
    config,
    compose,
    model,
    resolution,
    hooks,
    commands,
    effects,
    /** Timing of the most recent `operation()` call, for failure attribution. */
    lastOperation: () => lastOperation,
    receiptPath,
    canRestore: lifetime.canRestore,
    track: lifetime.track,
    receipt: async () => {
      const value: unknown = JSON.parse(await readFile(receiptPath, "utf8"));
      if (!(isRecord(value) && isRecord(value.checkout))) {
        return refuse();
      }
      return parseLegacyComposeAdoptionReceipt(value, {
        root: identity(value.checkout.root),
        project: identity(value.checkout.project),
        git: identity(value.checkout.git),
      });
    },
    /**
     * Makes both containers record `hack up`'s file list: the project's
     * Compose file, then Hack's internal override in this fixture's home
     * (HACK-2967). Call before preparation. Returns the override's path.
     */
    recordInternalOverride: async (text: string) => {
      const path = legacyAdoptionInternalOverridePath(root);
      await mkdirOwnedFixture(dirname(path), true);
      await writeOwnedFixture(path, text);
      configFiles = [join(root, ".hack/docker-compose.yml"), path].join(",");
      return path;
    },
    /** The store's proof deadline. Deadline-refusal controls keep the 15 s default;
     * a compound lifecycle test may ask for the 60 s product cap so suite load cannot
     * expire its rollback proof. Both values are well-known product bounds. `null`
     * names no bound at all, which is how `hack config adopt` opens the store. */
    store: (
      opts: {
        readonly timeoutMs?: RetainedRoutingStoreTimeoutMs | null;
        readonly deadline?: number;
      } = {}
    ) =>
      openLegacyComposeAdoptedGenerationStore({
        projectRoot: root,
        ...(opts.timeoutMs === null
          ? {}
          : { timeoutMs: opts.timeoutMs ?? 15_000 }),
        deadline: opts.deadline,
      }),
    operation: async (
      store: Awaited<
        ReturnType<typeof openLegacyComposeAdoptedGenerationStore>
      >,
      generation: Parameters<typeof store.withMutation>[0]["generation"],
      operation: "start" | "stop",
      opts: {
        readonly recover?: boolean;
        readonly numeric?: boolean;
        readonly preparation?: boolean;
        /** The caller deadline for this one operation. Deadline-refusal controls
         * keep the 15 s default; a compound lifecycle test passes the product's
         * default caller deadline, so a slow but unchanged operation under suite
         * load is not refused by a harness deadline shorter than the product's. */
        readonly deadlineMs?: RetainedRoutingOperationDeadlineMs;
      } = {}
    ) => {
      const deadlineMs = opts.deadlineMs ?? 15_000;
      const started = Date.now();
      const deadline = started + deadlineMs;
      const record = (outcome: "returned" | "refused", error?: unknown) => {
        const now = Date.now();
        const code =
          isRecord(error) && typeof error.code === "string"
            ? error.code
            : undefined;
        lastOperation = {
          operation,
          preparation: opts.preparation === true,
          deadlineMs,
          elapsedMs: now - started,
          outcome,
          ...(code ? { code } : {}),
          deadlineExpired: now >= deadline,
          bindingUnchanged: bindingFacts() === originalBinding,
        };
      };
      const run = async (
        input: Parameters<Parameters<typeof store.withMutation>[0]["run"]>[0]
      ) =>
        opts.numeric
          ? 0
          : await runLegacyComposeRetainedRoutingOperation({
              input,
              operation,
              deadline,
            });
      try {
        const code = opts.preparation
          ? await store.withPreparationStop({
              generation,
              binary: compiler,
              deadline,
              recover: opts.recover,
              run,
            })
          : await store.withMutation({
              generation,
              operation,
              services: [],
              binary: compiler,
              deadline,
              recover: opts.recover,
              run,
            });
        record("returned");
        return code;
      } catch (error: unknown) {
        record("refused", error);
        throw error;
      }
    },
    /**
     * Restores HACK_HOME only. Safe while the lifetime is unknown: a HACK_HOME
     * left pointing at this fixture leaks into every later file in the Bun
     * process (HACK-1327). The spies and root stay until {@link cleanup}.
     */
    releaseEnvironment: () => {
      restoreEnv("HACK_HOME", previousHome);
    },
    /** Whether this fixture's own global doubles are still installed. */
    doublesInstalled: () => process.kill !== originalKill,
    /**
     * Restores this fixture's own spies, and no other spy in the shared Bun
     * process, whatever the lifetime says. Only for a case that has proven no
     * work it started is still running; {@link cleanup} is the gated path.
     */
    restoreDoubles,
    cleanup: async () => {
      restoreEnv("HACK_HOME", previousHome);
      if (!lifetime.canRestore()) {
        return refuse();
      }
      restoreDoubles();
      await rm(outer, { recursive: true, force: true });
    },
  };
}

import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  chmod,
  copyFile,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  dockerDaemonIdentityFingerprint,
  dockerEngineSelectionFingerprint,
  ENGINE_SELECTION_NAMES,
} from "../src/lib/docker-helper-environment.ts";
import { isRecord } from "../src/lib/guards.ts";
import {
  nativeAuthoredRuntimeMetadata,
  nativeComposeRuntimeMetadataSelection,
} from "../src/lib/native-authored-runtime-metadata.ts";
import { prepareNativeComposeBuildExecution } from "../src/lib/native-compose-build.ts";
import { openNativeComposeGenerationStore } from "../src/lib/native-compose-generation.ts";
import { renderNativeCompose } from "../src/lib/native-compose-renderer.ts";
import { openNativeComposeRouteClaims } from "../src/lib/native-compose-route-claims.ts";
import { prepareNativeComposeRouteOwner } from "../src/lib/native-compose-route-owner.ts";
import type { NativeRoutingResolution } from "../src/lib/native-routing-plan-protocol.ts";
import { ISOLATED_DOCKER_CONTEXT } from "./helpers/docker-client.ts";
import { composeFixture } from "./helpers/native-compose.ts";
import { mkdirOwnedFixture } from "./helpers/owned-fixture.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const roots: string[] = [];
const children: Bun.Subprocess<"ignore", "pipe", "pipe">[] = [];
const ID = "c".repeat(64);
const ONEOFF = "d".repeat(64);
const BINDING = {
  engineId: "fixture-engine:1",
  proxyId: "a".repeat(64),
  networkId: "b".repeat(64),
  proxyIp: "172.29.0.2",
};
const LITERAL = "literal-$HOME-${UNSET}-$$";
afterEach(async () => {
  for (const child of children.splice(0)) {
    if (child.exitCode === null) {
      child.kill("SIGKILL");
    }
    await child.exited;
  }
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

type Mode =
  | "ordinary"
  | "cleanup-failure"
  | "exposed"
  | "not-ready"
  | "foreign"
  | "changed-input"
  | "source-drift"
  | "replacement"
  | "projection-document"
  | "projection-manifest"
  | "route-drift"
  | "build";

function environment(root: string, source: boolean, automatic = false) {
  return privateCliEnv({
    root,
    env: {
      PATH: `${root}:/usr/bin:/bin`,
      HACK_HOME: join(root, "home"),
      HACK_GLOBAL_CONFIG_PATH: join(root, "home/hack.config.json"),
      DOCKER_CONTEXT: ISOLATED_DOCKER_CONTEXT,
      ...(source
        ? { HACK_CONFIG_COMPILER_BINARY: join(root, "compiler") }
        : {}),
      ...(automatic ? {} : { HACK_RUNTIME_BACKEND: "compose" }),
      HACK_LOGGER: "console",
      HACK_COMPOSE_STARTUP_TIMEOUT_MS: "10000",
      GIT_DIR: "",
      GIT_WORK_TREE: "",
      GIT_COMMON_DIR: "",
    },
  });
}

async function prepareProject(
  mode: Mode,
  compiler: "fixture" | "built" = "fixture"
) {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-routed-run-command-"))
  );
  roots.push(root);
  await mkdirOwnedFixture(join(root, ".hack"));
  await mkdirOwnedFixture(join(root, "home"));
  const input = composeFixture();
  input.plan.worktree.auto_branch = false;
  const web = input.plan.services.web;
  if (!web) {
    throw new Error("Fixture requires web");
  }
  const declared: Record<string, "service"> = { web: "service" };
  if (mode === "build") {
    Reflect.deleteProperty(web, "image");
    web.build = { context: ".", dockerfile: "Dockerfile" };
    web.depends_on = [{ service: "data", condition: "started" }];
    input.plan.services.data = {
      build: { context: ".", dockerfile: "Dockerfile" },
    };
    input.environmentPlan.workloads.data = {};
    input.managedValues.data = {};
    declared.data = "service";
    await Bun.write(join(root, "Dockerfile"), "FROM scratch\n");
  }
  web.environment = { LITERAL: { literal: LITERAL } };
  input.environmentPlan.workloads.web = {
    LITERAL: { kind: "literal", value: LITERAL },
  };
  input.plan.routes = {
    domain: "dev.test",
    aliases: {},
    http: {
      app: {
        service: "web",
        port: 3000,
        protocol: "http",
        hostname: "project",
      },
    },
  };
  const origin = "https://fixture.dev.test";
  const resolution: NativeRoutingResolution = {
    domain: "dev.test",
    domain_origin: "project",
    project_origin: origin,
    aliases: {},
    oauth_alias: null,
    open_preference: "auto",
    open_preference_origin: "default",
    open_origin: origin,
    routes: {
      app: {
        service: "web",
        port: 3000,
        protocol: "http",
        origin,
        aliases: {},
      },
    },
  };
  await Bun.write(
    join(root, ".hack/hack.project.json"),
    JSON.stringify({
      schema_version: 1,
      name: "fixture",
      services: input.plan.services,
      routes: input.plan.routes,
      worktree: { auto_branch: false },
    })
  );
  if (compiler === "built") {
    // Both CLI implementations must derive the full runtime environment when
    // taking over a generation that the other one published.
    await copyFile(
      resolve(import.meta.dir, "../dist/hack-config-compiler"),
      join(root, "compiler")
    );
  } else {
    await Bun.write(
      join(root, "compiler"),
      `#!${process.execPath}
const operation=process.argv[2];
if(operation === "--protocol") console.log(JSON.stringify({transport_version:1,authored_version:1,plan_version:1,resolve_version:1,local_version:1,env_plan_version:1,routing_plan_version:1,network_plan_version:1}));
else {
 const request=operation==="compile"?{}:JSON.parse(await Bun.stdin.text());
 const result={transport_version:1,ok:true,semantic_hash:"a".repeat(64),declared_workloads:${JSON.stringify(declared)},plan:${JSON.stringify(input.plan)}};
 if(${JSON.stringify(mode)}==="changed-input") result.plan.services.web.environment.LITERAL.literal="changed";
 if(operation!=="compile") {result.local_resolution={overlay:null,origin:"project",auto_branch:false,inherit_local:true,resolution_hash:"b".repeat(64)}; if(request.routing_probe===true) result.routing_inputs_required=true; else result.routing_resolution=${JSON.stringify(resolution)};}
 if(operation==="plan") { result.environment_plan=${JSON.stringify(input.environmentPlan)}; if(${JSON.stringify(mode)}==="changed-input") result.environment_plan.workloads.web.LITERAL.value="changed"; }
 console.log(JSON.stringify(result));
}
`
    );
  }
  await chmod(join(root, "compiler"), 0o700);
  return { root, input, declared, resolution };
}

async function fixture(mode: Mode = "ordinary", bound = false) {
  const { root, input, declared, resolution } = await prepareProject(
    mode,
    bound ? "built" : "fixture"
  );
  const owner = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance: null,
    mode: "prepare",
  });
  const generation = await owner.withMutation(async (mutation) => {
    const launchId = owner.identity.ownerToken;
    if (bound) {
      const runtime = nativeAuthoredRuntimeMetadata({
        projectName: "fixture",
        declaredWorkloads: declared,
        routing: resolution,
        selection: nativeComposeRuntimeMetadataSelection(owner.identity),
      });
      for (const [service, metadata] of Object.entries(runtime)) {
        const bindings = input.environmentPlan.workloads[service];
        if (!bindings) {
          throw new Error("Expected runtime metadata bindings");
        }
        for (const [key, value] of Object.entries(metadata)) {
          bindings[key] = { kind: "runtime", value };
        }
      }
    }
    const engine = bound
      ? {
          binding: {
            daemon: dockerDaemonIdentityFingerprint(BINDING.engineId, launchId),
            selection: await dockerEngineSelectionFingerprint({
              // The helper overlays its argument on the runner environment.
              // Match the isolated child's omitted transport settings too.
              env: {
                ...Object.fromEntries(
                  [...ENGINE_SELECTION_NAMES, "DOCKER_HOST"].map((key) => [
                    key,
                    "",
                  ])
                ),
                ...environment(root, false),
              },
              launchId,
              cwd: root,
            }),
          },
          assertCurrent: async () => {},
          assertCompletion: async () => {},
          assertId: () => {},
          assertActive: () => {},
        }
      : undefined;
    const reservation = mutation.reserveGeneration();
    const rendered = renderNativeCompose({
      ...input,
      projectRoot: root,
      runtimeIdentity: owner.identity.composeProject,
      generationIdentity: reservation.generationId,
      ownerToken: owner.identity.ownerToken,
      routingResolution: resolution,
      declaredWorkloads: declared,
    });
    const execution = prepareNativeComposeBuildExecution({
      document: rendered.document,
      projectRoot: root,
      ownerToken: owner.identity.ownerToken,
      composeProject: owner.identity.composeProject,
    });
    const routing = await prepareNativeComposeRouteOwner({
      owner: owner.identity,
      generationId: reservation.generationId,
      document: execution.document,
      plan: input.plan,
      resolution,
      declared,
      previous: [],
      io: {
        ingress: async () => BINDING,
        inventory: async () => {},
        proxy: async () => {},
        claims: async (options) =>
          await openNativeComposeRouteClaims({
            ...options,
            root: join(root, "home/compose-routing"),
          }),
      },
    });
    try {
      const saved = await mutation.publish({
        reservation,
        composeJson: JSON.stringify(routing?.document ?? execution.document),
        profiles: [],
        inputRevision: createHash("sha256").update("fixture").digest("hex"),
        assertFresh: async () => {},
      });
      await mutation.runEffect({
        generation: saved,
        operation: "up",
        ...(engine ? { engine } : {}),
        assertFresh: async () => {},
        assertOwned: async () => {},
        beforeComplete: () => routing?.complete() ?? Promise.resolve(),
        effect: async () => {
          await routing?.markEffectsPossible();
          await routing?.verifyTransition({ deadline: Date.now() + 5000 });
          return { outcome: "complete", value: 0 };
        },
      });
      return saved;
    } finally {
      await routing?.close();
    }
  });
  const document = await owner.readGenerationDocument(generation);
  const receipt = join(
    root,
    ".hack/.internal/native-compose",
    owner.identity.instanceId,
    "receipt.json"
  );
  await owner.close();
  await dockerTransport({
    root,
    mode,
    project: owner.identity.composeProject,
    owner: owner.identity.ownerToken,
    generation: generation.generationId,
  });
  if (bound && mode === "changed-input") {
    const path = join(root, ".hack/hack.project.json");
    const source = await Bun.file(path).json();
    source.services.web.environment.LITERAL.literal = "changed";
    await Bun.write(path, JSON.stringify(source));
  }
  return { root, receipt, generation, document };
}

/** Fake engine observations; real command, generation/claim stores and projection publication. */
async function dockerTransport(opts: {
  root: string;
  mode: Mode;
  project?: string;
  owner?: string;
  generation?: string;
}) {
  await Bun.write(
    join(opts.root, "docker"),
    `#!${process.execPath}
import {appendFileSync,existsSync,readFileSync,unlinkSync,writeFileSync} from "node:fs";
const options=${JSON.stringify(opts)}, binding=${JSON.stringify(BINDING)}, main=${JSON.stringify(ID)}, oneId=${JSON.stringify(ONEOFF)};
const {root,mode}=options,active=root+"/active";
const {project,owner,generation,origins=["https://fixture.dev.test"]}=existsSync(active)?JSON.parse(readFileSync(active,"utf8")):options;
const args=process.argv.slice(2), format=args[args.indexOf("--format")+1]??"", oneFile=root+"/oneoff";
appendFileSync(root+"/commands",JSON.stringify(args)+"\\n");
const hasOne=()=>existsSync(oneFile), oneName=()=>hasOne()?readFileSync(oneFile,"utf8"):"";
const mainId=()=>mode==="replacement"&&existsSync(root+"/spawned")?"e".repeat(64):main;
const ownedNetwork="f".repeat(64), ownedName=project+"_default";
const dataId="9".repeat(64), hasBuild=mode==="build", image="sha256:"+"8".repeat(64);
const stopped=()=>!project||existsSync(root+"/stopped");
const containers=()=>stopped()?[]:[{id:mainId(),name:project+"-web-1",project},...(hasBuild?[{id:dataId,name:project+"-data-1",project}]:[]),...(hasOne()?[{id:oneId,name:oneName(),project}]:[])];
const emit=(value)=>console.log(JSON.stringify(value));
if(args[0]==="buildx") {
 if(!hasBuild||args[args.indexOf("--tag")+1]!==project+"-web:latest")process.exit(91);
 writeFileSync(root+"/built","yes");process.exit(0);
}
if(args[0]==="image") {
 if(!hasBuild||!args.some(a=>a.endsWith(project+"-web:latest")))process.exit(92);
 if(args[1]==="ls"){if(existsSync(root+"/built")) console.log(image);}
 else if(args[1]==="inspect")emit({id:image,instance:project,owner,service:"web",kind:"service",version:"1"});
 else process.exit(93);
 process.exit(0);
}
if(args[0]==="events") process.exit(0);
if(args[0]==="compose") {
 if(args[1]==="version"){console.log("v2.29.8");process.exit(0);}
 if(args.includes("up")){
   const doc=JSON.parse(readFileSync(args[args.indexOf("-f")+1],"utf8")), labels=doc.services.web.labels;
   const current={project:doc.name,owner:labels["io.hack.native-config.owner"],generation:labels["io.hack.native-config.generation"],names:doc["x-hack-native-routing"]?.hostnames,origins:doc["x-hack-native-routing"]?.routes.flatMap(r=>r.origins)??[]};
   if(!current.owner||!current.generation||!current.names||!args.includes("-d"))process.exit(89);
   if(existsSync(root+"/stopped"))unlinkSync(root+"/stopped");
   writeFileSync(active,JSON.stringify(current));
   if(existsSync(root+"/lose-proxy"))writeFileSync(root+"/proxy-loss","yes");
   process.exit(0);
 }
 if(args.includes("down")) {
   if(args.includes("--volumes") || args[args.indexOf("-f")+1]?.includes("/oneoffs/"))process.exit(90);
   writeFileSync(root+"/stopped","yes"); if(hasOne())unlinkSync(oneFile);process.exit(0);
 }
 if(!args.includes("run") || !args.includes("--no-deps")) process.exit(99);
 const file=args[args.indexOf("-f")+1], doc=JSON.parse(readFileSync(file,"utf8"));
 writeFileSync(root+"/delivery",JSON.stringify({file,document:doc,args}));
 if(mode==="projection-document") appendFileSync(file," ");
 if(mode==="projection-manifest") appendFileSync(file.slice(0,-12)+"manifest.json"," ");
 writeFileSync(oneFile,args[args.indexOf("--name")+1]);writeFileSync(root+"/spawned","yes");process.exit(17);
}
if(args[0]==="container"&&args[1]==="rm") {
 if(args.length!==3||args[2]!==oneId) process.exit(98);
 if(mode==="cleanup-failure") process.exit(1);
 unlinkSync(oneFile);process.exit(0);
}
if(args[0]==="info") {
 if(format==="{{.ID}}"){console.log(binding.engineId);process.exit(0);}
 if(mode==="source-drift"&&!existsSync(root+"/changed")) {appendFileSync(root+"/.hack/hack.project.json","\\n ");writeFileSync(root+"/changed","yes");}
 emit(binding.engineId);
} else if(args[0]==="exec") {
 if(stopped()||!origins.length)process.stdout.write("{}\\n200");else process.stdout.write(JSON.stringify({srv0:{listen:[":443"],tls_connection_policies:[{}],routes:[{match:[{host:origins.map(url=>new URL(url).hostname)}],handle:[{handler:"subroute",routes:[{handle:[{handler:"reverse_proxy",upstreams:[{dial:"172.29.0.3:3000"}]}],terminal:true}]}],terminal:true}]}})+"\\n200");
} else if(args[0]==="container"&&args[1]==="ls") {
 if(format.includes('"name"')) for(const row of containers()) emit(row);
 else if(args.includes("label=com.docker.compose.project=hack-dev-proxy")) emit(binding.proxyId);
 else if(args.includes("label=com.docker.compose.project="+project)) for(const row of containers()) emit(row.id);
 else {emit(binding.proxyId);if(existsSync(root+"/collision"))emit("7".repeat(64));for(const row of containers()) emit(row.id);}
} else if(args[0]==="container"&&args[1]==="inspect") {
 for(const id of args.slice(args.indexOf("--format")+2)) {
  const proxy=id===binding.proxyId, one=id===oneId;
  if(id==="7".repeat(64)) emit({id,project:"neighbor",owner:null,instance:null,generation:null,sites:["https://fixture.dev.test",null]});
  else if(format.includes("routeLabels")) emit({id,routeLabels:mode==="exposed"?["caddy_0",null]:[null]});
  else if(format.includes("sites")) emit({id,project:proxy?"hack-dev-proxy":project,owner:proxy?null:owner,instance:proxy?null:project,generation:proxy?null:generation,sites:proxy||one||id===dataId?[null]:[...origins,null]});
  else if(id===dataId) {
    if(format.includes('"health"'))emit({id,name:"/"+project+"-data-1",project,version:"1",owner,instance:project,generation,service:"data",oneoff:"False",state:"running",exitCode:0,health:null,networks:{[ownedName]:{NetworkID:ownedNetwork,Aliases:[project+"-data-1","data"]}}});
    else emit({id,project,owner,instance:project,generation,service:"data",oneoff:"False",running:true,network:null,ip:null});
  }
  else if(proxy) emit({id,project:"hack-dev-proxy",service:"caddy",running:true,network:binding.networkId,ip:((stopped()||existsSync(root+"/lose-proxy"))&&existsSync(root+"/proxy-loss"))||(mode==="route-drift"&&existsSync(root+"/spawned"))?"172.29.0.9":binding.proxyIp});
  else if(format.includes('"health"')) emit({id,name:"/"+(one?oneName():project+"-web-1"),project,version:"1",instance:project,owner:mode==="foreign"?"f".repeat(32):owner,generation,service:"web",oneoff:one?"True":"False",state:one?"exited":mode==="not-ready"?"exited":"running",exitCode:one?17:0,health:null,networks:{[ownedName]:{NetworkID:ownedNetwork,Aliases:one?[oneName()]:[project+"-web-1","web"]},...(origins.length?{"hack-dev":{NetworkID:binding.networkId,Aliases:one?[oneName()]:[project+"-web-1","web"]}}:{})}});
  else emit({id,project,instance:project,owner,generation,service:"web",oneoff:one?"True":"False",running:!one,network:binding.networkId,ip:one?"172.29.0.4":"172.29.0.3"});
 }
} else if(args[0]==="network"&&args[1]==="ls") {if(!stopped()) emit({id:ownedNetwork,name:ownedName,project});}
else if(args[0]==="network"&&args[1]==="inspect") {
 if(format.includes('"owner"')) emit({id:ownedNetwork,name:ownedName,project,version:"1",instance:project,owner,driver:"bridge",internal:false,containers:{[mainId()]:{Name:project+"-web-1"},...(hasBuild?{[dataId]:{Name:project+"-data-1"}}:{})}});
 else emit({id:binding.networkId,name:"hack-dev"});
}
else if(!(["network","volume"].includes(args[0])&&args[1]==="ls")) {console.error("private-command-canary");process.exit(97);}
`
  );
  await chmod(join(opts.root, "docker"), 0o700);
}

async function invoke(
  root: string,
  binary?: string,
  argv: readonly string[] = [
    "run",
    "web",
    "--",
    "synthetic",
    "space arg",
    "$HOME",
    "exit17",
  ],
  automatic = false
) {
  const child = Bun.spawn(
    [
      ...(binary
        ? [binary]
        : [
            process.execPath,
            "--no-env-file",
            resolve(import.meta.dir, "../index.ts"),
          ]),
      ...argv,
    ],
    {
      cwd: root,
      env: environment(root, !binary, automatic),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const outputs = Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  children.push(child);
  return { exit: await child.exited, output: (await outputs).join("") };
}

async function claimsSnapshot(root: string) {
  const base = join(root, "home/compose-routing");
  const paths = await readdir(base, { recursive: true });
  return await Promise.all(
    paths
      .filter((path) => path.endsWith(".json"))
      .sort()
      .map(async (path) => [path, await readFile(join(base, path), "utf8")])
  );
}

test("warm routed source CLI runs a private projection, preserves graph/claims, literal argv/env and exact exit 17", async () => {
  const { root, receipt, generation, document } = await fixture();
  const before = await claimsSnapshot(root);
  const result = await invoke(root);
  expect(result.exit).toBe(17);
  expect(result.output).not.toContain("private-command-canary");
  const delivery = await Bun.file(join(root, "delivery")).json();
  expect(delivery.file).not.toBe(generation.composeFile);
  expect(delivery.file).toContain("/oneoffs/");
  expect(delivery.args).toContain("--no-deps");
  expect(delivery.args.slice(-5)).toEqual([
    "web",
    "synthetic",
    "space arg",
    "$HOME",
    "exit17",
  ]);
  expect(delivery.document.services.web.environment.LITERAL).toBe(
    LITERAL.replaceAll("$", () => "$$")
  );
  expect(
    Object.keys(delivery.document.services.web.labels).some(
      (name) =>
        name === "caddy" ||
        name.startsWith("caddy.") ||
        name.startsWith("caddy_")
    )
  ).toBe(false);
  expect(
    delivery.document.services.web.labels["io.hack.native-config.generation"]
  ).toBe(generation.generationId);
  expect(await Bun.file(generation.composeFile).json()).toEqual(document);
  expect(await claimsSnapshot(root)).toEqual(before);
  const state = await Bun.file(receipt).json();
  expect(state).toMatchObject({
    current: { generationId: generation.generationId },
    stopped: false,
    pending: null,
  });
  expect(await Bun.file(join(root, "oneoff")).exists()).toBe(false);
  const commands = (await readFile(join(root, "commands"), "utf8"))
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line));
  expect(
    commands.filter((args: string[]) => args[0] === "compose")
  ).toHaveLength(1);
  expect(commands.filter((args: string[]) => args[1] === "rm")).toEqual([
    ["container", "rm", ONEOFF],
  ]);
}, 30_000);

test.each([
  "not-ready",
  "foreign",
  "changed-input",
  "source-drift",
] as const)("warm routed source CLI refuses %s before one-off effects", async (mode) => {
  const { root, receipt } = await fixture(mode);
  const result = await invoke(root);
  expect(result.exit).toBe(1);
  expect(result.output).not.toContain("private-command-canary");
  expect(await Bun.file(join(root, "delivery")).exists()).toBe(false);
  expect((await Bun.file(receipt).json()).pending).toBeNull();
}, 30_000);

test("stopped routed source CLI refuses before any Docker request and preserves its saved anchor", async () => {
  const { root, receipt, generation } = await fixture();
  const owner = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance: null,
    mode: "saved",
  });
  try {
    const saved = (await owner.loadCurrent()).generation;
    if (!saved) {
      throw new Error("Expected saved generation");
    }
    await owner.withMutation(async (mutation) => {
      await mutation.runEffect({
        generation: saved,
        operation: "down",
        assertOwned: async () => {},
        effect: async () => ({ outcome: "complete", value: 0 }),
      });
    });
  } finally {
    await owner.close();
  }
  const result = await invoke(root);
  expect(result.exit).toBe(1);
  expect(result.output).toContain("already-ready saved instance");
  expect(await Bun.file(join(root, "commands")).exists()).toBe(false);
  expect((await Bun.file(receipt).json()).current.generationId).toBe(
    generation.generationId
  );
}, 30_000);

test.each([
  "cleanup-failure",
  "exposed",
  "replacement",
] as const)("warm routed source CLI retains recoverable intent after %s", async (mode) => {
  const { root, receipt, generation } = await fixture(mode);
  const before = await claimsSnapshot(root);
  const result = await invoke(root);
  expect(result.exit).toBe(1);
  expect(result.output).not.toContain("private-command-canary");
  expect(await Bun.file(join(root, "delivery")).exists()).toBe(true);
  expect((await Bun.file(receipt).json()).pending).toMatchObject({
    operation: "run",
    generationId: generation.generationId,
    projection: { projectionId: expect.any(String) },
  });
  expect(await claimsSnapshot(root)).toEqual(before);
}, 30_000);

// Run the same TypeScript-written, engine-bound generation through both
// entry points. The candidate must work with no companion on its PATH.
const candidate = process.env.HACK_E2E_CLI_BIN;
const comparisons = [
  "ordinary",
  "not-ready",
  "foreign",
  "changed-input",
  "source-drift",
  "cleanup-failure",
  "exposed",
  "replacement",
  "projection-document",
  "projection-manifest",
  "route-drift",
  "build",
] as const;
async function compare(mode: Mode, binary?: string) {
  const { root, receipt, generation, document } = await fixture(mode, true);
  const before = await claimsSnapshot(root);
  const result = await invoke(root, binary);
  expect(result.output).not.toContain("private-command-canary");
  expect(result.output).not.toContain(LITERAL);
  const state = await Bun.file(receipt).json();
  const log = Bun.file(join(root, "commands"));
  const commands: string[][] = (await log.exists())
    ? (await log.text())
        .trim()
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line))
    : [];
  const executions = commands.filter((args) => args[0] === "compose");
  const removed = commands.filter((args) => args[1] === "rm");
  const spawned = ![
    "foreign",
    "not-ready",
    "source-drift",
    "changed-input",
  ].includes(mode);
  expect(executions).toHaveLength(spawned ? 1 : 0);
  expect(removed.length).toBeLessThanOrEqual(1);
  if (removed.length > 0) {
    expect(removed).toEqual([["container", "rm", ONEOFF]]);
  }
  const complete = mode === "ordinary" || mode === "build";
  if (mode === "build") {
    const builds = commands.filter((args) => args[0] === "buildx");
    expect(builds).toHaveLength(1);
    expect(builds[0]).toContain(
      `${generation.identity.composeProject}-web:latest`
    );
    expect(
      commands.some((args) => args.some((arg) => arg.endsWith("-data:latest")))
    ).toBe(false);
  }
  if (complete) {
    expect(removed).toHaveLength(1);
  }
  if (mode === "exposed") {
    expect(removed).toHaveLength(0);
  }
  expect(await Bun.file(generation.composeFile).json()).toEqual(document);
  expect(await claimsSnapshot(root)).toEqual(before);
  expect(state.current.generationId).toBe(generation.generationId);
  expect(state.stopped).toBe(false);
  if (spawned && !complete) {
    expect(state.pending).toMatchObject({
      operation: "run",
      generationId: generation.generationId,
      projection: { projectionId: expect.any(String) },
    });
  } else {
    expect(state.pending).toBeNull();
  }
  if (spawned) {
    const {
      file,
      document: delivery,
      args,
    } = await Bun.file(join(root, "delivery")).json();
    expect(file).toContain("/oneoffs/");
    expect(args).toContain("--no-deps");
    expect(args.slice(-5)).toEqual([
      "web",
      "synthetic",
      "space arg",
      "$HOME",
      "exit17",
    ]);
    const expected = structuredClone(document);
    Reflect.deleteProperty(expected, "x-hack-native-routing");
    const services = expected.services;
    if (
      !(
        isRecord(services) &&
        isRecord(services.web) &&
        isRecord(services.web.labels)
      )
    ) {
      throw new Error("Expected web workload labels");
    }
    const labels = services.web.labels;
    for (const key of Object.keys(labels)) {
      if (
        key === "caddy" ||
        key.startsWith("caddy.") ||
        key.startsWith("caddy_")
      ) {
        Reflect.deleteProperty(labels, key);
      }
    }
    expect(delivery).toEqual(expected);
    expect(args[args.indexOf("--name") + 1]).toBe(
      `${delivery.name}-run-${file.split("/").at(-2)}`
    );
  }
  expect(result.exit).toBe(complete ? 17 : 1);
  return {
    exit: result.exit,
    pending: state.pending?.operation ?? null,
    spawned: executions.length,
  };
}

const stops = ["ordinary", "projection-document", "proxy-loss"] as const;
async function compareStop(mode: (typeof stops)[number], binary?: string) {
  const { root, receipt, generation, document } = await fixture(
    mode === "proxy-loss" ? "ordinary" : mode,
    true
  );
  const before = await claimsSnapshot(root);
  const live = ([path]: string[]) => path?.includes("/claims/");
  expect(before.filter(live)).toHaveLength(1);
  const state = () => Bun.file(receipt).json();
  const commands = async () =>
    (await readFile(join(root, "commands"), "utf8"))
      .trim()
      .split("\n")
      .map((line): string[] => JSON.parse(line))
      .filter(([tool]) => tool === "compose");
  if (mode === "projection-document") {
    expect((await invoke(root, binary)).exit).toBe(1);
    const pending = (await state()).pending;
    expect(pending).toMatchObject({
      operation: "run",
      generationId: generation.generationId,
      projection: { projectionId: expect.any(String) },
    });
    expect((await invoke(root, binary, ["down"])).exit).toBe(1);
    expect((await state()).pending).toEqual(pending);
    expect(await commands()).toHaveLength(1);
    expect(await claimsSnapshot(root)).toEqual(before);
  }
  if (mode === "proxy-loss") {
    const marker = join(root, "proxy-loss");
    await Bun.write(marker, "yes");
    expect((await invoke(root, binary, ["down"])).exit).toBe(1);
    expect(await Bun.file(join(root, "stopped")).exists()).toBe(true);
    expect((await state()).pending).toMatchObject({
      operation: "down",
      generationId: generation.generationId,
    });
    expect(await claimsSnapshot(root)).toEqual(before);
    await rm(marker);
  }
  const result = await invoke(
    root,
    binary,
    mode === "ordinary" ? ["down"] : ["down", "--recover"]
  );
  expect(result.output).not.toContain("private-command-canary");
  expect(result.exit).toBe(0);
  const after = await state();
  expect(after.stopped).toBe(true);
  expect(after.current.generationId).toBe(generation.generationId);
  expect(after.pending).toBeNull();
  const retired = await claimsSnapshot(root);
  expect(retired.filter(live)).toHaveLength(0);
  expect(retired.some(([path]) => path?.includes("/releases/"))).toBe(true);
  expect(await Bun.file(generation.composeFile).json()).toEqual(document);
  const mutations = await commands();
  const down = mutations.filter((args) => args.includes("down"));
  expect(down).toHaveLength(mode === "proxy-loss" ? 2 : 1);
  for (const args of down) {
    expect(args[args.indexOf("-f") + 1]).toBe(generation.composeFile);
    expect(args).not.toContain("--volumes");
  }
  expect(mutations).toHaveLength(
    down.length + Number(mode === "projection-document")
  );
  return {
    exit: result.exit,
    stopped: after.stopped,
    attempts: mutations.length,
  };
}

const starts = ["fresh", "restart", "handover", "uncertain"] as const;
async function compareStart(
  mode: (typeof starts)[number],
  binary?: string,
  peer?: string,
  automatic = false
) {
  const { root } = await prepareProject("ordinary", "built");
  await dockerTransport({ root, mode: "ordinary" });
  const call = (executable?: string, args?: readonly string[]) =>
    invoke(root, executable, args, automatic);
  const up = await call(binary, ["up", "--detach", "--json"]);
  expect(up.output).not.toContain(LITERAL);
  expect(up.exit).toBe(0);
  const started = JSON.parse(up.output);
  const active = () => Bun.file(join(root, "active")).json();
  const initial = await active();
  expect(started).toEqual({
    ok: true,
    data: { status: "ready", composeProject: initial.project },
  });
  const live = async () =>
    (await claimsSnapshot(root)).filter(([path]) => path?.includes("/claims/"));
  const claims = await live();
  expect(claims).toHaveLength(1);
  expect(initial.names).toEqual(["fixture.dev.test"]);
  const next = mode === "handover" ? peer : binary;
  expect((await call(next)).exit).toBe(17);
  expect(await live()).toEqual(claims);
  if (mode !== "fresh") {
    if (mode === "uncertain") {
      await Bun.write(join(root, "lose-proxy"), "yes");
    }
    const restart = await call(next, ["restart", "--json"]);
    expect(restart.exit).toBe(mode === "uncertain" ? 1 : 0);
    const current = await active();
    expect(current.generation).not.toBe(initial.generation);
    expect(current.owner).toBe(initial.owner);
    expect(await live()).toEqual(claims);
    if (mode === "uncertain") {
      expect((await call(next, ["up", "--detach"])).exit).toBe(1);
      await rm(join(root, "lose-proxy"));
      await rm(join(root, "proxy-loss"));
    } else {
      expect(JSON.parse(restart.output)).toEqual(started);
    }
  }
  const down = await call(
    binary,
    mode === "uncertain" ? ["down", "--recover"] : ["down"]
  );
  expect(down.exit).toBe(0);
  expect(await live()).toHaveLength(0);
  const commands = (await readFile(join(root, "commands"), "utf8"))
    .trim()
    .split("\n")
    .map((line): string[] => JSON.parse(line))
    .filter(([tool, action]) => tool === "compose" && action !== "version");
  expect(commands.filter((args) => args.includes("up"))).toHaveLength(
    mode === "fresh" ? 1 : 2
  );
  expect(
    commands.filter((args) => args.includes("--force-recreate"))
  ).toHaveLength(mode === "fresh" ? 0 : 1);
  expect(commands.filter((args) => args.includes("run"))).toHaveLength(1);
  expect(commands.filter((args) => args.includes("down"))).toHaveLength(1);
  return {
    status: started.data.status,
    operations: commands.length,
    names: initial.names,
  };
}

const transitions = ["rename", "remove", "text", "collision"] as const;
async function changeRoute(
  mode: (typeof transitions)[number],
  binary?: string
) {
  const { root } = await prepareProject("ordinary", "built");
  await dockerTransport({ root, mode: "ordinary" });
  const resolver = join(root, "getent");
  await Bun.write(resolver, "#!/bin/sh\nexit 2\n");
  await chmod(resolver, 0o700);
  const text = mode === "text";
  const up = await invoke(
    root,
    binary,
    text ? ["up", "--detach"] : ["up", "--json"]
  );
  expect(up.exit).toBe(0);
  const advertised = async () => {
    const current = (await claimsSnapshot(root)).filter(([name]) =>
      name?.includes("/claims/")
    );
    return current.map(([, json]) => JSON.parse(json ?? "{}").hostname).sort();
  };
  expect(await advertised()).toEqual(["fixture.dev.test"]);
  if (text) {
    expect(up.output).toContain("https://fixture.dev.test  up in ");
    expect(up.output).toContain(" · compose · 1 route warming");
    expect(up.output).toContain(
      "https://fixture.dev.test [web]  serving · dns: "
    );
    if (process.platform === "linux") {
      expect(up.output).toContain("dns: unconfigured");
      expect(up.output).toContain("Fix DNS: hack global install");
    }
  }
  if (mode === "rename" || mode === "remove") {
    const path = join(root, ".hack/hack.project.json");
    const project = await Bun.file(path).json();
    if (mode === "remove") {
      Reflect.deleteProperty(project, "routes");
    } else {
      project.routes.domain = "next.test";
    }
    await Bun.write(path, JSON.stringify(project));
  }
  if (mode === "collision") {
    await Bun.write(join(root, "collision"), "yes");
  }
  const result = await invoke(
    root,
    binary,
    text ? ["restart"] : ["restart", "--json"]
  );
  expect(result.exit).toBe(mode === "collision" ? 1 : 0);
  if (text) {
    expect(result.output).toContain("https://fixture.dev.test  restarted in ");
  }
  const names = await advertised();
  expect(names).toEqual(
    mode === "remove"
      ? []
      : [mode === "rename" ? "fixture.next.test" : "fixture.dev.test"]
  );
  if (mode === "collision") {
    await rm(join(root, "collision"));
  }
  const stopped = await invoke(root, binary, ["down"]);
  expect(stopped.exit).toBe(0);
  expect(await advertised()).toHaveLength(0);
  const log = (await readFile(join(root, "commands"), "utf8"))
    .trim()
    .split("\n")
    .map((row): string[] => JSON.parse(row));
  const launches = log.filter(
    (args) => args[0] === "compose" && args.includes("up")
  ).length;
  expect(launches).toBe(mode === "collision" ? 1 : 2);
  return { exit: result.exit, launches, names };
}

if (candidate) {
  test("automatic routed startup and restart retain the same Compose engine", async () => {
    const reference = await compareStart("restart", undefined, undefined, true);
    expect(
      await compareStart("restart", resolve(candidate), undefined, true)
    ).toEqual(reference);
  }, 120_000);
  test.each(
    transitions
  )("engine-bound routed change matches the source CLI for %s", async (mode) => {
    const reference = await changeRoute(mode);
    expect(await changeRoute(mode, resolve(candidate))).toEqual(reference);
  }, 90_000);
  test.each(
    starts
  )("engine-bound routed start matches the source CLI for %s", async (mode) => {
    const executable = resolve(candidate);
    const reference = await compareStart(mode, undefined, executable);
    expect(await compareStart(mode, executable)).toEqual(reference);
  }, 120_000);
  test.each(
    stops
  )("engine-bound routed stop matches the source CLI for %s", async (mode) => {
    const reference = await compareStop(mode);
    expect(await compareStop(mode, resolve(candidate))).toEqual(reference);
  }, 60_000);
  test.each(
    comparisons
  )("engine-bound routed run matches the source CLI for %s", async (mode) => {
    const reference = await compare(mode);
    expect(await compare(mode, resolve(candidate))).toEqual(reference);
  }, 60_000);
}

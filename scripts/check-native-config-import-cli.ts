#!/usr/bin/env bun
import {
  copyFile,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { isRecord } from "../src/lib/guards.ts";
import { previewNativeConfigImport } from "../src/lib/native-config-import-preview.ts";

/** Qualify the private mapping and report against the real compiler and relocated CLI. */
const root = resolve(import.meta.dir, "..");
const directory = await realpath(
  await mkdtemp(join(tmpdir(), "native-import-cli-"))
);
const project = join(directory, "project");
const authoredDir = join(project, ".hack");
const bundle = join(directory, "bundle");
const canary = "private-synthetic-import-value";
const config = JSON.stringify({
  name: "fixture",
  env: { defaultOverlay: "QA" },
  worktree: { autoBranch: false, inheritLocal: true },
});
const workloads = {
  web: {
    image: "example/web:1",
    command: ["app", "--mode", "fixture", "$${AMBIENT}", "$$$$"],
    entrypoint: [],
    init: false,
    pull_policy: "never",
    restart: "on-failure:3",
    stop_signal: "SIGTERM",
    stop_grace_period: "2s",
    working_dir: "/app",
    environment: { TOKEN: canary, EMPTY: "" },
  },
  string: {
    image: "example/string:1",
    command: '  /bin/echo  "two words" "" a\\ b $$HOME  ',
    entrypoint: "",
  },
  defaults: {
    image: "example/defaults:1",
    command: null,
    entrypoint: null,
  },
  inactive: {
    image: "example/optional:1",
    profiles: ["qa"],
    entrypoint: ["optional", "$$HOME"],
    command: "echo 'later word' $$INACTIVE",
    environment: [`TOKEN=${canary}`],
  },
};
const compose = JSON.stringify({ name: "fixture", services: workloads });
let checks = 0;
try {
  await mkdir(authoredDir, { recursive: true });
  await mkdir(bundle);
  for (const name of ["hack", "hack-cli-compat"]) {
    await copyFile(join(root, "dist", name), join(bundle, name));
  }
  await copyFile(
    process.env.HACK_CONFIG_COMPILER_BINARY ??
      join(root, "dist/hack-config-compiler"),
    join(bundle, "hack-config-compiler")
  );
  await Bun.write(join(authoredDir, "hack.config.json"), config);
  await Bun.write(join(authoredDir, "docker-compose.yml"), compose);
  const names = await readdir(authoredDir);
  const preview = await previewNativeConfigImport({
    projectRoot: project,
    binary: join(bundle, "hack-config-compiler"),
  });
  assert(
    preview.report.complete && preview.candidate !== undefined,
    "real compiler accepts complete mapping"
  );
  const selected = (
    preview.candidate.services as Record<string, Record<string, unknown>>
  ).web;
  const inactive = (
    preview.candidate.services as Record<string, Record<string, unknown>>
  ).inactive;
  const string = (
    preview.candidate.services as Record<string, Record<string, unknown>>
  ).string;
  const defaults = (
    preview.candidate.services as Record<string, Record<string, unknown>>
  ).defaults;
  assert(
    JSON.stringify(selected?.command) ===
      JSON.stringify({
        exec: ["app", "--mode", "fixture", "${AMBIENT}", "$$"],
      }) &&
      JSON.stringify(inactive?.entrypoint) ===
        JSON.stringify({ exec: ["optional", "$HOME"] }),
    "real compiler accepts literal dollar argv in selected and inactive services"
  );
  assert(
    JSON.stringify(string?.command) ===
      JSON.stringify({
        exec: ["/bin/echo", "two words", "", "a b", "$HOME"],
      }) &&
      JSON.stringify(string?.entrypoint) === JSON.stringify({ exec: [] }) &&
      JSON.stringify(inactive?.command) ===
        JSON.stringify({ exec: ["echo", "later word", "$INACTIVE"] }) &&
      !Object.hasOwn(defaults ?? {}, "command") &&
      !Object.hasOwn(defaults ?? {}, "entrypoint") &&
      preview.report.fields.some(
        (field) =>
          field.pointer === "/services/string/command" &&
          field.status === "normalized" &&
          field.code === "compose_string_exec_argv"
      ),
    "real compiler accepts bounded Compose string words and preserves explicit image defaults"
  );
  assert(
    !JSON.stringify(preview).includes(canary),
    "private candidate never enters serialized report"
  );
  const response = await cli(["--dry-run"]);
  assert(
    response.exit === 0 && response.report.complete === true,
    "relocated CLI accepts exact legacy pair"
  );
  assert(
    response.report.adoption === "not_performed",
    "success does not claim adoption"
  );
  assert(
    JSON.stringify(names) === JSON.stringify(await readdir(authoredDir)),
    "preview creates no selected files"
  );
  assert(
    (await readFile(join(authoredDir, "hack.config.json"), "utf8")) === config,
    "legacy config bytes unchanged"
  );
  assert(
    (await readFile(join(authoredDir, "docker-compose.yml"), "utf8")) ===
      compose,
    "Compose bytes unchanged"
  );
  assert(
    !(await Bun.file(join(directory, "home")).exists()),
    "preview creates no registry/home"
  );
  const usage = await cli([]);
  assert(usage.exit !== 0 && usage.report.ok === false, "non-dry-run refuses");
  await checkStarter("compose");
  await checkStarter("native");
  await Bun.write(
    join(authoredDir, "docker-compose.yml"),
    JSON.stringify({
      name: "fixture",
      services: {
        web: { image: "example/web:1", command: "echo a && true" },
      },
    })
  );
  const ambiguousString = await cli(["--dry-run"]);
  assert(
    ambiguousString.exit !== 0 &&
      fields(ambiguousString.report).some(
        (field) =>
          field.pointer === "/services/web/command" &&
          field.code === "invalid_or_ambiguous_value"
      ),
    "unquoted shell control syntax refuses before adoption or compiler fallback"
  );
  await Bun.write(
    join(authoredDir, "docker-compose.yml"),
    JSON.stringify({
      name: "fixture",
      services: {
        web: { image: "example/web:1", command: "echo $\\$AMBIENT" },
      },
    })
  );
  const synthesizedDollar = await cli(["--dry-run"]);
  assert(
    synthesizedDollar.exit !== 0 &&
      fields(synthesizedDollar.report).some(
        (field) =>
          field.pointer === "/services/web/command" &&
          field.code === "invalid_or_ambiguous_value"
      ),
    "raw unpaired dollars refuse before word splitting can synthesize a pair"
  );
  await Bun.write(
    join(authoredDir, "docker-compose.yml"),
    JSON.stringify({
      services: {
        web: { image: "example/web:1" },
        inactive: {
          image: "example/optional:1",
          profiles: ["qa"],
          working_dir: "relative-private-path",
        },
      },
    })
  );
  const semantic = await cli(["--dry-run"]);
  assert(
    semantic.exit !== 0 &&
      fields(semantic.report).some(
        (field) => field.code === "candidate_compiler_refused"
      ),
    "compiler validates unsupported path in inactive profile"
  );
  await Bun.write(
    join(authoredDir, "docker-compose.yml"),
    `services: {web: {image: one, image: "${canary}"}}`
  );
  const duplicate = await cli(["--dry-run"]);
  assert(
    duplicate.exit !== 0 &&
      fields(duplicate.report).some((field) => field.code === "duplicate_key"),
    "duplicate source keys refuse without normalized fallback"
  );
  await Bun.write(join(authoredDir, "docker-compose.yml"), compose);
  await Bun.write(join(authoredDir, "hack.local.json"), canary);
  const local = await cli(["--dry-run"]);
  assert(
    local.exit !== 0 &&
      fields(local.report).some(
        (field) => field.code === "local_or_dotenv_input_outside_first_slice"
      ),
    "local input explicitly stays outside first slice"
  );
  console.log(
    `native-config-import-cli: ${checks} checks passed (read-only, real compiler, no runtime effects)`
  );
} finally {
  await rm(directory, { recursive: true, force: true });
}

function assert(condition: boolean, message: string): asserts condition {
  if (!condition) {
    throw new Error(message);
  }
  checks++;
}
function fields(report: Record<string, unknown>): Record<string, unknown>[] {
  assert(
    Array.isArray(report.fields) && report.fields.every(isRecord),
    "report has field-only diagnostic objects"
  );
  return report.fields;
}
async function invoke(
  args: readonly string[],
  cwd: string,
  backend?: "native" | "compose"
) {
  const child = Bun.spawn([join(bundle, "hack"), ...args], {
    cwd,
    env: {
      PATH: process.env.PATH,
      HOME: directory,
      HACK_HOME: join(directory, backend ?? "home"),
      HACK_DAEMON_AUTOSTART_DISABLE: "1",
      ...(backend ? { HACK_RUNTIME_BACKEND: backend } : {}),
      FORCE_COLOR: "0",
    },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [stdout, stderr, exit] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  assert(
    !(stdout + stderr).includes(canary),
    "CLI response contains no authored private literal"
  );
  assert(
    !(stdout + stderr).includes("relative-private-path"),
    "compiler refusal contains no authored private literal"
  );
  return { stdout, exit };
}

async function cli(
  args: readonly string[],
  cwd = project,
  backend?: "compose" | "native"
) {
  const { stdout, exit } = await invoke(
    ["config", "import", "--path", cwd, "--json", ...args],
    cwd,
    backend
  );
  const report: unknown = JSON.parse(stdout);
  assert(isRecord(report), "CLI returns a report object");
  assert(
    !(
      Object.hasOwn(report, "candidate") ||
      Object.hasOwn(report, "semantic_hash")
    ),
    "CLI exposes neither private candidate nor compiler identity"
  );
  return { report, exit };
}

async function checkStarter(backend: "compose" | "native") {
  const cwd = join(directory, `starter-${backend}`);
  await mkdir(cwd);
  const init = await invoke(
    ["init", "--compose", "--manual", "--auto", "--name", "starter"],
    cwd,
    backend
  );
  assert(init.exit === 0, `${backend} starter initialized`);
  const settings = join(cwd, ".hack/hack.config.json");
  const yaml = join(cwd, ".hack/docker-compose.yml");
  const before = await readFile(settings, "utf8");
  const original = await readFile(yaml, "utf8");
  const result = await cli(["--dry-run"], cwd, backend);
  const rows = fields(result.report);
  assert(
    result.exit === 1 &&
      result.report.complete === false &&
      result.report.adoption === "not_performed" &&
      !rows.some((field) => field.code === "unsupported_field") &&
      rows.some(
        (field) =>
          field.pointer === "/services/app/labels" &&
          field.target === "/routes/http/app" &&
          field.status === "normalized"
      ) &&
      rows.some((field) => field.code === "compose_checkout_bind") &&
      rows.some((field) => field.code === "native_application_pending") &&
      rows.some((field) => field.code === "http_probe_contract_unsupported") ===
        (backend === "native") &&
      rows.some((field) => field.code === "isolated_ingress_unsupported") ===
        (backend === "native"),
    `${backend} starter maps its route without dropping unsupported behavior`
  );
  const human = await invoke(["config", "import", "--dry-run"], cwd, backend);
  assert(
    human.exit === 1 &&
      human.stdout.includes(
        "internal DNS and TLS settings in hack.config.json"
      ) &&
      human.stdout.includes(
        "log backend and cleanup settings in hack.config.json"
      ) &&
      human.stdout.includes("config adopt --dry-run"),
    "human preview distinguishes settings and resource adoption"
  );
  assert(
    (await readFile(settings, "utf8")) === before &&
      (await readFile(yaml, "utf8")) === original,
    "preview preserves the generated inputs"
  );
  if (backend !== "compose") {
    return;
  }
  // Independent positive control for the supported route and mount subset.
  const minimal = JSON.stringify({
    name: "starter",
    dev_host: "starter.hack.local",
    open: { prefer: "dev" },
  });
  await Bun.write(settings, minimal);
  const supported = await cli(["--dry-run"], cwd, backend);
  assert(
    supported.exit === 0 &&
      supported.report.complete === true &&
      supported.report.adoption === "not_performed",
    "the compiled bundle accepts the bounded checkout route"
  );
  const edited = original.replace("..:/app", "../missing:/app");
  await Bun.write(yaml, edited);
  const changed = await cli(["--dry-run"], cwd, backend);
  assert(
    edited !== original &&
      changed.exit === 1 &&
      changed.report.complete === false &&
      fields(changed.report).some(
        (field) =>
          field.pointer === "/services/app/volumes/0" &&
          field.status === "refused"
      ) &&
      (await readFile(yaml, "utf8")) === edited &&
      (await readFile(settings, "utf8")) === minimal,
    "an unverified child bind stays refused and unchanged"
  );
}

import { afterEach, beforeEach, expect, test } from "bun:test";
import { chmod, mkdir, mkdtemp, readdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * HACK-1300, HACK-3008: with the native engine selected, `config validate`
 * accepts every image reference form `hack up` resolves (a tag, a registry
 * host, a repository digest, a content ID) and refuses, by service and
 * reference, only a form `hack up` refuses. The `pull_policy` refusal needs
 * the real compiler and is covered in `doctor-native-format.test.ts`.
 *
 * Every CLI case uses a stub compiler and a temporary HOME, and names no native
 * runtime (`HACK_NATIVE_BINARY` is not a path), so the answer is this
 * frontend's own check on every platform; the runtime's half of the check is
 * covered against a stand-in in `native-authored-images.test.ts`. Nothing
 * reaches a runtime, registry, Docker socket or the real home directory.
 */
const root = resolve(import.meta.dir, "..");
/** Each case spawns the source CLI; its cold start can exceed bun's default. */
const CLI_TIMEOUT_MS = 30_000;
const CONTENT_ID = `sha256:${"d".repeat(64)}`;
const DIGEST = `docker.io/library/busybox@sha256:${"e".repeat(64)}`;
const FORMS =
  "use name:tag, registry-host/name:tag, name@sha256:<digest> or a sha256:<image ID>";
const REASON = `is not an image reference the native engine accepts; ${FORMS}`;
const HOW_UP_REFUSES =
  "hack up refuses this project with E_NATIVE_PROJECT_UNSUPPORTED (native_image_reference).";
let directory = "";

beforeEach(async () => {
  directory = await mkdtemp(join(tmpdir(), "hack-native-validate-image-"));
});
afterEach(async () => {
  await rm(directory, { recursive: true, force: true });
});

function plan(images: Readonly<Record<string, string>>, jobs = {}) {
  return {
    plan_version: 1,
    worktree: { auto_branch: true, inherit_local: true },
    services: Object.fromEntries(
      Object.entries(images).map(([name, image]) => [name, { image }])
    ),
    jobs,
  };
}

test("the bare native_graph_admission text is the runtime's alone", async () => {
  // The frontend no longer repeats the runtime's value-free refusal for an
  // image: a reference it can name is refused by name, before the runtime.
  const frontend = await Promise.all(
    ["src/commands/config-validate.ts", "src/commands/doctor.ts"].map((file) =>
      Bun.file(join(root, file)).text()
    )
  );
  for (const source of frontend) {
    expect(source).not.toContain("native_graph_admission");
  }
});

async function runValidate(opts: {
  readonly backend?: string;
  readonly images: Readonly<Record<string, string>>;
  readonly project?: boolean;
  readonly json?: boolean;
}) {
  const compiler = join(directory, "compiler");
  const file = join(directory, "input.json");
  const home = join(directory, "home");
  await mkdir(home);
  await Bun.write(file, '{"schema_version":1,"name":"example"}');
  if (opts.project) {
    await mkdir(join(directory, ".hack"));
    await Bun.write(
      join(directory, ".hack/hack.project.json"),
      '{"schema_version":1,"name":"example"}'
    );
  }
  const response = {
    transport_version: 1,
    ok: true,
    plan: plan(opts.images),
    semantic_hash: "a".repeat(64),
    ...(opts.project
      ? {
          declared_workloads: Object.fromEntries(
            Object.keys(opts.images).map((name) => [name, "service"])
          ),
          local_resolution: {
            overlay: null,
            origin: "project",
            auto_branch: true,
            inherit_local: true,
            resolution_hash: "b".repeat(64),
          },
        }
      : {}),
  };
  await Bun.write(
    compiler,
    `#!${process.execPath}\nif (process.argv[2] === '--protocol') { console.log('{"transport_version":1,"authored_version":1,"plan_version":1,"resolve_version":1,"local_version":1,"env_plan_version":1}'); } else { console.log(${JSON.stringify(JSON.stringify(response))}); }`
  );
  await chmod(compiler, 0o755);
  const child = Bun.spawn(
    [
      process.execPath,
      join(root, "index.ts"),
      "config",
      "validate",
      ...(opts.project ? [] : ["--file", file]),
      ...(opts.json === false ? [] : ["--json"]),
    ],
    {
      cwd: directory,
      env: privateCliEnv({
        root: directory,
        home,
        env: {
          PATH: "/usr/bin:/bin",
          HACK_LOGGER: "console",
          HACK_CONFIG_COMPILER_BINARY: compiler,
          // Not a path: no native runtime is asked, on any platform.
          HACK_NATIVE_BINARY: "none",
          ...(opts.backend === undefined
            ? {}
            : { HACK_RUNTIME_BACKEND: opts.backend }),
        },
      }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    }
  );
  const [stdout, stderr, exit] = await Promise.all([
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
    child.exited,
  ]);
  return { stdout, stderr, exit, home };
}

test.each([
  ["a character outside the reference class, explicit file", false],
  ["a character outside the reference class, discovered project", true],
])(
  "native engine refuses %s by service and reference, before any state",
  async (_name, project) => {
    const result = await runValidate({
      backend: "native",
      images: { web: "busybox:1.37.0!", api: "busybox:1.37.0" },
      project,
    });
    expect(result.exit).toBe(1);
    expect(JSON.parse(result.stdout)).toEqual({
      transport_version: 1,
      ok: false,
      error: {
        code: "native_image_reference",
        message: `Service web: image busybox:1.37.0! ${REASON} (native_image_reference).\n${HOW_UP_REFUSES}`,
        images: [
          {
            workloads: ["web"],
            reference: "busybox:1.37.0!",
            code: "native_image_reference",
            reason: REASON,
          },
        ],
      },
    });
    expect(result.stdout + result.stderr).not.toContain(
      "native_graph_admission"
    );
    // No runtime, registry or project state was created: only the fixture remains.
    expect((await readdir(directory)).sort()).toEqual(
      [
        ...(project ? [".hack"] : []),
        "compiler",
        "docker-client",
        "home",
        "input.json",
      ].sort()
    );
    if (project) {
      expect(await readdir(join(directory, ".hack"))).toEqual([
        "hack.project.json",
      ]);
    }
    expect(await readdir(result.home, { recursive: true })).toEqual([]);
  },
  CLI_TIMEOUT_MS
);

test(
  "native human refusal names each service and reference, without help or stack",
  async () => {
    const result = await runValidate({
      backend: "native",
      images: {
        web: `sha256:${"D".repeat(64)}`,
        api: `sha256:${"D".repeat(64)}`,
        db: "busybox:1.37.0!",
      },
      json: false,
    });
    expect(result.exit).toBe(1);
    expect(result.stdout).toBe("");
    // One line per reference, in the order of the references' text.
    expect(result.stderr).toBe(
      `native_image_reference: Service db: image busybox:1.37.0! ${REASON} (native_image_reference).\nServices api, web: image sha256:${"D".repeat(64)} ${REASON} (native_image_reference).\n${HOW_UP_REFUSES}\n`
    );
  },
  CLI_TIMEOUT_MS
);

test.each([
  ["native engine, registry tag", "native", "busybox:1.37.0"],
  ["native engine, name without a tag", "native", "busybox"],
  ["native engine, registry host", "native", "ghcr.io/example/app:1.2.3"],
  ["native engine, repository digest", "native", DIGEST],
  ["native engine, content ID", "native", CONTENT_ID],
  ["unset backend, repository digest", undefined, DIGEST],
  ["compose backend, repository digest", "compose", DIGEST],
  // The Compose engine has its own image handling; this check is the native engine's.
  [
    "compose backend, a form the native engine refuses",
    "compose",
    "busybox:1!",
  ],
])(
  "%s is valid",
  async (_name, backend, image) => {
    const result = await runValidate({ backend, images: { web: image } });
    expect(result.exit).toBe(0);
    expect(JSON.parse(result.stdout)).toMatchObject({
      ok: true,
      plan: { services: { web: { image } } },
    });
  },
  CLI_TIMEOUT_MS
);

test(
  "native engine, discovered project: a registry tag is valid and creates no state",
  async () => {
    const result = await runValidate({
      backend: "native",
      images: { web: "busybox:1.37.0" },
      project: true,
    });
    expect(result.exit).toBe(0);
    expect(JSON.parse(result.stdout)).toMatchObject({ ok: true });
    expect(await readdir(result.home, { recursive: true })).toEqual([]);
  },
  CLI_TIMEOUT_MS
);

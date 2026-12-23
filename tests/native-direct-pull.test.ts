import { afterEach, expect, test } from "bun:test";
import { createHash, randomUUID } from "node:crypto";
import {
  appendFile,
  chmod,
  lstat,
  mkdtemp,
  readFile,
  realpath,
  rename,
  rm,
  symlink,
  unlink,
} from "node:fs/promises";
import { join } from "node:path";
import { tryDirectPull } from "../src/backends/native-direct-pull.ts";
import {
  loadNativeProjectRun,
  type NativeProjectRun,
  nativeRestartOperationLock,
  saveNativeProjectRun,
} from "../src/backends/native-project-run.ts";
import { invokeNativeRuntime } from "../src/backends/native-runtime-client.ts";
import { ClosedCliError, HackCliError } from "../src/lib/cli-result.ts";
import { restoreEnv } from "./helpers/env.ts";
import {
  mkdirOwnedFixture,
  writeOwnedFixture,
} from "./helpers/owned-fixture.ts";

const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

const pin = `sha256:${"d".repeat(64)}`;
const redis = "docker.io/library/redis:7";
const bun = "docker.io/oven/bun:1";
const tag = "registry.test:5000/demo/web:edge";
const pinned = `registry.test:5000/demo/web@${pin}`;
const namespace = "c".repeat(64);
const plan = "b".repeat(64);
const message = "Native pull could not verify the selected images";

function proof(reference: string) {
  const tagged = !reference.includes("@");
  return {
    phase: "archive-verified",
    platform: "linux/arm64",
    pinned_reference: tagged
      ? `${reference.slice(0, reference.lastIndexOf(":"))}@${pin}`
      : reference,
    archive_sha256: "f".repeat(64),
    archive_reused: false,
    image_id: `sha256:${"e".repeat(64)}`,
    ...(tagged
      ? {
          tag_resolution: {
            reference,
            source_digest: pin,
            registry: reference.slice(0, reference.indexOf("/")),
            resolved_at_unix_seconds: 1,
            source: "registry",
          },
        }
      : {}),
  } as const;
}

const services = {
  api: { build: { context: "../api", target: "server" } },
  cache: { image: "redis:7" },
  alias: { image: redis },
  optional: { image: "postgres:17", profiles: ["other"] },
  digest: { image: `${tag}@${pin}` },
  same: { image: pinned },
  job: { build: "../job", profiles: ["selected"] },
};

async function fixture(
  specs: Record<
    string,
    { profiles?: string[]; image?: string; build?: unknown }
  > = services,
  homeName = "native"
) {
  const root = await realpath(await mkdtemp("/tmp/hpull-"));
  roots.push(root);
  const projectRoot = join(root, "project");
  const projectDir = join(projectRoot, ".hack");
  const composeFile = join(projectDir, "docker-compose.yml");
  const home = join(root, homeName);
  const runtime = { home, binary: join(root, "hack-native") };
  await mkdirOwnedFixture(projectDir, true);
  const text = JSON.stringify({ services: specs });
  await writeOwnedFixture(composeFile, text);
  await writeOwnedFixture(
    join(projectDir, "hack.config.json"),
    JSON.stringify({ name: "demo", dev_host: "demo.hack.local" })
  );
  const selection = {
    profiles: ["selected"],
    branch: null as string | null,
    metadata: {
      projectName: "demo",
      devHost: "demo.hack.local",
      aliasHost: null,
    },
  };
  const scope = { projectRoot, projectDir, nativeHome: home, branch: null };
  const calls: string[] = [];
  const cached: string[] = [];
  const scans: string[] = [];
  const payloads: Uint8Array[] = [];
  const checks: { profiles: string[]; builds?: Record<string, unknown> }[] = [];
  const controls = {
    available: true,
    eligible: true,
    builder: true,
    active: true,
    namespace,
    beforeInspect: undefined as (() => Promise<void>) | undefined,
    beforeCheck: undefined as (() => Promise<void>) | undefined,
    bases: new Map([
      ["api", [redis, bun]],
      ["job", [tag, bun]],
    ]),
    onLookup: async (reference: string): Promise<unknown> => proof(reference),
  };
  const invoke: typeof invokeNativeRuntime = async ({
    args,
    privateInput,
    runtime,
    cwd,
  }) => {
    const [group, action, verb] = args;
    calls.push(`${group} ${action}`);
    expect(runtime.home).toBe(home);
    expect(cwd).toBe(projectRoot);
    if (group === "runtime" && action === "setup" && verb === "inspect") {
      await controls.beforeInspect?.();
      return {
        protocol_version: 1,
        state: "not_set_up",
        code: "E_NATIVE_SETUP_REQUIRED",
        installation_state: "not_set_up",
        setup_only: false,
        supported_host: true,
        direct_projects: true,
        pins: [
          {
            url: "https://example.test/image",
            size_bytes: 32,
            archive_sha256: plan,
          },
        ],
      };
    }
    if (group === "direct-vmm" && action === "prepare-home") {
      await mkdirOwnedFixture(home, true);
      return { prepared: true };
    }
    if (group === "project" && action === "plan") {
      const active = Object.fromEntries(
        Object.entries(specs).map(([key, spec]) => [
          key,
          {
            active:
              controls.active &&
              (!spec.profiles ||
                spec.profiles.some((name) =>
                  selection.profiles.includes(name)
                )),
          },
        ])
      );
      return {
        plan_id: plan,
        plan: {
          namespace: controls.namespace,
          compose_sha256: createHash("sha256").update(text).digest("hex"),
          services: active,
        },
      };
    }
    if (
      group === "direct-vmm" &&
      action === "project" &&
      verb === "check" &&
      privateInput
    ) {
      payloads.push(privateInput);
      const { input, scope: requested } = JSON.parse(
        new TextDecoder().decode(privateInput)
      );
      expect(requested.branch).toBe(selection.branch);
      expect(requested.project).toBe(projectRoot);
      expect(input.compose_file).toBe(".hack/docker-compose.yml");
      expect(input.shared_source).toBe(true);
      expect(input.profiles).toEqual(selection.profiles);
      checks.push(input);
      await controls.beforeCheck?.();
      const normalized = JSON.parse(
        await readFile(input.normalized_file, "utf8")
      );
      if (
        normalized.services.api?.image === `sha256:${"0".repeat(64)}` &&
        !input.builds
      ) {
        return {
          eligible: false,
          ...(controls.builder ? { oci_builds: true } : {}),
        };
      }
      return { eligible: controls.eligible };
    }
    if (
      group === "runtime" &&
      action === "build-image" &&
      args.includes("--bases")
    ) {
      const file = args[3] ?? "";
      expect((await lstat(file)).mode & 0o777).toBe(0o600);
      const request = JSON.parse(await readFile(file, "utf8"));
      scans.push(request.context);
      if (request.context === "api") {
        expect(request.target).toBe("server");
      }
      return controls.bases.get(request.context) ?? [];
    }
    const admit = (raw: string) => ({
      reference: raw.includes("/") ? raw : `docker.io/library/${raw}`,
      kind: "registry",
    });
    if (group === "runtime" && action === "admit-image") {
      return admit(args[3] ?? "");
    }
    if (group === "runtime" && action === "admit-images" && privateInput) {
      return JSON.parse(new TextDecoder().decode(privateInput)).map(admit);
    }
    if (group === "runtime" && action === "cache-image") {
      const reference = args[3] ?? "";
      expect(args.slice(2, 5)).toEqual(["--reference", reference, "--json"]);
      expect(args.slice(-2)).toEqual(["--image-tag-mode", "refresh"]);
      expect(privateInput).toBeUndefined();
      const { lock } = await nativeRestartOperationLock({
        ...scope,
        branch: selection.branch,
      });
      expect(await lstat(lock).catch(() => null)).toBeNull();
      cached.push(reference);
      return controls.onLookup(reference);
    }
    throw new Error("unexpected runtime effect");
  };
  const pull = (parent = root, nativeParent = parent) =>
    tryDirectPull({
      project: {
        projectRoot: join(parent, "project"),
        projectDir: join(parent, "project/.hack"),
        composeFile: join(parent, "project/.hack/docker-compose.yml"),
      },
      runtime: { ...runtime, home: join(nativeParent, homeName) },
      invoke,
      available: async () => controls.available,
      select: async () => ({ ...selection, profiles: [...selection.profiles] }),
    });
  const save = async (direct: boolean) => {
    await mkdirOwnedFixture(home, true);
    const run: NativeProjectRun = {
      run: "1".repeat(32),
      owner: "2".repeat(32),
      namespace,
      planId: plan,
      effectiveEnvName: null,
      aws: null,
      profiles: ["running"],
      ...(direct ? { direct: { phase: "running", boot: randomUUID() } } : {}),
    };
    await saveNativeProjectRun({ ...scope, branch: selection.branch, run });
    return run;
  };
  return {
    root,
    runtime,
    calls,
    cached,
    scans,
    checks,
    payloads,
    controls,
    scope,
    selection,
    composeFile,
    home,
    pull,
    save,
  };
}

test("fresh Direct pull checks the selected builds and caches service images before reachable bases", async () => {
  const f = await fixture();
  const results = await f.pull();
  expect(f.checks).toHaveLength(2);
  expect(f.checks[0]?.builds).toBeUndefined();
  expect(Object.keys(f.checks[1]?.builds ?? {})).toEqual(["api", "job"]);
  expect(f.payloads.every((buf) => buf.every((byte) => byte === 0))).toBe(true);
  expect(f.scans.slice(0, 2)).toEqual(["api", "job"]);
  expect(f.cached).toEqual([redis, pinned, bun, tag]);
  expect(results).toEqual(f.cached.map(proof));
  expect(await loadNativeProjectRun(f.scope)).toBeNull();
});

test("an active scratch-only target needs no downloads and no enrollment", async () => {
  const f = await fixture({ api: services.api });
  f.controls.bases.clear();
  expect(await f.pull()).toEqual([]);
  expect(f.checks).toHaveLength(2);
  expect(f.cached).toEqual([]);
  expect(await loadNativeProjectRun(f.scope)).toBeNull();
});

test("parent aliases use canonical project and home paths for first use and retained pulls", async () => {
  const f = await fixture({ api: services.api }, "absent/parent/native");
  const alias = join(f.root, "alias");
  await symlink(f.root, alias);
  f.selection.branch = "review";
  expect(await f.pull(alias)).toEqual([proof(redis), proof(bun)]);
  const previous = await f.save(true);
  expect(await f.pull(alias)).toEqual([proof(redis), proof(bun)]);
  expect(await loadNativeProjectRun({ ...f.scope, branch: "review" })).toEqual(
    previous
  );
});

test.each([
  "project",
  "native",
])("retargeting the %s parent stops the next lookup", async (which) => {
  const f = await fixture();
  const other = await fixture();
  await mkdirOwnedFixture(other.home, true);
  const alias = join(f.root, "alias");
  await symlink(f.root, alias);
  f.controls.onLookup = async (ref) => {
    await unlink(alias);
    await symlink(other.root, alias);
    return proof(ref);
  };
  const pull =
    which === "project" ? f.pull(alias, f.root) : f.pull(f.root, alias);
  await expect(pull).rejects.toThrow(message);
  expect(f.cached).toEqual([redis]);
  expect(
    await lstat(join(other.scope.projectDir, ".internal")).catch(() => null)
  ).toBeNull();
});

test.each([
  "native",
  ".hack",
  ".internal",
  "native-runs",
])("a symlinked %s directory never authorizes a Direct pull", async (leaf) => {
  const f = await fixture();
  await f.save(true);
  const internal = join(f.scope.projectDir, ".internal");
  const path = {
    native: f.home,
    ".hack": f.scope.projectDir,
    ".internal": internal,
    "native-runs": join(internal, "native-runs"),
  }[leaf];
  await rename(path, `${path}-saved`);
  await symlink(`${path}-saved`, path);
  await expect(f.pull()).rejects.toThrow();
  expect(f.cached).toEqual([]);
  expect(f.calls).toEqual([]);
});

test("disabled builds transfer only fresh active builds before preparing a home", async () => {
  const previous = process.env.HACK_NATIVE_BUILDS;
  process.env.HACK_NATIVE_BUILDS = "0";
  try {
    const f = await fixture();
    expect(await f.pull()).toBeUndefined();
    expect(f.calls).toEqual(["runtime setup"]);
    expect(await lstat(f.home).catch(() => null)).toBeNull();
    await f.save(true);
    await expect(f.pull()).rejects.toThrow(message);
    expect(f.cached).toEqual([]);
    const other = await fixture({ job: services.job, cache: services.cache });
    other.selection.profiles = [];
    expect(await other.pull()).toEqual([proof(redis)]);
  } finally {
    restoreEnv("HACK_NATIVE_BUILDS", previous);
  }
});

test("fresh configuration errors keep their closed reason before any effects", async () => {
  const f = await fixture({
    api: { ...services.api, image: "synthetic-private" },
  });
  const result = await f.pull().catch((error: unknown) => error);
  expect(result).toBeInstanceOf(HackCliError);
  expect(result).toMatchObject({ code: "E_NATIVE_PROJECT_UNSUPPORTED" });
  expect(String(result)).toContain("may not declare both image and build");
  expect(String(result)).not.toContain("synthetic-private");
  expect(f.calls).toEqual(["runtime setup"]);
  await f.save(true);
  await expect(f.pull()).rejects.toThrow(message);
  expect(f.cached).toEqual([]);
  const malformed = await fixture();
  await appendFile(malformed.composeFile, "\n[synthetic-private");
  await expect(malformed.pull()).rejects.toThrow("not valid UTF-8 YAML");
  expect(malformed.calls).toEqual(["runtime setup"]);
});

test("only fresh preflight can expose a closed error and never an unexpected one", async () => {
  const f = await fixture({ cache: services.cache });
  const closed = new ClosedCliError("Setup inspection unavailable.");
  f.controls.beforeInspect = async () => {
    throw closed;
  };
  await expect(f.pull()).rejects.toThrow(closed.message);
  f.controls.beforeInspect = async () => {
    throw new Error("synthetic-private");
  };
  await expect(f.pull()).rejects.toThrow(message);
  f.controls.beforeInspect = undefined;
  f.controls.onLookup = async () => {
    throw closed;
  };
  await expect(f.pull()).rejects.toThrow(message);
  expect(f.cached).toEqual([redis]);
});

test("branch and profile selection leave the default branch's pool mapping alone", async () => {
  const f = await fixture({
    cache: services.cache,
    optional: services.optional,
  });
  const other = await f.save(false);
  f.selection.branch = "review";
  f.selection.profiles = ["other"];
  await f.pull();
  expect(f.cached).toEqual([redis, "docker.io/library/postgres:17"]);
  expect(f.checks[0]?.profiles).toEqual(["other"]);
  expect(await loadNativeProjectRun(f.scope)).toEqual(other);
  expect(
    await loadNativeProjectRun({ ...f.scope, branch: "review" })
  ).toBeNull();
});

test("a stale plan or a foreign retained namespace refuses before registry access", async () => {
  for (const retained of [false, true]) {
    const f = await fixture();
    if (retained) {
      await f.save(true);
      f.controls.namespace = "f".repeat(64);
    } else {
      f.controls.active = false;
    }
    await expect(f.pull()).rejects.toThrow(message);
    expect(f.cached).toEqual([]);
    expect(f.scans).toEqual([]);
  }
});

test("a mapping appearing during fresh refusal prevents pool transfer", async () => {
  const f = await fixture({ cache: services.cache });
  f.controls.eligible = false;
  f.controls.beforeCheck = async () => {
    await f.save(true);
  };
  await expect(f.pull()).rejects.toThrow(message);
  expect(f.cached).toEqual([]);
  expect((await loadNativeProjectRun(f.scope))?.direct?.phase).toBe("running");
});

test("an unsupported pull rechecks the mapping and profile before pool transfer", async () => {
  const f = await fixture({
    web: { build: { context: "..", args: { COLOR: "blue" } } },
  });
  f.controls.beforeInspect = async () => {
    await f.save(true);
  };
  await expect(f.pull()).rejects.toThrow(message);
  expect(f.calls).toEqual(["runtime setup"]);
  const other = await fixture({ cache: services.cache });
  other.controls.eligible = false;
  other.controls.beforeCheck = async () => {
    other.selection.profiles = [];
  };
  await expect(other.pull()).rejects.toThrow(message);
  expect(other.cached).toEqual([]);
});

test("a changed parent during inspection cannot create a home in either location", async () => {
  const f = await fixture({ cache: services.cache });
  const other = await fixture();
  const alias = join(f.root, "alias");
  await symlink(f.root, alias);
  f.controls.beforeInspect = async () => {
    await unlink(alias);
    await symlink(other.root, alias);
  };
  await expect(f.pull(alias)).rejects.toThrow(message);
  expect(f.calls).toEqual(["runtime setup"]);
  for (const path of [f.home, other.home]) {
    await expect(lstat(path)).rejects.toMatchObject({ code: "ENOENT" });
  }
});

test("a retained mapping with a missing home cannot be treated as first use", async () => {
  const f = await fixture();
  await f.save(true);
  await rename(f.home, `${f.home}-missing`);
  await expect(f.pull()).rejects.toThrow();
  expect(f.calls).toEqual([]);
});

test("a digest pull requires the exact pin and refuses tag evidence", async () => {
  for (const mode of ["tag", "digest"]) {
    const f = await fixture({ digest: services.digest });
    f.controls.onLookup = async () =>
      mode === "tag"
        ? proof(tag)
        : proof(pinned.replace(pin, `sha256:${"a".repeat(64)}`));
    await expect(f.pull()).rejects.toThrow(message);
    expect(f.cached).toEqual([pinned]);
  }
});

test("a retained Direct mapping keeps its selectors and skips the fresh enrollment check", async () => {
  const f = await fixture();
  const prior = await f.save(true);
  expect(await f.pull()).toHaveLength(4);
  expect(f.checks).toEqual([]);
  expect(await loadNativeProjectRun(f.scope)).toEqual(prior);
  f.controls.available = false;
  await expect(f.pull()).rejects.toThrow(message);
  expect(f.cached).toHaveLength(4);
});

test("the pool keeps its own mapping and is offered only an unsupported fresh selection", async () => {
  const pool = await fixture();
  await pool.save(false);
  expect(await pool.pull()).toBeUndefined();
  expect(pool.calls).toEqual([]);
  for (const mode of ["builder", "eligible"] as const) {
    const f = await fixture();
    f.controls[mode] = false;
    expect(await f.pull()).toBeUndefined();
    expect(f.cached).toEqual([]);
    expect(f.scans).toEqual([]);
    expect(await loadNativeProjectRun(f.scope)).toBeNull();
  }
});

test.each([
  "wrong",
  "stale",
  "guest",
  "extra",
  "lost",
  "platform",
  "digest",
  "archive",
  "tag",
  "time",
])("Direct pull refuses the %s reply without replay", async (mode) => {
  const f = await fixture({ cache: services.cache });
  f.controls.onLookup = async (ref) => {
    const img = proof(ref);
    switch (mode) {
      case "wrong":
        return { ...img, pinned_reference: pinned };
      case "stale":
        return {
          ...img,
          tag_resolution: { ...img.tag_resolution, source: "recorded" },
        };
      case "guest":
        return { ...img, phase: "content-id-verified" };
      case "extra":
        return { ...img, unexpected: "synthetic-private" };
      case "lost":
        throw new Error("synthetic-private");
      case "platform":
        return { ...img, platform: "linux/amd64" };
      case "digest":
        return { ...img, image_id: "sha256:invalid" };
      case "archive":
        return { ...img, archive_sha256: pin };
      case "tag":
        return {
          ...img,
          tag_resolution: { ...img.tag_resolution, reference: bun },
        };
      case "time":
        return {
          ...img,
          tag_resolution: {
            ...img.tag_resolution,
            resolved_at_unix_seconds: -1,
          },
        };
      default:
        throw new Error("missing test scenario");
    }
  };
  const failure = await f.pull().catch((cause: unknown) => cause);
  expect(String(failure)).toContain(message);
  expect(String(failure)).not.toContain("synthetic-private");
  expect(f.cached).toEqual([redis]);
});

const rateReply = JSON.stringify({
  code: "registry_image",
  cause_code: "registry_http_429",
  message: "synthetic-private",
  message_fixed: true,
});

// Exercise the real subprocess boundary. The fake returns only fixture bytes.
async function cacheFailure(
  f: Awaited<ReturnType<typeof fixture>>,
  opts: {
    readonly stderr?: string | Uint8Array;
    readonly partial?: boolean;
    readonly exit?: number;
    readonly interrupt?: boolean;
  } = {}
) {
  await writeOwnedFixture(
    `${f.runtime.binary}.reply`,
    opts.stderr ?? rateReply
  );
  await writeOwnedFixture(
    f.runtime.binary,
    `#!/bin/sh
${opts.partial ? 'printf "partial"' : ""}
/bin/cat "$0.reply" >&2
${opts.interrupt ? 'kill -TERM "$$"' : `exit ${opts.exit ?? 2}`}
`
  );
  await chmod(f.runtime.binary, 0o700);
  return (reference: string) =>
    invokeNativeRuntime({
      runtime: f.runtime,
      cwd: f.scope.projectRoot,
      args: ["runtime", "cache-image", "--reference", reference, "--json"],
      timeoutMs: 5000,
    });
}

test.each([
  "fresh",
  "retained",
])("Direct pull gives only fixed 429 guidance after a verified lookup (%s)", async (selection) => {
  const f = await fixture();
  const prior = selection === "retained" ? await f.save(true) : null;
  const fail = await cacheFailure(f);
  f.controls.onLookup = async (ref) => (ref === redis ? proof(ref) : fail(ref));
  const error = await f.pull().catch((cause: unknown) => cause);
  expect(error).toBeInstanceOf(ClosedCliError);
  expect(error).toMatchObject({
    message:
      "The registry rate-limited this pull (HTTP 429). Wait before retrying.",
  });
  expect(JSON.stringify(error)).not.toContain("synthetic-private");
  expect(f.cached).toEqual([redis, pinned]);
  expect(await loadNativeProjectRun(f.scope)).toEqual(prior);
});

test.each([
  ["wrong exit", { exit: 1 }],
  ["success", { exit: 0 }],
  ["partial stdout", { partial: true }],
  ["interrupted", { interrupt: true }],
  [
    "text only",
    { stderr: '{"code":"registry_image","message":"registry_http_429"}' },
  ],
  [
    "wrong code",
    { stderr: rateReply.replace("registry_image", "registry_request") },
  ],
  [
    "wrong cause",
    { stderr: rateReply.replace("registry_http_429", "registry_http_503") },
  ],
  ["duplicate code", { stderr: `{"code":"other",${rateReply.slice(1)}` }],
  [
    "duplicate cause",
    { stderr: `{"cause_\\u0063ode":"other",${rateReply.slice(1)}` },
  ],
  ["trailing data", { stderr: `${rateReply}\n{}` }],
  ["over limit", { stderr: rateReply.padEnd(16 * 1024 + 1) }],
  [
    "invalid UTF-8",
    {
      stderr: Buffer.from(
        rateReply.replace("synthetic-private", "\xff"),
        "latin1"
      ),
    },
  ],
] as const)("Direct pull refuses a %s 429 reply without replay", async (_, opts) => {
  const f = await fixture({ cache: services.cache });
  f.controls.onLookup = await cacheFailure(f, opts);
  await expect(f.pull()).rejects.toThrow(message);
  expect(f.cached).toEqual([redis]);
});

test.each([
  "mapping",
  "source",
  "profile",
  "home",
  "bases",
])("changes to %s stop the refresh before the next lookup", async (mode) => {
  for (const limited of [false, true]) {
    const f = await fixture();
    const reply = limited ? await cacheFailure(f) : proof;
    f.controls.onLookup = async (ref) => {
      switch (mode) {
        case "mapping":
          await f.save(true);
          break;
        case "source":
          await appendFile(f.composeFile, "\n");
          break;
        case "profile":
          f.selection.profiles = [];
          break;
        case "home":
          await chmod(f.home, 0o755);
          break;
        case "bases":
          f.controls.bases.set("api", [tag]);
          break;
        default:
          throw new Error("missing test scenario");
      }
      return reply(ref);
    };
    await expect(f.pull()).rejects.toThrow(message);
    expect(f.cached).toEqual([redis]);
  }
});

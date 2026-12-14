import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  link,
  mkdir,
  mkdtemp,
  readFile,
  rm,
  symlink,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { prepareNativeProjectInput } from "../src/backends/native-project-input.ts";
import {
  computeNativeStaticStartReviewKey,
  requireNativeStaticStartReview,
} from "../src/backends/native-project-start-preflight.ts";
import {
  type invokeNativeRuntime,
  nativeRuntimeFailure,
} from "../src/backends/native-runtime-client.ts";
import { readNativeStartRefusals } from "../src/backends/native-start-refusals.ts";

const roots: string[] = [];
const namespace = "a".repeat(64);
const planId = "b".repeat(64);
const reason =
  "Native publishes only TCP ports; keep UDP publication on the Compose backend.";
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true }))
  );
});

async function fixture() {
  const root = await mkdtemp(join(tmpdir(), "native-static-review-"));
  roots.push(root);
  const composeFile = join(root, "compose.json");
  await Bun.write(
    composeFile,
    JSON.stringify({ services: { web: { image: "example" } } })
  );
  const input = await prepareNativeProjectInput({
    projectRoot: root,
    projectDir: join(root, ".hack"),
    composeFile,
  });
  const calls: (readonly string[])[] = [];
  let normalized = "";
  let document = "";
  let refusals: unknown = [];
  let compatible = true;
  const invoke: typeof invokeNativeRuntime = async ({ args }) => {
    calls.push(args);
    expect(args.slice(0, 2)).toEqual(["project", "plan"]);
    if (args.includes("--normalized-file")) {
      normalized = args[args.indexOf("--normalized-file") + 1] ?? "";
      document = await readFile(normalized, "utf8");
    }
    return {
      plan_id: planId,
      start_refusals: refusals,
      plan: {
        namespace,
        compose_sha256: input.originalSha256,
        enrollment_compatible: compatible,
        services: { web: { active: true } },
      },
    };
  };
  return {
    opts: {
      runtime: { home: root, binary: "/not-invoked" },
      projectRoot: root,
      composeFile,
      input,
      profiles: ["selected"],
      buildServices: new Set<string>(),
      invoke,
    },
    calls,
    normalized: () => normalized,
    document: () => JSON.parse(document),
    refuse: (value: unknown) => {
      refusals = value;
    },
    incompatible: () => {
      compatible = false;
    },
  };
}

test("static admission uses only bound read-only plans and removes its temporary input", async () => {
  const f = await fixture();
  await requireNativeStaticStartReview(f.opts);
  expect(f.calls).toHaveLength(2);
  for (const args of f.calls) {
    expect(args).toContain("--profile");
    expect(args).toContain("selected");
  }
  expect(f.calls[1]).toContain(f.opts.input.originalSha256);
  expect(f.calls[1]).toContain(namespace);
  expect(await Bun.file(f.normalized()).exists()).toBe(false);
});

test("a fresh branch uses its own namespace selection for both static reviews", async () => {
  const f = await fixture();
  await requireNativeStaticStartReview({ ...f.opts, branch: "feature-check" });
  expect(f.calls).toHaveLength(2);
  for (const args of f.calls) {
    expect(args[args.indexOf("--branch") + 1]).toBe("feature-check");
  }
});

test("a deferred restore does not select retained branch authority during static review", async () => {
  const f = await fixture();
  await requireNativeStaticStartReview({
    ...f.opts,
    branch: "feature-check",
    deferredRestore: true,
  });
  expect(f.calls).toHaveLength(2);
  for (const args of f.calls) {
    expect(args).not.toContain("--branch");
  }
});

test("a static refusal preserves only its code, fixed message and admitted service", async () => {
  const f = await fixture();
  f.refuse([
    {
      code: "graph_port_publication",
      message_fixed: true,
      message: reason,
      service: "web",
      output: "synthetic-private",
    },
  ]);
  const error: unknown = await requireNativeStaticStartReview(f.opts).catch(
    (failure: unknown) => failure
  );
  expect(nativeRuntimeFailure(error)).toEqual({
    code: "graph_port_publication",
    message: reason,
    service: "web",
    startupPhase: "static-preflight",
  });
  expect(String(error)).toContain("no VM was started");
  expect(String(error)).not.toContain("synthetic-private");
  expect(await Bun.file(f.normalized()).exists()).toBe(false);
});

test.each([
  undefined,
  {},
  [null],
  [{ code: "not valid", message: "synthetic-private" }],
])("missing or malformed static admission refuses before a provider call (%j)", async (value) => {
  const f = await fixture();
  f.refuse(value);
  await expect(requireNativeStaticStartReview(f.opts)).rejects.toThrow(
    "static start review is unavailable"
  );
  expect(await Bun.file(f.normalized()).exists()).toBe(false);
});

test("an incompatible static plan refuses even without a start-driver finding", async () => {
  const f = await fixture();
  f.incompatible();
  await expect(requireNativeStaticStartReview(f.opts)).rejects.toThrow(
    "does not admit this configuration"
  );
});

test("an admitted build is projected only for review and keeps the caller's input unchanged", async () => {
  const f = await fixture();
  const input = {
    ...f.opts.input,
    normalizedComposeJson: JSON.stringify({
      services: { web: { build: ".", ports: ["18080:8080/udp"] } },
    }),
  };
  await requireNativeStaticStartReview({
    ...f.opts,
    input,
    buildServices: new Set(["web"]),
  });
  expect(f.document()).toEqual({
    services: {
      web: { image: `sha256:${"0".repeat(64)}`, ports: ["18080:8080/udp"] },
    },
  });
  expect(JSON.parse(input.normalizedComposeJson).services.web).toEqual({
    build: ".",
    ports: ["18080:8080/udp"],
  });
});

test("shared refusal decoding drops authored text and unknown services, and rejects a corrupt list whole", () => {
  expect(
    readNativeStartRefusals(
      [
        {
          code: "graph_budget",
          message: "synthetic-private",
          service: "foreign",
        },
      ],
      ["web"]
    )
  ).toEqual([{ code: "graph_budget" }]);
  expect(
    readNativeStartRefusals([{ code: "graph_budget" }, null], ["web"])
  ).toBeNull();
  expect(
    readNativeStartRefusals(new Array(4097).fill({ code: "graph_budget" }), [
      "web",
    ])
  ).toBeNull();
});

test("a verified restart static review witness skips duplicate project plan calls only on an exact input match", async () => {
  const f = await fixture();
  const selection = await requireNativeStaticStartReview({
    ...f.opts,
    deferredRestore: true,
  });
  expect(f.calls).toHaveLength(2);
  f.calls.length = 0;

  const key = await computeNativeStaticStartReviewKey({
    ...f.opts,
    deferredRestore: true,
  });
  if (key === undefined) {
    throw new Error("expected static review key");
  }
  const witness = { key, selection };

  // 1. Exact match (including non-branch deferredRestore=true as hack restart passes)
  //    reuses the witness with zero native invocations and preserves selection.
  const reused = await requireNativeStaticStartReview({
    ...f.opts,
    deferredRestore: true,
    verified: witness,
  });
  expect(f.calls).toHaveLength(0);
  expect(reused).toEqual(selection);

  // 1b. An aborted signal is honored immediately on the witness reuse path.
  const aborted = new AbortController();
  aborted.abort();
  await expect(
    requireNativeStaticStartReview({
      ...f.opts,
      deferredRestore: true,
      signal: aborted.signal,
      verified: witness,
    })
  ).rejects.toThrow("canceled before admission");
  expect(f.calls).toHaveLength(0);

  // 2. Any invalidation vector forces a full native static review:
  //    (a) original compose digest changed (invokes native plan, which rejects drift)
  await expect(
    requireNativeStaticStartReview({
      ...f.opts,
      deferredRestore: true,
      input: { ...f.opts.input, originalSha256: "f".repeat(64) },
      verified: witness,
    })
  ).rejects.toThrow("Native project input changed");
  expect(f.calls).toHaveLength(1);
  f.calls.length = 0;

  //    (a2) normalized compose changed (runs full 2-call static review)
  await requireNativeStaticStartReview({
    ...f.opts,
    deferredRestore: true,
    input: {
      ...f.opts.input,
      normalizedComposeJson: JSON.stringify({
        services: { web: { image: "example:v2" } },
      }),
    },
    verified: witness,
  });
  expect(f.calls).toHaveLength(2);
  f.calls.length = 0;

  //    (b) managed environment delivery changed
  await requireNativeStaticStartReview({
    ...f.opts,
    deferredRestore: true,
    input: {
      ...f.opts.input,
      managedEnvironment: { web: { API_KEY: "changed" } },
    },
    verified: witness,
  });
  expect(f.calls).toHaveLength(2);
  f.calls.length = 0;

  //    (c) runtime home changed
  await requireNativeStaticStartReview({
    ...f.opts,
    deferredRestore: true,
    runtime: { ...f.opts.runtime, home: `${f.opts.runtime.home}-other` },
    verified: witness,
  });
  expect(f.calls).toHaveLength(2);
  f.calls.length = 0;

  //    (d) branch + deferredRestore never reuses a witness
  await requireNativeStaticStartReview({
    ...f.opts,
    branch: "feature-check",
    deferredRestore: true,
    verified: witness,
  });
  expect(f.calls).toHaveLength(2);
  f.calls.length = 0;

  //    (e) .hack/hack.config.json created/modified during down invalidates the witness
  await Bun.write(
    join(f.opts.projectRoot, ".hack", "hack.config.json"),
    JSON.stringify({ name: "changed", native: { sourceLimitMiB: 16 } })
  );
  await requireNativeStaticStartReview({
    ...f.opts,
    deferredRestore: true,
    verified: witness,
  });
  expect(f.calls).toHaveLength(2);
  f.calls.length = 0;

  //    (f) .npmrc and .gitignore changes invalidate the witness
  const postConfigKey = await computeNativeStaticStartReviewKey({
    ...f.opts,
    deferredRestore: true,
  });
  if (postConfigKey === undefined) {
    throw new Error("expected post-config key");
  }
  await Bun.write(
    join(f.opts.projectRoot, ".npmrc"),
    "registry=https://example.test/\n"
  );
  await requireNativeStaticStartReview({
    ...f.opts,
    deferredRestore: true,
    verified: { key: postConfigKey, selection },
  });
  expect(f.calls).toHaveLength(2);
  f.calls.length = 0;

  //    (g) build services and dependency selections drop reuse fail-closed
  await requireNativeStaticStartReview({
    ...f.opts,
    deferredRestore: true,
    buildServices: new Set(["web"]),
    verified: { key: postConfigKey, selection },
  });
  expect(f.calls).toHaveLength(2);
  f.calls.length = 0;

  await requireNativeStaticStartReview({
    ...f.opts,
    deferredRestore: true,
    hasDependencySelection: true,
    verified: { key: postConfigKey, selection },
  });
  expect(f.calls).toHaveLength(2);
});

test("static review witness binds runtimeMetadata, httpsPort, .dev config, and fails closed on non-regular or unreadable inputs", async () => {
  const f = await fixture();
  const runtimeMetadata = {
    projectName: "demo",
    devHost: "demo.hack.local",
    aliasHost: null,
  };
  const key = await computeNativeStaticStartReviewKey({
    ...f.opts,
    runtimeMetadata,
    httpsPort: 443,
  });
  if (key === undefined) {
    throw new Error("expected key with runtimeMetadata");
  }
  const witness = { key };

  // Exact runtimeMetadata + httpsPort reuses witness.
  await requireNativeStaticStartReview({
    ...f.opts,
    runtimeMetadata,
    httpsPort: 443,
    verified: witness,
  });
  expect(f.calls).toHaveLength(0);

  // Changed devHost or httpsPort or omitted runtimeMetadata invalidates witness.
  for (const variant of [
    {
      runtimeMetadata: { ...runtimeMetadata, devHost: "other.hack.local" },
      httpsPort: 443,
    },
    { runtimeMetadata, httpsPort: 8443 },
    { runtimeMetadata: undefined, httpsPort: null },
  ]) {
    await requireNativeStaticStartReview({
      ...f.opts,
      ...variant,
      verified: witness,
    });
    expect(f.calls).toHaveLength(2);
    f.calls.length = 0;
  }

  // .dev config directory binds .dev/hack.config.json and invalidates on edit.
  const devDir = join(f.opts.projectRoot, ".dev");
  await mkdir(devDir, { recursive: true });
  await Bun.write(
    join(devDir, "hack.config.json"),
    JSON.stringify({ name: "legacy" })
  );
  const devKey = await computeNativeStaticStartReviewKey({
    ...f.opts,
    projectDir: devDir,
  });
  if (devKey === undefined) {
    throw new Error("expected key for .dev projectDir");
  }
  await requireNativeStaticStartReview({
    ...f.opts,
    projectDir: devDir,
    verified: { key: devKey },
  });
  expect(f.calls).toHaveLength(0);
  await Bun.write(
    join(devDir, "hack.config.json"),
    JSON.stringify({ name: "legacy-edited" })
  );
  await requireNativeStaticStartReview({
    ...f.opts,
    projectDir: devDir,
    verified: { key: devKey },
  });
  expect(f.calls).toHaveLength(2);
  f.calls.length = 0;

  // Non-standard projectDir fails closed.
  expect(
    await computeNativeStaticStartReviewKey({
      ...f.opts,
      projectDir: join(f.opts.projectRoot, ".custom"),
    })
  ).toBeUndefined();

  // Symlinked config file, directory where a file is expected, and unreadable config fail closed.
  const hackDir = join(f.opts.projectRoot, ".hack");
  await mkdir(hackDir, { recursive: true });
  const target = join(f.opts.projectRoot, "outside.json");
  await Bun.write(target, JSON.stringify({ name: "outside" }));
  await symlink(target, join(hackDir, "hack.config.json"));
  expect(await computeNativeStaticStartReviewKey(f.opts)).toBeUndefined();
  await rm(join(hackDir, "hack.config.json"));

  await mkdir(join(hackDir, "hack.project.json"));
  expect(await computeNativeStaticStartReviewKey(f.opts)).toBeUndefined();
  await rm(join(hackDir, "hack.project.json"), { recursive: true });

  if (process.getuid?.() !== 0) {
    const unreadable = join(hackDir, "hack.config.json");
    await Bun.write(unreadable, JSON.stringify({ name: "secret" }));
    await chmod(unreadable, 0o000);
    try {
      expect(await computeNativeStaticStartReviewKey(f.opts)).toBeUndefined();
    } finally {
      await chmod(unreadable, 0o600);
    }
  }
});

test("requireNativeStaticStartReview invalidates witness when source-admission entries change but ignores .hack/.internal", async () => {
  const f = await fixture();
  const hackDir = join(f.opts.projectRoot, ".hack");
  await mkdir(hackDir, { recursive: true });
  const existingFile = join(f.opts.projectRoot, "app.txt");
  await Bun.write(existingFile, "hello\n");

  const initialKey = await computeNativeStaticStartReviewKey(f.opts);
  if (initialKey === undefined) {
    throw new Error("expected initial static review key");
  }
  const witness = { key: initialKey };

  // Writing Hack's own generated state under .hack/.internal/ does not invalidate reuse.
  const internalDir = join(hackDir, ".internal");
  await mkdir(internalDir, { recursive: true });
  await Bun.write(join(internalDir, "state.json"), '{"ok":true}\n');
  await requireNativeStaticStartReview({ ...f.opts, verified: witness });
  expect(f.calls).toHaveLength(0);

  // Creating an unignored absolute symlink invalidates the witness without changing Compose or config.
  const escapeLink = join(f.opts.projectRoot, "escape-link");
  await symlink("/etc/hosts", escapeLink);
  const afterSymlinkKey = await computeNativeStaticStartReviewKey(f.opts);
  expect(afterSymlinkKey).toBeDefined();
  expect(afterSymlinkKey).not.toBe(initialKey);
  await requireNativeStaticStartReview({ ...f.opts, verified: witness });
  expect(f.calls).toHaveLength(2);
  f.calls.length = 0;
  await rm(escapeLink);

  // Creating a hard-linked file invalidates the witness (both nlink and entry list change).
  const keyBeforeHardlink = await computeNativeStaticStartReviewKey(f.opts);
  if (keyBeforeHardlink === undefined) {
    throw new Error("expected key before hardlink");
  }
  const hardlinkPath = join(f.opts.projectRoot, "hardlink.txt");
  await link(existingFile, hardlinkPath);
  const keyAfterHardlink = await computeNativeStaticStartReviewKey(f.opts);
  expect(keyAfterHardlink).toBeDefined();
  expect(keyAfterHardlink).not.toBe(keyBeforeHardlink);
  await requireNativeStaticStartReview({
    ...f.opts,
    verified: { key: keyBeforeHardlink },
  });
  expect(f.calls).toHaveLength(2);
});

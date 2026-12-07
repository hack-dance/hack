import { afterEach, expect, test } from "bun:test";
import { chmod, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  admitNativeAuthoredImages,
  nativeAuthoredImageFormRefusals,
  nativeAuthoredPullingImageLine,
  nativeAuthoredResolvedImageLine,
  nativeAuthoredResolvingImagesLine,
  resolveNativeAuthoredImages,
} from "../src/backends/native-authored-images.ts";
import {
  type invokeNativeRuntime,
  NativeRuntimeRequestError,
} from "../src/backends/native-runtime-client.ts";
import {
  NATIVE_AUTHORED_IMAGE_REFERENCE_CODE,
  NativeAuthoredImageError,
  type NativeAuthoredImagePins,
  nativeAuthoredImageReferences,
} from "../src/lib/native-authored-image-references.ts";

/**
 * HACK-3008: the runtime requests that resolve a native-format project's image
 * references, against a scripted runtime. No runtime binary, VM or registry is
 * reached: every request goes to the `invoke` stand-in, so these tests make no
 * registry request. The last case sends the request through the real client to
 * a script that prints what the runtime prints.
 */
const runtime = { binary: "/fixture/native", home: "/fixture/home" };
const projectRoot = "/fixture/project";
const DIGEST = `busybox@sha256:${"e".repeat(64)}`;
const id = (digit: string) => `sha256:${digit.repeat(64)}`;

type Request = Parameters<typeof invokeNativeRuntime>[0];
type Reply = (request: Request) => unknown;

function refusal(code: string, cause?: string) {
  return new NativeRuntimeRequestError({
    message: "Native runtime request refused; values omitted.",
    nativeCode: code,
    ...(cause === undefined ? {} : { nativeCauseCode: cause }),
  });
}

function stand(replies: Readonly<Record<string, Reply>>) {
  const requests: Request[] = [];
  const invoke = (async (request: Request) => {
    requests.push(request);
    const reply = replies[request.args.slice(0, 2).join(" ")];
    if (!reply) {
      throw new Error(`unexpected request ${request.args.join(" ")}`);
    }
    return await reply(request);
  }) as typeof invokeNativeRuntime;
  return { requests, invoke };
}

const referenceOf = (request: Request) =>
  request.args[request.args.indexOf("--reference") + 1] ?? "";
/** Docker shorthand as the runtime spells it out. */
const canonicalOf = (reference: string) => {
  const slash = reference.indexOf("/");
  const host = slash === -1 ? "" : reference.slice(0, slash);
  if (host.includes(".") || host.includes(":")) {
    return reference;
  }
  return `docker.io/${slash === -1 ? "library/" : ""}${reference}`;
};
const admit: Reply = (request) => {
  const reference = referenceOf(request);
  const canonical = canonicalOf(reference);
  return {
    reference: canonical,
    kind: canonical.startsWith("docker.io/") ? "docker_hub" : "registry",
  };
};

function references(images: Readonly<Record<string, string>>) {
  return nativeAuthoredImageReferences({
    services: Object.fromEntries(
      Object.entries(images).map(([name, image]) => [name, { image }])
    ),
  }).references;
}

test("admission asks the runtime about each reference once, without a VM request", async () => {
  const { requests, invoke } = stand({ "runtime admit-image": admit });
  const canonical = await admitNativeAuthoredImages({
    runtime,
    projectRoot,
    references: references({
      web: "busybox:1.37.0",
      api: "busybox:1.37.0",
      db: DIGEST,
      edge: "ghcr.io/example/app:1",
    }),
    env: {},
    invoke,
  });
  expect(requests.map((request) => request.args)).toEqual([
    ["runtime", "admit-image", "--reference", "busybox:1.37.0", "--json"],
    ["runtime", "admit-image", "--reference", DIGEST, "--json"],
    [
      "runtime",
      "admit-image",
      "--reference",
      "ghcr.io/example/app:1",
      "--json",
    ],
  ]);
  expect(requests.every((request) => request.cwd === projectRoot)).toBe(true);
  expect([...canonical]).toEqual([
    ["busybox:1.37.0", "docker.io/library/busybox:1.37.0"],
    [DIGEST, `docker.io/library/${DIGEST}`],
    ["ghcr.io/example/app:1", "ghcr.io/example/app:1"],
  ]);
});

test("admission passes the image policy of the environment it is given", async () => {
  const { requests, invoke } = stand({ "runtime admit-image": admit });
  await admitNativeAuthoredImages({
    runtime,
    projectRoot,
    references: references({ web: "localhost:5000/app:1" }),
    env: { HACK_NATIVE_LOCAL_REGISTRIES: "localhost:5000" },
    invoke,
  });
  expect(requests[0]?.args.slice(0, 5)).toEqual([
    "runtime",
    "admit-image",
    "--reference",
    "localhost:5000/app:1",
    "--json",
  ]);
  expect(requests[0]?.args.length).toBeGreaterThan(5);
});

test("every reference the runtime refuses by form is named with its services", async () => {
  const { requests, invoke } = stand({
    "runtime admit-image": (request) => {
      if (referenceOf(request).startsWith("Bad")) {
        throw refusal("registry_image");
      }
      return admit(request);
    },
  });
  const failure = await admitNativeAuthoredImages({
    runtime,
    projectRoot,
    references: references({
      web: "Bad/Name:1",
      api: "Bad/Name:1",
      db: "busybox:1.37.0",
      job: "BadTwo:1",
    }),
    env: {},
    invoke,
  }).catch((error: unknown) => error);
  expect(failure).toBeInstanceOf(NativeAuthoredImageError);
  const error = failure as NativeAuthoredImageError;
  expect(error.unsupported).toBe(true);
  expect(
    error.refusals.map(({ workloads, reference, code }) => ({
      workloads,
      reference,
      code,
    }))
  ).toEqual([
    {
      workloads: ["api", "web"],
      reference: "Bad/Name:1",
      code: NATIVE_AUTHORED_IMAGE_REFERENCE_CODE,
    },
    {
      workloads: ["job"],
      reference: "BadTwo:1",
      code: NATIVE_AUTHORED_IMAGE_REFERENCE_CODE,
    },
  ]);
  expect(error.message).toContain(
    "Services api, web: image Bad/Name:1 is not an image reference the native engine can pull; use name:tag, registry-host/name:tag, name@sha256:<digest> or a sha256:<image ID> (a local registry needs HACK_NATIVE_LOCAL_REGISTRIES) (native_image_reference)."
  );
  // Every reference was asked about, so one run names them all.
  expect(requests).toHaveLength(3);
});

test("an invalid image setting of this machine is a named refusal, before any request", async () => {
  const { requests, invoke } = stand({ "runtime admit-image": admit });
  const failure = await admitNativeAuthoredImages({
    runtime,
    projectRoot,
    references: references({ web: "busybox:1.37.0", api: "alpine:3.21" }),
    env: { HACK_NATIVE_IMAGE_BUDGET_MIB: "private-value" },
    invoke,
  }).catch((error: unknown) => error);
  expect(failure).toBeInstanceOf(NativeAuthoredImageError);
  const error = failure as NativeAuthoredImageError;
  // The configuration is fine; the machine setting is not.
  expect(error.unsupported).toBe(false);
  expect(error.message).toBe(
    "Services api, web: the image of each cannot be resolved because an image setting of this machine is invalid: HACK_NATIVE_IMAGE_BUDGET_MIB must be a whole number of MiB from 16 to 8192 (native_image_policy)."
  );
  expect(error.message).not.toContain("private-value");
  expect(requests).toEqual([]);
  // Validation reports forms only: a machine setting is not a finding there.
  expect(
    await nativeAuthoredImageFormRefusals({
      plan: formPlan("busybox:1.37.0"),
      projectRoot,
      runtime: () => runtime,
      env: { HACK_NATIVE_IMAGE_BUDGET_MIB: "private-value" },
      invoke,
    })
  ).toEqual([]);
});

test("an admission failure that is not a form refusal is not reported as one", async () => {
  const broken = refusal("runtime_unavailable");
  const { invoke } = stand({
    "runtime admit-image": () => {
      throw broken;
    },
  });
  await expect(
    admitNativeAuthoredImages({
      runtime,
      projectRoot,
      references: references({ web: "busybox:1.37.0" }),
      env: {},
      invoke,
    })
  ).rejects.toBe(broken);
  for (const reply of [
    null,
    {},
    { reference: "", kind: "docker_hub" },
    { reference: "docker.io/library/busybox:1", kind: "image_id" },
  ]) {
    await expect(
      admitNativeAuthoredImages({
        runtime,
        projectRoot,
        references: references({ web: "busybox:1.37.0" }),
        env: {},
        invoke: stand({ "runtime admit-image": () => reply }).invoke,
      })
    ).rejects.toThrow("invalid image response");
  }
});

/** What a resolution ended with: the pins, or the error it threw. */
interface Outcome {
  readonly pins?: NativeAuthoredImagePins;
  readonly error?: unknown;
}

async function resolve(opts: {
  readonly images: Readonly<Record<string, string>>;
  readonly ensure: Reply;
  readonly signal?: AbortSignal;
  readonly tagMode?: "refresh" | "offline";
}) {
  const found = references(opts.images);
  const admitted = stand({ "runtime admit-image": admit });
  const canonical = await admitNativeAuthoredImages({
    runtime,
    projectRoot,
    references: found,
    env: {},
    invoke: admitted.invoke,
  });
  const { requests, invoke } = stand({ "runtime ensure-image": opts.ensure });
  const lines: string[] = [];
  const waits: (string | null)[] = [];
  const pulls: string[] = [];
  const result = await resolveNativeAuthoredImages({
    runtime,
    projectRoot,
    references: found,
    canonical,
    signal: opts.signal ?? new AbortController().signal,
    env: {},
    tagMode: opts.tagMode,
    invoke,
    onWait: (reference) => waits.push(reference),
    onPulling: (reference) => pulls.push(reference),
    onResolved: (image) => lines.push(nativeAuthoredResolvedImageLine(image)),
  }).then(
    (pins): Outcome => ({ pins }),
    (error: unknown): Outcome => ({ error })
  );
  return { ...result, requests, lines, waits, pulls };
}

test.each([
  ["a tag", "busybox:1.37.0"],
  ["a registry host", "ghcr.io/example/app:1.2.3"],
  ["a repository digest", DIGEST],
])("%s resolves to the content ID the runtime answers, with one request", async (_name, image) => {
  const run = await resolve({
    images: { web: image },
    ensure: () => ({
      image_id: id("1"),
      pinned_reference: `example@sha256:${"9".repeat(64)}`,
    }),
  });
  expect(run).toMatchObject({ pins: { [image]: id("1") } });
  expect(run.requests.map((request) => request.args)).toEqual([
    [
      "runtime",
      "ensure-image",
      "--reference",
      image,
      "--json",
      "--report-download",
    ],
  ]);
  // The runtime reported no download, so no pull is said.
  expect(run.pulls).toEqual([]);
  // A pull has the runtime's own long bound, not a start's deadline.
  expect(run.requests[0]?.timeoutMs).toBe(600_000);
  expect(run.lines).toEqual([`Image ${image}: ready, resolved to ${id("1")}`]);
});

test("each canonical reference is resolved once; every spelling gets its content ID", async () => {
  const run = await resolve({
    images: {
      web: "busybox:1.37.0",
      api: "docker.io/library/busybox:1.37.0",
      db: DIGEST,
    },
    ensure: (request) => ({
      image_id: referenceOf(request).includes("@") ? id("2") : id("1"),
    }),
  });
  expect(run).toMatchObject({
    pins: {
      "busybox:1.37.0": id("1"),
      "docker.io/library/busybox:1.37.0": id("1"),
      [DIGEST]: id("2"),
    },
  });
  expect(run.requests.map(referenceOf)).toEqual(["busybox:1.37.0", DIGEST]);
  expect(run.lines).toHaveLength(3);
});

test("a wait on another start's download is reported with the reference", async () => {
  const run = await resolve({
    images: { web: "busybox:1.37.0" },
    ensure: (request) => {
      request.onImageWait?.(true, undefined);
      request.onImageWait?.(true, "image-cache");
      request.onImageWait?.(false, undefined);
      return { image_id: id("1") };
    },
  });
  expect(run.waits).toEqual([
    "docker.io/library/busybox:1.37.0",
    "image-cache",
    null,
  ]);
});

test.each([
  "refresh",
  "offline",
] as const)("--image-tag-mode %s reaches the pull request and no other", async (tagMode) => {
  const run = await resolve({
    images: { web: "busybox:1.37.0" },
    tagMode,
    ensure: () => ({ image_id: id("1") }),
  });
  expect(run.requests.map((request) => request.args)).toEqual([
    [
      "runtime",
      "ensure-image",
      "--reference",
      "busybox:1.37.0",
      "--json",
      "--report-download",
      "--image-tag-mode",
      tagMode,
    ],
  ]);
  expect(run.pins).toEqual({ "busybox:1.37.0": id("1") });
});

test.each([
  ["a tag", "busybox:1.37.0", "image_tag_offline_missing"],
  ["a repository digest", DIGEST, "image_archive_offline_missing"],
])("--offline with %s that is not loaded says so and names the flag", async (_name, image, code) => {
  const run = await resolve({
    images: { web: image },
    tagMode: "offline",
    ensure: () => {
      throw refusal(code);
    },
  });
  expect((run.error as NativeAuthoredImageError).refusals).toEqual([
    {
      workloads: ["web"],
      reference: image,
      code,
      reason:
        "is not loaded in the native VM, and --offline downloads nothing; run the command without --offline",
    },
  ]);
});

test.each([
  [
    "an image the registry does not have",
    refusal("registry_image_not_found"),
    "registry_image_not_found",
    "was not found in its registry; check the name and the tag",
  ],
  [
    "a tag the registry does not have, in an ordinary start",
    refusal("image_tag_offline_missing", "registry_http_404"),
    "registry_image_not_found",
    "was not found in its registry; check the name and the tag",
  ],
  [
    "a registry that refuses access to a tag",
    refusal("image_tag_offline_missing", "registry_http_401"),
    "image_tag_offline_missing",
    "is not in the native VM and could not be pulled: registry refused access (401); check the image name, and for a private image sign in to that registry with docker login (the native engine reads the Docker sign-in of this user), then run the command again",
  ],
  [
    "a registry that refuses access to a digest",
    refusal("registry_image", "registry_http_403"),
    "registry_image",
    "could not be pulled: registry refused access (403); check the image name, and for a private image sign in to that registry with docker login (the native engine reads the Docker sign-in of this user), then run the command again",
  ],
  [
    "a registry rate limit on a tag",
    refusal("image_tag_offline_missing", "registry_http_429"),
    "image_tag_offline_missing",
    "is not in the native VM and could not be pulled: registry rate limit reached; wait for the registry's limit to reset, then run the command again",
  ],
  [
    "a registry rate limit on a digest",
    refusal("registry_image", "registry_http_429"),
    "registry_image",
    "could not be pulled: registry rate limit reached; wait for the registry's limit to reset, then run the command again",
  ],
  [
    "no network and no local copy",
    refusal("image_tag_offline_missing", "registry_unreachable"),
    "image_tag_offline_missing",
    "is not in the native VM and could not be pulled: registry unreachable; check the network, then run the command again",
  ],
  [
    "no network for a digest",
    refusal("registry_image", "registry_unreachable"),
    "registry_image",
    "could not be pulled: registry unreachable; check the network, then run the command again",
  ],
  [
    "a tag lookup that failed without a named cause",
    refusal("image_tag_offline_missing"),
    "image_tag_offline_missing",
    "is not in the native VM and could not be pulled; check the network, then run the command again",
  ],
  [
    "a registry failure with no advice of its own",
    refusal("registry_image", "registry_digest_mismatch"),
    "registry_image",
    "could not be pulled: registry digest mismatch",
  ],
  [
    "a registry failure without a cause",
    refusal("registry_image"),
    "registry_image",
    "could not be pulled",
  ],
  [
    "a download another start holds",
    refusal("image_tag_download_busy"),
    "image_tag_download_busy",
    "is being downloaded by another start; run the command again when that start has finished",
  ],
  [
    "any other coded runtime failure",
    refusal("image_load_failed"),
    "image_load_failed",
    "could not be prepared in the native VM",
  ],
])("%s is a named refusal with the runtime's code", async (_name, failure, code, reason) => {
  const run = await resolve({
    images: { web: "busybox:1.37.0", api: "busybox:1.37.0" },
    ensure: () => {
      throw failure;
    },
  });
  expect(run.error).toBeInstanceOf(NativeAuthoredImageError);
  const error = run.error as NativeAuthoredImageError;
  expect(error.unsupported).toBe(false);
  expect(error.refusals).toEqual([
    {
      workloads: ["api", "web"],
      reference: "busybox:1.37.0",
      code,
      reason,
    },
  ]);
  expect(error.message).toBe(
    `Services api, web: image busybox:1.37.0 ${reason} (${code}).`
  );
  expect(run.lines).toEqual([]);
});

test("the first reference that cannot be resolved ends the resolution: no further pull", async () => {
  const run = await resolve({
    images: { a: "alpine:3.21", b: "busybox:1.37.0", c: "caddy:2" },
    ensure: (request) => {
      if (referenceOf(request) === "busybox:1.37.0") {
        throw refusal("registry_image_not_found");
      }
      return { image_id: id("1") };
    },
  });
  expect(run.error).toBeInstanceOf(NativeAuthoredImageError);
  expect(run.requests.map(referenceOf)).toEqual([
    "alpine:3.21",
    "busybox:1.37.0",
  ]);
});

test("an image without a linux/arm64 variant is refused by name", async () => {
  const run = await resolve({
    images: { web: "busybox:1.37.0" },
    ensure: () => ({ image_id: id("1"), platform: "linux/amd64" }),
  });
  expect((run.error as NativeAuthoredImageError).refusals).toEqual([
    {
      workloads: ["web"],
      reference: "busybox:1.37.0",
      code: "native_image_platform",
      reason:
        "has no linux/arm64 variant, the only platform a native-format project runs",
    },
  ]);
});

test("a reply that is not a content ID is never used as a pin", async () => {
  for (const reply of [
    null,
    {},
    { image_id: "busybox:1.37.0" },
    { image_id: `sha256:${"D".repeat(64)}` },
  ]) {
    const run = await resolve({
      images: { web: "busybox:1.37.0" },
      ensure: () => reply,
    });
    expect(run.pins).toBeUndefined();
    expect(run.error).not.toBeInstanceOf(NativeAuthoredImageError);
    expect(String(run.error)).toContain("invalid image response");
  }
});

test("a cancel starts no pull, and a canceled pull is not reported as a refusal", async () => {
  const before = new AbortController();
  before.abort();
  const early = await resolve({
    images: { web: "busybox:1.37.0" },
    ensure: () => ({ image_id: id("1") }),
    signal: before.signal,
  });
  expect(early.requests).toEqual([]);
  expect(early.error).not.toBeInstanceOf(NativeAuthoredImageError);

  const during = new AbortController();
  const interrupted = refusal("runtime_request_canceled");
  const late = await resolve({
    images: { web: "busybox:1.37.0", api: "alpine:3.21" },
    ensure: () => {
      during.abort();
      throw interrupted;
    },
    signal: during.signal,
  });
  expect(late.error).toBe(interrupted);
  expect(late.requests).toHaveLength(1);
});

const formPlan = (image: unknown) => ({ services: { web: { image } } });

test("validation refuses a form this frontend refuses without asking the runtime", async () => {
  const { requests, invoke } = stand({ "runtime admit-image": admit });
  const refusals = await nativeAuthoredImageFormRefusals({
    plan: formPlan("bus box:1"),
    projectRoot,
    runtime: () => runtime,
    env: {},
    invoke,
  });
  expect(refusals.map((entry) => entry.code)).toEqual([
    NATIVE_AUTHORED_IMAGE_REFERENCE_CODE,
  ]);
  expect(requests).toEqual([]);
});

test("validation refuses a pull_policy by name without asking the runtime", async () => {
  const { requests, invoke } = stand({ "runtime admit-image": admit });
  const refusals = await nativeAuthoredImageFormRefusals({
    plan: {
      services: { web: { image: "busybox:1.37.0", pull_policy: "missing" } },
    },
    projectRoot,
    runtime: () => runtime,
    env: {},
    invoke,
  });
  expect(refusals.map((entry) => [entry.workloads, entry.code])).toEqual([
    [["web"], "native_image_pull_policy"],
  ]);
  expect(requests).toEqual([]);
});

test("validation gives the runtime's answer for a form only it refuses", async () => {
  const refusals = await nativeAuthoredImageFormRefusals({
    plan: formPlan("Bad/Name:1"),
    projectRoot,
    runtime: () => runtime,
    env: {},
    invoke: stand({
      "runtime admit-image": () => {
        throw refusal("registry_image");
      },
    }).invoke,
  });
  expect(refusals).toMatchObject([
    {
      workloads: ["web"],
      reference: "Bad/Name:1",
      code: NATIVE_AUTHORED_IMAGE_REFERENCE_CODE,
    },
  ]);
});

test.each([
  ["a tag", "busybox:1.37.0"],
  ["a registry host", "ghcr.io/example/app:1.2.3"],
  ["a repository digest", DIGEST],
  ["a content ID", id("d")],
])("validation accepts %s", async (_name, image) => {
  const { requests, invoke } = stand({ "runtime admit-image": admit });
  expect(
    await nativeAuthoredImageFormRefusals({
      plan: formPlan(image),
      projectRoot,
      runtime: () => runtime,
      env: {},
      invoke,
    })
  ).toEqual([]);
  // Only the pure form check is asked of the runtime; nothing is pulled.
  expect(requests.every((request) => request.args[1] === "admit-image")).toBe(
    true
  );
});

test("validation without a runtime to ask reports no refusal it cannot know", async () => {
  expect(
    await nativeAuthoredImageFormRefusals({
      plan: formPlan("Bad/Name:1"),
      projectRoot,
      runtime: () => {
        throw new Error("no native runtime on this machine");
      },
      env: {},
    })
  ).toEqual([]);
  expect(
    await nativeAuthoredImageFormRefusals({
      plan: formPlan("busybox:1.37.0"),
      projectRoot,
      runtime: () => runtime,
      env: {},
      invoke: stand({
        "runtime admit-image": () => {
          throw refusal("runtime_unavailable");
        },
      }).invoke,
    })
  ).toEqual([]);
});

test("the progress lines say how many references are resolved and stay within a notice", () => {
  // True for every start: it does not claim a pull that may not happen.
  expect(nativeAuthoredResolvingImagesLine(1)).toBe(
    "Resolving 1 image reference."
  );
  expect(nativeAuthoredResolvingImagesLine(3)).toBe(
    "Resolving 3 image references."
  );
  // A detached owner's notice holds at most 512 characters.
  const long = `registry.example/${"a".repeat(480)}:1`;
  const line = nativeAuthoredResolvedImageLine({
    reference: long,
    imageId: id("1"),
    workloads: ["web"],
  });
  expect(line).toBe(
    `Image ${long.slice(0, 384)}...: ready, resolved to ${id("1")}`
  );
  expect(line.length).toBeLessThanOrEqual(512);
  // HACK-3032: the line of a download the runtime started.
  expect(nativeAuthoredPullingImageLine("busybox:1.37.0")).toBe(
    "Image busybox:1.37.0: not in the native VM; pulling it."
  );
  const pulling = nativeAuthoredPullingImageLine(long);
  expect(pulling).toBe(
    `Image ${long.slice(0, 384)}...: not in the native VM; pulling it.`
  );
  expect(pulling.length).toBeLessThanOrEqual(512);
});

const roots: string[] = [];
afterEach(async () => {
  await Promise.all(
    roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))
  );
});

const REFUSED = "example-does-not-exist/private:1";
const REFUSED_BY_DIGEST = `example-does-not-exist/private@sha256:${"a".repeat(64)}`;
const PULLED = "busybox:1.37.0";
const LOADED = "busybox:1.36.0";
const PULLED_PIN = `docker.io/library/busybox@sha256:${"7".repeat(64)}`;

/**
 * A script in the runtime's place that prints what the runtime prints for
 * `runtime ensure-image` when a registry refuses access: its serialized error
 * (`code`, `message`, `message_fixed`, `cause_code`) on stderr and exit 2.
 * Docker Hub answers 401 for a repository it does not show to this user, the
 * runtime has no credentials to answer with, and it reports the registry's 401
 * as the cause (`registry_image.rs`); a failed lookup of a tag is then a tag
 * that is not loaded, with that cause (`image_tag_store.rs`).
 */
async function printedRuntime() {
  const home = await mkdtemp(join(tmpdir(), "hack-native-images-"));
  roots.push(home);
  const binary = join(home, "native");
  await Bun.write(
    binary,
    `#!${process.execPath}
const reference = process.argv[process.argv.indexOf("--reference") + 1];
if (reference === ${JSON.stringify(REFUSED)}) {
  console.error(JSON.stringify({code:"image_tag_offline_missing",message:"Registry unavailable and this image tag has no usable recorded resolution.",message_fixed:true,cause_code:"registry_http_401"}));
  process.exit(2);
}
if (reference === ${JSON.stringify(REFUSED_BY_DIGEST)}) {
  console.error(JSON.stringify({code:"registry_image",message:"The registry requires credentials; none are configured for it in the Docker configuration.",message_fixed:true,cause_code:"registry_http_401"}));
  process.exit(2);
}
// HACK-3032: the runtime takes --report-download only right after --json, and
// then writes these lines to stderr around the download of an archive. An
// image that is loaded in the VM writes none.
const asked = process.argv[process.argv.indexOf("--json") + 1] === "--report-download";
if (!asked) {
  console.error(JSON.stringify({code:"unexpected_fixture_request"}));
  process.exit(2);
}
if (reference === ${JSON.stringify(PULLED)}) {
  console.error("hack.image-wait:working ${PULLED_PIN}");
  console.error("hack.image-wait:finished ${PULLED_PIN}");
  console.log(JSON.stringify({pinned_reference:${JSON.stringify(PULLED_PIN)},image_id:${JSON.stringify(id("7"))},archive_reused:false,phase:"loaded",platform:"linux/arm64"}));
  process.exit(0);
}
if (reference === ${JSON.stringify(LOADED)}) {
  console.log(JSON.stringify({pinned_reference:"docker.io/library/busybox@sha256:${"6".repeat(64)}",image_id:${JSON.stringify(id("6"))},archive_reused:false,phase:"content-id-verified",platform:"linux/arm64"}));
  process.exit(0);
}
console.error(JSON.stringify({code:"unexpected_fixture_request"}));
process.exit(2);
`
  );
  await chmod(binary, 0o700);
  return { binary, home };
}

test("HACK-3032: a download the runtime reports is said once, for the reference the project names, and is no wait", async () => {
  const run = await resolve({
    images: { web: PULLED, api: LOADED },
    ensure: (request) => {
      if (referenceOf(request) === PULLED) {
        // One request may download more than one archive; an end is not a pull.
        request.onImageWait?.(true, PULLED_PIN, true);
        request.onImageWait?.(false, PULLED_PIN, true);
        request.onImageWait?.(true, PULLED_PIN, true);
        request.onImageWait?.(false, PULLED_PIN, true);
      }
      return { image_id: id("1") };
    },
  });
  expect(run.pins).toEqual({ [PULLED]: id("1"), [LOADED]: id("1") });
  expect(run.pulls).toEqual([PULLED]);
  // The start's own download is not a wait on another start.
  expect(run.waits).toEqual([]);
});

test("HACK-3032: a download that fails was still said, before the refusal", async () => {
  const run = await resolve({
    images: { web: PULLED },
    ensure: (request) => {
      request.onImageWait?.(true, PULLED_PIN, true);
      request.onImageWait?.(false, PULLED_PIN, true);
      throw refusal("registry_image", "registry_unreachable");
    },
  });
  expect(run.pulls).toEqual([PULLED]);
  expect(run.error).toBeInstanceOf(NativeAuthoredImageError);
});

test("HACK-3032: the runtime's printed download lines reach the stage through the real client", async () => {
  const selection = await printedRuntime();
  const events: string[] = [];
  const pins = await resolveNativeAuthoredImages({
    runtime: selection,
    projectRoot: selection.home,
    references: references({ web: PULLED, api: LOADED }),
    canonical: new Map([
      [PULLED, canonicalOf(PULLED)],
      [LOADED, canonicalOf(LOADED)],
    ]),
    signal: new AbortController().signal,
    env: {},
    onWait: (reference) => events.push(`wait ${reference}`),
    onPulling: (reference) =>
      events.push(nativeAuthoredPullingImageLine(reference)),
    onResolved: (image) => events.push(nativeAuthoredResolvedImageLine(image)),
  });
  expect(pins).toEqual({ [PULLED]: id("7"), [LOADED]: id("6") });
  // Requests go in the order of the reference text: the loaded image first.
  expect(events).toEqual([
    `Image ${LOADED}: ready, resolved to ${id("6")}`,
    `Image ${PULLED}: not in the native VM; pulling it.`,
    `Image ${PULLED}: ready, resolved to ${id("7")}`,
  ]);
});

test.each([
  [
    "a tag",
    REFUSED,
    "image_tag_offline_missing",
    "is not in the native VM and could not be pulled: registry refused access (401); check the image name, and for a private image sign in to that registry with docker login (the native engine reads the Docker sign-in of this user), then run the command again",
  ],
  [
    "a digest",
    REFUSED_BY_DIGEST,
    "registry_image",
    "could not be pulled: registry refused access (401); check the image name, and for a private image sign in to that registry with docker login (the native engine reads the Docker sign-in of this user), then run the command again",
  ],
])("the runtime's printed answer for %s the registry refuses access to names the refusal and the sign-in", async (_name, image, code, reason) => {
  const selection = await printedRuntime();
  const result = await resolveNativeAuthoredImages({
    runtime: selection,
    projectRoot: selection.home,
    references: references({ web: image }),
    canonical: new Map([[image, canonicalOf(image)]]),
    signal: new AbortController().signal,
    env: {},
  }).then(
    (pins): Outcome => ({ pins }),
    (error: unknown): Outcome => ({ error })
  );
  expect(result.error).toBeInstanceOf(NativeAuthoredImageError);
  expect(result.error).toMatchObject({
    unsupported: false,
    refusals: [{ workloads: ["web"], reference: image, code, reason }],
  });
});

test("a refused registry without the runtime's cause keeps the plain sentence", async () => {
  // The answer of a runtime older than the cause: no sentence is guessed.
  const run = await resolve({
    images: { web: REFUSED },
    ensure: () => {
      throw refusal("registry_image");
    },
  });
  expect(run.error).toMatchObject({
    refusals: [
      {
        workloads: ["web"],
        reference: REFUSED,
        code: "registry_image",
        reason: "could not be pulled",
      },
    ],
  });
});

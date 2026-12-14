import { expect, test } from "bun:test";
import { nativeImagePolicyArgs } from "../src/backends/native-image-policy.ts";
import { admitNativeProjectImages } from "../src/backends/native-project-image-admission.ts";
import type { invokeNativeRuntime } from "../src/backends/native-runtime-client.ts";
import { NativeRuntimeRequestError } from "../src/backends/native-runtime-client.ts";
import { ClosedCliError, HackCliError } from "../src/lib/cli-result.ts";

const runtime = { binary: "/fixture/hack-native", home: "/fixture/home" };

test("image policy flags come only from the named settings and default to none", () => {
  expect(nativeImagePolicyArgs({})).toEqual([]);
  expect(
    nativeImagePolicyArgs({
      HACK_NATIVE_IMAGE_BUDGET_MIB: " 4096 ",
      HACK_NATIVE_IMAGE_CACHE_MIB: "65536",
      HACK_NATIVE_LOCAL_REGISTRIES:
        "http://localhost:5000, registry.local:8443,,",
      DOCKER_CONFIG: "/fixture/docker",
      UNRELATED: "ignored",
    })
  ).toEqual([
    "--image-budget-mib",
    "4096",
    "--image-cache-mib",
    "65536",
    "--allow-local-registry",
    "http://localhost:5000",
    "--allow-local-registry",
    "registry.local:8443",
    "--docker-config",
    "/fixture/docker",
  ]);
});

test("invalid image policy settings refuse with a value-free configuration error", () => {
  for (const env of [
    { HACK_NATIVE_IMAGE_BUDGET_MIB: "8193" },
    { HACK_NATIVE_IMAGE_BUDGET_MIB: "15" },
    { HACK_NATIVE_IMAGE_BUDGET_MIB: "2GiB" },
    { HACK_NATIVE_IMAGE_CACHE_MIB: "262145" },
    {
      HACK_NATIVE_IMAGE_BUDGET_MIB: "4096",
      HACK_NATIVE_IMAGE_CACHE_MIB: "1024",
    },
    { HACK_NATIVE_IMAGE_BUDGET_MIB: "32768" },
    { HACK_NATIVE_LOCAL_REGISTRIES: "https://localhost:5000" },
    { HACK_NATIVE_LOCAL_REGISTRIES: "user:PRIVATE_CANARY@localhost" },
    { HACK_NATIVE_LOCAL_REGISTRIES: "localhost,localhost" },
    { HACK_NATIVE_LOCAL_REGISTRIES: "localhost:5000/path" },
    { DOCKER_CONFIG: "relative/PRIVATE_CANARY" },
  ]) {
    let failure: unknown;
    try {
      nativeImagePolicyArgs(env);
    } catch (error) {
      failure = error;
    }
    expect(failure).toBeInstanceOf(HackCliError);
    expect((failure as HackCliError).code).toBe("E_CONFIG_INVALID");
    expect(String(failure)).not.toContain("PRIVATE_CANARY");
  }
});

test("admission batches multiple references in one call and forwards policy flags", async () => {
  const requests: { args: string[]; input?: string }[] = [];
  const invoke = (async (request) => {
    requests.push({
      args: [...request.args],
      input: request.privateInput
        ? new TextDecoder().decode(request.privateInput)
        : undefined,
    });
    const references = JSON.parse(
      new TextDecoder().decode(request.privateInput)
    ) as string[];
    return references.map((reference) => ({
      reference,
      kind: reference.startsWith("ghcr.io/") ? "registry" : "docker_hub",
    }));
  }) as typeof invokeNativeRuntime;
  const admitted = await admitNativeProjectImages({
    runtime,
    projectRoot: "/fixture/project",
    specs: {
      web: { image: "ghcr.io/org/app:1" },
      worker: { image: "alpine:3.21" },
      duplicate: { image: "alpine:3.21" },
      pinned: { image: `sha256:${"e".repeat(64)}` },
    },
    invoke,
    env: { HACK_NATIVE_LOCAL_REGISTRIES: "http://localhost:5000" },
  });
  expect(requests).toEqual([
    {
      args: [
        "runtime",
        "admit-images",
        "--json",
        "--allow-local-registry",
        "http://localhost:5000",
      ],
      input: JSON.stringify(["ghcr.io/org/app:1", "alpine:3.21"]),
    },
  ]);
  expect([...admitted.entries()]).toEqual([
    ["ghcr.io/org/app:1", "ghcr.io/org/app:1"],
    ["alpine:3.21", "alpine:3.21"],
  ]);
});

test("single unique image reference uses runtime admit-image for backward compatibility", async () => {
  const requests: string[][] = [];
  const invoke = (async (request) => {
    requests.push([...request.args]);
    return { reference: "docker.io/library/alpine:3.21", kind: "docker_hub" };
  }) as typeof invokeNativeRuntime;
  const admitted = await admitNativeProjectImages({
    runtime,
    projectRoot: "/fixture/project",
    specs: {
      web: { image: "alpine:3.21" },
      worker: { image: "alpine:3.21" },
    },
    invoke,
    env: {},
  });
  expect(requests).toEqual([
    ["runtime", "admit-image", "--reference", "alpine:3.21", "--json"],
  ]);
  expect([...admitted.entries()]).toEqual([
    ["alpine:3.21", "docker.io/library/alpine:3.21"],
  ]);
});

test("a refused local registry names the opt-in setting without echoing the reference", async () => {
  const invoke = (async () => {
    throw new NativeRuntimeRequestError({
      message: "Local registries are refused unless explicitly allowed.",
      nativeCode: "registry_image",
    });
  }) as typeof invokeNativeRuntime;
  let failure: unknown;
  try {
    await admitNativeProjectImages({
      runtime,
      projectRoot: "/fixture/project",
      specs: { web: { image: "localhost:5000/private-canary:1" } },
      invoke,
      env: {},
    });
  } catch (error) {
    failure = error;
  }
  expect(failure).toBeInstanceOf(HackCliError);
  expect((failure as HackCliError).code).toBe("E_NATIVE_PROJECT_UNSUPPORTED");
  expect(String(failure)).toContain("HACK_NATIVE_LOCAL_REGISTRIES");
  expect(String(failure)).not.toContain("private-canary");
});

test("a zero-second tag lifetime explicitly refreshes on ordinary starts", () => {
  expect(
    nativeImagePolicyArgs({ HACK_NATIVE_IMAGE_TAG_TTL_SECONDS: "0" })
  ).toEqual(["--image-tag-ttl-seconds", "0"]);
  expect(() =>
    nativeImagePolicyArgs({ HACK_NATIVE_IMAGE_TAG_TTL_SECONDS: "24h" })
  ).toThrow(HackCliError);
});

test("batch admission collapses unique references into one request and rejects malformed replies", async () => {
  let calls = 0;
  const invoke = (async (request: {
    readonly args: readonly string[];
    readonly privateInput?: Uint8Array;
  }) => {
    calls += 1;
    expect(request.args).toEqual(["runtime", "admit-images", "--json"]);
    const references = JSON.parse(
      new TextDecoder().decode(request.privateInput)
    ) as string[];
    return references.map((reference) => ({
      reference: `canonical/${reference}`,
      kind: "docker_hub",
    }));
  }) as typeof invokeNativeRuntime;
  const admitted = await admitNativeProjectImages({
    runtime,
    projectRoot: "/fixture/project",
    specs: {
      db: { image: "postgres:17-alpine" },
      cache: { image: "redis:8-alpine" },
      api: { image: "oven/bun:1.4.4-alpine" },
    },
    invoke,
    env: {},
  });
  expect(calls).toBe(1);
  expect([...admitted.entries()]).toEqual([
    ["postgres:17-alpine", "canonical/postgres:17-alpine"],
    ["redis:8-alpine", "canonical/redis:8-alpine"],
    ["oven/bun:1.4.4-alpine", "canonical/oven/bun:1.4.4-alpine"],
  ]);

  // Mismatched batch response length is rejected closed.
  const truncated = (async () => [
    { reference: "canonical/a:1", kind: "docker_hub" },
  ]) as typeof invokeNativeRuntime;
  await expect(
    admitNativeProjectImages({
      runtime,
      projectRoot: "/fixture/project",
      specs: { first: { image: "a:1" }, second: { image: "b:2" } },
      invoke: truncated,
      env: {},
    })
  ).rejects.toThrow(ClosedCliError);
});

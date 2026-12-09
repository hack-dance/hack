import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import {
  NATIVE_AUTHORED_IMAGE_REFERENCE_CODE,
  NativeAuthoredImageError,
  nativeAuthoredImagePinsHash,
  nativeAuthoredImageReferences,
  nativeAuthoredImageRefusalDetail,
  nativeAuthoredImageRefusalText,
  nativeAuthoredImageValidationMessage,
  validNativeAuthoredImagePins,
} from "../src/lib/native-authored-image-references.ts";

/**
 * HACK-3008: the pure half of a native-format project's image references.
 * Nothing here reaches a runtime, a registry or any state.
 */
const CONTENT_ID = `sha256:${"d".repeat(64)}`;
const DIGEST = `docker.io/library/busybox@sha256:${"e".repeat(64)}`;

function plan(
  services: Readonly<Record<string, unknown>>,
  jobs: Readonly<Record<string, unknown>> = {}
) {
  return { plan_version: 1, services, jobs };
}

test.each([
  ["a tag", "busybox:1.37.0"],
  ["a name without a tag", "busybox"],
  ["a registry host", "ghcr.io/example/app:1.2.3"],
  ["a registry host with a port", "registry.example:5000/team/app_one:v1"],
  ["a repository digest", `busybox@sha256:${"e".repeat(64)}`],
  ["a canonical repository digest", DIGEST],
  ["a tag and a digest", `busybox:1.37.0@sha256:${"e".repeat(64)}`],
])("%s is a reference to resolve", (_name, image) => {
  const found = nativeAuthoredImageReferences(plan({ web: { image } }));
  expect(found.refused).toEqual([]);
  expect([...found.references]).toEqual([[image, ["web"]]]);
});

test("content IDs and build-only workloads need no resolution", () => {
  const found = nativeAuthoredImageReferences(
    plan(
      { web: { image: CONTENT_ID }, built: { build: { context: "." } } },
      { seed: { image: CONTENT_ID } }
    )
  );
  expect(found.references.size).toBe(0);
  expect(found.refused).toEqual([]);
});

test("a reference is listed once, with every service and job that names it, sorted", () => {
  const found = nativeAuthoredImageReferences(
    plan(
      {
        web: { image: "busybox:1.37.0" },
        api: { image: "busybox:1.37.0" },
        db: { image: DIGEST },
        cache: { image: CONTENT_ID },
      },
      { seed: { image: "busybox:1.37.0" } }
    )
  );
  expect(found.refused).toEqual([]);
  expect([...found.references]).toEqual([
    ["busybox:1.37.0", ["api", "seed", "web"]],
    [DIGEST, ["db"]],
  ]);
});

test.each([
  ["an uppercase content ID", `sha256:${"D".repeat(64)}`, true],
  ["a short content ID", `sha256:${"d".repeat(63)}`, true],
  ["a character outside the reference class", "busybox:1.37.0!", true],
  ["a space", "bus box:1", false],
  ["a control character", "busybox:1\n", false],
  ["text longer than a reference", `a${"b".repeat(600)}`, false],
])("%s is refused by form, and names the service", (_name, image, shown) => {
  const found = nativeAuthoredImageReferences(plan({ web: { image } }));
  expect(found.references.size).toBe(0);
  expect(found.refused).toHaveLength(1);
  const refusal = found.refused[0];
  expect(refusal?.workloads).toEqual(["web"]);
  expect(refusal?.code).toBe(NATIVE_AUTHORED_IMAGE_REFERENCE_CODE);
  expect(refusal?.reference).toBe(shown ? image : undefined);
  const text = nativeAuthoredImageRefusalText(
    refusal ?? { workloads: [], code: "", reason: "" }
  );
  expect(text).toStartWith(
    shown
      ? `Service web: image ${image} is not`
      : "Service web: its image is not"
  );
  expect(text).toContain(
    "use name:tag, registry-host/name:tag, name@sha256:<digest> or a sha256:<image ID>"
  );
  expect(text).toEndWith(`(${NATIVE_AUTHORED_IMAGE_REFERENCE_CODE}).`);
});

test("an image that is not text is refused without a value", () => {
  const found = nativeAuthoredImageReferences(
    plan({ web: { image: 1 }, api: { image: ["busybox"] } })
  );
  expect(found.refused).toEqual([
    {
      workloads: ["api", "web"],
      code: NATIVE_AUTHORED_IMAGE_REFERENCE_CODE,
      reason:
        "is not an image reference the native engine accepts; use name:tag, registry-host/name:tag, name@sha256:<digest> or a sha256:<image ID>",
    },
  ]);
});

test("an image workload that sets pull_policy is refused by name, whatever its image", () => {
  const found = nativeAuthoredImageReferences(
    plan(
      {
        web: { image: "busybox:1.37.0", pull_policy: "missing" },
        api: { image: CONTENT_ID, pull_policy: "never" },
        db: { image: "busybox:1.37.0" },
        // A build's own policy is the native planner's build refusal.
        built: { build: { context: "." }, pull_policy: "build" },
      },
      { seed: { image: DIGEST, pull_policy: "always" } }
    )
  );
  expect(found.refused).toEqual([
    {
      workloads: ["api", "seed", "web"],
      code: "native_image_pull_policy",
      reason:
        "has a pull_policy, which the native engine does not apply; remove the field (a missing image is pulled, a present one is used as it is)",
    },
  ]);
  expect(
    nativeAuthoredImageRefusalText(
      found.refused[0] ?? { workloads: [], code: "", reason: "" }
    )
  ).toStartWith(
    "Services api, seed, web: the image of each has a pull_policy, which the native engine does not apply;"
  );
  // The references are still listed; a caller that sees a refusal resolves none.
  expect([...found.references.keys()]).toEqual(["busybox:1.37.0", DIGEST]);
});

test("a plan that is not the compiled shape yields nothing here", () => {
  for (const malformed of [
    null,
    [],
    "plan",
    { services: [] },
    { services: { web: null } },
  ]) {
    const found = nativeAuthoredImageReferences(malformed);
    expect(found.references.size).toBe(0);
    expect(found.refused).toEqual([]);
  }
});

test("more than 256 distinct references are refused, as the runtime would", () => {
  const services = Object.fromEntries(
    Array.from({ length: 257 }, (_unused, index) => [
      `s${index}`,
      { image: `busybox:${index}` },
    ])
  );
  const found = nativeAuthoredImageReferences(plan(services));
  expect(found.refused.map((refusal) => refusal.code)).toEqual([
    "native_image_reference_limit",
  ]);
});

test("the pins hash is the runtime's: a fixed vector shared with its test", () => {
  // The same pins and the same literal as runtime-core's
  // `pinned_tag_and_repository_digest_references_run_the_callers_content_ids`.
  const pins = {
    [DIGEST]: `sha256:${"2".repeat(64)}`,
    "busybox:1.37.0": `sha256:${"1".repeat(64)}`,
  };
  expect(nativeAuthoredImagePinsHash(pins)).toBe(
    "fcb7fa9ee94d5d534c4d9ddda311b1f693594f0c42197c49a5ffef58196a2c39"
  );
  // Key order of the caller's object does not matter; the text hashed does.
  const ordered = `{"busybox:1.37.0":"sha256:${"1".repeat(64)}","${DIGEST}":"sha256:${"2".repeat(64)}"}`;
  expect(nativeAuthoredImagePinsHash(pins)).toBe(
    createHash("sha256")
      .update("hack.native-image-pins/v1\0")
      .update(ordered)
      .digest("hex")
  );
  // Byte order also for names an object would reorder as integer keys.
  expect(
    nativeAuthoredImagePinsHash({
      "9": `sha256:${"1".repeat(64)}`,
      "10": `sha256:${"2".repeat(64)}`,
    })
  ).toBe(
    createHash("sha256")
      .update("hack.native-image-pins/v1\0")
      .update(
        `{"10":"sha256:${"2".repeat(64)}","9":"sha256:${"1".repeat(64)}"}`
      )
      .digest("hex")
  );
  expect(
    nativeAuthoredImagePinsHash({
      "busybox:1.37.0": `sha256:${"3".repeat(64)}`,
    })
  ).not.toBe(nativeAuthoredImagePinsHash(pins));
});

test("a pin map has the closed shape the runtime accepts, and is never empty", () => {
  expect(validNativeAuthoredImagePins({ "busybox:1.37.0": CONTENT_ID })).toBe(
    true
  );
  expect(validNativeAuthoredImagePins({ [DIGEST]: CONTENT_ID })).toBe(true);
  for (const refused of [
    {},
    null,
    [],
    { [CONTENT_ID]: CONTENT_ID },
    { "sha256:short": CONTENT_ID },
    { "busybox:1.37.0": "busybox:1.36" },
    { "busybox:1.37.0": `sha256:${"D".repeat(64)}` },
    { "bus box": CONTENT_ID },
    { "busybox:1.37.0": 1 },
  ]) {
    expect(validNativeAuthoredImagePins(refused)).toBe(false);
  }
});

test("refusals keep their closed members for --json and one line each for people", () => {
  const refusals = [
    {
      workloads: ["api", "web"],
      reference: "busybox:9.99",
      code: "registry_image_not_found",
      reason: "was not found in its registry; check the name and the tag",
    },
    {
      workloads: ["db"],
      code: NATIVE_AUTHORED_IMAGE_REFERENCE_CODE,
      reason: "is not an image reference the native engine accepts",
    },
  ];
  const error = new NativeAuthoredImageError(refusals, false);
  expect(error.unsupported).toBe(false);
  expect(error.message).toBe(
    "Services api, web: image busybox:9.99 was not found in its registry; check the name and the tag (registry_image_not_found).\nService db: its image is not an image reference the native engine accepts (native_image_reference)."
  );
  expect(nativeAuthoredImageRefusalDetail(refusals)).toEqual({
    images: refusals,
  });
  expect(nativeAuthoredImageRefusalDetail([])).toBeUndefined();
  expect(nativeAuthoredImageRefusalDetail(undefined)).toBeUndefined();
  // The closing line carries the first refusal's code.
  expect(nativeAuthoredImageValidationMessage(refusals)).toBe(
    `${error.message}\nhack up refuses this project with E_NATIVE_PROJECT_UNSUPPORTED (registry_image_not_found).`
  );
  expect(
    nativeAuthoredImageRefusalText({
      workloads: ["api", "web"],
      code: "x",
      reason: "is refused",
    })
  ).toBe("Services api, web: the image of each is refused (x).");
  // The closing line names the first refusal's code, as `hack up` reports it.
  expect(
    nativeAuthoredImageValidationMessage([
      {
        workloads: ["web"],
        code: "native_image_pull_policy",
        reason: "has a pull_policy",
      },
      ...refusals,
    ])
  ).toEndWith(
    "hack up refuses this project with E_NATIVE_PROJECT_UNSUPPORTED (native_image_pull_policy)."
  );
  // A workload name that is not plain is never repeated.
  expect(
    nativeAuthoredImageRefusalText({
      workloads: ["we b"],
      reference: "busybox:1",
      code: "x",
      reason: "is refused",
    })
  ).toBe("Service (name omitted): image busybox:1 is refused (x).");
});

import { expect, test } from "bun:test";
import {
  assertCurrentPrereleasePin,
  latestPublishedPrerelease,
} from "../scripts/docs/check-prerelease-pin";

function release(tag: string) {
  return {
    tag_name: tag,
    draft: false,
    prerelease: true,
    published_at: "2026-01-01T00:00:00Z",
  };
}

test("selects the highest numeric published v5 prerelease across API pages", () => {
  expect(
    latestPublishedPrerelease([
      [release("v5.0.0-next.9"), release("v5.0.0-next.15")],
      [release("v5.0.0-next.10")],
    ])
  ).toBe("v5.0.0-next.15");
});

test("ignores drafts, unpublished entries, stable releases and other channels", () => {
  expect(
    latestPublishedPrerelease([
      { ...release("v5.0.0-next.99"), draft: true },
      { ...release("v5.0.0-next.98"), published_at: null },
      { ...release("v5.0.0-next.97"), prerelease: false },
      release("v4.3.0"),
      release("v5.0.0-beta.99"),
      release("v5.0.0-next.15"),
    ])
  ).toBe("v5.0.0-next.15");
});

test("unknown, malformed or empty metadata cannot report a fresh pin", () => {
  for (const input of [null, {}, [], [release("v4.3.0")], [{}]]) {
    expect(() => latestPublishedPrerelease(input)).toThrow();
  }
  expect(() =>
    latestPublishedPrerelease([
      { ...release("v5.0.0-next.15"), published_at: "invalid" },
    ])
  ).toThrow("Invalid v5 prerelease metadata");
});

test("a stale API page or draft cannot certify the newly published tag", () => {
  const previous = release("v5.0.0-next.37");
  const tag = "v5.0.0-next.38";
  for (const invalid of ["v", "v5.1.0-next.1", "v5.0.0-next.038"]) {
    expect(() => latestPublishedPrerelease([previous], invalid)).toThrow(
      "Expected a v5.0.0-next.N prerelease tag"
    );
  }
  for (const list of [
    [previous],
    [previous, { ...release(tag), draft: true }],
    [previous, { ...release(tag), prerelease: false }],
    [previous, { ...release(tag), published_at: null }],
    [previous, release("v5.0.0-next.39")],
  ]) {
    expect(() => latestPublishedPrerelease(list, tag)).toThrow("absent");
  }
  expect(latestPublishedPrerelease([[previous], [release(tag)]], tag)).toBe(
    tag
  );
});

test("only publication schedules the read-only site check, independently of asset jobs", async () => {
  const { jobs } = Bun.YAML.parse(
    await Bun.file(".github/workflows/prerelease.yml").text()
  ) as {
    jobs: Record<
      string,
      {
        needs?: string | string[];
        permissions?: Record<string, string>;
        steps?: { run?: string }[];
      }
    >;
  };
  const check = jobs["site-pin"];
  expect(check).toMatchObject({
    if: "${{ inputs.publish }}",
    needs: "publish",
    "runs-on": "ubuntu-latest",
    "continue-on-error": true,
    permissions: { contents: "read" },
  });
  expect(Object.keys(check?.permissions ?? {})).toEqual(["contents"]);
  expect(check?.steps?.[0]).toMatchObject({
    with: { ref: "next", "fetch-depth": 0, "persist-credentials": false },
  });
  const commands = check?.steps?.map((step) => step.run ?? "").join("\n");
  expect(commands).toContain("gh api --paginate --slurp");
  expect(commands).toContain(
    'bun scripts/docs/check-prerelease-pin.ts "v$HACK_PRERELEASE_VERSION"'
  );
  expect(commands).toContain("::error::");
  for (const job of Object.values(jobs)) {
    expect([job.needs].flat()).not.toContain("site-pin");
  }
});

const current = {
  label: "v5 (next.15)",
  pinnedRevision: "a".repeat(40),
  publishedTag: "v5.0.0-next.15",
  publishedRevision: "a".repeat(40),
};

test("accepts a matching tag and commit; rejects lag, future pins and wrong commits", () => {
  expect(() => assertCurrentPrereleasePin(current)).not.toThrow();
  for (const label of ["v5 (next.14)", "v5 (next.16)"]) {
    expect(() => assertCurrentPrereleasePin({ ...current, label })).toThrow(
      "differs from published"
    );
  }
  expect(() =>
    assertCurrentPrereleasePin({
      ...current,
      pinnedRevision: "b".repeat(40),
    })
  ).toThrow("Site revision does not match");
});

test("rejects ambiguous labels, unsafe tags and unresolved commits", () => {
  for (const change of [
    { label: "v5" },
    { publishedTag: "next" },
    { publishedTag: "v5.0.0-next.15; command" },
    { publishedRevision: "next" },
  ]) {
    expect(() => assertCurrentPrereleasePin({ ...current, ...change })).toThrow(
      "Invalid v5 pin"
    );
  }
});

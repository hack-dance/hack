import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import {
  NATIVE_START_REFUSAL_ENTRIES,
  NATIVE_START_RUNTIME_BOUNDARIES,
} from "../src/backends/native-start-refusal-entries.ts";

/**
 * Start's Compose admission extends beyond project-plan diagnostics. Walk its
 * driver/configuration validators too: a new refusal must have a preflight
 * entry, or an explicit explanation of the acquired runtime authority it needs.
 * The companion review-codes test walks the entire project input compiler.
 */
const ADMISSION_SOURCES = [
  "provider/graph/config.rs",
  "provider/graph/routes.rs",
  "provider/graph/restart_policy.rs",
  "provider/graph/dependency_cache.rs",
  "provider/graph/dependency_hosts.rs",
  "provider/graph/launcher.rs",
  "provider/http_probe.rs",
  "project/execution.rs",
  "project/capabilities.rs",
] as const;
const CLOSED_ERROR =
  /(?<![A-Za-z_])(?<!Diagnostic::)(?:(?:super|crate|self)::)*(?:error|problem|CandidateError::new|failed_service_error)\(\s*"([a-z][a-z0-9_]*)"/g;
const CODE_HELPER = /fn (\w+)\(\s*code: &'static str/g;
const KNOWN_CODE_HELPERS = new Set(["error", "failed_service_error"]);
const ADMISSION_MODULES = new Set(
  ADMISSION_SOURCES.map((path) => path.split("/").at(-1)?.replace(/\.rs$/, ""))
);
/** Imported boundaries outside the file-local graph admission walk. */
const OTHER_MODULES: Readonly<Record<string, string>> = {
  project: "The companion test walks every project/compiler refusal code.",
  publication:
    "Route syntax is reviewed in project; dependency binding normalization needs runtime authority.",
  environment:
    "Private wrapper publication and delivery are runtime operations.",
  image_volumes:
    "Cadence selection only normalizes mount paths here. Image volume admission needs the verified guest image config.",
  iter: "Standard iterator helper.",
  timings: "Optional observations do not produce startup refusals.",
  serde_json: "JSON encoding of already-admitted values.",
  fs: "Filesystem acquisition for verified cache bindings.",
  libc: "Host identity for verified cache bindings.",
  u64: "Primitive integer parsing.",
  host: "The Direct guest's platform selects between two fixed platform refusals. It produces no refusal of its own here.",
  super: "Parent module's closed error constructor.",
};

function productionSource(text: string): string {
  const tests = /#\[cfg\(test\)\]\s*mod \w+\s*\{/.exec(text);
  if (!tests) {
    return text;
  }
  // A cfg(test) helper may precede more production code; only a test MODULE
  // begins this cut. These files keep their test modules after production.
  expect(
    /^(?:pub(?:\([^)]*\))? )?(?:fn |struct |enum |impl )/m.test(
      text.slice(tests.index).replace(/^#\[test\]\s*fn \w+[^{]*\{/gm, "")
    )
  ).toBe(false);
  return text.slice(0, tests.index);
}

function refusalCodes(source: string): string[] {
  return [...source.matchAll(CLOSED_ERROR)].flatMap((match) =>
    match[1] ? [match[1]] : []
  );
}

function missingEntries(codes: Iterable<string>): string[] {
  return [...new Set(codes)]
    .filter(
      (code) =>
        !(
          Object.hasOwn(NATIVE_START_REFUSAL_ENTRIES, code) ||
          Object.hasOwn(NATIVE_START_RUNTIME_BOUNDARIES, code)
        )
    )
    .sort();
}

test("each Compose start refusal has a preflight entry", async () => {
  const codes = new Set<string>();
  for (const path of ADMISSION_SOURCES) {
    const text = await readFile(`packages/runtime-core/src/${path}`, "utf8");
    const production = productionSource(text);
    // A new admission module cannot silently fall outside this walk.
    for (const call of production.matchAll(/\b([a-z_]\w*)::[a-z_]\w*\s*\(/g)) {
      const module = call[1] ?? "";
      expect(
        ADMISSION_MODULES.has(module) || Object.hasOwn(OTHER_MODULES, module)
      ).toBe(true);
    }
    for (const helper of production.matchAll(CODE_HELPER)) {
      expect(KNOWN_CODE_HELPERS.has(helper[1] ?? "")).toBe(true);
    }
    for (const code of refusalCodes(production)) {
      codes.add(code);
    }
  }
  expect(codes.size).toBeGreaterThan(20);
  expect(codes.has("graph_port_publication")).toBe(true);
  expect(codes.has("graph_budget")).toBe(true);
  expect(codes.has("native_http_mount")).toBe(true);
  expect(missingEntries(codes)).toEqual([]);
  expect(
    Object.keys(NATIVE_START_REFUSAL_ENTRIES).filter((code) =>
      Object.hasOwn(NATIVE_START_RUNTIME_BOUNDARIES, code)
    )
  ).toEqual([]);
});

/** Select validator boundaries by their producers, rather than by error-code spelling. */
function sourceRange(text: string, from: string, until: string): string {
  const start = text.indexOf(from);
  const end = text.indexOf(until, start);
  expect(start).toBeGreaterThanOrEqual(0);
  expect(end).toBeGreaterThan(start);
  return text.slice(start, end);
}

test("file-local producers match preflight entries exactly and acquired producers match the boundary list", async () => {
  const sources = new Map<string, string>();
  for (const path of ADMISSION_SOURCES) {
    sources.set(
      path,
      productionSource(
        await readFile(`packages/runtime-core/src/${path}`, "utf8")
      )
    );
  }
  const fileSources = [
    sourceRange(
      sources.get("provider/graph/config.rs") ?? "",
      "fn unsupported()",
      "pub(super) fn prepare_delivery("
    ),
    sources.get("provider/graph/routes.rs") ?? "",
    sourceRange(
      sources.get("provider/graph/restart_policy.rs") ?? "",
      "pub enum RestartPolicy",
      "fn observed_name("
    ),
    sourceRange(
      sources.get("project/execution.rs") ?? "",
      "impl Graph {",
      "fn record_observation<"
    ),
    sources.get("project/capabilities.rs") ?? "",
    sourceRange(
      sources.get("provider/http_probe.rs") ?? "",
      "fn invalid()",
      "    /// Samples must"
    ),
  ];
  const fileCodes = new Set(fileSources.flatMap(refusalCodes));
  expect([...fileCodes].sort()).toEqual(
    Object.keys(NATIVE_START_REFUSAL_ENTRIES).sort()
  );
  const acquiredCodes = new Set(
    [...sources.values()]
      .flatMap(refusalCodes)
      .filter((code) => !fileCodes.has(code))
  );
  expect([...acquiredCodes].sort()).toEqual(
    Object.keys(NATIVE_START_RUNTIME_BOUNDARIES).sort()
  );
  // Both entry points must call the single collector. A new inline check in
  // prepare_delivery also enters the inventory and cannot acquire a false entry.
  const config = sources.get("provider/graph/config.rs") ?? "";
  expect(
    sourceRange(
      config,
      "pub(crate) fn compose_start_refusals(",
      "fn validate_disposable_cache("
    )
  ).toContain("file_local_admission(");
  expect(
    sourceRange(
      config,
      "pub(super) fn prepare_delivery(",
      "pub(super) fn network_config("
    )
  ).toContain("file_local_admission(");
});

test("the admission walk detects a new unregistered start refusal", () => {
  expect(
    missingEntries(
      refusalCodes(`
    return Err(super::error("new_compose_refusal", "fixed reason"));
  `)
    )
  ).toEqual(["new_compose_refusal"]);
});

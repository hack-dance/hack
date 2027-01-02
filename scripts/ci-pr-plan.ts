/** PR and next-push policy layered over the coarse change-scope classifier. */
import {
  COMPILER_HOSTS,
  planScope,
  scopeOutputs,
  touchesRelocatedCli,
} from "./ci-change-scope.ts";
import { selectTests, type TestSelection } from "./ci-test-selection.ts";
import { requiresWorkflowFull } from "./ci-workflow-guard.ts";
import { classifyTestPools, POOLED_MACOS_SHARDS } from "./test-shard-plan.ts";

export type PullRequestPlan = ReturnType<typeof scopeOutputs> & {
  readonly draft: boolean;
  /** Empty means full inventory; otherwise JSON selected paths, never shell input. */
  readonly test_files: string;
  /** Original shard indices retain the exact full-push job names. */
  readonly test_shards: string;
  readonly selection_mode: string;
  readonly docker_suite: boolean;
  readonly resource_e2e: boolean;
  readonly defer_macos: boolean;
  /** The guest-protocol job keeps its macOS leg even when the plan defers macOS. */
  readonly guest_macos: boolean;
  /** The first Mac shard can cover native-authored tests on an otherwise light PR. */
  readonly authored_macos: boolean;
  readonly build_smoke: boolean;
};

function compilerHosts(
  releaseHosts: boolean
): (typeof COMPILER_HOSTS)[number][] {
  return COMPILER_HOSTS.filter(
    (host) => releaseHosts || host.os !== "macos-15-intel"
  );
}

/** Apply the PR host tier without removing the Linux Rust safety checks. */
function selectedCompilerHosts(opts: {
  readonly draft: boolean;
  readonly mac: boolean;
  readonly linuxRust: boolean;
  readonly changed: readonly string[] | null;
  readonly releaseHosts: boolean;
  readonly nativeHosts: boolean;
  readonly coarseHosts: string;
}): ReturnType<typeof compilerHosts> {
  if (opts.draft) {
    return [];
  }
  const relocatedCli = opts.changed?.some(touchesRelocatedCli) ?? true;
  return compilerHosts(opts.releaseHosts).filter(
    (host) =>
      (opts.linuxRust && host.platform === "linux") ||
      (relocatedCli && host.os === "ubuntu-latest") ||
      (opts.mac &&
        (opts.nativeHosts ||
          opts.coarseHosts.includes(JSON.stringify(host.os))))
  );
}

/** Hosted `test shard i/8` jobs: the macOS pool's shards, then the Linux pool's. */
const TEST_SHARDS = [1, 2, 3, 4, 5, 6, 7, 8] as const;
const MACOS_TEST_SHARDS = TEST_SHARDS.filter(
  (shard) => shard <= POOLED_MACOS_SHARDS
);
const LINUX_TEST_SHARDS = TEST_SHARDS.filter(
  (shard) => shard > POOLED_MACOS_SHARDS
);

/** Main and explicit release qualification retain every compiler architecture. */
export function fullPushPlan(
  opts: { readonly releaseHosts?: boolean } = {}
): PullRequestPlan {
  return {
    ...scopeOutputs("full"),
    compiler_hosts: JSON.stringify(compilerHosts(opts.releaseHosts !== false)),
    draft: false,
    test_files: "",
    test_shards: JSON.stringify(TEST_SHARDS),
    selection_mode: "full",
    docker_suite: true,
    resource_e2e: true,
    defer_macos: false,
    guest_macos: true,
    authored_macos: false,
    build_smoke: true,
  };
}

/** Inputs copied/compiled by the candidate job, including its qualification scripts. */
export function touchesCandidate(path: string): boolean {
  return /^(?:tests\/models\/tla\/guest-execution\/|packages\/(?:runtime-core|hack-vm-(?:agent|protocol)|hack-vmm|hack-image-store|hack-cli|config-compiler|relay-guest)\/|hack-local$|scripts\/(?:build-hack-local|native-|.*candidate|.*provider)|mise\.toml$|\.github\/|(?:.*\/)?(?:Cargo\.(?:toml|lock)|rust-toolchain(?:\.toml)?)$)/.test(
    path
  );
}

/** Rust compiler/host inputs require its native host matrix, not just Linux. */
export function touchesCompilerHost(path: string): boolean {
  if (path === "scripts/setup-cli-zig.sh") {
    return true;
  }
  return /^(?:packages\/(?:config-compiler|hack-cli)\/|scripts\/(?:build-config-compiler|build-rust-cli|export-cli-spec)\.ts$|mise\.toml$|\.github\/|(?:.*\/)?rust-toolchain(?:\.toml)?$)/.test(
    path
  );
}

/**
 * Guest crates whose macOS guest-protocol leg stays on for ready PRs, with or
 * without a ci:mac label (HACK-3131). Markdown-only changes are exempt.
 */
export function touchesMacGuestCrate(path: string): boolean {
  return (
    /^packages\/(?:hack-vmm|hack-image-store|hack-vm-protocol)\//.test(path) &&
    !path.endsWith(".md")
  );
}

/** Match the workflow guard for the Mac-only native-authored tests. */
export function touchesNativeAuthored(path: string): boolean {
  return /^(?:src\/(?:backends|lib)|tests(?:\/(?:helpers|fixtures))?)\/native-authored-/.test(
    path
  );
}

/** Ready PRs keep the macOS guest-protocol leg for guest crate changes. */
function keepsGuestMacos(opts: {
  readonly mac: boolean;
  readonly draft: boolean;
  readonly changed: readonly string[] | null;
}): boolean {
  return (
    opts.mac ||
    (!opts.draft && opts.changed?.some(touchesMacGuestCrate) === true)
  );
}

/** Rust crate inputs retain Linux checks even when the PR defers macOS. */
export function touchesRustInput(path: string): boolean {
  return (
    /^tests\/models\/tla\/guest-execution\//.test(path) ||
    /^packages\/relay-guest\//.test(path) ||
    (/^packages\/(?:runtime-core|hack-cli|config-compiler|hack-vm-(?:agent|protocol)|hack-vmm|hack-image-store)\//.test(
      path
    ) &&
      !path.endsWith(".md"))
  );
}

function shouldRunCandidate(opts: {
  readonly linuxRust: boolean;
  readonly mac: boolean;
  readonly full: boolean;
  readonly changed: readonly string[] | null;
}): boolean {
  return (
    opts.linuxRust ||
    (opts.mac && (opts.full || (opts.changed?.some(touchesCandidate) ?? true)))
  );
}

/**
 * Crates `packages/hack-cli` links into `dist/hack`, the binary Docker E2E runs.
 * The coarse `runtime-core` scope has no Docker suite, so an admitted Docker
 * tier needs this rule. Keep it equal to hack-cli's transitive path
 * dependencies inside that scope; a test reads the manifests.
 */
export function touchesLinkedRuntimeCrate(path: string): boolean {
  return (
    /^packages\/(?:runtime-core|hack-vmm|hack-vm-protocol)\/(?!tests\/)/.test(
      path
    ) && !path.endsWith(".md")
  );
}

/**
 * Mirror the workflow’s exception for a complete, unlabeled diff into next.
 * Manifests stay protected. The runtime-core lockfile is exempt because the
 * CLI builds with its own lockfile.
 */
export function isDockerExemptDiff(paths: readonly string[] | null): boolean {
  return (
    Boolean(paths?.length) &&
    (paths?.every(
      (path) =>
        path === "scripts/lib/tla-runtime-models.ts" ||
        path === "packages/runtime-core/Cargo.lock" ||
        (/^(?:tests\/models|docs|packages\/(?:runtime-core|hack-vmm|hack-vm-protocol|hack-vm-agent|hack-image-store))\//.test(
          path
        ) &&
          !/\/Cargo\.(?:toml|lock)$/.test(path))
    ) ??
      false)
  );
}

/** Whether an admitted Docker tier has anything in the diff to qualify. */
function hasDockerInput(opts: {
  readonly suite: boolean;
  readonly changed: readonly string[] | null;
}): boolean {
  return opts.suite || opts.changed?.some(touchesLinkedRuntimeCrate) === true;
}

/** Match the independent workflow path guard for the dedicated Docker check. */
function touchesResourceInventory(path: string): boolean {
  return /^(?:src\/lib\/resource|src\/commands\/resources\.ts$|apps\/desktop\/.+\/src\/resource|apps\/desktop\/core\/tests\/resource_inventory_cli\.rs$|apps\/desktop\/screenshots\/resources-inventory-|tests\/e2e\/resource-inventory\.test\.ts$)/.test(
    path
  );
}

function macosTestShards(opts: {
  readonly mac: boolean;
  readonly hasMacFiles: boolean;
  readonly authoredMacos: boolean;
}): readonly number[] {
  if (opts.mac && (opts.hasMacFiles || opts.authoredMacos)) {
    return MACOS_TEST_SHARDS;
  }
  return opts.authoredMacos ? [1] : [];
}

export async function planPullRequest(opts: {
  readonly repoRoot: string;
  readonly changed: readonly string[] | null;
  readonly draft: boolean;
  readonly full: boolean;
  /** Stable-line PRs retain the complete tier, including Intel compiler coverage. */
  readonly baseRef?: string;
  /** Next integrations retain platform pools; PRs opt into expensive tiers. */
  readonly pullRequest?: boolean;
  readonly mac?: boolean;
  readonly e2e?: boolean;
  /** Intel qualifies releases; main and explicit full dispatches retain it. */
  readonly releaseHosts?: boolean;
  /** Selection seam for policy tests. */
  readonly selection?: TestSelection;
}): Promise<PullRequestPlan> {
  const stablePr = opts.pullRequest !== false && opts.baseRef === "main";
  const full = opts.full || stablePr || requiresWorkflowFull(opts.changed);
  const selection =
    opts.selection ??
    selectTests({
      repoRoot: opts.repoRoot,
      changed: opts.changed,
      full,
    });
  const coarse = full ? scopeOutputs("full") : planScope(opts.changed ?? []);
  const pools = await classifyTestPools({
    repoRoot: opts.repoRoot,
    files: selection.files,
  });
  const integration = opts.pullRequest === false;
  const linuxRust =
    !opts.draft && (full || opts.changed?.some(touchesRustInput) === true);
  const mac =
    !opts.draft && (integration || stablePr || opts.full || opts.mac === true);
  const dockerExempt =
    !(opts.full || integration) &&
    opts.baseRef === "next" &&
    isDockerExemptDiff(opts.changed);
  const e2e =
    !opts.draft &&
    (integration || (full && !dockerExempt) || opts.e2e === true);
  const authoredMacos =
    !(opts.draft || opts.full || stablePr || (integration && full)) &&
    opts.changed?.some(touchesNativeAuthored) === true;
  const macos = macosTestShards({
    mac,
    hasMacFiles: pools.macos.length > 0,
    authoredMacos,
  });
  const linux = LINUX_TEST_SHARDS;
  const allJobs = full;
  const compiler = selectedCompilerHosts({
    draft: opts.draft,
    mac,
    linuxRust,
    changed: opts.changed,
    releaseHosts: stablePr || opts.releaseHosts === true,
    nativeHosts: allJobs || (opts.changed?.some(touchesCompilerHost) ?? false),
    coarseHosts: coarse.compiler_hosts,
  });
  return {
    ...coarse,
    // All PRs use the selector, including docs and native-only changes. The
    // prior focused path stays available for manual use, not as a second oracle.
    suite: true,
    test_focus: "",
    test_layout: "pooled",
    compiler_hosts: JSON.stringify(compiler),
    compiler_rust: coarse.compiler_rust || linuxRust,
    runtime_core: shouldRunCandidate({
      linuxRust,
      mac,
      full: allJobs,
      changed: opts.changed,
    }),
    draft: opts.draft,
    test_files: JSON.stringify(selection.files),
    test_shards: JSON.stringify([...macos, ...linux]),
    selection_mode: selection.mode,
    docker_suite:
      e2e && hasDockerInput({ suite: coarse.suite, changed: opts.changed }),
    resource_e2e: full || opts.changed?.some(touchesResourceInventory) === true,
    defer_macos: !mac,
    authored_macos: authoredMacos,
    guest_macos: keepsGuestMacos({
      mac,
      draft: opts.draft,
      changed: opts.changed,
    }),
    build_smoke: !opts.draft && (integration || full),
  };
}

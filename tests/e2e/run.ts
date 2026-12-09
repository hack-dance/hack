import { privateTmux } from "../helpers/private-tmux.ts";
import { installTmuxSocketGuard } from "../helpers/tmux-socket-guard.ts";
import {
  describeResources,
  listFixtureNetworks,
  listOwnedNetworks,
  ownedFixtureNames,
  recoverStaleOwnership,
  runDocker,
  settleRunOwnership,
  sweepOwnedComposeResources,
} from "./docker-ownership.ts";
import {
  blockedLaunchctlCalls,
  describeLaunchAgentChange,
  fingerprintLaunchAgentPlist,
  realHackdLaunchAgentPath,
  runIsolationCanary,
  runScenarios,
  type Scenario,
  selectScenarios,
} from "./harness.ts";
import { nativeConfigNetworksScenarios } from "./native-config-networks-acceptance.ts";
import { agentDocsSyncScenario } from "./scenarios/agent-docs-sync.ts";
import { agentSurfaceFreezeScenario } from "./scenarios/agent-surface-freeze.ts";
import { automationCheckScenario } from "./scenarios/automation-check.ts";
import { backgroundCommandComposeScenario } from "./scenarios/background-command-compose.ts";
import { cachePruneScenario } from "./scenarios/cache-prune.ts";
import { composeBranchScaleScenario } from "./scenarios/compose-branch-scale.ts";
import { composeConfigHashDriftScenario } from "./scenarios/compose-config-hash-drift.ts";
import { composeForegroundSignalScenario } from "./scenarios/compose-foreground-signal.ts";
import { composeLongOneshotScenario } from "./scenarios/compose-long-oneshot.ts";
import { composeShortOneshotScenario } from "./scenarios/compose-short-oneshot.ts";
import { configAdoptRoutedScenario } from "./scenarios/config-adopt-routed.ts";
import { dataExportScenario } from "./scenarios/data-export.ts";
import { dataImportScenario } from "./scenarios/data-import.ts";
import { dependencyCacheScenario } from "./scenarios/dependency-cache.ts";
import { dependencyCacheBootstrapScenario } from "./scenarios/dependency-cache-bootstrap.ts";
import { dependencyCachePackageScenario } from "./scenarios/dependency-cache-package.ts";
import { dependencyCacheProtocolScenario } from "./scenarios/dependency-cache-protocol.ts";
import { doctorScenario } from "./scenarios/doctor.ts";
import { domainMigrationScenario } from "./scenarios/domain-migration.ts";
import { domainMigrationFilesScenario } from "./scenarios/domain-migration-files.ts";
import { downProfilesScenario } from "./scenarios/down-profiles.ts";
import { envSecretsScenario } from "./scenarios/env-secrets.ts";
import { execStaleEnvScenario } from "./scenarios/exec-stale-env.ts";
import { initScenario } from "./scenarios/init.ts";
import { initNativeComposeBackendScenario } from "./scenarios/init-native.ts";
import { lifecycleHostProcessScenario } from "./scenarios/lifecycle-host-process.ts";
import { lifecycleSessionRecoveryScenario } from "./scenarios/lifecycle-session-recovery.ts";
import { mcpLogsComposeScenario } from "./scenarios/mcp-logs-compose.ts";
import { nativeComposeAdoptionJobWorktreesScenario } from "./scenarios/native-compose-adoption-job-worktrees.ts";
import { nativeComposeAdoptionRoutingWorktreesScenario } from "./scenarios/native-compose-adoption-routing-worktrees.ts";
import { nativeComposeAdoptionSourceBindWorktreesScenario } from "./scenarios/native-compose-adoption-source-bind-worktrees.ts";
import {
  nativeComposeAdoptionBranchWorktreesScenario,
  nativeComposeAdoptionBuildWorktreesScenario,
  nativeComposeAdoptionDependencyWorktreesScenario,
  nativeComposeAdoptionLocalWorktreesScenario,
  nativeComposeAdoptionManagedWorktreesScenario,
  nativeComposeAdoptionNetworkHealthWorktreesScenario,
  nativeComposeAdoptionNetworkWorktreesScenario,
  nativeComposeAdoptionPluralNetworkWorktreesScenario,
  nativeComposeAdoptionStringWorktreesScenario,
  nativeComposeAdoptionWorktreesScenario,
} from "./scenarios/native-compose-adoption-worktrees.ts";
import { nativeComposeEndpointSettlementScenario } from "./scenarios/native-compose-endpoint-settlement.ts";
import { nativeConfigBuildScenario } from "./scenarios/native-config-build.ts";
import { nativeConfigComposeScenario } from "./scenarios/native-config-compose.ts";
import { nativeConfigDownHooksScenario } from "./scenarios/native-config-down-hooks.ts";
import {
  nativeConfigFilesScenario,
  nativeConfigFileUnknownStopScenario,
} from "./scenarios/native-config-files.ts";
import { nativeConfigProcessPolicyScenario } from "./scenarios/native-config-process-policy.ts";
import { nativeConfigProtectedFilesScenario } from "./scenarios/native-config-protected-files.ts";
import { nativeConfigRoutingScenario } from "./scenarios/native-config-routing.ts";
import { nativeConfigVmFilesScenario } from "./scenarios/native-config-vm-files.ts";
import {
  nativeFormatComposeBackendConfigScenario,
  nativeFormatComposeBackendScenario,
} from "./scenarios/native-format-compose-backend.ts";
import { nativeFormatComposeForegroundScenario } from "./scenarios/native-format-compose-foreground.ts";
import { patternP01DependencyBootstrapScenario } from "./scenarios/pattern-p01-dependency-bootstrap.ts";
import { patternP02PortableToolchainScenario } from "./scenarios/pattern-p02-portable-toolchain.ts";
import { patternP07CapabilityOverlaysScenario } from "./scenarios/pattern-p07-capability-overlays.ts";
import { portableBootstrapNegativesScenario } from "./scenarios/portable-bootstrap-negatives.ts";
import { portableMultiserviceScenario } from "./scenarios/portable-multiservice.ts";
import { sharedHostHelpersScenario } from "./scenarios/shared-host-helpers.ts";
import { upDownScenario } from "./scenarios/up-down.ts";
import { worktreeBranchDefaultScenario } from "./scenarios/worktree-branch-default.ts";
import { worktreeParallelUpScenario } from "./scenarios/worktree-parallel-up.ts";
import { worktreeRegistryScenario } from "./scenarios/worktree-registry.ts";
import { worktreeSecretsScenario } from "./scenarios/worktree-secrets.ts";
import { parseShard, type ShardSelection, selectShard } from "./shard.ts";

/**
 * hack CLI end-to-end runner.
 *
 * Usage:
 *   bun tests/e2e/run.ts                    # tier 1 (local) scenarios
 *   HACK_E2E_DOCKER=1 bun tests/e2e/run.ts  # + tier 2 (docker) scenarios
 *   bun tests/e2e/run.ts --only=init,doctor # subset by name
 *   bun tests/e2e/run.ts --shard=2/4        # one deterministic CI shard of
 *                                           # the default set (not with --only)
 *   # Host-ingress scenarios require explicit --only plus their prerequisites.
 *   bun tests/e2e/run.ts --list             # list scenarios and exit
 *   HACK_E2E_KEEP=1 ...                     # keep temp fixtures for debugging
 *   HACK_E2E_CLI_BIN=./dist/hack ...        # exercise the compiled binary
 *   HACK_E2E_REQUIRE_DOCKER=1 ...            # fail if a Docker scenario skips
 *   HACK_E2E_REQUIRE_TMUX=1 ...              # fail if tmux recovery cannot run
 *
 * Exit codes: 0 all pass/skip, 1 any scenario failed or the run left an
 * owned Docker network behind, 2 isolation canary failed (nothing ran) or
 * the launchd canary saw the real hackd plist change or a refused hackd
 * launchctl call (HACK-1313).
 */

export const ALL_SCENARIOS: readonly Scenario[] = [
  automationCheckScenario,
  initScenario,
  envSecretsScenario,
  worktreeSecretsScenario,
  worktreeRegistryScenario,
  worktreeBranchDefaultScenario,
  agentDocsSyncScenario,
  agentSurfaceFreezeScenario,
  doctorScenario,
  domainMigrationFilesScenario,
  lifecycleSessionRecoveryScenario,
  sharedHostHelpersScenario,
  cachePruneScenario,
  dataExportScenario,
  dataImportScenario,
  dependencyCacheScenario,
  dependencyCacheBootstrapScenario,
  dependencyCacheProtocolScenario,
  dependencyCachePackageScenario,
  patternP01DependencyBootstrapScenario,
  patternP02PortableToolchainScenario,
  patternP07CapabilityOverlaysScenario,
  domainMigrationScenario,
  upDownScenario,
  downProfilesScenario,
  execStaleEnvScenario,
  portableMultiserviceScenario,
  portableBootstrapNegativesScenario,
  composeConfigHashDriftScenario,
  composeLongOneshotScenario,
  composeShortOneshotScenario,
  composeForegroundSignalScenario,
  mcpLogsComposeScenario,
  backgroundCommandComposeScenario,
  nativeFormatComposeBackendScenario,
  nativeFormatComposeBackendConfigScenario,
  nativeFormatComposeForegroundScenario,
  initNativeComposeBackendScenario,
  nativeConfigComposeScenario,
  nativeConfigBuildScenario,
  nativeConfigDownHooksScenario,
  nativeConfigFilesScenario,
  nativeConfigFileUnknownStopScenario,
  nativeConfigProtectedFilesScenario,

  nativeConfigVmFilesScenario,
  nativeConfigProcessPolicyScenario,
  nativeComposeEndpointSettlementScenario,
  nativeConfigRoutingScenario,
  ...nativeConfigNetworksScenarios,
  nativeComposeAdoptionWorktreesScenario,
  nativeComposeAdoptionBranchWorktreesScenario,
  nativeComposeAdoptionStringWorktreesScenario,
  nativeComposeAdoptionNetworkWorktreesScenario,
  nativeComposeAdoptionPluralNetworkWorktreesScenario,
  nativeComposeAdoptionNetworkHealthWorktreesScenario,
  nativeComposeAdoptionManagedWorktreesScenario,
  nativeComposeAdoptionLocalWorktreesScenario,
  nativeComposeAdoptionDependencyWorktreesScenario,
  nativeComposeAdoptionBuildWorktreesScenario,
  nativeComposeAdoptionJobWorktreesScenario,
  nativeComposeAdoptionRoutingWorktreesScenario,
  nativeComposeAdoptionSourceBindWorktreesScenario,
  configAdoptRoutedScenario,
  lifecycleHostProcessScenario,
  worktreeParallelUpScenario,
  composeBranchScaleScenario,
];

type CliArgs = {
  readonly only: readonly string[];
  readonly shard: ShardSelection | null;
  readonly list: boolean;
};

const USAGE =
  "Usage: bun tests/e2e/run.ts [--list] [--only=name,name | --shard=i/n]\n";

function usageError(message: string): CliArgs {
  process.stdout.write(`${message}\n${USAGE}`);
  process.exitCode = 2;
  return { only: [], shard: null, list: true };
}

function parseArgs(argv: readonly string[]): CliArgs {
  const only: string[] = [];
  let shard: ShardSelection | null = null;
  let list = false;
  for (const arg of argv) {
    if (arg === "--list") {
      list = true;
    } else if (arg.startsWith("--only=")) {
      only.push(
        ...arg
          .slice("--only=".length)
          .split(",")
          .map((name) => name.trim())
          .filter((name) => name.length > 0)
      );
    } else if (arg.startsWith("--shard=")) {
      shard = parseShard(arg.slice("--shard=".length));
      if (shard === null) {
        return usageError("Invalid --shard (expected i/n with 1 <= i <= n)");
      }
    } else {
      return usageError(`Unknown argument: ${arg}`);
    }
  }
  if (shard !== null && only.length > 0) {
    return usageError("--shard and --only cannot be combined");
  }
  return { only, shard, list };
}

/** The default scenario set split for `selection`; see tests/e2e/shard.ts. */
export function shardScenarioNames(
  selection: ShardSelection
): readonly string[] {
  return selectShard({
    names: selectScenarios({ scenarios: ALL_SCENARIOS }).map(
      (scenario) => scenario.name
    ),
    selection,
  });
}

function printScenarioList(shardNames: readonly string[] | null): void {
  for (const scenario of ALL_SCENARIOS) {
    if (shardNames === null || shardNames.includes(scenario.name)) {
      process.stdout.write(
        `${scenario.name.padEnd(26)} ${scenario.tier.padEnd(6)} ${scenario.summary}\n`
      );
    }
  }
}

function printShardPlan(opts: {
  readonly selection: ShardSelection;
  readonly names: readonly string[];
}): void {
  process.stdout.write(
    `== hack e2e: shard ${opts.selection.index}/${opts.selection.count} (${opts.names.length} scenarios) ==\n${opts.names.join("\n")}\n\n`
  );
}

async function main(): Promise<void> {
  const args = parseArgs(Bun.argv.slice(2));
  const shardNames = args.shard ? shardScenarioNames(args.shard) : null;
  if (args.shard && shardNames?.length === 0) {
    process.stdout.write(
      `Shard ${args.shard.index}/${args.shard.count} selects no scenarios\n`
    );
    process.exitCode = 2;
    return;
  }
  if (args.list) {
    printScenarioList(shardNames);
    return;
  }

  const unknown = args.only.filter(
    (name) => !ALL_SCENARIOS.some((scenario) => scenario.name === name)
  );
  if (unknown.length > 0) {
    process.stdout.write(
      `Unknown scenario name(s): ${unknown.join(", ")} (use --list)\n`
    );
    process.exitCode = 2;
    return;
  }

  // HACK-1313: HOME stays real here, so the user's hackd LaunchAgent plist is
  // reachable. Fingerprint it (hash + mtime only) around the whole run.
  const launchAgentPath = realHackdLaunchAgentPath();
  const launchAgentBefore = await fingerprintLaunchAgentPlist({
    path: launchAgentPath,
  });
  try {
    installTmuxSocketGuard();
    const mux = privateTmux();
    try {
      await runSuite({ args, shardNames });
    } finally {
      mux.close();
    }
  } finally {
    const change = describeLaunchAgentChange({
      before: launchAgentBefore,
      after: await fingerprintLaunchAgentPlist({ path: launchAgentPath }),
    });
    const blocked = blockedLaunchctlCalls();
    if (change !== null || blocked.length > 0) {
      process.stdout.write(
        [
          "LAUNCHD CANARY FAILED — the run reached the real hackd launchd service.",
          change === null
            ? "hackd LaunchAgent plist unchanged."
            : `hackd LaunchAgent plist changed during the run: ${change}`,
          blocked.length === 0
            ? "No hackd launchctl calls were refused."
            : `Refused hackd launchctl calls: ${blocked.join(", ")}`,
          "A concurrent `hack daemon install` outside this run also trips this check.",
          "",
        ].join("\n")
      );
      process.exitCode = 2;
    }
  }
}

async function runSuite(opts: {
  readonly args: CliArgs;
  readonly shardNames: readonly string[] | null;
}): Promise<void> {
  const { args, shardNames } = opts;
  process.stdout.write("== hack e2e: isolation canary ==\n");
  const canary = await runIsolationCanary();
  if (!canary.ok) {
    process.stdout.write("CANARY FAILED — aborting before any scenario.\n\n");
    process.stdout.write(`${canary.message}\n`);
    process.exitCode = 2;
    return;
  }
  process.stdout.write(
    `canary ok — isolated registry at ${canary.registryPath}\n\n`
  );
  if (args.shard && shardNames) {
    printShardPlan({ selection: args.shard, names: shardNames });
  }

  const dockerEnabled = (process.env.HACK_E2E_DOCKER ?? "") === "1";
  const requireDocker = (process.env.HACK_E2E_REQUIRE_DOCKER ?? "") === "1";
  const keepTempDirs = (process.env.HACK_E2E_KEEP ?? "") === "1";
  const networksBefore = dockerEnabled ? await prepareDockerRun() : null;
  const outcomes = await runScenarios({
    scenarios: ALL_SCENARIOS,
    dockerEnabled,
    only: shardNames ?? args.only,
    keepTempDirs,
  });
  const networksLeft = dockerEnabled
    ? await finishDockerRun({ networksBefore })
    : false;

  const dockerSkipped = outcomes.some(
    (outcome) => outcome.tier === "docker" && outcome.status === "skip"
  );
  process.exitCode =
    outcomes.some((outcome) => outcome.status === "fail") ||
    networksLeft ||
    (requireDocker && dockerSkipped)
      ? 1
      : 0;
}

const TERMINATION_SIGNALS = {
  SIGHUP: 1,
  SIGINT: 2,
  SIGTERM: 15,
} as const;

/**
 * Before any docker scenario: reclaim resources journaled by e2e runs that
 * died without cleaning up, count fixture networks, and make an interrupted
 * run sweep what it owns before exiting.
 */
async function prepareDockerRun(): Promise<number | null> {
  const { recovered } = await recoverStaleOwnership({ docker: runDocker });
  for (const sweep of recovered) {
    if (sweep.removed.length > 0) {
      process.stdout.write(
        `reclaimed from a dead e2e run: ${describeResources(sweep.removed)}\n`
      );
    }
  }
  installInterruptCleanup();
  const networks = await listFixtureNetworks({ docker: runDocker });
  return networks?.length ?? null;
}

let interrupted = false;

function installInterruptCleanup(): void {
  for (const [signal, number] of Object.entries(TERMINATION_SIGNALS)) {
    process.on(signal, async () => {
      if (interrupted) {
        return;
      }
      interrupted = true;
      process.stdout.write(
        `\n${signal}: removing Docker resources owned by this run\n`
      );
      const sweep = await sweepOwnedComposeResources({
        docker: runDocker,
        names: ownedFixtureNames(),
      });
      if (sweep.removed.length > 0) {
        process.stdout.write(`removed: ${describeResources(sweep.removed)}\n`);
      }
      // The journal stays: a CLI child still running may recreate resources,
      // and the next run reclaims them once this process is gone.
      process.exit(128 + number);
    });
  }
}

/**
 * After all scenarios: count fixture networks again and fail the run when
 * any network owned by this run is still present. A full sweep of the run's
 * owned resources always follows; the ownership journal is cleared only when
 * that sweep listed every resource kind and every removal succeeded, so a
 * later run can still reclaim anything left.
 */
async function finishDockerRun(opts: {
  readonly networksBefore: number | null;
}): Promise<boolean> {
  const names = ownedFixtureNames();
  const owned = await listOwnedNetworks({ docker: runDocker, names });
  const after = await listFixtureNetworks({ docker: runDocker });
  if (owned === null || after === null || opts.networksBefore === null) {
    process.stdout.write("\nnetwork check skipped: docker network ls failed\n");
  } else {
    process.stdout.write(
      `\nfixture networks: before=${opts.networksBefore} after=${after.length} left by this run=${owned.length}\n`
    );
  }
  if (owned !== null && owned.length > 0) {
    process.stdout.write(
      `LEAK: this run left Docker networks: ${describeResources(owned)}\n`
    );
  }
  const { sweep, journalCleared } = await settleRunOwnership({
    docker: runDocker,
  });
  if (!journalCleared) {
    process.stdout.write(
      `ownership journal kept for a later run: sweep incomplete (could not list: ${sweep.unlisted.join(", ") || "none"}; failed removals: ${describeResources(sweep.failed.map((failure) => failure.resource)) || "none"})\n`
    );
  }
  return owned !== null && owned.length > 0;
}

if (import.meta.main) {
  await main();
}

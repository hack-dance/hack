import { stat } from "node:fs/promises";
import { basename, relative, resolve } from "node:path";
import {
  HACK_PROJECT_DIR_PRIMARY,
  PROJECT_COMPOSE_FILENAME,
  PROJECT_ENV_CONTRACT_FILENAME,
  PROJECT_ENV_FILENAME,
  PROJECT_ENV_KEY_FILENAME,
} from "../constants.ts";
import {
  type CandidateLauncher,
  currentCandidateLauncher,
  homeRelativeLauncherCommand,
} from "./candidate-launcher.ts";
import {
  type ComposeEnvFingerprintRecord,
  evaluateComposeServiceEnvFreshness,
} from "./compose-env-fingerprint.ts";
import {
  composeReferenceResolveOptions,
  composeReferenceView,
} from "./compose-env-references.ts";
import {
  readHackEnvContract,
  readHackEnvRuntimeConfig,
  resolveHackEnv,
} from "./hack-env.ts";
import {
  evaluateNativeServiceEnvFreshness,
  loadNativeEnvFingerprint,
  type NativeEnvFingerprintOwner,
  resolveNativeEnvFingerprintPath,
} from "./native-env-fingerprint-state.ts";
import { singleLineShellCommand } from "./printed-shell-command.ts";
import { readProjectDefaultEnvConfig } from "./project.ts";
import {
  discoverComposeServiceNames,
  probeProjectEnvKey,
  projectEnvConfigExists,
  resolveProjectEnvConfig,
  resolveProjectEnvConfigPath,
  resolveProjectEnvLocalConfigPath,
  resolveProjectEnvSharedKeyPath,
} from "./project-env-config.ts";
import { readProjectRuntimeStateEntry } from "./project-runtime-state.ts";
import type { RuntimeEngine } from "./runtime-engine.ts";
import { resolveVerifiedPrimaryWorktreeRoot } from "./worktree-local-config.ts";

/**
 * Value-free freshness check for a running instance's environment (HACK-3260).
 *
 * Compares the env resolved now against the start-time fingerprint recorded in
 * `.hack/.internal/runtime-state.json` (Compose) or
 * `.hack/.internal/native-env-fingerprints/` (native), and falls back to env
 * source file mtimes (env files, overlays, and keys) when fingerprints are
 * absent or current resolution fails (for example after a key or overlay edit
 * that broke decryption or parsing).
 *
 * Invariants:
 * - Strictly read-only: never writes files, never prompts, never runs external
 *   secret providers (`mode: "omit"`), and never provisions backend keys.
 * - Never includes env key names, env values, secret references, or arbitrary
 *   paths outside the project checkout.
 */

export type InstanceEnvFreshnessReason =
  | "fingerprint_changed"
  | "sources_modified";

export type InstanceEnvFreshness = {
  readonly stale: boolean;
  /** Services whose current resolved env differs from their start-time fingerprint. */
  readonly staleServices: readonly string[];
  /** Closed, checkout-relative labels of env source files modified after startup. */
  readonly modifiedSources: readonly string[];
  /** Why the instance is stale, or null when fresh. */
  readonly reason: InstanceEnvFreshnessReason | null;
  /** Exact command that applies the current env to this instance, or null when fresh. */
  readonly applyCommand: string | null;
  /** Effective env overlay name the instance started with (null = base layers). */
  readonly envName: string | null;
  /** ISO timestamp when the instance was last started/restarted, if recorded. */
  readonly startedAt: string | null;
};

export type SerializedPsEnvFreshness = {
  readonly stale: boolean;
  readonly reason: InstanceEnvFreshnessReason | null;
  readonly staleServices: readonly string[];
  readonly modifiedSources: readonly string[];
  readonly applyCommand: string | null;
  readonly envName: string | null;
};

export type SerializedStatusEnvFreshness = {
  readonly stale: boolean;
  readonly reason: InstanceEnvFreshnessReason | null;
  readonly stale_services: readonly string[];
  readonly modified_sources: readonly string[];
  readonly apply_command: string | null;
  readonly env_name: string | null;
};

const SAFE_SERVICE_PATTERN = /^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$/;

/**
 * Build the exact `hack env apply` command to refresh a stale instance.
 *
 * Targets a single service only when one out of multiple running Compose
 * services changed; otherwise refreshes the whole instance (which also covers
 * global edits, key/overlay errors, single-service stacks, and native runs).
 */
export function buildEnvApplyCommand(
  opts: {
    readonly engine: RuntimeEngine;
    readonly path?: string | null;
    readonly project?: string | null;
    readonly branch?: string | null;
    readonly envName?: string | null;
    readonly staleServices?: readonly string[];
    readonly runningServices?: readonly string[];
  },
  launcher: CandidateLauncher = currentCandidateLauncher()
): string {
  const args = ["env", "apply"];
  const path = opts.path?.trim();
  if (path) {
    args.push("--path", path);
  }
  const project = opts.project?.trim();
  if (project) {
    args.push("--project", project);
  }
  const branch = opts.branch?.trim();
  if (branch) {
    args.push("--branch", branch);
  }
  const envName = opts.envName?.trim();
  if (envName) {
    args.push("--env", envName);
  }
  const stale = (opts.staleServices ?? []).filter((svc) =>
    SAFE_SERVICE_PATTERN.test(svc)
  );
  const runningCount = opts.runningServices?.length ?? 0;
  if (opts.engine === "compose" && stale.length === 1 && runningCount > 1) {
    const [singleService] = stale;
    if (singleService) {
      args.push("--service", singleService);
    }
  }
  // A candidate may share PATH with stable v4. Reuse its launcher and the
  // observed instance's engine even if the next command has a different default.
  const command = homeRelativeLauncherCommand({ launcher, args });
  return singleLineShellCommand(
    launcher.kind === "stable"
      ? command
      : `HACK_RUNTIME_BACKEND=${opts.engine} ${command}`
  );
}

export function serializePsEnvFreshness(
  freshness: InstanceEnvFreshness
): SerializedPsEnvFreshness {
  return {
    stale: freshness.stale,
    reason: freshness.reason,
    staleServices: [...freshness.staleServices],
    modifiedSources: [...freshness.modifiedSources],
    applyCommand: freshness.applyCommand,
    envName: freshness.envName,
  };
}

export function serializeStatusEnvFreshness(
  freshness: InstanceEnvFreshness
): SerializedStatusEnvFreshness {
  return {
    stale: freshness.stale,
    reason: freshness.reason,
    stale_services: [...freshness.staleServices],
    modified_sources: [...freshness.modifiedSources],
    apply_command: freshness.applyCommand,
    env_name: freshness.envName,
  };
}

/** Closed, value-free summary sentence for human `ps`, `status`, and `doctor` output. */
export function formatStaleEnvSummary(freshness: InstanceEnvFreshness): string {
  if (freshness.staleServices.length > 0) {
    return `Env changed since this instance started (${freshness.staleServices.join(", ")})`;
  }
  if (freshness.modifiedSources.length > 0) {
    return `Env sources changed since this instance started (${freshness.modifiedSources.join(", ")})`;
  }
  return "Env sources changed since this instance started";
}

type CandidateEnvSource = {
  readonly path: string;
  readonly label: string;
};

function labelSourcePath(opts: {
  readonly projectRoot: string;
  readonly path: string;
  readonly fallbackLabel: string;
}): string {
  const rel = relative(opts.projectRoot, opts.path);
  if (rel.length > 0 && !rel.startsWith("..") && !rel.startsWith("/")) {
    return rel;
  }
  return opts.fallbackLabel;
}

async function collectEnvSourceCandidates(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName: string | null;
  readonly modern: boolean;
}): Promise<readonly CandidateEnvSource[]> {
  const seen = new Set<string>();
  const out: CandidateEnvSource[] = [];
  const push = (path: string, fallbackLabel: string) => {
    const resolved = resolve(path);
    if (seen.has(resolved)) {
      return;
    }
    seen.add(resolved);
    out.push({
      path: resolved,
      label: labelSourcePath({
        projectRoot: opts.projectRoot,
        path: resolved,
        fallbackLabel,
      }),
    });
  };

  if (opts.modern) {
    const projectDirs: Array<{
      readonly dir: string;
      readonly primary: boolean;
    }> = [{ dir: opts.projectDir, primary: false }];
    const primaryRoot = await resolveVerifiedPrimaryWorktreeRoot({
      projectRoot: opts.projectRoot,
    }).catch(() => null);
    if (primaryRoot && resolve(primaryRoot) !== resolve(opts.projectRoot)) {
      projectDirs.push({
        dir: resolve(primaryRoot, HACK_PROJECT_DIR_PRIMARY),
        primary: true,
      });
    }
    for (const { dir, primary } of projectDirs) {
      const overlayFallback = primary
        ? "primary checkout env overlay"
        : "env overlay";
      push(
        resolveProjectEnvConfigPath({ projectDir: dir, envName: null }),
        overlayFallback
      );
      push(
        resolveProjectEnvLocalConfigPath({ projectDir: dir, envName: null }),
        overlayFallback
      );
      if (opts.envName !== null) {
        push(
          resolveProjectEnvConfigPath({
            projectDir: dir,
            envName: opts.envName,
          }),
          overlayFallback
        );
        push(
          resolveProjectEnvLocalConfigPath({
            projectDir: dir,
            envName: opts.envName,
          }),
          overlayFallback
        );
      }
      push(
        resolve(dir, PROJECT_ENV_KEY_FILENAME),
        primary ? "primary checkout env key" : "env key"
      );
    }
    const keyProbe = await probeProjectEnvKey({
      projectRoot: opts.projectRoot,
    }).catch(() => null);
    if (keyProbe?.source?.kind === "file" && keyProbe.source.path) {
      push(keyProbe.source.path, "env key");
    }
    const sharedKeyPath = await resolveProjectEnvSharedKeyPath({
      projectRoot: opts.projectRoot,
    }).catch(() => null);
    if (sharedKeyPath) {
      push(sharedKeyPath, "shared env key");
    }
    return out;
  }

  push(resolve(opts.projectDir, PROJECT_ENV_FILENAME), ".hack/.env");
  push(
    resolve(opts.projectDir, PROJECT_ENV_CONTRACT_FILENAME),
    ".hack/hack.env.json"
  );
  if (opts.envName !== null) {
    push(
      resolve(opts.projectDir, `${PROJECT_ENV_FILENAME}.${opts.envName}`),
      `.hack/.env.${opts.envName}`
    );
  }
  return out;
}

async function findModifiedEnvSources(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly envName: string | null;
  readonly modern: boolean;
  readonly startedAtMs: number;
}): Promise<readonly string[]> {
  if (!Number.isFinite(opts.startedAtMs)) {
    return [];
  }
  const candidates = await collectEnvSourceCandidates(opts);
  const modified = new Set<string>();
  await Promise.all(
    candidates.map(async (candidate) => {
      try {
        const info = await stat(candidate.path);
        // Runtime state timestamps are serialized at whole-millisecond ISO
        // precision while filesystem mtimeMs can retain sub-millisecond
        // fractions; require > 1ms delta to avoid same-millisecond false hits.
        if (info.isFile() && info.mtimeMs > opts.startedAtMs + 1) {
          modified.add(candidate.label);
        }
      } catch {
        // Missing or inaccessible candidate is not treated as modified.
      }
    })
  );
  return [...modified].sort((left, right) => left.localeCompare(right));
}

function isLegacyVarRelevantToService(opts: {
  readonly service: string;
  readonly varServices: readonly string[] | null;
}): boolean {
  if (opts.varServices === null || opts.varServices.length === 0) {
    return true;
  }
  return opts.varServices.includes(opts.service);
}

async function resolveCurrentServiceEnvs(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly projectName: string;
  readonly envName: string | null;
  readonly allServiceNames: readonly string[];
  readonly runningServices: readonly string[];
  readonly modern: boolean;
}): Promise<{
  readonly ok: boolean;
  readonly byService: Readonly<
    Record<string, Readonly<Record<string, string>>>
  >;
}> {
  try {
    if (opts.modern) {
      const resolved = await resolveProjectEnvConfig({
        projectRoot: opts.projectRoot,
        projectDir: opts.projectDir,
        envName: opts.envName,
        serviceNames: opts.allServiceNames,
        encrypted: "decrypt",
        ...composeReferenceResolveOptions(),
      });
      if (!resolved) {
        return { ok: false, byService: {} };
      }
      const view = composeReferenceView({
        resolved,
        serviceNames: opts.allServiceNames,
        mode: "omit",
        hostEnv: {},
      });
      const byService = Object.fromEntries(
        opts.runningServices.map((service) => [
          service,
          view.fingerprintEnv(service),
        ])
      );
      return { ok: true, byService };
    }

    const [contractRead, runtimeConfig] = await Promise.all([
      readHackEnvContract({ projectDir: opts.projectDir }),
      readHackEnvRuntimeConfig({ projectDir: opts.projectDir }),
    ]);
    if (
      contractRead.parseError ||
      runtimeConfig.storePlaintextInBackend ||
      contractRead.contract.vars.some((entry) => entry.source === "keychain")
    ) {
      return { ok: false, byService: {} };
    }
    const legacy = await resolveHackEnv({
      projectDir: opts.projectDir,
      projectName: opts.projectName,
      envName: opts.envName,
      allowKeyProvisioning: false,
    });
    const byService = Object.fromEntries(
      opts.runningServices.map((service) => {
        const env: Record<string, string> = {};
        for (const entry of legacy.values) {
          if (
            entry.value !== null &&
            isLegacyVarRelevantToService({
              service,
              varServices: entry.services,
            })
          ) {
            env[entry.key] = entry.value;
          }
        }
        return [service, env];
      })
    );
    return { ok: true, byService };
  } catch {
    return { ok: false, byService: {} };
  }
}

function compareServiceFingerprints(opts: {
  readonly runningServices: readonly string[];
  readonly evaluate: (
    service: string,
    currentEnv: Readonly<Record<string, string>>
  ) => "unchanged" | "changed" | "unknown";
  readonly byService: Readonly<
    Record<string, Readonly<Record<string, string>>>
  >;
}): {
  readonly staleServices: readonly string[];
  readonly evaluatedCount: number;
} {
  const stale: string[] = [];
  let evaluatedCount = 0;
  for (const service of opts.runningServices) {
    const currentEnv = Object.hasOwn(opts.byService, service)
      ? (opts.byService[service] ?? {})
      : {};
    const state = opts.evaluate(service, currentEnv);
    if (state === "changed") {
      stale.push(service);
      evaluatedCount += 1;
    } else if (state === "unchanged") {
      evaluatedCount += 1;
    }
  }
  return {
    staleServices: stale.sort((left, right) => left.localeCompare(right)),
    evaluatedCount,
  };
}

async function resolveFreshnessFromState(opts: {
  readonly engine: RuntimeEngine;
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly composeFile?: string;
  readonly projectName: string;
  readonly branch: string | null;
  readonly commandPath?: string | null;
  readonly commandProject?: string | null;
  readonly envName: string | null;
  readonly startedAt: string | null;
  readonly startedAtMs: number;
  readonly runningServices: readonly string[];
  readonly allServiceNames?: readonly string[];
  readonly hasFingerprint: boolean;
  readonly evaluate: (
    service: string,
    currentEnv: Readonly<Record<string, string>>
  ) => "unchanged" | "changed" | "unknown";
}): Promise<InstanceEnvFreshness> {
  const uniqueRunning = [...new Set(opts.runningServices)].sort((a, b) =>
    a.localeCompare(b)
  );
  const composeFile =
    opts.composeFile ?? resolve(opts.projectDir, PROJECT_COMPOSE_FILENAME);
  const discovered =
    opts.allServiceNames ??
    (await discoverComposeServiceNames({ composeFile }).catch(() => []));
  const allServiceNames = [...new Set([...discovered, ...uniqueRunning])].sort(
    (a, b) => a.localeCompare(b)
  );
  const modern = await projectEnvConfigExists({
    projectDir: opts.projectDir,
  }).catch(() => false);

  let staleServices: readonly string[] = [];
  let evaluatedCount = 0;
  let resolutionOk = false;

  if (opts.hasFingerprint) {
    const resolved = await resolveCurrentServiceEnvs({
      projectRoot: opts.projectRoot,
      projectDir: opts.projectDir,
      projectName: opts.projectName,
      envName: opts.envName,
      allServiceNames,
      runningServices: uniqueRunning,
      modern,
    });
    resolutionOk = resolved.ok;
    if (resolved.ok) {
      const comparison = compareServiceFingerprints({
        runningServices: uniqueRunning,
        evaluate: opts.evaluate,
        byService: resolved.byService,
      });
      staleServices = comparison.staleServices;
      evaluatedCount = comparison.evaluatedCount;
    }
  }

  const modifiedSources = await findModifiedEnvSources({
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    envName: opts.envName,
    modern,
    startedAtMs: opts.startedAtMs,
  });

  if (staleServices.length > 0) {
    return {
      stale: true,
      staleServices,
      modifiedSources,
      reason: "fingerprint_changed",
      applyCommand: buildEnvApplyCommand({
        engine: opts.engine,
        path: opts.commandPath,
        project: opts.commandProject,
        branch: opts.branch,
        envName: opts.envName,
        staleServices,
        runningServices: uniqueRunning,
      }),
      envName: opts.envName,
      startedAt: opts.startedAt,
    };
  }

  // When every running service's fingerprint was verified unchanged, a newer
  // mtime (for example a reverted edit, a comment edit, or a targeted service
  // apply that refreshed the changed service's digest) does not mean stale env.
  const allVerifiedFresh =
    opts.hasFingerprint &&
    resolutionOk &&
    evaluatedCount === uniqueRunning.length;

  if (!allVerifiedFresh && modifiedSources.length > 0) {
    return {
      stale: true,
      staleServices: [],
      modifiedSources,
      reason: "sources_modified",
      applyCommand: buildEnvApplyCommand({
        engine: opts.engine,
        path: opts.commandPath,
        project: opts.commandProject,
        branch: opts.branch,
        envName: opts.envName,
        runningServices: uniqueRunning,
      }),
      envName: opts.envName,
      startedAt: opts.startedAt,
    };
  }

  return {
    stale: false,
    staleServices: [],
    modifiedSources: [],
    reason: null,
    applyCommand: null,
    envName: opts.envName,
    startedAt: opts.startedAt,
  };
}

/**
 * Inspect env freshness for one running Compose instance.
 * Returns `null` when no services are running or no runtime state exists.
 */
export async function inspectComposeInstanceEnvFreshness(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly composeFile?: string;
  readonly composeProject: string;
  readonly branch: string | null;
  readonly projectName?: string | null;
  readonly commandPath?: string | null;
  readonly commandProject?: string | null;
  readonly runningServices: readonly string[];
  readonly allServiceNames?: readonly string[];
}): Promise<InstanceEnvFreshness | null> {
  if (opts.runningServices.length === 0) {
    return null;
  }
  const entry = await readProjectRuntimeStateEntry({
    projectDir: opts.projectDir,
    composeProject: opts.composeProject,
  }).catch(() => null);
  if (!entry) {
    return null;
  }
  const record: ComposeEnvFingerprintRecord | undefined = entry.envFingerprint;
  return await resolveFreshnessFromState({
    engine: "compose",
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    composeFile: opts.composeFile,
    projectName:
      entry.envProjectName ?? opts.projectName ?? basename(opts.projectRoot),
    branch: opts.branch,
    commandPath: opts.commandPath,
    commandProject: opts.commandProject,
    envName: entry.envName,
    startedAt: entry.updatedAt,
    startedAtMs: Date.parse(entry.updatedAt),
    runningServices: opts.runningServices,
    allServiceNames: opts.allServiceNames,
    hasFingerprint: record !== undefined,
    evaluate: (service, currentEnv) =>
      evaluateComposeServiceEnvFreshness({
        record,
        service,
        currentEnv,
      }),
  });
}

/**
 * Inspect env freshness for one running native instance using its recorded
 * native env fingerprint file (when present). Returns `null` when no services
 * are running or no matching run record exists.
 */
export async function inspectNativeInstanceEnvFreshness(opts: {
  readonly projectRoot: string;
  readonly projectDir: string;
  readonly composeFile?: string;
  readonly owner: NativeEnvFingerprintOwner;
  readonly branch: string | null;
  readonly run: string;
  readonly projectName?: string | null;
  readonly commandPath?: string | null;
  readonly commandProject?: string | null;
  readonly runningServices: readonly string[];
}): Promise<InstanceEnvFreshness | null> {
  if (opts.runningServices.length === 0) {
    return null;
  }
  const scope = {
    projectDir: opts.projectDir,
    owner: opts.owner,
    branch: opts.branch,
  } as const;
  const entry = await loadNativeEnvFingerprint(scope).catch(() => null);
  if (!entry || entry.run !== opts.run) {
    return null;
  }
  const recordPath = resolveNativeEnvFingerprintPath(scope);
  const recordStat = await stat(recordPath).catch(() => null);
  const startedAtMs = recordStat?.mtimeMs ?? Number.NaN;
  const startedAt = Number.isFinite(startedAtMs)
    ? new Date(startedAtMs).toISOString()
    : null;
  // When a record omits `selection.overlay` (default selection or older
  // records), resolve the current project default overlay; if the default
  // overlay changed after startup, comparing against it surfaces a stale
  // notice with `--env <new default>`.
  const envName =
    entry.selection.overlay !== undefined
      ? entry.selection.overlay
      : await readProjectDefaultEnvConfig({
          projectDir: opts.projectDir,
        }).catch(() => null);
  return await resolveFreshnessFromState({
    engine: "native",
    projectRoot: opts.projectRoot,
    projectDir: opts.projectDir,
    composeFile: opts.composeFile,
    projectName: opts.projectName ?? basename(opts.projectRoot),
    branch: opts.branch,
    commandPath: opts.commandPath,
    commandProject: opts.commandProject,
    envName,
    startedAt,
    startedAtMs,
    runningServices: opts.runningServices,
    hasFingerprint: true,
    evaluate: (service, currentEnv) =>
      evaluateNativeServiceEnvFreshness({
        entry,
        run: opts.run,
        service,
        currentEnv,
      }),
  });
}

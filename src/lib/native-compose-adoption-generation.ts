import { createHash } from "node:crypto";
import type { Stats } from "node:fs";
import { link, lstat, mkdir, rename, unlink } from "node:fs/promises";
import { join, resolve } from "node:path";
import { resolveGlobalHackDir } from "./config-paths.ts";
import { isRecord } from "./guards.ts";
import {
  acquireLegacyComposeAdoptionPreparationBinding,
  inspectLegacyComposeAdoptionResources,
  inspectLegacyComposeRetainedFileResources,
  inspectLegacyComposeSourceBindResources,
  LegacyComposeAdoptionBindingError,
  type LegacyComposeVerifiedBinding,
} from "./native-compose-adoption-binding.ts";
import {
  acquireLegacyComposeBranch,
  type LegacyComposeBranchProof,
  legacyComposeBranchProof,
} from "./native-compose-adoption-branch.ts";
import { assertSavedLegacyComposeBuildSource } from "./native-compose-adoption-build.ts";
import { inspectLegacyComposeRetainedBuildImages } from "./native-compose-adoption-build-images.ts";
import { acquireLegacyComposeAdoptionCheckout } from "./native-compose-adoption-checkout.ts";
import { admitLegacyComposeCandidate } from "./native-compose-adoption-compiler.ts";
import {
  legacyComposeAdoptionCandidateSupported,
  legacyComposeAdoptionLayoutSupported,
} from "./native-compose-adoption-contract.ts";
import {
  attachLegacyComposeOrderedRefusal,
  legacyComposeOrderedRefusal,
} from "./native-compose-adoption-diagnostics.ts";
import {
  consumeLegacyComposeJobCompletion,
  type LegacyComposeRetainedOutcome,
} from "./native-compose-adoption-execution.ts";
import {
  type LegacyComposeRetainedFileProof,
  normalizeLegacyComposeRetainedFileCandidate,
  observeLegacyComposeRetainedFileProof,
  readLegacyComposeRetainedFileProof,
} from "./native-compose-adoption-files.ts";
import {
  legacyComposeFreshJobResult,
  legacyComposeJobStates,
} from "./native-compose-adoption-jobs.ts";
import {
  type LegacyComposeStorageIntent,
  planLegacyComposeAdoption,
  planLegacyComposeRetainedBasicBuildAdoption,
  planLegacyComposeRetainedFileAdoption,
  planLegacyComposeRetainedRoutingAdoption,
  planLegacyComposeSourceBindAdoption,
} from "./native-compose-adoption-plan.ts";
import {
  LegacyAdoptionInternalOverrideChangedError,
  readSavedLegacyComposeAdoptionProjection,
  savedLegacyComposeEnvOverrideChanged,
} from "./native-compose-adoption-projection.ts";
import {
  type LegacyComposePublicationRefusal,
  legacyComposePublicationRefusal,
  retainLegacyComposePublicationRefusal,
} from "./native-compose-adoption-publication-diagnostics.ts";
import {
  type LegacyComposeRetainedPlan,
  legacyComposeRetainedOrdered,
  legacyComposeRetainedPlan,
  legacyComposeRetainedReady,
} from "./native-compose-adoption-readiness.ts";
import {
  type AdoptionOperation,
  type Anchor,
  type Artifact,
  type Checkout,
  type EditedArtifact,
  type FileIdentity,
  type Publication,
  type Receipt,
  parseLegacyComposeAdoptionReceipt as receipt,
} from "./native-compose-adoption-receipt.ts";
import { assertLegacyComposeRetainedRoutingState } from "./native-compose-adoption-routing.ts";
import { consumeLegacyComposeRoutingCompletion } from "./native-compose-adoption-routing-execution.ts";
import {
  inspectLegacyComposeContainerStates,
  inspectLegacyComposeJobStates,
  inspectLegacyComposeReadiness,
  inspectLegacyComposeRuntimeConfig,
  type LegacyComposeContainerState,
} from "./native-compose-adoption-runtime.ts";
import { holdSavedLegacyComposeSourceBind } from "./native-compose-adoption-source-bind.ts";
import {
  createNativeComposeProbe,
  nativeComposeProbeFailure,
} from "./native-compose-ownership.ts";
import {
  createNativeComposePrivateMutationLock,
  type HeldDirectory,
  hasCode,
  holdDirectory,
  holdProjectDirectory,
  isDirectoryModeRefusal,
  keys,
  markDirectoryModeRefusal,
  NativeComposeGenerationError,
  privateDirectory,
  privateIgnore,
  readPrivate,
  recheckDirectories,
  sameFile,
  synchronizeDirectories,
  token,
  writeExclusive,
} from "./native-compose-private-state.ts";
import {
  type NativeComposeRouteAttempt,
  type NativeComposeRouteClaims,
  type NativeComposeRouteReference,
  openNativeComposeRouteClaims,
  parseNativeComposeRouteReference,
} from "./native-compose-route-claims.ts";
import {
  NATIVE_CONFIG_INPUT_LIMIT,
  NativeConfigCompilerError,
} from "./native-config-compiler.ts";
import {
  type NativeConfigImportSourceIdentity,
  readNativeConfigImportSourceFile,
  readNativeConfigImportSourceLinkPair,
} from "./native-config-import-inputs.ts";
import { parseImportDocument } from "./native-config-import-parser.ts";
import {
  freezeImportValue,
  mapLegacyNativeBranchStorageAdoption,
  mapLegacyNativeRetainedBasicBuild,
  mapLegacyNativeRetainedFileStorage,
  mapLegacyNativeRetainedRouting,
  mapLegacyNativeRetainedSourceBind,
  mapLegacyNativeStorageAdoption,
} from "./native-config-import-plan.ts";
import {
  type LegacyComposeRoutingIntent,
  legacyFoldedRoutingCandidate,
  mapLegacyComposeRouting,
} from "./native-config-import-routing.ts";
import type { NativeRoutingResolution } from "./native-routing-plan-protocol.ts";
import type { NativeProjectEnvMetadata } from "./project-env-config.ts";

const HASH = /^[a-f0-9]{64}$/;
const STATE_LIMIT = 64 * 1024;
const KIND = "legacy-compose-adopted";
const ROUTING = [
  "PATH",
  "DOCKER_HOST",
  "DOCKER_CONTEXT",
  "DOCKER_CONFIG",
  "DOCKER_TLS_VERIFY",
  "DOCKER_CERT_PATH",
  "DOCKER_API_VERSION",
  "CI",
  "HACK_EXECUTION_MODE",
] as const;
type SavedManifest = {
  readonly adoption_generation_version:
    | 1
    | 3
    | 4
    | 5
    | 6
    | 7
    | 8
    | 9
    | 10
    | 11
    | 12
    | 13
    | 14;
  readonly kind: typeof KIND;
  readonly projectRoot: string;
  readonly id: string;
  readonly binding: unknown;
  readonly runtimeConfig: unknown;
  readonly projectionProof?: unknown;
  readonly fileProof?: unknown;
  readonly routingClaims?: NativeComposeRouteReference;
  readonly routingRoot?: string;
  readonly buildProof?: { readonly source: unknown; readonly images: unknown };
  readonly sourceBindProof?: unknown;
  readonly branchProof?: LegacyComposeBranchProof;
  readonly sourceFiles: {
    readonly config: NativeConfigImportSourceIdentity;
    readonly compose: NativeConfigImportSourceIdentity;
  };
  readonly files: {
    readonly config: Artifact;
    readonly compose: Artifact;
    readonly candidate: Artifact;
  };
};
type Manifest = Omit<SavedManifest, "binding"> & {
  readonly binding: LegacyComposeVerifiedBinding;
};
type PrivateInputs = {
  readonly configText: string;
  readonly composeText: string;
  readonly candidateText: string;
  readonly binding: LegacyComposeVerifiedBinding;
  readonly projectionMetadata?: NativeProjectEnvMetadata;
  /** Private version9 policy; never serialized into a compiler report or receipt label. */
  readonly retainedBuild?: true;
  readonly retainedRouting?: true;
  readonly routingResolution?: NativeRoutingResolution;
  readonly retainedSourceBind?: true;
};
type MutationInputs = PrivateInputs & {
  /** Issued while the journal and mutation lock are held; valid only during this callback. */
  readonly assertFresh: () => Promise<void>;
  /** Synchronous revocation fence for the final spawn boundary. */
  readonly assertActive: () => void;
  readonly retainedPlan: LegacyComposeRetainedPlan;
};

type Code =
  | "E_LEGACY_ADOPTION_STATE"
  | "E_LEGACY_ADOPTION_BUSY"
  | "E_LEGACY_ADOPTION_CHANGED"
  | "E_LEGACY_ADOPTION_UNSUPPORTED"
  | "E_LEGACY_ADOPTION_CANCELLED"
  | "E_LEGACY_ADOPTION_DEADLINE"
  | "E_LEGACY_ADOPTION_LITERAL_ENV"
  | "E_LEGACY_ADOPTION_EDITED"
  | "E_LEGACY_ADOPTION_INTERNAL_OVERRIDE";
/** Fixed diagnostics never retain source values, resource facts, compiler output or abort reasons. */
export class LegacyComposeAdoptedGenerationError extends Error {
  readonly code: Code;
  constructor(code: Code) {
    super(
      {
        E_LEGACY_ADOPTION_STATE:
          "Legacy adoption generation state is invalid, unsafe or changed; values omitted.",
        E_LEGACY_ADOPTION_BUSY:
          "Legacy adoption generation is busy or requires explicit interrupted-lock recovery; values omitted.",
        E_LEGACY_ADOPTION_CHANGED:
          "Legacy adoption source or original resource binding changed; values omitted.",
        E_LEGACY_ADOPTION_UNSUPPORTED:
          "Legacy adoption conversion is unsupported or compiler admission refused; values omitted.",
        E_LEGACY_ADOPTION_CANCELLED:
          "Legacy adoption generation was cancelled; values omitted.",
        E_LEGACY_ADOPTION_DEADLINE:
          "Legacy adoption operation reached its caller deadline before it could finish; values omitted.",
        E_LEGACY_ADOPTION_LITERAL_ENV:
          "Legacy adoption refused: this generation is bound to a .hack/.internal/compose.env.override.yml that holds literal env values written by an earlier Hack version, and publishing it would keep them on disk. Run 'hack config adopt --recover --rollback' to release it. Values omitted.",
        // The active .hack/hack.project.json bytes differ from the published
        // candidate (HACK-2905). It names only what works today; the
        // `--finish` change adds its own way out to this sentence.
        E_LEGACY_ADOPTION_EDITED:
          "This project was converted with hack config adopt and its file changed. Run hack config adopt --rollback to go back; it keeps your edited file in Hack's adoption archive and prints its path.",
        // Hack's internal Compose override, which `hack up` keeps in Hack's
        // home and the saved proof binds, differs from the bound file
        // (HACK-2967). Rollback releases it, so the sentence names rollback
        // in both forms: plain from `active`, `--recover` from a pending one.
        E_LEGACY_ADOPTION_INTERNAL_OVERRIDE:
          "Legacy adoption source changed: Hack's internal Compose override for this project (compose-overrides/<project>/@base.yml in Hack's home) no longer matches the file this adoption bound, so adopted commands refuse. Rollback does not read that file: with the project's containers stopped, run 'hack config adopt --rollback', or 'hack config adopt --recover --rollback' if a switch is pending. Values omitted.",
      }[code]
    );
    this.name = "LegacyComposeAdoptedGenerationError";
    this.code = code;
  }
}
function refuse(code: Code = "E_LEGACY_ADOPTION_STATE"): never {
  throw new LegacyComposeAdoptedGenerationError(code);
}
/** Only the original deadline guards may issue this value-free reason. */
function refuseRoutingProofDeadline(
  stage?: LegacyComposePublicationRefusal["stage"]
): never {
  const error = new LegacyComposeAdoptedGenerationError(
    "E_LEGACY_ADOPTION_DEADLINE"
  );
  if (stage) {
    retainLegacyComposePublicationRefusal(error, {
      stage,
      reason: "proof-deadline",
    });
  }
  throw error;
}
/**
 * Caller-deadline expiry of a retained operation (HACK-1340). Kept apart from
 * E_LEGACY_ADOPTION_CHANGED, which only an observed source or binding drift
 * issues: an unchanged but slow operation must not report drift.
 */
function refuseMutationDeadline(): never {
  refuse("E_LEGACY_ADOPTION_DEADLINE");
}
const deadlineAborts = new WeakSet<AbortSignal>();
function cancelled(signal?: AbortSignal) {
  if (signal?.aborted) {
    refuse(
      deadlineAborts.has(signal)
        ? "E_LEGACY_ADOPTION_DEADLINE"
        : "E_LEGACY_ADOPTION_CANCELLED"
    );
  }
}
/**
 * Default aggregate clock of one store inspection phase (one probe owner) when
 * the caller names neither a phase bound nor a deadline.
 */
export const LEGACY_ADOPTION_PROBE_PHASE_DEFAULT_MS = 15_000;
/** Largest aggregate clock one probe owner accepts. */
export const LEGACY_ADOPTION_PROBE_PHASE_MAX_MS = 60_000;

/**
 * Phase budget of a store opened with a caller deadline (HACK-1458): each new
 * inspection phase gets the caller's remaining time, capped by the explicit
 * phase bound (if any) and {@link LEGACY_ADOPTION_PROBE_PHASE_MAX_MS}. Without a
 * deadline the explicit bound passes through unchanged (undefined keeps each
 * owner's own default). An expired deadline refuses as
 * `E_LEGACY_ADOPTION_DEADLINE` before another probe starts.
 */
export function legacyAdoptionProbePhaseMs(opts: {
  readonly timeoutMs?: number;
  readonly deadline?: number;
  readonly now: number;
}): number | undefined {
  if (opts.deadline === undefined) {
    return opts.timeoutMs;
  }
  const remaining = Math.floor(opts.deadline - opts.now);
  if (remaining <= 0) {
    refuse("E_LEGACY_ADOPTION_DEADLINE");
  }
  return Math.min(
    opts.timeoutMs ?? LEGACY_ADOPTION_PROBE_PHASE_MAX_MS,
    LEGACY_ADOPTION_PROBE_PHASE_MAX_MS,
    remaining
  );
}

/**
 * The one clock of a routed publication or rollback: from its first read to its
 * last routing proof. Each runs many inspection phases under that clock (every
 * owner recheck inside the proof is a phase of its own), so a caller that names
 * no bound gets the largest phase clock, not the default of a single phase.
 * With the single-phase default, `hack config adopt --rollback` of a routed
 * project ran out of time on a real engine with nothing changed (HACK-2967).
 */
function routingProofBudgetMs(ctx: Context): number {
  return Math.min(
    ctx.timeoutMs ?? LEGACY_ADOPTION_PROBE_PHASE_MAX_MS,
    LEGACY_ADOPTION_PROBE_PHASE_MAX_MS
  );
}

/**
 * A known probe timeout stays a timeout even without an aggregate deadline.
 * With a caller deadline, an unclassified failure after expiry also reports
 * deadline rather than invalid state (HACK-1458, HACK-1810).
 */
function deadlineExpiry(error: unknown, deadline?: number): boolean {
  return (
    nativeComposeProbeFailure(error) === "timeout" ||
    (error instanceof LegacyComposeAdoptionBindingError &&
      error.code === "E_LEGACY_COMPOSE_BINDING_TIMEOUT") ||
    (deadline !== undefined && Date.now() >= deadline)
  );
}

function acceptedDeadline(value: unknown): boolean {
  return value === undefined || Number.isFinite(value);
}

function translate(
  error: unknown,
  signal?: AbortSignal,
  deadline?: number
): never {
  try {
    cancelled(signal);
    if (error instanceof LegacyComposeAdoptedGenerationError) {
      throw error;
    }
    if (
      error instanceof NativeComposeGenerationError &&
      error.code === "E_NATIVE_COMPOSE_BUSY"
    ) {
      refuse("E_LEGACY_ADOPTION_BUSY");
    }
    const modeRefusal = isDirectoryModeRefusal(error);
    const translated = new LegacyComposeAdoptedGenerationError(
      !modeRefusal && deadlineExpiry(error, deadline)
        ? "E_LEGACY_ADOPTION_DEADLINE"
        : "E_LEGACY_ADOPTION_STATE"
    );
    if (modeRefusal) {
      // Keep the folder and the chmod that fixes it.
      translated.message = error.message;
      markDirectoryModeRefusal(translated);
    }
    const diagnostic = legacyComposeOrderedRefusal(error);
    if (diagnostic) {
      attachLegacyComposeOrderedRefusal(translated, diagnostic);
    }
    throw translated;
  } catch (translated: unknown) {
    const diagnostic = legacyComposePublicationRefusal(error);
    if (diagnostic) {
      retainLegacyComposePublicationRefusal(translated, diagnostic);
    }
    throw translated;
  }
}

/** Read only known owners' closed codes, never arbitrary error properties or text. */
function recordPublicationRefusal(
  error: unknown,
  stage: LegacyComposePublicationRefusal["stage"]
): void {
  try {
    if (legacyComposePublicationRefusal(error)) {
      return;
    }
    let reason: LegacyComposePublicationRefusal["reason"] = "unclassified";
    const code: unknown =
      typeof error === "object" && error !== null
        ? Object.getOwnPropertyDescriptor(error, "code")?.value
        : undefined;
    if (error instanceof LegacyComposeAdoptedGenerationError) {
      switch (code) {
        case "E_LEGACY_ADOPTION_STATE":
          reason = "legacy-state";
          break;
        case "E_LEGACY_ADOPTION_BUSY":
          reason = "legacy-busy";
          break;
        case "E_LEGACY_ADOPTION_CHANGED":
        case "E_LEGACY_ADOPTION_EDITED":
        case "E_LEGACY_ADOPTION_INTERNAL_OVERRIDE":
          reason = "legacy-changed";
          break;
        case "E_LEGACY_ADOPTION_UNSUPPORTED":
          reason = "legacy-unsupported";
          break;
        case "E_LEGACY_ADOPTION_CANCELLED":
          reason = "legacy-cancelled";
          break;
        case "E_LEGACY_ADOPTION_DEADLINE":
          reason = "proof-deadline";
          break;
        case "E_LEGACY_ADOPTION_LITERAL_ENV":
          reason = "literal-env-override";
          break;
        default:
          break;
      }
    } else if (error instanceof NativeComposeGenerationError) {
      switch (code) {
        case "E_NATIVE_COMPOSE_STATE":
          reason = "private-state";
          break;
        case "E_NATIVE_COMPOSE_BUSY":
          reason = "private-busy";
          break;
        case "E_NATIVE_COMPOSE_UNCERTAIN":
          reason = "private-uncertain";
          break;
        case "E_NATIVE_COMPOSE_STALE":
          reason = "private-stale";
          break;
        default:
          break;
      }
    } else if (error instanceof NativeConfigCompilerError) {
      reason = "compiler-transport";
    }
    retainLegacyComposePublicationRefusal(error, { stage, reason });
  } catch {
    // Classification is optional and must not replace the original rejection.
  }
}
function hash(text: string) {
  return createHash("sha256").update(text).digest("hex");
}
function route() {
  return JSON.stringify(ROUTING.map((key) => process.env[key]));
}
function fileIdentity(info: Stats): FileIdentity {
  return { dev: info.dev, ino: info.ino };
}
function identity(
  value: unknown
): value is FileIdentity & Record<string, unknown> {
  return (
    isRecord(value) &&
    Number.isSafeInteger(value.dev) &&
    Number.isSafeInteger(value.ino) &&
    Number(value.dev) >= 0 &&
    Number(value.ino) > 0
  );
}
function artifact(value: unknown): value is Artifact {
  return (
    identity(value) &&
    keys(value, "dev,hash,ino") &&
    typeof value.hash === "string" &&
    HASH.test(value.hash)
  );
}
function sourceFileIdentity(
  value: unknown
): value is NativeConfigImportSourceIdentity {
  return (
    identity(value) &&
    keys(value, "ctimeMs,dev,ino,mode,mtimeMs,nlink,size,uid") &&
    typeof value.mode === "number" &&
    Number.isSafeInteger(value.mode) &&
    value.nlink === 1 &&
    typeof value.size === "number" &&
    Number.isSafeInteger(value.size) &&
    value.size >= 0 &&
    value.size <= NATIVE_CONFIG_INPUT_LIMIT &&
    typeof value.mtimeMs === "number" &&
    Number.isFinite(value.mtimeMs) &&
    typeof value.ctimeMs === "number" &&
    Number.isFinite(value.ctimeMs) &&
    value.uid === process.getuid?.()
  );
}
function manifestFieldKeys(value: Record<string, unknown>) {
  if (value.adoption_generation_version === 8) {
    return "adoption_generation_version,binding,fileProof,files,id,kind,projectRoot,runtimeConfig,sourceFiles";
  }
  if (value.adoption_generation_version === 14) {
    return "adoption_generation_version,binding,files,id,kind,projectRoot,projectionProof,routingClaims,routingRoot,runtimeConfig,sourceFiles";
  }
  if (value.adoption_generation_version === 13) {
    return "adoption_generation_version,binding,branchProof,files,id,kind,projectRoot,runtimeConfig,sourceFiles";
  }
  if (value.adoption_generation_version === 12) {
    return "adoption_generation_version,binding,files,id,kind,projectRoot,runtimeConfig,sourceBindProof,sourceFiles";
  }
  if (value.adoption_generation_version === 9) {
    return "adoption_generation_version,binding,buildProof,files,id,kind,projectRoot,runtimeConfig,sourceFiles";
  }
  const projected =
    (value.adoption_generation_version === 5 &&
      Object.hasOwn(value, "projectionProof")) ||
    value.adoption_generation_version === 3 ||
    value.adoption_generation_version === 4;
  return projected
    ? "adoption_generation_version,binding,files,id,kind,projectRoot,projectionProof,runtimeConfig,sourceFiles"
    : "adoption_generation_version,binding,files,id,kind,projectRoot,runtimeConfig,sourceFiles";
}
function manifest(value: unknown, root: string, id: string): SavedManifest {
  if (
    !(
      isRecord(value) &&
      keys(value, manifestFieldKeys(value)) &&
      (value.adoption_generation_version === 1 ||
        (value.adoption_generation_version === 14 &&
          isRecord(value.projectionProof) &&
          value.projectionProof.projection_version === 3 &&
          isRecord(value.routingClaims) &&
          typeof value.routingRoot === "string" &&
          resolve(value.routingRoot) === value.routingRoot) ||
        (value.adoption_generation_version === 13 &&
          legacyComposeBranchProof(value.branchProof)) ||
        (value.adoption_generation_version === 12 &&
          isRecord(value.sourceBindProof)) ||
        value.adoption_generation_version === 7 ||
        value.adoption_generation_version === 6 ||
        (value.adoption_generation_version === 9 &&
          isRecord(value.buildProof) &&
          keys(value.buildProof, "images,source") &&
          isRecord(value.buildProof.source) &&
          Array.isArray(value.buildProof.images)) ||
        value.adoption_generation_version === 11 ||
        value.adoption_generation_version === 10 ||
        value.adoption_generation_version === 8 ||
        (value.adoption_generation_version === 5 &&
          (!Object.hasOwn(value, "projectionProof") ||
            (isRecord(value.projectionProof) &&
              (value.projectionProof.projection_version === 1 ||
                value.projectionProof.projection_version === 2)))) ||
        ((value.adoption_generation_version === 3 ||
          value.adoption_generation_version === 4) &&
          isRecord(value.projectionProof) &&
          value.projectionProof.projection_version ===
            (value.adoption_generation_version === 4 ? 2 : 1))) &&
      value.kind === KIND &&
      value.id === id &&
      value.projectRoot === root &&
      isRecord(value.binding) &&
      isRecord(value.sourceFiles) &&
      sourceFileIdentity(value.sourceFiles.config) &&
      sourceFileIdentity(value.sourceFiles.compose) &&
      isRecord(value.files) &&
      keys(value.files, "candidate,compose,config") &&
      artifact(value.files.config) &&
      artifact(value.files.compose) &&
      artifact(value.files.candidate)
    )
  ) {
    refuse();
  }
  return {
    adoption_generation_version: value.adoption_generation_version,
    kind: KIND,
    projectRoot: root,
    id,
    binding: value.binding,
    ...(value.adoption_generation_version === 13 &&
    legacyComposeBranchProof(value.branchProof)
      ? { branchProof: value.branchProof }
      : {}),
    runtimeConfig: value.runtimeConfig,
    ...(value.adoption_generation_version === 8
      ? { fileProof: value.fileProof }
      : {}),
    ...(value.adoption_generation_version === 14
      ? {
          routingClaims: parseNativeComposeRouteReference(value.routingClaims),
          routingRoot: String(value.routingRoot),
        }
      : {}),
    ...(value.adoption_generation_version === 12
      ? { sourceBindProof: value.sourceBindProof }
      : {}),
    ...(value.adoption_generation_version === 9 && isRecord(value.buildProof)
      ? {
          buildProof: {
            source: value.buildProof.source,
            images: value.buildProof.images,
          },
        }
      : {}),
    ...((value.adoption_generation_version === 5 &&
      Object.hasOwn(value, "projectionProof")) ||
    value.adoption_generation_version === 3 ||
    value.adoption_generation_version === 4 ||
    value.adoption_generation_version === 14
      ? { projectionProof: value.projectionProof }
      : {}),
    sourceFiles: {
      config: value.sourceFiles.config,
      compose: value.sourceFiles.compose,
    },
    files: {
      config: value.files.config,
      compose: value.files.compose,
      candidate: value.files.candidate,
    },
  };
}
function privateResult<T extends Record<string, unknown>>(
  value: T
): Readonly<T> {
  for (const entry of Object.values(value)) {
    freezeImportValue(entry);
  }
  for (const key of Object.keys(value)) {
    Object.defineProperty(value, key, { enumerable: false });
  }
  return Object.freeze(value);
}
async function json(path: string) {
  const read = await readPrivate(path, STATE_LIMIT);
  const parsed = parseImportDocument({ text: read.text, document: "config" });
  if (!parsed.value) {
    refuse();
  }
  return { ...read, value: parsed.value };
}
async function readArtifact(
  path: string,
  expected: Artifact,
  limit = NATIVE_CONFIG_INPUT_LIMIT
) {
  const read = await readPrivate(path, limit);
  if (!sameFile(read.info, expected) || hash(read.text) !== expected.hash) {
    refuse();
  }
  return read.text;
}
async function writeArtifact(path: string, text: string): Promise<Artifact> {
  if (!text.length || Buffer.byteLength(text) > NATIVE_CONFIG_INPUT_LIMIT) {
    refuse();
  }
  const info = await writeExclusive(path, text);
  return { ...fileIdentity(info), hash: hash(text) };
}

/** A distinct private generation claim; it never makes original legacy resources native nonce-owned. */
export type LegacyComposeAdoptedGeneration = {
  readonly report: {
    readonly adoption_generation_version: Manifest["adoption_generation_version"];
    readonly owner: "legacy-compose";
    readonly status: "prepared" | "active";
    readonly containers: number;
    readonly volumes: number;
  };
};
/** HACK-2905: where rollback kept a changed `.hack/hack.project.json`, if any. */
export type LegacyComposeRollbackResult = {
  readonly archivedEdit: string | null;
};
export type LegacyComposeAdoptedGenerationStore = {
  /** Self-acquires source and the existing binding; callers cannot supply resource names or identity claims. */
  readonly prepare: (opts?: {
    readonly binary?: string;
  }) => Promise<LegacyComposeAdoptedGeneration>;
  readonly loadPrepared: (opts?: {
    readonly recoverOperation?: boolean;
  }) => Promise<LegacyComposeAdoptedGeneration | null>;
  readonly loadActive: (opts?: {
    readonly recoverOperation?: boolean;
  }) => Promise<LegacyComposeAdoptedGeneration | null>;
  /** Explicit owned stopped transition; journal commits before moving any selected authored input. */
  readonly publish: (opts: {
    readonly generation: LegacyComposeAdoptedGeneration;
    readonly binary?: string;
  }) => Promise<void>;
  /**
   * Restores the held originals. A changed active candidate is archived, not
   * refused; the result names its private archive path (never its contents).
   */
  readonly rollback: () => Promise<LegacyComposeRollbackResult>;
  /**
   * Read-only, lock-free hint for a refusal message: true when a `switching`
   * publication's bound env override was moved or changed since preparation
   * while its other generated inputs still match, so completing the switch
   * refuses and only `--recover --rollback` releases it (HACK-1437).
   */
  readonly pendingSwitchEnvOverrideChanged: () => Promise<boolean>;
  /** Explicit repair after lock recovery; incomplete source/resource ownership refuses rather than overwriting edits. */
  readonly repairPublication: (opts: {
    readonly action: "complete" | "rollback";
    readonly binary?: string;
  }) => Promise<LegacyComposeRollbackResult>;
  /** Private exact original source/candidate/binding; neither lease nor preparation performs engine effects. */
  readonly withLease: <T>(opts: {
    readonly generation: LegacyComposeAdoptedGeneration;
    readonly run: (input: Readonly<PrivateInputs>) => Promise<T>;
    /** Saved observation only; exec and mutations always reacquire current material. */
    readonly material?: "verify" | "saved";
  }) => Promise<T>;
  /** Journal retained-container effects before spawning. Failed or uncertain completion fences ordinary replay. */
  readonly withMutation: (opts: {
    readonly generation: LegacyComposeAdoptedGeneration;
    readonly operation: AdoptionOperation;
    readonly services: readonly string[];
    readonly binary?: string;
    readonly recover?: boolean;
    readonly deadline?: number;
    readonly run: (
      input: Readonly<MutationInputs>
    ) => Promise<LegacyComposeRetainedOutcome>;
  }) => Promise<number>;
  /** Explicit stop of all verified originals before publication; partial completion requires explicit recovery. */
  readonly withPreparationStop: (opts: {
    readonly generation: LegacyComposeAdoptedGeneration;
    readonly binary?: string;
    readonly recover?: boolean;
    readonly deadline?: number;
    readonly run: (
      input: Readonly<MutationInputs>
    ) => Promise<LegacyComposeRetainedOutcome>;
  }) => Promise<number>;
  readonly recoverInterruptedLock: () => Promise<void>;
  readonly close: () => Promise<void>;
};

type Context = {
  readonly root: string;
  readonly routingRoot: string;
  readonly checkout: Checkout;
  readonly directories: HeldDirectory[];
  readonly stateRoot: string;
  readonly generationsRoot: string;
  readonly receiptPath: string;
  readonly signal?: AbortSignal;
  readonly timeoutMs?: number;
  readonly requestedBranch?: string;
  readonly check: () => Promise<void>;
  /** Shared by bounded/transaction contexts; only authenticated saved v12 reads install a lease. */
  readonly sourceBind: {
    current?: {
      readonly generation: Anchor;
      readonly lease: Awaited<
        ReturnType<typeof holdSavedLegacyComposeSourceBind>
      >;
    };
  };
  readonly receiptSnapshots: WeakMap<
    Receipt,
    { readonly info: Stats; readonly text: string }
  >;
};
type RetainedRouteObservation = {
  readonly binding: LegacyComposeVerifiedBinding;
  readonly runtimeConfig: unknown;
  readonly assertActive: () => void;
  readonly assertManifest: (meta: SavedManifest) => void;
};
// Only the private read-only routing proof issues this context. Revoked entries
// remain in the WeakMap so a late continuation refuses instead of reacquiring.
const retainedRouteObservations = new WeakMap<
  Context,
  RetainedRouteObservation
>();
function savedRetainedFileContainers(
  meta: SavedManifest
): readonly { readonly id: string; readonly service: string }[] {
  if (!(isRecord(meta.binding) && Array.isArray(meta.binding.containers))) {
    refuse();
  }
  return meta.binding.containers.map((value: unknown) => {
    if (
      !(
        isRecord(value) &&
        keys(value, "id,name,service") &&
        typeof value.id === "string" &&
        typeof value.name === "string" &&
        typeof value.service === "string"
      )
    ) {
      refuse();
    }
    return { id: value.id, service: value.service };
  });
}
function savedRetainedFileProof(
  meta: SavedManifest,
  candidate: unknown
): LegacyComposeRetainedFileProof {
  return readLegacyComposeRetainedFileProof({
    proof: meta.fileProof,
    candidate,
    containers: savedRetainedFileContainers(meta),
  });
}
async function verifyRetainedFileMaterial(opts: {
  readonly ctx: Context;
  readonly candidate: unknown;
  readonly intent: LegacyComposeStorageIntent;
  readonly binding: LegacyComposeVerifiedBinding;
  readonly proof: LegacyComposeRetainedFileProof;
}): Promise<void> {
  const { ctx, candidate, intent, binding, proof } = opts;
  const states = await inspectLegacyComposeContainerStates({
    binding,
    signal: ctx.signal,
    timeoutMs: ctx.timeoutMs,
  });
  const materialProbe = createNativeComposeProbe({
    signal: ctx.signal,
    timeoutMs: ctx.timeoutMs,
  });
  await observeLegacyComposeRetainedFileProof({
    projectRoot: ctx.root,
    candidate,
    containers: binding.containers.map((container) => ({
      ...container,
      running:
        states.find((state) => state.id === container.id)?.running === true,
    })),
    saved: proof,
    signal: ctx.signal,
    probe: async (args) => {
      await ctx.check();
      const output = await materialProbe(args);
      await ctx.check();
      return output;
    },
  });
  if (
    JSON.stringify(
      await inspectLegacyComposeRetainedFileResources({
        root: ctx.root,
        intent,
        candidate,
        signal: ctx.signal,
        timeoutMs: ctx.timeoutMs,
      })
    ) !== JSON.stringify(binding)
  ) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
}
async function assertRetainedBuildSource(opts: {
  readonly ctx: Context;
  readonly meta: SavedManifest;
  readonly configText: string;
  readonly composeText: string;
}) {
  if (opts.meta.adoption_generation_version !== 9) {
    return;
  }
  if (!opts.meta.buildProof) {
    refuse();
  }
  await assertSavedLegacyComposeBuildSource({
    projectRoot: opts.ctx.root,
    configText: opts.configText,
    composeText: opts.composeText,
    proof: opts.meta.buildProof.source,
    signal: opts.ctx.signal,
    checkOwner: opts.ctx.check,
  });
}
function requireRetainedGenerationVersion(
  meta: SavedManifest,
  retainedPlan: LegacyComposeRetainedPlan,
  candidate: unknown
): void {
  if (
    (retainedPlan.requiresV7 === true) !==
      (meta.adoption_generation_version === 7) ||
    (!retainedPlan.requiresV7 &&
      retainedPlan.requiresV5 !==
        (meta.adoption_generation_version === 5 ||
          meta.adoption_generation_version === 10)) ||
    (meta.adoption_generation_version === 13 &&
      (retainedPlan.requiresV5 || retainedPlan.requiresV7)) ||
    (retainedPlan.requiresV7 &&
      (!isRecord(meta.binding) ||
        meta.binding.binding_version !== 1 ||
        meta.projectionProof !== undefined ||
        !legacyComposeAdoptionCandidateSupported(candidate)))
  ) {
    refuse();
  }
}
async function requireSelectedTopologyOwner(opts: {
  readonly ctx: Context;
  readonly selected: Anchor;
  readonly meta: SavedManifest;
  readonly custom: boolean;
  readonly plural: boolean;
  readonly requiresV5: boolean;
  readonly branch: boolean;
  readonly fileFamily: boolean;
  readonly preparing: boolean;
}) {
  const { ctx, selected, meta, custom, plural, requiresV5, preparing, branch } =
    opts;
  if (!isRecord(meta.binding)) {
    refuse();
  }
  const bridgeOnly = custom && !requiresV5;
  const healthOnly = !(custom || plural) && requiresV5;
  const bridgeAndHealth = custom && requiresV5;
  if (
    (meta.adoption_generation_version === 6) !== bridgeOnly ||
    (meta.adoption_generation_version === 11) !== plural ||
    (meta.adoption_generation_version === 5) !== healthOnly ||
    (meta.adoption_generation_version === 10) !== bridgeAndHealth ||
    (meta.adoption_generation_version === 8) !== opts.fileFamily ||
    (opts.fileFamily &&
      (custom ||
        plural ||
        requiresV5 ||
        branch ||
        meta.binding.binding_version !== 1 ||
        meta.projectionProof !== undefined)) ||
    (meta.adoption_generation_version === 13) !== branch ||
    (branch &&
      (custom ||
        plural ||
        requiresV5 ||
        meta.binding.binding_version !== 13)) ||
    (!branch && meta.binding.binding_version === 13) ||
    (plural && requiresV5) ||
    (custom && plural) ||
    (custom &&
      (meta.binding.binding_version !== 3 ||
        meta.projectionProof !== undefined)) ||
    (plural &&
      (meta.binding.binding_version !== 5 ||
        meta.projectionProof !== undefined)) ||
    (!custom &&
      (meta.binding.binding_version === 3 ||
        meta.binding.binding_version === 4)) ||
    (meta.adoption_generation_version === 9 &&
      (meta.binding.binding_version !== 1 ||
        meta.projectionProof !== undefined ||
        requiresV5)) ||
    (!plural &&
      (meta.binding.binding_version === 5 ||
        meta.binding.binding_version === 6)) ||
    (meta.adoption_generation_version === 14) !==
      (meta.binding.binding_version === 14) ||
    (meta.adoption_generation_version === 14 &&
      (custom ||
        plural ||
        requiresV5 ||
        !meta.routingClaims ||
        meta.routingClaims.generationIdentity !== selected.id)) ||
    (meta.adoption_generation_version === 12) !==
      (meta.binding.binding_version === 12) ||
    (meta.adoption_generation_version === 12 &&
      (meta.projectionProof !== undefined || custom || plural || requiresV5))
  ) {
    refuse();
  }
  if (preparing) {
    return;
  }
  const state = await publicationState(ctx);
  if (
    (state.adoption_receipt_version === 6) !== bridgeOnly ||
    (state.adoption_receipt_version === 11) !== plural ||
    (state.adoption_receipt_version === 5) !== healthOnly ||
    (state.adoption_receipt_version === 10) !== bridgeAndHealth ||
    (state.adoption_receipt_version === 8) !== opts.fileFamily ||
    (state.adoption_receipt_version === 13) !== branch ||
    (state.adoption_receipt_version === 9) !==
      (meta.adoption_generation_version === 9) ||
    (state.adoption_receipt_version === 14) !==
      (meta.adoption_generation_version === 14) ||
    (state.adoption_receipt_version === 12) !==
      (meta.adoption_generation_version === 12) ||
    JSON.stringify(state.prepared) !== JSON.stringify(selected)
  ) {
    refuse();
  }
}
/**
 * The saved candidate bytes equal the current mapping. A retained-routing
 * generation prepared before HACK-2854 saved the folded routing shape instead;
 * both resolve to the same origins, so either exact form matches.
 */
function savedCandidateMatches(opts: {
  readonly candidateText: string;
  readonly preparedCandidate: Readonly<Record<string, unknown>>;
  readonly routing: boolean;
}): boolean {
  if (opts.candidateText === JSON.stringify(opts.preparedCandidate)) {
    return true;
  }
  const folded = opts.routing
    ? legacyFoldedRoutingCandidate(opts.preparedCandidate)
    : undefined;
  return folded !== undefined && opts.candidateText === JSON.stringify(folded);
}
function retainedRoutingIntent(input: {
  readonly configText: string;
  readonly composeText: string;
}): LegacyComposeRoutingIntent {
  const mapped = mapLegacyComposeRouting({
    config: parseImportDocument({ text: input.configText, document: "config" })
      .value,
    compose: parseImportDocument({
      text: input.composeText,
      document: "compose",
    }).value,
  });
  return mapped?.intent ?? refuse();
}
function openRetainedRoutingClaims(
  ctx: Context,
  generation: string,
  binding: LegacyComposeVerifiedBinding
): Promise<NativeComposeRouteClaims> {
  if (binding.binding_version !== 14) {
    refuse();
  }
  return openNativeComposeRouteClaims({
    root: ctx.routingRoot,
    binding: {
      engineId: binding.engineId,
      proxyId: binding.routing.ingress.proxyId,
      networkId: binding.routing.ingress.networkId,
    },
    owner: { composeProject: binding.composeProject, ownerToken: generation },
  });
}
function requireRetainedClaimContext(opts: {
  readonly inputs: PrivateInputs;
  readonly generation: string;
  readonly claim: Parameters<
    Parameters<NativeComposeRouteClaims["release"]>[0]["assertAbsent"]
  >[0];
  readonly handoff?: true;
}): void {
  const binding = opts.inputs.binding;
  const names = retainedRoutingIntent(opts.inputs)
    .routes.flatMap((route) =>
      route.origins.map((origin) => new URL(origin).hostname)
    )
    .sort();
  if (
    binding.binding_version !== 14 ||
    (opts.handoff
      ? opts.claim.hostnames.some((hostname) => !names.includes(hostname))
      : JSON.stringify([...opts.claim.hostnames].sort()) !==
        JSON.stringify(names)) ||
    opts.claim.binding.engineId !== binding.engineId ||
    opts.claim.binding.proxyId !== binding.routing.ingress.proxyId ||
    opts.claim.binding.networkId !== binding.routing.ingress.networkId ||
    opts.claim.owner.composeProject !== binding.composeProject ||
    opts.claim.owner.ownerToken !== opts.generation
  ) {
    refuse();
  }
}
type LoadedInputs = Awaited<ReturnType<typeof readInputs>>;
/**
 * A read that takes its Docker facts from `observed` and still reads source,
 * receipt and claim authority from disk. `observed` is a complete read this
 * process finished under the same lock, with nothing since but read-only
 * admission, Hack's own claim write or its private receipt commit: none of
 * them changes a Docker fact, the saved manifest or the runtime configuration.
 * It never replaces the read nearest an effect.
 */
async function readWithObservation<T>(
  ctx: Context,
  observed: {
    readonly binding: LegacyComposeVerifiedBinding;
    readonly runtimeConfig: unknown;
    readonly manifestText: string;
  },
  read: (current: Context) => Promise<T>
): Promise<T> {
  if (retainedRouteObservations.has(ctx)) {
    refuse();
  }
  // A context copy must not snapshot the caller's remaining proof budget.
  const current: Context = {
    ...ctx,
    get timeoutMs() {
      return ctx.timeoutMs;
    },
  };
  let active = true;
  const assertActive = () => {
    cancelled(current.signal);
    if (!active) {
      refuse();
    }
  };
  retainedRouteObservations.set(current, {
    binding: observed.binding,
    runtimeConfig: observed.runtimeConfig,
    assertActive,
    assertManifest: (meta) => {
      assertActive();
      if (JSON.stringify(meta) !== observed.manifestText) {
        refuse();
      }
    },
  });
  try {
    return await read(current);
  } finally {
    active = false;
  }
}
function observationOf(loaded: LoadedInputs) {
  return {
    binding: loaded.inputs.binding,
    runtimeConfig: loaded.manifest.runtimeConfig,
    manifestText: JSON.stringify(loaded.manifest),
  };
}
/**
 * The Docker facts a routed generation was saved with, for the lock-free load
 * only. Its text is pinned by the receipt and equals a fresh observation or
 * the next locked read refuses. Only the fields that load uses are narrowed.
 */
function savedRoutedBinding(value: unknown): LegacyComposeVerifiedBinding {
  if (
    !(
      isRecord(value) &&
      value.binding_version === 14 &&
      typeof value.engineId === "string" &&
      typeof value.composeProject === "string" &&
      Array.isArray(value.containers) &&
      Array.isArray(value.volumes) &&
      isRecord(value.routing) &&
      isRecord(value.routing.ingress) &&
      typeof value.routing.ingress.proxyId === "string" &&
      typeof value.routing.ingress.networkId === "string"
    )
  ) {
    refuse();
  }
  return value as unknown as LegacyComposeVerifiedBinding;
}
/**
 * The lock-free load of a routed generation: saved files, the receipt and the
 * route claims, with the Docker facts the generation was saved with. Every
 * caller then takes the lock, and its first read there is a complete fresh one
 * before anything is written or run (HACK-2986). Other families keep the full
 * read.
 */
async function loadSavedActive(ctx: Context, selected: Anchor) {
  const saved = await json(
    join(ctx.generationsRoot, selected.id, "manifest.json")
  );
  if (
    !sameFile(saved.info, selected.manifest) ||
    hash(saved.text) !== selected.manifest.hash
  ) {
    refuse();
  }
  const meta = manifest(saved.value, ctx.root, selected.id);
  if (meta.adoption_generation_version !== 14) {
    return await readInputs(ctx, selected, false, "saved");
  }
  return await readWithObservation(
    ctx,
    {
      binding: savedRoutedBinding(meta.binding),
      runtimeConfig: meta.runtimeConfig,
      manifestText: JSON.stringify(meta),
    },
    async (current) => await readInputs(current, selected, false, "saved")
  );
}
async function assertRetainedRouteState(
  ctx: Context,
  loaded: Awaited<ReturnType<typeof readInputs>>,
  phase: "active" | "stopped",
  deadline: number,
  assertOwner: (
    current: Context
  ) => Promise<Awaited<ReturnType<typeof readInputs>>>,
  entryObserved = false,
  refusalStage?: LegacyComposePublicationRefusal["stage"]
): Promise<Awaited<ReturnType<typeof readInputs>>> {
  const binding = loaded.inputs.binding;
  if (binding.binding_version !== 14 || retainedRouteObservations.has(ctx)) {
    refuse();
  }
  // The caller just completed this full resource proof. Only read-only admission,
  // an uncommitted receipt staging write, or Hack's own private receipt commit
  // and route claim release (rollback, which hands over the previous proof's
  // exit observation) may intervene: none of them changes a Docker fact, the
  // saved manifest or the runtime configuration, which is all an observation
  // carries. Scoped observations recheck source/receipt/claim authority from
  // disk; exit still performs a full fresh binding.
  const first = entryObserved ? loaded : await assertOwner(ctx);
  if (
    first.manifest.id !== loaded.manifest.id ||
    JSON.stringify(first.inputs.binding) !== JSON.stringify(binding)
  ) {
    refuse();
  }
  const observedManifest = JSON.stringify(first.manifest);
  // A context copy must not snapshot the caller's remaining proof budget.
  const current: Context = {
    ...ctx,
    get timeoutMs() {
      return ctx.timeoutMs;
    },
  };
  let active = true;
  const assertActive = () => {
    cancelled(current.signal);
    if (!(active && Number.isFinite(deadline))) {
      refuse();
    }
    if (Date.now() >= deadline) {
      refuseRoutingProofDeadline(refusalStage);
    }
  };
  retainedRouteObservations.set(current, {
    binding: first.inputs.binding,
    runtimeConfig: first.manifest.runtimeConfig,
    assertActive,
    assertManifest: (meta) => {
      assertActive();
      if (JSON.stringify(meta) !== observedManifest) {
        refuse();
      }
    },
  });
  try {
    if (entryObserved) {
      await assertOwner(current);
      assertActive();
    }
    await assertLegacyComposeRetainedRoutingState({
      binding,
      routing: retainedRoutingIntent(loaded.inputs),
      proof: binding.routing,
      phase,
      signal: current.signal,
      timeoutMs: current.timeoutMs,
      deadline,
      assertOwner: async () => {
        assertActive();
        await assertOwner(current);
        assertActive();
      },
    });
  } finally {
    active = false;
  }
  // The original context performs a complete fresh binding/runtime proof again,
  // including foreign resources, final volumes and inventories, before success.
  // It is this proof's last read, directly before the caller's commit or
  // release, and the observation a directly following proof may enter with.
  return await assertOwner(ctx);
}
function selectedMapper(routing: boolean, basic: boolean) {
  if (routing) {
    return mapLegacyNativeRetainedRouting;
  }
  if (basic) {
    return mapLegacyNativeRetainedBasicBuild;
  }
  return mapLegacyNativeStorageAdoption;
}
function selectedPlanner(routing: boolean, basic: boolean) {
  if (routing) {
    return planLegacyComposeRetainedRoutingAdoption;
  }
  if (basic) {
    return planLegacyComposeRetainedBasicBuildAdoption;
  }
  return planLegacyComposeAdoption;
}
/**
 * The saved projection read. A changed internal override keeps its own code
 * and sentence; every other refusal stays the projection's value-free error.
 */
async function readSavedProjection(
  opts: Parameters<typeof readSavedLegacyComposeAdoptionProjection>[0]
) {
  try {
    return await readSavedLegacyComposeAdoptionProjection(opts);
  } catch (error: unknown) {
    if (error instanceof LegacyAdoptionInternalOverrideChangedError) {
      refuse("E_LEGACY_ADOPTION_INTERNAL_OVERRIDE");
    }
    throw error;
  }
}
/**
 * `envOverride: "released"` is rollback's read only: rollback never reads,
 * executes, rewrites or removes the generated env override, so it neither
 * reads nor requires it; every other saved proof stays exact (HACK-1437).
 */
async function readInputs(
  ctx: Context,
  selected: Anchor,
  preparing = false,
  material: "verify" | "saved" = "verify",
  envOverride: "bound" | "released" = "bound"
): Promise<{
  readonly manifest: Manifest;
  readonly literalEnvOverride: boolean;
  readonly inputs: Readonly<PrivateInputs>;
}> {
  const observation = retainedRouteObservations.get(ctx);
  observation?.assertActive();
  await ctx.check();
  const generationRoot = join(ctx.generationsRoot, selected.id);
  const held = await holdDirectory(generationRoot, true);
  let sourceBindLease:
    | Awaited<ReturnType<typeof holdSavedLegacyComposeSourceBind>>
    | undefined;
  try {
    const saved = await json(join(generationRoot, "manifest.json"));
    if (
      !sameFile(saved.info, selected.manifest) ||
      hash(saved.text) !== selected.manifest.hash
    ) {
      refuse();
    }
    const meta = manifest(saved.value, ctx.root, selected.id);
    observation?.assertManifest(meta);
    if (
      ctx.requestedBranch !== undefined &&
      meta.adoption_generation_version !== 13
    ) {
      refuse();
    }
    const configText = await readArtifact(
      join(generationRoot, "legacy-config.json"),
      meta.files.config
    );
    const composeText = await readArtifact(
      join(generationRoot, "legacy-compose.yml"),
      meta.files.compose
    );
    const candidateText = await readArtifact(
      join(generationRoot, "candidate.json"),
      meta.files.candidate
    );
    const fileFamily = meta.adoption_generation_version === 8;
    const basic = meta.adoption_generation_version === 9;
    const routing = meta.adoption_generation_version === 14;
    if (routing && meta.routingRoot !== ctx.routingRoot) {
      refuse();
    }
    const sourceBind = meta.adoption_generation_version === 12;
    const selectedBranch =
      meta.adoption_generation_version === 13
        ? await acquireLegacyComposeBranch({
            root: ctx.root,
            configText,
            composeText,
            requestedBranch: ctx.requestedBranch,
            saved: meta.branchProof,
            signal: ctx.signal,
          })
        : null;
    if ((meta.adoption_generation_version === 13) !== Boolean(selectedBranch)) {
      refuse();
    }
    let mapper = selectedMapper(routing, basic);
    let planner = selectedPlanner(routing, basic);
    if (fileFamily) {
      mapper = mapLegacyNativeRetainedFileStorage;
      planner = planLegacyComposeRetainedFileAdoption;
    } else if (sourceBind) {
      mapper = mapLegacyNativeRetainedSourceBind;
      planner = planLegacyComposeSourceBindAdoption;
    } else if (basic) {
      mapper = mapLegacyNativeRetainedBasicBuild;
      planner = planLegacyComposeRetainedBasicBuildAdoption;
    } else if (selectedBranch) {
      mapper = mapLegacyNativeBranchStorageAdoption;
    }
    const mapped = mapper({ configText, composeText });
    const planned = planner({
      configText,
      composeText,
      selectedComposeProject: selectedBranch?.proof.composeProject,
    });
    const assertBuildSource = () =>
      assertRetainedBuildSource({ ctx, meta, configText, composeText });
    await assertBuildSource();
    if (sourceBind) {
      sourceBindLease = await holdSavedLegacyComposeSourceBind({
        projectRoot: ctx.root,
        configText,
        composeText,
        proof: meta.sourceBindProof,
        signal: ctx.signal,
      });
    }
    const retainedPlan = legacyComposeRetainedPlan(JSON.parse(candidateText));
    await requireSelectedTopologyOwner({
      ctx,
      selected,
      meta,
      custom: planned.intent?.ownedNetwork !== undefined,
      plural: planned.intent?.ownedNetworks !== undefined,
      requiresV5: retainedPlan.requiresV5 && !retainedPlan.requiresV7,
      branch: Boolean(selectedBranch),
      fileFamily,
      preparing,
    });
    const projectionOpts = {
      projectRoot: ctx.root,
      configText,
      composeText,
      proof: meta.projectionProof,
      signal: ctx.signal,
      checkOwner: ctx.check,
      envOverride,
    };
    const projection =
      (meta.adoption_generation_version === 5 &&
        meta.projectionProof !== undefined) ||
      meta.adoption_generation_version === 14 ||
      meta.adoption_generation_version === 3 ||
      meta.adoption_generation_version === 4
        ? await readSavedProjection(projectionOpts)
        : undefined;
    if (!(mapped.candidate && planned.intent)) {
      refuse();
    }
    const fileProof = fileFamily
      ? savedRetainedFileProof(meta, mapped.candidate)
      : undefined;
    const preparedCandidate = fileProof
      ? normalizeLegacyComposeRetainedFileCandidate({
          candidate: mapped.candidate,
          proof: fileProof,
          containers: savedRetainedFileContainers(meta),
        })
      : (projection?.candidate ?? mapped.candidate);
    if (!savedCandidateMatches({ candidateText, preparedCandidate, routing })) {
      refuse();
    }
    requireRetainedGenerationVersion(
      meta,
      retainedPlan,
      JSON.parse(candidateText)
    );
    if (!preparing) {
      const currentReceipt = await publicationState(ctx);
      if (
        (meta.adoption_generation_version === 5) !==
          (currentReceipt.adoption_receipt_version === 5) ||
        (meta.adoption_generation_version === 7) !==
          (currentReceipt.adoption_receipt_version === 7)
      ) {
        refuse();
      }
    }
    const inspection = {
      root: ctx.root,
      intent: planned.intent,
      signal: ctx.signal,
      timeoutMs: ctx.timeoutMs,
      composeFiles: projection?.composeFiles,
      releasedReferenceDigest: projection?.releasedReferenceDigest,
      ...(selectedBranch
        ? {
            composeFiles: selectedBranch.composeFiles,
            selectedBranch: selectedBranch.proof.branch,
          }
        : {}),
    };
    let observed: LegacyComposeVerifiedBinding;
    if (observation) {
      observed = observation.binding;
    } else if (fileFamily) {
      observed = await inspectLegacyComposeRetainedFileResources({
        ...inspection,
        candidate: mapped.candidate,
      });
    } else if (sourceBind && "sourceBinds" in planned.intent) {
      observed = await inspectLegacyComposeSourceBindResources({
        ...inspection,
        intent: planned.intent,
      });
    } else {
      observed = await inspectLegacyComposeAdoptionResources(inspection);
    }
    if (JSON.stringify(meta.binding) !== JSON.stringify(observed)) {
      refuse("E_LEGACY_ADOPTION_CHANGED");
    }
    if (fileFamily && material === "verify") {
      if (!fileProof) {
        refuse();
      }
      await verifyRetainedFileMaterial({
        ctx,
        candidate: mapped.candidate,
        intent: planned.intent,
        binding: observed,
        proof: fileProof,
      });
    }
    if (routing) {
      if (!meta.routingClaims || observed.binding_version !== 14) {
        refuse();
      }
      const claims = await openRetainedRoutingClaims(
        ctx,
        selected.id,
        observed
      );
      try {
        // One scan of the claim journals per read. The held check reads every
        // journal a reopen reads and returns the attempt it proved, so the
        // attempt is compared from the scan that also proved the tokens. Only
        // a release in progress, which no longer holds them, reopens instead.
        const current = preparing ? undefined : await publicationState(ctx);
        const attempt =
          current?.routingHandoff === "releasing"
            ? await claims.reopen(meta.routingClaims)
            : await claims.assertHeld(meta.routingClaims);
        if (
          attempt.reference.generationIdentity !== selected.id ||
          JSON.stringify(attempt.hostnames) !==
            JSON.stringify(
              retainedRoutingIntent({ configText, composeText })
                .routes.flatMap((route) =>
                  route.origins.map((origin) => new URL(origin).hostname)
                )
                .sort()
            )
        ) {
          refuse();
        }
      } finally {
        await claims.close();
      }
    }
    const runtimeConfig = observation
      ? observation.runtimeConfig
      : await inspectLegacyComposeRuntimeConfig({
          binding: observed,
          composeFile: join(generationRoot, "legacy-compose.yml"),
          // Saved reads deliver no env values; a value-free env override is
          // bound to the preparation-time hashes instead.
          ...(projection ? { saved: meta.runtimeConfig } : {}),
          signal: ctx.signal,
          timeoutMs: ctx.timeoutMs,
        });
    if (JSON.stringify(meta.runtimeConfig) !== JSON.stringify(runtimeConfig)) {
      refuse("E_LEGACY_ADOPTION_CHANGED");
    }
    if (
      basic &&
      JSON.stringify(
        await inspectLegacyComposeRetainedBuildImages({
          binding: observed,
          composeFile: join(generationRoot, "legacy-compose.yml"),
          signal: ctx.signal,
          timeoutMs: ctx.timeoutMs,
        })
      ) !== JSON.stringify(meta.buildProof?.images)
    ) {
      refuse("E_LEGACY_ADOPTION_CHANGED");
    }
    await readArtifact(
      join(generationRoot, "manifest.json"),
      selected.manifest,
      STATE_LIMIT
    );
    await readArtifact(
      join(generationRoot, "legacy-config.json"),
      meta.files.config
    );
    await readArtifact(
      join(generationRoot, "legacy-compose.yml"),
      meta.files.compose
    );
    await readArtifact(
      join(generationRoot, "candidate.json"),
      meta.files.candidate
    );
    await recheckDirectories([held]);
    if (projection) {
      await readSavedProjection(projectionOpts);
    }
    if (selectedBranch) {
      await acquireLegacyComposeBranch({
        root: ctx.root,
        configText,
        composeText,
        requestedBranch: ctx.requestedBranch,
        saved: selectedBranch.proof,
        signal: ctx.signal,
      });
    }
    await assertBuildSource();
    await ctx.check();
    await sourceBindLease?.assertFresh();
    if (sourceBindLease) {
      const previous = ctx.sourceBind.current;
      ctx.sourceBind.current = { generation: selected, lease: sourceBindLease };
      sourceBindLease = undefined;
      await previous?.lease.close();
      // Mounted identities remain part of the outer owner, including later
      // receipt, compiler and source awaits before a callback or publication.
      await ctx.check();
    }
    observation?.assertManifest(meta);
    freezeImportValue(observed);
    return {
      manifest: { ...meta, binding: observed },
      /** Bound env override holds an earlier version's literal values. */
      literalEnvOverride: projection?.literalEnvOverride === true,
      inputs: privateResult({
        configText,
        composeText,
        candidateText,
        binding: observed,
        ...(projection ? { projectionMetadata: projection.metadata } : {}),
        ...(basic ? { retainedBuild: true as const } : {}),
        ...(routing ? { retainedRouting: true as const } : {}),
        ...(projection?.routingResolution
          ? { routingResolution: projection.routingResolution }
          : {}),
        ...(sourceBind ? { retainedSourceBind: true as const } : {}),
      }),
    };
  } finally {
    await sourceBindLease?.close();
    await held.file.close();
  }
}
async function save(
  ctx: Context,
  value: Receipt,
  expected: Receipt,
  opts?: {
    readonly beforeCommit?: () => Promise<void>;
    /** Called once the rename has replaced the receipt, before any later check. */
    readonly committed?: () => void;
    readonly publication?: true;
  }
): Promise<Receipt> {
  const beforeCommit = opts?.beforeCommit;
  const publication = opts?.publication === true;
  let stage: LegacyComposePublicationRefusal["stage"] =
    "publication-save-active-context";
  // The staged write this save created, until its rename commits it.
  let uncommitted: string | undefined;
  try {
    await ctx.check();
    stage = "publication-save-active-previous";
    const previous = await json(ctx.receiptPath);
    receipt(previous.value, ctx.checkout);
    const snapshot = ctx.receiptSnapshots.get(expected);
    if (
      !(snapshot && sameFile(previous.info, snapshot.info)) ||
      previous.text !== snapshot.text
    ) {
      refuse();
    }
    const temporary = join(ctx.stateRoot, `${token()}.receipt`);
    stage = "publication-save-active-staging";
    await writeExclusive(temporary, JSON.stringify(value));
    uncommitted = temporary;
    const staged = await readPrivate(temporary, STATE_LIMIT);
    stage = "publication-save-active-staged-context";
    await ctx.check();
    stage = "publication-save-active-latest";
    const latest = await json(ctx.receiptPath);
    if (
      !sameFile(previous.info, latest.info) ||
      previous.text !== latest.text
    ) {
      refuse();
    }
    if (beforeCommit) {
      stage = "publication-save-active-routing";
      await beforeCommit();
    }
    if (
      value.adoption_receipt_version === 8 ||
      value.adoption_receipt_version === 14 ||
      ctx.sourceBind.current
    ) {
      // Both owners await fresh source proofs; preserve receipt incarnation and
      // revalidate mounted directories after that last admission boundary.
      stage = "publication-save-active-receipt";
      await requireReceiptSnapshot(ctx, expected);
    }
    stage = "publication-save-active-rename";
    await rename(temporary, ctx.receiptPath);
    uncommitted = undefined;
    opts?.committed?.();
    stage = "publication-save-active-sync";
    await ctx.directories.at(-2)?.file.sync();
    stage = "publication-save-active-published";
    const published = await json(ctx.receiptPath);
    if (
      !sameFile(staged.info, published.info) ||
      staged.text !== published.text
    ) {
      refuse();
    }
    stage = "publication-save-active-final-context";
    await ctx.check();
    stage = "publication-save-active-decode";
    const result = receipt(published.value, ctx.checkout);
    ctx.receiptSnapshots.set(result, published);
    return result;
  } catch (error: unknown) {
    if (uncommitted !== undefined) {
      // A refused save commits nothing and leaves nothing staged: `beforeCommit`
      // is the only proof some callers run before this write. The refusal
      // itself is what the caller sees, whether or not the discard succeeds.
      await unlink(uncommitted).catch(() => undefined);
    }
    if (publication) {
      recordPublicationRefusal(error, stage);
    }
    throw error;
  }
}

function claim(
  selected: Anchor,
  known: WeakMap<LegacyComposeAdoptedGeneration, Anchor>,
  binding: LegacyComposeVerifiedBinding,
  status: "prepared" | "active" = "prepared",
  version: Manifest["adoption_generation_version"] = 1
): LegacyComposeAdoptedGeneration {
  const result: LegacyComposeAdoptedGeneration = {
    report: {
      adoption_generation_version: version,
      owner: "legacy-compose",
      status,
      containers: binding.containers.length,
      volumes: binding.volumes.length,
    },
  };
  freezeImportValue(result);
  known.set(result, selected);
  return result;
}
function manifestVersion(
  binding: LegacyComposeVerifiedBinding,
  requiresV5: boolean,
  projection?: {
    readonly projectionProof: { readonly projection_version: number };
  },
  fileFamily = false
): Manifest["adoption_generation_version"] {
  if (fileFamily) {
    if (requiresV5 || binding.binding_version !== 1 || projection) {
      refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
    }
    return 8;
  }
  if (binding.binding_version === 14) {
    if (requiresV5 || projection?.projectionProof.projection_version !== 3) {
      refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
    }
    return 14;
  }
  if (binding.binding_version === 12) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
  if (binding.binding_version === 13) {
    if (requiresV5 || projection) {
      refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
    }
    return 13;
  }
  if (binding.binding_version === 5) {
    if (requiresV5 || projection) {
      refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
    }
    return 11;
  }
  if (binding.binding_version === 6) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
  if (binding.binding_version === 3) {
    return requiresV5 ? 10 : 6;
  }
  if (requiresV5) {
    if (binding.binding_version === 4) {
      refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
    }
    return 5;
  }
  if (binding.binding_version === 4) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
  if (!projection) {
    return 1;
  }
  return projection.projectionProof.projection_version === 2 ? 4 : 3;
}
function preparedManifestVersion(opts: {
  readonly build: boolean;
  readonly sourceBind: boolean;
  readonly files: boolean;
  readonly retainedPlan: LegacyComposeRetainedPlan;
  readonly binding: LegacyComposeVerifiedBinding;
  readonly projection?: {
    readonly projectionProof: { readonly projection_version: number };
  };
}): Manifest["adoption_generation_version"] {
  if (opts.sourceBind) {
    return 12;
  }
  if (opts.build) {
    return 9;
  }
  if (opts.retainedPlan.requiresV7) {
    return 7;
  }
  return manifestVersion(
    opts.binding,
    opts.retainedPlan.requiresV5,
    opts.projection,
    opts.files
  );
}
/** Ends a preparation's live route claim attempt: kept when its receipt was saved. */
async function settleRouteAttempt(
  claims: NativeComposeRouteClaims | undefined,
  attempt: NativeComposeRouteAttempt | undefined,
  saved: boolean
) {
  try {
    if (!saved && attempt) {
      await claims?.rollback(attempt);
    }
  } finally {
    await claims?.close();
  }
}
/**
 * A new generation folder and, for a routed project, its route claim.
 *
 * A routed preparation's claim is held by a live attempt that only this call's
 * claim store can roll back, and no receipt names it until the caller saves
 * one. The caller owns that attempt after a return: it calls `settle` exactly
 * once, with whether the receipt that names the generation was committed.
 * `settle(false)` rolls the claim back; both close the claim store. A refusal
 * inside this call rolls the claim back itself.
 */
async function prepare(
  ctx: Context,
  binary: string | undefined
): Promise<{
  readonly generation: Anchor;
  readonly settle: (saved: boolean) => Promise<void>;
}> {
  const binding = await acquireLegacyComposeAdoptionPreparationBinding({
    projectRoot: ctx.root,
    requestedBranch: ctx.requestedBranch,
    signal: ctx.signal,
    timeoutMs: ctx.timeoutMs,
    binary,
  });
  const acquired = await binding.resolvePreparationInputs({
    projectRoot: ctx.root,
    signal: ctx.signal,
  });
  // Versions 6, 10 and 11 require static authored bridges. Projected source
  // combinations need a separate selected owner, never a binding alias.
  if (
    acquired.binding.binding_version === 4 ||
    acquired.binding.binding_version === 6 ||
    (acquired.binding.binding_version === 13 &&
      (!acquired.branch ||
        acquired.build ||
        acquired.sourceBindProof ||
        acquired.projection)) ||
    ((acquired.binding.binding_version === 3 ||
      acquired.binding.binding_version === 5) &&
      acquired.projection)
  ) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
  let mapper = selectedMapper(
    acquired.binding.binding_version === 14,
    Boolean(acquired.build)
  );
  if (acquired.fileProof) {
    mapper = mapLegacyNativeRetainedFileStorage;
  } else if (acquired.sourceBindProof) {
    mapper = mapLegacyNativeRetainedSourceBind;
  } else if (acquired.build) {
    mapper = mapLegacyNativeRetainedBasicBuild;
  } else if (acquired.branch) {
    mapper = mapLegacyNativeBranchStorageAdoption;
  }
  const mapped = mapper(acquired);
  if (!mapped.candidate) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
  const preparedCandidate = acquired.fileProof
    ? normalizeLegacyComposeRetainedFileCandidate({
        candidate: mapped.candidate,
        proof: acquired.fileProof,
        containers: acquired.binding.containers,
      })
    : (acquired.projection?.candidate ?? mapped.candidate);
  const candidateText = JSON.stringify(preparedCandidate);
  const retainedPlan = legacyComposeRetainedPlan(JSON.parse(candidateText));
  if (
    (acquired.fileProof &&
      (acquired.binding.binding_version !== 1 ||
        acquired.projection ||
        acquired.branch ||
        acquired.build ||
        acquired.sourceBindProof ||
        retainedPlan.requiresV5 ||
        retainedPlan.requiresV7)) ||
    (acquired.sourceBindProof &&
      (acquired.binding.binding_version !== 12 ||
        acquired.projection !== undefined ||
        acquired.build ||
        acquired.branch ||
        retainedPlan.requiresV5 ||
        retainedPlan.requiresV7)) ||
    (acquired.build &&
      (acquired.binding.binding_version !== 1 ||
        acquired.projection !== undefined ||
        retainedPlan.requiresV5 ||
        retainedPlan.requiresV7)) ||
    (retainedPlan.requiresV7 &&
      (acquired.projection ||
        acquired.binding.binding_version !== 1 ||
        !legacyComposeAdoptionCandidateSupported(JSON.parse(candidateText))))
  ) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
  if (acquired.binding.binding_version === 5 && retainedPlan.requiresV5) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
  if (acquired.branch && (retainedPlan.requiresV5 || retainedPlan.requiresV7)) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
  const admitted = await admitLegacyComposeCandidate({
    candidateText,
    metadata: acquired.projection?.metadata,
    binary,
    signal: ctx.signal,
  });
  if (!admitted) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
  await binding.assertFresh({ projectRoot: ctx.root, signal: ctx.signal });
  await ctx.check();
  const id = token();
  const generationRoot = join(ctx.generationsRoot, id);
  await mkdir(generationRoot, { mode: 0o700 });
  const held = await holdDirectory(generationRoot, true);
  let routeClaims: NativeComposeRouteClaims | undefined;
  let routeAttempt: NativeComposeRouteAttempt | undefined;
  let prepared = false;
  try {
    if (acquired.binding.binding_version === 14) {
      routeClaims = await openRetainedRoutingClaims(ctx, id, acquired.binding);
      routeAttempt = await routeClaims.acquire({
        generationIdentity: id,
        hostnames: retainedRoutingIntent(acquired).routes.flatMap((route) =>
          route.origins.map((origin) => new URL(origin).hostname)
        ),
      });
    }
    const files = {
      config: await writeArtifact(
        join(generationRoot, "legacy-config.json"),
        acquired.configText
      ),
      compose: await writeArtifact(
        join(generationRoot, "legacy-compose.yml"),
        acquired.composeText
      ),
      candidate: await writeArtifact(
        join(generationRoot, "candidate.json"),
        candidateText
      ),
    };
    const originals = await privateDirectory(join(generationRoot, "originals"));
    await originals.file.sync();
    await originals.file.close();
    const meta: Manifest = {
      adoption_generation_version: preparedManifestVersion({
        build: Boolean(acquired.build),
        sourceBind: Boolean(acquired.sourceBindProof),
        files: Boolean(acquired.fileProof),
        retainedPlan,
        binding: acquired.binding,
        projection: acquired.projection,
      }),
      kind: KIND,
      projectRoot: ctx.root,
      id,
      binding: acquired.binding,
      ...(acquired.fileProof ? { fileProof: acquired.fileProof } : {}),
      ...(routeAttempt
        ? {
            routingClaims: routeAttempt.reference,
            routingRoot: ctx.routingRoot,
          }
        : {}),
      ...(acquired.branch ? { branchProof: acquired.branch } : {}),
      ...(acquired.build ? { buildProof: acquired.build } : {}),
      ...(acquired.sourceBindProof
        ? { sourceBindProof: acquired.sourceBindProof }
        : {}),
      ...(acquired.projection
        ? { projectionProof: acquired.projection.projectionProof }
        : {}),
      runtimeConfig: await inspectLegacyComposeRuntimeConfig({
        binding: acquired.binding,
        composeFile: join(generationRoot, "legacy-compose.yml"),
        privateInterpolationEnv: acquired.projection?.composeEnv,
        signal: ctx.signal,
        timeoutMs: ctx.timeoutMs,
      }),
      sourceFiles: acquired.sourceFiles,
      files,
    };
    const text = JSON.stringify(meta);
    if (Buffer.byteLength(text) > STATE_LIMIT) {
      refuse();
    }
    const written = await writeExclusive(
      join(generationRoot, "manifest.json"),
      text
    );
    await held.file.sync();
    await ctx.directories.at(-1)?.file.sync();
    await recheckDirectories([held]);
    // A routed preparation wrote only its own generation folder and route
    // claim since the complete read before them, so this recheck keeps its
    // source, layout and projection checks and takes no Docker read
    // (HACK-2986).
    const recheck =
      acquired.binding.binding_version === 14
        ? binding.assertSourceFresh
        : binding.assertFresh;
    await recheck({ projectRoot: ctx.root, signal: ctx.signal });
    await ctx.check();
    if (routeAttempt) {
      await routeClaims?.assertHeld(routeAttempt.reference);
      // Only the claim read came since the recheck above, and the caller's
      // complete read of the new generation follows with the claim still
      // able to roll back (HACK-2987). This recheck takes no Docker read.
      await binding.assertSourceFresh({
        projectRoot: ctx.root,
        signal: ctx.signal,
      });
      await ctx.check();
    }
    prepared = true;
    const claims = routeClaims;
    const attempt = routeAttempt;
    return {
      generation: {
        id,
        manifest: { ...fileIdentity(written), hash: hash(text) },
      },
      settle: (saved) => settleRouteAttempt(claims, attempt, saved),
    };
  } finally {
    try {
      if (!prepared) {
        await settleRouteAttempt(routeClaims, routeAttempt, false);
      }
    } finally {
      await held.file.close();
    }
  }
}

async function publicationState(ctx: Context) {
  await ctx.check();
  const read = await json(ctx.receiptPath);
  const state = receipt(read.value, ctx.checkout);
  ctx.receiptSnapshots.set(state, read);
  return state;
}
function pending(state: Receipt) {
  return (
    state.publication?.phase === "switching" ||
    state.publication?.phase === "rolling-back"
  );
}
function requireStablePublication(state: Receipt) {
  if (pending(state)) {
    refuse("E_LEGACY_ADOPTION_BUSY");
  }
}
function requireNoPendingOperation(state: Receipt) {
  if (state.pendingOperation !== null) {
    refuse("E_LEGACY_ADOPTION_BUSY");
  }
}
function validateMutationSelection(
  state: Receipt,
  captured: {
    readonly operation: AdoptionOperation;
    readonly services: readonly string[];
    readonly recover?: boolean;
  },
  services: readonly string[]
) {
  if (
    !(
      ["start", "restart", "stop"].includes(captured.operation) &&
      captured.services.length
    ) ||
    new Set(captured.services).size !== captured.services.length ||
    captured.services.some((service) => !services.includes(service))
  ) {
    refuse();
  }
  if (captured.recover) {
    if (
      !state.pendingOperation ||
      captured.operation !== "stop" ||
      JSON.stringify([...captured.services].sort()) !==
        JSON.stringify([...services].sort())
    ) {
      refuse();
    }
  } else {
    requireNoPendingOperation(state);
  }
}
async function requireReceiptSnapshot(ctx: Context, state: Receipt) {
  const expected = ctx.receiptSnapshots.get(state),
    current = await json(ctx.receiptPath);
  if (
    !(expected && sameFile(expected.info, current.info)) ||
    expected.text !== current.text
  ) {
    refuse();
  }
  await ctx.check();
}
async function absent(path: string) {
  try {
    await lstat(path);
    return false;
  } catch (error: unknown) {
    if (hasCode(error, "ENOENT")) {
      return true;
    }
    throw error;
  }
}
async function requireFirstSliceLayout(ctx: Context, input: PrivateInputs) {
  if (input.projectionMetadata) {
    // readInputs has already verified the complete saved source/managed/generated proof.
    return;
  }
  if (
    !(await legacyComposeAdoptionLayoutSupported({
      projectRoot: ctx.root,
      candidate: JSON.parse(input.candidateText),
      signal: ctx.signal,
    }))
  ) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
}
async function requireStopped(
  ctx: Context,
  binding: LegacyComposeVerifiedBinding
) {
  const states = await inspectLegacyComposeContainerStates({
    binding,
    signal: ctx.signal,
    timeoutMs: ctx.timeoutMs,
  });
  if (
    states.some(
      (state) =>
        state.running ||
        state.paused ||
        !["created", "exited"].includes(state.status)
    )
  ) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
}
async function admitCandidate(
  ctx: Context,
  input: PrivateInputs,
  binary?: string
) {
  const candidate: unknown = JSON.parse(input.candidateText);
  if (!legacyComposeAdoptionCandidateSupported(candidate)) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
  const admitted = await admitLegacyComposeCandidate({
    candidateText: input.candidateText,
    metadata: input.projectionMetadata,
    binary,
    signal: ctx.signal,
  });
  if (!admitted) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
}
function originalLocations(
  ctx: Context,
  selected: Pick<Anchor, "id">,
  meta: SavedManifest,
  input: PrivateInputs
) {
  const holding = join(ctx.generationsRoot, selected.id, "originals");
  return [
    {
      active: join(ctx.root, ".hack/hack.config.json"),
      held: join(holding, "legacy-config.original"),
      info: meta.sourceFiles.config,
      text: input.configText,
    },
    {
      active: join(ctx.root, ".hack/docker-compose.yml"),
      held: join(holding, "legacy-compose.original"),
      info: meta.sourceFiles.compose,
      text: input.composeText,
    },
  ];
}
type OriginalLocation = ReturnType<typeof originalLocations>[number];
function sourceMatches(
  read: { readonly info: Stats; readonly bytes: Uint8Array },
  location: OriginalLocation,
  strict: boolean
) {
  const info = read.info,
    expected = location.info;
  return (
    sameFile(info, expected) &&
    info.mode === expected.mode &&
    info.uid === expected.uid &&
    info.size === expected.size &&
    info.mtimeMs === expected.mtimeMs &&
    (!strict || info.ctimeMs === expected.ctimeMs) &&
    new TextDecoder("utf-8", { fatal: true }).decode(read.bytes) ===
      location.text
  );
}
async function requireOriginal(
  ctx: Context,
  path: string,
  location: OriginalLocation,
  strict = false
) {
  const read = await readNativeConfigImportSourceFile({
    path,
    signal: ctx.signal,
  });
  if (!sourceMatches(read, location, strict)) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
}
async function holdOriginal(ctx: Context, location: OriginalLocation) {
  const activeAbsent = await absent(location.active),
    heldAbsent = await absent(location.held);
  if (activeAbsent && !heldAbsent) {
    await requireOriginal(ctx, location.held, location);
    return;
  }
  if (activeAbsent || !heldAbsent) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
  await requireOriginal(ctx, location.active, location, true);
  await ctx.check();
  await rename(location.active, location.held);
  await requireOriginal(ctx, location.held, location);
}
async function restoreOriginal(
  ctx: Context,
  location: OriginalLocation,
  holding: HeldDirectory
) {
  const activeAbsent = await absent(location.active),
    heldAbsent = await absent(location.held);
  if (!activeAbsent && heldAbsent) {
    await requireOriginal(ctx, location.active, location);
    return;
  }
  if (heldAbsent) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
  if (activeAbsent) {
    await requireOriginal(ctx, location.held, location);
    await ctx.check();
    await link(location.held, location.active);
    const pair = await readNativeConfigImportSourceLinkPair({
      left: location.active,
      right: location.held,
      signal: ctx.signal,
    });
    if (!sourceMatches(pair, location, false)) {
      refuse("E_LEGACY_ADOPTION_CHANGED");
    }
  } else {
    const pair = await readNativeConfigImportSourceLinkPair({
      left: location.active,
      right: location.held,
      signal: ctx.signal,
    });
    if (!sourceMatches(pair, location, false)) {
      refuse("E_LEGACY_ADOPTION_CHANGED");
    }
  }
  await ctx.directories[1]?.file.sync();
  await ctx.check();
  await unlink(location.held);
  await holding.file.sync();
  await requireOriginal(ctx, location.active, location);
}
const ACTIVE_CANDIDATE = ".hack/hack.project.json";
/** Rollback's distinct archive name for a changed active candidate (HACK-2905). */
const EDITED_CANDIDATE = "originals/native.edited";
type ActiveCandidate =
  /** Same bytes, same pinned dev/ino. */
  | { readonly kind: "pinned"; readonly native: Artifact }
  /** Same bytes in a new private file, e.g. an editor's rename-over save. */
  | { readonly kind: "drifted"; readonly native: Artifact }
  /** Different bytes in a regular, singly linked, caller-owned file. */
  | { readonly kind: "edited"; readonly record: EditedArtifact };
/** Exact identity and content of an edited candidate or its archive. */
function editedRecord(info: Stats, bytes: Uint8Array): EditedArtifact {
  return {
    ...fileIdentity(info),
    hash: createHash("sha256").update(bytes).digest("hex"),
    mode: info.mode,
    nlink: 1,
  };
}
function sameEdited(
  left: EditedArtifact | undefined,
  right: EditedArtifact | undefined
): boolean {
  if (!(left && right)) {
    return left === right;
  }
  return (
    left.dev === right.dev &&
    left.ino === right.ino &&
    left.hash === right.hash &&
    left.mode === right.mode &&
    left.nlink === right.nlink
  );
}
/** Reads a regular, singly linked, caller-owned file (O_NOFOLLOW) as a record. */
async function observeEdited(
  ctx: Context,
  path: string
): Promise<EditedArtifact> {
  const read = await readNativeConfigImportSourceFile({
    path,
    signal: ctx.signal,
  });
  if (read.info.uid !== process.getuid?.() || read.info.nlink !== 1) {
    refuse();
  }
  return editedRecord(read.info, read.bytes);
}
/** The archive must be exactly the journaled edit, never any file there. */
async function requireJournaledEdit(
  ctx: Context,
  path: string,
  record: EditedArtifact | undefined
) {
  if (!(record && sameEdited(await observeEdited(ctx, path), record))) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
}
/**
 * Classifies the published `.hack/hack.project.json` against its pin
 * (HACK-2905). Only content identity decides "same configuration": identical
 * bytes in a new inode are `drifted` and still must be a private file (one
 * link, mode 0600, owner, O_NOFOLLOW), exactly as the pinned read requires.
 * Changed bytes are `edited` when the file is a regular, singly linked,
 * caller-owned file; a symlink, an extra link or a missing file refuses.
 * Never returns or logs file contents.
 */
async function classifyActiveCandidate(
  ctx: Context,
  native: Artifact
): Promise<ActiveCandidate> {
  const path = join(ctx.root, ACTIVE_CANDIDATE);
  const read = await readNativeConfigImportSourceFile({
    path,
    signal: ctx.signal,
  });
  if (read.info.uid !== process.getuid?.()) {
    refuse();
  }
  if (createHash("sha256").update(read.bytes).digest("hex") !== native.hash) {
    return { kind: "edited", record: editedRecord(read.info, read.bytes) };
  }
  const pinned = await readPrivate(path, NATIVE_CONFIG_INPUT_LIMIT);
  if (hash(pinned.text) !== native.hash) {
    refuse("E_LEGACY_ADOPTION_EDITED");
  }
  const observed = { ...fileIdentity(pinned.info), hash: native.hash };
  return {
    kind: sameFile(pinned.info, native) ? "pinned" : "drifted",
    native: observed,
  };
}
/**
 * Re-pins an identical-bytes active candidate whose identity drifted
 * (HACK-2905). Callers hold the generation mutation lock; the receipt is
 * re-read here and the observation is repeated before the atomic journal
 * commit, so a concurrent change refuses instead of being pinned. Only an
 * `active` publication, or a `rolling-back` one whose staged
 * `native.publish` is gone, has a singly linked active candidate to re-pin.
 * Every other pin (originals, staged/held candidates, the private snapshot,
 * env inputs) keeps its exact identity.
 */
async function repinActiveCandidate(
  ctx: Context,
  state: Receipt
): Promise<Receipt> {
  const publication = state.publication;
  if (
    !(
      publication?.native &&
      (publication.phase === "active" || publication.phase === "rolling-back")
    )
  ) {
    return state;
  }
  const native = publication.native;
  if (
    (await absent(join(ctx.root, ACTIVE_CANDIDATE))) ||
    !(await absent(
      join(
        ctx.generationsRoot,
        publication.generation.id,
        "originals/native.publish"
      )
    ))
  ) {
    return state;
  }
  const observed = await classifyActiveCandidate(ctx, native);
  if (observed.kind !== "drifted") {
    return state;
  }
  return await save(
    ctx,
    { ...state, publication: { ...publication, native: observed.native } },
    state,
    {
      beforeCommit: async () => {
        const latest = await classifyActiveCandidate(ctx, native);
        if (
          latest.kind !== "drifted" ||
          JSON.stringify(latest.native) !== JSON.stringify(observed.native)
        ) {
          refuse();
        }
      },
    }
  );
}
/**
 * Requires the published candidate. A changed file refuses with the closed
 * `E_LEGACY_ADOPTION_EDITED` sentence unless rollback asks to archive it;
 * identity drift with identical bytes refuses unless the caller accepts it
 * (lock-free reads) because locked callers re-pin first.
 */
async function requireActiveCandidate(
  ctx: Context,
  publication: Publication,
  input: PrivateInputs,
  accept: { readonly drift?: true; readonly edited?: true } = {}
) {
  if (
    !publication.native ||
    publication.native.hash !== hash(input.candidateText)
  ) {
    refuse();
  }
  const active = await classifyActiveCandidate(ctx, publication.native);
  if (active.kind === "edited" && !accept.edited) {
    refuse("E_LEGACY_ADOPTION_EDITED");
  }
  if (active.kind === "drifted" && !accept.drift) {
    refuse();
  }
  for (const relative of [
    ".hack/hack.config.json",
    ".hack/docker-compose.yml",
  ]) {
    if (!(await absent(join(ctx.root, relative)))) {
      refuse("E_LEGACY_ADOPTION_CHANGED");
    }
  }
}
async function installCandidate(
  ctx: Context,
  selected: Anchor,
  input: PrivateInputs,
  expected: Artifact | null
): Promise<Artifact> {
  const staged = join(
    ctx.generationsRoot,
    selected.id,
    "originals/native.publish"
  );
  const active = join(ctx.root, ".hack/hack.project.json");
  if (await absent(staged)) {
    if (!(await absent(active))) {
      if (!expected || expected.hash !== hash(input.candidateText)) {
        refuse("E_LEGACY_ADOPTION_CHANGED");
      }
      await readArtifact(active, expected);
      return expected;
    }
    await writeExclusive(staged, input.candidateText);
  }
  if (await absent(active)) {
    const source = await readPrivate(staged, NATIVE_CONFIG_INPUT_LIMIT);
    if (source.text !== input.candidateText) {
      refuse();
    }
    await ctx.check();
    await link(staged, active);
  }
  const pair = await readNativeConfigImportSourceLinkPair({
    left: active,
    right: staged,
    signal: ctx.signal,
  });
  if (
    new TextDecoder("utf-8", { fatal: true }).decode(pair.bytes) !==
      input.candidateText ||
    (pair.info.mode & 0o777) !== 0o600
  ) {
    refuse();
  }
  const installed = {
    ...fileIdentity(pair.info),
    hash: hash(input.candidateText),
  };
  if (expected && JSON.stringify(installed) !== JSON.stringify(expected)) {
    refuse();
  }
  return installed;
}
async function finishCandidatePublication(
  ctx: Context,
  selected: Anchor,
  native: Artifact
) {
  const active = join(ctx.root, ".hack/hack.project.json"),
    staged = join(ctx.generationsRoot, selected.id, "originals/native.publish");
  if (await absent(staged)) {
    await readArtifact(active, native);
    return;
  }
  const pair = await readNativeConfigImportSourceLinkPair({
    left: active,
    right: staged,
    signal: ctx.signal,
  });
  if (
    !sameFile(pair.info, native) ||
    hash(new TextDecoder("utf-8", { fatal: true }).decode(pair.bytes)) !==
      native.hash ||
    (pair.info.mode & 0o777) !== 0o600
  ) {
    refuse();
  }
  await ctx.check();
  await unlink(staged);
  await readArtifact(active, native);
}
async function finishArchivedCandidate(
  ctx: Context,
  held: string,
  staged: string,
  native: Artifact
) {
  if (!(await absent(staged))) {
    const pair = await readNativeConfigImportSourceLinkPair({
      left: held,
      right: staged,
      signal: ctx.signal,
    });
    if (
      !sameFile(pair.info, native) ||
      hash(new TextDecoder("utf-8", { fatal: true }).decode(pair.bytes)) !==
        native.hash
    ) {
      refuse();
    }
    await ctx.check();
    await unlink(staged);
  }
  await readArtifact(held, native);
}
/**
 * Rollback keeps a changed active candidate instead of refusing (HACK-2905):
 * one atomic rename moves the same inode, bytes unchanged, into the
 * generation's private archive next to where `native.rollback` would hold the
 * published bytes. The edit's exact identity and hash are journaled first
 * ({@link journalEditedCandidate}); the rename moves only that file, and the
 * archive must equal the record afterwards.
 */
async function archiveEditedCandidate(opts: {
  readonly ctx: Context;
  readonly active: string;
  readonly edited: string;
  readonly observed: EditedArtifact;
  readonly record: EditedArtifact | undefined;
}) {
  if (!sameEdited(opts.observed, opts.record)) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
  await requireJournaledEdit(opts.ctx, opts.active, opts.record);
  await opts.ctx.check();
  await rename(opts.active, opts.edited);
  await requireJournaledEdit(opts.ctx, opts.edited, opts.record);
}
/**
 * Without a staged pair the active file must be the pinned candidate or the
 * journaled edit; an edit is archived (true). Drift was re-pinned before the
 * journal, and a pinned candidate must not carry an edit record.
 */
async function archiveIfEdited(opts: {
  readonly ctx: Context;
  readonly publication: Publication;
  readonly active: string;
  readonly edited: string;
}): Promise<boolean> {
  const native = opts.publication.native;
  if (!native) {
    refuse();
  }
  const current = await classifyActiveCandidate(opts.ctx, native);
  if (current.kind === "edited") {
    await archiveEditedCandidate({
      ctx: opts.ctx,
      active: opts.active,
      edited: opts.edited,
      observed: current.record,
      record: opts.publication.edited,
    });
    return true;
  }
  if (current.kind !== "pinned" || opts.publication.edited) {
    refuse();
  }
  return false;
}
/**
 * An earlier attempt already archived the journaled edit. Only a recorded
 * edit counts, and the archive must match that record exactly; an occupied
 * `native.edited` without a record is never proof of archival.
 */
async function editedAlreadyArchived(opts: {
  readonly ctx: Context;
  readonly record: EditedArtifact | undefined;
  readonly held: string;
  readonly staged: string;
  readonly edited: string;
}): Promise<boolean> {
  if (!opts.record) {
    return false;
  }
  if (!((await absent(opts.held)) && (await absent(opts.staged)))) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
  await requireJournaledEdit(opts.ctx, opts.edited, opts.record);
  return true;
}
/**
 * Journals the exact edited candidate before rollback archives it
 * (HACK-2905), using the receipt's atomic write; the observation repeats
 * before commit. A changed file before the rename replaces the record, but
 * never while `native.edited` is occupied. Callers hold the mutation lock.
 */
async function journalEditedCandidate(
  ctx: Context,
  state: Receipt
): Promise<Receipt> {
  const publication = state.publication;
  if (publication?.phase !== "rolling-back" || !publication.native) {
    return state;
  }
  const native = publication.native,
    originals = join(
      ctx.generationsRoot,
      publication.generation.id,
      "originals"
    );
  if (
    (await absent(join(ctx.root, ACTIVE_CANDIDATE))) ||
    !(await absent(join(originals, "native.publish"))) ||
    !(await absent(join(originals, "native.rollback")))
  ) {
    return state;
  }
  const observe = async () => {
    const current = await classifyActiveCandidate(ctx, native);
    return current.kind === "edited" ? current.record : undefined;
  };
  const wanted = await observe();
  if (sameEdited(wanted, publication.edited)) {
    return state;
  }
  if (
    !(await absent(
      join(ctx.generationsRoot, publication.generation.id, EDITED_CANDIDATE)
    ))
  ) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
  const { edited: _previous, ...rest } = publication;
  return await save(
    ctx,
    { ...state, publication: wanted ? { ...rest, edited: wanted } : rest },
    state,
    {
      beforeCommit: async () => {
        if (!sameEdited(await observe(), wanted)) {
          refuse("E_LEGACY_ADOPTION_CHANGED");
        }
      },
    }
  );
}
async function archiveCandidate(
  ctx: Context,
  selected: Anchor,
  publication: Publication,
  input: PrivateInputs
) {
  const active = join(ctx.root, ACTIVE_CANDIDATE),
    held = join(ctx.generationsRoot, selected.id, "originals/native.rollback"),
    edited = join(ctx.generationsRoot, selected.id, EDITED_CANDIDATE);
  if (await absent(active)) {
    if (publication.native !== null) {
      const staged = join(
        ctx.generationsRoot,
        selected.id,
        "originals/native.publish"
      );
      if (
        !(await editedAlreadyArchived({
          ctx,
          record: publication.edited,
          held,
          staged,
          edited,
        }))
      ) {
        await finishArchivedCandidate(ctx, held, staged, publication.native);
      }
    }
    return;
  }
  if (!((await absent(held)) && (await absent(edited)))) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
  const staged = join(
    ctx.generationsRoot,
    selected.id,
    "originals/native.publish"
  );
  if (!(await absent(staged))) {
    const pair = await readNativeConfigImportSourceLinkPair({
      left: active,
      right: staged,
      signal: ctx.signal,
    });
    if (
      new TextDecoder("utf-8", { fatal: true }).decode(pair.bytes) !==
        input.candidateText ||
      (publication.native !== null && !sameFile(pair.info, publication.native))
    ) {
      refuse();
    }
  } else if (await archiveIfEdited({ ctx, publication, active, edited })) {
    return;
  }
  await ctx.check();
  await rename(active, held);
  if (!(await absent(staged))) {
    await ctx.check();
    await unlink(staged);
  }
  if (publication.native) {
    await readArtifact(held, publication.native);
  }
}
async function completePublication(
  ctx: Context,
  state: Receipt,
  binary?: string,
  observed?: LoadedInputs
) {
  let stage: LegacyComposePublicationRefusal["stage"] = "publication-state";
  try {
    const publication = state.publication;
    if (!publication || publication.phase !== "switching") {
      refuse();
    }
    if (
      state.adoption_receipt_version === 14 &&
      state.routingHandoff !== "held"
    ) {
      refuse();
    }
    const routingDeadline = Date.now() + routingProofBudgetMs(ctx);
    stage = "publication-inputs";
    // `publish` hands over the complete read it took before its own private
    // "switching" commit. For a routed generation this read rechecks source,
    // receipt and claim authority from disk with that read's Docker facts;
    // the first stop proof enters with the result and still ends with a
    // complete fresh read before any original moves. Repair, and every other
    // family, reads the engine here (HACK-2986).
    const loaded = observed?.inputs.retainedRouting
      ? await readWithObservation(
          ctx,
          observationOf(observed),
          async (current) => await readInputs(current, publication.generation)
        )
      : await readInputs(ctx, publication.generation);
    // Publishing pins the bound override for the adoption's life. An earlier
    // version could prepare over its literal file; publication and repair
    // completion both refuse it before any original moves, leaving the
    // journaled switch for `--recover --rollback` (HACK-1318).
    if (loaded.literalEnvOverride) {
      refuse("E_LEGACY_ADOPTION_LITERAL_ENV");
    }
    stage = "publication-layout";
    await requireFirstSliceLayout(ctx, loaded.inputs);
    stage = "publication-compiler";
    await admitCandidate(ctx, loaded.inputs, binary);
    stage = "publication-stopped";
    await requireStopped(ctx, loaded.inputs.binding);
    stage = "publication-routing";
    await assertPublicationRoutingStopped(
      ctx,
      loaded,
      state,
      routingDeadline,
      false,
      true
    );
    stage = "publication-originals-directory";
    const held = await holdDirectory(
      join(ctx.generationsRoot, publication.generation.id, "originals"),
      true
    );
    try {
      const transaction: Context = {
        ...ctx,
        get timeoutMs() {
          return ctx.timeoutMs;
        },
        check: async () => {
          await ctx.check();
          await recheckDirectories([held]);
          await ctx.sourceBind.current?.lease.assertDirectoriesFresh({
            signal: ctx.signal,
          });
        },
      };
      stage = "publication-hold-original";
      for (const location of originalLocations(
        transaction,
        publication.generation,
        loaded.manifest,
        loaded.inputs
      )) {
        await holdOriginal(transaction, location);
        await held.file.sync();
        await transaction.directories[1]?.file.sync();
      }
      stage = "publication-install-native";
      const native = await installCandidate(
        transaction,
        publication.generation,
        loaded.inputs,
        publication.native
      );
      const installed: Publication = { ...publication, native };
      stage = "publication-sync";
      await held.file.sync();
      await transaction.directories[1]?.file.sync();
      let current = state;
      if (publication.native === null) {
        stage = "publication-save-native";
        current = await save(
          transaction,
          { ...state, publication: installed },
          state
        );
      }
      stage = "publication-finish-native";
      await finishCandidatePublication(
        transaction,
        publication.generation,
        native
      );
      stage = "publication-active-candidate";
      await requireActiveCandidate(transaction, installed, loaded.inputs);
      stage = "publication-sync";
      await held.file.sync();
      await transaction.directories[1]?.file.sync();
      stage = "publication-final-inputs";
      const finalInputs = await readInputs(transaction, publication.generation);
      stage = "publication-final-stopped";
      await requireStopped(transaction, loaded.inputs.binding);
      stage = "publication-final-directories";
      await recheckDirectories([held]);
      stage = "publication-save-active";
      let beforeCommit: (() => Promise<void>) | undefined;
      if (loaded.inputs.retainedRouting) {
        beforeCommit = async () => {
          await assertPublicationRoutingStopped(
            transaction,
            finalInputs,
            current,
            routingDeadline,
            false,
            true,
            "publication-save-active-routing"
          );
        };
      } else if (loaded.manifest.adoption_generation_version === 8) {
        beforeCommit = async () => {
          await readInputs(transaction, publication.generation);
          await requireStopped(transaction, loaded.inputs.binding);
          await requireActiveCandidate(transaction, installed, loaded.inputs);
        };
      }
      await save(
        transaction,
        {
          ...current,
          publication: { ...installed, phase: "active" },
        },
        current,
        {
          publication: true,
          ...(beforeCommit ? { beforeCommit } : {}),
        }
      );
    } finally {
      const bodyStage = stage;
      stage = "publication-close-originals";
      await held.file.close();
      stage = bodyStage;
    }
  } catch (error: unknown) {
    recordPublicationRefusal(error, stage);
    throw error;
  }
}
/** The archived edited candidate's path, or null when none was archived. */
async function completeRollback(
  ctx: Context,
  state: Receipt
): Promise<string | null> {
  let publication = state.publication;
  if (!publication || publication.phase !== "rolling-back") {
    refuse();
  }
  const routingDeadline = Date.now() + routingProofBudgetMs(ctx);
  const loaded = await readInputs(
    ctx,
    publication.generation,
    false,
    "saved",
    "released"
  );
  await requireStopped(ctx, loaded.inputs.binding);
  const held = await holdDirectory(
    join(ctx.generationsRoot, publication.generation.id, "originals"),
    true
  );
  try {
    const transaction: Context = {
      ...ctx,
      get timeoutMs() {
        return ctx.timeoutMs;
      },
      check: async () => {
        await ctx.check();
        await recheckDirectories([held]);
        await ctx.sourceBind.current?.lease.assertDirectoriesFresh({
          signal: ctx.signal,
        });
      },
    };
    let current = state;
    if (
      publication.native === null &&
      !(await absent(join(transaction.root, ".hack/hack.project.json")))
    ) {
      const native = await installCandidate(
        transaction,
        publication.generation,
        loaded.inputs,
        null
      );
      publication = { ...publication, native };
      current = await save(transaction, { ...state, publication }, state);
    }
    current = await journalEditedCandidate(transaction, current);
    if (current.publication?.phase !== "rolling-back") {
      refuse();
    }
    publication = current.publication;
    await archiveCandidate(
      transaction,
      publication.generation,
      publication,
      loaded.inputs
    );
    await held.file.sync();
    await transaction.directories[1]?.file.sync();
    for (const location of originalLocations(
      transaction,
      publication.generation,
      loaded.manifest,
      loaded.inputs
    )) {
      await restoreOriginal(transaction, location, held);
      await held.file.sync();
      await transaction.directories[1]?.file.sync();
    }
    if (!(await absent(join(transaction.root, ".hack/hack.project.json")))) {
      refuse();
    }
    const restoredRead = await readInputs(
      transaction,
      publication.generation,
      false,
      "saved",
      "released"
    );
    await requireStopped(transaction, loaded.inputs.binding);
    await recheckDirectories([held]);
    // Rollback's complete stop proof. Each run ends with a full fresh owner
    // proof, and that exit is the last read before the commit or release it
    // guards. The first run enters with the complete read taken after the
    // originals were restored: only one stop read, a directory recheck and the
    // staged receipt lie between (HACK-2986). Between two runs Hack only
    // commits its private receipt or releases its own route claims, so a later
    // run enters with the earlier exit observation instead of repeating the
    // same full proof at once.
    let observed = restoredRead;
    const proveStoppedAndRestored = async () => {
      observed = await assertPublicationRoutingStopped(
        transaction,
        observed,
        current,
        routingDeadline,
        true,
        true
      );
    };
    if (loaded.inputs.retainedRouting) {
      if (current.routingHandoff === "releasing") {
        // A retried handoff: no "releasing" save follows to carry the proof.
        await proveStoppedAndRestored();
      } else {
        // The save runs the proof after staging and commits only if it holds;
        // a refusal discards the staged write. No separate proof precedes it.
        current = await save(
          transaction,
          { ...current, routingHandoff: "releasing" },
          current,
          { beforeCommit: proveStoppedAndRestored }
        );
      }
      const routingGeneration = publication.generation.id;
      const claims = await openRetainedRoutingClaims(
        transaction,
        routingGeneration,
        loaded.inputs.binding
      );
      try {
        await claims.releaseRetained({
          assertStoppedAndRestored: async (claim) => {
            requireRetainedClaimContext({
              inputs: loaded.inputs,
              generation: routingGeneration,
              claim,
              handoff: true,
            });
            await proveStoppedAndRestored();
          },
        });
      } finally {
        await claims.close();
      }
    }
    const edited = join(
      transaction.generationsRoot,
      publication.generation.id,
      EDITED_CANDIDATE
    );
    // Only the journaled edit, matched exactly, is reported as preserved.
    let archivedEdit: string | null = null;
    if (publication.edited) {
      await requireJournaledEdit(transaction, edited, publication.edited);
      archivedEdit = edited;
    }
    await save(
      transaction,
      {
        ...current,
        publication: { ...publication, phase: "rolled-back" },
      },
      current,
      loaded.inputs.retainedRouting
        ? { beforeCommit: proveStoppedAndRestored }
        : undefined
    );
    return archivedEdit;
  } finally {
    await held.file.close();
  }
}

/** Retained originals remain present. This proves their stopped state and no
 * proxy route; the native ABSENT-only release boundary remains unchanged.
 * Returns the complete fresh observation the proof ended with. */
async function assertPublicationRoutingStopped(
  ctx: Context,
  loaded: Awaited<ReturnType<typeof readInputs>>,
  state: Receipt,
  deadline: number,
  restored = false,
  entryObserved = false,
  refusalStage?: LegacyComposePublicationRefusal["stage"]
): Promise<Awaited<ReturnType<typeof readInputs>>> {
  if (!loaded.inputs.retainedRouting) {
    return loaded;
  }
  if (
    state.pendingOperation !== null ||
    state.routingOperation?.disposition === "prospective"
  ) {
    refuse("E_LEGACY_ADOPTION_BUSY");
  }
  return await assertRetainedRouteState(
    ctx,
    loaded,
    "stopped",
    deadline,
    async (current) => {
      // Rollback's stop proof is rollback's read: it releases the generated
      // env override and Hack's internal override like every other rollback
      // read, so a changed one never blocks restoring the originals.
      const fresh = await readInputs(
        current,
        state.prepared ?? refuse(),
        false,
        "verify",
        restored ? "released" : "bound"
      );
      await requireStopped(current, fresh.inputs.binding);
      if (restored) {
        await requireRestoredRoutingSourceInputs(current, fresh);
      }
      await requireReceiptSnapshot(current, state);
      cancelled(current.signal);
      if (Date.now() >= deadline) {
        refuseRoutingProofDeadline(refusalStage);
      }
      return fresh;
    },
    entryObserved,
    refusalStage
  );
}

type MutationOptions = Parameters<
  LegacyComposeAdoptedGenerationStore["withMutation"]
>[0];
function requireMutationDeadline(
  captured: MutationOptions,
  plan: LegacyComposeRetainedPlan
) {
  if (
    legacyComposeRetainedOrdered(plan) ||
    captured.generation.report.adoption_generation_version === 8 ||
    captured.generation.report.adoption_generation_version === 9 ||
    captured.generation.report.adoption_generation_version === 12 ||
    captured.generation.report.adoption_generation_version === 14
  ) {
    if (
      captured.deadline === undefined ||
      !Number.isFinite(captured.deadline)
    ) {
      refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
    }
    if (captured.deadline <= Date.now()) {
      refuseMutationDeadline();
    }
  }
}

/** New proof owners share one remaining clock; old receipt owners keep their prior budgets. */
function boundedMutationContext(ctx: Context, deadline: number) {
  function remaining() {
    cancelled(ctx.signal);
    const time = Math.floor(deadline - Date.now());
    if (time <= 0) {
      refuseMutationDeadline();
    }
    return time;
  }
  const initialRemaining = remaining();
  const controller = new AbortController();
  const abort = () => controller.abort();
  ctx.signal?.addEventListener("abort", abort, { once: true });
  const timer = setTimeout(function adoptionDeadlineAbort() {
    if (!controller.signal.aborted) {
      deadlineAborts.add(controller.signal);
      controller.abort();
    }
  }, initialRemaining);
  const bounded = {
    ...ctx,
    signal: controller.signal,
    get timeoutMs() {
      return Math.min(
        ctx.timeoutMs ?? LEGACY_ADOPTION_PROBE_PHASE_DEFAULT_MS,
        LEGACY_ADOPTION_PROBE_PHASE_MAX_MS,
        remaining()
      );
    },
    check: async () => {
      remaining();
      await ctx.check();
      remaining();
    },
  } satisfies Context;
  return {
    ctx: bounded,
    dispose: () => {
      clearTimeout(timer);
      ctx.signal?.removeEventListener("abort", abort);
    },
  };
}

function preparedReceiptVersion(
  version: Manifest["adoption_generation_version"],
  prior: Receipt,
  checkout: Checkout
): Receipt["adoption_receipt_version"] {
  if (version !== 1) {
    return version;
  }
  // A rolled-back proof owner must not label a later plain generation with its version.
  if (
    prior.adoption_receipt_version === 5 ||
    prior.adoption_receipt_version === 6 ||
    prior.adoption_receipt_version === 9 ||
    prior.adoption_receipt_version === 7 ||
    prior.adoption_receipt_version === 8 ||
    prior.adoption_receipt_version === 10 ||
    prior.adoption_receipt_version === 11 ||
    prior.adoption_receipt_version === 12 ||
    prior.adoption_receipt_version === 13 ||
    prior.adoption_receipt_version === 14
  ) {
    return "kind" in checkout.git ? 2 : 1;
  }
  return prior.adoption_receipt_version;
}
function mutationPublication(
  state: Receipt,
  owned: Anchor | undefined,
  preparationStop: boolean
): Publication | null {
  const selected = preparationStop
    ? state.prepared
    : state.publication?.generation;
  if (
    !(owned && selected) ||
    JSON.stringify(owned) !== JSON.stringify(selected)
  ) {
    refuse();
  }
  if (preparationStop) {
    if (state.publication && state.publication.phase !== "rolled-back") {
      refuse();
    }
    return null;
  }
  if (state.publication?.phase !== "active") {
    refuse();
  }
  return state.publication;
}
async function requirePreparedSourceInputs(
  ctx: Context,
  loaded: Awaited<ReturnType<typeof readInputs>>
) {
  await requireFirstSliceLayout(ctx, loaded.inputs);
  if (!(await absent(join(ctx.root, ".hack/hack.project.json")))) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
  const selected = {
    id: loaded.manifest.id,
  };
  for (const location of originalLocations(
    ctx,
    selected,
    loaded.manifest,
    loaded.inputs
  )) {
    await requireOriginal(ctx, location.active, location, true);
  }
  await ctx.check();
}
/** Authenticated restoration preserves the original inode and bytes, while its
 * link/unlink transaction changes ctime. Initial preparation remains strict. */
async function requireRestoredRoutingSourceInputs(
  ctx: Context,
  loaded: Awaited<ReturnType<typeof readInputs>>
) {
  if (
    loaded.manifest.adoption_generation_version !== 14 ||
    loaded.inputs.retainedRouting !== true
  ) {
    refuse();
  }
  await requireFirstSliceLayout(ctx, loaded.inputs);
  if (!(await absent(join(ctx.root, ".hack/hack.project.json")))) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
  for (const location of originalLocations(
    ctx,
    { id: loaded.manifest.id },
    loaded.manifest,
    loaded.inputs
  )) {
    await requireOriginal(ctx, location.active, location);
  }
  await ctx.check();
}
async function requireMutationInputs(
  ctx: Context,
  active: Publication | null,
  loaded: Awaited<ReturnType<typeof readInputs>>
) {
  if (active) {
    await requireActiveCandidate(ctx, active, loaded.inputs);
    await requireFirstSliceLayout(ctx, loaded.inputs);
  } else {
    await requirePreparedSourceInputs(ctx, loaded);
  }
}
async function mutateRetainedContainers(
  original: Context,
  known: WeakMap<LegacyComposeAdoptedGeneration, Anchor>,
  captured: MutationOptions,
  preparationStop = false
): Promise<number> {
  if (!known.has(captured.generation)) {
    refuse();
  }
  if (
    ![5, 7, 8, 9, 10, 12, 14].includes(
      captured.generation.report.adoption_generation_version
    )
  ) {
    return await mutateRetainedContainersWithinBudget(
      original,
      known,
      captured,
      preparationStop
    );
  }
  const deadline = captured.deadline;
  if (
    deadline === undefined ||
    !Number.isSafeInteger(deadline) ||
    deadline <= Date.now() ||
    deadline > Date.now() + 3_600_000
  ) {
    refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
  }
  const bounded = boundedMutationContext(original, deadline);
  try {
    return await mutateRetainedContainersWithinBudget(
      bounded.ctx,
      known,
      captured,
      preparationStop
    );
  } catch (error: unknown) {
    cancelled(original.signal);
    // An observed drift keeps its own code. The owned timer can fire in the
    // rounded-down final millisecond; preserve expiry across every lower layer.
    if (
      (deadlineAborts.has(bounded.ctx.signal) || Date.now() >= deadline) &&
      !(
        error instanceof LegacyComposeAdoptedGenerationError &&
        (error.code === "E_LEGACY_ADOPTION_CHANGED" ||
          error.code === "E_LEGACY_ADOPTION_EDITED" ||
          error.code === "E_LEGACY_ADOPTION_INTERNAL_OVERRIDE")
      )
    ) {
      refuseMutationDeadline();
    }
    throw error;
  } finally {
    bounded.dispose();
  }
}

function requireRetainedCompletionState(opts: {
  readonly completed: Awaited<
    ReturnType<typeof inspectLegacyComposeContainerStates>
  >;
  readonly ids: ReadonlySet<string>;
  readonly jobIds: ReadonlySet<string | undefined>;
  readonly operation: AdoptionOperation;
}): void {
  if (
    opts.completed.some(
      (value) =>
        opts.ids.has(value.id) &&
        (value.paused ||
          value.running !==
            (opts.operation !== "stop" && !opts.jobIds.has(value.id)) ||
          !["created", "running", "exited"].includes(value.status))
    )
  ) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
}

function retainedMutationCommitFence(opts: {
  readonly ctx: Context;
  readonly owned: Anchor;
  readonly material: "verify" | "saved";
  readonly activePublication: ReturnType<typeof mutationPublication>;
  readonly state: Receipt;
  readonly ids: ReadonlySet<string>;
  readonly operation: AdoptionOperation;
  readonly requiresV7: boolean;
  readonly version: Manifest["adoption_generation_version"];
  readonly confirmV7Commit: () => Promise<void>;
}): { readonly beforeCommit: () => Promise<void> } | undefined {
  if (opts.requiresV7) {
    return { beforeCommit: opts.confirmV7Commit };
  }
  if (opts.version !== 8) {
    return undefined;
  }
  return {
    beforeCommit: async () => {
      const final = await readInputs(
        opts.ctx,
        opts.owned,
        false,
        opts.material
      );
      await requireMutationInputs(opts.ctx, opts.activePublication, final);
      requireRetainedCompletion({
        observed: await inspectLegacyComposeContainerStates({
          binding: final.inputs.binding,
          signal: opts.ctx.signal,
          timeoutMs: opts.ctx.timeoutMs,
        }),
        ids: opts.ids,
        operation: opts.operation,
      });
      await requireReceiptSnapshot(opts.ctx, opts.state);
    },
  };
}

async function mutateRetainedContainersWithinBudget(
  ctx: Context,
  known: WeakMap<LegacyComposeAdoptedGeneration, Anchor>,
  captured: MutationOptions,
  preparationStop = false
): Promise<number> {
  let state = await publicationState(ctx);
  requireStablePublication(state);
  state = await repinActiveCandidate(ctx, state);
  const owned = known.get(captured.generation);
  const activePublication = mutationPublication(state, owned, preparationStop);
  if (!owned) {
    refuse();
  }
  const material = captured.operation === "stop" ? "saved" : "verify";
  const loaded = await readInputs(ctx, owned, false, material);
  await requireMutationInputs(ctx, activePublication, loaded);
  const routing = loaded.inputs.retainedRouting === true;
  if (routing && state.routingHandoff !== "held") {
    refuse("E_LEGACY_ADOPTION_BUSY");
  }
  const priorUnknown =
    routing &&
    captured.recover === true &&
    state.routingOperation?.disposition === "prospective";
  const routeClaims = routing
    ? await openRetainedRoutingClaims(ctx, owned.id, loaded.inputs.binding)
    : undefined;
  let routeAttempt: NativeComposeRouteAttempt | undefined;
  try {
    if (routeClaims && loaded.manifest.routingClaims) {
      await routeClaims.compact({
        references: [
          loaded.manifest.routingClaims,
          ...(state.routingOperation ? [state.routingOperation.reference] : []),
        ],
      });
    }
    await admitCandidate(ctx, loaded.inputs, captured.binary);
    const services = loaded.inputs.binding.containers.map(
      (container) => container.service
    );
    const selectedServices = captured.services.length
      ? captured.services
      : services;
    const retainedPlan = legacyComposeRetainedPlan(
      JSON.parse(loaded.inputs.candidateText)
    );
    if (
      (legacyComposeRetainedOrdered(retainedPlan) ||
        loaded.inputs.retainedBuild ||
        loaded.inputs.retainedSourceBind ||
        loaded.manifest.adoption_generation_version === 8 ||
        routing) &&
      JSON.stringify([...selectedServices].sort()) !==
        JSON.stringify([...services].sort())
    ) {
      refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
    }
    validateMutationSelection(
      state,
      { ...captured, services: selectedServices },
      services
    );
    const observed = await inspectLegacyComposeContainerStates({
      binding: loaded.inputs.binding,
      signal: ctx.signal,
      timeoutMs: ctx.timeoutMs,
    });
    if (
      observed.some(
        (value) =>
          value.paused ||
          !["created", "running", "exited"].includes(value.status)
      )
    ) {
      refuse("E_LEGACY_ADOPTION_UNSUPPORTED");
    }
    if (!captured.recover) {
      requireMutationDeadline(captured, retainedPlan);
      routeAttempt = routeClaims
        ? await routeClaims.acquire({
            generationIdentity: owned.id,
            hostnames: retainedRoutingIntent(loaded.inputs).routes.flatMap(
              (route) => route.origins.map((origin) => new URL(origin).hostname)
            ),
          })
        : undefined;
      state = await save(
        ctx,
        {
          ...state,
          pendingOperation: {
            generation: owned,
            operation: captured.operation,
            services: selectedServices,
          },
          ...(routeAttempt
            ? {
                routingOperation: {
                  generation: owned,
                  token: token(),
                  reference: routeAttempt.reference,
                  disposition: "prospective" as const,
                  code: null,
                },
              }
            : {}),
        },
        state
      );
    } else if (routing) {
      const previous = state.routingOperation;
      if (
        !previous ||
        JSON.stringify(previous.generation) !== JSON.stringify(owned) ||
        !routeClaims
      ) {
        refuse();
      }
      routeAttempt = await routeClaims.reopen(previous.reference);
      await routeClaims.assertHeld(previous.reference);
      if (!priorUnknown) {
        state = await save(
          ctx,
          {
            ...state,
            routingOperation: {
              ...previous,
              disposition: "prospective",
              code: null,
            },
          },
          state
        );
      }
    }
    if (routeClaims && routeAttempt && !captured.recover) {
      await routeClaims.markEffectsPossible(routeAttempt);
    }
    if (routing) {
      // Since the first read Hack only compacted and acquired its own route
      // claim and committed its private receipt. This read rechecks source,
      // receipt and claim authority from disk with that read's Docker facts.
      // The routing runner's complete fresh read directly before the engine
      // call stays (HACK-2986).
      await readWithObservation(
        ctx,
        observationOf(loaded),
        async (current) => await readInputs(current, owned, false, material)
      );
    } else {
      await readInputs(ctx, owned, false, material);
    }
    await requireMutationInputs(ctx, activePublication, loaded);
    await requireReceiptSnapshot(ctx, state);
    requireMutationDeadline(captured, retainedPlan);
    let callbackOpen = true;
    const assertActive = () => {
      if (!callbackOpen) {
        refuse();
      }
      cancelled(ctx.signal);
      requireMutationDeadline(captured, retainedPlan);
    };
    const privateInput = privateResult({
      configText: loaded.inputs.configText,
      composeText: loaded.inputs.composeText,
      candidateText: loaded.inputs.candidateText,
      binding: loaded.inputs.binding,
      ...(loaded.inputs.projectionMetadata
        ? { projectionMetadata: loaded.inputs.projectionMetadata }
        : {}),
      retainedPlan,
      ...(loaded.inputs.retainedBuild ? { retainedBuild: true as const } : {}),
      ...(routing ? { retainedRouting: true as const } : {}),
      ...(loaded.inputs.retainedSourceBind
        ? { retainedSourceBind: true as const }
        : {}),
      assertActive,
      assertFresh: async () => {
        assertActive();
        const current = await readInputs(ctx, owned, false, material);
        await requireMutationInputs(ctx, activePublication, current);
        await requireReceiptSnapshot(ctx, state);
        assertActive();
      },
    });
    let outcome: LegacyComposeRetainedOutcome;
    try {
      outcome = await captured.run(privateInput);
    } finally {
      callbackOpen = false;
    }
    if (routing) {
      const code = consumeLegacyComposeRoutingCompletion({
        outcome,
        input: privateInput,
        operation: captured.operation,
        deadline: captured.deadline ?? 0,
      });
      if (priorUnknown) {
        // A fresh stop cannot establish the disposition of an earlier unknown child.
        // No claim, receipt or original resource may be retired from engine absence.
        refuse("E_LEGACY_ADOPTION_BUSY");
      }
      const pendingRoute = state.routingOperation;
      if (!pendingRoute) {
        refuse();
      }
      state = await save(
        ctx,
        {
          ...state,
          routingOperation: { ...pendingRoute, disposition: "settled", code },
        },
        state
      );
      outcome = code;
    }
    await ctx.check();
    // The complete read after the engine effect. For a routed generation it is
    // also the observation the first routing proof enters with.
    let settledRead = await readInputs(ctx, owned, false, material);
    await requireMutationInputs(ctx, activePublication, loaded);
    const completed = await inspectLegacyComposeContainerStates({
      binding: loaded.inputs.binding,
      signal: ctx.signal,
      timeoutMs: ctx.timeoutMs,
    });
    const ids = new Set(
      loaded.inputs.binding.containers
        .filter((container) => selectedServices.includes(container.service))
        .map((container) => container.id)
    );
    if (typeof outcome === "number" && outcome !== 0) {
      return outcome;
    }
    const jobAttempts =
      retainedPlan.requiresV7 && captured.operation !== "stop"
        ? consumeLegacyComposeJobCompletion({
            outcome,
            plan: retainedPlan,
            binding: privateInput.binding,
            operation: captured.operation,
            deadline: captured.deadline ?? 0,
            assertFresh: privateInput.assertFresh,
          })
        : undefined;
    if (!jobAttempts && outcome !== 0) {
      refuse("E_LEGACY_ADOPTION_CHANGED");
    }
    const jobIds = new Set(
      retainedPlan.ordered
        .filter((item) => item.kind === "job")
        .map(
          (item) =>
            loaded.inputs.binding.containers.find(
              (container) => container.service === item.service
            )?.id
        )
    );
    requireRetainedCompletionState({
      completed,
      ids,
      jobIds,
      operation: captured.operation,
    });
    const confirmV7Commit = async () => {
      await readInputs(ctx, owned, false, material);
      await requireMutationInputs(ctx, activePublication, loaded);
      await requireReceiptSnapshot(ctx, state);
      if (jobAttempts) {
        const finalRows = legacyComposeJobStates({
          binding: loaded.inputs.binding,
          observed: await inspectLegacyComposeJobStates({
            binding: loaded.inputs.binding,
            signal: ctx.signal,
            timeoutMs: ctx.timeoutMs,
          }),
        });
        const serviceRequired = retainedPlan.ordered
          .filter((item) => item.kind !== "job")
          .map((item) => ({
            service: item.service,
            condition: item.healthy ? ("ready" as const) : ("started" as const),
          }));
        if (
          jobAttempts.length !== jobIds.size ||
          jobAttempts.some((attempt) => {
            const row = finalRows.find((item) => item.id === attempt.id);
            return (
              !(jobIds.has(attempt.id) && row) ||
              legacyComposeFreshJobResult({ attempt, observed: row }) !==
                "ready"
            );
          }) ||
          !legacyComposeRetainedReady({
            plan: retainedPlan,
            ids: new Map(
              loaded.inputs.binding.containers.map((item) => [
                item.service,
                item.id,
              ])
            ),
            observed: finalRows,
            required: serviceRequired,
          })
        ) {
          refuse("E_LEGACY_ADOPTION_CHANGED");
        }
      } else {
        await requireStopped(ctx, loaded.inputs.binding);
      }
      await readInputs(ctx, owned, false, material);
      await requireMutationInputs(ctx, activePublication, loaded);
      await requireReceiptSnapshot(ctx, state);
      await ctx.check();
      cancelled(ctx.signal);
      requireMutationDeadline(captured, retainedPlan);
    };
    if (
      !retainedPlan.requiresV7 &&
      retainedPlan.requiresV5 &&
      captured.operation !== "stop"
    ) {
      const readiness = await inspectLegacyComposeReadiness({
        binding: loaded.inputs.binding,
        signal: ctx.signal,
        timeoutMs: ctx.timeoutMs,
      });
      if (
        !legacyComposeRetainedReady({
          plan: retainedPlan,
          ids: new Map(
            loaded.inputs.binding.containers.map((container) => [
              container.service,
              container.id,
            ])
          ),
          observed: readiness,
        })
      ) {
        refuse("E_LEGACY_ADOPTION_CHANGED");
      }
      settledRead = await readInputs(ctx, owned, false, material);
      await requireMutationInputs(ctx, activePublication, loaded);
    }
    requireMutationDeadline(captured, retainedPlan);
    // Each routing proof ends with a complete fresh read, and that exit is the
    // last read before the claim completion or the receipt commit it guards.
    // The first proof enters with the read taken after the engine effect: only
    // one container state read and Hack's own claim file reads lie between.
    // The second enters with the first proof's exit: only Hack's claim
    // completion and its staged receipt lie between. Neither changes a Docker
    // fact, the saved manifest or the runtime configuration, and each entry
    // still rechecks source, receipt and claim authority from disk (HACK-2986).
    let routeObserved = settledRead;
    const confirmRoutingCommit = async () => {
      routeObserved = await assertRetainedRouteState(
        ctx,
        routeObserved,
        captured.operation === "stop" ? "stopped" : "active",
        captured.deadline ?? 0,
        async (current) => {
          const fresh = await readInputs(current, owned);
          await requireMutationInputs(current, activePublication, fresh);
          await requireReceiptSnapshot(current, state);
          requireMutationDeadline(captured, retainedPlan);
          return fresh;
        },
        true
      );
      await requireReceiptSnapshot(ctx, state);
      requireMutationDeadline(captured, retainedPlan);
    };
    if (routeClaims && routeAttempt) {
      if (captured.recover) {
        await routeClaims.recoverRetainedStopped({
          references: [routeAttempt.reference],
          assertStopped: async (claim) => {
            requireRetainedClaimContext({
              inputs: loaded.inputs,
              generation: owned.id,
              claim,
            });
            await confirmRoutingCommit();
          },
        });
      } else {
        await routeClaims.complete({
          attempt: routeAttempt,
          assertTransition: confirmRoutingCommit,
        });
      }
    }
    let beforeCommit: (() => Promise<void>) | undefined;
    if (routing) {
      beforeCommit = confirmRoutingCommit;
    } else {
      beforeCommit = retainedMutationCommitFence({
        ctx,
        owned,
        material,
        activePublication,
        state,
        ids,
        operation: captured.operation,
        requiresV7: retainedPlan.requiresV7 === true,
        version: loaded.manifest.adoption_generation_version,
        confirmV7Commit,
      })?.beforeCommit;
    }
    await save(
      ctx,
      { ...state, pendingOperation: null },
      state,
      beforeCommit ? { beforeCommit } : undefined
    );
    if (routeClaims && routeAttempt && loaded.manifest.routingClaims) {
      try {
        await routeClaims.compact({
          references: [loaded.manifest.routingClaims, routeAttempt.reference],
        });
      } catch {
        // The receipt is settled. Cleanup retries on the next operation and
        // cannot change the outcome of the already committed lifecycle effect.
      }
    }
    return 0;
  } finally {
    await routeClaims?.close();
  }
}

function requireRetainedCompletion(opts: {
  readonly observed: readonly LegacyComposeContainerState[];
  readonly ids: ReadonlySet<string>;
  readonly operation: AdoptionOperation;
}): void {
  if (
    opts.observed.some(
      (value) =>
        opts.ids.has(value.id) &&
        (value.paused ||
          value.running !== (opts.operation !== "stop") ||
          !["created", "running", "exited"].includes(value.status))
    )
  ) {
    refuse("E_LEGACY_ADOPTION_CHANGED");
  }
}

/**
 * Durable preparation and explicit stopped format transition. Uses the same
 * bounded private file/lock authority as native generations, with a distinct
 * receipt/type/path and the original legacy resource owner. Saved reads need no
 * current authored files, env values or keys. Format publication holds the exact originals for rollback. Engine effects are
 * accepted only through a pending retained-resource operation; labels and data
 * names are never regenerated.
 * Cooperative leases and rechecks cannot freeze Docker or external editors.
 */
export async function openLegacyComposeAdoptedGenerationStore(input: {
  readonly projectRoot: string;
  readonly requestedBranch?: string;
  readonly mode?: "prepare" | "saved";
  readonly signal?: AbortSignal;
  /** Explicit bound of each inspection phase; see {@link legacyAdoptionProbePhaseMs}. */
  readonly timeoutMs?: number;
  /**
   * Caller deadline (epoch ms, `Date.now()` clock). Every inspection phase is
   * bounded by its remaining time and its expiry refuses as
   * `E_LEGACY_ADOPTION_DEADLINE`, never as invalid state.
   */
  readonly deadline?: number;
}): Promise<LegacyComposeAdoptedGenerationStore> {
  const directories: HeldDirectory[] = [];
  let signal: AbortSignal | undefined;
  let deadline: number | undefined;
  try {
    if (
      !isRecord(input) ||
      typeof input.projectRoot !== "string" ||
      !input.projectRoot.length ||
      input.projectRoot.includes("\0") ||
      (input.signal !== undefined && !(input.signal instanceof AbortSignal)) ||
      (input.mode !== undefined &&
        !["prepare", "saved"].includes(input.mode)) ||
      !acceptedDeadline(input.deadline) ||
      (input.requestedBranch !== undefined &&
        (typeof input.requestedBranch !== "string" ||
          !input.requestedBranch.trim() ||
          input.requestedBranch.includes("\0")))
    ) {
      refuse();
    }
    const root = resolve(input.projectRoot),
      mode = input.mode ?? "prepare";
    signal = input.signal;
    deadline = input.deadline;
    const timeoutMs = input.timeoutMs,
      capturedRoute = route(),
      routingRoot = join(resolveGlobalHackDir(), "compose-routing");
    cancelled(signal);
    for (const path of [root, join(root, ".hack")]) {
      directories.push(await holdProjectDirectory(path));
    }
    const gitCheckout = await acquireLegacyComposeAdoptionCheckout({
      projectRoot: root,
      signal,
    });
    directories.push(...gitCheckout.directories);
    const rootInfo = directories[0]?.info,
      projectInfo = directories[1]?.info;
    if (!(rootInfo && projectInfo)) {
      refuse();
    }
    const checkout: Checkout = {
      root: fileIdentity(rootInfo),
      project: fileIdentity(projectInfo),
      git: gitCheckout.identity,
    };
    const internal = join(root, ".hack/.internal");
    if (mode !== "saved") {
      try {
        await mkdir(internal, { mode: 0o700 });
      } catch (error: unknown) {
        if (!hasCode(error, "EEXIST")) {
          throw error;
        }
      }
    }
    directories.push(await holdDirectory(internal, false));
    const owned = async (path: string) =>
      mode === "saved"
        ? await holdDirectory(path, true)
        : await privateDirectory(path);
    const stateRoot = join(internal, "legacy-compose-adoption-v1");
    directories.push(await owned(stateRoot));
    const ignorePath = join(stateRoot, ".gitignore"),
      ignore = await privateIgnore(ignorePath, mode !== "saved");
    const generationsRoot = join(stateRoot, "generations");
    directories.push(await owned(generationsRoot));
    const receiptPath = join(stateRoot, "receipt.json");
    let closed = false;
    const sourceBind: Context["sourceBind"] = {};
    const check = async () => {
      cancelled(signal);
      if (closed || route() !== capturedRoute) {
        refuse("E_LEGACY_ADOPTION_CHANGED");
      }
      await recheckDirectories(directories);
      // That batch holds the checkout's folders, so the checkout does not
      // recheck a `.git` directory a second time directly after it.
      await gitCheckout.assertFresh({ directoriesRechecked: true });
      const currentIgnore = await readPrivate(ignorePath, 2);
      if (
        !sameFile(ignore.info, currentIgnore.info) ||
        ignore.text !== currentIgnore.text
      ) {
        refuse();
      }
      await sourceBind.current?.lease.assertDirectoriesFresh({ signal });
    };
    const ctx: Context = {
      root,
      routingRoot,
      checkout,
      directories,
      stateRoot,
      generationsRoot,
      receiptPath,
      signal,
      get timeoutMs() {
        return legacyAdoptionProbePhaseMs({
          timeoutMs,
          deadline,
          now: Date.now(),
        });
      },
      requestedBranch: input.requestedBranch,
      check,
      sourceBind,
      receiptSnapshots: new WeakMap(),
    };
    const lock = createNativeComposePrivateMutationLock({
      lockPath: join(stateRoot, "mutation.lock"),
      recoveryPath: join(stateRoot, "recovery.lock"),
      parent: directories.at(-2),
      check,
    });
    const initialize = async () => {
      try {
        receipt((await json(receiptPath)).value, checkout);
      } catch (error: unknown) {
        if (mode === "saved" || !hasCode(error, "ENOENT")) {
          throw error;
        }
        await writeExclusive(
          receiptPath,
          JSON.stringify({
            adoption_receipt_version: "kind" in checkout.git ? 2 : 1,
            kind: KIND,
            checkout,
            prepared: null,
            publication: null,
            pendingOperation: null,
          })
        );
        await synchronizeDirectories(directories);
      }
    };
    if (mode === "saved") {
      await initialize();
    } else {
      await lock.withLock(initialize);
    }
    const known = new WeakMap<LegacyComposeAdoptedGeneration, Anchor>();
    const selected = async () => {
      await check();
      return (await publicationState(ctx)).prepared;
    };
    const result: LegacyComposeAdoptedGenerationStore = {
      async prepare(opts = {}) {
        try {
          const binary = opts.binary;
          if (mode === "saved") {
            refuse();
          }
          return await lock.withLock(async () => {
            const prior = await publicationState(ctx);
            requireNoPendingOperation(prior);
            if (
              prior.publication !== null &&
              prior.publication.phase !== "rolled-back"
            ) {
              refuse("E_LEGACY_ADOPTION_BUSY");
            }
            if (prior.adoption_receipt_version === 13 && prior.prepared) {
              await readInputs(ctx, prior.prepared);
            }
            const previous = sourceBind.current;
            if (previous) {
              if (
                !prior.prepared ||
                JSON.stringify(previous.generation) !==
                  JSON.stringify(prior.prepared)
              ) {
                refuse("E_LEGACY_ADOPTION_CHANGED");
              }
              await previous.lease.close();
              sourceBind.current = undefined;
            }
            const { generation: generated, settle } = await prepare(
              ctx,
              binary
            );
            // Until the receipt names the new generation, nothing else names
            // its route claim. A refusal of the read or of the save before
            // its commit rolls the claim back; a refusal after the commit
            // keeps it, because the receipt then names it (HACK-2987).
            let saved = false;
            try {
              const loaded = await readInputs(ctx, generated, true);
              await save(
                ctx,
                {
                  adoption_receipt_version: preparedReceiptVersion(
                    loaded.manifest.adoption_generation_version,
                    prior,
                    checkout
                  ),
                  kind: KIND,
                  checkout,
                  prepared: generated,
                  publication: null,
                  pendingOperation: null,
                  ...(loaded.manifest.adoption_generation_version === 14
                    ? {
                        routingOperation: null,
                        routingHandoff: "held" as const,
                      }
                    : {}),
                },
                prior,
                {
                  ...(loaded.manifest.adoption_generation_version === 8
                    ? {
                        beforeCommit: async () => {
                          await readInputs(ctx, generated, true);
                        },
                      }
                    : {}),
                  committed: () => {
                    saved = true;
                  },
                }
              );
              return claim(
                generated,
                known,
                loaded.manifest.binding,
                "prepared",
                loaded.manifest.adoption_generation_version
              );
            } finally {
              await settle(saved);
            }
          });
        } catch (error: unknown) {
          translate(error, signal, deadline);
        }
      },
      async loadPrepared(opts = {}) {
        try {
          const state = await publicationState(ctx);
          requireStablePublication(state);
          if (!opts.recoverOperation) {
            requireNoPendingOperation(state);
          }
          const current = await selected();
          if (!current) {
            return null;
          }
          const loaded = await readInputs(ctx, current, false, "saved");
          return claim(
            current,
            known,
            loaded.manifest.binding,
            "prepared",
            loaded.manifest.adoption_generation_version
          );
        } catch (error: unknown) {
          translate(error, signal, deadline);
        }
      },
      async loadActive(opts = {}) {
        try {
          const state = await publicationState(ctx);
          requireStablePublication(state);
          if (!opts.recoverOperation) {
            requireNoPendingOperation(state);
          }
          if (state.publication?.phase !== "active") {
            return null;
          }
          const loaded = await loadSavedActive(
            ctx,
            state.publication.generation
          );
          // Lock-free read: identical bytes in a new inode are accepted here
          // and re-pinned by the next locked operation (HACK-2905).
          await requireActiveCandidate(ctx, state.publication, loaded.inputs, {
            drift: true,
          });
          return claim(
            state.publication.generation,
            known,
            loaded.manifest.binding,
            "active",
            loaded.manifest.adoption_generation_version
          );
        } catch (error: unknown) {
          translate(error, signal, deadline);
        }
      },
      async publish(opts) {
        try {
          const generation = opts.generation,
            binary = opts.binary;
          await lock.withLock(async () => {
            const state = await publicationState(ctx),
              owned = known.get(generation);
            requireNoPendingOperation(state);
            if (
              !(owned && state.prepared) ||
              JSON.stringify(owned) !== JSON.stringify(state.prepared) ||
              (state.publication && state.publication.phase !== "rolled-back")
            ) {
              refuse();
            }
            const loaded = await readInputs(ctx, owned);
            if (
              loaded.inputs.retainedRouting &&
              state.routingHandoff !== "held"
            ) {
              refuse("E_LEGACY_ADOPTION_BUSY");
            }
            await requireFirstSliceLayout(ctx, loaded.inputs);
            await admitCandidate(ctx, loaded.inputs, binary);
            await requireStopped(ctx, loaded.inputs.binding);
            await requirePreparedSourceInputs(ctx, loaded);
            const publication: Publication = {
              generation: owned,
              phase: "switching",
              native: null,
            };
            const pending = await save(ctx, { ...state, publication }, state);
            await completePublication(ctx, pending, binary, loaded);
          });
        } catch (error: unknown) {
          translate(error, signal, deadline);
        }
      },
      async rollback() {
        try {
          return await lock.withLock(async () => {
            const prior = await publicationState(ctx);
            requireNoPendingOperation(prior);
            if (prior.publication?.phase !== "active") {
              refuse();
            }
            const state = await repinActiveCandidate(ctx, prior);
            if (state.publication?.phase !== "active") {
              refuse();
            }
            const loaded = await readInputs(
              ctx,
              state.publication.generation,
              false,
              "saved",
              "released"
            );
            await requireActiveCandidate(
              ctx,
              state.publication,
              loaded.inputs,
              { edited: true }
            );
            await requireStopped(ctx, loaded.inputs.binding);
            const next: Receipt = {
              ...state,
              publication: { ...state.publication, phase: "rolling-back" },
            };
            const pending = await save(ctx, next, state);
            return { archivedEdit: await completeRollback(ctx, pending) };
          });
        } catch (error: unknown) {
          translate(error, signal, deadline);
        }
      },
      async pendingSwitchEnvOverrideChanged() {
        try {
          const state = await publicationState(ctx);
          if (state.publication?.phase !== "switching") {
            return false;
          }
          const anchor = state.publication.generation;
          const saved = await json(
            join(ctx.generationsRoot, anchor.id, "manifest.json")
          );
          if (
            !sameFile(saved.info, anchor.manifest) ||
            hash(saved.text) !== anchor.manifest.hash
          ) {
            refuse();
          }
          const meta = manifest(saved.value, ctx.root, anchor.id);
          if (meta.projectionProof === undefined) {
            return false;
          }
          return await savedLegacyComposeEnvOverrideChanged({
            projectRoot: ctx.root,
            proof: meta.projectionProof,
            signal: ctx.signal,
          });
        } catch (error: unknown) {
          translate(error, signal);
        }
      },
      async repairPublication(opts) {
        try {
          const action = opts.action,
            binary = opts.binary;
          if (action !== "complete" && action !== "rollback") {
            refuse();
          }
          return await lock.withLock(async () => {
            let state = await publicationState(ctx);
            if (!(state.publication && pending(state))) {
              refuse();
            }
            if (
              action === "rollback" &&
              state.publication.phase === "switching"
            ) {
              const next: Receipt = {
                ...state,
                publication: { ...state.publication, phase: "rolling-back" },
              };
              state = await save(ctx, next, state);
            }
            if (action === "rollback") {
              state = await repinActiveCandidate(ctx, state);
              return { archivedEdit: await completeRollback(ctx, state) };
            }
            await completePublication(ctx, state, binary);
            return { archivedEdit: null };
          });
        } catch (error: unknown) {
          translate(error, signal, deadline);
        }
      },
      async withLease(opts) {
        try {
          const captured = { ...opts };
          return await lock.withLock(async () => {
            if (
              captured.material !== undefined &&
              captured.material !== "verify" &&
              captured.material !== "saved"
            ) {
              refuse();
            }
            const observed = await publicationState(ctx);
            requireStablePublication(observed);
            requireNoPendingOperation(observed);
            const publication = await repinActiveCandidate(ctx, observed);
            const current = await selected(),
              selectedAnchor = known.get(captured.generation);
            if (
              !(current && selectedAnchor) ||
              JSON.stringify(current) !== JSON.stringify(selectedAnchor)
            ) {
              refuse();
            }
            const loaded = await readInputs(
              ctx,
              current,
              false,
              captured.material ?? "verify"
            );
            if (publication.publication?.phase === "active") {
              await requireActiveCandidate(
                ctx,
                publication.publication,
                loaded.inputs
              );
            }
            await requireReceiptSnapshot(ctx, publication);
            const value = await captured.run(loaded.inputs);
            await readInputs(
              ctx,
              current,
              false,
              captured.material ?? "verify"
            );
            if (publication.publication?.phase === "active") {
              await requireActiveCandidate(
                ctx,
                publication.publication,
                loaded.inputs
              );
            }
            if (
              JSON.stringify(await publicationState(ctx)) !==
              JSON.stringify(publication)
            ) {
              refuse();
            }
            if (sourceBind.current) {
              await requireReceiptSnapshot(ctx, publication);
            }
            return value;
          });
        } catch (error: unknown) {
          translate(error, signal, deadline);
        }
      },
      async withMutation(opts) {
        try {
          const captured = { ...opts, services: [...opts.services] };
          return await lock.withLock(
            async () => await mutateRetainedContainers(ctx, known, captured)
          );
        } catch (error: unknown) {
          translate(error, signal, deadline);
        }
      },
      async withPreparationStop(opts) {
        try {
          const captured = {
            ...opts,
            operation: "stop" as const,
            services: [],
          };
          return await lock.withLock(
            async () =>
              await mutateRetainedContainers(ctx, known, captured, true)
          );
        } catch (error: unknown) {
          translate(error, signal, deadline);
        }
      },
      async recoverInterruptedLock() {
        try {
          await lock.recoverInterruptedLock();
        } catch (error: unknown) {
          translate(error, signal, deadline);
        }
      },
      async close() {
        closed = true;
        await sourceBind.current?.lease.close();
        sourceBind.current = undefined;
        await Promise.all(
          directories.map((directory) => directory.file.close())
        );
      },
    };
    for (const key of Object.keys(result)) {
      Object.defineProperty(result, key, { enumerable: false });
    }
    return Object.freeze(result);
  } catch (error: unknown) {
    await Promise.all(directories.map((directory) => directory.file.close()));
    translate(error, signal, deadline);
  }
}

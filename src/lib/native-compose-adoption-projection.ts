import { createHash } from "node:crypto";
import type { Stats } from "node:fs";
import { lstat, opendir } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { DEFAULT_PROJECT_TLD } from "../constants.ts";
import { internalOverrideStorePath } from "./compose-internal-override-store.ts";
import {
  classifyComposeEnvOverrideText,
  EMPTY_COMPOSE_ENV_REFERENCE_OVERRIDE,
  renderComposeEnvReferenceOverride,
  renderManagedComposeEnvOverride,
} from "./compose-managed-env.ts";
import { resolveGlobalHackDir } from "./config-paths.ts";
import { isRecord } from "./guards.ts";
import {
  legacyComposeAdoptionCandidateSupported,
  legacyComposeAdoptionManagedReadLayoutSupported,
} from "./native-compose-adoption-contract.ts";
import {
  assertLegacyAdoptionManagedDocument,
  LegacyAdoptionManagedEnvAdmission,
} from "./native-compose-adoption-env-inputs.ts";
import {
  assertSavedLegacyAdoptionLocalInputs,
  retainLegacyAdoptionLocalRefusal,
} from "./native-compose-adoption-local.ts";
import { legacyComposeRoutingResolutionMatches } from "./native-compose-adoption-routing-resolution.ts";
import {
  hasCode,
  holdDirectory,
  keys,
  recheckDirectories,
} from "./native-compose-private-state.ts";
import {
  NATIVE_CONFIG_INPUT_LIMIT,
  NativeConfigCompilerError,
} from "./native-config-compiler.ts";
import {
  acquireLegacyAdoptionSourceInputs,
  acquireNativeConfigImportInputs,
  type NativeConfigImportInputs,
  privateNativeConfigImportSourceProof,
  readNativeConfigImportSourceFile,
} from "./native-config-import-inputs.ts";
import { parseImportDocument } from "./native-config-import-parser.ts";
import {
  freezeImportValue,
  mapLegacyNativeRetainedRouting,
  mapLegacyNativeStorageAdoption,
} from "./native-config-import-plan.ts";
import { mapLegacyComposeRouting } from "./native-config-import-routing.ts";
import { acquireManagedProjectEnvFile } from "./native-project-inputs.ts";
import { parseNativeRoutingResolution } from "./native-routing-plan-protocol.ts";
import { defaultProjectSlugFromPath } from "./project.ts";
import {
  acquireProjectEnvForLegacyAdoption,
  assertSavedLegacyAdoptionEnvRevision,
  type NativeProjectEnvExecutionAcquisition,
  privateLegacyAdoptionEnvRevision,
} from "./project-env-config.ts";
import { buildRuntimeHostMetadataOverride } from "./runtime-host-metadata.ts";
import {
  resolveVerifiedPrimaryWorktreeRoot,
  shouldInheritPrimaryLocalInputs,
} from "./worktree-local-config.ts";

const FILES = [
  "compose.runtime.override.yml",
  "compose.env.override.yml",
] as const;
const ENV_OVERRIDE_FILE = "compose.env.override.yml";
const ENV_OVERRIDE_INDEX = FILES.indexOf(ENV_OVERRIDE_FILE);
const SHA256_DIGEST = /^[a-f0-9]{64}$/;
const CONSTRUCTION_TOKEN = Symbol("legacy-adoption-projection");
const ownedProjections = new WeakSet<object>();
type Source = Extract<NativeConfigImportInputs, { readonly ok: true }>;
type GeneratedFile = {
  readonly path: string;
  readonly text: string;
  readonly info: Stats;
};
type Generated = {
  readonly directory: { readonly dev: number; readonly ino: number } | null;
  readonly files: readonly (GeneratedFile | null)[];
  /**
   * Hack's internal Compose override for the base instance (DNS, `*.hack`
   * host entries, local CA trust), which `hack up` keeps in Hack's home
   * (`compose-internal-override-store.ts`) and passes between the project's
   * Compose file and the runtime override. `undefined`: not considered, the
   * shape of a proof saved before Hack bound it, or rollback's release.
   */
  readonly internal?: GeneratedFile | null;
};

/**
 * The internal override no longer matches the entry a saved proof bound, while
 * every other generated input still does. Unlike the generic refusal it names
 * the file, so the user knows what changed; it carries no values. The saved
 * generation store turns it into its own code and adds the way out.
 */
export class LegacyAdoptionInternalOverrideChangedError extends Error {
  constructor() {
    super(
      "Hack's internal Compose override for this project (compose-overrides/<project>/@base.yml in Hack's home) changed since adoption; values omitted."
    );
    this.name = "LegacyAdoptionInternalOverrideChangedError";
  }
}

/** Where `hack up` keeps the base instance's internal override. */
export function legacyAdoptionInternalOverridePath(
  projectRoot: string
): string {
  return internalOverrideStorePath({
    hackHome: resolveGlobalHackDir(),
    projectDir: join(projectRoot, ".hack"),
    branch: null,
  });
}
function refuse(): never {
  throw new Error(
    "Legacy generated-source projection refused: sources are unsupported, unsafe or changed; values omitted."
  );
}
function check(signal?: AbortSignal) {
  if (signal?.aborted) {
    throw new NativeConfigCompilerError(
      "E_COMPILER_CANCELLED",
      "Legacy generated-source projection was cancelled; values omitted."
    );
  }
}
function redact(error: unknown): never {
  retainLegacyAdoptionLocalRefusal(error);
  if (error instanceof LegacyAdoptionInternalOverrideChangedError) {
    throw error;
  }
  if (
    error instanceof NativeConfigCompilerError &&
    error.code === "E_COMPILER_CANCELLED"
  ) {
    throw new NativeConfigCompilerError(
      "E_COMPILER_CANCELLED",
      "Legacy generated-source projection was cancelled; values omitted."
    );
  }
  refuse();
}
function fileRevision(file: GeneratedFile | null) {
  return file === null
    ? null
    : {
        text: file.text,
        dev: file.info.dev,
        ino: file.info.ino,
        size: file.info.size,
        mode: file.info.mode,
        nlink: file.info.nlink,
        mtimeMs: file.info.mtimeMs,
        ctimeMs: file.info.ctimeMs,
        uid: file.info.uid,
      };
}
function revision(generated: Generated): string {
  return JSON.stringify({
    directory: generated.directory,
    files: generated.files.map(fileRevision),
    ...(generated.internal === undefined
      ? {}
      : { internal: fileRevision(generated.internal) }),
  });
}

function digest(text: string): string {
  return createHash("sha256").update(text).digest("hex");
}
function fileProof(file: GeneratedFile) {
  const info = file.info;
  return {
    hash: digest(file.text),
    info: {
      dev: info.dev,
      ino: info.ino,
      mode: info.mode,
      nlink: info.nlink,
      size: info.size,
      mtimeMs: info.mtimeMs,
      ctimeMs: info.ctimeMs,
      uid: info.uid,
    },
  };
}
function generatedProof(generated: Generated) {
  return {
    directory: generated.directory,
    files: generated.files.map((file) => (file ? fileProof(file) : null)),
    // Absent from proofs saved before Hack bound the internal override, so
    // those keep comparing exactly; `null` binds its absence.
    ...(generated.internal === undefined
      ? {}
      : {
          internal: generated.internal
            ? {
                path: generated.internal.path,
                ...fileProof(generated.internal),
              }
            : null,
        }),
  };
}
/**
 * How a saved proof treats the internal override: `bound` when preparation
 * recorded it (present or absent), `legacy` for a proof saved before Hack
 * bound it, which keeps that proof's exact shape.
 */
function savedInternalMode(generated: unknown): "bound" | "legacy" {
  if (!(isRecord(generated) && Object.hasOwn(generated, "internal"))) {
    return "legacy";
  }
  const internal = generated.internal;
  if (
    !(
      internal === null ||
      (isRecord(internal) &&
        typeof internal.path === "string" &&
        typeof internal.hash === "string" &&
        SHA256_DIGEST.test(internal.hash))
    )
  ) {
    refuse();
  }
  return "bound";
}
/** A proof without its internal override entry, for reads that release it. */
function withoutInternal(proof: unknown): unknown {
  if (!isRecord(proof)) {
    refuse();
  }
  const { internal: _released, ...rest } = proof;
  return rest;
}
/** The saved internal override path, for the containers' `config_files`. */
function savedInternalPath(generated: unknown): string | null {
  return isRecord(generated) &&
    isRecord(generated.internal) &&
    typeof generated.internal.path === "string"
    ? generated.internal.path
    : null;
}
/**
 * A saved generated proof with its env override entry released, for rollback
 * only (HACK-1437). The directory identity and every other entry stay exact;
 * `bound` records whether preparation bound an env override at all, which
 * keeps its path in the containers' saved `config_files` list. The digest
 * also identifies the equivalent foreground alias when the file is gone.
 */
function releasedEnvOverrideProof(generated: unknown) {
  if (
    !(
      isRecord(generated) &&
      Array.isArray(generated.files) &&
      generated.files.length === FILES.length
    )
  ) {
    refuse();
  }
  const bound: unknown = generated.files[ENV_OVERRIDE_INDEX];
  if (!(bound === null || isRecord(bound))) {
    refuse();
  }
  const digest = bound?.hash;
  if (bound && (typeof digest !== "string" || !SHA256_DIGEST.test(digest))) {
    refuse();
  }
  return {
    proof: {
      ...generated,
      files: generated.files.map((file: unknown, index) =>
        index === ENV_OVERRIDE_INDEX ? null : file
      ),
    },
    bound: bound !== null,
    digest: typeof digest === "string" ? digest : undefined,
    files: generated.files as readonly unknown[],
  };
}
function privatePrimaryProof(
  provenance: Awaited<
    ReturnType<LegacyAdoptionManagedEnvAdmission["resolvePrivatePrimaryProof"]>
  >
) {
  return {
    primary: provenance.primary,
    inheritPrimaryLocal: provenance.inheritPrimaryLocal,
    ...(provenance.localInputs !== undefined
      ? { localInputs: provenance.localInputs }
      : {}),
  };
}
function primarySourceFactory(localInputs: unknown) {
  return localInputs === undefined
    ? acquireNativeConfigImportInputs
    : acquireLegacyAdoptionSourceInputs;
}

function projectionKeys(version: unknown): string {
  if (version === 3) {
    return "generated,inheritPrimaryLocal,localInputs,managedRevision,primary,projection_version,routingResolution";
  }
  if (version === 2) {
    return "generated,inheritPrimaryLocal,localInputs,managedRevision,primary,projection_version";
  }
  return "generated,inheritPrimaryLocal,managedRevision,primary,projection_version";
}
function projectionVersion(
  admission: LegacyAdoptionManagedEnvAdmission
): number {
  if (admission.routingResolution) {
    return 3;
  }
  return admission.localFields.length ? 2 : 1;
}
/** Validate and snapshot the bounded private envelope before any async recheck. */
function savedProjectionEnvelope(value: unknown) {
  const text = JSON.stringify(value);
  if (typeof text !== "string" || Buffer.byteLength(text) > 64 * 1024) {
    refuse();
  }
  const proof: unknown = JSON.parse(text);
  freezeImportValue(proof);
  if (
    !(
      isRecord(proof) &&
      keys(proof, projectionKeys(proof.projection_version)) &&
      (proof.projection_version === 1 ||
        (proof.projection_version === 3 &&
          (proof.localInputs === null || isRecord(proof.localInputs)) &&
          parseNativeRoutingResolution(proof.routingResolution) !== null) ||
        (proof.projection_version === 2 && isRecord(proof.localInputs))) &&
      typeof proof.managedRevision === "string" &&
      typeof proof.inheritPrimaryLocal === "boolean" &&
      isRecord(proof.generated)
    )
  ) {
    refuse();
  }
  const primary = proof.primary;
  if (
    !(
      primary === null ||
      (isRecord(primary) &&
        keys(primary, "projectRoot,proof") &&
        typeof primary.projectRoot === "string" &&
        isRecord(primary.proof))
    )
  ) {
    refuse();
  }
  return {
    managedRevision: proof.managedRevision,
    inheritPrimaryLocal: proof.inheritPrimaryLocal,
    generated: proof.generated,
    primary,
    localInputs:
      proof.projection_version === 2 ||
      (proof.projection_version === 3 && proof.localInputs !== null)
        ? proof.localInputs
        : undefined,
    routingResolution:
      proof.projection_version === 3
        ? parseNativeRoutingResolution(proof.routingResolution)
        : undefined,
  };
}

/**
 * Key-free saved consumption of an authenticated private manifest. The generation
 * owner must validate its receipt, checkout and original source artifacts first.
 * Only canonical generated paths and the verified linked primary are inspected;
 * source and managed-byte rechecks grant no fresh delivery or effect authority.
 * All returned compiler/resource inputs are non-enumerable.
 */
export async function readSavedLegacyComposeAdoptionProjection(opts: {
  readonly projectRoot: string;
  readonly configText: string;
  readonly composeText: string;
  readonly proof: unknown;
  readonly signal?: AbortSignal;
  readonly checkOwner: () => Promise<void>;
  /**
   * `bound` (the default) requires the generated env override's exact bytes
   * and identity. `released` is rollback's read: the override is neither read
   * nor required, because rollback never reads, executes, rewrites or removes
   * it; every other proof stays exact (HACK-1437, see
   * docs/reference/native-compose-adoption.md).
   */
  readonly envOverride?: "bound" | "released";
}) {
  try {
    const { projectRoot, configText, composeText, signal, checkOwner } = opts;
    const released = opts.envOverride === "released";
    if (
      (opts.envOverride !== undefined &&
        opts.envOverride !== "bound" &&
        !released) ||
      typeof projectRoot !== "string" ||
      projectRoot.includes("\0") ||
      resolve(projectRoot) !== projectRoot ||
      typeof configText !== "string" ||
      typeof composeText !== "string" ||
      Buffer.byteLength(configText) > NATIVE_CONFIG_INPUT_LIMIT ||
      Buffer.byteLength(composeText) > NATIVE_CONFIG_INPUT_LIMIT
    ) {
      refuse();
    }
    const proof = savedProjectionEnvelope(opts.proof);
    check(signal);
    const mapped = (
      proof.routingResolution
        ? mapLegacyNativeRetainedRouting
        : mapLegacyNativeStorageAdoption
    )({ configText, composeText });
    const candidate = mapped.candidate;
    if (
      !(
        candidate &&
        legacyComposeAdoptionCandidateSupported(candidate) &&
        isRecord(candidate.services)
      )
    ) {
      refuse();
    }
    const routing = proof.routingResolution
      ? mapLegacyComposeRouting({
          config: parseImportDocument({ text: configText, document: "config" })
            .value,
          compose: parseImportDocument({
            text: composeText,
            document: "compose",
          }).value,
        })?.intent
      : undefined;
    if (
      proof.routingResolution &&
      !(
        routing &&
        legacyComposeRoutingResolutionMatches({
          routing,
          resolution: proof.routingResolution,
        })
      )
    ) {
      refuse();
    }
    const selection = {
      projectRoot,
      overlay:
        isRecord(candidate.environment) &&
        typeof candidate.environment.default_overlay === "string"
          ? candidate.environment.default_overlay
          : null,
      inheritLocal: !(
        isRecord(candidate.worktree) &&
        candidate.worktree.inherit_local === false
      ),
      declaredWorkloadNames: Object.freeze(
        Object.keys(candidate.services).sort()
      ),
      signal,
    };
    const expectedPrimary = proof.primary;
    await checkOwner();
    const primaryRoot = proof.inheritPrimaryLocal
      ? await resolveVerifiedPrimaryWorktreeRoot({ projectRoot, signal })
      : null;
    if (primaryRoot !== (expectedPrimary?.projectRoot ?? null)) {
      refuse();
    }
    const primary = primaryRoot
      ? await primarySourceFactory(proof.localInputs)({
          projectRoot: primaryRoot,
          signal,
        })
      : null;
    if (
      primary &&
      (!primary.ok ||
        JSON.stringify(privateNativeConfigImportSourceProof(primary)) !==
          JSON.stringify(expectedPrimary?.proof))
    ) {
      refuse();
    }
    const assertRoot = async (current: {
      readonly projectRoot: string;
      readonly signal?: AbortSignal;
    }) => {
      check(signal);
      check(current.signal);
      await checkOwner();
      if (
        shouldInheritPrimaryLocalInputs(selection) !== proof.inheritPrimaryLocal
      ) {
        refuse();
      }
      if (
        current.projectRoot !== projectRoot &&
        current.projectRoot !== primaryRoot
      ) {
        refuse();
      }
      if (primary?.ok) {
        await primary.assertFresh({ signal: current.signal ?? signal });
      }
      if (proof.localInputs !== undefined) {
        await assertSavedLegacyAdoptionLocalInputs({
          projectRoot,
          primary: primary?.ok ? primary : null,
          proof: proof.localInputs,
          signal: current.signal ?? signal,
          checkOwner,
          retainedRouting: routing !== undefined,
        });
      }
      if (
        !(await legacyComposeAdoptionManagedReadLayoutSupported({
          projectRoot: current.projectRoot,
          signal: current.signal ?? signal,
          allowTypedLocal: proof.localInputs !== undefined,
        }))
      ) {
        refuse();
      }
      await checkOwner();
    };
    const metadata = await assertSavedLegacyAdoptionEnvRevision({
      selection,
      revision: proof.managedRevision,
      inputOwner: {
        assertRoot,
        acquireFile: async (current) => {
          await assertRoot(current);
          const bytes = await acquireManagedProjectEnvFile(current);
          if (bytes !== undefined) {
            assertLegacyAdoptionManagedDocument({
              bytes,
              filename: current.filename,
              declaredWorkloadNames: selection.declaredWorkloadNames,
            });
          }
          await assertRoot(current);
          return bytes;
        },
      },
    });
    // Rollback never reads, executes or rewrites the internal override, so it
    // is released with the env override; a changed one never blocks rollback.
    const internalMode = savedInternalMode(proof.generated);
    const generated = await acquireGenerated({
      projectRoot,
      assertFresh: checkOwner,
      signal,
      ...(released ? { releaseEnvOverride: true as const } : {}),
      internal: !released && internalMode === "bound" ? "bind" : "skip",
    });
    const releasedEnv = released
      ? releasedEnvOverrideProof(proof.generated)
      : undefined;
    const expected = releasedEnv
      ? withoutInternal(releasedEnv.proof)
      : proof.generated;
    const observed = generatedProof(generated);
    if (JSON.stringify(observed) !== JSON.stringify(expected)) {
      if (
        internalMode === "bound" &&
        !releasedEnv &&
        JSON.stringify(withoutInternal(observed)) ===
          JSON.stringify(withoutInternal(expected))
      ) {
        throw new LegacyAdoptionInternalOverrideChangedError();
      }
      refuse();
    }
    const internalPath = releasedEnv
      ? savedInternalPath(proof.generated)
      : (generated.internal?.path ?? null);
    const runtime = generated.files[0];
    const runtimeText = buildRuntimeHostMetadataOverride({
      composeYamls: [composeText],
      branch: null,
      devHost:
        routing?.devHost ??
        `${defaultProjectSlugFromPath(projectRoot)}.${DEFAULT_PROJECT_TLD}`,
      aliasHost: routing?.aliasHost ?? null,
      composeProject: String(candidate.name),
    });
    if (runtime && runtime.text !== runtimeText) {
      refuse();
    }
    // The bound bytes equal the form preparation matched: references from a
    // current writer, or an earlier version's literal values. A literal form
    // holds a value (resolved values never contain `$`), so it never
    // classifies as references. Private and value-free (HACK-1318).
    const envText = generated.files[ENV_OVERRIDE_INDEX]?.text;
    const literalEnvOverride =
      envText !== undefined &&
      classifyComposeEnvOverrideText(envText).kind !== "references";
    const result = {
      candidate: projectRuntimeFallbacks(candidate, runtime),
      literalEnvOverride,
      ...(proof.routingResolution
        ? { routingResolution: proof.routingResolution }
        : {}),
      metadata,
      releasedReferenceDigest: releasedEnv?.digest,
      // A released override keeps the saved path list that the containers'
      // `config_files` label records, without reading the file.
      composeFiles: [
        join(projectRoot, ".hack/docker-compose.yml"),
        ...(internalPath ? [internalPath] : []),
        ...generated.files.flatMap((file, index) => {
          if (file) {
            return [file.path];
          }
          return index === ENV_OVERRIDE_INDEX && releasedEnv?.bound
            ? [join(projectRoot, ".hack/.internal", ENV_OVERRIDE_FILE)]
            : [];
        }),
      ],
    };
    await checkOwner();
    check(signal);
    for (const [key, value] of Object.entries(result)) {
      freezeImportValue(value);
      Object.defineProperty(result, key, { enumerable: false });
    }
    return Object.freeze(result);
  } catch (error: unknown) {
    redact(error);
  }
}
/**
 * Hack's internal override for the base instance, read like the generated
 * files: a private regular file the user owns, or absent. It lives in Hack's
 * home, outside the project, at the one path `hack up` writes.
 */
async function acquireInternalOverride(opts: {
  readonly projectRoot: string;
  readonly signal?: AbortSignal;
}): Promise<GeneratedFile | null> {
  check(opts.signal);
  const selected = legacyAdoptionInternalOverridePath(opts.projectRoot);
  const info = await lstat(selected).catch((error: unknown) => {
    if (hasCode(error, "ENOENT")) {
      return null;
    }
    refuse();
  });
  if (info === null) {
    return null;
  }
  const parent = await lstat(dirname(selected));
  if (
    !(info.isFile() && parent.isDirectory()) ||
    parent.uid !== process.getuid?.() ||
    (parent.mode & 0o022) !== 0
  ) {
    refuse();
  }
  const read = await readNativeConfigImportSourceFile({
    path: selected,
    signal: opts.signal,
  });
  if (read.info.uid !== process.getuid?.() || (read.info.mode & 0o022) !== 0) {
    refuse();
  }
  return {
    path: selected,
    text: new TextDecoder("utf-8", { fatal: true }).decode(read.bytes),
    info: read.info,
  };
}

/** Acquire known generated inputs through existing descriptor owners; no writer or key lookup. */
async function acquireGenerated(opts: {
  readonly projectRoot: string;
  readonly assertFresh: (opts: {
    readonly signal?: AbortSignal;
  }) => Promise<void>;
  readonly signal?: AbortSignal;
  /** Leaves the env override unread and unobserved (a null entry). */
  readonly releaseEnvOverride?: true;
  /** Reads and binds Hack's internal override (`bind`), or leaves it out. */
  readonly internal?: "bind" | "skip";
}): Promise<Generated> {
  check(opts.signal);
  await opts.assertFresh(opts);
  await hasLegacyComposeGeneratedSources(opts.projectRoot, opts.signal);
  const internal =
    opts.internal === "bind"
      ? { internal: await acquireInternalOverride(opts) }
      : {};
  const path = join(opts.projectRoot, ".hack/.internal");
  const named = await lstat(path).catch((error: unknown) => {
    if (hasCode(error, "ENOENT")) {
      return null;
    }
    refuse();
  });
  if (named === null) {
    await opts.assertFresh(opts);
    return { directory: null, files: FILES.map(() => null), ...internal };
  }
  const directory = await holdDirectory(path, false);
  try {
    const files: (GeneratedFile | null)[] = [];
    for (const [index, filename] of FILES.entries()) {
      check(opts.signal);
      if (opts.releaseEnvOverride && index === ENV_OVERRIDE_INDEX) {
        files.push(null);
        continue;
      }
      const selected = join(path, filename);
      const info = await lstat(selected).catch((error: unknown) => {
        if (hasCode(error, "ENOENT")) {
          return null;
        }
        refuse();
      });
      if (info === null) {
        files.push(null);
        continue;
      }
      const read = await readNativeConfigImportSourceFile({
        path: selected,
        signal: opts.signal,
      });
      if (
        read.info.uid !== process.getuid?.() ||
        (read.info.mode & 0o022) !== 0
      ) {
        refuse();
      }
      files.push({
        path: selected,
        text: new TextDecoder("utf-8", { fatal: true }).decode(read.bytes),
        info: read.info,
      });
    }
    await recheckDirectories([directory]);
    await opts.assertFresh(opts);
    check(opts.signal);
    return {
      directory: { dev: directory.info.dev, ino: directory.info.ino },
      files,
      ...internal,
    };
  } finally {
    await directory.file.close();
  }
}

/**
 * Whether the generated env override no longer matches a saved projection
 * proof while its other generated inputs still do. Completing the pending
 * switch then refuses (its saved read binds the override's bytes and
 * identity, ctime included), and only rollback can release it (HACK-1437).
 * Read-only and value-free; refuses when another generated input changed,
 * since neither answer then names a command known to work.
 */
export async function savedLegacyComposeEnvOverrideChanged(opts: {
  readonly projectRoot: string;
  readonly proof: unknown;
  readonly signal?: AbortSignal;
}): Promise<boolean> {
  try {
    const saved = releasedEnvOverrideProof(
      savedProjectionEnvelope(opts.proof).generated
    );
    const fresh = (): Promise<void> => {
      check(opts.signal);
      return Promise.resolve();
    };
    const others = await acquireGenerated({
      projectRoot: opts.projectRoot,
      assertFresh: fresh,
      signal: opts.signal,
      releaseEnvOverride: true,
    });
    if (
      JSON.stringify(generatedProof(others)) !==
      JSON.stringify(withoutInternal(saved.proof))
    ) {
      refuse();
    }
    const current = await acquireGenerated({
      projectRoot: opts.projectRoot,
      assertFresh: fresh,
      signal: opts.signal,
    }).catch(() => null);
    if (current === null) {
      // The override is no longer a private regular file it can read.
      return true;
    }
    return (
      JSON.stringify(generatedProof(current).files[ENV_OVERRIDE_INDEX]) !==
      JSON.stringify(saved.files[ENV_OVERRIDE_INDEX])
    );
  } catch (error: unknown) {
    redact(error);
  }
}

/** Alternate generated authority remains outside this ordered branch-free slice. */
export async function hasLegacyComposeGeneratedSources(
  root: string,
  signal?: AbortSignal,
  allowSelectedBranch = false
): Promise<boolean> {
  check(signal);
  if (
    !allowSelectedBranch &&
    (await lstat(join(root, ".hack/.branch")).catch((error: unknown) => {
      if (hasCode(error, "ENOENT")) {
        return null;
      }
      refuse();
    }))
  ) {
    refuse();
  }
  const path = join(root, ".hack/.internal");
  const named = await lstat(path).catch((error: unknown) => {
    if (hasCode(error, "ENOENT")) {
      return null;
    }
    refuse();
  });
  if (!named) {
    check(signal);
    return false;
  }
  const held = await holdDirectory(path, false);
  try {
    const directory = await opendir(path);
    let count = 0;
    let found = false;
    for await (const entry of directory) {
      check(signal);
      const canonical = FILES.some((file) => file === entry.name);
      if (
        ++count > 4096 ||
        (entry.name.startsWith("compose.") && !(canonical && entry.isFile()))
      ) {
        refuse();
      }
      found ||= canonical;
    }
    await recheckDirectories([held]);
    check(signal);
    return found;
  } finally {
    await held.file.close();
  }
}

type Context = {
  readonly source: Source;
  readonly admission: LegacyAdoptionManagedEnvAdmission;
  readonly env: NativeProjectEnvExecutionAcquisition;
  readonly candidate: Record<string, unknown>;
  readonly serviceNames: readonly string[];
  readonly generated: Generated;
  readonly runtimeText: string | null;
  readonly signal?: AbortSignal;
};

/** Only deterministic generated runtime strings become authored fallbacks; managed values stay outside the candidate. */
function projectRuntimeFallbacks(
  candidate: Record<string, unknown>,
  runtime: GeneratedFile | null | undefined
): Record<string, unknown> {
  const result = structuredClone(candidate);
  if (!runtime) {
    return result;
  }
  const parsed = parseImportDocument({
    text: runtime.text,
    document: "compose",
  }).value;
  if (!(parsed && isRecord(parsed.services) && isRecord(result.services))) {
    refuse();
  }
  for (const [name, service] of Object.entries(parsed.services)) {
    const target = result.services[name];
    if (
      !(isRecord(service) && isRecord(service.environment) && isRecord(target))
    ) {
      refuse();
    }
    const environment = isRecord(target.environment) ? target.environment : {};
    for (const [key, value] of Object.entries(service.environment)) {
      if (typeof value !== "string" || Object.hasOwn(environment, key)) {
        refuse();
      }
      environment[key] = { default: value };
    }
    target.environment = environment;
  }
  return result;
}

/**
 * Private read-only projection for a branch-free explicit legacy identity.
 * Actual ordered config-file labels and engine-created config hashes must still
 * be verified by the resource owner. This capability performs no writes/effects
 * and grants no execution or durable recovery authority. Generated files remain
 * in place; private values must never enter reports, labels or a new artifact.
 */
export class LegacyComposeAdoptionProjection {
  readonly #context: Context;
  private constructor(context: Context, token: symbol) {
    if (token !== CONSTRUCTION_TOKEN) {
      refuse();
    }
    this.#context = Object.freeze(context);
    ownedProjections.add(this);
    Object.freeze(this);
  }
  static async acquire(opts: {
    readonly source: NativeConfigImportInputs;
    readonly signal?: AbortSignal;
    readonly binary?: string;
    readonly retainedRouting?: boolean;
  }): Promise<LegacyComposeAdoptionProjection> {
    try {
      const { source, signal } = opts;
      const retainedRouting = opts.retainedRouting === true;
      const admission = await LegacyAdoptionManagedEnvAdmission.acquire({
        source,
        signal,
        binary: opts.binary,
        retainedRouting,
      });
      if (!source.ok) {
        refuse();
      }
      const mapped = (
        retainedRouting
          ? mapLegacyNativeRetainedRouting
          : mapLegacyNativeStorageAdoption
      )(source);
      const candidate = mapped.candidate;
      if (!(candidate && legacyComposeAdoptionCandidateSupported(candidate))) {
        refuse();
      }
      const compose = parseImportDocument({
        text: source.composeText,
        document: "compose",
      }).value;
      if (!(compose && isRecord(compose.services))) {
        refuse();
      }
      const routing = retainedRouting
        ? mapLegacyComposeRouting({
            config: parseImportDocument({
              text: source.configText,
              document: "config",
            }).value,
            compose,
          })?.intent
        : undefined;
      if (retainedRouting && !(routing && admission.routingResolution)) {
        refuse();
      }
      const env = await acquireProjectEnvForLegacyAdoption({ admission });
      const generated = await acquireGenerated({
        projectRoot: source.projectRoot,
        assertFresh: source.assertFresh,
        signal,
        internal: "bind",
      });
      const projection = new LegacyComposeAdoptionProjection(
        {
          source,
          admission,
          env,
          candidate,
          serviceNames: Object.freeze(
            Object.keys(compose.services).sort((a, b) => a.localeCompare(b))
          ),
          generated,
          runtimeText: buildRuntimeHostMetadataOverride({
            composeYamls: [source.composeText],
            branch: null,
            devHost:
              routing?.devHost ??
              `${defaultProjectSlugFromPath(source.projectRoot)}.${DEFAULT_PROJECT_TLD}`,
            aliasHost: routing?.aliasHost ?? null,
            composeProject: String(candidate.name),
          }),
          signal,
        },
        CONSTRUCTION_TOKEN
      );
      await projection.assertFresh();
      return projection;
    } catch (error: unknown) {
      redact(error);
    }
  }

  get report() {
    if (!ownedProjections.has(this)) {
      refuse();
    }
    const context = this.#context;
    const result = {
      projection_version: projectionVersion(context.admission),
      status: "acquired",
      admission: "not_performed",
      files: [
        "docker-compose.yml",
        ...FILES.filter(
          (_file, index) => context.generated.files[index] !== null
        ).map((file) => `.internal/${file}`),
      ],
      metadata: context.env.metadata,
      ...(context.admission.localFields.length
        ? { local_fields: context.admission.localFields }
        : {}),
    };
    freezeImportValue(result);
    return result;
  }

  async assertFresh(opts?: { readonly signal?: AbortSignal }): Promise<void> {
    try {
      if (!ownedProjections.has(this)) {
        refuse();
      }
      const context = this.#context;
      const signal =
        context.signal && opts?.signal
          ? AbortSignal.any([context.signal, opts.signal])
          : (opts?.signal ?? context.signal);
      check(context.signal);
      await context.env.assertFresh({ ...context.admission.selection, signal });
      const current = await acquireGenerated({
        projectRoot: context.source.projectRoot,
        assertFresh: context.source.assertFresh,
        signal,
        internal: "bind",
      });
      if (revision(current) !== revision(context.generated)) {
        refuse();
      }
      await context.source.assertFresh({ signal });
      check(signal);
    } catch (error: unknown) {
      redact(error);
    }
  }

  /** Return private compiler/resource inputs only after exact generated-byte fidelity. JSON omits every property. */
  async resolve(opts?: { readonly signal?: AbortSignal }) {
    try {
      const context = this.#context;
      const signal =
        context.signal && opts?.signal
          ? AbortSignal.any([context.signal, opts.signal])
          : (opts?.signal ?? context.signal);
      await this.assertFresh({ signal });
      const values = await context.env.resolveValues({ signal });
      if (
        Object.values(values.workloadEnv).some((environment) =>
          Object.values(environment).some(
            (value) => value.includes("$") || value.includes("\0")
          )
        )
      ) {
        refuse();
      }
      const projection = {
        targetServices: context.serviceNames,
        globalEnv: values.globalEnv,
        serviceEnv: values.workloadEnv,
      };
      // Current writers keep only `${NAME}` references at rest, with one
      // shared reference per global value (HACK-1317); earlier writers gave
      // every service its own reference, and earlier still held the literal
      // projection. The file must match one of them exactly. `hack config
      // adopt` and its preview refuse a literal file before this point
      // (HACK-1273), so a new adoption never pins values on disk. The literal
      // match remains for store-level preparation, which models a generation
      // an earlier version prepared over such a file. A generation bound to it
      // loads and rolls back, but its publication and repair completion
      // refuse (HACK-1318).
      const shared = renderComposeEnvReferenceOverride({
        ...projection,
        effectiveScopes: values.effectiveMetadata,
      });
      const perService = renderComposeEnvReferenceOverride(projection);
      const sharedWithoutHeader = renderComposeEnvReferenceOverride({
        ...projection,
        effectiveScopes: values.effectiveMetadata,
        includeHeader: false,
      });
      const perServiceWithoutHeader = renderComposeEnvReferenceOverride({
        ...projection,
        includeHeader: false,
      });
      const literalText = renderManagedComposeEnvOverride(projection);
      const [runtime, env] = context.generated.files;
      const envText = env?.text ?? null;
      const reference = [
        shared,
        perService,
        sharedWithoutHeader,
        perServiceWithoutHeader,
      ].find((candidate) => (candidate?.text ?? null) === envText);
      const emptyReference =
        shared === null && envText === EMPTY_COMPOSE_ENV_REFERENCE_OVERRIDE;
      if (
        (reference === undefined &&
          envText !== literalText &&
          !emptyReference) ||
        (runtime && runtime.text !== context.runtimeText)
      ) {
        refuse();
      }
      // A reference-form file resolves only with these values in the Compose
      // environment; the engine computed each container's config hash with
      // them. Private: delivered to the hash probe only, never serialized.
      const composeEnv: Readonly<Record<string, string>> = reference?.env ?? {};
      const candidate = projectRuntimeFallbacks(context.candidate, runtime);
      const primary = privatePrimaryProof(
        await context.admission.resolvePrivatePrimaryProof()
      );
      await this.assertFresh({ signal });
      const result = {
        candidate,
        composeFiles: Object.freeze([
          join(context.source.projectRoot, ".hack/docker-compose.yml"),
          ...(context.generated.internal
            ? [context.generated.internal.path]
            : []),
          ...context.generated.files.flatMap((file) =>
            file ? [file.path] : []
          ),
        ]),
        globalEnv: values.globalEnv,
        composeEnv,
        metadata: context.env.metadata,
        localFields: context.admission.localFields,
        projectionProof: {
          projection_version: projectionVersion(context.admission),
          managedRevision: privateLegacyAdoptionEnvRevision(context.env),
          ...primary,
          generated: generatedProof(context.generated),
          ...(context.admission.routingResolution
            ? {
                routingResolution: context.admission.routingResolution,
                localInputs: primary.localInputs ?? null,
              }
            : {}),
        },
      };
      for (const [key, value] of Object.entries(result)) {
        freezeImportValue(value);
        Object.defineProperty(result, key, { enumerable: false });
      }
      return Object.freeze(result);
    } catch (error: unknown) {
      redact(error);
    }
  }
}

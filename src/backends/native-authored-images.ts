import { HackCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import {
  NATIVE_AUTHORED_IMAGE_FORMS,
  NATIVE_AUTHORED_IMAGE_REFERENCE_CODE,
  NATIVE_IMAGE_CONTENT_ID,
  NativeAuthoredImageError,
  type NativeAuthoredImagePins,
  type NativeAuthoredImageRefusal,
  type NativeAuthoredResolvedImage,
  nativeAuthoredImageReferences,
} from "../lib/native-authored-image-references.ts";
import {
  NATIVE_IMAGE_ENSURE_TIMEOUT_MS,
  nativeImagePolicyArgs,
  nativeImageRegistryReason,
} from "./native-image-policy.ts";
import {
  ensuredPlatformAccepted,
  nativeEnsureImageArgs,
} from "./native-project-platform.ts";
import {
  invokeNativeRuntime,
  NativeRuntimeRequestError,
  type NativeRuntimeSelection,
  resolveNativeSetupSelection,
} from "./native-runtime-client.ts";

/**
 * The runtime requests that resolve a native-format project's image references
 * (HACK-3008): the form check before the native VM starts, and the pull into
 * the running VM. `../lib/native-authored-image-references.ts` has the pure
 * half and the reasoning.
 */

const CODE = /^[a-z][a-z0-9_]{0,63}$/;
/** Admission is pure in the runtime, so each request is short and bounded. */
const ADMISSION_TIMEOUT_MS = 10_000;
const TRAILING_STOP = /\.$/;
/**
 * `runtime ensure-image ... --json --report-download` (HACK-3032): the runtime
 * writes `hack.image-wait:working <pinned reference>` to stderr when it starts
 * to download the image's archive and `hack.image-wait:finished ...` when the
 * download ends. It is an argument of the request, not an environment
 * setting: the runtime gets a closed environment. Only this stage passes it.
 */
const NATIVE_ENSURE_IMAGE_REPORT_DOWNLOAD = "--report-download";

type Requests = {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly signal?: AbortSignal;
  /** Test seam for the runtime requests; production passes none. */
  readonly invoke?: typeof invokeNativeRuntime;
  /** Source of image policy settings; defaults to the process environment. */
  readonly env?: Readonly<Record<string, string | undefined>>;
  /**
   * `up --refresh-images` (look every tag up again) or `up --offline` (make no
   * registry request), as a Compose-format start passes them. Only the pull
   * request carries it; the form check contacts no registry in any mode.
   */
  readonly tagMode?: "refresh" | "offline";
};

function unconfirmed(): Error {
  return new Error(
    "Native runtime returned an invalid image response; values omitted."
  );
}

/**
 * The image policy arguments a Compose-format start passes too. An invalid
 * machine setting (`HACK_NATIVE_IMAGE_BUDGET_MIB` and the like) is a named
 * refusal of the workloads whose images it would have resolved: its fixed
 * sentence names the variable and never repeats a value.
 */
function imagePolicyArgs(
  env: Readonly<Record<string, string | undefined>> | undefined,
  references: ReadonlyMap<string, readonly string[]>
): string[] {
  try {
    return nativeImagePolicyArgs(env);
  } catch (error) {
    if (error instanceof HackCliError && error.code === "E_CONFIG_INVALID") {
      throw new NativeAuthoredImageError(
        [
          {
            workloads: [...new Set([...references.values()].flat())].sort(),
            code: "native_image_policy",
            reason: `cannot be resolved because an image setting of this machine is invalid: ${error.message.replace(TRAILING_STOP, "")}`,
          },
        ],
        false
      );
    }
    throw error;
  }
}

/**
 * Ask the runtime whether it accepts each reference's form (`runtime
 * admit-image`): pure in the runtime, with no VM, registry or credential
 * access, so it runs before the native VM is started. Returns each reference's
 * canonical spelling, so equivalent spellings are resolved once.
 *
 * Throws {@link NativeAuthoredImageError} (`unsupported`) that names every
 * refused reference and its workloads, or (not `unsupported`) an invalid image
 * setting of this machine. Any other runtime failure propagates unchanged.
 */
export async function admitNativeAuthoredImages(
  opts: Requests & {
    readonly references: ReadonlyMap<string, readonly string[]>;
  }
): Promise<ReadonlyMap<string, string>> {
  const invoke = opts.invoke ?? invokeNativeRuntime;
  const policy = imagePolicyArgs(opts.env, opts.references);
  const canonical = new Map<string, string>();
  const refused: NativeAuthoredImageRefusal[] = [];
  for (const [reference, workloads] of opts.references) {
    let admitted: unknown;
    try {
      admitted = await invoke({
        runtime: opts.runtime,
        cwd: opts.projectRoot,
        args: [
          "runtime",
          "admit-image",
          "--reference",
          reference,
          "--json",
          ...policy,
        ],
        timeoutMs: ADMISSION_TIMEOUT_MS,
        signal: opts.signal,
      });
    } catch (error) {
      if (
        error instanceof NativeRuntimeRequestError &&
        error.nativeCode === "registry_image"
      ) {
        refused.push({
          workloads,
          reference,
          code: NATIVE_AUTHORED_IMAGE_REFERENCE_CODE,
          reason: `is not an image reference the native engine can pull; ${NATIVE_AUTHORED_IMAGE_FORMS} (a local registry needs HACK_NATIVE_LOCAL_REGISTRIES)`,
        });
        continue;
      }
      throw error;
    }
    if (
      !(
        isRecord(admitted) &&
        typeof admitted.reference === "string" &&
        admitted.reference.length > 0 &&
        (admitted.kind === "docker_hub" || admitted.kind === "registry")
      )
    ) {
      throw unconfirmed();
    }
    canonical.set(reference, admitted.reference);
  }
  if (refused.length > 0) {
    throw new NativeAuthoredImageError(refused, true);
  }
  return canonical;
}

/**
 * The images of a compiled plan that `hack up` on the native engine refuses
 * before it starts anything (a reference form, or a `pull_policy`), for
 * `hack config validate` and `hack doctor`: first this frontend's own check,
 * then the runtime's form check (`runtime admit-image`), so the answer is the
 * start's. Nothing is pulled and no VM is used.
 *
 * Where the native runtime is not installed or cannot be asked, only this
 * frontend's check applies: an unknown fact is not reported as a refusal.
 */
export async function nativeAuthoredImageFormRefusals(opts: {
  readonly plan: unknown;
  readonly projectRoot: string;
  readonly signal?: AbortSignal;
  readonly env?: Readonly<Record<string, string | undefined>>;
  /** Test seams; production resolves the installed runtime. */
  readonly runtime?: () => NativeRuntimeSelection;
  readonly invoke?: typeof invokeNativeRuntime;
}): Promise<readonly NativeAuthoredImageRefusal[]> {
  const found = nativeAuthoredImageReferences(opts.plan);
  if (found.refused.length > 0 || found.references.size === 0) {
    return found.refused;
  }
  try {
    const runtime = opts.runtime
      ? opts.runtime()
      : resolveNativeSetupSelection(opts.env);
    await admitNativeAuthoredImages({
      runtime,
      projectRoot: opts.projectRoot,
      references: found.references,
      signal: opts.signal,
      env: opts.env,
      invoke: opts.invoke,
    });
    return [];
  } catch (error) {
    // Only a refused form is a finding about the configuration; an invalid
    // machine setting or a runtime that cannot be asked is not.
    return error instanceof NativeAuthoredImageError && error.unsupported
      ? error.refusals
      : [];
  }
}

const NOT_LOADED_CODES: ReadonlySet<string> = new Set([
  "image_tag_offline_missing",
  "image_archive_offline_missing",
]);
const ACCESS_CAUSES: ReadonlySet<string> = new Set([
  "registry_http_401",
  "registry_http_403",
]);
const NETWORK_CAUSES: ReadonlySet<string> = new Set([
  "registry_unreachable",
  "registry_headers_stalled",
  "registry_body_stalled",
]);

/** What to do about a pull the registry or the network stopped, by its cause. */
function pullAdvice(cause: string | undefined, notLoaded: boolean): string {
  if (cause !== undefined && ACCESS_CAUSES.has(cause)) {
    return "; check the image name, and for a private image sign in to that registry with docker login (the native engine reads the Docker sign-in of this user), then run the command again";
  }
  if (cause === "registry_http_429") {
    return "; wait for the registry's limit to reset, then run the command again";
  }
  if (cause === undefined ? notLoaded : NETWORK_CAUSES.has(cause)) {
    return "; check the network, then run the command again";
  }
  return "";
}

/**
 * Why the runtime could not provide an image, as one fixed clause.
 *
 * An ordinary start reports a failed tag lookup as `image_tag_offline_missing`
 * with the registry's answer as its cause (`image_tag_store.rs`), so the cause
 * decides the sentence and the advice, not the code alone.
 */
function acquisitionReason(
  error: NativeRuntimeRequestError,
  tagMode: Requests["tagMode"]
): string {
  const code = error.nativeCode;
  const cause = error.nativeCauseCode;
  if (code === "registry_image_not_found" || cause === "registry_http_404") {
    return "was not found in its registry; check the name and the tag";
  }
  if (code === "image_tag_download_busy") {
    return "is being downloaded by another start; run the command again when that start has finished";
  }
  const notLoaded = code !== undefined && NOT_LOADED_CODES.has(code);
  if (notLoaded && tagMode === "offline") {
    return "is not loaded in the native VM, and --offline downloads nothing; run the command without --offline";
  }
  if (!(notLoaded || code?.startsWith("registry_"))) {
    return "could not be prepared in the native VM";
  }
  const known = cause ?? (notLoaded ? undefined : code);
  const text = nativeImageRegistryReason(known);
  return `${notLoaded ? "is not in the native VM and " : ""}could not be pulled${text ? `: ${text}` : ""}${pullAdvice(text ? known : undefined, notLoaded)}`;
}

function acquisitionRefusal(
  error: NativeRuntimeRequestError,
  reference: string,
  workloads: readonly string[],
  tagMode: Requests["tagMode"]
): NativeAuthoredImageRefusal {
  // An ordinary start reports a tag the registry does not have as a tag that is
  // not loaded; the refusal carries the code that names what happened.
  const code =
    error.nativeCauseCode === "registry_http_404"
      ? "registry_image_not_found"
      : error.nativeCode;
  return {
    workloads,
    reference,
    code:
      code !== undefined && CODE.test(code) ? code : "native_image_unavailable",
    reason: acquisitionReason(error, tagMode),
  };
}

/** One `runtime ensure-image` request, answered with the content ID. */
async function ensureNativeAuthoredImage(
  opts: Requests & {
    readonly reference: string;
    readonly canonical: string;
    readonly workloads: readonly string[];
    readonly signal: AbortSignal;
    readonly onWait?: (reference: string | null) => void;
    /** The runtime started to download this reference's archive. */
    readonly onPulling?: () => void;
  }
): Promise<string> {
  if (opts.signal.aborted) {
    throw new Error("Native image resolution was canceled; values omitted.");
  }
  const { reference, workloads } = opts;
  let ensured: unknown;
  let pulling = false;
  try {
    ensured = await (opts.invoke ?? invokeNativeRuntime)({
      runtime: opts.runtime,
      cwd: opts.projectRoot,
      args: [
        ...nativeEnsureImageArgs(reference, undefined),
        // HACK-3032: the runtime says when it starts to download the archive.
        NATIVE_ENSURE_IMAGE_REPORT_DOWNLOAD,
        ...nativeImagePolicyArgs(opts.env),
        ...(opts.tagMode ? ["--image-tag-mode", opts.tagMode] : []),
      ],
      timeoutMs: NATIVE_IMAGE_ENSURE_TIMEOUT_MS,
      signal: opts.signal,
      onImageWait: (waiting, subject, working) => {
        if (working) {
          // This request's own download started or ended: not a wait on
          // another start. One request can download more than one archive
          // for a reference; the pull is said once.
          if (waiting && !pulling) {
            pulling = true;
            opts.onPulling?.();
          }
          return;
        }
        opts.onWait?.(waiting ? (subject ?? opts.canonical) : null);
      },
    });
  } catch (error) {
    if (
      error instanceof NativeRuntimeRequestError &&
      error.nativeCode !== undefined &&
      !opts.signal.aborted
    ) {
      throw new NativeAuthoredImageError(
        [acquisitionRefusal(error, reference, workloads, opts.tagMode)],
        false
      );
    }
    throw error;
  }
  if (
    !(
      isRecord(ensured) &&
      typeof ensured.image_id === "string" &&
      NATIVE_IMAGE_CONTENT_ID.test(ensured.image_id)
    )
  ) {
    throw unconfirmed();
  }
  if (!ensuredPlatformAccepted(ensured.platform, undefined)) {
    throw new NativeAuthoredImageError(
      [
        {
          workloads,
          reference,
          code: "native_image_platform",
          reason:
            "has no linux/arm64 variant, the only platform a native-format project runs",
        },
      ],
      false
    );
  }
  return ensured.image_id;
}

/**
 * Resolve each admitted reference to the content ID the native VM holds for
 * it, pulling it when the VM does not have it (`runtime ensure-image`, the
 * request a Compose-format start makes, with the same image policy). A tag the
 * runtime resolved less than its tag lifetime ago is not looked up again, so a
 * later start makes no registry request for it; a repository digest that is
 * loaded is never looked up. `tagMode` changes that as it does for a
 * Compose-format start: `refresh` looks every tag up, `offline` makes no
 * registry request and refuses an image that is not loaded. The native VM
 * must be running.
 *
 * One request per canonical reference, in order, so a cancel between two
 * requests starts no further pull. Returns the pins for the graph source.
 * Throws {@link NativeAuthoredImageError} that names the first reference the
 * runtime could not provide; a cancel and any failure that is not the
 * runtime's coded answer propagate unchanged.
 */
export async function resolveNativeAuthoredImages(
  opts: Requests & {
    readonly references: ReadonlyMap<string, readonly string[]>;
    /** Each reference's canonical spelling, from {@link admitNativeAuthoredImages}. */
    readonly canonical: ReadonlyMap<string, string>;
    readonly signal: AbortSignal;
    /** A wait on another start's download of the same image began or ended. */
    readonly onWait?: (reference: string | null) => void;
    /**
     * The runtime started to download the archive of this reference: the image
     * is not in the native VM and the host does not hold its archive. Called
     * at most once per reference, before its {@link onResolved} or refusal.
     */
    readonly onPulling?: (reference: string) => void;
    readonly onResolved?: (image: NativeAuthoredResolvedImage) => void;
  }
): Promise<NativeAuthoredImagePins> {
  const pins: Record<string, string> = {};
  const byCanonical = new Map<string, string>();
  for (const [reference, workloads] of opts.references) {
    const canonical = opts.canonical.get(reference);
    if (canonical === undefined) {
      throw unconfirmed();
    }
    const imageId =
      byCanonical.get(canonical) ??
      (await ensureNativeAuthoredImage({
        ...opts,
        reference,
        canonical,
        workloads,
        onPulling: () => opts.onPulling?.(reference),
      }));
    byCanonical.set(canonical, imageId);
    pins[reference] = imageId;
    opts.onResolved?.({ reference, imageId, workloads });
  }
  return pins;
}

/**
 * The line a start writes before its first image request. It says nothing
 * about a pull: {@link nativeAuthoredPullingImageLine} is written when the
 * runtime starts one.
 */
export function nativeAuthoredResolvingImagesLine(count: number): string {
  return `Resolving ${count} image ${count === 1 ? "reference" : "references"}.`;
}

/** The longest reference a line repeats in full; a detached owner's notice is bounded. */
const SHOWN_REFERENCE_LENGTH = 384;

function shownReference(reference: string): string {
  return reference.length > SHOWN_REFERENCE_LENGTH
    ? `${reference.slice(0, SHOWN_REFERENCE_LENGTH)}...`
    : reference;
}

/**
 * The line a start writes when the runtime starts to download a reference's
 * archive (HACK-3032). A reference that is loaded in the native VM, or whose
 * archive the host already holds, gets no such line.
 */
export function nativeAuthoredPullingImageLine(reference: string): string {
  return `Image ${shownReference(reference)}: not in the native VM; pulling it.`;
}

/** The line a start writes for each reference it resolved. */
export function nativeAuthoredResolvedImageLine(
  image: NativeAuthoredResolvedImage
): string {
  return `Image ${shownReference(image.reference)}: ready, resolved to ${image.imageId}`;
}

import { ClosedCliError, HackCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import { nativeImagePolicyArgs } from "./native-image-policy.ts";
import {
  invokeNativeRuntime,
  NativeRuntimeRequestError,
  type NativeRuntimeSelection,
} from "./native-runtime-client.ts";

const IMAGE_ID = /^sha256:[a-f0-9]{64}$/;
const KINDS = new Set(["docker_hub", "registry", "image_id"]);

/** Admission is pure in the runtime, so each request is short and bounded. */
const ADMISSION_TIMEOUT_MS = 10_000;

/** An authored image the candidate cannot admit: a closed, coded refusal. */
function refused(): HackCliError {
  return new HackCliError({
    code: "E_NATIVE_PROJECT_UNSUPPORTED",
    message:
      "Native project image reference refused before runtime startup: use a Docker Hub or OCI registry reference (shorthand such as alpine:3.21 is accepted; local registries need HACK_NATIVE_LOCAL_REGISTRIES) or a sha256 image ID; no VM, provider or image acquisition was started.",
  });
}

/** An admission reply outside its closed shape is a runtime integrity failure, not a refusal. */
function malformed(): ClosedCliError {
  return new ClosedCliError(
    "Native runtime returned an invalid image admission response; no VM, provider or image acquisition was started."
  );
}

function canceled(): ClosedCliError {
  return new ClosedCliError(
    "Native image admission was canceled; no VM, provider or image acquisition was started."
  );
}

/** Distinct registry references to admit; content IDs and admitted builds need none. */
function imageReferences(
  specs: Readonly<Record<string, Readonly<Record<string, unknown>>>>
): Set<string> {
  const references = new Set<string>();
  for (const spec of Object.values(specs)) {
    // An admitted build service has no image yet; its base images are pinned
    // by the runtime build itself.
    if (spec.image === undefined && spec.build !== undefined) {
      continue;
    }
    if (typeof spec.image !== "string") {
      throw refused();
    }
    if (!IMAGE_ID.test(spec.image)) {
      references.add(spec.image);
    }
  }
  return references;
}

/** Maximum references accepted by one `runtime admit-images` batch request. */
const ADMISSION_BATCH_LIMIT = 64;

function parseAdmittedImage(admitted: unknown): string {
  if (
    !(
      isRecord(admitted) &&
      typeof admitted.reference === "string" &&
      admitted.reference.length > 0 &&
      typeof admitted.kind === "string" &&
      KINDS.has(admitted.kind)
    )
  ) {
    throw malformed();
  }
  return admitted.reference;
}

/**
 * Admit every authored service image before any VM, provider or image effect.
 *
 * The native runtime owns reference normalization (`runtime admit-image` /
 * `runtime admit-images`), so this adapter only collects distinct references
 * and checks the closed response. Content IDs need no registry and are not
 * sent. Return the runtime's canonical references so acquisition can share one
 * selection across equivalent spellings. An unsupported reference throws a
 * value-free `E_NATIVE_PROJECT_UNSUPPORTED` refusal; a malformed reply or
 * cancellation throws a value-free closed error. Other runtime request failures
 * propagate unchanged.
 */
export async function admitNativeProjectImages(opts: {
  readonly runtime: NativeRuntimeSelection;
  readonly projectRoot: string;
  readonly specs: Readonly<Record<string, Readonly<Record<string, unknown>>>>;
  readonly signal?: AbortSignal;
  readonly invoke?: typeof invokeNativeRuntime;
  /** Source of image policy settings; defaults to the process environment. */
  readonly env?: Readonly<Record<string, string | undefined>>;
}): Promise<ReadonlyMap<string, string>> {
  const invoke = opts.invoke ?? invokeNativeRuntime;
  const policy = nativeImagePolicyArgs(opts.env);
  const references = [...imageReferences(opts.specs)];
  if (opts.signal?.aborted) {
    throw canceled();
  }
  const canonical = new Map<string, string>();
  if (references.length === 0) {
    return canonical;
  }
  if (references.length === 1) {
    const reference = references[0];
    if (reference === undefined) {
      throw malformed();
    }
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
      // A reference refusal gets actionable guidance; any other runtime failure
      // (missing binary, timeout, cancellation) keeps its own closed diagnostic.
      if (
        error instanceof NativeRuntimeRequestError &&
        error.nativeCode === "registry_image"
      ) {
        throw refused();
      }
      throw error;
    }
    canonical.set(reference, parseAdmittedImage(admitted));
    return canonical;
  }
  const encoder = new TextEncoder();
  for (
    let offset = 0;
    offset < references.length;
    offset += ADMISSION_BATCH_LIMIT
  ) {
    if (opts.signal?.aborted) {
      throw canceled();
    }
    const batch = references.slice(offset, offset + ADMISSION_BATCH_LIMIT);
    let admitted: unknown;
    try {
      admitted = await invoke({
        runtime: opts.runtime,
        cwd: opts.projectRoot,
        args: ["runtime", "admit-images", "--json", ...policy],
        privateInput: encoder.encode(JSON.stringify(batch)),
        timeoutMs: ADMISSION_TIMEOUT_MS,
        signal: opts.signal,
      });
    } catch (error) {
      if (
        error instanceof NativeRuntimeRequestError &&
        error.nativeCode === "registry_image"
      ) {
        throw refused();
      }
      throw error;
    }
    if (!Array.isArray(admitted) || admitted.length !== batch.length) {
      throw malformed();
    }
    for (let index = 0; index < batch.length; index += 1) {
      const reference = batch[index];
      if (reference === undefined) {
        throw malformed();
      }
      canonical.set(reference, parseAdmittedImage(admitted[index]));
    }
  }
  return canonical;
}

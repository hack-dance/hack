import { createHash } from "node:crypto";
import { isRecord } from "./guards.ts";

/**
 * Image references of a native-format project (HACK-3008).
 *
 * The native consumer runs only immutable `sha256:` content IDs and pulls
 * nothing. A native-format project may still name an image the way a
 * Compose-format project does (`name:tag`, a registry host, or
 * `name@sha256:<digest>`): this frontend resolves each such reference with the
 * runtime's own image commands, the ones a Compose-format start uses, and hands
 * the runtime the content IDs as `image_pins` in the graph source. The
 * runtime's review binds them (`image_pins_hash`).
 */

/** Authored image reference to the `sha256:` content ID it resolved to. */
export type NativeAuthoredImagePins = Readonly<Record<string, string>>;

/** One image reference this frontend refuses or could not resolve. */
export type NativeAuthoredImageRefusal = {
  /** The selected services and jobs that name the reference, sorted. */
  readonly workloads: readonly string[];
  /** The reference as authored; absent when it cannot be shown safely. */
  readonly reference?: string;
  /** A closed code: one of this module's, or the runtime's own. */
  readonly code: string;
  /** One fixed sentence that names the cause. */
  readonly reason: string;
};

/** A reference a start resolved: what the start output shows. */
export type NativeAuthoredResolvedImage = {
  readonly reference: string;
  readonly imageId: string;
  readonly workloads: readonly string[];
};

/** An immutable image content ID, the only image form the native consumer runs. */
export const NATIVE_IMAGE_CONTENT_ID = /^sha256:[a-f0-9]{64}$/;
/** The runtime's `pinnable_reference` (`project/native.rs`): the same class. */
const REFERENCE = /^[A-Za-z0-9._:/@-]{1,512}$/;
const WORKLOAD = /^[A-Za-z0-9_-][A-Za-z0-9_.-]{0,127}$/;
/** The runtime's `MAX_IMAGE_PINS`. */
const MAX_REFERENCES = 256;

/** The forms a native-format project may use, as one fixed clause. */
export const NATIVE_AUTHORED_IMAGE_FORMS =
  "use name:tag, registry-host/name:tag, name@sha256:<digest> or a sha256:<image ID>";

/** The code of an image workload that sets `pull_policy`. */
export const NATIVE_AUTHORED_IMAGE_PULL_POLICY_CODE =
  "native_image_pull_policy";

/** The code of a reference whose form this frontend or the runtime refuses. */
export const NATIVE_AUTHORED_IMAGE_REFERENCE_CODE = "native_image_reference";

function workloadLabel(workloads: readonly string[]): string {
  const names = workloads.map((name) =>
    WORKLOAD.test(name) ? name : "(name omitted)"
  );
  return names.length === 1
    ? `Service ${names[0]}`
    : `Services ${names.join(", ")}`;
}

/** The one line that names a refused reference, its workloads and the cause. */
export function nativeAuthoredImageRefusalText(
  refusal: NativeAuthoredImageRefusal
): string {
  let image = `image ${refusal.reference}`;
  if (refusal.reference === undefined) {
    image = refusal.workloads.length === 1 ? "its image" : "the image of each";
  }
  return `${workloadLabel(refusal.workloads)}: ${image} ${refusal.reason} (${refusal.code}).`;
}

/** A start, or a validation, refused for its image references. */
export class NativeAuthoredImageError extends Error {
  readonly refusals: readonly NativeAuthoredImageRefusal[];
  /** The reference form is refused: the configuration must change. */
  readonly unsupported: boolean;
  constructor(
    refusals: readonly NativeAuthoredImageRefusal[],
    unsupported: boolean
  ) {
    super(refusals.map(nativeAuthoredImageRefusalText).join("\n"));
    this.refusals = refusals;
    this.unsupported = unsupported;
  }
}

/**
 * The one code a list of refusals is reported under: the first one's, as
 * `hack up` gives it in `error.detail.nativeCode`.
 */
export function nativeAuthoredImageRefusalCode(
  refusals: readonly NativeAuthoredImageRefusal[]
): string {
  return refusals[0]?.code ?? NATIVE_AUTHORED_IMAGE_REFERENCE_CODE;
}

/**
 * What `hack config validate` and `hack doctor` say for refused references:
 * one line per reference, then how `hack up` refuses the project.
 */
export function nativeAuthoredImageValidationMessage(
  refusals: readonly NativeAuthoredImageRefusal[]
): string {
  return `${refusals.map(nativeAuthoredImageRefusalText).join("\n")}\nhack up refuses this project with E_NATIVE_PROJECT_UNSUPPORTED (${nativeAuthoredImageRefusalCode(refusals)}).`;
}

/** The members `--json` reports for refused references; undefined when none. */
export function nativeAuthoredImageRefusalDetail(
  refusals: readonly NativeAuthoredImageRefusal[] | undefined
): { readonly images: readonly NativeAuthoredImageRefusal[] } | undefined {
  if (refusals === undefined || refusals.length === 0) {
    return;
  }
  return {
    images: refusals.map((refusal) => ({
      workloads: [...refusal.workloads],
      ...(refusal.reference === undefined
        ? {}
        : { reference: refusal.reference }),
      code: refusal.code,
      reason: refusal.reason,
    })),
  };
}

function formRefusal(
  workloads: readonly string[],
  reference: string | undefined
): NativeAuthoredImageRefusal {
  return {
    workloads,
    ...(reference === undefined ? {} : { reference }),
    code: NATIVE_AUTHORED_IMAGE_REFERENCE_CODE,
    reason: `is not an image reference the native engine accepts; ${NATIVE_AUTHORED_IMAGE_FORMS}`,
  };
}

/** Only printable text of a bounded length is repeated in a message. */
const SHOWN = /^[\x21-\x7e]{1,128}$/;

/**
 * Each selected service's and job's image, for the workloads that have one,
 * and whether the workload sets `pull_policy`.
 */
function workloadImages(
  plan: unknown
): (readonly [string, unknown, boolean])[] {
  if (!isRecord(plan)) {
    return [];
  }
  return [plan.services, plan.jobs]
    .flatMap((workloads) =>
      isRecord(workloads) ? Object.entries(workloads) : []
    )
    .flatMap(([name, workload]) =>
      isRecord(workload) && workload.image !== undefined
        ? [[name, workload.image, workload.pull_policy !== undefined] as const]
        : []
    );
}

/** Every selected workload's image that is not a content ID, by its text. */
function authoredImages(plan: unknown): {
  readonly named: ReadonlyMap<string, string[]>;
  /** Workloads whose image is not text at all. */
  readonly malformed: string[];
  /** Workloads that set `pull_policy` for their image. */
  readonly policies: string[];
} {
  const named = new Map<string, string[]>();
  const malformed: string[] = [];
  const policies: string[] = [];
  for (const [name, image, policy] of workloadImages(plan)) {
    if (policy) {
      policies.push(name);
    }
    if (typeof image !== "string") {
      malformed.push(name);
    } else if (!NATIVE_IMAGE_CONTENT_ID.test(image)) {
      named.set(image, [...(named.get(image) ?? []), name]);
    }
  }
  return { named, malformed, policies };
}

/**
 * The image references of a compiled plan's selected services and jobs that
 * are not content IDs, each with the workloads that name it, and the ones
 * whose text cannot be a reference at all.
 *
 * A workload that sets `pull_policy` for its image is refused by name: the
 * native planner refuses the field (`native_graph_subset`, without naming
 * it), and a start that resolved the image first would start the native VM
 * and pull for a project that cannot start.
 *
 * A build-only workload has no image and is left to the native planner; a
 * plan that is not the compiled shape yields nothing, and the runtime's own
 * plan request decides. Pure: no runtime, registry or state access.
 */
export function nativeAuthoredImageReferences(plan: unknown): {
  readonly references: ReadonlyMap<string, readonly string[]>;
  readonly refused: readonly NativeAuthoredImageRefusal[];
} {
  const { named, malformed, policies } = authoredImages(plan);
  const references = new Map<string, readonly string[]>();
  const refused: NativeAuthoredImageRefusal[] = [];
  if (malformed.length > 0) {
    refused.push(formRefusal(malformed.sort(), undefined));
  }
  if (policies.length > 0) {
    refused.push({
      workloads: policies.sort(),
      code: NATIVE_AUTHORED_IMAGE_PULL_POLICY_CODE,
      reason:
        "has a pull_policy, which the native engine does not apply; remove the field (a missing image is pulled, a present one is used as it is)",
    });
  }
  for (const [reference, names] of [...named].sort(([left], [right]) =>
    left < right ? -1 : 1
  )) {
    const workloads = names.sort();
    if (REFERENCE.test(reference) && !reference.startsWith("sha256:")) {
      references.set(reference, workloads);
    } else {
      refused.push(
        formRefusal(workloads, SHOWN.test(reference) ? reference : undefined)
      );
    }
  }
  if (references.size > MAX_REFERENCES) {
    refused.push({
      workloads: [...new Set([...references.values()].flat())]
        .sort()
        .slice(0, 8),
      code: "native_image_reference_limit",
      reason: `are among more than ${MAX_REFERENCES} distinct image references, the most one native-format project may resolve`,
    });
  }
  return { references, refused };
}

/**
 * The hash the runtime's review carries for these pins (`image_pins_hash`,
 * `NativeInputs::pin_images` in runtime-core): SHA-256 of a fixed domain and
 * the compact JSON object of the pins with its keys in byte order. References
 * are ASCII, so the order and the text are the runtime's.
 */
export function nativeAuthoredImagePinsHash(
  pins: NativeAuthoredImagePins
): string {
  // Written by hand: an object would put integer-like keys first.
  const members = Object.entries(pins)
    .sort(([left], [right]) => (left < right ? -1 : 1))
    .map(
      ([reference, id]) => `${JSON.stringify(reference)}:${JSON.stringify(id)}`
    );
  return createHash("sha256")
    .update("hack.native-image-pins/v1\0")
    .update(`{${members.join(",")}}`)
    .digest("hex");
}

/** Whether a stored or prepared pin map has the closed shape the runtime accepts. */
export function validNativeAuthoredImagePins(
  value: unknown
): value is NativeAuthoredImagePins {
  if (!isRecord(value)) {
    return false;
  }
  const entries = Object.entries(value);
  return (
    entries.length > 0 &&
    entries.length <= MAX_REFERENCES &&
    entries.every(
      ([reference, id]) =>
        REFERENCE.test(reference) &&
        !reference.startsWith("sha256:") &&
        typeof id === "string" &&
        NATIVE_IMAGE_CONTENT_ID.test(id)
    )
  );
}

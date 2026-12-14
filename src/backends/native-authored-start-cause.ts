import { currentLauncherCommand } from "../lib/candidate-launcher.ts";
import { isRecord } from "../lib/guards.ts";
import {
  NATIVE_IMAGE_CONTENT_ID,
  type NativeAuthoredImagePins,
} from "../lib/native-authored-image-references.ts";
import { nativeBridgeCapacityGuidance } from "./native-runtime-client.ts";

/** The runtime's code for a service whose image the native VM does not hold. */
export const NATIVE_GRAPH_IMAGE_NOT_LOADED = "graph_image_not_loaded";

/**
 * What the graph owner of a native-format start said when it ended the start
 * (HACK-3012): its closed codes, its fixed sentence and the service it named.
 * Every field has already passed the runtime reply decoder.
 */
export type NativeAuthoredOwnerFailure = {
  /** A startup deadline requested the first stop of the live graph owner. */
  readonly startupTimedOut?: boolean;
  readonly nativeCode?: string;
  readonly nativeCauseCode?: string;
  readonly nativeMessage?: string;
  readonly nativeService?: string;
};

/**
 * The named cause of a failed native-format start. `reason` is the one line
 * the user reads: it names the service when the runtime did, and what to do
 * when this frontend knows it. `hack up --json` carries the whole value as
 * `error.detail.cause`.
 */
export type NativeAuthoredStartCause = {
  readonly code: string;
  readonly service?: string;
  /** The image the project names for `service`, when that is the cause. */
  readonly image?: string;
  readonly reason: string;
};

const CODE = /^[a-z][a-z0-9_]{0,63}$/;
const SERVICE = /^[A-Za-z0-9_.-]{1,128}$/;
/** An image reference this module repeats: printable, no spaces, bounded. */
const SHOWN_IMAGE = /^[\x21-\x7e]{1,384}$/;
/**
 * One line without control characters; long enough for a sentence, an image
 * and a remedy that names launcher commands by their paths.
 */
const REASON = /^\P{Cc}{1,4096}$/u;

/**
 * Codes that name no cause of their own. The owner ends a start with
 * `native_graph_canceled` when its frontend asked it to: a Ctrl-C, the start
 * deadline or a route that did not answer, which the frontend reports itself.
 */
const SILENT_CODES: ReadonlySet<string> = new Set(["native_graph_canceled"]);

/** The image the compiled plan names for a service or job, if it names one. */
function authoredImage(plan: unknown, workload: string): string | undefined {
  if (!isRecord(plan)) {
    return;
  }
  for (const field of ["services", "jobs"] as const) {
    const workloads = plan[field];
    if (!(isRecord(workloads) && Object.hasOwn(workloads, workload))) {
      continue;
    }
    const entry = workloads[workload];
    if (
      isRecord(entry) &&
      typeof entry.image === "string" &&
      SHOWN_IMAGE.test(entry.image)
    ) {
      return entry.image;
    }
  }
  return;
}

/**
 * What to say about an image the native VM does not hold. A content ID cannot
 * be pulled, so the project has to name the image another way; a tag or
 * digest this start resolved is pulled again by the next start.
 */
function imageNotLoaded(opts: {
  readonly service: string;
  readonly message: string | undefined;
  readonly plan: unknown;
  readonly pins: NativeAuthoredImagePins | undefined;
}): NativeAuthoredStartCause {
  const image = authoredImage(opts.plan, opts.service);
  const named = { code: NATIVE_GRAPH_IMAGE_NOT_LOADED, service: opts.service };
  if (image === undefined) {
    return {
      ...named,
      reason: `Service ${opts.service}: ${opts.message ?? "The image of this service is not loaded in the native VM."}`,
    };
  }
  if (NATIVE_IMAGE_CONTENT_ID.test(image)) {
    return {
      ...named,
      image,
      reason: `Service ${opts.service}: image ${image} is not loaded in the native VM, and an image named by its content ID cannot be pulled. Name the image by tag or as name@sha256:<digest> in the project configuration; the start then pulls it.`,
    };
  }
  const pin =
    opts.pins && Object.hasOwn(opts.pins, image) ? opts.pins[image] : undefined;
  const resolved =
    pin !== undefined && NATIVE_IMAGE_CONTENT_ID.test(pin)
      ? ` (resolved to ${pin})`
      : "";
  return {
    ...named,
    image,
    reason: `Service ${opts.service}: image ${image}${resolved} is no longer loaded in the native VM. Run the command again: a start pulls an image that is not in the native VM.`,
  };
}

/**
 * A deadline that stopped startup explains an otherwise silent exit.
 * The cause of a start its graph owner ended, in the owner's words
 * (HACK-3012), or undefined when the owner named none. An image that is not
 * loaded is named with the service's own reference; a pool without capacity
 * for a route or a published port gets the remedy this frontend knows; any
 * other failure keeps the runtime's fixed sentence. Pure.
 */
export function nativeAuthoredStartCause(opts: {
  readonly failure: NativeAuthoredOwnerFailure | undefined;
  /** The compiled plan of the start, for the image a service names. */
  readonly plan?: unknown;
  /** The references this start resolved to content IDs. */
  readonly pins?: NativeAuthoredImagePins;
}): NativeAuthoredStartCause | undefined {
  const code = opts.failure?.nativeCode;
  if (opts.failure === undefined) {
    return;
  }
  if (code === undefined || SILENT_CODES.has(code)) {
    if (opts.failure.startupTimedOut) {
      return nativeAuthoredStartCauseOf({
        code: "native_startup_timeout",
        reason: `The startup deadline expired before Hack confirmed readiness. Check the project with ${currentLauncherCommand(["ps"])}. For a slow start, check native.startTimeoutSeconds and HACK_COMPOSE_STARTUP_TIMEOUT_MS, which takes precedence.`,
      });
    }
    return;
  }
  const { nativeMessage: message, nativeService: service } = opts.failure;
  if (code === NATIVE_GRAPH_IMAGE_NOT_LOADED && service !== undefined) {
    return nativeAuthoredStartCauseOf(
      imageNotLoaded({ service, message, plan: opts.plan, pins: opts.pins })
    );
  }
  if (message === undefined) {
    return;
  }
  const guidance = nativeBridgeCapacityGuidance({
    code,
    causeCode: opts.failure.nativeCauseCode,
    message,
  });
  return nativeAuthoredStartCauseOf({
    code,
    ...(service === undefined ? {} : { service }),
    reason: `${service === undefined ? "Runtime" : `Service ${service}`}: ${message}${guidance ? ` ${guidance}` : ""}`,
  });
}

/**
 * The checked cause of a failed start: a closed code, an optional service and
 * image, and one printable line. Anything else is dropped, so a start error
 * never repeats text that is not this shape.
 */
export function nativeAuthoredStartCauseOf(
  value: unknown
): NativeAuthoredStartCause | undefined {
  if (
    !(
      isRecord(value) &&
      Object.keys(value).every((key) =>
        ["code", "service", "image", "reason"].includes(key)
      ) &&
      typeof value.code === "string" &&
      CODE.test(value.code) &&
      typeof value.reason === "string" &&
      REASON.test(value.reason) &&
      (value.service === undefined ||
        (typeof value.service === "string" && SERVICE.test(value.service))) &&
      (value.image === undefined ||
        (typeof value.image === "string" && SHOWN_IMAGE.test(value.image)))
    )
  ) {
    return;
  }
  return {
    code: value.code,
    ...(value.service === undefined ? {} : { service: value.service }),
    ...(value.image === undefined ? {} : { image: value.image }),
    reason: value.reason,
  };
}

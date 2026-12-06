import { isRecord } from "../lib/guards.ts";

/**
 * Why the native runtime refused to start its VM (HACK-3001): the closed
 * `admission` diagnostic of an `admission_rejected` failure, and the same list
 * under `refusal` in a `runtime probe --profile` reply. Each reason is a fixed
 * kind with the host numbers it was judged on (byte counts, a budget basis, a
 * pressure level), so every member is safe to print; runtime messages never
 * are. A refused start has started no VM.
 */
export type NativeAdmissionReason =
  | { readonly kind: "host" }
  | {
      readonly kind: "memory";
      readonly availableBytes: number;
      readonly requiredBytes: number;
      readonly basis: NativeAdmissionMemoryBasis;
    }
  | {
      readonly kind: "memory_pressure";
      readonly state: NativeAdmissionPressureState;
    }
  | { readonly kind: "load" }
  | {
      readonly kind: "disk";
      readonly freeBytes: number;
      readonly requiredBytes: number;
      readonly basis: NativeAdmissionDiskBasis;
      /** Only for a start that would create the VM: what the next start needs. */
      readonly existingPoolRequiredBytes?: number;
    }
  | { readonly kind: "thermal" }
  | { readonly kind: "swap" };

export type NativeAdmissionRefusal = {
  readonly reasons: readonly NativeAdmissionReason[];
};

/** The runtime's `disk_budget_basis` values; `new-pool-…` is a first start. */
const DISK_BASES = [
  "new-pool-storage-overlay-host-reserve",
  "verified-live-owned-pool-host-reserve",
  "verified-stopped-owned-pool-host-reserve",
  "research-floor",
] as const;
export type NativeAdmissionDiskBasis = (typeof DISK_BASES)[number];
export const NATIVE_ADMISSION_NEW_POOL: NativeAdmissionDiskBasis =
  "new-pool-storage-overlay-host-reserve";

const MEMORY_BASES = [
  "free-plus-file-cache-estimate",
  "raw-free-pages",
] as const;
export type NativeAdmissionMemoryBasis = (typeof MEMORY_BASES)[number];

const PRESSURE_STATES = ["warning", "critical", "unknown"] as const;
type NativeAdmissionPressureState = (typeof PRESSURE_STATES)[number];

const REASON_LIMIT = 7;

function bytes(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function member<T extends string>(
  values: readonly T[],
  value: unknown
): value is T {
  return values.some((item) => item === value);
}

function keysAre(
  value: Record<string, unknown>,
  required: readonly string[],
  optional: readonly string[] = []
): boolean {
  const keys = Object.keys(value);
  return (
    required.every((key) => keys.includes(key)) &&
    keys.every((key) => required.includes(key) || optional.includes(key))
  );
}

function readDisk(
  value: Record<string, unknown>
): NativeAdmissionReason | undefined {
  const later = value.existing_pool_required_bytes;
  if (
    !(
      keysAre(
        value,
        ["kind", "free_bytes", "required_bytes", "basis"],
        ["existing_pool_required_bytes"]
      ) &&
      bytes(value.free_bytes) &&
      bytes(value.required_bytes) &&
      value.free_bytes < value.required_bytes &&
      member(DISK_BASES, value.basis)
    )
  ) {
    return;
  }
  if (later === undefined) {
    return {
      kind: "disk",
      freeBytes: value.free_bytes,
      requiredBytes: value.required_bytes,
      basis: value.basis,
    };
  }
  // Only a start that creates the VM has a smaller later requirement.
  if (
    !(
      value.basis === NATIVE_ADMISSION_NEW_POOL &&
      bytes(later) &&
      later > 0 &&
      later < value.required_bytes
    )
  ) {
    return;
  }
  return {
    kind: "disk",
    freeBytes: value.free_bytes,
    requiredBytes: value.required_bytes,
    basis: value.basis,
    existingPoolRequiredBytes: later,
  };
}

function readReason(value: unknown): NativeAdmissionReason | undefined {
  if (!isRecord(value)) {
    return;
  }
  switch (value.kind) {
    case "host":
    case "load":
    case "thermal":
    case "swap":
      return keysAre(value, ["kind"]) ? { kind: value.kind } : undefined;
    case "memory":
      return keysAre(value, [
        "kind",
        "available_bytes",
        "required_bytes",
        "basis",
      ]) &&
        bytes(value.available_bytes) &&
        bytes(value.required_bytes) &&
        value.available_bytes < value.required_bytes &&
        member(MEMORY_BASES, value.basis)
        ? {
            kind: "memory",
            availableBytes: value.available_bytes,
            requiredBytes: value.required_bytes,
            basis: value.basis,
          }
        : undefined;
    case "memory_pressure":
      return keysAre(value, ["kind", "state"]) &&
        member(PRESSURE_STATES, value.state)
        ? { kind: "memory_pressure", state: value.state }
        : undefined;
    case "disk":
      return readDisk(value);
    default:
      return;
  }
}

/**
 * Accept only the exact versioned diagnostic: a short list of distinct closed
 * reasons whose numbers are consistent. Anything else is dropped whole, so a
 * caller never prints part of a reply it could not check.
 */
export function readNativeAdmissionRefusal(
  value: unknown
): NativeAdmissionRefusal | undefined {
  if (
    !(
      isRecord(value) &&
      keysAre(value, ["version", "reasons"]) &&
      value.version === 1 &&
      Array.isArray(value.reasons) &&
      value.reasons.length > 0 &&
      value.reasons.length <= REASON_LIMIT
    )
  ) {
    return;
  }
  const reasons: NativeAdmissionReason[] = [];
  for (const item of value.reasons as readonly unknown[]) {
    const reason = readReason(item);
    if (!reason || reasons.some((seen) => seen.kind === reason.kind)) {
      return;
    }
    reasons.push(reason);
  }
  return { reasons };
}

/**
 * The same check for a refusal that already crossed a process boundary in
 * this frontend's own shape (the detached owner's report to its launcher).
 */
export function isNativeAdmissionRefusal(
  value: unknown
): value is NativeAdmissionRefusal {
  if (!(isRecord(value) && keysAre(value, ["reasons"]))) {
    return false;
  }
  if (!Array.isArray(value.reasons)) {
    return false;
  }
  const read = readNativeAdmissionRefusal({
    version: 1,
    reasons: (value.reasons as readonly unknown[]).map(runtimeReason),
  });
  return read !== undefined && JSON.stringify(read) === JSON.stringify(value);
}

/** A reason in the runtime's own field names, for {@link readReason}. */
function runtimeReason(value: unknown): unknown {
  if (!isRecord(value)) {
    return value;
  }
  const names: Readonly<Record<string, string | undefined>> = {
    availableBytes: "available_bytes",
    requiredBytes: "required_bytes",
    freeBytes: "free_bytes",
    existingPoolRequiredBytes: "existing_pool_required_bytes",
  };
  return Object.fromEntries(
    Object.entries(value).map(([key, item]) => [names[key] ?? key, item])
  );
}

const GIB = 1024 ** 3;

function gibText(tenths: number): string {
  return `${tenths % 10 === 0 ? String(tenths / 10) : (tenths / 10).toFixed(1)} GiB`;
}

/**
 * What the host has, rounded down to a tenth of a GiB: an amount just under a
 * requirement never prints as the requirement itself.
 */
export function nativeAdmissionObserved(value: number): string {
  return gibText(Math.floor((value * 10) / GIB));
}

/** What a start needs, rounded up to a tenth of a GiB. */
export function nativeAdmissionRequired(value: number): string {
  return gibText(Math.ceil((value * 10) / GIB));
}

function diskSentence(
  reason: Extract<NativeAdmissionReason, { kind: "disk" }>
): string {
  const free = nativeAdmissionObserved(reason.freeBytes);
  const required = nativeAdmissionRequired(reason.requiredBytes);
  if (reason.basis === "research-floor") {
    return `Free disk is ${free}; the research profile needs ${required} free.`;
  }
  if (reason.basis !== NATIVE_ADMISSION_NEW_POOL) {
    return `Free disk is ${free}; a native start with the VM in place needs ${required} free.`;
  }
  const later = reason.existingPoolRequiredBytes;
  if (later === undefined) {
    return `Free disk is ${free}; the first native start needs ${required} free.`;
  }
  return `Free disk is ${free}; the first native start needs ${required} free (${nativeAdmissionRequired(reason.requiredBytes - later)} for the VM's disks plus a ${nativeAdmissionRequired(later)} reserve), and later starts with the VM in place need ${nativeAdmissionRequired(later)}.`;
}

const PRESSURE_SENTENCES: Readonly<
  Record<NativeAdmissionPressureState, string>
> = {
  critical:
    "macOS reports critical memory pressure; a native start needs it to ease first.",
  warning:
    "macOS reports memory pressure at the warning level; this profile needs normal pressure.",
  unknown:
    "macOS memory pressure could not be read; a native start needs a known level.",
};

/** One sentence for one reason, with its numbers. */
export function nativeAdmissionReasonSentence(
  reason: NativeAdmissionReason
): string {
  switch (reason.kind) {
    case "host":
      return "The native engine needs an Apple Silicon Mac.";
    case "memory":
      return reason.basis === "raw-free-pages"
        ? `Free memory is ${nativeAdmissionObserved(reason.availableBytes)}; the research profile needs ${nativeAdmissionRequired(reason.requiredBytes)}.`
        : `Available memory is ${nativeAdmissionObserved(reason.availableBytes)} (free plus file cache); a native start needs ${nativeAdmissionRequired(reason.requiredBytes)}.`;
    case "memory_pressure":
      return PRESSURE_SENTENCES[reason.state];
    case "load":
      return "The one-minute load is at or above this profile's ceiling.";
    case "disk":
      return diskSentence(reason);
    case "thermal":
      return "macOS reports a thermal or performance warning; a native start needs none.";
    case "swap":
      return "macOS swapped memory out while the start was being checked; a native start needs a host that is not swapping.";
    default:
      return reason satisfies never;
  }
}

/** Every reason of a refusal, one sentence each, in the runtime's order. */
export function nativeAdmissionRefusalText(
  refusal: NativeAdmissionRefusal
): string {
  return refusal.reasons.map(nativeAdmissionReasonSentence).join(" ");
}

/**
 * What to do about a refusal, as the start of a sentence: the caller ends it
 * with the command to run next.
 */
export function nativeAdmissionRemedy(refusal: NativeAdmissionRefusal): string {
  const kinds = new Set(refusal.reasons.map((reason) => reason.kind));
  if (kinds.has("host")) {
    return "Switch this project to the Compose engine";
  }
  const steps: string[] = [];
  if (kinds.has("disk")) {
    steps.push("free disk space");
  }
  if (
    kinds.has("memory") ||
    kinds.has("memory_pressure") ||
    kinds.has("swap")
  ) {
    steps.push("close applications to free memory");
  }
  if (kinds.has("thermal") || kinds.has("load")) {
    steps.push("let the machine settle");
  }
  const last = steps.pop() ?? "";
  const list = steps.length === 0 ? last : `${steps.join(", ")} and ${last}`;
  return `${list.charAt(0).toUpperCase()}${list.slice(1)}`;
}

/**
 * The whole line of a start the runtime refused before booting its VM. Nothing
 * was started and nothing is retained, so it names no `hack ps`, no retained
 * state and no pool to stop: only the reasons, their numbers and the next step.
 */
export function nativeAdmissionRefusalMessage(
  refusal: NativeAdmissionRefusal
): string {
  return `Native start refused (admission_rejected): the native VM was not started. ${nativeAdmissionRefusalText(refusal)} ${nativeAdmissionRemedy(refusal)}, then run the command again.`;
}

/**
 * The same line for a refusal whose reasons this version could not read (a
 * runtime from another release). The start was still refused before any VM
 * work, so it points at the doctor check, which asks the runtime again, and
 * at nothing to inspect or stop.
 */
export function nativeAdmissionUnreadMessage(doctorCommand: string): string {
  return `Native start refused (admission_rejected): the native VM was not started. The runtime did not name its reasons in a form this version reads. Run ${doctorCommand} for the native start capacity check.`;
}

/**
 * Doctor machine check: whether the native runtime would boot its VM now
 * (HACK-3001).
 *
 * A native start that has to boot the VM is refused when the host is short of
 * free disk or memory, under memory pressure or thermally throttled. This
 * check asks the runtime the same question before the user tries a start
 * (`runtime probe --profile development --json`) and reports the same numbers
 * a refused `hack up` prints. The probe reads host counters only: it starts
 * nothing and changes nothing.
 *
 * A VM that is already running is not probed: a start joins it and takes no
 * new disk or memory, so the runtime does not check for it either.
 */

import {
  type NativeAdmissionReason,
  nativeAdmissionObserved,
  nativeAdmissionRefusalText,
  nativeAdmissionRemedy,
  nativeAdmissionRequired,
  readNativeAdmissionRefusal,
} from "../backends/native-admission-refusal.ts";
import { isRecord } from "./guards.ts";

export const NATIVE_START_CAPACITY_CHECK = "native start capacity";

/** The `nativeStartCapacity` JSON field: host numbers and closed reasons only. */
export type NativeStartCapacityReport = {
  /**
   * `running`: the VM is up, so a start needs nothing more. `admitted` and
   * `refused`: what the runtime answered. `unknown`: it could not be asked.
   */
  readonly state: "running" | "admitted" | "refused" | "unknown";
  readonly diskFreeBytes: number | null;
  /** What this start needs free: more for a first start, which creates the VM's disks. */
  readonly diskRequiredBytes: number | null;
  /** Whether the next start is a first start, with no VM disks in place. */
  readonly firstStart: boolean | null;
  /** Free memory plus file cache, as the runtime estimates it. */
  readonly memoryAvailableBytes: number | null;
  readonly memoryRequiredBytes: number | null;
  /** Why a start would be refused; empty unless `state` is `refused`. */
  readonly reasons: readonly NativeAdmissionReason[];
};

const FIRST_START = "new-pool-storage-overlay-host-reserve";
const EXISTING_VM = [
  "verified-live-owned-pool-host-reserve",
  "verified-stopped-owned-pool-host-reserve",
];

function byteCount(value: unknown): number | null {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0
    ? value
    : null;
}

function firstStart(basis: unknown): boolean | null {
  if (basis === FIRST_START) {
    return true;
  }
  return typeof basis === "string" && EXISTING_VM.includes(basis)
    ? false
    : null;
}

const NOTHING: Omit<NativeStartCapacityReport, "state"> = {
  diskFreeBytes: null,
  diskRequiredBytes: null,
  firstStart: null,
  memoryAvailableBytes: null,
  memoryRequiredBytes: null,
  reasons: [],
};

/** Reads the fields this check needs from a `runtime probe --profile` reply. */
export function readNativeStartCapacity(
  probe: unknown
): NativeStartCapacityReport {
  if (!(isRecord(probe) && typeof probe.admitted === "boolean")) {
    return { state: "unknown", ...NOTHING };
  }
  const numbers = {
    diskFreeBytes: byteCount(probe.disk_free_bytes),
    diskRequiredBytes: byteCount(probe.minimum_disk_free_bytes),
    firstStart: firstStart(probe.disk_budget_basis),
    memoryAvailableBytes: byteCount(probe.free_plus_file_cache_estimate_bytes),
    memoryRequiredBytes: byteCount(probe.minimum_free_memory_bytes),
  };
  if (probe.admitted) {
    return { state: "admitted", ...numbers, reasons: [] };
  }
  return {
    state: "refused",
    ...numbers,
    reasons: readNativeAdmissionRefusal(probe.refusal)?.reasons ?? [],
  };
}

function admittedMessage(report: NativeStartCapacityReport): string {
  const parts: string[] = [];
  if (report.diskFreeBytes !== null && report.diskRequiredBytes !== null) {
    const need = nativeAdmissionRequired(report.diskRequiredBytes);
    let why = `a start needs ${need}`;
    if (report.firstStart === true) {
      why = `a first start needs ${need}`;
    } else if (report.firstStart === false) {
      why = `a start with the VM in place needs ${need}`;
    }
    parts.push(
      `Free disk is ${nativeAdmissionObserved(report.diskFreeBytes)} (${why}).`
    );
  }
  if (
    report.memoryAvailableBytes !== null &&
    report.memoryRequiredBytes !== null
  ) {
    parts.push(
      `Available memory is ${nativeAdmissionObserved(report.memoryAvailableBytes)} (a start needs ${nativeAdmissionRequired(report.memoryRequiredBytes)}).`
    );
  }
  return ["This Mac has room to start the native VM.", ...parts].join(" ");
}

export function nativeStartCapacityCheck(opts: {
  /** Whether `runtime status` proved the VM running with a live process. */
  readonly running: boolean;
  /** The `runtime probe --profile development --json` reply, or null. */
  readonly probe: unknown;
}): {
  readonly name: typeof NATIVE_START_CAPACITY_CHECK;
  readonly status: "ok" | "warn";
  readonly message: string;
  /** A refusal prints whole, as its own summary row: its numbers are the point. */
  readonly standaloneSummary?: true;
  readonly nativeStartCapacity: NativeStartCapacityReport;
} {
  const name = NATIVE_START_CAPACITY_CHECK;
  if (opts.running) {
    return {
      name,
      status: "ok",
      message:
        "The native VM is running; a start joins it and needs no new disk or memory.",
      nativeStartCapacity: { state: "running", ...NOTHING },
    };
  }
  const report = readNativeStartCapacity(opts.probe);
  if (report.state === "admitted") {
    return {
      name,
      status: "ok",
      message: admittedMessage(report),
      nativeStartCapacity: report,
    };
  }
  if (report.state === "refused" && report.reasons.length > 0) {
    const refusal = { reasons: report.reasons };
    return {
      name,
      status: "warn",
      standaloneSummary: true,
      message: `A native start would be refused now. ${nativeAdmissionRefusalText(refusal)} ${nativeAdmissionRemedy(refusal)}, then run hack up.`,
      nativeStartCapacity: report,
    };
  }
  return {
    name,
    status: "warn",
    message:
      report.state === "refused"
        ? "A native start would be refused now; the runtime gave no reason this version can read."
        : "Native start capacity could not be checked: the runtime probe gave no answer.",
    nativeStartCapacity: report,
  };
}

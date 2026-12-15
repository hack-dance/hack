import { createClosedRefusalRegistry } from "./closed-refusal-registry.ts";
import {
  NATIVE_STORAGE_TIMEOUT_ENV,
  NativeStorageTotalBudgetError,
} from "./compose-startup-budget.ts";
import {
  NativeComposeOwnershipError,
  nativeComposeProbeFailure,
} from "./native-compose-ownership.ts";
import { NativeComposeGenerationError } from "./native-compose-private-state.ts";
import {
  copyNativeComposeReadTimeout,
  type NativeComposeReadTimeout,
  nativeComposeReadTimeout,
} from "./native-compose-read-timeout.ts";

/** Fixed first failing owner boundary. Read facts, when available, are added at lookup. */
export type NativeComposeEffectRefusal = {
  readonly stage:
    | "effect-boundary"
    | "effect-receipt"
    | "effect-admission"
    | "effect-prepublication"
    | "effect-intent"
    | "effect-entry"
    | "effect-source"
    | "effect-projection"
    | "effect-freshness"
    | "effect-witness"
    | "effect-ownership"
    | "effect-storage-observation"
    | "effect-execution"
    | "effect-finalization"
    | "storage-enrollment"
    | "storage-selection"
    | "storage-cold-absence"
    | "storage-dependency"
    | "storage-expectation-admission"
    | "storage-expectation-write"
    | "storage-journal"
    | "storage-enrollment-read"
    | "storage-provision"
    | "storage-root"
    | "storage-seed"
    | "storage-verify"
    | "storage-root-after"
    | "storage-completion-write"
    | "storage-publication"
    | "storage-target"
    | "storage-helper-create"
    | "storage-helper-policy"
    | "storage-helper-start"
    | "storage-helper-response"
    | "storage-helper-cleanup"
    | "workload-execution"
    | "guard-fresh-before"
    | "guard-ownership"
    | "guard-storage"
    | "guard-fresh-after"
    | "compose-child"
    | "compose-readiness"
    | "compose-file-readiness"
    | "vm-file-readiness"
    | "vm-retirement-admission"
    | "vm-retirement-observation"
    | "vm-retirement-observer-stop"
    | "vm-retirement-observer-removal"
    | "vm-retirement-volume-policy"
    | "vm-retirement-volume-removal"
    | "compose-routing-readiness";
  readonly reason:
    | "private-state"
    | "private-busy"
    | "private-uncertain"
    | "private-stale"
    | "resource-ownership"
    | "network-transition"
    | "probe-operation"
    | "probe-child"
    | "probe-timeout"
    | "probe-cancel"
    | "probe-budget"
    | "storage-budget"
    | "probe-capture"
    | "probe-decode"
    | "probe-unclassified"
    | "helper-shape"
    | "helper-command"
    | "helper-labels"
    | "helper-host-policy"
    | "helper-mount-cardinality"
    | "helper-program-mount"
    | "helper-storage-request"
    | "helper-storage-identity"
    | "helper-storage-mount"
    | "helper-policy-stability"
    | "engine-inventory-changed"
    | "engine-changed"
    | "engine-unverified"
    | "unclassified";
};

const stages: readonly NativeComposeEffectRefusal["stage"][] = [
  "effect-boundary",
  "effect-receipt",
  "effect-admission",
  "effect-prepublication",
  "effect-intent",
  "effect-entry",
  "effect-source",
  "effect-projection",
  "effect-freshness",
  "effect-witness",
  "effect-ownership",
  "effect-storage-observation",
  "effect-execution",
  "effect-finalization",
  "storage-enrollment",
  "storage-selection",
  "storage-cold-absence",
  "storage-dependency",
  "storage-expectation-admission",
  "storage-expectation-write",
  "storage-journal",
  "storage-enrollment-read",
  "storage-provision",
  "storage-root",
  "storage-seed",
  "storage-verify",
  "storage-root-after",
  "storage-completion-write",
  "storage-publication",
  "storage-target",
  "storage-helper-create",
  "storage-helper-policy",
  "storage-helper-start",
  "storage-helper-response",
  "storage-helper-cleanup",
  "workload-execution",
  "guard-fresh-before",
  "guard-ownership",
  "guard-storage",
  "guard-fresh-after",
  "compose-child",
  "compose-readiness",
  "compose-file-readiness",
  "vm-file-readiness",
  "vm-retirement-admission",
  "vm-retirement-observation",
  "vm-retirement-observer-stop",
  "vm-retirement-observer-removal",
  "vm-retirement-volume-policy",
  "vm-retirement-volume-removal",
  "compose-routing-readiness",
];
const reasons: readonly NativeComposeEffectRefusal["reason"][] = [
  "private-state",
  "private-busy",
  "private-uncertain",
  "private-stale",
  "resource-ownership",
  "network-transition",
  "probe-operation",
  "probe-child",
  "probe-timeout",
  "probe-cancel",
  "probe-budget",
  "storage-budget",
  "probe-capture",
  "probe-decode",
  "probe-unclassified",
  "helper-shape",
  "helper-command",
  "helper-labels",
  "helper-host-policy",
  "helper-mount-cardinality",
  "helper-program-mount",
  "helper-storage-request",
  "helper-storage-identity",
  "helper-storage-mount",
  "helper-policy-stability",
  "engine-inventory-changed",
  "engine-changed",
  "engine-unverified",
  "unclassified",
];

/** First attach wins: the first failing owner boundary is the one reported. */
const registry = createClosedRefusalRegistry<
  NativeComposeEffectRefusal["stage"],
  NativeComposeEffectRefusal["reason"]
>({
  stages,
  reasons,
  firstWins: true,
  label: "Native Compose effect diagnostic",
});

/** Look up the issued boundary and any recorded readiness read timeout by error identity. */
export function nativeComposeEffectRefusal(
  error: unknown
):
  | (NativeComposeEffectRefusal & Partial<NativeComposeReadTimeout>)
  | undefined {
  const refusal = registry.lookup(error);
  if (
    refusal?.stage === "compose-readiness" &&
    refusal.reason === "probe-timeout"
  ) {
    const timeout = nativeComposeReadTimeout(error);
    if (timeout) {
      return Object.freeze({ ...refusal, ...timeout });
    }
  }
  return refusal;
}

/** Accepts only closed data fields; it never retains the error message or cause. */
export function attachNativeComposeEffectRefusal(
  error: object,
  diagnostic: unknown
): void {
  registry.attach(error, diagnostic);
}

/** Diagnostic failure cannot replace the original rejection, including primitive throws. */
export function retainNativeComposeEffectRefusal(
  error: unknown,
  diagnostic: NativeComposeEffectRefusal
): void {
  registry.retain(error, diagnostic);
}

/**
 * Refusals issued because a native storage carrier exhausted its named budget.
 * A start phase that spends its whole-phase storage exclusion cap refuses with
 * `NativeStorageTotalBudgetError`, which maps to the same reason.
 */
const storageBudgetRefusals = new WeakSet<object>();

/**
 * Mark a refusal whose cause is an exhausted native storage carrier budget
 * (`HACK_NATIVE_STORAGE_TIMEOUT_MS`), so its effect reason names that budget.
 * It grants nothing and changes no check, deadline or retention.
 */
export function markNativeComposeStorageBudgetRefusal(error: object): void {
  storageBudgetRefusals.add(error);
}

function storageBudgetRefusal(error: unknown): boolean {
  return (
    error instanceof NativeStorageTotalBudgetError ||
    (typeof error === "object" &&
      error !== null &&
      storageBudgetRefusals.has(error))
  );
}

/**
 * Refusals issued because the engine's container or volume list kept changing
 * through every attempt of one native storage holder read.
 */
const engineInventoryRefusals = new WeakSet<object>();

/**
 * Mark a refusal whose cause is other activity on the Docker engine during a
 * native storage holder read, so its effect reason names that cause. It grants
 * nothing and changes no check, deadline or retention.
 */
export function markNativeComposeEngineInventoryRefusal(error: object): void {
  engineInventoryRefusals.add(error);
}

type EngineRefusal = "engine-changed" | "engine-unverified" | "probe-timeout";
const engineRefusals = new WeakMap<object, EngineRefusal>();

/** Preserve the cause if an armed operation wraps this failure as uncertain. */
export function markNativeComposeEngineRefusal(
  error: object,
  reason: EngineRefusal
): void {
  engineRefusals.set(error, reason);
}

/** The reason of a refusal marked by its issuer, read without touching the error's properties. */
function markedRefusalReason(
  error: unknown
): "storage-budget" | "engine-inventory-changed" | EngineRefusal | null {
  if (storageBudgetRefusal(error)) {
    return "storage-budget";
  }
  if (typeof error !== "object" || error === null) {
    return null;
  }
  return engineInventoryRefusals.has(error)
    ? "engine-inventory-changed"
    : (engineRefusals.get(error) ?? null);
}

/** Classify only a trusted error class's own closed data property; never invoke error getters. */
export function nativeComposeEffectReason(
  error: unknown
): NativeComposeEffectRefusal["reason"] {
  try {
    const marked = markedRefusalReason(error);
    if (marked) {
      return marked;
    }
    const code =
      typeof error === "object" && error !== null
        ? Object.getOwnPropertyDescriptor(error, "code")
        : undefined;
    if (code && Object.hasOwn(code, "value")) {
      if (error instanceof NativeComposeGenerationError) {
        switch (code.value) {
          case "E_NATIVE_COMPOSE_STATE":
            return "private-state";
          case "E_NATIVE_COMPOSE_BUSY":
            return "private-busy";
          case "E_NATIVE_COMPOSE_UNCERTAIN":
            return "private-uncertain";
          case "E_NATIVE_COMPOSE_STALE":
            return "private-stale";
          default:
            break;
        }
      }
      if (error instanceof NativeComposeOwnershipError) {
        const failure = nativeComposeProbeFailure(error);
        if (failure) {
          return `probe-${failure}`;
        }
        switch (code.value) {
          case "E_NATIVE_COMPOSE_OWNERSHIP":
            return "resource-ownership";
          case "E_NATIVE_COMPOSE_NETWORK_TRANSITION":
            return "network-transition";
          case "E_NATIVE_COMPOSE_PROBE_TIMEOUT":
            return "probe-timeout";
          case "E_NATIVE_COMPOSE_PROBE_CANCELLED":
            return "probe-cancel";
          case "E_NATIVE_COMPOSE_PROBE_BUDGET":
            return "probe-budget";
          case "E_NATIVE_COMPOSE_PROBE":
            return "probe-unclassified";
          default:
            break;
        }
      }
    }
  } catch {
    /* Optional diagnostics cannot replace the original rejection. */
  }
  return "unclassified";
}

function ownData(value: unknown, key: string): unknown {
  if (typeof value !== "object" || value === null) {
    return undefined;
  }
  const descriptor = Object.getOwnPropertyDescriptor(value, key);
  return descriptor && Object.hasOwn(descriptor, "value")
    ? descriptor.value
    : undefined;
}

/**
 * One fixed human line for the closed boundary carried in public CLI error
 * detail, so a command without `--json` (such as `exec`) still names it.
 * Anything but a known stage and reason pair yields null; accessors are not read.
 */
export function nativeComposeEffectRefusalSummary(
  detail: unknown
): string | null {
  try {
    const refusal = ownData(detail, "native_compose_effect_refusal");
    const stage = stages.find((value) => value === ownData(refusal, "stage"));
    const reason = reasons.find(
      (value) => value === ownData(refusal, "reason")
    );
    if (!(stage && reason)) {
      return null;
    }
    if (reason === "storage-budget") {
      return `Refusal boundary: ${stage} (${reason}); the native storage budget ${NATIVE_STORAGE_TIMEOUT_ENV} was exhausted; values omitted.`;
    }
    if (reason === "engine-inventory-changed") {
      return `Refusal boundary: ${stage} (${reason}); other containers or volumes on this Docker engine kept changing during the storage check, so retry when that activity settles; values omitted.`;
    }
    return `Refusal boundary: ${stage} (${reason}); values omitted.`;
  } catch {
    return null;
  }
}

/** Keep the original issued boundary through a deliberate fixed-code translation. */
export function copyNativeComposeEffectRefusal(
  source: unknown,
  target: object
): void {
  try {
    const diagnostic = registry.lookup(source);
    if (diagnostic && !registry.lookup(target)) {
      retainNativeComposeEffectRefusal(target, diagnostic);
      copyNativeComposeReadTimeout(source, target);
    }
  } catch {
    /* Preserve primary/cleanup failure precedence. */
  }
}

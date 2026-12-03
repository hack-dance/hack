import { isRecord } from "./guards.ts";
import type {
  NativeConfigDiagnostic,
  NativeConfigPlanResult,
} from "./native-config-compiler.ts";

/** The compiler's code for an `env_ref` whose managed key the store lacks. */
export const MISSING_ENV_REFERENCE = "missing_env_reference";

/**
 * One declared environment variable whose `env_ref` names a managed key the
 * selected env store does not hold. Names only: no value is read or returned.
 */
export type NativeMissingEnvReference = {
  /** `service` or `job` for a workload; `other` for any other declaration (for example host hooks). */
  readonly kind: "service" | "job" | "other";
  /** The workload name, or null when `kind` is `other`. */
  readonly workload: string | null;
  /** The variable the workload would receive. */
  readonly variable: string | null;
  /** The managed key it references, when the normalized plan names it. */
  readonly env_ref: string | null;
  /** The compiler's JSON pointer, line and column in the authored document. */
  readonly pointer: string;
  readonly line: number;
  readonly column: number;
  readonly document: string;
};

/**
 * Per-workload view of the compiler's `missing_env_reference` diagnostics.
 * The compiler stays the source of truth: this only decodes its pointers and
 * reads the referenced key name from the same plan, in diagnostic order.
 */
export function nativeMissingEnvReferences(
  result: NativeConfigPlanResult
): readonly NativeMissingEnvReference[] {
  if (!result.ok) {
    return [];
  }
  return result.environment_plan.diagnostics
    .filter((diagnostic) => diagnostic.code === MISSING_ENV_REFERENCE)
    .map((diagnostic) => describe({ diagnostic, plan: result.plan }));
}

/** One line per missing reference, for text output. */
export function formatNativeMissingEnvReference(
  missing: NativeMissingEnvReference
): string {
  const where = `${missing.document} ${missing.line}:${missing.column}`;
  const key = missing.env_ref ?? missing.variable ?? missing.pointer;
  if (missing.kind === "other" || missing.workload === null) {
    return `${missing.pointer} expects ${key}, which isn't set (${where}). Set it with hack env set ${key}.`;
  }
  const into =
    missing.variable && missing.variable !== key
      ? ` as ${missing.variable}`
      : "";
  return `${missing.kind} ${missing.workload} expects ${key}${into}, which isn't set (${where}). Set it with hack env set ${key}.`;
}

function describe(opts: {
  readonly diagnostic: NativeConfigDiagnostic;
  readonly plan: Readonly<Record<string, unknown>>;
}): NativeMissingEnvReference {
  const { diagnostic } = opts;
  const segments = pointerSegments(diagnostic.pointer);
  const [section, workload, field, variable] = segments;
  const workloadKind =
    section !== undefined && Object.hasOwn(WORKLOAD_SECTIONS, section)
      ? WORKLOAD_SECTIONS[section]
      : null;
  const isWorkload =
    workloadKind !== null &&
    segments.length === 4 &&
    workload !== undefined &&
    field === "environment";
  const value = valueAt({ root: opts.plan, segments });
  const envRef =
    isRecord(value) && typeof value.env_ref === "string" ? value.env_ref : null;
  return {
    kind: isWorkload && workloadKind ? workloadKind : "other",
    workload: isWorkload ? (workload ?? null) : null,
    variable: isWorkload ? (variable ?? null) : (segments.at(-1) ?? null),
    env_ref: envRef,
    pointer: diagnostic.pointer,
    line: diagnostic.line,
    column: diagnostic.column,
    document: diagnostic.document ?? "project",
  };
}

const WORKLOAD_SECTIONS: Readonly<Record<string, "service" | "job">> = {
  services: "service",
  jobs: "job",
};
const ARRAY_INDEX = /^(0|[1-9][0-9]*)$/;

/** RFC 6901 reference tokens. */
function pointerSegments(pointer: string): readonly string[] {
  if (!pointer.startsWith("/")) {
    return [];
  }
  return pointer
    .slice(1)
    .split("/")
    .map((token) => token.replaceAll("~1", "/").replaceAll("~0", "~"));
}

function valueAt(opts: {
  readonly root: unknown;
  readonly segments: readonly string[];
}): unknown {
  let current: unknown = opts.root;
  for (const segment of opts.segments) {
    if (Array.isArray(current) && ARRAY_INDEX.test(segment)) {
      current = current[Number(segment)];
    } else if (isRecord(current) && Object.hasOwn(current, segment)) {
      current = current[segment];
    } else {
      return undefined;
    }
  }
  return current;
}

import { isRecord } from "./guards.ts";

/**
 * The native graph adapter's refusal code for a native-format project outside
 * its supported subset (`refused()` in runtime-core's `project/native.rs`).
 * `hack up` reports it as `E_NATIVE_PROJECT_UNSUPPORTED`.
 */
export const NATIVE_START_SUBSET_CODE = "native_graph_subset";

/**
 * Top-level settings of a compiled plan that the native graph adapter refuses
 * for a native-format project (HACK-2908). Each entry mirrors one condition in
 * `compile_inputs`; `tests/native-authored-start-admission.test.ts` fails when
 * the adapter stops refusing one, so the entry is removed in the same change.
 */
const REFUSED_SETTINGS = ["routes", "open"] as const;

export type NativeStartRefusedSetting = (typeof REFUSED_SETTINGS)[number];

/** What `config validate` reports when the native engine will refuse the start. */
export type NativeStartPreview = {
  readonly supported: false;
  readonly code: typeof NATIVE_START_SUBSET_CODE;
  readonly unsupported: readonly NativeStartRefusedSetting[];
  readonly message: string;
};

/**
 * The settings in a compiled plan that make the native engine refuse to start
 * a native-format project, in a fixed order. Empty when none is set. This
 * covers only the whole-setting refusals listed above, not the rest of the
 * native subset (images, mounts, readiness). Pure: no runtime or state access.
 */
export function nativeStartRefusedSettings(
  plan: unknown
): readonly NativeStartRefusedSetting[] {
  if (!isRecord(plan)) {
    return [];
  }
  return REFUSED_SETTINGS.filter(
    (key) => plan[key] !== undefined && plan[key] !== null
  );
}

/** The validate preview for a plan, or undefined when no listed setting is set. */
export function nativeStartPreview(
  plan: unknown
): NativeStartPreview | undefined {
  const unsupported = nativeStartRefusedSettings(plan);
  if (unsupported.length === 0) {
    return;
  }
  const names = unsupported.join(" and ");
  return {
    supported: false,
    code: NATIVE_START_SUBSET_CODE,
    unsupported,
    message: `This project will not start on the native engine yet: it sets ${names}, which the native engine does not support for a native-format project. hack up refuses it with E_NATIVE_PROJECT_UNSUPPORTED (${NATIVE_START_SUBSET_CODE}).`,
  };
}

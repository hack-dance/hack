import { expect } from "bun:test";
import { nativeAuthoredFormRefusal } from "../../src/lib/native-authored-command.ts";
import type { NativeComposeCommandOptions } from "../../src/lib/native-compose-command.ts";

/**
 * HACK-2950: state the platform of an authored (native-format) refusal.
 *
 * Off macOS, authored dispatch refuses every native-engine form with
 * `E_NATIVE_PROJECT_UNSUPPORTED` before it looks at the operation or its flags
 * (the platform gates in src/lib/native-authored-command.ts). A row that
 * expects that code therefore passes on hosted Linux CI even when macOS
 * supports the form, and fails only on a Mac (PR #1422: `restart --json`).
 *
 * Each authored row names the macOS outcome of its form. The helpers check it
 * against the source's own form checks for macOS and for Linux, on every host,
 * and return the code to expect on this host.
 */

export const NATIVE_AUTHORED_UNSUPPORTED = "E_NATIVE_PROJECT_UNSUPPORTED";

/** The options an authored request reaches dispatch with; `cwd` is filled in. */
export type AuthoredForm = Partial<NativeComposeCommandOptions>;

/**
 * The form-level refusal code for `form` on `platform`, or null when its form
 * checks pass there (dispatch then goes on to runtime selection and a runner).
 * A form without an `operation` is `up`, as in the in-process fixtures.
 */
export function authoredFormRefusalCode(
  form: AuthoredForm,
  platform: NodeJS.Platform
): string | null {
  return (
    nativeAuthoredFormRefusal(
      { cwd: "/authored-form", operation: "up", ...form },
      platform
    )?.code ?? null
  );
}

/**
 * The code to expect on this host for an authored native-engine form whose
 * macOS outcome is `darwin`. Off macOS it is always
 * `E_NATIVE_PROJECT_UNSUPPORTED`.
 */
export function authoredNativeExpectation(opts: {
  readonly darwin: string;
}): string {
  return process.platform === "darwin"
    ? opts.darwin
    : NATIVE_AUTHORED_UNSUPPORTED;
}

/**
 * Asserts that the form checks refuse `form` as unsupported on macOS as well
 * as off it, so the row does not rely on the off-macOS gate. Returns the code
 * to expect on this host.
 */
export function unsupportedEverywhere(form: AuthoredForm): string {
  expectForm(form, NATIVE_AUTHORED_UNSUPPORTED);
  return NATIVE_AUTHORED_UNSUPPORTED;
}

function expectForm(form: AuthoredForm, darwin: string | null): void {
  expect({
    form,
    darwin: authoredFormRefusalCode(form, "darwin"),
    linux: authoredFormRefusalCode(form, "linux"),
  }).toEqual({ form, darwin, linux: NATIVE_AUTHORED_UNSUPPORTED });
}

/**
 * Asserts that macOS's form checks pass `form`, and that off macOS the gate
 * refuses it as unsupported. `darwin` is the code the rest of dispatch gives
 * in the row's own fixture on macOS. Returns the code to expect on this host.
 */
export function supportedOnMacos(
  form: AuthoredForm,
  opts: { readonly darwin: string }
): string {
  expectForm(form, null);
  return authoredNativeExpectation(opts);
}

/**
 * Asserts that macOS's form checks refuse `form` with the different code
 * `darwin` (for example the foreground-only `E_USAGE` of a detached start),
 * and that off macOS the gate refuses it as unsupported. Returns the code to
 * expect on this host.
 */
export function refusedOnMacosAs(form: AuthoredForm, darwin: string): string {
  expectForm(form, darwin);
  return authoredNativeExpectation({ darwin });
}

import { accessSync, constants, realpathSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { nativePlatformRefusal } from "../backends/native-beta.ts";
import { normalizeHomeDir } from "./home-dir.ts";

export type NativeDefaultAvailability = {
  readonly platform: string;
  readonly arch: string;
  readonly bundledRuntimePresent: boolean;
  readonly platformRefusal: string | null;
};

/** Use the real executable location so Homebrew and user symlinks work. */
export function bundledNativeBinary(
  env: Readonly<Record<string, string | undefined>>,
  opts?: { readonly execPath?: string }
): string | undefined {
  let executable: string | undefined;
  try {
    executable = realpathSync(opts?.execPath ?? process.execPath);
  } catch {
    executable = undefined;
  }
  const directory = executable ? dirname(executable) : undefined;
  const configuredAssets = normalizeHomeDir(env.HACK_ASSETS_DIR);
  const hackHome = normalizeHomeDir(env.HACK_HOME);
  const userHome = normalizeHomeDir(env.HOME) ?? normalizeHomeDir(homedir());
  for (const path of [
    ...(configuredAssets ? [join(configuredAssets, "native/hack-native")] : []),
    ...(directory
      ? [
          join(directory, "assets/native/hack-native"),
          join(directory, "../assets/native/hack-native"),
          join(directory, "hack-native"),
        ]
      : []),
    ...(hackHome ? [join(hackHome, "assets/native/hack-native")] : []),
    ...(userHome ? [join(userHome, ".hack/assets/native/hack-native")] : []),
  ]) {
    try {
      accessSync(path, constants.X_OK);
      return path;
    } catch {
      // Try the next supported archive or installed layout.
    }
  }
  return undefined;
}

/**
 * Evaluate whether the implicit default engine may select native on this host.
 * Passes an empty env to {@link nativePlatformRefusal} so development overrides
 * like HACK_NATIVE_BINARY never change the implicit default on non-Apple-Silicon
 * hosts; explicit native selection keeps its own platform validation.
 */
export function detectNativeDefaultAvailability(opts?: {
  readonly platform?: string;
  readonly arch?: string;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly execPath?: string;
  readonly bundledRuntimePresent?: boolean;
}): NativeDefaultAvailability {
  const platform = opts?.platform ?? process.platform;
  const arch = opts?.arch ?? process.arch;
  const platformRefusal = nativePlatformRefusal({
    platform,
    arch,
    env: {},
  });
  const bundledRuntimePresent =
    opts?.bundledRuntimePresent ??
    (platformRefusal === null &&
      bundledNativeBinary(opts?.env ?? process.env, {
        execPath: opts?.execPath,
      }) !== undefined);
  return {
    platform,
    arch,
    bundledRuntimePresent,
    platformRefusal,
  };
}

export function installedNativeAvailable(opts?: {
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly execPath?: string;
}): boolean {
  const availability = detectNativeDefaultAvailability(opts);
  return (
    availability.platformRefusal === null && availability.bundledRuntimePresent
  );
}

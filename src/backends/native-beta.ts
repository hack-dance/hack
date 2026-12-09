/** Bundled Apple Silicon preview and explicitly selected Linux candidate builds. */
export const NATIVE_BETA_DOCS_URL =
  "https://github.com/hack-dance/hack/blob/main/docs/versions/v5/install.md#turn-on-the-native-engine-preview";

export function nativeBetaNotice(): string {
  return `Native engine (preview): Apple Silicon macOS; Linux KVM development builds. Setup and limits: ${NATIVE_BETA_DOCS_URL}`;
}

export function nativeRuntimeUnavailableMessage(): string {
  return `Native (preview) requires the standard Apple Silicon macOS Hack install with its bundled runtime. Linux KVM builds are development-only; native project graph commands are unavailable. Reinstall Hack (${NATIVE_BETA_DOCS_URL}) or run with HACK_RUNTIME_BACKEND=compose.`;
}

/** Explicit development binaries keep their own platform validation. */
export function nativePlatformRefusal(opts: {
  readonly platform: string;
  readonly arch: string;
  readonly env: Readonly<Record<string, string | undefined>>;
}): string | null {
  if (opts.platform === "darwin" && opts.arch === "arm64") {
    return null;
  }
  if (opts.env.HACK_NATIVE_BINARY?.trim()) {
    return null;
  }
  const host = `${opts.platform === "darwin" ? "macOS" : opts.platform} ${opts.arch}`;
  return `Native (preview) supports Apple Silicon macOS only. This host is ${host}. Run with HACK_RUNTIME_BACKEND=compose.`;
}

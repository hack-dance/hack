import { isRecord } from "./guards.ts";
import type { ImportDocument } from "./native-config-import-parser.ts";

/**
 * Legacy project settings that the native document carries under the same
 * top-level key (HACK-2854). The value is copied as is; the native compiler
 * validates it when the candidate is compiled.
 */
const SETTINGS: Readonly<Record<string, readonly string[] | "value">> = {
  min_cli_version: "value",
  internal: ["dns", "tls", "extra_hosts"],
  oauth: ["enabled", "tld"],
  sessions: ["mux"],
  logs: [
    "follow_backend",
    "snapshot_backend",
    "clear_on_down",
    "retention_period",
  ],
  tools: "value",
  requires: "value",
  native: ["sourceLimitMiB", "startTimeoutSeconds"],
  localDirectories: "value",
};

/**
 * Refusal code for a setting that converts to the same native key but that
 * native projects do not apply yet. A converted project must behave as it
 * did, so the setting blocks Convert until it is applied (never ignored).
 * Each setting's application PR removes it from this set.
 */
export const NATIVE_APPLICATION_PENDING = "native_application_pending";
const APPLIED: ReadonlySet<string> = new Set([
  // Checked before native up/restart/run like legacy (HACK-2854).
  "min_cli_version",
  "tools",
  "requires",
  // Sets the project origin and HACK_DEV_HOST like legacy (HACK-2854).
  "dev_host",
  // Derives the v4 OAuth alias host (HACK-2854).
  "oauth",
]);
const APPLICATION_PENDING: ReadonlySet<string> = new Set(
  Object.keys(SETTINGS).filter((key) => !APPLIED.has(key))
);

type Mark = (
  document: ImportDocument,
  pointer: string,
  target: string,
  code?: string,
  descendants?: boolean
) => void;
type Refuse = (document: ImportDocument, pointer: string, code: string) => void;

type SettingsContext = {
  readonly config: Record<string, unknown>;
  readonly candidate: Record<string, unknown>;
  readonly mark: Mark;
  readonly refuse: Refuse;
};

function mapSetting(
  ctx: SettingsContext,
  key: string,
  shape: readonly string[] | "value"
): void {
  const value = ctx.config[key];
  const pointer = `/${key}`;
  if (shape === "value" || !isRecord(value)) {
    ctx.candidate[key] = value;
    ctx.mark("config", pointer, pointer, "exact", true);
    return;
  }
  const copied: Record<string, unknown> = {};
  for (const field of shape.filter((name) => Object.hasOwn(value, name))) {
    copied[field] = value[field];
    const path = `${pointer}/${field}`;
    ctx.mark("config", path, path, "exact", true);
  }
  ctx.candidate[key] = copied;
  ctx.mark("config", pointer, pointer);
}

function mapRemotes(ctx: SettingsContext): void {
  const remotes = ctx.config.remotes;
  if (isRecord(remotes) && Object.keys(remotes).length === 0) {
    ctx.mark("config", "/remotes", "", "empty_remotes_dropped");
  } else {
    ctx.refuse("config", "/remotes", "remotes_unsupported");
  }
}

/**
 * Map the legacy settings keys into the candidate:
 * - each known key and known sub-key goes to the same native path, and
 *   unknown sub-keys stay refused as their own rows (the native objects are
 *   strict, so nothing is dropped silently);
 * - a setting native projects do not apply yet is refused at its key with
 *   `native_application_pending`, keeping its target;
 * - `compose` start/stop budgets refuse (`compose_budgets_not_carried`):
 *   they change behaviour and have no native key yet;
 * - a non-empty `remotes` is refused: remotes are unsupported in v5.
 *
 * Used by the Convert preview only; adoption purposes keep their own
 * contracts (routing and branch storage own dev_host/oauth there).
 */
export function mapLegacySettings(ctx: SettingsContext): void {
  const pending = (key: string) => {
    if (APPLICATION_PENDING.has(key)) {
      ctx.refuse("config", `/${key}`, NATIVE_APPLICATION_PENDING);
    }
  };
  for (const [key, shape] of Object.entries(SETTINGS)) {
    if (Object.hasOwn(ctx.config, key)) {
      mapSetting(ctx, key, shape);
      pending(key);
    }
  }
  if (Object.hasOwn(ctx.config, "dev_host")) {
    ctx.candidate.dev_host = ctx.config.dev_host;
    ctx.mark("config", "/dev_host", "/dev_host");
    pending("dev_host");
  }
  if (Object.hasOwn(ctx.config, "compose")) {
    // Compose start/stop budgets change how the project starts and stops on
    // the Compose backend. Nothing consumes them during conversion and native
    // has no equivalent key yet, so carrying or dropping them needs a
    // decision: refuse rather than lose behaviour.
    ctx.refuse("config", "/compose", "compose_budgets_not_carried");
  }
  if (Object.hasOwn(ctx.config, "remotes")) {
    mapRemotes(ctx);
  }
}

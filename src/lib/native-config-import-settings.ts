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
const APPLICATION_PENDING: ReadonlySet<string> = new Set([
  "dev_host",
  ...Object.keys(SETTINGS),
]);

type Mark = (
  document: ImportDocument,
  pointer: string,
  target: string,
  code?: string,
  descendants?: boolean
) => void;
type Refuse = (document: ImportDocument, pointer: string, code: string) => void;

/**
 * Map the legacy settings keys into the candidate:
 * - each known key and known sub-key goes to the same native path, and
 *   unknown sub-keys stay refused as their own rows (the native objects are
 *   strict, so nothing is dropped silently);
 * - a setting native projects do not apply yet is refused at its key with
 *   `native_application_pending`, keeping its target;
 * - `compose` start budgets are used during conversion and not carried;
 * - a non-empty `remotes` is refused: remotes are unsupported in v5.
 *
 * `dev_host` and `oauth` are left to the routing and branch mappers in the
 * purposes that own them.
 */
export function mapLegacySettings(opts: {
  readonly config: Record<string, unknown>;
  readonly candidate: Record<string, unknown>;
  readonly mark: Mark;
  readonly refuse: Refuse;
  /** Keys another mapper owns in this purpose (routing: dev_host and oauth; branch storage: dev_host). */
  readonly ownedElsewhere: ReadonlySet<string>;
}): void {
  const { config, candidate, mark, refuse } = opts;
  for (const [key, shape] of Object.entries(SETTINGS)) {
    if (opts.ownedElsewhere.has(key)) {
      continue;
    }
    if (!Object.hasOwn(config, key)) {
      continue;
    }
    const value = config[key];
    const pointer = `/${key}`;
    if (shape === "value" || !isRecord(value)) {
      candidate[key] = value;
      mark("config", pointer, pointer, "exact", true);
    } else {
      const copied: Record<string, unknown> = {};
      for (const field of shape) {
        if (Object.hasOwn(value, field)) {
          copied[field] = value[field];
          mark(
            "config",
            `${pointer}/${field}`,
            `${pointer}/${field}`,
            "exact",
            true
          );
        }
      }
      candidate[key] = copied;
      mark("config", pointer, pointer);
    }
    if (APPLICATION_PENDING.has(key)) {
      refuse("config", pointer, NATIVE_APPLICATION_PENDING);
    }
  }
  if (
    Object.hasOwn(config, "dev_host") &&
    !opts.ownedElsewhere.has("dev_host")
  ) {
    mark("config", "/dev_host", "/dev_host");
    refuse("config", "/dev_host", NATIVE_APPLICATION_PENDING);
  }
  if (Object.hasOwn(config, "compose")) {
    mark("config", "/compose", "", "used_during_conversion", true);
  }
  if (Object.hasOwn(config, "remotes")) {
    const remotes = config.remotes;
    if (isRecord(remotes) && Object.keys(remotes).length === 0) {
      mark("config", "/remotes", "", "empty_remotes_dropped");
    } else {
      refuse("config", "/remotes", "remotes_unsupported");
    }
  }
}

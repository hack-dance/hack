import { expect } from "bun:test";

/**
 * Asserts a `hack open --json` payload printed by a real CLI run.
 *
 * The payload is `{ url }`, plus the documented DNS notice (`dns` and `hint`
 * together, see `OpenDnsNotice` in `src/lib/proxy-loopback.ts`) when the
 * machine running the test has no address for the host or, on macOS, no
 * resolver file for a Hack-managed suffix. Whether the notice appears depends
 * on that machine's resolver, so both shapes pass. The URL must match exactly,
 * and any other key fails.
 */
const ALLOWED_ROUTE_KEYS: ReadonlySet<string> = new Set([
  "url",
  "serving",
  "dns",
  "resolved_addresses",
  "dns_fix_command",
  "loopback_url",
  "hint",
]);

export function expectOpenPayload(stdout: string, url: string): void {
  const payload = JSON.parse(stdout) as Record<string, unknown>;
  expect(payload.url).toBe(url);
  if ("serving" in payload) {
    for (const key of Object.keys(payload)) {
      expect(ALLOWED_ROUTE_KEYS.has(key), `unexpected key: ${key}`).toBe(true);
    }
    expect(
      typeof payload.serving === "boolean" || payload.serving === "unknown"
    ).toBe(true);
    expect(["resolves", "unconfigured", "wrong_address", "unknown"]).toContain(
      payload.dns as string
    );
    if ("resolved_addresses" in payload) {
      expect(Array.isArray(payload.resolved_addresses)).toBe(true);
    }
    if ("dns_fix_command" in payload) {
      expect(typeof payload.dns_fix_command).toBe("string");
    }
    if ("loopback_url" in payload) {
      expect(typeof payload.loopback_url).toBe("string");
    }
    if ("hint" in payload) {
      expect(typeof payload.hint).toBe("string");
    }
    return;
  }
  const extra = Object.keys(payload)
    .filter((key) => key !== "url")
    .sort();
  if (extra.length > 0) {
    expect(extra).toEqual(["dns", "hint"]);
    expect(["unresolved", "unconfigured"]).toContain(payload.dns as string);
    expect(typeof payload.hint).toBe("string");
  }
}

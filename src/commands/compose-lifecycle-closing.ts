import type { RouteStatus } from "../lib/route-status.ts";
import {
  selectLifecycleAddress,
  writeLifecycleStarted,
} from "../ui/lifecycle-closing.ts";

export function writeComposeStarted(opts: {
  readonly addresses: ReadonlyMap<string, readonly string[]>;
  readonly running: readonly string[];
  readonly primaryHost: string | null;
  readonly durationMs: number;
  readonly routes?: readonly RouteStatus[];
}): void {
  const urls = opts.routes
    ? opts.routes.filter((route) => route.serving).map((route) => route.url)
    : [
        ...new Set(
          opts.running.flatMap((service) => opts.addresses.get(service) ?? [])
        ),
      ];
  // Container observations do not establish HTTP readiness. Counting these
  // routes leaves the first request to the user instead of warming it here.
  writeLifecycleStarted({
    url: selectLifecycleAddress(urls, opts.primaryHost),
    backend: "compose",
    durationMs: opts.durationMs,
    warming: urls.length,
    routes: opts.routes,
  });
}

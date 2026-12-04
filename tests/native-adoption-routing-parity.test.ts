import { expect, test } from "bun:test";
import { legacyComposeRoutingResolutionMatches } from "../src/lib/native-compose-adoption-routing-resolution.ts";
import { resolveNativeConfig } from "../src/lib/native-config-compiler.ts";
import { mapLegacyNativeRetainedRouting } from "../src/lib/native-config-import-plan.ts";
import { mapLegacyComposeRouting } from "../src/lib/native-config-import-routing.ts";
import type { NativeRoutingResolution } from "../src/lib/native-routing-plan-protocol.ts";
import { requireTestConfigCompiler } from "./helpers/test-config-compiler.ts";

// HACK-2854 answer 2: the retained-routing converter carries dev_host and
// oauth as their own keys instead of folding them into routes. Every URL the
// legacy project answered must still be answered, by the real compiler, and
// nothing else.
const COMPILER = requireTestConfigCompiler();
const COMPILER_TIMEOUT_MS = 60_000;

type Case = {
  readonly name: string;
  readonly devHost: string;
  readonly oauth?: Record<string, unknown>;
  readonly prefer?: "auto" | "alias" | "dev";
  readonly aliasHost: string | null;
  /** Only the apex route (an IP host has no subdomain routes). */
  readonly apexOnly?: boolean;
  /** Native has no dev_host for this host, so the pinned origin is kept. */
  readonly pinned?: boolean;
};

const CASES: readonly Case[] = [
  {
    name: "<p>.hack.local with the default tld, alias preferred",
    devHost: "original.hack.local",
    oauth: { enabled: true },
    prefer: "alias",
    aliasHost: "original.hack.gy",
  },
  {
    name: "<p>.hack with its own tld, auto preference",
    devHost: "original.hack",
    oauth: { enabled: true, tld: "dev" },
    prefer: "auto",
    aliasHost: "original.hack.dev",
  },
  {
    name: "oauth disabled keeps only the dev host",
    devHost: "original.hack.local",
    oauth: { enabled: false, tld: "gy" },
    aliasHost: null,
  },
  {
    name: "a custom domain gets no alias, as in v4",
    devHost: "app.example.test",
    oauth: { enabled: true },
    prefer: "dev",
    aliasHost: null,
  },
  {
    name: "no oauth at all",
    devHost: "original.hack.local",
    aliasHost: null,
  },
  {
    name: "an IPv4 dev_host keeps its pinned origin",
    devHost: "127.0.0.1",
    oauth: { enabled: true },
    aliasHost: null,
    apexOnly: true,
    pinned: true,
  },
];

function sites(host: string, alias: string | null, prefix?: string): string {
  const name = (base: string) => (prefix ? `${prefix}.${base}` : base);
  return [name(host), ...(alias ? [name(alias)] : [])].join(",");
}

function legacy(selected: Case) {
  const route = (caddy: string, port: number) => ({
    image: "synthetic/web:1",
    networks: ["default", "hack-dev"],
    labels: {
      caddy,
      "caddy.reverse_proxy": `{{upstreams ${port}}}`,
      "caddy.tls": "internal",
    },
  });
  const config = {
    name: "fixture",
    dev_host: selected.devHost,
    ...(selected.oauth ? { oauth: selected.oauth } : {}),
    ...(selected.prefer ? { open: { prefer: selected.prefer } } : {}),
    worktree: { auto_branch: false, inherit_local: false },
  };
  const compose = {
    name: "fixture",
    networks: { "hack-dev": { external: true } },
    services: {
      ...(selected.apexOnly
        ? {}
        : {
            api: route(
              sites(selected.devHost, selected.aliasHost, "api"),
              8080
            ),
          }),
      db: { image: "synthetic/db:1", volumes: ["data:/data"] },
      web: route(sites(selected.devHost, selected.aliasHost), 3000),
    },
    volumes: { data: {} },
  };
  return { config, compose };
}

/** Every origin the resolution serves: the project, its aliases and routes. */
function served(resolution: NativeRoutingResolution): string[] {
  return [
    resolution.project_origin,
    ...Object.values(resolution.aliases),
    ...Object.values(resolution.routes).flatMap((route) => [
      route.origin,
      ...Object.values(route.aliases),
    ]),
  ].sort();
}

for (const selected of CASES) {
  test(
    `every legacy URL still answers after conversion: ${selected.name}`,
    async () => {
      const { config, compose } = legacy(selected);
      const mapped = mapLegacyComposeRouting({ config, compose });
      expect(mapped).toBeDefined();
      const intent = mapped?.intent;
      expect(intent?.aliasHost).toBe(selected.aliasHost);
      const candidate = mapLegacyNativeRetainedRouting({
        configText: JSON.stringify(config),
        composeText: JSON.stringify(compose),
      }).candidate;
      const http = {
        ...(selected.apexOnly
          ? {}
          : { api: { service: "api", port: 8080, hostname: "api" } }),
        web: { service: "web", port: 3000, hostname: "project" },
      };
      if (selected.pinned) {
        expect(candidate?.dev_host).toBeUndefined();
        expect(candidate?.oauth).toBeUndefined();
        expect(candidate?.routes).toEqual({
          origin: `https://${selected.devHost}`,
          http,
        });
      } else {
        // The settings keep their own keys; routes carry only the services.
        expect(candidate?.dev_host).toBe(selected.devHost);
        expect(candidate?.oauth).toEqual(selected.oauth);
        expect(candidate?.routes).toEqual({ http });
      }
      const result = await resolveNativeConfig({
        input: new TextEncoder().encode(JSON.stringify(candidate)),
        binary: COMPILER,
        requireRoutingPlanning: true,
      });
      const resolution = result.ok ? result.routing_resolution : undefined;
      if (!(resolution && intent)) {
        throw new Error("expected a routing resolution and intent");
      }
      // Each literal Caddy site the legacy project answered, plus its dev
      // host and OAuth alias, is served; nothing extra is.
      const legacyUrls = [
        ...new Set([
          `https://${selected.devHost}`,
          ...(selected.aliasHost ? [`https://${selected.aliasHost}`] : []),
          ...intent.routes.flatMap((route) => route.origins),
        ]),
      ].sort();
      expect([...new Set(served(resolution))].sort()).toEqual(legacyUrls);
      expect(resolution.open_origin).toBe(intent.openOrigin);
      expect(
        legacyComposeRoutingResolutionMatches({
          routing: intent,
          resolution,
        })
      ).toBe(true);
    },
    COMPILER_TIMEOUT_MS
  );
}

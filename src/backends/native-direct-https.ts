import { lstat } from "node:fs/promises";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { ClosedCliError } from "../lib/cli-result.ts";
import { isRecord } from "../lib/guards.ts";
import {
  extractComposeServiceRouteUpstreams,
  resolveRouteUpstream,
} from "../lib/route-status.ts";
import { requireDirectRun } from "./native-direct-down.ts";
import {
  type DirectPsObservation,
  directReady,
} from "./native-direct-observe.ts";
import {
  type DirectContext,
  type DirectStatus,
  directRefused,
} from "./native-direct-project.ts";
import { acquireNativeHttpsLease } from "./native-https-owner.ts";
import {
  decodeNativeHttpsOwnerFrame,
  isNativeHttpsLeaseIdentity,
  nativeHttpsLeaseIdentity,
  sameNativeHttpsLease,
} from "./native-https-owner-protocol.ts";
import { verifyNativeHttpsLeaseGraph } from "./native-https-owner-server.ts";
import {
  nativeHttpsExecutableSha256,
  nativeHttpsOwnerRoot,
  nativeHttpsPrivateDirectory,
  nativeHttpsReadFile,
  nativeHttpsReadRelease,
  readNativeHttpsOwnerRecord,
} from "./native-https-owner-storage.ts";
import {
  activeNativeHttpsFrontend,
  inspectActiveNativeHttpsOwner,
} from "./native-project-https.ts";
import type { NativeProjectRun } from "./native-project-run.ts";
import type { NativeHttpsSelection } from "./native-project-start.ts";
import { invokeNativeRuntime } from "./native-runtime-client.ts";

interface DirectHttps {
  readonly ctx: DirectContext;
  readonly selection: NativeHttpsSelection;
  readonly run: NativeProjectRun;
}

function request(run: NativeProjectRun) {
  return {
    run: run.run,
    namespace: run.namespace,
    attempt: run.owner,
    planId: run.planId,
  };
}

/** Share one Caddy and CA across direct VMs. The group is bound to the
 * native home's directory identity and the host boot. Each lease is checked
 * against one project run and the exact guest's live forward sockets. */
export async function acquireDirectHttps(
  opts: DirectHttps & { readonly view: DirectStatus }
) {
  const { ctx, run, view } = opts;
  if (
    !(view.ready && view.boot) ||
    run.direct?.boot !== view.boot ||
    !view.routes.length
  ) {
    throw directRefused();
  }
  const group = await (ctx.invoke ?? invokeNativeRuntime)({
    runtime: ctx.runtime,
    cwd: ctx.scope.projectRoot,
    args: ["direct-vmm", "https", "binding", "--json"],
    signal: ctx.signal,
    timeoutMs: 5000,
  });
  if (
    !(
      isRecord(group) &&
      typeof group.owner === "string" &&
      typeof group.bootId === "string"
    )
  ) {
    throw directRefused();
  }
  return await acquireNativeHttpsLease({
    runtime: ctx.runtime,
    ...opts.selection,
    pool: { kind: "direct", owner: group.owner, bootId: group.bootId },
    lease: request(run),
  });
}

function unverified() {
  return new ClosedCliError(
    "Hack could not verify the running Direct VM's HTTPS routes. Check the original native home, HTTPS port and Caddy settings before retrying."
  );
}

/** A service name can survive a restart. An address belongs to one ready boot. */
export function directRouteView({ run, view }: DirectPsObservation) {
  if (
    view?.running &&
    directReady(view) &&
    run.direct?.phase === "running" &&
    run.direct.boot === view.boot &&
    view.routes.length
  ) {
    return view;
  }
  return undefined;
}

/** Labels and local settings can change while a boot is running. Only show
 * addresses on its own live listener, with its exact service and upstream.
 * Status remains read-only and can still show the VM's published TCP ports
 * when the HTTPS owner cannot be confirmed. */
export async function observedDirectAddresses(opts: {
  readonly direct: DirectPsObservation;
  readonly selection?: NativeHttpsSelection;
  readonly addresses: ReadonlyMap<string, readonly string[]>;
  readonly composeYaml: string;
}): Promise<ReadonlyMap<string, readonly string[]>> {
  const { ctx, run } = opts.direct;
  const { selection } = opts;
  ctx.signal?.throwIfAborted();
  const addresses = new Map<string, string[]>();
  const view = directRouteView(opts.direct);
  if (!(selection && opts.addresses.size && view)) {
    return addresses;
  }
  const upstreams = extractComposeServiceRouteUpstreams(opts.composeYaml);
  for (const [service, urls] of opts.addresses) {
    const matched = urls.filter((url) => {
      const parsed = URL.parse(url);
      if (
        parsed?.protocol !== "https:" ||
        Number(parsed.port || 443) !== selection.httpsPort
      ) {
        return false;
      }
      const upstream = resolveRouteUpstream({ upstreams, service, url });
      if (upstream?.protocol !== "http") {
        return false;
      }
      return view.routes.some(
        (route) =>
          route.service === service &&
          route.hostname === parsed.hostname &&
          route.target === upstream.port
      );
    });
    if (matched.length) {
      addresses.set(service, matched);
    }
  }
  if (addresses.size) {
    try {
      await borrowDirectHttps({ ctx, run, selection });
      await requireDirectRun(ctx, run);
    } catch {
      addresses.clear();
    }
    ctx.signal?.throwIfAborted();
  }
  return addresses;
}

/** Match the reported services, names and guest ports to the active review.
 * A missing or extra row must never skip a TLS probe or advertise a new URL. */
export function directHttpsRoutes(plan: unknown) {
  if (!(isRecord(plan) && isRecord(plan.services))) {
    throw unverified();
  }
  const targets = new Map<string, { service: string; port: number }>();
  for (const [service, spec] of Object.entries(plan.services)) {
    if (!isRecord(spec)) {
      throw unverified();
    }
    const route = spec.routing;
    if (spec.active !== true || route === undefined || route === null) {
      continue;
    }
    if (
      !isRecord(route) ||
      typeof route.port !== "number" ||
      !Array.isArray(route.hostnames) ||
      !route.hostnames.length
    ) {
      throw unverified();
    }
    for (const name of route.hostnames) {
      if (typeof name !== "string" || targets.has(name)) {
        throw unverified();
      }
      targets.set(name, { service, port: route.port });
    }
  }
  return {
    routed: targets.size > 0,
    match(view: Pick<DirectStatus, "routes">) {
      const remaining = new Map(targets);
      for (const route of view.routes) {
        const expected = remaining.get(route.hostname);
        if (
          expected?.service !== route.service ||
          expected.port !== route.target
        ) {
          throw unverified();
        }
        remaining.delete(route.hostname);
      }
      if (remaining.size > 0) {
        throw unverified();
      }
      return new Set(view.routes.map((route) => route.service));
    },
  };
}

async function binaryIdentity(path: string, digest: string) {
  const file = await lstat(path, { bigint: true });
  if (!file.isFile() || (await nativeHttpsExecutableSha256(path)) !== digest) {
    throw unverified();
  }
  return [file.dev, file.ino, file.ctimeNs, file.mtimeNs, file.size];
}

/** The original frontend may be a different CLI. Pin its executable without
 * invoking it. Only the selected runtime can be used for live observations. */
async function receipt({ ctx, selection, run }: DirectHttps) {
  const { home, binary } = ctx.runtime;
  const { configuration, identity } = await readNativeHttpsOwnerRecord(home);
  const { binding } = configuration;
  if (
    binding.pool.kind !== "direct" ||
    binding.runtime.binary !== binary ||
    binding.caddyBinary !== selection.caddyBinary ||
    binding.caddySha256 !== selection.caddySha256 ||
    binding.httpsPort !== selection.httpsPort ||
    binding.certificateNameLimit !== 256
  ) {
    throw unverified();
  }
  const expected = nativeHttpsLeaseIdentity(configuration, request(run));
  const root = join(nativeHttpsOwnerRoot(home), "leases");
  await nativeHttpsPrivateDirectory(root);
  const lease = await nativeHttpsReadFile(
    join(root, `${expected.leaseId}.json`),
    8192
  );
  const value = decodeNativeHttpsOwnerFrame(lease.bytes);
  if (
    !(
      isNativeHttpsLeaseIdentity(value) && sameNativeHttpsLease(value, expected)
    )
  ) {
    throw unverified();
  }
  try {
    await nativeHttpsReadRelease(home, expected);
    throw unverified();
  } catch (error) {
    if (!isRecord(error) || error.code !== "ENOENT") {
      throw unverified();
    }
  }
  const binaries = await Promise.all([
    binaryIdentity(binary, binding.runtimeSha256),
    binaryIdentity(selection.caddyBinary, selection.caddySha256),
    binaryIdentity(binding.frontend.binary, binding.frontend.sha256),
  ]);
  return { binding, identity, lease: lease.identity, binaries };
}

/** Borrow the live lease for one operation. No acquisition, release or replay.
 * The acquire-phase graph check only reads Direct route and socket claims. */
export async function borrowDirectHttps(opts: DirectHttps) {
  const { ctx, run, selection } = opts;
  const { runtime, invoke, signal } = ctx;
  try {
    const selected = await receipt(opts);
    const current = async () => {
      try {
        await verifyNativeHttpsLeaseGraph(
          selected.binding,
          request(run),
          "acquire",
          invoke,
          { signal }
        );
        if (!isDeepStrictEqual(selected, await receipt(opts))) {
          throw unverified();
        }
      } catch {
        signal?.throwIfAborted();
        throw unverified();
      }
    };
    const owner = await inspectActiveNativeHttpsOwner({
      runtime,
      invoke,
      direct: true,
    });
    if (
      owner.httpsPort !== selection.httpsPort ||
      owner.caddyBinary !== selection.caddyBinary
    ) {
      throw unverified();
    }
    await current();
    return {
      ...activeNativeHttpsFrontend({ runtime, invoke, owner }),
      current,
    };
  } catch {
    signal?.throwIfAborted();
    throw unverified();
  }
}

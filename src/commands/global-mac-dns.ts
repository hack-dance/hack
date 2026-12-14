/**
 * macOS host DNS checks for Hack's routed suffixes (read-only): the
 * `/etc/resolver/<tld>` files, the dnsmasq address lines, and a DNS answer
 * from 127.0.0.1:53. Shared by `hack doctor` and `hack global status
 * --observe`. They read files, run `brew --prefix` and send one DNS
 * query; nothing is started or changed.
 */
import { lstat, readdir, readFile } from "node:fs/promises";
import { resolve } from "node:path";
import { DEFAULT_CADDY_IP, LEGACY_GRAFANA_HOST } from "../constants.ts";
import { resolveGlobalCaddyIp } from "../lib/caddy-hosts.ts";
import { queryDnsARecord } from "../lib/dns-query.ts";
import { pathExists, readTextFile } from "../lib/fs.ts";
import { exec, findExecutableInPath } from "../lib/shell.ts";
import {
  dnsmasqConfigHasDomain,
  resolverHasNameserver,
} from "./doctor-utils.ts";

export const DNSMASQ_BREW_OWNERSHIP_CHECK = "dnsmasq:brew-ownership" as const;

/** One check's outcome, in `hack doctor`'s shape. */
export type CheckResult = {
  readonly name:
    | `resolver:${string}`
    | `dnsmasq.conf:${string}`
    | "dnsmasq:53"
    | typeof DNSMASQ_BREW_OWNERSHIP_CHECK;
  readonly status: "ok" | "warn" | "error";
  readonly message: string;
};

export async function checkMacResolverForDomain(
  domain: string
): Promise<CheckResult> {
  const resolverPath = `/etc/resolver/${domain}`;
  const exists = await pathExists(resolverPath);
  if (!exists) {
    return {
      name: `resolver:${domain}`,
      status: "warn",
      message: `Missing ${resolverPath} (run: hack global install)`,
    };
  }

  const text = (await readTextFile(resolverPath)) ?? "";
  const hasNameserver = resolverHasNameserver({
    text,
    nameserver: "127.0.0.1",
  });

  return {
    name: `resolver:${domain}`,
    status: hasNameserver ? "ok" : "warn",
    message: hasNameserver
      ? resolverPath
      : `Unexpected contents in ${resolverPath} (expected "nameserver 127.0.0.1")`,
  };
}

export async function checkMacDnsmasqConfigForDomain(
  domain: string,
  opts?: {
    /**
     * How to find Caddy's current address for a dynamic dnsmasq line;
     * `hack global status --observe` passes one that never asks Docker when
     * Docker was not found running. Default: ask Docker.
     */
    readonly caddyIp?: () => Promise<string | null>;
  }
): Promise<CheckResult> {
  const brew = await findExecutableInPath("brew");
  if (!brew) {
    return {
      name: `dnsmasq.conf:${domain}`,
      status: "warn",
      message: "Homebrew not found; cannot locate dnsmasq.conf",
    };
  }

  const prefixRes = await exec(["brew", "--prefix"], { stdin: "ignore" });
  const brewPrefix =
    prefixRes.exitCode === 0 ? prefixRes.stdout.trim() : "/opt/homebrew";
  const dnsmasqConf = resolve(brewPrefix, "etc", "dnsmasq.conf");
  const text = await readTextFile(dnsmasqConf);

  if (text === null) {
    return {
      name: `dnsmasq.conf:${domain}`,
      status: "warn",
      message: `Unable to read ${dnsmasqConf} (run: hack global install)`,
    };
  }

  let ok = dnsmasqConfigHasDomain({ text, domain });
  if (!ok) {
    const dynamicIp = await (opts?.caddyIp ?? resolveGlobalCaddyIp)();
    ok =
      dynamicIp !== null &&
      text
        .split("\n")
        .some((line) => line.trim() === `address=/.${domain}/${dynamicIp}`);
  }
  return {
    name: `dnsmasq.conf:${domain}`,
    status: ok ? "ok" : "warn",
    message: ok
      ? dnsmasqConf
      : `Missing .${domain} dnsmasq address line in ${dnsmasqConf} (run: hack global install)`,
  };
}

export async function checkMacDnsmasqPort53(): Promise<CheckResult> {
  const ip = await queryDnsARecord({
    hostname: LEGACY_GRAFANA_HOST,
    server: "127.0.0.1",
    port: 53,
    timeoutMs: 900,
  });

  if (!ip) {
    return {
      name: "dnsmasq:53",
      status: "warn",
      message:
        "No DNS response from 127.0.0.1:53 (run: sudo brew services restart dnsmasq)",
    };
  }

  const ok = ip === DEFAULT_CADDY_IP || ip === "::1" || ip === "127.0.0.1";
  return {
    name: "dnsmasq:53",
    status: ok ? "ok" : "warn",
    message: `${LEGACY_GRAFANA_HOST} → ${ip} (from 127.0.0.1:53)`,
  };
}

type OwnershipStat = {
  readonly uid: number;
  readonly isDirectory: () => boolean;
};

const SHELL_SAFE_PATH_PATTERN = /^[a-zA-Z0-9_./-]+$/;

function quoteShellPath(path: string): string {
  return SHELL_SAFE_PATH_PATTERN.test(path)
    ? path
    : `'${path.replaceAll("'", "'\\''")}'`;
}

async function safeLstat(
  lstatFn: (path: string) => Promise<OwnershipStat>,
  path: string
): Promise<OwnershipStat | null> {
  try {
    return await lstatFn(path);
  } catch {
    return null;
  }
}

async function collectCellarDnsmasqRootPaths(opts: {
  readonly cellarDir: string;
  readonly lstatFn: (path: string) => Promise<OwnershipStat>;
  readonly readdirFn: (path: string) => Promise<readonly string[]>;
}): Promise<string[]> {
  const found: string[] = [];
  const cellarStat = await safeLstat(opts.lstatFn, opts.cellarDir);
  if (!cellarStat) {
    return found;
  }
  if (cellarStat.uid === 0) {
    found.push(opts.cellarDir);
  }
  if (!cellarStat.isDirectory()) {
    return found;
  }
  const versions = await opts.readdirFn(opts.cellarDir).catch(() => []);
  for (const version of versions) {
    const versionDir = resolve(opts.cellarDir, version);
    const candidates = [
      versionDir,
      resolve(versionDir, "sbin"),
      resolve(versionDir, "sbin", "dnsmasq"),
      resolve(versionDir, "homebrew.mxcl.dnsmasq.plist"),
      resolve(versionDir, "homebrew.dnsmasq.service"),
    ];
    for (const candidate of candidates) {
      const stat = await safeLstat(opts.lstatFn, candidate);
      if (stat && stat.uid === 0) {
        found.push(candidate);
      }
    }
  }
  return found;
}

async function isSharedRootOwnedHomebrewInstall(opts: {
  readonly brewPrefix: string;
  readonly lstatFn: (path: string) => Promise<OwnershipStat>;
}): Promise<boolean> {
  // On Intel Macs `/usr/local` is `root:wheel` by design while Homebrew's own
  // directories (`Cellar`, `var/homebrew`) are user-owned. Inspect those
  // Homebrew-owned directories rather than the prefix root itself.
  const cellarRootStat = await safeLstat(
    opts.lstatFn,
    resolve(opts.brewPrefix, "Cellar")
  );
  if (cellarRootStat) {
    return cellarRootStat.uid === 0;
  }
  const varHomebrewStat = await safeLstat(
    opts.lstatFn,
    resolve(opts.brewPrefix, "var", "homebrew")
  );
  if (varHomebrewStat) {
    return varHomebrewStat.uid === 0;
  }
  const prefixStat = await safeLstat(opts.lstatFn, opts.brewPrefix);
  return prefixStat !== null && prefixStat.uid === 0;
}

/**
 * Checks whether `sudo brew services restart dnsmasq` left Homebrew's
 * dnsmasq symlinks or Cellar files owned by root, which breaks later
 * `brew upgrade` / `brew reinstall` / `brew uninstall` runs.
 */
export async function checkMacDnsmasqBrewOwnership(opts?: {
  readonly brewPrefix?: () => Promise<string | null>;
  readonly lstat?: (path: string) => Promise<OwnershipStat>;
  readonly readdir?: (path: string) => Promise<readonly string[]>;
}): Promise<CheckResult> {
  const brewPrefix = await (opts?.brewPrefix ?? observeBrewPrefix)();
  if (!brewPrefix) {
    return {
      name: DNSMASQ_BREW_OWNERSHIP_CHECK,
      status: "ok",
      message: "Homebrew not found; skipped",
    };
  }

  const lstatFn = opts?.lstat ?? lstat;
  const readdirFn = opts?.readdir ?? readdir;

  if (
    await isSharedRootOwnedHomebrewInstall({
      brewPrefix,
      lstatFn,
    })
  ) {
    return {
      name: DNSMASQ_BREW_OWNERSHIP_CHECK,
      status: "ok",
      message: `Homebrew installation under ${brewPrefix} is root-owned; skipped`,
    };
  }

  const optPath = resolve(brewPrefix, "opt", "dnsmasq");
  const linkedPath = resolve(
    brewPrefix,
    "var",
    "homebrew",
    "linked",
    "dnsmasq"
  );
  const cellarDir = resolve(brewPrefix, "Cellar", "dnsmasq");

  const [optStat, linkedStat, cellarStat] = await Promise.all([
    safeLstat(lstatFn, optPath),
    safeLstat(lstatFn, linkedPath),
    safeLstat(lstatFn, cellarDir),
  ]);

  if (!(optStat || linkedStat || cellarStat)) {
    return {
      name: DNSMASQ_BREW_OWNERSHIP_CHECK,
      status: "ok",
      message: "dnsmasq not installed via Homebrew",
    };
  }

  const rootOwned: string[] = [];
  const chownTargets: string[] = [];

  if (optStat && optStat.uid === 0) {
    rootOwned.push(optPath);
    chownTargets.push(optPath);
  }
  if (linkedStat && linkedStat.uid === 0) {
    rootOwned.push(linkedPath);
    chownTargets.push(linkedPath);
  }
  const cellarRootOwned = await collectCellarDnsmasqRootPaths({
    cellarDir,
    lstatFn,
    readdirFn,
  });
  if (cellarRootOwned.length > 0) {
    rootOwned.push(...cellarRootOwned);
    chownTargets.push(cellarDir);
  }

  if (rootOwned.length === 0) {
    return {
      name: DNSMASQ_BREW_OWNERSHIP_CHECK,
      status: "ok",
      message: `dnsmasq Homebrew paths under ${brewPrefix} are user-owned`,
    };
  }

  const quotedTargets = chownTargets.map(quoteShellPath).join(" ");
  return {
    name: DNSMASQ_BREW_OWNERSHIP_CHECK,
    status: "warn",
    message: `Root-owned Homebrew dnsmasq paths (${rootOwned.join(", ")}) from \`sudo brew services\` (expected after a Hack-managed Homebrew restart) can block \`brew upgrade\`/\`reinstall\`/\`uninstall\`. Before upgrading dnsmasq, recover: sudo brew services stop dnsmasq && sudo chown -hR "$(id -un):admin" ${quotedTargets} && (brew upgrade dnsmasq; sudo brew services start dnsmasq)`,
  };
}

/** An observe-only check: ok, confirmed missing or different, or could not look. */
export type ObservedCheck = {
  readonly name: string;
  readonly outcome: "ok" | "missing" | "unknown";
  readonly message: string;
};

/** Bound for `brew --prefix` in an observe-only read. */
export const BREW_PREFIX_TIMEOUT_MS = 3000;

/**
 * The same checks as `hack doctor` for `hack global status --observe`, but
 * keeping "could not look" apart from "not set up": only a missing file is
 * missing; a file that cannot be read, a Homebrew prefix that cannot be
 * found, or a Caddy address Docker could not give is unknown. Reads files,
 * runs `brew --prefix` (bounded) and sends one DNS question (AAAA, then A).
 */
export async function observeMacHostDns(opts: {
  readonly domains: readonly string[];
  /** Caddy's address, null when Docker confirms none, "unknown" otherwise. */
  readonly caddyIp: () => Promise<string | null | "unknown">;
}): Promise<readonly ObservedCheck[]> {
  const prefix = await observeBrewPrefix();
  const checks: ObservedCheck[] = [];
  for (const domain of opts.domains) {
    checks.push(await observeResolver(domain));
  }
  for (const domain of opts.domains) {
    checks.push(
      await observeDnsmasqLine({ domain, prefix, caddyIp: opts.caddyIp })
    );
  }
  const port53 = await checkMacDnsmasqPort53();
  checks.push({
    name: port53.name,
    // No answer from 127.0.0.1:53 is what a stopped dnsmasq looks like.
    outcome: port53.status === "ok" ? "ok" : "missing",
    message: port53.message,
  });
  return checks;
}

async function readOutcome(
  path: string
): Promise<{ readonly text: string } | "missing" | "unknown"> {
  try {
    return { text: await readFile(path, "utf8") };
  } catch (error: unknown) {
    const code =
      typeof error === "object" && error !== null && "code" in error
        ? (error as { readonly code?: unknown }).code
        : undefined;
    return code === "ENOENT" || code === "ENOTDIR" ? "missing" : "unknown";
  }
}

async function observeResolver(domain: string): Promise<ObservedCheck> {
  const name = `resolver:${domain}`;
  const path = `/etc/resolver/${domain}`;
  const read = await readOutcome(path);
  if (read === "missing") {
    return { name, outcome: "missing", message: `Missing ${path}` };
  }
  if (read === "unknown") {
    return { name, outcome: "unknown", message: `Could not read ${path}` };
  }
  return resolverHasNameserver({ text: read.text, nameserver: "127.0.0.1" })
    ? { name, outcome: "ok", message: path }
    : {
        name,
        outcome: "missing",
        message: `Unexpected contents in ${path} (expected "nameserver 127.0.0.1")`,
      };
}

async function observeBrewPrefix(): Promise<string | null> {
  if (!findExecutableInPath("brew")) {
    return null;
  }
  const res = await exec(["brew", "--prefix"], {
    stdin: "ignore",
    timeoutMs: BREW_PREFIX_TIMEOUT_MS,
  }).catch(() => null);
  const prefix = res?.exitCode === 0 ? res.stdout.trim() : "";
  return prefix.length > 0 ? prefix : null;
}

async function observeDnsmasqLine(opts: {
  readonly domain: string;
  readonly prefix: string | null;
  readonly caddyIp: () => Promise<string | null | "unknown">;
}): Promise<ObservedCheck> {
  const name = `dnsmasq.conf:${opts.domain}`;
  if (opts.prefix === null) {
    return {
      name,
      outcome: "unknown",
      message:
        "Homebrew's prefix could not be found, so dnsmasq.conf cannot be located",
    };
  }
  const path = resolve(opts.prefix, "etc", "dnsmasq.conf");
  const read = await readOutcome(path);
  if (read === "missing") {
    return { name, outcome: "missing", message: `Missing ${path}` };
  }
  if (read === "unknown") {
    return { name, outcome: "unknown", message: `Could not read ${path}` };
  }
  if (dnsmasqConfigHasDomain({ text: read.text, domain: opts.domain })) {
    return { name, outcome: "ok", message: path };
  }
  const prefixLine = `address=/.${opts.domain}/`;
  const lines = read.text.split("\n").map((line) => line.trim());
  if (!lines.some((line) => line.startsWith(prefixLine))) {
    return {
      name,
      outcome: "missing",
      message: `Missing .${opts.domain} dnsmasq address line in ${path}`,
    };
  }
  // A line exists for another address: only Caddy's current one can tell.
  const ip = await opts.caddyIp();
  if (ip === "unknown") {
    return {
      name,
      outcome: "unknown",
      message: `${path} routes .${opts.domain} to an address only Docker could confirm`,
    };
  }
  return ip !== null && lines.includes(`${prefixLine}${ip}`)
    ? { name, outcome: "ok", message: path }
    : {
        name,
        outcome: "missing",
        message: `The .${opts.domain} line in ${path} does not point at Caddy`,
      };
}

import { constants, type Stats } from "node:fs";
import { lstat, open, realpath } from "node:fs/promises";
import { basename, dirname, join, resolve } from "node:path";
import { resolveGlobalConfigPath } from "./config-paths.ts";
import { isRecord } from "./guards.ts";
import {
  NATIVE_CONFIG_INPUT_LIMIT,
  NativeConfigCompilerError,
} from "./native-config-compiler.ts";

/**
 * Why the global policy read refused. Each has its own sentence (HACK-2932):
 * `changed` a directory on the path, or the file, changed during the read;
 * `file` the path is not a bounded regular readable file; `content` it is not
 * a JSON object with a string `default_domain`; `inspect` it could not be
 * inspected at all.
 */
type PolicyRefusal = "changed" | "file" | "content" | "inspect";

const POLICY_REFUSALS: Readonly<Record<PolicyRefusal, string>> = {
  changed:
    "the file or a directory on its path changed while it was read. Run the command again.",
  file: `it must be a regular readable file of at most ${NATIVE_CONFIG_INPUT_LIMIT} bytes, in a directory, and not itself a symbolic link.`,
  content:
    "it must be a JSON object, and default_domain must be a string when set; values omitted.",
  inspect:
    "the file or a directory on its path could not be inspected; check their permissions.",
};

/**
 * A refusal names its cause and the configured path, never file contents or
 * the underlying system error.
 */
function invalidPolicy(
  configured: string,
  reason: PolicyRefusal
): NativeConfigCompilerError {
  return new NativeConfigCompilerError(
    "E_CONFIG_INPUT",
    `Cannot read the global Hack configuration at ${configured} for native routing: ${POLICY_REFUSALS[reason]}`
  );
}
function cancelled(signal?: AbortSignal): void {
  if (signal?.aborted) {
    throw new NativeConfigCompilerError(
      "E_COMPILER_CANCELLED",
      "Native routing policy acquisition was cancelled."
    );
  }
}
function same(before: Stats, after: Stats): boolean {
  return (
    before.dev === after.dev &&
    before.ino === after.ino &&
    before.size === after.size &&
    before.mtimeMs === after.mtimeMs &&
    before.ctimeMs === after.ctimeMs
  );
}
async function optionalStat(path: string): Promise<Stats | null> {
  return await lstat(path).catch((error: unknown) => {
    if (isRecord(error) && error.code === "ENOENT") {
      return null;
    }
    throw error;
  });
}

/**
 * Resolve the directory part of the configured path once, so a home or Hack
 * directory reached through a symbolic link works (HACK-2932). Directories
 * that do not exist yet are kept as written under the deepest existing
 * ancestor. The file name itself is never resolved: a symbolic link in its
 * place is still refused by the read.
 */
async function resolvedPolicyPath(configured: string): Promise<string> {
  const missing = [basename(configured)];
  let current = dirname(configured);
  while (true) {
    try {
      return join(await realpath(current), ...missing);
    } catch (error: unknown) {
      const parent = dirname(current);
      if (!(isRecord(error) && error.code === "ENOENT") || parent === current) {
        throw error;
      }
      missing.unshift(basename(current));
      current = parent;
    }
  }
}

/**
 * The swap guard. After the one resolution above, every directory from the
 * file up to the root must be a real directory at its own canonical path, and
 * {@link recheckDirectories} requires the same directories (device and inode),
 * still canonical, once the read is done. So the bytes returned came from the
 * path that was resolved: replacing a directory with another one or with a
 * symbolic link between the two checks is refused instead of followed.
 */
async function directories(
  path: string,
  configured: string
): Promise<readonly { path: string; info: Stats | null }[]> {
  const result: { path: string; info: Stats | null }[] = [];
  let current = dirname(path);
  while (true) {
    const info = await optionalStat(current);
    if (info && !info.isDirectory()) {
      throw invalidPolicy(configured, "file");
    }
    if (info && (await realpath(current)) !== current) {
      throw invalidPolicy(configured, "changed");
    }
    result.push({ path: current, info });
    const parent = dirname(current);
    if (parent === current) {
      return result;
    }
    current = parent;
  }
}
async function recheckDirectories(
  entries: Awaited<ReturnType<typeof directories>>,
  configured: string
): Promise<void> {
  for (const entry of entries) {
    const now = await optionalStat(entry.path);
    if (
      entry.info === null
        ? now !== null
        : !now?.isDirectory() ||
          now.dev !== entry.info.dev ||
          now.ino !== entry.info.ino ||
          (await realpath(entry.path)) !== entry.path
    ) {
      throw invalidPolicy(configured, "changed");
    }
  }
}

/** Read only the routing scalar from global policy; no defaulting, domain validation, keys or writes. */
export async function acquireNativeGlobalDomain(
  opts: { readonly signal?: AbortSignal } = {}
): Promise<string | undefined> {
  const configured = resolve(resolveGlobalConfigPath());
  try {
    cancelled(opts.signal);
    const path = await resolvedPolicyPath(configured);
    const parents = await directories(path, configured);
    const observed = await optionalStat(path);
    if (!observed) {
      await recheckDirectories(parents, configured);
      cancelled(opts.signal);
      return undefined;
    }
    if (
      !observed.isFile() ||
      observed.size > NATIVE_CONFIG_INPUT_LIMIT ||
      (observed.mode & 0o444) === 0
    ) {
      throw invalidPolicy(configured, "file");
    }
    if ((await realpath(path)) !== path) {
      throw invalidPolicy(configured, "changed");
    }
    const file = await open(
      path,
      constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK
    );
    try {
      const before = await file.stat();
      if (!(before.isFile() && same(observed, before))) {
        throw invalidPolicy(configured, "changed");
      }
      const buffer = Buffer.alloc(before.size + 1);
      let size = 0;
      while (size < buffer.length) {
        cancelled(opts.signal);
        const read = await file.read(buffer, size, buffer.length - size, size);
        if (read.bytesRead === 0) {
          break;
        }
        size += read.bytesRead;
      }
      const after = await file.stat();
      const current = await optionalStat(path);
      if (
        size !== before.size ||
        !current?.isFile() ||
        !same(before, after) ||
        !same(before, current) ||
        (await realpath(path)) !== path
      ) {
        throw invalidPolicy(configured, "changed");
      }
      await recheckDirectories(parents, configured);
      cancelled(opts.signal);
      return policyDomain(buffer.subarray(0, size), configured);
    } finally {
      await file.close();
    }
  } catch (error: unknown) {
    if (error instanceof NativeConfigCompilerError) {
      throw error;
    }
    // A system error's own text and path never leave this adapter.
    throw invalidPolicy(configured, "inspect");
  }
}

/** The optional `default_domain` scalar of a policy document; nothing else is kept. */
function policyDomain(
  bytes: Uint8Array,
  configured: string
): string | undefined {
  let parsed: unknown;
  try {
    parsed = JSON.parse(
      new TextDecoder("utf-8", { fatal: true }).decode(bytes)
    );
  } catch {
    throw invalidPolicy(configured, "content");
  }
  if (
    !isRecord(parsed) ||
    (Object.hasOwn(parsed, "default_domain") &&
      typeof parsed.default_domain !== "string")
  ) {
    throw invalidPolicy(configured, "content");
  }
  const domain = parsed.default_domain;
  return typeof domain === "string" ? domain : undefined;
}

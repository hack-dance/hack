/** Read the Rust CLI's authored Direct mapping without acquiring any right
 * to update it. The classic pool envelope is a different protocol. */
import { lstat } from "node:fs/promises";
import { isRecord } from "../lib/guards.ts";
import {
  type HeldDirectory,
  keys,
  readPrivate,
} from "../lib/native-compose-private-state.ts";
import type { NativeAuthoredProjectRunScope } from "./native-authored-project-run.ts";
import {
  type NativeProjectRun,
  validNativeProjectRun,
} from "./native-project-run.ts";

function refused(): never {
  throw new Error("The authored Direct VM record changed or is unconfirmed.");
}

const BRANCH = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
const DIGEST = /^[0-9a-f]{64}$/;
const CONTROL = /\p{Cc}/u;

function parseRun(value: unknown, namespace: string): NativeProjectRun {
  if (!isRecord(value)) {
    return refused();
  }
  const { hostProcesses, ...run } = value;
  if (
    !(validNativeProjectRun(run) && run.direct) ||
    run.namespace !== namespace ||
    run.profiles?.some(
      (profile) => CONTROL.test(profile) || !profile.isWellFormed()
    )
  ) {
    return refused();
  }
  if (hostProcesses !== undefined) {
    if (!isRecord(hostProcesses)) {
      return refused();
    }
    const pending =
      keys(hostProcesses, "state") &&
      hostProcesses.state === "pending" &&
      run.direct.phase !== "running";
    const ready =
      keys(hostProcesses, "receipt,state") &&
      hostProcesses.state === "ready" &&
      run.direct.phase !== "reserving" &&
      typeof hostProcesses.receipt === "string" &&
      DIGEST.test(hostProcesses.receipt);
    if (!(pending || ready)) {
      return refused();
    }
  }
  // Host-process receipts never grant the observer cleanup or launch authority.
  return run;
}

// Rust writes u64 device and inode numbers. Compare their decimal spellings
// against the pinned descriptors, never against a rounded JavaScript number.
async function identity(
  directory: HeldDirectory | undefined,
  privateHome = false
) {
  if (!directory) {
    return refused();
  }
  const held = await directory.file.stat({ bigint: true });
  const named = await lstat(directory.path, { bigint: true });
  if (
    held.dev !== named.dev ||
    held.ino !== named.ino ||
    (privateHome &&
      ((held.mode & 0o777n) !== 0o700n || (named.mode & 0o777n) !== 0o700n)) ||
    !named.isDirectory()
  ) {
    return refused();
  }
  return `{"dev":${held.dev},"ino":${held.ino}}`;
}

export function readAuthoredDirect(opts: {
  readonly scope: NativeAuthoredProjectRunScope;
  readonly namespace: string;
  readonly file: string;
  readonly held: readonly HeldDirectory[];
  readonly record: Awaited<ReturnType<typeof readPrivate>>;
}) {
  const { scope, file, held, record } = opts;
  const value: unknown = JSON.parse(record.text);
  if (isRecord(value) && keys(value, "record,scope")) {
    return undefined;
  }
  if (
    !(isRecord(value) && keys(value, "run,scope,version")) ||
    value.version !== 1 ||
    (scope.branch !== null && !BRANCH.test(scope.branch)) ||
    Buffer.byteLength(record.text) > 8192 ||
    ((held[2]?.info.mode ?? 0) & 0o777) !== 0o700
  ) {
    return refused();
  }
  const run = parseRun(value.run, opts.namespace);
  const prefix = JSON.stringify({
    projectRoot: scope.projectRoot,
    projectDir: scope.projectDir,
    nativeHome: scope.nativeHome,
    branch: scope.branch,
  }).slice(0, -1);
  const assertFresh = async () => {
    const [root, dir, home] = await Promise.all([
      identity(held[0]),
      identity(held[1]),
      identity(held[2], true),
    ]);
    const expected = `${prefix},"rootIdentity":${root},"dirIdentity":${dir},"homeIdentity":${home},"authored":true}`;
    if (
      record.text !==
      `{"version":1,"scope":${expected},"run":${JSON.stringify(value.run)}}\n`
    ) {
      return refused();
    }
    const current = await readPrivate(file, 8192);
    if (
      current.info.dev !== record.info.dev ||
      current.info.ino !== record.info.ino ||
      current.info.ctimeMs !== record.info.ctimeMs ||
      current.text !== record.text
    ) {
      return refused();
    }
  };
  return { run, assertFresh };
}

/**
 * External secret source providers and the resolution session (HACK-2882).
 *
 * Every `op` here is a shell script written by this file. No real 1Password
 * program, account, vault or credential is used, and every value is synthetic.
 */
import { afterEach, beforeEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  createSecretSourceSession,
  decodeSecretSourceOutput,
  findOpProgram,
  onePasswordSecretSource,
  runSecretSourceProgram,
  SECRET_SOURCE_OUTPUT_LIMIT_BYTES,
  type SecretSourceProvider,
  secretSourceProviderFor,
  validateOpReference,
} from "../src/lib/secret-sources.ts";

const REFERENCE = "op://synthetic-vault/synthetic-item/field";
const VALUE = "synthetic-resolved-value-91c2";
const STDERR_SENTINEL = "synthetic-stderr-must-not-appear";

let root: string;
let bin: string;
let project: string;
let calls: string;

beforeEach(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-secret-source-")));
  bin = join(root, "bin");
  project = join(root, "project");
  calls = join(root, "calls.log");
  await mkdir(bin);
  await mkdir(project);
});

afterEach(async () => {
  await rm(root, { recursive: true, force: true });
});

/** Write an executable script; `body` runs after the call is recorded. */
async function script(path: string, body: string): Promise<string> {
  await writeFile(
    path,
    [
      "#!/bin/sh",
      // One line per call: the working directory, then each argument on its own line.
      `{ printf 'cwd=%s\\n' "$PWD"; for a in "$@"; do printf 'arg=%s\\n' "$a"; done; printf 'end\\n'; } >> "${calls}"`,
      body,
      "",
    ].join("\n")
  );
  await chmod(path, 0o755);
  return path;
}

async function fakeOp(body: string): Promise<string> {
  return await script(join(bin, "op"), body);
}

function env(extra: Record<string, string | undefined> = {}) {
  return { PATH: `${bin}:/usr/bin:/bin`, ...extra };
}

function context(extra: Record<string, string | undefined> = {}) {
  return {
    timeoutMs: 5000,
    forbiddenRoots: [project],
    env: env(extra),
  };
}

async function recordedCalls(): Promise<string[][]> {
  const text = await readFile(calls, "utf8").catch(() => "");
  return text
    .split("end\n")
    .filter((block) => block !== "")
    .map((block) => block.trimEnd().split("\n"));
}

test("a 1Password reference is accepted only in its exact form", () => {
  for (const accepted of [
    "op://vault/item/field",
    "op://vault/item/section/field",
    "op://Vault Name/Item Name/field",
    "op://vault/item/field?attribute=otp",
    "op://vault/item/section/field?attribute=value",
    `op://${"v".repeat(255)}/item/field`,
  ]) {
    expect(validateOpReference(accepted)).toBeNull();
  }
  for (const refused of [
    "op:vault/item/field",
    "op://vault/item",
    "op://vault/item/a/b/c",
    "op:///item/field",
    "op://vault//field",
    "op://vault/item/",
    "op://vault/item/field?attribute=password",
    "op://vault/item/field?attribute=otp&x=1",
    "op://vault/item/field?attribute=otp=1",
    "op://vault/item/field?other=otp",
    "op://vault/item/field?",
    "op://vault/item/fie\nld",
    "op://vault/item/fie\u0000ld",
    "op://vault/item/fie\u0085ld",
    `op://${"v".repeat(256)}/item/field`,
    `op://vault/item/${"f".repeat(1024)}`,
    "vault/item/field",
    "",
  ]) {
    const reason = validateOpReference(refused);
    expect(reason).not.toBeNull();
    // The reason is fixed text: it never repeats what was refused.
    if (refused.length > 12) {
      expect(reason).not.toContain(refused);
    }
  }
});

test("the provider for a reference is chosen by the text before the first colon", () => {
  expect(secretSourceProviderFor(REFERENCE)?.id).toBe("op");
  expect(secretSourceProviderFor("vault2:kv/data#token")).toBeNull();
  expect(secretSourceProviderFor("no-provider")).toBeNull();
  expect(secretSourceProviderFor(":x")).toBeNull();
});

test("resolution runs `op read --no-newline -- <reference>` and returns the bytes as they are", async () => {
  await fakeOp(`printf '%s\\n\\n' ' ${VALUE} '; echo ${STDERR_SENTINEL} >&2`);
  const resolved = await onePasswordSecretSource.resolve(REFERENCE, context());
  // Nothing trimmed: leading and trailing spaces and both line feeds are kept.
  expect(resolved).toEqual({ ok: true, value: ` ${VALUE} \n\n` });
  expect(JSON.stringify(resolved)).not.toContain(STDERR_SENTINEL);
  expect(await recordedCalls()).toEqual([
    ["cwd=/", "arg=read", "arg=--no-newline", "arg=--", `arg=${REFERENCE}`],
  ]);
});

test("an empty value is a value", async () => {
  await fakeOp("exit 0");
  expect(await onePasswordSecretSource.resolve(REFERENCE, context())).toEqual({
    ok: true,
    value: "",
  });
});

test("the program gets closed stdin and none of Hack's key material", async () => {
  const seen = join(root, "seen");
  await fakeOp(
    [
      // A program that waits for input would hang; closed stdin ends `cat` at once.
      `cat > "${seen}.stdin"`,
      `printf '%s' "\${HACK_ENV_SECRET_KEY:-unset}" > "${seen}.key"`,
      `printf '%s' "\${CALLER_VARIABLE:-unset}" > "${seen}.caller"`,
      "printf ok",
    ].join("\n")
  );
  const resolved = await onePasswordSecretSource.resolve(
    REFERENCE,
    context({
      HACK_ENV_SECRET_KEY: "synthetic-key-must-not-pass",
      CALLER_VARIABLE: "kept",
    })
  );
  expect(resolved).toEqual({ ok: true, value: "ok" });
  expect(await readFile(`${seen}.stdin`, "utf8")).toBe("");
  expect(await readFile(`${seen}.key`, "utf8")).toBe("unset");
  expect(await readFile(`${seen}.caller`, "utf8")).toBe("kept");
});

test("a reference that is not in the exact form never starts a program", async () => {
  await fakeOp(`printf '%s' '${VALUE}'`);
  for (const reference of [
    "op://vault/item",
    "op://vault/item/field?attribute=password",
    "op://vault/item/--help\n",
  ]) {
    expect(await onePasswordSecretSource.resolve(reference, context())).toEqual(
      { ok: false, code: "failed" }
    );
  }
  expect(await recordedCalls()).toEqual([]);
});

test("a part that looks like an option is passed after `--` as one argument", async () => {
  await fakeOp(`printf '%s' '${VALUE}'`);
  const reference = "op://--vault/--item/--no-newline";
  expect(await onePasswordSecretSource.resolve(reference, context())).toEqual({
    ok: true,
    value: VALUE,
  });
  expect((await recordedCalls())[0]).toEqual([
    "cwd=/",
    "arg=read",
    "arg=--no-newline",
    "arg=--",
    `arg=${reference}`,
  ]);
});

test("a failing program reports one fixed code and none of its output", async () => {
  await fakeOp(
    `printf '%s' 'partial-${VALUE}'; echo ${STDERR_SENTINEL} >&2; exit 3`
  );
  const resolved = await onePasswordSecretSource.resolve(REFERENCE, context());
  expect(resolved).toEqual({ ok: false, code: "failed" });
});

test("output over the bound, invalid UTF-8 and NUL are refused", async () => {
  await fakeOp(
    `head -c ${SECRET_SOURCE_OUTPUT_LIMIT_BYTES + 1} /dev/zero | tr '\\0' 'a'`
  );
  expect(await onePasswordSecretSource.resolve(REFERENCE, context())).toEqual({
    ok: false,
    code: "too_large",
  });

  await fakeOp(
    `head -c ${SECRET_SOURCE_OUTPUT_LIMIT_BYTES} /dev/zero | tr '\\0' 'a'`
  );
  const atLimit = await onePasswordSecretSource.resolve(REFERENCE, context());
  expect(atLimit.ok && atLimit.value.length).toBe(
    SECRET_SOURCE_OUTPUT_LIMIT_BYTES
  );

  await fakeOp("printf '\\377\\376'");
  expect(await onePasswordSecretSource.resolve(REFERENCE, context())).toEqual({
    ok: false,
    code: "malformed_output",
  });

  await fakeOp("printf 'a\\000b'");
  expect(await onePasswordSecretSource.resolve(REFERENCE, context())).toEqual({
    ok: false,
    code: "malformed_output",
  });

  expect(
    decodeSecretSourceOutput(new Uint8Array([0xef, 0xbb, 0xbf, 0x61]))
  ).toEqual({
    ok: true,
    value: "﻿a",
  });
});

test("a timeout ends the whole process group, a grandchild included", async () => {
  const pidFile = join(root, "grandchild.pid");
  // The grandchild ignores the polite signal and would outlive the program.
  await fakeOp(
    [
      `sh -c 'trap "" TERM; echo $$ > "${pidFile}"; sleep 30' &`,
      "sleep 30",
    ].join("\n")
  );
  const started = performance.now();
  const resolved = await onePasswordSecretSource.resolve(REFERENCE, {
    ...context(),
    timeoutMs: 300,
  });
  expect(resolved).toEqual({ ok: false, code: "timeout" });
  expect(performance.now() - started).toBeLessThan(5000);
  const pid = Number((await readFile(pidFile, "utf8")).trim());
  expect(pid).toBeGreaterThan(1);
  expect(() => process.kill(pid, 0)).toThrow();
});

test("cancelling stops the program and reports a failure", async () => {
  await fakeOp("sleep 30");
  const controller = new AbortController();
  const pending = onePasswordSecretSource.resolve(REFERENCE, {
    ...context(),
    signal: controller.signal,
  });
  setTimeout(() => controller.abort(), 100);
  const started = performance.now();
  expect(await pending).toEqual({ ok: false, code: "failed" });
  expect(performance.now() - started).toBeLessThan(5000);

  const before = (await recordedCalls()).length;
  controller.abort();
  expect(
    await runSecretSourceProgram({
      program: join(bin, "op"),
      args: [],
      timeoutMs: 1000,
      signal: controller.signal,
    })
  ).toEqual({ ok: false, code: "failed" });
  // Already cancelled: the program is not started at all.
  expect((await recordedCalls()).length).toBe(before);
});

test("the program is looked up only in absolute PATH entries or an absolute HACK_OP_PATH", async () => {
  const forbiddenRoots = [project];
  expect(await findOpProgram({ env: env(), forbiddenRoots })).toEqual({
    found: false,
    reason: "absent",
  });
  expect(await onePasswordSecretSource.resolve(REFERENCE, context())).toEqual({
    ok: false,
    code: "not_installed",
  });

  const real = await fakeOp(`printf '%s' '${VALUE}'`);
  expect(await findOpProgram({ env: env(), forbiddenRoots })).toEqual({
    found: true,
    path: real,
  });

  // Relative and empty entries are skipped, even when they would find one.
  for (const PATH of ["bin", ".", "", ":bin:"]) {
    expect(await findOpProgram({ env: { PATH }, forbiddenRoots })).toEqual({
      found: false,
      reason: "absent",
    });
  }

  // HACK_OP_PATH is the only candidate when set, and must be absolute.
  const other = await script(join(root, "other-op"), "printf other");
  expect(
    await findOpProgram({ env: env({ HACK_OP_PATH: other }), forbiddenRoots })
  ).toEqual({ found: true, path: other });
  expect(
    await findOpProgram({
      env: env({ HACK_OP_PATH: "bin/op" }),
      forbiddenRoots,
    })
  ).toEqual({ found: false, reason: "refused" });
  expect(
    await findOpProgram({
      env: env({ HACK_OP_PATH: join(root, "missing") }),
      forbiddenRoots,
    })
  ).toEqual({ found: false, reason: "absent" });
});

test("a program inside the project is refused, directly or through a link, and never run", async () => {
  const forbiddenRoots = [project];
  const planted = await script(
    join(project, "op"),
    `printf '%s' 'planted-value'`
  );
  const good = await script(join(root, "good-op"), `printf '%s' '${VALUE}'`);

  // On PATH, ahead of a good one: the search stops instead of falling through.
  await mkdir(join(root, "later"));
  await symlink(good, join(root, "later", "op"));
  const planted_first = { PATH: `${project}:${join(root, "later")}` };
  expect(await findOpProgram({ env: planted_first, forbiddenRoots })).toEqual({
    found: false,
    reason: "refused",
  });

  // Named by HACK_OP_PATH.
  expect(
    await findOpProgram({ env: env({ HACK_OP_PATH: planted }), forbiddenRoots })
  ).toEqual({ found: false, reason: "refused" });

  // A link outside the project that points into it.
  await symlink(planted, join(bin, "op"));
  expect(await findOpProgram({ env: env(), forbiddenRoots })).toEqual({
    found: false,
    reason: "refused",
  });
  expect(await onePasswordSecretSource.resolve(REFERENCE, context())).toEqual({
    ok: false,
    code: "failed",
  });
  expect(await recordedCalls()).toEqual([]);

  // A link inside nothing forbidden that points at a good program is fine,
  // and the canonical path is what runs.
  expect(
    await findOpProgram({
      env: { PATH: join(root, "later") },
      forbiddenRoots,
    })
  ).toEqual({ found: true, path: good });
});

function countingProvider(opts: {
  readonly delayMs?: number;
  readonly fail?: (reference: string) => boolean;
  readonly log: string[];
}): SecretSourceProvider {
  let active = 0;
  return {
    id: "fake",
    validate: (reference) =>
      reference.startsWith("fake:ok") ? null : "refused",
    async resolve(reference) {
      active += 1;
      opts.log.push(`start ${reference} active=${active}`);
      await Bun.sleep(opts.delayMs ?? 5);
      active -= 1;
      if (opts.fail?.(reference)) {
        return { ok: false, code: "failed" };
      }
      return { ok: true, value: `value-of-${reference}` };
    },
  };
}

test("a session resolves each distinct reference once, one at a time", async () => {
  const log: string[] = [];
  const session = createSecretSourceSession({
    forbiddenRoots: [],
    providers: [countingProvider({ log })],
  });
  // Two consumers at once, with an overlap.
  const [first, second] = await Promise.all([
    session.resolve(["fake:ok/a", "fake:ok/b", "fake:ok/a"]),
    session.resolve(["fake:ok/b", "fake:ok/c"]),
  ]);
  expect(first.ok && [...first.values]).toEqual([
    ["fake:ok/a", "value-of-fake:ok/a"],
    ["fake:ok/b", "value-of-fake:ok/b"],
  ]);
  expect(second.ok && [...second.values.keys()]).toEqual([
    "fake:ok/b",
    "fake:ok/c",
  ]);
  expect(log).toEqual([
    "start fake:ok/a active=1",
    "start fake:ok/b active=1",
    "start fake:ok/c active=1",
  ]);
});

test("a failure stops the queue, discards what was resolved and ends the session", async () => {
  const log: string[] = [];
  const session = createSecretSourceSession({
    forbiddenRoots: [],
    providers: [
      countingProvider({ log, fail: (reference) => reference.endsWith("/b") }),
    ],
  });
  expect((await session.resolve(["fake:ok/a"])).ok).toBe(true);
  const failed = await session.resolve(["fake:ok/b", "fake:ok/c"]);
  expect(failed).toEqual({
    ok: false,
    failure: { reference: "fake:ok/b", code: "failed" },
  });
  // `c` was never started, and `a` is no longer handed out: no retry.
  expect(log).toEqual(["start fake:ok/a active=1", "start fake:ok/b active=1"]);
  expect(await session.resolve(["fake:ok/a"])).toEqual(failed);
  expect(log.length).toBe(2);
});

test("an unknown provider or a malformed reference fails before any provider runs", async () => {
  const log: string[] = [];
  for (const [bad, code] of [
    ["other:thing", "unknown_provider"],
    ["fake:refused", "failed"],
  ] as const) {
    const session = createSecretSourceSession({
      forbiddenRoots: [],
      providers: [countingProvider({ log })],
    });
    expect(await session.resolve(["fake:ok/a", bad])).toEqual({
      ok: false,
      failure: { reference: bad, code },
    });
  }
  expect(log).toEqual([]);
});

test("a session keeps to its limits", async () => {
  const log: string[] = [];
  const many = createSecretSourceSession({
    forbiddenRoots: [],
    providers: [countingProvider({ log })],
    limits: { maxReferences: 2, perReferenceMs: 1000, totalMs: 1000 },
  });
  expect((await many.resolve(["fake:ok/a", "fake:ok/b"])).ok).toBe(true);
  expect(await many.resolve(["fake:ok/c"])).toEqual({
    ok: false,
    failure: { reference: "fake:ok/c", code: "too_many" },
  });
  expect(log.length).toBe(2);

  const slowLog: string[] = [];
  const slow = createSecretSourceSession({
    forbiddenRoots: [],
    providers: [countingProvider({ log: slowLog, delayMs: 60 })],
    limits: { maxReferences: 8, perReferenceMs: 1000, totalMs: 100 },
  });
  const result = await slow.resolve([
    "fake:ok/a",
    "fake:ok/b",
    "fake:ok/c",
    "fake:ok/d",
  ]);
  expect(result.ok).toBe(false);
  expect(!result.ok && result.failure.code).toBe("timeout");
  // The total budget ran out before the last reference was started.
  expect(slowLog.length).toBeLessThan(4);
});

test("an ended or cancelled session hands out nothing", async () => {
  const log: string[] = [];
  const session = createSecretSourceSession({
    forbiddenRoots: [],
    providers: [countingProvider({ log })],
  });
  expect((await session.resolve(["fake:ok/a"])).ok).toBe(true);
  session.end();
  expect((await session.resolve(["fake:ok/a"])).ok).toBe(false);
  expect(log.length).toBe(1);

  const controller = new AbortController();
  controller.abort();
  const cancelled = createSecretSourceSession({
    forbiddenRoots: [],
    providers: [countingProvider({ log })],
    signal: controller.signal,
  });
  expect((await cancelled.resolve(["fake:ok/a"])).ok).toBe(false);
  expect(log.length).toBe(1);
});

test("a session with the real provider calls the fake program once per distinct reference", async () => {
  await fakeOp(`printf 'v:%s' "$4"`);
  const other = "op://synthetic-vault/other-item/field";
  const session = createSecretSourceSession({
    forbiddenRoots: [project],
    env: env(),
  });
  const result = await session.resolve([REFERENCE, other, REFERENCE]);
  expect(result.ok && [...result.values]).toEqual([
    [REFERENCE, `v:${REFERENCE}`],
    [other, `v:${other}`],
  ]);
  await session.resolve([other]);
  expect((await recordedCalls()).map((call) => call.at(-1))).toEqual([
    `arg=${REFERENCE}`,
    `arg=${other}`,
  ]);
  session.end();
});

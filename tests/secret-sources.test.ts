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
  secretSourceProgramEnvironment,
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
      // The script finds its own tools. The PATH the lookup searches holds
      // this file's directory and nothing else; see `env` below.
      "PATH=/usr/bin:/bin; export PATH",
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

/**
 * The environment every lookup in this file searches. Its PATH is the test's
 * own directory only, never a system directory: on a machine where the real
 * 1Password program is installed in one, a lookup that fell through to it
 * would run it. No test here may be able to reach a real `op`.
 */
function env(extra: Record<string, string | undefined> = {}) {
  return { PATH: bin, ...extra };
}

function context(
  extra: Record<string, string | undefined> = {},
  timeoutMs = 5000
) {
  return {
    deadline: performance.now() + timeoutMs,
    forbiddenRoots: [project],
    env: env(extra),
  };
}

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

async function pidFrom(path: string): Promise<number> {
  const pid = Number((await readFile(path, "utf8")).trim());
  expect(pid).toBeGreaterThan(1);
  return pid;
}

/** A descendant that leaves the program's group and session. */
function escaped(pidFile: string, redirect: string): string {
  return `perl -MPOSIX -e 'POSIX::setsid(); open(my $f, ">", "${pidFile}"); print $f $$; close($f); sleep 30' ${redirect} &`;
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
  const resolved = await onePasswordSecretSource.resolve(
    REFERENCE,
    context({}, 300)
  );
  expect(resolved).toEqual({ ok: false, code: "timeout" });
  // 300 ms, then the polite signal's 500 ms, then the kill: well under 30 s.
  expect(performance.now() - started).toBeLessThan(5000);
  expect(alive(await pidFrom(pidFile))).toBe(false);
});

test("a descendant left in the group is ended even when the program succeeds", async () => {
  const pidFile = join(root, "left-behind.pid");
  // It closes its own output, so the pipe closes when the program exits.
  await fakeOp(
    [
      `sh -c 'echo $$ > "${pidFile}"; exec sleep 30' > /dev/null 2>&1 &`,
      `while [ ! -s "${pidFile}" ]; do :; done`,
      `printf '%s' '${VALUE}'`,
    ].join("\n")
  );
  const resolved = await onePasswordSecretSource.resolve(REFERENCE, context());
  expect(resolved).toEqual({ ok: true, value: VALUE });
  expect(alive(await pidFrom(pidFile))).toBe(false);
});

test("a descendant that left the group cannot hold the call, and its open pipe fails it", async () => {
  const pidFile = join(root, "escaped.pid");
  const pids: number[] = [];
  try {
    // The program exits at once with a value; the escaped process keeps the
    // output pipe open for 30 s. The call fails instead of trusting output
    // from a pipe something else can still write to.
    await fakeOp(
      [
        escaped(pidFile, ""),
        `while [ ! -s "${pidFile}" ]; do :; done`,
        `printf '%s' '${VALUE}'`,
      ].join("\n")
    );
    let started = performance.now();
    expect(await onePasswordSecretSource.resolve(REFERENCE, context())).toEqual(
      { ok: false, code: "failed" }
    );
    expect(performance.now() - started).toBeLessThan(3000);
    pids.push(await pidFrom(pidFile));
    await rm(pidFile);

    // The same with a program that never exits: the deadline still holds.
    await fakeOp(
      [
        escaped(pidFile, ""),
        `while [ ! -s "${pidFile}" ]; do :; done`,
        "sleep 30",
      ].join("\n")
    );
    started = performance.now();
    expect(
      await onePasswordSecretSource.resolve(REFERENCE, context({}, 300))
    ).toEqual({ ok: false, code: "timeout" });
    expect(performance.now() - started).toBeLessThan(5000);
    pids.push(await pidFrom(pidFile));
    // Not contained, by design: a process that leaves the group is not found.
    expect(pids.every(alive)).toBe(true);
  } finally {
    for (const pid of pids) {
      try {
        // This test started these two processes itself.
        process.kill(pid, "SIGKILL");
      } catch {
        // Already gone.
      }
    }
  }
});

test("running a program adds no process signal listener", async () => {
  await fakeOp("sleep 1; printf ok");
  const before = [
    process.listenerCount("SIGINT"),
    process.listenerCount("SIGTERM"),
  ];
  const pending = onePasswordSecretSource.resolve(REFERENCE, context());
  await Bun.sleep(200);
  expect([
    process.listenerCount("SIGINT"),
    process.listenerCount("SIGTERM"),
  ]).toEqual(before);
  expect(await pending).toEqual({ ok: true, value: "ok" });
});

test("nothing starts at or after the deadline", async () => {
  await fakeOp(`printf '%s' '${VALUE}'`);
  expect(
    await onePasswordSecretSource.resolve(REFERENCE, context({}, 0))
  ).toEqual({ ok: false, code: "timeout" });
  expect(await recordedCalls()).toEqual([]);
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
      deadline: performance.now() + 1000,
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
  // Set but empty is a mistake to report, never a fall back to the `op` on PATH.
  expect(
    await findOpProgram({ env: env({ HACK_OP_PATH: "" }), forbiddenRoots })
  ).toEqual({ found: false, reason: "refused" });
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

test("cancelling after a value was resolved stops the session handing it out", async () => {
  const log: string[] = [];
  const controller = new AbortController();
  const session = createSecretSourceSession({
    forbiddenRoots: [],
    providers: [countingProvider({ log })],
    signal: controller.signal,
  });
  expect((await session.resolve(["fake:ok/a"])).ok).toBe(true);
  controller.abort();
  // Only a value the session already holds is asked for: still refused.
  expect(await session.resolve(["fake:ok/a"])).toEqual({
    ok: false,
    failure: { reference: "fake:ok/a", code: "failed" },
  });
  expect(log.length).toBe(1);
});

test("cancelling while a reference is being resolved fails the session", async () => {
  const log: string[] = [];
  const controller = new AbortController();
  const session = createSecretSourceSession({
    forbiddenRoots: [],
    providers: [countingProvider({ log, delayMs: 150 })],
    signal: controller.signal,
  });
  const pending = session.resolve(["fake:ok/a", "fake:ok/b"]);
  setTimeout(() => controller.abort(), 30);
  expect((await pending).ok).toBe(false);
  // `b` was never started.
  expect(log).toEqual(["start fake:ok/a active=1"]);
});

test("the session enforces the deadline itself and refuses a late result", async () => {
  // A provider that ignores its deadline and its signal, and succeeds late.
  // It is the only reference, so no later one could notice the time.
  const log: string[] = [];
  const session = createSecretSourceSession({
    forbiddenRoots: [],
    providers: [countingProvider({ log, delayMs: 400 })],
    limits: { maxReferences: 8, perReferenceMs: 60, totalMs: 10_000 },
  });
  const started = performance.now();
  expect(await session.resolve(["fake:ok/slow"])).toEqual({
    ok: false,
    failure: { reference: "fake:ok/slow", code: "timeout" },
  });
  // The answer is decided at the deadline. The session then waits for the
  // provider to finish, for a bounded time, so the late success below was
  // seen and refused rather than never looked at.
  expect(performance.now() - started).toBeGreaterThanOrEqual(390);
  expect(performance.now() - started).toBeLessThan(2000);
  // And the session is over, so the late value is never handed out.
  expect((await session.resolve(["fake:ok/slow"])).ok).toBe(false);

  const total = createSecretSourceSession({
    forbiddenRoots: [],
    providers: [countingProvider({ log, delayMs: 400 })],
    limits: { maxReferences: 8, perReferenceMs: 10_000, totalMs: 60 },
  });
  expect(await total.resolve(["fake:ok/slow"])).toEqual({
    ok: false,
    failure: { reference: "fake:ok/slow", code: "timeout" },
  });
});

test("when a session reports a timeout, the program it started is already gone", async () => {
  const pidFile = join(root, "resistant.pid");
  // Ignores the polite signal, so only the kill after the grace ends it.
  await fakeOp(`trap "" TERM; echo $$ > "${pidFile}"; sleep 30`);
  const session = createSecretSourceSession({
    forbiddenRoots: [project],
    env: env(),
    limits: { maxReferences: 8, perReferenceMs: 300, totalMs: 10_000 },
  });
  const result = await session.resolve([REFERENCE]);
  expect(result).toEqual({
    ok: false,
    failure: { reference: REFERENCE, code: "timeout" },
  });
  // No wait after `resolve` returned: cleanup was part of the call.
  expect(alive(await pidFrom(pidFile))).toBe(false);
});

test("cancelling after the program exited still ends what it left in the group", async () => {
  const pidFile = join(root, "resistant-descendant.pid");
  // The descendant ignores the polite signal and keeps the output pipe, so
  // the call is in its short wait for output when the cancel arrives. That
  // polite signal must not let the supervisor leave before the kill.
  await fakeOp(
    [
      `sh -c 'trap "" TERM; echo $$ > "${pidFile}"; sleep 30' &`,
      `while [ ! -s "${pidFile}" ]; do :; done`,
      `printf '%s' '${VALUE}'`,
    ].join("\n")
  );
  const controller = new AbortController();
  const pending = onePasswordSecretSource.resolve(REFERENCE, {
    ...context(),
    signal: controller.signal,
  });
  // The program exits right after the descendant has written its pid.
  while (!(await Bun.file(pidFile).exists())) {
    await Bun.sleep(5);
  }
  await Bun.sleep(60);
  controller.abort();
  expect(await pending).toEqual({ ok: false, code: "failed" });
  expect(alive(await pidFrom(pidFile))).toBe(false);
});

test("nothing inherited can change how the supervisor runs", async () => {
  const cleaned = secretSourceProgramEnvironment({
    PATH: "/usr/bin:/bin",
    KEPT: "value",
    "BASH_FUNC_echo%%": "() { builtin echo 0; }",
    "__BASH_FUNC<read>()": "() { :; }",
    old_style_function: "() { :; }",
    SHELLOPTS: "xtrace",
    BASHOPTS: "extdebug",
    BASH_ENV: "/nonexistent",
    ENV: "/nonexistent",
    PS4: "+",
    IFS: "x",
    HACK_ENV_SECRET_KEY: "synthetic-key-must-not-pass",
  });
  expect(cleaned).toEqual({ PATH: "/usr/bin:/bin", KEPT: "value" });

  // Where /bin/sh is bash, an inherited function named `echo` would replace
  // the builtin that reports the exit status, and a failure would read as a
  // success. Where it is another shell this still checks the plain result.
  await fakeOp(`printf '%s' '${VALUE}'; exit 3`);
  expect(
    await onePasswordSecretSource.resolve(
      REFERENCE,
      context({
        "BASH_FUNC_echo%%": "() { builtin echo 0; }",
        "BASH_FUNC_read%%": "() { :; }",
        SHELLOPTS: "xtrace",
      })
    )
  ).toEqual({ ok: false, code: "failed" });
  await fakeOp(`printf '%s' '${VALUE}'`);
  expect(
    await onePasswordSecretSource.resolve(
      REFERENCE,
      context({ SHELLOPTS: "xtrace:errexit" })
    )
  ).toEqual({ ok: true, value: VALUE });
});

test("a program that cannot be started is a failure with no text", async () => {
  const result = await runSecretSourceProgram({
    program: join(root, "does-not-exist"),
    args: [],
    deadline: performance.now() + 5000,
  });
  expect(result).toEqual({ ok: false, code: "failed" });
});

test("a provider is told to stop at the deadline", async () => {
  let seen: { aborted: boolean; late: boolean } | undefined;
  const provider: SecretSourceProvider = {
    id: "fake",
    validate: () => null,
    async resolve(_reference, context) {
      await Bun.sleep(120);
      seen = {
        aborted: context.signal?.aborted === true,
        late: performance.now() > context.deadline,
      };
      return { ok: true, value: "late" };
    },
  };
  const session = createSecretSourceSession({
    forbiddenRoots: [],
    providers: [provider],
    limits: { maxReferences: 8, perReferenceMs: 40, totalMs: 10_000 },
  });
  expect((await session.resolve(["fake:x"])).ok).toBe(false);
  await Bun.sleep(150);
  expect(seen).toEqual({ aborted: true, late: true });
});

test("a provider that throws, in its check or while resolving, gives a code and none of its text", async () => {
  const sentinel = "synthetic-exception-text-must-not-appear";
  for (const where of [
    "validate",
    "resolve",
    "resolve-before-promise",
  ] as const) {
    const log: string[] = [];
    const good = countingProvider({ log });
    const throwing: SecretSourceProvider = {
      id: "bad",
      validate: () => {
        if (where === "validate") {
          throw new Error(sentinel);
        }
        return null;
      },
      resolve: () => {
        if (where === "resolve-before-promise") {
          // Not an async function: this throws before any promise exists.
          throw new Error(sentinel);
        }
        return Promise.reject(new Error(sentinel));
      },
    };
    const session = createSecretSourceSession({
      forbiddenRoots: [],
      providers: [good, throwing],
    });
    expect((await session.resolve(["fake:ok/a"])).ok).toBe(true);
    const failed = await session.resolve(["bad:x"]).then(
      (result) => result,
      (error: unknown) => ({ rejected: String(error) })
    );
    expect(failed).toEqual({
      ok: false,
      failure: { reference: "bad:x", code: "failed" },
    });
    expect(JSON.stringify(failed)).not.toContain(sentinel);
    // The session is over: the value resolved earlier is not handed out.
    expect((await session.resolve(["fake:ok/a"])).ok).toBe(false);
    expect(log.length).toBe(1);
  }
});

/**
 * External secret sources: the providers that turn a stored reference
 * (`{ ref: "<provider>:<rest>" }` in an env layer) into a value.
 *
 * Contract for every provider and for the session that runs them:
 *
 * - Provider output and exception text are never shown, logged or stored. A
 *   failure is one of a small closed set of codes, because provider exit
 *   codes and messages do not reliably tell "signed out", "denied" and "not
 *   found" apart, and provider text can contain a value.
 * - A provider program is started from an argument list, never a shell, with
 *   stdin closed, stderr discarded and stdout read under a hard byte bound.
 *   It runs in its own process group, in a neutral working directory, with
 *   the caller's own environment minus Hack's key material. It never receives
 *   a value Hack resolved for the project.
 * - On a timeout or a cancellation the whole group is signalled, then killed,
 *   and its exit is waited for within a bounded time. A call never waits
 *   past its deadline for output.
 * - Values live in memory only, for the life of one session, which is one
 *   command.
 *
 * What the caller owns:
 *
 * - Process signals. Nothing here listens for SIGINT or SIGTERM. The command
 *   owns them and passes an `AbortSignal`; aborting it ends the program and
 *   fails the session. A command that resolves without one would leave the
 *   program running if the user interrupts it, because the program is in its
 *   own process group and the terminal's interrupt does not reach it.
 * - Keeping project values out of the `env` it passes.
 *
 * Limits of what is contained, stated rather than implied:
 *
 * - Only processes that stay in the program's process group are ended. A
 *   descendant that starts its own session or group is not found and not
 *   signalled. If it keeps the output pipe open, the call fails rather than
 *   wait for it.
 * - The group is signalled by number, and only while its leader, a small
 *   supervisor Hack starts and ends itself, has not exited. A live leader
 *   keeps the number from being given to anything else. If the supervisor is
 *   ended by something other than Hack, nothing more is signalled, and
 *   members still running then are reported as a failure, not chased.
 * - The program found by the lookup is the path that is run. A user who can
 *   replace files under their own account between the lookup and the start
 *   is outside what this checks.
 *
 * Nothing in this module reads an env layer, a project key or a Compose file,
 * and nothing here decides which command may resolve. Callers own both.
 */
import { constants } from "node:fs";
import { access, realpath, stat } from "node:fs/promises";
import { delimiter, isAbsolute, resolve, sep } from "node:path";
import { childEnvironment } from "./child-environment.ts";
import { waitForOwnedProcessGroupSettlement } from "./process-group-settlement.ts";
import { readBoundedStream } from "./shell.ts";

/** Why a reference could not be turned into a value. Closed on purpose. */
export type SecretSourceFailure =
  | "not_installed"
  | "timeout"
  | "too_large"
  | "malformed_output"
  | "failed";

export type SecretSourceResolved =
  | { readonly ok: true; readonly value: string }
  | { readonly ok: false; readonly code: SecretSourceFailure };

export type SecretSourceResolveContext = {
  /**
   * When this one reference must be done, on the `performance.now()` clock.
   * It covers everything the provider does, the program lookup included.
   */
  readonly deadline: number;
  /** Aborted when the command is cancelled or the session gives up. */
  readonly signal?: AbortSignal;
  /**
   * Canonical directories a provider program must not live in: the project
   * and every checkout of its repository. A program a repository can supply
   * would run with the user's provider session.
   */
  readonly forbiddenRoots: readonly string[];
  /** The caller's environment. Defaults to `process.env`. */
  readonly env?: Readonly<Record<string, string | undefined>>;
};

export interface SecretSourceProvider {
  /** The text before the first `:` of a reference. */
  readonly id: string;
  /** Syntax only; no program runs. A fixed reason, or `null` when accepted. */
  validate(reference: string): string | null;
  resolve(
    reference: string,
    context: SecretSourceResolveContext
  ): Promise<SecretSourceResolved>;
}

/** Bytes read from a provider's stdout before the result is `too_large`. */
export const SECRET_SOURCE_OUTPUT_LIMIT_BYTES = 65_536;
/** Longest reference of any provider, in UTF-8 bytes. */
export const SECRET_SOURCE_REFERENCE_MAX_BYTES = 1024;
export const SECRET_SOURCE_SESSION_LIMITS = {
  /** Distinct references one command may resolve. */
  maxReferences: 64,
  perReferenceMs: 10_000,
  totalMs: 60_000,
} as const;

/** After the polite signal, how long a group has before it is killed. */
const TERMINATE_GRACE_MS = 500;
/** After the kill, how long its exit is waited for. */
const SETTLEMENT_TIMEOUT_MS = 2000;
/**
 * After the program has exited, how long its output may still arrive. The
 * pipe normally closes with the program; it stays open only when something
 * else inherited it.
 */
const DRAIN_GRACE_MS = 250;
/**
 * After a deadline, how long the session waits for a provider to finish
 * ending its program: the grace, the drain and both settlement waits, with
 * room to spare.
 */
const CLEANUP_WAIT_MS =
  TERMINATE_GRACE_MS + DRAIN_GRACE_MS + 2 * SETTLEMENT_TIMEOUT_MS + 250;

/**
 * Every provider program runs under this supervisor, which leads the process
 * group and stays alive until Hack sends the last signal. That is what keeps
 * the group number from being given to anything else while Hack may still
 * signal it.
 *
 * It is a shell used as a process supervisor only. The script is this fixed
 * text. The program and its arguments arrive as positional parameters and
 * are run with `"$@"`, so the shell never parses a reference.
 *
 * What it does: runs the program with stdin from `/dev/null` and stderr
 * discarded; when the program has exited it closes its own copy of stdout,
 * so the pipe closes once nothing else holds it; writes the exit status to
 * stderr, which only the supervisor can write to; then waits on its own
 * stdin, which Hack holds open.
 *
 * Signals: while the program runs, the first `trap` is a handler, which
 * keeps a polite signal to the group from ending the supervisor and, unlike
 * an ignored signal, is not passed on to the program. Once the program has
 * exited the signals are ignored outright, so one that arrives during the
 * final wait cannot interrupt it and let the supervisor leave early. Only
 * Hack's kill, or Hack closing the pipe, ends it.
 *
 * Environment: see {@link secretSourceProgramEnvironment}, which removes
 * what could change how a shell runs this text.
 */
const SUPERVISOR_PROGRAM = "/bin/sh";
const SUPERVISOR_SCRIPT = [
  "trap : TERM INT HUP",
  '"$@" </dev/null 2>/dev/null',
  "code=$?",
  'trap "" TERM INT HUP',
  "exec 1>&-",
  'echo "$code" >&2',
  "read -r _",
].join("\n");

/** Variables that change how a shell starts or runs a script. */
const SHELL_CONTROL_VARIABLES: ReadonlySet<string> = new Set([
  "SHELLOPTS",
  "BASHOPTS",
  "BASH_ENV",
  "ENV",
  "BASH_XTRACEFD",
  "PS4",
  "IFS",
  "CDPATH",
  "POSIXLY_CORRECT",
]);

/**
 * The environment of the supervisor and so of the provider program: the
 * caller's own, minus Hack's key material, minus anything that could change
 * how the supervisor's shell runs its fixed script. That is shell option and
 * startup variables, and exported shell functions in each form a shell has
 * used for them (`BASH_FUNC_name%%`, `__BASH_FUNC<name>()`, and any value
 * that starts with `() {`). An exported function named `echo` or `read`
 * would otherwise replace the builtin the script relies on. None of these is
 * something a provider program needs.
 */
export function secretSourceProgramEnvironment(
  env: Readonly<Record<string, string | undefined>> = process.env
): Record<string, string> {
  const out = childEnvironment(env);
  for (const [name, value] of Object.entries(out)) {
    if (
      SHELL_CONTROL_VARIABLES.has(name) ||
      name.startsWith("BASH_FUNC_") ||
      name.startsWith("__BASH_FUNC<") ||
      value.startsWith("() {")
    ) {
      delete out[name];
    }
  }
  return out;
}
const SUPERVISOR_STATUS_LIMIT_BYTES = 4096;
/** The last complete line, when it is a number and nothing else. */
const SUPERVISOR_STATUS_LINE = /(?:^|\n)(\d{1,3})\n$/;
/** A directory that is never the project. */
const NEUTRAL_WORKING_DIRECTORY = "/";

const OP_PATH_VARIABLE = "HACK_OP_PATH";
const OP_PROGRAM_NAME = "op";
const OP_PREFIX = "op://";
const OP_PART_MAX_BYTES = 255;
const OP_ATTRIBUTES: ReadonlySet<string> = new Set([
  "otp",
  "type",
  "value",
  "title",
  "id",
  "purpose",
  "section",
]);

/** C0 controls, DEL and C1 controls: nothing a reference part may contain. */
function hasControlCharacter(text: string): boolean {
  for (const character of text) {
    const code = character.codePointAt(0) ?? 0;
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return false;
}

/**
 * Whether `reference` is a 1Password secret reference this version accepts:
 * `op://<vault>/<item>/[<section>/]<field>`, each part 1 to 255 bytes with no
 * control character, with at most one `?attribute=<name>` from a fixed list.
 * Returns a fixed reason that never repeats the reference, or `null`.
 */
export function validateOpReference(reference: string): string | null {
  if (
    !reference.isWellFormed() ||
    Buffer.byteLength(reference, "utf8") > SECRET_SOURCE_REFERENCE_MAX_BYTES
  ) {
    return "a 1Password reference must be well-formed text of at most 1,024 bytes";
  }
  if (!reference.startsWith(OP_PREFIX)) {
    return "a 1Password reference must start with op://";
  }
  if (hasControlCharacter(reference)) {
    return "a 1Password reference must be one printable line";
  }
  const rest = reference.slice(OP_PREFIX.length);
  const queryAt = rest.indexOf("?");
  const path = queryAt === -1 ? rest : rest.slice(0, queryAt);
  if (queryAt !== -1) {
    const query = rest.slice(queryAt + 1);
    const [name, value, ...more] = query.split("=");
    if (
      name !== "attribute" ||
      value === undefined ||
      more.length > 0 ||
      !OP_ATTRIBUTES.has(value)
    ) {
      return "a 1Password reference may end with one ?attribute=<name>, where the name is otp, type, value, title, id, purpose or section";
    }
  }
  const parts = path.split("/");
  if (parts.length !== 3 && parts.length !== 4) {
    return "a 1Password reference must be op://<vault>/<item>/<field> or op://<vault>/<item>/<section>/<field>";
  }
  for (const part of parts) {
    const bytes = Buffer.byteLength(part, "utf8");
    if (bytes === 0 || bytes > OP_PART_MAX_BYTES) {
      return "each part of a 1Password reference must be 1 to 255 bytes";
    }
  }
  return null;
}

/** Whether `path` is `root` or lies inside it. Both must be canonical. */
function isInsideRoot(path: string, root: string): boolean {
  if (path === root) {
    return true;
  }
  const prefix = root.endsWith(sep) ? root : `${root}${sep}`;
  return path.startsWith(prefix);
}

async function canonicalExecutable(path: string): Promise<string | null> {
  try {
    const canonical = await realpath(path);
    if (!(await stat(canonical)).isFile()) {
      return null;
    }
    await access(canonical, constants.X_OK);
    return canonical;
  } catch {
    return null;
  }
}

export type SecretSourceProgram =
  | { readonly found: true; readonly path: string }
  | {
      readonly found: false;
      /** `refused`: a candidate exists but lives where a repository can put it. */
      readonly reason: "absent" | "refused";
    };

/**
 * Find the `op` program, the same way for resolution and for Doctor.
 *
 * `HACK_OP_PATH`, when set, is the only candidate and must be absolute.
 * Otherwise the first `op` in the absolute entries of `PATH` is used; relative
 * and empty entries are skipped, because they resolve against whatever
 * directory the command runs in. The candidate is made canonical (links
 * followed) and refused when it lies inside a forbidden root. A refused
 * candidate ends the search: falling through to a later `PATH` entry would
 * hide that the first one was planted.
 */
export async function findOpProgram(opts: {
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly forbiddenRoots: readonly string[];
}): Promise<SecretSourceProgram> {
  const env = opts.env ?? process.env;
  const candidates: string[] = [];
  const explicit = env[OP_PATH_VARIABLE];
  if (explicit !== undefined) {
    // Set but empty or relative is a mistake to report, not a reason to
    // fall back to PATH.
    if (!isAbsolute(explicit)) {
      return { found: false, reason: "refused" };
    }
    candidates.push(explicit);
  } else {
    for (const entry of (env.PATH ?? "").split(delimiter)) {
      if (entry !== "" && isAbsolute(entry)) {
        candidates.push(resolve(entry, OP_PROGRAM_NAME));
      }
    }
  }
  for (const candidate of candidates) {
    const canonical = await canonicalExecutable(candidate);
    if (canonical === null) {
      continue;
    }
    if (opts.forbiddenRoots.some((root) => isInsideRoot(canonical, root))) {
      return { found: false, reason: "refused" };
    }
    return { found: true, path: canonical };
  }
  return { found: false, reason: "absent" };
}

class OutputTooLarge extends Error {}

export type SecretSourceProgramResult =
  | { readonly ok: true; readonly output: Uint8Array }
  | { readonly ok: false; readonly code: SecretSourceFailure };

/**
 * Run one provider program under the contract at the top of this file and
 * return its stdout bytes. `program` must already be an accepted canonical
 * path. A non-zero exit, a signal, or a group that does not exit after the
 * kill is `failed`; the exit code is not reported, because it means different
 * things across provider versions.
 */
export async function runSecretSourceProgram(opts: {
  readonly program: string;
  readonly args: readonly string[];
  /** On the `performance.now()` clock. Nothing starts at or after it. */
  readonly deadline: number;
  readonly signal?: AbortSignal;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly maxOutputBytes?: number;
}): Promise<SecretSourceProgramResult> {
  if (opts.signal?.aborted) {
    return { ok: false, code: "failed" };
  }
  const timeLeft = opts.deadline - performance.now();
  if (timeLeft <= 0) {
    return { ok: false, code: "timeout" };
  }
  const limit = opts.maxOutputBytes ?? SECRET_SOURCE_OUTPUT_LIMIT_BYTES;
  let child: Bun.Subprocess<"pipe", "pipe", "pipe">;
  try {
    // The supervisor is the group leader. The program and its arguments are
    // its positional parameters: the shell runs them, it never parses them.
    child = Bun.spawn(
      [
        SUPERVISOR_PROGRAM,
        "-c",
        SUPERVISOR_SCRIPT,
        "hack-secret-source",
        opts.program,
        ...opts.args,
      ],
      {
        cwd: NEUTRAL_WORKING_DIRECTORY,
        // Held open and never written: the supervisor waits on it.
        stdin: "pipe",
        stdout: "pipe",
        // The supervisor's own channel; the program's stderr is discarded.
        stderr: "pipe",
        detached: true,
        env: secretSourceProgramEnvironment(opts.env ?? process.env),
      }
    );
  } catch {
    return { ok: false, code: "failed" };
  }
  const group = child.pid;
  let stopped: "timeout" | "cancelled" | "too_large" | undefined;
  let killTimer: ReturnType<typeof setTimeout> | undefined;
  // The group number is ours for as long as the supervisor, its leader, has
  // not exited. Nothing is signalled once it has.
  let supervisorExited = false;
  const supervisorGone = child.exited.then(() => {
    supervisorExited = true;
  });
  const signalGroup = (signal: "SIGTERM" | "SIGKILL"): void => {
    if (supervisorExited) {
      return;
    }
    try {
      process.kill(-group, signal);
    } catch {
      // The group can already have exited.
    }
  };
  const stop = (reason: "timeout" | "cancelled" | "too_large"): void => {
    if (stopped !== undefined) {
      return;
    }
    stopped = reason;
    signalGroup("SIGTERM");
    killTimer = setTimeout(() => signalGroup("SIGKILL"), TERMINATE_GRACE_MS);
  };
  const onAbort = (): void => stop("cancelled");
  opts.signal?.addEventListener("abort", onAbort, { once: true });
  const deadlineTimer = setTimeout(() => stop("timeout"), timeLeft);
  // The read has its own way to be stopped, so a pipe something else keeps
  // open can never hold the call.
  const drain = new AbortController();
  const reading = readBoundedStream(child.stdout, limit, drain.signal, () => {
    throw new OutputTooLarge();
  }).catch((error: unknown) => {
    if (error instanceof OutputTooLarge) {
      stop("too_large");
    }
    return null;
  });
  try {
    // The program's exit status, or `null` when the supervisor was ended
    // first. Either way the program is no longer running in the group, or is
    // about to be killed below.
    const status = await readSupervisorStatus(child.stderr);
    clearTimeout(killTimer);
    const pipeHeld = Symbol("pipe held");
    const read = await Promise.race([
      reading,
      Bun.sleep(DRAIN_GRACE_MS).then(() => pipeHeld),
    ]);
    // Output counts only when the pipe closed by itself.
    const output = typeof read === "symbol" ? null : read;
    if (typeof read === "symbol") {
      drain.abort();
      await reading;
    }
    // The last signal, sent while the supervisor still leads the group, so
    // the number cannot belong to anything else. It ends the supervisor and
    // whatever the program left in the group, in one step.
    signalGroup("SIGKILL");
    const supervisorEnded = await Promise.race([
      supervisorGone.then(() => true),
      Bun.sleep(SETTLEMENT_TIMEOUT_MS).then(() => false),
    ]);
    const settled =
      supervisorEnded &&
      (await waitForOwnedProcessGroupSettlement({
        processGroupId: group,
        timeoutMs: SETTLEMENT_TIMEOUT_MS,
      }));
    if (stopped === "timeout") {
      return { ok: false, code: "timeout" };
    }
    if (stopped === "too_large") {
      return { ok: false, code: "too_large" };
    }
    if (
      stopped === "cancelled" ||
      output === null ||
      !settled ||
      status !== 0
    ) {
      return { ok: false, code: "failed" };
    }
    return { ok: true, output };
  } finally {
    clearTimeout(deadlineTimer);
    clearTimeout(killTimer);
    opts.signal?.removeEventListener("abort", onAbort);
    drain.abort();
    try {
      // Lets a supervisor that somehow survived leave by itself.
      child.stdin.end();
    } catch {
      // Already closed.
    }
  }
}

/**
 * Read the one line the supervisor writes when the program has exited: its
 * exit status in decimal. Anything the shell itself printed before it (for
 * example that the program could not be started) is skipped and never kept.
 * `null` when the stream ends first or holds more than a status should.
 */
async function readSupervisorStatus(
  stream: ReadableStream<Uint8Array>
): Promise<number | null> {
  const reader = stream.getReader();
  const decoder = new TextDecoder("latin1");
  let text = "";
  try {
    while (text.length <= SUPERVISOR_STATUS_LIMIT_BYTES) {
      const next = await reader.read();
      if (next.done) {
        return null;
      }
      text += decoder.decode(next.value, { stream: true });
      const match = SUPERVISOR_STATUS_LINE.exec(text);
      if (match?.[1] !== undefined) {
        return Number(match[1]);
      }
    }
    return null;
  } catch {
    return null;
  } finally {
    void reader.cancel().catch(() => undefined);
    reader.releaseLock();
  }
}

/**
 * Turn provider output into a value: valid UTF-8 with no NUL, byte for byte.
 * Nothing is trimmed, an empty value is a value, and a leading byte-order
 * mark is kept.
 */
export function decodeSecretSourceOutput(
  output: Uint8Array
): SecretSourceResolved {
  if (output.includes(0)) {
    return { ok: false, code: "malformed_output" };
  }
  try {
    return {
      ok: true,
      value: new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(
        output
      ),
    };
  } catch {
    return { ok: false, code: "malformed_output" };
  }
}

/**
 * 1Password, through the `op` program the user already has. Hack never asks
 * for, reads or stores a 1Password credential; an approval prompt that
 * appears is 1Password's own.
 */
export const onePasswordSecretSource: SecretSourceProvider = {
  id: "op",
  validate: validateOpReference,
  async resolve(reference, context) {
    if (validateOpReference(reference) !== null) {
      return { ok: false, code: "failed" };
    }
    const program = await findOpProgram({
      env: context.env,
      forbiddenRoots: context.forbiddenRoots,
    });
    if (!program.found) {
      return {
        ok: false,
        code: program.reason === "absent" ? "not_installed" : "failed",
      };
    }
    // `--` ends option parsing, so a reference can never be read as a flag.
    const result = await runSecretSourceProgram({
      program: program.path,
      args: ["read", "--no-newline", "--", reference],
      deadline: context.deadline,
      signal: context.signal,
      env: context.env,
    });
    return result.ok ? decodeSecretSourceOutput(result.output) : result;
  },
};

/** Every provider this build knows. A fixed list; nothing registers at run time. */
export const SECRET_SOURCE_PROVIDERS: readonly SecretSourceProvider[] = [
  onePasswordSecretSource,
];

/** The provider a stored reference names, or `null` for an unknown one. */
export function secretSourceProviderFor(
  reference: string,
  providers: readonly SecretSourceProvider[] = SECRET_SOURCE_PROVIDERS
): SecretSourceProvider | null {
  const colon = reference.indexOf(":");
  if (colon <= 0) {
    return null;
  }
  const id = reference.slice(0, colon);
  return providers.find((provider) => provider.id === id) ?? null;
}

export type SecretSourceSessionFailure = {
  readonly reference: string;
  readonly code: SecretSourceFailure | "unknown_provider" | "too_many";
};

export type SecretSourceSessionResult =
  | { readonly ok: true; readonly values: ReadonlyMap<string, string> }
  | { readonly ok: false; readonly failure: SecretSourceSessionFailure };

export type SecretSourceSession = {
  /**
   * Resolve these references, each distinct one at most once in the life of
   * the session, one at a time so approval prompts do not pile up. The first
   * failure stops the rest, discards every value the session holds, and ends
   * the session: no retry, and nothing is resolved after it.
   */
  resolve(references: readonly string[]): Promise<SecretSourceSessionResult>;
  /** Drop every value. The session resolves nothing afterwards. */
  end(): void;
};

/**
 * One session per command, shared by every consumer in that command. Values
 * are held in memory only and dropped by {@link SecretSourceSession.end}.
 */
export function createSecretSourceSession(opts: {
  readonly forbiddenRoots: readonly string[];
  readonly signal?: AbortSignal;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly providers?: readonly SecretSourceProvider[];
  readonly limits?: {
    readonly maxReferences: number;
    readonly perReferenceMs: number;
    readonly totalMs: number;
  };
}): SecretSourceSession {
  const limits = opts.limits ?? SECRET_SOURCE_SESSION_LIMITS;
  const values = new Map<string, string>();
  let startedAt: number | undefined;
  let ended: SecretSourceSessionFailure | "ended" | undefined;
  let running: Promise<unknown> = Promise.resolve();

  const fail = (
    failure: SecretSourceSessionFailure
  ): SecretSourceSessionResult => {
    values.clear();
    ended = failure;
    return { ok: false, failure };
  };

  /** The refusal for a session that has failed, ended or been cancelled. */
  const alreadyOver = (first: string): SecretSourceSessionResult | null => {
    if (ended === "ended") {
      return { ok: false, failure: { reference: first, code: "failed" } };
    }
    if (ended !== undefined) {
      return { ok: false, failure: ended };
    }
    if (opts.signal?.aborted) {
      // Cancelled: nothing is handed out, values already held included.
      return fail({ reference: first, code: "failed" });
    }
    return null;
  };

  /** Checks made on the whole request before any provider runs. */
  const admit = (
    fresh: readonly string[]
  ): SecretSourceSessionFailure | null => {
    if (values.size + fresh.length > limits.maxReferences) {
      return { reference: fresh[0] ?? "", code: "too_many" };
    }
    for (const reference of fresh) {
      const provider = secretSourceProviderFor(reference, opts.providers);
      if (provider === null) {
        return { reference, code: "unknown_provider" };
      }
      let reason: string | null;
      try {
        reason = provider.validate(reference);
      } catch {
        // A provider's exception text is never kept.
        reason = "refused";
      }
      if (reason !== null) {
        return { reference, code: "failed" };
      }
    }
    return null;
  };

  /**
   * One reference, under a deadline this session enforces itself: the
   * smaller of the per-reference time and what is left of the total. At the
   * deadline the provider is told to stop and is no longer waited for, and a
   * result that arrives late is not accepted.
   */
  const resolveOne = async (
    reference: string
  ): Promise<SecretSourceResolved> => {
    startedAt ??= performance.now();
    const remaining = limits.totalMs - (performance.now() - startedAt);
    if (remaining <= 0) {
      return { ok: false, code: "timeout" };
    }
    const provider = secretSourceProviderFor(reference, opts.providers);
    if (provider === null || opts.signal?.aborted) {
      return { ok: false, code: "failed" };
    }
    const allowed = Math.min(limits.perReferenceMs, remaining);
    const deadline = performance.now() + allowed;
    // Aborted by the command's own signal or at the deadline, so a provider
    // that is still looking for its program can start nothing afterwards.
    const giveUp = new AbortController();
    const onCancel = (): void => giveUp.abort();
    opts.signal?.addEventListener("abort", onCancel, { once: true });
    let timer: ReturnType<typeof setTimeout> | undefined;
    let timedOut = false;
    const expired = new Promise<SecretSourceResolved>((settle) => {
      timer = setTimeout(() => {
        timedOut = true;
        giveUp.abort();
        settle({ ok: false, code: "timeout" });
      }, allowed);
    });
    // Inside an async function, so a provider that throws before it returns
    // a promise is caught the same way as one whose promise rejects.
    const attempt = (async () =>
      await provider.resolve(reference, {
        deadline,
        signal: giveUp.signal,
        forbiddenRoots: opts.forbiddenRoots,
        env: opts.env,
      }))()
      // A provider's exception text is never kept.
      .catch((): SecretSourceResolved => ({ ok: false, code: "failed" }));
    try {
      const resolved = await Promise.race([attempt, expired]);
      if (timedOut) {
        // The answer is already decided. Still wait, for a bounded time, for
        // the provider to finish ending its program, so the command cannot
        // carry on or exit while that program is alive.
        await Promise.race([attempt, Bun.sleep(CLEANUP_WAIT_MS)]);
        return { ok: false, code: "timeout" };
      }
      if (opts.signal?.aborted) {
        return { ok: false, code: "failed" };
      }
      if (resolved.ok && performance.now() > deadline) {
        return { ok: false, code: "timeout" };
      }
      return resolved;
    } finally {
      clearTimeout(timer);
      opts.signal?.removeEventListener("abort", onCancel);
      giveUp.abort();
    }
  };

  const resolveInOrder = async (
    references: readonly string[]
  ): Promise<SecretSourceSessionResult> => {
    const distinct = [...new Set(references)];
    const over = alreadyOver(distinct[0] ?? "");
    if (over !== null) {
      return over;
    }
    const fresh = distinct.filter((reference) => !values.has(reference));
    const refused = admit(fresh);
    if (refused !== null) {
      return fail(refused);
    }
    for (const reference of fresh) {
      const resolved = await resolveOne(reference);
      if (!resolved.ok) {
        return fail({ reference, code: resolved.code });
      }
      if (ended !== undefined) {
        // Ended while this reference was being resolved: keep nothing.
        return { ok: false, failure: { reference, code: "failed" } };
      }
      values.set(reference, resolved.value);
    }
    if (opts.signal?.aborted) {
      return fail({ reference: distinct[0] ?? "", code: "failed" });
    }
    return {
      ok: true,
      values: new Map(
        distinct.map((reference) => [reference, values.get(reference) ?? ""])
      ),
    };
  };

  return {
    resolve(references) {
      // Calls queue behind each other, so two consumers never run two
      // provider programs at once.
      const next = running.then(() => resolveInOrder(references));
      running = next.catch(() => undefined);
      return next;
    },
    end() {
      values.clear();
      ended ??= "ended";
    },
  };
}

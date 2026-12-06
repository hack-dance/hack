import { chmod, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

/**
 * The `docker` executable of a native Compose storage fixture.
 *
 * The CLI starts `docker` once for each engine read. One storage proof makes
 * about 200 of them and one `up` about 900, so a command test file starts it
 * thousands of times. Each start forwards its arguments to the fixture's
 * loopback server, which runs the fake Docker handlers in the test process.
 *
 * Two clients do that. They send the same request and treat the reply the
 * same way:
 *
 * - `native-compose-storage-docker-client.c`, compiled for the fixture when
 *   the host can build and run it. One process for each call.
 * - {@link storageDockerShellClient}, a `/bin/sh` script that runs `curl`. Two
 *   processes for each call, and on a Mac `/bin/sh` starts bash first. A
 *   fixture falls back to it, with one line in the test output, when the host
 *   has no C compiler, the compile fails or the compiled client does not run.
 *
 * Behind the `sh -c 'ulimit -f 8; exec "$@"'` wrapper the CLI starts Docker
 * with, one call took 19.4 ms with the shell client and 6.8 ms compiled on an
 * Apple Silicon Mac, and 8.3 ms against 1.5 ms on Linux x86_64 (HACK-3033).
 * `tests/native-compose-storage-docker-client.test.ts` holds the two clients
 * to the same behavior, and fails a GitHub Actions run (`GITHUB_ACTIONS=true`)
 * that would use the shell client.
 *
 * Storage tests of both hosted pools import this module through the fixture.
 * Keep the words of `PLATFORM_SENSITIVE_SOURCE` (scripts/test-shard-plan.ts)
 * out of it, or each of them moves to the hosted Mac pool.
 */
export type StorageDockerClientKind = "compiled" | "shell";

/** The compiler that builds a client this host runs, or why there is none. */
export type StorageDockerCompiledClient =
  | { readonly compiler: string }
  | { readonly unavailable: string };

const SOURCE = join(import.meta.dir, "native-compose-storage-docker-client.c");

/** One small C file or one client call; longer means a stalled host. */
const CHILD_TIMEOUT_MS = 60_000;

/** The wrapper the CLI starts storage Docker commands with. */
const CLI_WRAPPER = ["/bin/sh", "-c", 'ulimit -f 8; exec "$@"', "sh"] as const;

const PROBE_EXIT_CODE = 7;
const PROBE_OUTPUT = "probe\n";
const PROBE_ARGS = ["probe", "a b"] as const;

/** The compiler gets its search path and a temp directory, nothing else. */
function compilerEnv(): Record<string, string> {
  return { PATH: process.env.PATH ?? "/usr/bin:/bin", TMPDIR: tmpdir() };
}

/** Exit code and output of `command`; a null code means it did not start. */
async function run(opts: {
  readonly command: readonly string[];
  readonly env: Record<string, string>;
}): Promise<{ readonly code: number | null; readonly stdout: string }> {
  try {
    const child = Bun.spawn([...opts.command], {
      stdin: "ignore",
      stdout: "pipe",
      stderr: "ignore",
      env: opts.env,
      timeout: CHILD_TIMEOUT_MS,
    });
    const [stdout, code] = await Promise.all([
      new Response(child.stdout).text(),
      child.exited,
    ]);
    return { code, stdout };
  } catch {
    return { code: null, stdout: "" };
  }
}

/**
 * Compile the client for the fixture server on loopback `port` into `file`.
 * The flags are the same on every host. Returns the compiler's exit code,
 * null when it did not start.
 */
export async function compileStorageDockerClient(opts: {
  readonly compiler: string;
  readonly file: string;
  readonly port: number;
}): Promise<number | null> {
  const { code } = await run({
    command: [
      opts.compiler,
      "-O1",
      `-DFAKE_DOCKER_PORT=${opts.port}`,
      "-o",
      opts.file,
      SOURCE,
    ],
    env: compilerEnv(),
  });
  return code;
}

/**
 * Build the client with `compiler` for a throwaway server and run it once
 * behind the CLI's wrapper. A compiler that fails, or a client that does not
 * start or does not relay the call, makes the client unavailable.
 */
export async function probeStorageDockerCompiledClient(opts: {
  readonly compiler: string;
}): Promise<StorageDockerCompiledClient> {
  const directory = await mkdtemp(join(tmpdir(), "hack-storage-docker-probe-"));
  const seen: string[][] = [];
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      seen.push(new URLSearchParams(await request.text()).getAll("arg"));
      return new Response(PROBE_OUTPUT, { status: 400 + PROBE_EXIT_CODE });
    },
  });
  try {
    const file = join(directory, "docker");
    const built = await compileStorageDockerClient({
      compiler: opts.compiler,
      file,
      port: Number(server.url.port),
    });
    if (built !== 0) {
      return { unavailable: `the C compiler exited ${built}` };
    }
    const ran = await run({
      command: [...CLI_WRAPPER, file, ...PROBE_ARGS],
      env: { PATH: "/usr/bin:/bin" },
    });
    const relayed =
      ran.code === PROBE_EXIT_CODE &&
      ran.stdout === PROBE_OUTPUT &&
      JSON.stringify(seen) === JSON.stringify([PROBE_ARGS]);
    return relayed
      ? { compiler: opts.compiler }
      : { unavailable: `the compiled client did not run (exit ${ran.code})` };
  } finally {
    await server.stop(true);
    await rm(directory, { recursive: true, force: true });
  }
}

async function findCompiledClient(): Promise<StorageDockerCompiledClient> {
  const env = compilerEnv();
  const compiler = Bun.which("cc", { PATH: env.PATH });
  if (compiler === null) {
    return { unavailable: "no C compiler on PATH" };
  }
  // On a Mac `cc` exists without the developer tools: it opens an install
  // prompt and compiles nothing. `xcode-select` says whether they are there.
  const select = Bun.which("xcode-select", { PATH: env.PATH });
  if (select !== null) {
    const tools = await run({ command: [select, "--print-path"], env });
    if (tools.code !== 0) {
      return { unavailable: "the developer tools are not installed" };
    }
  }
  return probeStorageDockerCompiledClient({ compiler });
}

let compiledClient: Promise<StorageDockerCompiledClient> | undefined;

/** Whether this host builds and runs the client. Decided once in a process. */
export function storageDockerCompiledClient(): Promise<StorageDockerCompiledClient> {
  compiledClient ??= findCompiledClient();
  return compiledClient;
}

const notedReasons = new Set<string>();

/** Say once for each reason, in the test output, why fixtures run slower. */
function noteShellClient(reason: string): void {
  if (notedReasons.has(reason)) {
    return;
  }
  notedReasons.add(reason);
  console.warn(`storage fixture: using the shell Docker client (${reason})`);
}

/**
 * The fallback client. It keeps a real executable and its inherited file
 * descriptors at the CLI boundary. The server replies with HTTP status 400 +
 * the fake Docker exit code. Curl appends the three status digits to the
 * body, preserving trailing newlines in the shell capture. Strip those digits
 * before writing the original body.
 */
export function storageDockerShellClient(url: string): string {
  return `#!/bin/sh
read_stdin=
if [ "$1" = start ]; then
  read_stdin=1
fi
count=$#
while [ "$count" -gt 0 ]; do
  arg=$1
  shift
  set -- "$@" --data-urlencode "arg=$arg"
  count=$((count - 1))
done
if [ -n "$read_stdin" ]; then
  set -- "$@" --data-urlencode 'stdin@-'
fi
response=$(/usr/bin/curl -q --noproxy '*' --silent --show-error \
  --write-out '%{http_code}' --request POST "$@" ${url}) || exit 98
body=\${response%???}
status=\${response#"$body"}
case "$status" in
  4[0-9][0-9]) ;;
  *) exit 98 ;;
esac
printf '%s' "$body" || exit 98
exit "$((status - 400))"
`;
}

/**
 * Write the fixture's `docker` executable for the loopback server at `url`:
 * the compiled client when the host builds and runs it, the shell client
 * otherwise. A fallback never fails the fixture; it prints its reason once.
 */
export async function writeStorageDockerClient(opts: {
  readonly file: string;
  readonly url: URL;
  /** Test seam: defaults to {@link storageDockerCompiledClient}. */
  readonly compiled?: StorageDockerCompiledClient;
}): Promise<StorageDockerClientKind> {
  const compiled = opts.compiled ?? (await storageDockerCompiledClient());
  let fallback = "unavailable" in compiled ? compiled.unavailable : null;
  if ("compiler" in compiled) {
    const built = await compileStorageDockerClient({
      compiler: compiled.compiler,
      file: opts.file,
      port: Number(opts.url.port),
    });
    if (built !== 0) {
      fallback = `the C compiler exited ${built} for a fixture`;
    }
  }
  if (fallback !== null) {
    noteShellClient(fallback);
    await Bun.write(opts.file, storageDockerShellClient(opts.url.href));
  }
  await chmod(opts.file, 0o700);
  return fallback === null ? "compiled" : "shell";
}

import {
  afterAll,
  beforeAll,
  expect,
  setDefaultTimeout,
  spyOn,
  test,
} from "bun:test";
import { chmod, mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  compileStorageDockerClient,
  probeStorageDockerCompiledClient,
  storageDockerCompiledClient,
  storageDockerShellClient,
  writeStorageDockerClient,
} from "./helpers/native-compose-storage-docker-client.ts";

/**
 * The storage fixture's two `docker` clients (HACK-3033): the compiled one
 * must send what the shell one sends and replay the reply the same way, so a
 * storage command test proves the same thing with either. A host that cannot
 * build or run the compiled client keeps the shell client and says so once;
 * a GitHub Actions run must not be such a host.
 */

// Each case starts one or two small processes; a loaded host can take seconds.
setDefaultTimeout(60_000);

type Seen = { readonly args: string[]; readonly stdin: string | null };

/** More than the compiled client's 64 KiB read buffer: several reads. */
const LARGE_OUTPUT = `${"x".repeat(70_000)}\n`;
const LONG_INPUT = "é✓ & = % + ' \"\n".repeat(4000);

const hostClient = await storageDockerCompiledClient();
const hasCompiler = "compiler" in hostClient;
const seen: Seen[] = [];
let directory = "";
let shell = "";
let compiled = "";
let server: ReturnType<typeof Bun.serve> | undefined;
let serverUrl = new URL("http://127.0.0.1");

/** Replies as the fixture server does: status 400 + code, output as the body. */
async function reply(request: Request): Promise<Response> {
  const form = new URLSearchParams(await request.text());
  const args = form.getAll("arg");
  seen.push({ args, stdin: form.get("stdin") });
  if (args[0] === "not-a-fixture-status") {
    return new Response("ignored", { status: 200 });
  }
  if (args[0] === "large-output") {
    return new Response(LARGE_OUTPUT, { status: 400 });
  }
  const code = Number(args[0] === "exit" ? args[1] : 0);
  const output = args[0] === "exit" ? (args[2] ?? "") : `${args.length}\n`;
  return new Response(output, { status: 400 + code });
}

beforeAll(async () => {
  directory = await mkdtemp(join(tmpdir(), "hack-storage-docker-client-"));
  server = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: reply });
  serverUrl = server.url;
  shell = join(directory, "docker-shell");
  await Bun.write(shell, storageDockerShellClient(serverUrl.href));
  await chmod(shell, 0o700);
  compiled = join(directory, "docker-compiled");
  if ("compiler" in hostClient) {
    const built = await compileStorageDockerClient({
      compiler: hostClient.compiler,
      file: compiled,
      port: Number(serverUrl.port),
    });
    expect(built).toBe(0);
  }
});

afterAll(async () => {
  await server?.stop(true);
  await rm(directory, { recursive: true, force: true });
});

async function run(opts: {
  readonly client: string;
  readonly args: readonly string[];
  readonly stdin?: string;
}) {
  seen.length = 0;
  const child = Bun.spawn([opts.client, ...opts.args], {
    stdin: opts.stdin === undefined ? "ignore" : new Blob([opts.stdin]),
    stdout: "pipe",
    stderr: "pipe",
    env: { PATH: "/usr/bin:/bin" },
    timeout: 30_000,
  });
  const [stdout, code] = await Promise.all([
    new Response(child.stdout).text(),
    child.exited,
  ]);
  return { stdout, code, seen: seen.map((row) => ({ ...row })) };
}

const CASES: readonly {
  readonly name: string;
  readonly args: readonly string[];
  readonly stdin?: string;
  readonly expected: {
    readonly stdout: string;
    readonly code: number;
    readonly stdin: string | null;
  };
}[] = [
  {
    name: "a Docker read with a format template",
    args: ["volume", "ls", "--format", '{"name":{{json .Name}}}'],
    expected: { stdout: "4\n", code: 0, stdin: null },
  },
  {
    name: "arguments with reserved, empty and non-ASCII text",
    args: [
      "a b",
      "c=d&e",
      "100%",
      "é✓",
      "",
      "line\nbreak",
      "'q'\"q\"",
      "+~-._",
    ],
    expected: { stdout: "8\n", code: 0, stdin: null },
  },
  {
    name: "no arguments",
    args: [],
    expected: { stdout: "0\n", code: 0, stdin: null },
  },
  {
    name: "start forwards standard input unchanged",
    args: ["start", "-ai", "helper"],
    stdin: '{"request":1}\n\n',
    expected: { stdout: "3\n", code: 0, stdin: '{"request":1}\n\n' },
  },
  {
    name: "start forwards a long standard input",
    args: ["start", "-ai", "helper"],
    stdin: LONG_INPUT,
    expected: { stdout: "3\n", code: 0, stdin: LONG_INPUT },
  },
  {
    name: "start with empty standard input sends no stdin field",
    args: ["start"],
    stdin: "",
    expected: { stdout: "1\n", code: 0, stdin: null },
  },
  {
    name: "another command leaves standard input unread",
    args: ["create", "--interactive"],
    stdin: "not sent",
    expected: { stdout: "2\n", code: 0, stdin: null },
  },
  {
    name: "a failing command keeps its exit code and output",
    args: ["exit", "1", "no such volume\n"],
    expected: { stdout: "no such volume\n", code: 1, stdin: null },
  },
  {
    name: "the highest fixture exit code",
    args: ["exit", "99"],
    expected: { stdout: "", code: 99, stdin: null },
  },
  {
    name: "output that ends in several newlines",
    args: ["exit", "0", "row\n\n\n"],
    expected: { stdout: "row\n\n\n", code: 0, stdin: null },
  },
  {
    name: "output with no final newline",
    args: ["exit", "7", "  spaced  "],
    expected: { stdout: "  spaced  ", code: 7, stdin: null },
  },
];

function expectCase(
  result: Awaited<ReturnType<typeof run>>,
  entry: (typeof CASES)[number]
): void {
  expect(result.code).toBe(entry.expected.code);
  expect(result.stdout).toBe(entry.expected.stdout);
  expect(result.seen).toEqual([
    { args: [...entry.args], stdin: entry.expected.stdin },
  ]);
}

test.each(CASES)("shell client: $name", async (entry) => {
  expectCase(
    await run({ client: shell, args: entry.args, stdin: entry.stdin }),
    entry
  );
});

test.skipIf(!hasCompiler).each(CASES)(
  "compiled client: $name",
  async (entry) => {
    expectCase(
      await run({ client: compiled, args: entry.args, stdin: entry.stdin }),
      entry
    );
  }
);

// Compiled client only: the shell client strips the status digits with a
// prefix match that takes seconds on a body this size, and no fixture reply
// comes near it.
test.skipIf(!hasCompiler)(
  "compiled client: output larger than one socket read",
  async () => {
    const result = await run({ client: compiled, args: ["large-output"] });
    expect(result.code).toBe(0);
    expect(result.stdout).toBe(LARGE_OUTPUT);
  }
);

// Hosted runs must not go back to the slow client without a red check. The
// hosted images carry a C compiler; `GITHUB_ACTIONS` is the flag CI sets.
test.skipIf(process.env.GITHUB_ACTIONS !== "true")(
  "a GitHub Actions run builds and runs the compiled client",
  () => {
    expect(hostClient).toEqual({ compiler: expect.any(String) });
  }
);

/** A stand-in compiler: a shell script that runs `body` with `$out` set. */
async function fakeCompiler(name: string, body: string): Promise<string> {
  const file = join(directory, name);
  await Bun.write(
    file,
    `#!/bin/sh
out=
while [ "$#" -gt 0 ]; do
  if [ "$1" = -o ]; then
    out=$2
  fi
  shift
done
${body}
`
  );
  await chmod(file, 0o700);
  return file;
}

test("a compiler that fails leaves the shell client and says so once", async () => {
  const compiler = await fakeCompiler("cc-fails", "exit 1");
  expect(await probeStorageDockerCompiledClient({ compiler })).toEqual({
    unavailable: "the C compiler exited 1",
  });

  const warn = spyOn(console, "warn").mockImplementation(() => undefined);
  try {
    for (const name of ["docker-fallback-1", "docker-fallback-2"]) {
      const file = join(directory, name);
      const kind = await writeStorageDockerClient({
        file,
        url: serverUrl,
        compiled: { compiler },
      });
      expect(kind).toBe("shell");
      const result = await run({ client: file, args: ["exit", "4", "kept\n"] });
      expect(result).toMatchObject({ stdout: "kept\n", code: 4 });
    }
    expect(warn.mock.calls).toEqual([
      [
        "storage fixture: using the shell Docker client (the C compiler exited 1 for a fixture)",
      ],
    ]);
  } finally {
    warn.mockRestore();
  }
});

test("a compiled client that does not run leaves the shell client", async () => {
  const compiler = await fakeCompiler(
    "cc-builds-a-dud",
    `printf '#!/bin/sh\\nexit 3\\n' > "$out" && chmod 700 "$out"`
  );
  const probed = await probeStorageDockerCompiledClient({ compiler });
  expect(probed).toEqual({
    unavailable: "the compiled client did not run (exit 3)",
  });

  const warn = spyOn(console, "warn").mockImplementation(() => undefined);
  try {
    const file = join(directory, "docker-dud-fallback");
    const kind = await writeStorageDockerClient({
      file,
      url: serverUrl,
      compiled: probed,
    });
    expect(kind).toBe("shell");
    const result = await run({ client: file, args: ["exit", "5", "kept\n"] });
    expect(result).toMatchObject({ stdout: "kept\n", code: 5 });
    expect(warn.mock.calls).toEqual([
      [
        "storage fixture: using the shell Docker client (the compiled client did not run (exit 3))",
      ],
    ]);
  } finally {
    warn.mockRestore();
  }
});

test("shell client exits 98 for a reply outside the fixture's status range", async () => {
  const result = await run({ client: shell, args: ["not-a-fixture-status"] });
  expect(result).toMatchObject({ stdout: "", code: 98 });
});

test.skipIf(!hasCompiler)(
  "compiled client exits 98 for a reply outside the fixture's status range",
  async () => {
    const result = await run({
      client: compiled,
      args: ["not-a-fixture-status"],
    });
    expect(result).toMatchObject({ stdout: "", code: 98 });
  }
);

test("both clients exit 98 when the fixture server is gone", async () => {
  const gone = Bun.serve({ hostname: "127.0.0.1", port: 0, fetch: reply });
  const url = gone.url;
  const file = join(directory, "docker-gone");
  const kind = await writeStorageDockerClient({ file, url });
  expect(kind).toBe(hasCompiler ? "compiled" : "shell");
  const goneShell = join(directory, "docker-gone-shell");
  await Bun.write(goneShell, storageDockerShellClient(url.href));
  await chmod(goneShell, 0o700);

  const live = await run({ client: file, args: ["exit", "3", "live\n"] });
  expect(live).toMatchObject({ stdout: "live\n", code: 3 });

  await gone.stop(true);
  for (const client of [file, goneShell]) {
    const result = await run({ client, args: ["volume", "ls"] });
    expect(result).toEqual({ stdout: "", code: 98, seen: [] });
  }
});

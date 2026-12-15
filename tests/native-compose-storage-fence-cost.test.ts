import { afterEach, test as bunTest, expect } from "bun:test";
import { createHash } from "node:crypto";
import { mkdir, writeFile } from "node:fs/promises";
import { createServer, type Server } from "node:http";
import type { Socket } from "node:net";
import { join } from "node:path";
import { openNativeComposeGenerationStore } from "../src/lib/native-compose-generation.ts";
import { fixture, invoke } from "./helpers/native-compose-command.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const storage = { data: { kind: "persistent", scope: "worktree" } } as const;
const IDENTITY = JSON.stringify(["info", "--format", "{{json .ID}}"]);
// Every storage target observation lists volumes exactly twice (open and close).
const OBSERVATION = JSON.stringify([
  "volume",
  "ls",
  "--format",
  "{{json .Name}}",
]);
// Per storage proof (root, verify, root-after carriers) on this synthetic engine.
// Before X03: 86 engine-ID fences and 21 target observations per proof.
const PROOF_FENCES = 81;
const PROOF_OBSERVATIONS = 20;
// The command's saved file-engine observation reads the ID twice, unchanged.
const FILE_ENGINE_FENCES = 2;
// Command identity is independent of the storage proofs. Exec checks at
// selection and dispatch. Up checks at selection, intent, effect entry,
// workload dispatch, readiness and receipt finalization.
const EXEC_ENGINE_FENCES = 2;
const UP_ENGINE_FENCES = 6;
// This cost experiment runs thousands of real CLI subprocesses, including its
// safety counterexamples. Host load can exhaust the production proof budget
// before any cost assertion. Keep it explicit rather than counting a timeout
// as a cost regression or relaxing the production storage checks. The small
// request-log regression below always runs, including in the combined suite.
const test = bunTest.skipIf(process.env.HACK_TEST_STORAGE_FENCE_COST !== "1");

const servers: Server[] = [];
const peers = new Set<Socket>();
afterEach(async () => {
  for (const peer of peers) {
    peer.destroy();
  }
  peers.clear();
  for (const server of servers.splice(0)) {
    await new Promise<void>((resolve) => server.close(() => resolve()));
  }
});
/**
 * A real Unix `GET /info` endpoint for the same engine the synthetic CLI reports,
 * selected by an explicit DOCKER_HOST or, with `context`, by the client config's
 * currentContext naming a context store entry for that socket.
 */
async function engine(
  root: string,
  id: (request: number) => string | null = () => "fixture-engine",
  selection: "host" | "context" = "host"
) {
  const socket = join(root, `${selection}-engine.sock`);
  const client = join(root, `${selection}-client`);
  await mkdir(client, { mode: 0o700 });
  await writeFile(
    join(client, "config.json"),
    selection === "host"
      ? "{}\n"
      : `${JSON.stringify({ currentContext: "fixture-context" })}\n`,
    { mode: 0o600 }
  );
  if (selection === "context") {
    const meta = join(
      client,
      "contexts",
      "meta",
      createHash("sha256").update("fixture-context").digest("hex")
    );
    await mkdir(meta, { recursive: true, mode: 0o755 });
    await writeFile(
      join(meta, "meta.json"),
      JSON.stringify({
        Name: "fixture-context",
        Metadata: {},
        Endpoints: {
          docker: { Host: `unix://${socket}`, SkipTLSVerify: false },
        },
      }),
      { mode: 0o644 }
    );
  }
  let served = 0;
  const server = createServer((req, res) => {
    const request = served++;
    if (req.method !== "GET" || req.url !== "/info") {
      res.statusCode = 404;
      res.end();
      return;
    }
    const value = id(request);
    if (value === null) {
      res.statusCode = 503;
      res.end();
      return;
    }
    res.end(JSON.stringify({ ID: value }));
  });
  server.on("connection", (peer) => peers.add(peer));
  servers.push(server);
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(socket, resolve);
  });
  const env: Readonly<Record<string, string>> =
    selection === "host"
      ? { DOCKER_HOST: `unix://${socket}`, DOCKER_CONFIG: client }
      : { DOCKER_CONFIG: client };
  return { env, served: () => served };
}
async function lines(root: string, name: string): Promise<string[]> {
  const file = Bun.file(join(root, name));
  return (await file.exists())
    ? (await file.text()).trim().split("\n").filter(Boolean)
    : [];
}
async function counted(
  root: string,
  args: readonly string[],
  selected?: Awaited<ReturnType<typeof engine>>
) {
  const before = (await lines(root, "requests")).length;
  const direct = selected?.served() ?? 0;
  const result = await invoke(
    root,
    [...args],
    30_000,
    120_000,
    selected?.env ?? {}
  );
  const calls = (await lines(root, "requests")).slice(before);
  return {
    code: result.code,
    cli: calls.filter((line) => line === IDENTITY).length,
    direct: (selected?.served() ?? 0) - direct,
    observations: calls.filter((line) => line === OBSERVATION).length / 2,
  };
}
async function saved(root: string) {
  const store = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance: null,
    mode: "saved",
  });
  try {
    return await store.loadCurrent();
  } finally {
    await store.close();
  }
}
async function enrolled(
  selection?: "host" | "context",
  id?: (request: number) => string | null
) {
  const root = await fixture("", false, { storage, noHooks: true });
  // Bind from the first command. Changing client selection after enrollment
  // would exercise a refusal instead of measuring the intended transport.
  const selected = selection ? await engine(root, id, selection) : undefined;
  const result = await invoke(root, undefined, 30_000, 120_000, selected?.env);
  expect(result.code, `${result.stdout}\n${result.stderr}`).toBe(0);
  return { root, selected };
}

bunTest(
  "fixture request logging outgrows the storage child's per-file quota",
  async () => {
    const root = await fixture("", false, { storage, noHooks: true });
    const prefix = "[]\n".repeat(3000);
    await writeFile(join(root, "requests"), prefix);
    const child = Bun.spawn(
      [
        "/bin/sh",
        "-c",
        'ulimit -f 8; exec "$@"',
        "fixture-quota",
        join(root, "docker"),
        "info",
        "--format",
        "{{json .ID}}",
      ],
      {
        cwd: root,
        env: privateCliEnv({ root }),
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
        timeout: 10_000,
      }
    );
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    expect(code, stderr).toBe(0);
    expect(stdout.trim()).toBe(JSON.stringify("fixture-engine"));
    expect(await Bun.file(join(root, "requests")).text()).toBe(
      `${prefix}${IDENTITY}\n`
    );
  },
  20_000
);

test("storage fence count per command: every proof kept and command identity checked", async () => {
  const { root } = await enrolled();
  // CLI transport (the isolated client selects a context with no store entry):
  // every fence is a `docker info`.
  expect(await counted(root, ["exec", "web", "--", "true"])).toEqual({
    code: 0,
    cli: FILE_ENGINE_FENCES + EXEC_ENGINE_FENCES + 2 * PROOF_FENCES,
    direct: 0,
    observations: 2 * PROOF_OBSERVATIONS,
  });
  // Warm up proves four times: opening, prepublication, effect-entry (reused
  // by the enrollment tail and first guard) and one post-workload finalization.
  // A reused proof makes no engine fence or target observation.
  expect(await counted(root, ["up", "--detach", "--json"])).toEqual({
    code: 0,
    cli: FILE_ENGINE_FENCES + UP_ENGINE_FENCES + 4 * PROOF_FENCES,
    direct: 0,
    observations: 4 * PROOF_OBSERVATIONS,
  });
}, 390_000);

test("one CLI admission for the command and every storage proof on a Unix host", async () => {
  // The first command fence is a CLI read compared with one direct read.
  const { root, selected } = await enrolled("host");
  expect(await counted(root, ["exec", "web", "--", "true"], selected)).toEqual({
    code: 0,
    cli: FILE_ENGINE_FENCES + 1,
    direct: EXEC_ENGINE_FENCES + 2 * PROOF_FENCES,
    observations: 2 * PROOF_OBSERVATIONS,
  });
  expect(await counted(root, ["up", "--detach", "--json"], selected)).toEqual({
    code: 0,
    cli: FILE_ENGINE_FENCES + 1,
    direct: UP_ENGINE_FENCES + 4 * PROOF_FENCES,
    observations: 4 * PROOF_OBSERVATIONS,
  });
}, 390_000);

test("the configured Unix context has the same admission cost as an explicit host", async () => {
  const { root, selected: contextual } = await enrolled("context");
  expect(
    await counted(root, ["exec", "web", "--", "true"], contextual)
  ).toEqual({
    code: 0,
    cli: FILE_ENGINE_FENCES + 1,
    direct: EXEC_ENGINE_FENCES + 2 * PROOF_FENCES,
    observations: 2 * PROOF_OBSERVATIONS,
  });
}, 390_000);

test("an unavailable direct read keeps every CLI fence, but a different daemon stops before storage", async () => {
  let available = false;
  const { root, selected } = await enrolled("host", () =>
    available ? "other-engine" : null
  );
  expect(await counted(root, ["exec", "web", "--", "true"], selected)).toEqual({
    code: 0,
    cli: FILE_ENGINE_FENCES + EXEC_ENGINE_FENCES + 2 * PROOF_FENCES,
    direct: 1,
    observations: 2 * PROOF_OBSERVATIONS,
  });
  // Same endpoint and CLI. A valid conflicting ID cannot be ignored as if
  // the optional transport were still unavailable.
  available = true;
  const before = (await lines(root, "requests")).length;
  expect(await counted(root, ["exec", "web", "--", "true"], selected)).toEqual({
    code: 1,
    cli: 1,
    direct: 1,
    observations: 0,
  });
  expect((await lines(root, "requests")).slice(before)).toEqual([IDENTITY]);
}, 390_000);

test("a changed daemon ID between two admitted fences refuses before the workload", async () => {
  let replacing = false;
  let reads = 0;
  const { root, selected } = await enrolled("host", () =>
    replacing && reads++ > 0 ? "replacement-engine" : "fixture-engine"
  );
  const before = await saved(root);
  const carriers = await Bun.file(join(root, "carriers")).text();
  const operations = (await lines(root, "storage-operations")).length;
  // Admission reads the original ID; every later fence sees another engine.
  replacing = true;
  const requestsBefore = (await lines(root, "requests")).length;
  const result = await counted(root, ["up", "--detach", "--json"], selected);
  expect(result.code).toBe(1);
  // The admission and the next fence: the opening target observation refuses.
  expect(result.direct).toBe(2);
  const calls = (await lines(root, "requests")).slice(requestsBefore);
  expect(
    calls.some((line) => {
      const args: string[] = JSON.parse(line);
      return (
        args[0] === "compose" ||
        args[0] === "create" ||
        args[0] === "start" ||
        args[0] === "rm"
      );
    })
  ).toBe(false);
  expect((await lines(root, "storage-operations")).length).toBe(operations);
  expect(await Bun.file(join(root, "carriers")).text()).toBe(carriers);
  const after = await saved(root);
  expect(after.storageWitnesses).toEqual(before.storageWitnesses);
  expect(after.storageWitnessesPending).toBe(false);
  expect(after.pending).toBeNull();
}, 390_000);

test("a target change after the verify carrier's closing observation is still detected", async () => {
  const { root } = await enrolled();
  const events = (await lines(root, "storage-events")).length;
  // Change the selected volume right after the verify carrier's own closing
  // observation, where the witness's former duplicate re-observation stood.
  await writeFile(join(root, "fault-after-verify-close"), "0");
  const requestsBefore = (await lines(root, "requests")).length;
  const result = await counted(root, ["exec", "web", "--", "true"]);
  expect(await Bun.file(join(root, "fault-target-changed")).exists()).toBe(
    true
  );
  expect(result.code).not.toBe(0);
  // The carrier's closing observation (two listings, the change after the
  // second) completed; a later complete observation saw the change and refused.
  const calls = (await lines(root, "requests")).slice(requestsBefore);
  const removed = calls.findLastIndex(
    (line) => (JSON.parse(line) as string[])[0] === "rm"
  );
  expect(
    calls.slice(removed).filter((line) => line === OBSERVATION)
  ).toHaveLength(4);
  // The opening proof refused: no workload exec and no later proof ran.
  const after = (await lines(root, "storage-events")).slice(events);
  expect(after).not.toContain("exec");
  expect(after).toEqual(["root", "verify"]);
}, 390_000);

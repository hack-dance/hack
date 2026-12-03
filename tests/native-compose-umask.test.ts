import { afterEach, beforeEach, expect, test } from "bun:test";
import { chmod, mkdir, mkdtemp, realpath, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  type NativeComposeGenerationStore,
  openNativeComposeGenerationStore,
} from "../src/lib/native-compose-generation.ts";
import {
  NativeComposeDirectoryModeError,
  NativeComposeGenerationError,
} from "../src/lib/native-compose-private-state.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

// HACK-2857: a default Ubuntu umask (002) makes new project folders 775.
let savedUmask = 0;
const roots: string[] = [];
const stores: NativeComposeGenerationStore[] = [];

beforeEach(() => {
  savedUmask = process.umask(0o002);
});

afterEach(async () => {
  await Promise.all(stores.splice(0).map((store) => store.close()));
  process.umask(savedUmask);
  for (const root of roots.splice(0)) {
    await chmod(root, 0o700).catch(() => undefined);
    await rm(root, { recursive: true, force: true });
  }
});

/** A native project created entirely under umask 002, as a user's shell would. */
async function project(): Promise<string> {
  const parent = await realpath(
    await mkdtemp(join(tmpdir(), "native-compose-umask-"))
  );
  roots.push(parent);
  const root = join(parent, "acme-web");
  await mkdir(join(root, ".hack"), { recursive: true });
  await Bun.write(
    join(root, ".hack", "hack.project.json"),
    JSON.stringify({ schema_version: 1, name: "acme-web" })
  );
  return root;
}

async function open(root: string, mode?: "saved") {
  const store = await openNativeComposeGenerationStore({
    projectRoot: root,
    instance: null,
    ...(mode ? { mode } : {}),
  });
  stores.push(store);
  return store;
}

async function modeOf(path: string): Promise<number> {
  return (await stat(path)).mode & 0o777;
}

async function refusal(promise: Promise<unknown>): Promise<Error> {
  try {
    await promise;
  } catch (error: unknown) {
    expect(error).toBeInstanceOf(NativeComposeDirectoryModeError);
    expect(error).toBeInstanceOf(NativeComposeGenerationError);
    return error as Error;
  }
  throw new Error("expected a directory mode refusal");
}

test("group-writable project folders open the store; Hack's own state stays 700", async () => {
  const root = await project();
  expect(await modeOf(root)).toBe(0o775);
  expect(await modeOf(join(root, ".hack"))).toBe(0o775);
  const store = await open(root);
  await store.close();
  stores.length = 0;
  for (const owned of [".hack/.internal", ".hack/.internal/native-compose"]) {
    expect(await modeOf(join(root, owned))).toBe(0o700);
  }
  // Saved-mode reopen (ps/down) and a recheck after reopening also accept 775.
  await open(root, "saved");
});

test("a world-writable project folder still refuses and names the path and fix", async () => {
  const root = await project();
  await chmod(root, 0o777);
  const error = await refusal(open(root));
  expect(error.message).toContain(root);
  expect(error.message).toContain("chmod o-w");
  expect(error.message).toContain("777");
});

test("Hack's own directories keep the strict checks with a named fix", async () => {
  const root = await project();
  await (await open(root)).close();
  stores.length = 0;
  const internal = join(root, ".hack", ".internal");
  await chmod(internal, 0o775);
  const shared = await refusal(open(root, "saved"));
  expect(shared.message).toContain(internal);
  expect(shared.message).toContain("chmod go-w");
  await chmod(internal, 0o700);
  const owned = join(internal, "native-compose");
  await chmod(owned, 0o770);
  const privateRefusal = await refusal(open(root, "saved"));
  expect(privateRefusal.message).toContain(owned);
  expect(privateRefusal.message).toContain("chmod 700");
  await chmod(owned, 0o700);
  await open(root, "saved");
});

test("the printed chmod quotes a path with an apostrophe for the shell", async () => {
  const parent = await realpath(
    await mkdtemp(join(tmpdir(), "native-compose-umask-"))
  );
  roots.push(parent);
  const root = join(parent, "it's acme");
  await mkdir(join(root, ".hack"), { recursive: true });
  await Bun.write(
    join(root, ".hack", "hack.project.json"),
    JSON.stringify({ schema_version: 1, name: "acme-web" })
  );
  await chmod(root, 0o777);
  const error = await refusal(open(root));
  expect(error.message).toContain(
    `chmod o-w '${root.replaceAll("'", "'\\''")}'`
  );
  const command = error.message.slice(
    error.message.indexOf("`") + 1,
    error.message.lastIndexOf("`")
  );
  const run = spawnSyncBounded(["sh", "-c", command]);
  expect(run.exitCode).toBe(0);
  expect((await stat(root)).mode & 0o777).toBe(0o775);
  await open(root);
});

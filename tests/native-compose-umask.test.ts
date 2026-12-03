import { afterEach, beforeEach, expect, test } from "bun:test";
import { chmod, mkdir, mkdtemp, realpath, rm, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { HackCliError } from "../src/lib/cli-result.ts";
import { acquireLegacyComposeAdoptionCheckout } from "../src/lib/native-compose-adoption-checkout.ts";
import {
  inspectLegacyComposeAdoptionSelection,
  LegacyComposeAdoptionSelectionError,
} from "../src/lib/native-compose-adoption-marker.ts";
import {
  type NativeComposeGenerationStore,
  openNativeComposeGenerationStore,
} from "../src/lib/native-compose-generation.ts";
import { tryNativeComposeOpen } from "../src/lib/native-compose-open.ts";
import {
  isDirectoryModeRefusal,
  markDirectoryModeRefusal,
  NativeComposeDirectoryModeError,
  NativeComposeGenerationError,
} from "../src/lib/native-compose-private-state.ts";
import { writePrivateEnvFileIfChanged } from "../src/lib/private-env-file.ts";
import { ensurePrivateDirectory } from "../src/lib/private-file.ts";
import { ensureHackDirGitignore } from "../src/lib/project-env-config.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";
import { restoreEnv } from "./helpers/env.ts";

// HACK-2857: a default Ubuntu umask (002) makes a user's new folders 775.
// Project folders stay strict (no group or world write); every refusal names
// the folder and the command that fixes it, and Hack's own folders are never
// created group-writable.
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
    await rm(root, { recursive: true, force: true });
  }
});

async function parent(): Promise<string> {
  const dir = await realpath(
    await mkdtemp(join(tmpdir(), "native-compose-umask-"))
  );
  roots.push(dir);
  return dir;
}

/** A native project created by the user's shell under umask 002 (775 folders). */
async function project(name = "acme-web"): Promise<string> {
  const root = join(await parent(), name);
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

/** Run the command quoted in a refusal through the shell, as a user would. */
function runPrintedFix(message: string): void {
  const command = message.slice(
    message.indexOf("`") + 1,
    message.lastIndexOf("`")
  );
  const run = spawnSyncBounded(["sh", "-c", command]);
  expect(run.exitCode).toBe(0);
}

test("group-writable project folders are refused with the folder and its fix", async () => {
  const root = await project();
  expect(await modeOf(root)).toBe(0o775);
  const rootRefusal = await refusal(open(root));
  expect(rootRefusal.message).toContain(`Project folder ${root} `);
  expect(rootRefusal.message).toContain("(mode 775)");
  expect(rootRefusal.message).toContain(`chmod go-w ${root}`);
  runPrintedFix(rootRefusal.message);
  expect(await modeOf(root)).toBe(0o755);

  const hackDir = join(root, ".hack");
  const hackRefusal = await refusal(open(root));
  expect(hackRefusal.message).toContain(`Project folder ${hackDir} `);
  runPrintedFix(hackRefusal.message);

  await (await open(root)).close();
  stores.length = 0;
  // Folders Hack creates are owner-only whatever the umask.
  for (const owned of [".hack/.internal", ".hack/.internal/native-compose"]) {
    expect(await modeOf(join(root, owned))).toBe(0o700);
  }
  await open(root, "saved");
});

test("a mode change after the store opened is refused with the same named fix", async () => {
  const root = await project();
  await chmod(root, 0o755);
  await chmod(join(root, ".hack"), 0o755);
  const store = await open(root);
  await chmod(root, 0o775);
  const error = await refusal(store.loadCurrent());
  expect(error.message).toContain(`Project folder ${root} `);
  expect(error.message).toContain("chmod go-w");
});

test("Hack's own directories keep the strict checks with a named fix", async () => {
  const root = await project();
  await chmod(root, 0o755);
  await chmod(join(root, ".hack"), 0o755);
  await (await open(root)).close();
  stores.length = 0;
  const internal = join(root, ".hack", ".internal");
  await chmod(internal, 0o775);
  const shared = await refusal(open(root, "saved"));
  expect(shared.message).toContain(`Hack directory ${internal} `);
  runPrintedFix(shared.message);
  const owned = join(internal, "native-compose");
  await chmod(owned, 0o770);
  const privateRefusal = await refusal(open(root, "saved"));
  expect(privateRefusal.message).toContain(owned);
  expect(privateRefusal.message).toContain("chmod 700");
  runPrintedFix(privateRefusal.message);
  await open(root, "saved");
});

test("the printed fix quotes a folder name with an apostrophe for the shell", async () => {
  const root = await project("it's acme");
  const error = await refusal(open(root));
  expect(error.message).toContain(
    `chmod go-w '${root.replaceAll("'", "'\\''")}'`
  );
  runPrintedFix(error.message);
  expect(await modeOf(root)).toBe(0o755);
});

test("legacy adoption selection keeps the folder and its fix in the refusal", async () => {
  const root = join(await parent(), "acme-web");
  await mkdir(join(root, ".hack", ".internal", "legacy-compose-adoption-v1"), {
    recursive: true,
    mode: 0o700,
  });
  await chmod(root, 0o775);
  try {
    await inspectLegacyComposeAdoptionSelection({ projectRoot: root });
    throw new Error("expected a refusal");
  } catch (error: unknown) {
    expect(error).toBeInstanceOf(LegacyComposeAdoptionSelectionError);
    expect((error as Error).message).toContain(`Project folder ${root} `);
    expect((error as Error).message).toContain("chmod go-w");
  }
});

test("Hack creates .hack without group write under umask 002", async () => {
  const root = join(await parent(), "acme-web");
  await mkdir(root, { mode: 0o755 });
  await ensureHackDirGitignore({ projectDir: join(root, ".hack") });
  expect(await modeOf(join(root, ".hack"))).toBe(0o755);
});

test("a group-writable .git keeps its named fix through the adoption checkout", async () => {
  const root = join(await parent(), "acme-web");
  await mkdir(join(root, ".git"), { recursive: true });
  await chmod(root, 0o755);
  expect(await modeOf(join(root, ".git"))).toBe(0o775);
  try {
    await acquireLegacyComposeAdoptionCheckout({ projectRoot: root });
    throw new Error("expected a refusal");
  } catch (error: unknown) {
    expect(error).toBeInstanceOf(NativeComposeDirectoryModeError);
    expect((error as Error).message).toContain(
      `Project folder ${join(root, ".git")} `
    );
  }
});

test("hack open in saved mode keeps the folder and its fix", async () => {
  const root = await project();
  const saved = process.env.HACK_RUNTIME_BACKEND;
  process.env.HACK_RUNTIME_BACKEND = "compose";
  try {
    await tryNativeComposeOpen({ cwd: root, path: root });
    throw new Error("expected a refusal");
  } catch (error: unknown) {
    expect(error).toBeInstanceOf(HackCliError);
    expect((error as Error).message).toContain(`Project folder ${root} `);
    expect((error as Error).message).toContain("chmod go-w");
  } finally {
    restoreEnv("HACK_RUNTIME_BACKEND", saved);
  }
});

test("wrapper errors marked as mode refusals keep their message", () => {
  const wrapped = markDirectoryModeRefusal(new Error("named fix"));
  expect(isDirectoryModeRefusal(wrapped)).toBe(true);
  expect(isDirectoryModeRefusal(new Error("other"))).toBe(false);
});

test("Hack's lifecycle and env-file paths create .hack and .internal without group write", async () => {
  const root = join(await parent(), "acme-web");
  await mkdir(root, { mode: 0o755 });
  await ensurePrivateDirectory(join(root, ".hack", ".internal", "lifecycle"));
  expect(await modeOf(join(root, ".hack"))).toBe(0o755);
  expect(await modeOf(join(root, ".hack", ".internal"))).toBe(0o755);
  expect(await modeOf(join(root, ".hack", ".internal", "lifecycle"))).toBe(
    0o700
  );
  const other = join(await parent(), "acme-api");
  await mkdir(other, { mode: 0o755 });
  await writePrivateEnvFileIfChanged({
    envFile: join(other, ".hack", ".env"),
    text: "A=1\n",
  });
  expect(await modeOf(join(other, ".hack"))).toBe(0o755);
});

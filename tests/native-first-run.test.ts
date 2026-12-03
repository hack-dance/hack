import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, symlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { renderInstallScript } from "../scripts/build-release.ts";
import { nativeProjectPs } from "../src/backends/native-project-observe.ts";
import { loadNativeProjectRun } from "../src/backends/native-project-run.ts";
import { NATIVE_RUNTIME_NOT_SET_UP_MESSAGE } from "../src/backends/native-runtime-setup-state.ts";
import { DOCKER_STEPS_SKIPPED_MESSAGE } from "../src/commands/global.ts";
import { checkNativeSourceSize } from "../src/lib/doctor-native-source.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

// HACK-2883: a fresh install with no Docker and no native setup yet.
const CLI_TEST_TIMEOUT_MS = 240_000;
const roots: string[] = [];
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function emptyHome(): Promise<string> {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-first-run-")));
  roots.push(root);
  await mkdir(join(root, "home"));
  await mkdir(join(root, "bin"));
  return root;
}

/** A scope whose native home does not exist yet (before hack native setup). */
async function notSetUpScope() {
  const root = await emptyHome();
  const projectRoot = join(root, "project");
  await mkdir(join(projectRoot, ".hack"), { recursive: true, mode: 0o755 });
  const nativeHome = join(root, "home/.hack/native");
  return {
    root,
    nativeHome,
    scope: {
      projectRoot,
      projectDir: join(projectRoot, ".hack"),
      nativeHome,
      branch: null,
    },
  };
}

test(
  "global install with no docker on PATH skips the Docker steps in one line and exits 0",
  async () => {
    const root = await emptyHome();
    // A PATH with ordinary tools but no docker.
    for (const tool of ["git", "uname", "id", "sh", "bash"]) {
      const path = Bun.which(tool);
      if (path) {
        await symlink(path, join(root, "bin", tool));
      }
    }
    const result = spawnSyncBounded(
      [
        process.execPath,
        resolve(import.meta.dir, "../index.ts"),
        "global",
        "install",
      ],
      {
        cwd: root,
        timeout: 120_000,
        env: {
          HOME: join(root, "home"),
          PATH: join(root, "bin"),
          HACK_NO_INTERACTIVE: "1",
          HACK_DAEMON_AUTOSTART_DISABLE: "1",
          HACK_RUNTIME_BACKEND: "compose",
          TERM: "dumb",
        },
      }
    );
    const output = result.stdout.toString() + result.stderr.toString();
    expect(output).not.toContain("Executable not found");
    expect(output).not.toMatch(/\n\s*(│\s*)?at /);
    expect(output.split(DOCKER_STEPS_SKIPPED_MESSAGE)).toHaveLength(2);
    expect(result.exitCode).toBe(0);
  },
  CLI_TEST_TIMEOUT_MS
);

test("status before native setup says the runtime is not set up, and exits as an ordinary state", async () => {
  const { scope } = await notSetUpScope();
  const ps = await nativeProjectPs({
    runtime: { binary: "/nonexistent/hack-native", home: scope.nativeHome },
    scope,
    invoke: () => {
      throw new Error("the runtime must not be invoked before setup");
    },
  });
  expect(ps).toMatchObject({ status: "runtime_not_set_up", run: null });
});

test("other native commands before setup refuse with the setup hint, not unsafe state", async () => {
  const { scope } = await notSetUpScope();
  const error = await loadNativeProjectRun(scope).catch((caught) => caught);
  expect(error).toBeInstanceOf(Error);
  expect((error as Error).message).toBe(NATIVE_RUNTIME_NOT_SET_UP_MESSAGE);
});

test("doctor's native source check before setup says the runtime is not set up", async () => {
  const { scope, nativeHome } = await notSetUpScope();
  let invoked = false;
  const check = await checkNativeSourceSize({
    runtime: { binary: "/nonexistent/hack-native", home: nativeHome },
    projectRoot: scope.projectRoot,
    invoke: () => {
      invoked = true;
      throw new Error("must not spawn with a missing working directory");
    },
  });
  expect(invoked).toBe(false);
  expect(check.status).toBe("warn");
  expect(check.message).toContain("hack native setup");
  expect(check.message).not.toContain("ENOENT");
});

test("install.sh names the native path when Docker is missing and does not hide a failed global install", () => {
  for (const nativeBundle of [false, true]) {
    const script = renderInstallScript({ nativeBundle });
    expect(script).not.toContain("Install Docker before running hack.");
    expect(script).toContain("native projects (Apple Silicon) do not");
    expect(script).not.toContain("global install || true");
    expect(script).toContain("hack global install did not finish.");
  }
});

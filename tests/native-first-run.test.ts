import { afterEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, realpath, rm, symlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { renderInstallScript } from "../scripts/build-release.ts";
import { nativeAuthoredProjectPs } from "../src/backends/native-authored-project-observe.ts";
import { nativeProjectPs } from "../src/backends/native-project-observe.ts";
import { loadNativeProjectRun } from "../src/backends/native-project-run.ts";
import {
  NATIVE_RUNTIME_NOT_SET_UP_MESSAGE,
  nativeRuntimeFirstRun,
} from "../src/backends/native-runtime-setup-state.ts";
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
    expect(
      await Bun.file(join(root, "home/.hack/caddy/docker-compose.yml")).exists()
    ).toBe(false);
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

test("install.sh names the native path and runs hack native setup when bundled, and does not hide setup failures", () => {
  const nonNative = renderInstallScript({ nativeBundle: false });
  expect(nonNative).not.toContain("Install Docker before running hack.");
  expect(nonNative).not.toContain(
    "Apple Silicon macOS defaults to the bundled native engine (run hack native setup)"
  );
  expect(nonNative).not.toContain("global install || true");
  expect(nonNative).toContain("hack global install did not finish.");

  const bundled = renderInstallScript({ nativeBundle: true });
  expect(bundled).not.toContain("Install Docker before running hack.");
  expect(bundled).toContain(
    "Apple Silicon macOS defaults to the bundled native engine (run hack native setup)"
  );
  expect(bundled).not.toContain("native setup || true");
  expect(bundled).toContain('"$INSTALL_BIN/hack" native setup');
  expect(bundled).toContain("hack native setup did not finish.");
  expect(bundled).toContain("HACK_RUNTIME_BACKEND=compose hack global install");
});

const isAppleSilicon =
  process.platform === "darwin" && process.arch === "arm64";

test.skipIf(!isAppleSilicon)(
  "global install under default-native skips Docker steps when no docker is on PATH and refuses with guidance when docker is installed",
  async () => {
    const root = await emptyHome();
    for (const tool of ["git", "uname", "id", "sh", "bash"]) {
      const path = Bun.which(tool);
      if (path) {
        await symlink(path, join(root, "bin", tool));
      }
    }
    const assetsDir = join(root, "assets");
    await mkdir(join(assetsDir, "native"), { recursive: true });
    await Bun.write(join(assetsDir, "native", "hack-native"), "#!/bin/sh\n");
    const { chmod } = await import("node:fs/promises");
    await chmod(join(assetsDir, "native", "hack-native"), 0o755);

    const noDocker = spawnSyncBounded(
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
          HACK_ASSETS_DIR: assetsDir,
          HACK_NO_INTERACTIVE: "1",
          HACK_DAEMON_AUTOSTART_DISABLE: "1",
          TERM: "dumb",
        },
      }
    );
    const noDockerOut = noDocker.stdout.toString() + noDocker.stderr.toString();
    expect(noDocker.exitCode).toBe(0);
    expect(noDockerOut).toContain(DOCKER_STEPS_SKIPPED_MESSAGE);

    const fakeDocker = join(root, "bin", "docker");
    await Bun.write(fakeDocker, "#!/bin/sh\nexit 0\n");
    await chmod(fakeDocker, 0o755);

    const withDocker = spawnSyncBounded(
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
          HACK_ASSETS_DIR: assetsDir,
          HACK_NO_INTERACTIVE: "1",
          HACK_DAEMON_AUTOSTART_DISABLE: "1",
          TERM: "dumb",
        },
      }
    );
    const withDockerOut =
      withDocker.stdout.toString() + withDocker.stderr.toString();
    expect(withDocker.exitCode).toBe(1);
    expect(withDockerOut).toContain("hack native setup");
    expect(withDockerOut).toContain(
      "HACK_RUNTIME_BACKEND=compose hack global install"
    );
  },
  CLI_TEST_TIMEOUT_MS
);

test("a native-format project's status before setup says the runtime is not set up", async () => {
  const { scope } = await notSetUpScope();
  const status = await nativeAuthoredProjectPs({
    runtime: { binary: "/nonexistent/hack-native", home: scope.nativeHome },
    scope,
    invoke: () => {
      throw new Error("the runtime must not be invoked before setup");
    },
    withStatus: () => {
      throw new Error("saved status must not be read before setup");
    },
  });
  expect(status).toMatchObject({ status: "runtime_not_set_up", run: null });
});

test("saved native state under a missing home is not a first run: the earlier refusal stays", async () => {
  const { scope } = await notSetUpScope();
  await mkdir(join(scope.projectDir, ".internal/native-runs"), {
    recursive: true,
    mode: 0o700,
  });
  // Any case counts: on a case-insensitive file system the readers' lowercase
  // paths resolve a mixed-case entry too.
  const mixed = await notSetUpScope();
  await mkdir(join(mixed.scope.projectDir, ".internal/Native-Runs"), {
    recursive: true,
    mode: 0o700,
  });
  expect(
    await nativeRuntimeFirstRun({
      home: mixed.scope.nativeHome,
      projectRoot: mixed.scope.projectRoot,
      projectDir: mixed.scope.projectDir,
    })
  ).toBe(false);
  const error = await loadNativeProjectRun(scope).catch((caught) => caught);
  expect(error).toBeInstanceOf(Error);
  expect((error as Error).message).not.toBe(NATIVE_RUNTIME_NOT_SET_UP_MESSAGE);
  const ps = await nativeProjectPs({
    runtime: { binary: "/nonexistent/hack-native", home: scope.nativeHome },
    scope,
  }).catch((caught: unknown) => caught);
  expect(ps instanceof Error || (ps as { status?: string }).status).not.toBe(
    "runtime_not_set_up"
  );
});

test("an unusual project scope is not a first run: a symlinked .hack or a dangling .internal keeps the earlier refusal", async () => {
  // .hack symlinked to an empty directory elsewhere.
  const linked = await notSetUpScope();
  await rm(linked.scope.projectDir, { recursive: true });
  const elsewhere = join(linked.root, "elsewhere");
  await mkdir(elsewhere);
  await symlink(elsewhere, linked.scope.projectDir);
  // .internal as a dangling symlink.
  const dangling = await notSetUpScope();
  await symlink(
    join(dangling.root, "missing"),
    join(dangling.scope.projectDir, ".internal")
  );
  for (const { scope } of [linked, dangling]) {
    const error = await loadNativeProjectRun(scope).catch((caught) => caught);
    expect(error).toBeInstanceOf(Error);
    expect((error as Error).message).not.toBe(
      NATIVE_RUNTIME_NOT_SET_UP_MESSAGE
    );
    const ps = await nativeProjectPs({
      runtime: { binary: "/nonexistent/hack-native", home: scope.nativeHome },
      scope,
    }).catch((caught: unknown) => caught);
    expect(ps instanceof Error || (ps as { status?: string }).status).not.toBe(
      "runtime_not_set_up"
    );
  }
});

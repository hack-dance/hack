import { expect, test } from "bun:test";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { buildPrereleaseManager } from "../scripts/build-prerelease-manager.ts";
import { renderBootstrap } from "../scripts/installer/bootstrap.ts";
import { digest, hash, jsonBytes } from "../scripts/installer/integrity.ts";

const supported = process.platform === "darwin" && process.arch === "arm64";
const EXECUTOR = `#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <signal.h>
#include <unistd.h>
#include <fcntl.h>
int main(int argc, char **argv) {
  if (argc > 1 && strcmp(argv[1], "--candidate-root") == 0) {
    char kind_buffer[32] = "";
    char status_path[4096];
    const char *home = getenv("HOME");
    if (!home || snprintf(status_path, sizeof(status_path), "%s/fixture-status", home) >= sizeof(status_path)) return 8;
    FILE *status = fopen(status_path, "r");
    if (status) { if (!fgets(kind_buffer, sizeof(kind_buffer), status)) { fclose(status); return 8; } fclose(status); }
    const char *kind = kind_buffer;
    if (kind && strcmp(kind, "error") == 0) return 7;
    if (kind && strcmp(kind, "malformed") == 0) { puts("not json"); return 0; }
    if (kind && strcmp(kind, "active") == 0) { puts("{\\"phase\\":\\"running\\",\\"process_alive\\":true}"); return 0; }
    puts("{\\"phase\\":\\"uninitialized\\",\\"process_alive\\":false}"); return 0;
  }
  if (argc > 1 && strcmp(argv[1], "wait-for-signal") == 0) { puts("ready"); fflush(stdout); pause(); return 9; }
  if (argc == 3 && strcmp(argv[1], "native") == 0) {
    const char *fd = getenv("HACK_CANDIDATE_LEASE_FD");
    const char *disabled = getenv("HACK_DAEMON_AUTOSTART_DISABLE");
    if (getpid() != atoi(argv[2]) || !fd || atoi(fd) < 3 || fcntl(atoi(fd), F_GETFD) != 0) return 91;
    if (!disabled || strcmp(disabled, "1") != 0) return 92;
    if (fcntl(9, F_GETFD) != -1) return 93;
  }
  printf("fixture-cli:%s:%s\\n", getenv("HACK_RUNTIME_BACKEND"), getenv("HACK_HOME"));
  printf("selectors:%s:%s:%s\\n", getenv("HACK_NATIVE_BINARY") ? getenv("HACK_NATIVE_BINARY") : "<absent>", getenv("HACK_NATIVE_HOME") ? getenv("HACK_NATIVE_HOME") : "<absent>", getenv("HACK_GLOBAL_CONFIG_PATH") ? getenv("HACK_GLOBAL_CONFIG_PATH") : "<absent>");
  return argc > 1 && strcmp(argv[1], "exit-seven") == 0 ? 7 : 0;
}`;

test.skipIf(!supported)(
  "compiled installed manager and launcher run with no Python/Bun, preserve stable and reject errors",
  async () => {
    const root = realpathSync(mkdtempSync(join(tmpdir(), "hack-standalone-")));
    try {
      const home = join(root, "home");
      const path = join(root, "path");
      const temp = join(root, "temp");
      for (const dir of [home, path, temp]) {
        mkdirSync(dir, { mode: 0o700 });
      }
      symlinkSync("/usr/bin/dirname", join(path, "dirname"));
      for (const [name, system] of Object.entries({
        shasum: "/usr/bin/shasum",
        codesign: "/usr/bin/codesign",
        mktemp: "/usr/bin/mktemp",
        chmod: "/bin/chmod",
        rm: "/bin/rm",
        cp: "/bin/cp",
        uname: "/usr/bin/uname",
        date: "/bin/date",
      })) {
        symlinkSync(system, join(path, name));
      }
      writeFileSync(join(path, "hack"), "#!/bin/sh\necho stable-original\n", {
        mode: 0o755,
      });
      const manager = join(root, "manager");
      await buildPrereleaseManager(manager);
      const executor = join(root, "executor");
      const compiled = Bun.spawnSync(
        ["/usr/bin/cc", "-x", "c", "-", "-o", executor],
        {
          stdin: Buffer.from(EXECUTOR),
          stdout: "pipe",
          stderr: "pipe",
          timeout: 30_000,
          env: {
            ...process.env,
            CLANG_MODULE_CACHE_PATH: join(root, "clang-cache"),
          },
        }
      );
      expect(compiled.stderr.toString()).toBe("");
      expect(compiled.exitCode).toBe(0);
      expect(
        Bun.spawnSync(
          ["/usr/bin/codesign", "--force", "--sign", "-", executor],
          { timeout: 10_000 }
        ).exitCode
      ).toBe(0);
      const archive = (version: string, unsigned = false) => {
        const bundle = join(root, `bundle-${version}`);
        mkdirSync(bundle, { mode: 0o700 });
        copyFileSync(executor, join(bundle, "hack-native"));
        copyFileSync(executor, join(bundle, "hack-cli"));
        if (unsigned) {
          writeFileSync(join(bundle, "hack-cli"), "#!/bin/sh\nexit 0\n");
        }
        chmodSync(join(bundle, "hack-native"), 0o755);
        chmodSync(join(bundle, "hack-cli"), 0o755);
        const files = [
          "hack-native",
          "hack-cli",
          "hack-v5",
          "hack-relay-guest",
          "provider-pins.json",
          "README.md",
          "prerelease.json",
        ];
        writeFileSync(
          join(bundle, "hack-v5"),
          version === "5.0.0-next.2"
            ? readFileSync(join(import.meta.dir, "../scripts/hack-v5.sh"))
            : '#!/bin/sh\nexec "$(dirname "$0")/hack-cli" "$@"\n',
          { mode: 0o755 }
        );
        writeFileSync(join(bundle, "hack-relay-guest"), "fixture guest", {
          mode: 0o755,
        });
        writeFileSync(join(bundle, "provider-pins.json"), "{}", {
          mode: 0o600,
        });
        writeFileSync(join(bundle, "README.md"), "fixture", { mode: 0o600 });
        writeFileSync(
          join(bundle, "prerelease.json"),
          jsonBytes({
            schema: "hack.prerelease/v1",
            version,
            tag: `v${version}`,
            platform: "darwin-arm64",
            source_revision: "a".repeat(40),
          }),
          { mode: 0o600 }
        );
        writeFileSync(
          join(bundle, "SHA256SUMS"),
          files
            .map(
              (name) => `${hash(readFileSync(join(bundle, name)))}  ${name}\n`
            )
            .join(""),
          { mode: 0o600 }
        );
        const target = join(root, `${version}.tar.gz`);
        expect(
          Bun.spawnSync(
            [
              "/usr/bin/tar",
              "--format=ustar",
              "-czf",
              target,
              "-C",
              bundle,
              ...files,
              "SHA256SUMS",
            ],
            { env: { ...process.env, COPYFILE_DISABLE: "1" }, timeout: 10_000 }
          ).exitCode
        ).toBe(0);
        return { target, checksum: digest(target) };
      };
      const first = archive("5.0.0-next.1");
      const second = archive("5.0.0-next.2");
      const alias = join(root, "temporary-alias");
      symlinkSync(temp, alias);
      writeFileSync(
        join(path, "curl"),
        '#!/bin/sh\nset -eu\noutput=\nwhile [ "$#" -gt 0 ]; do\n if [ "$1" = --output ]; then shift; output=$1; fi\n shift\ndone\nprintf "%s" "$output" > "$DOWNLOAD_PATH"\ncp "$FIXTURE_MANAGER" "$output"\nprintf "200 "\n',
        { mode: 0o755 }
      );
      const bootstrap = join(root, "install.sh");
      writeFileSync(
        bootstrap,
        renderBootstrap("5.0.0-next.1", digest(manager))
      );
      const channel = join(home, ".hack-next");
      const env = {
        HOME: home,
        PATH: path,
        TMPDIR: alias,
        FIXTURE_MANAGER: manager,
        DOWNLOAD_PATH: join(root, "download-path"),
        HACK_HOME: join(root, "caller-home"),
        HACK_NATIVE_BINARY: "/foreign",
        HACK_NATIVE_HOME: "/foreign",
        HACK_GLOBAL_CONFIG_PATH: "/foreign",
      };
      const nativeEnv = { ...env, HACK_NATIVE_HOME: undefined };
      const run = (args: string[], extra: NodeJS.ProcessEnv = {}) =>
        Bun.spawnSync([manager, "--root", channel, ...args], {
          cwd: root,
          env: { ...env, ...extra },
          timeout: 30_000,
          stdout: "pipe",
          stderr: "pipe",
        });
      const install = Bun.spawnSync(
        [
          "/bin/sh",
          bootstrap,
          "--archive",
          first.target,
          "--sha256",
          first.checksum,
        ],
        { env, cwd: root, timeout: 30_000, stdout: "pipe", stderr: "pipe" }
      );
      expect(install.stderr.toString()).toBe("");
      expect(install.exitCode).toBe(0);
      expect(install.stdout.toString()).toContain('"selected":"5.0.0-next.1"');
      expect(readFileSync(env.DOWNLOAD_PATH, "utf8")).toStartWith(
        `${temp}/hack-next-bootstrap.`
      );
      expect(digest(join(channel, "manager"))).toBe(digest(manager));
      writeFileSync(
        join(root, ".env"),
        "HACK_RUNTIME_BACKEND=invalid-from-dotenv\n"
      );
      writeFileSync(
        join(root, "bunfig.toml"),
        "this is deliberately not valid TOML [[["
      );
      const refusedOverride = run(["run", "hello"]);
      expect(refusedOverride.stderr.toString()).toContain(
        "receipt-owned native home"
      );
      expect(refusedOverride.stdout.toString()).toBe("");
      expect(refusedOverride.exitCode).toBe(1);
      const ordinaryRun = run(["run", "hello"], {
        HACK_NATIVE_HOME: undefined,
      });
      expect(ordinaryRun.stderr.toString()).toBe("");
      expect(ordinaryRun.exitCode).toBe(0);
      const selectedHome = `${channel}/versions/5.0.0-next.1/native-home`;
      const matchingOverride = run(["run", "hello"], {
        HACK_NATIVE_HOME: selectedHome,
      });
      expect(matchingOverride.stderr.toString()).toBe("");
      expect(matchingOverride.exitCode).toBe(0);
      expect(Bun.which("python3", { PATH: path })).toBeNull();
      expect(Bun.which("bun", { PATH: path })).toBeNull();
      const launcher = join(channel, "bin/hack-next");
      const manage = (args: string[]) =>
        Bun.spawnSync([launcher, "--manager", ...args], {
          env,
          timeout: 30_000,
          stdout: "pipe",
          stderr: "pipe",
        });
      expect(
        Bun.spawnSync([launcher, "--manager", "--help"], {
          env,
          timeout: 30_000,
        }).stdout.toString()
      ).toContain("hack-next --manager");
      const refusedLaunch = Bun.spawnSync([launcher, "hello"], {
        env,
        timeout: 30_000,
        stdout: "pipe",
        stderr: "pipe",
      });
      expect(refusedLaunch.stderr.toString()).toContain(
        "receipt-owned native home"
      );
      expect(refusedLaunch.stdout.toString()).toBe("");
      expect(refusedLaunch.exitCode).toBe(1);
      const launch = Bun.spawnSync([launcher, "hello"], {
        env: nativeEnv,
        timeout: 30_000,
      });
      expect(launch.stderr.toString()).toBe("");
      expect(launch.exitCode).toBe(0);
      expect(launch.stdout.toString()).toContain(
        `fixture-cli:native:${channel}/versions/5.0.0-next.1/cli-home`
      );
      expect(launch.stdout.toString()).toContain(
        `selectors:${channel}/versions/5.0.0-next.1/bundle/hack-native:${channel}/versions/5.0.0-next.1/native-home:<absent>`
      );
      expect(
        Bun.spawnSync([launcher, "exit-seven"], {
          env: nativeEnv,
          timeout: 30_000,
        }).exitCode
      ).toBe(7);
      const waiting = Bun.spawn([launcher, "wait-for-signal"], {
        env: nativeEnv,
        stdin: "ignore",
        stdout: "pipe",
        stderr: "pipe",
        timeout: 15_000,
      });
      try {
        const reader = waiting.stdout.getReader();
        const ready = await reader.read();
        expect(new TextDecoder().decode(ready.value)).toContain("ready");
        reader.releaseLock();
        expect(run(["stable"]).stderr.toString()).toContain("active");
        waiting.kill("SIGTERM");
        expect(await waiting.exited).toBe(143);
      } finally {
        if (waiting.exitCode === null) {
          waiting.kill("SIGTERM");
          await waiting.exited;
        }
      }
      const compose = Bun.spawnSync([launcher, "hello"], {
        env: { ...env, HACK_RUNTIME_BACKEND: "compose" },
        timeout: 30_000,
      });
      expect(compose.stdout.toString()).toContain(
        `fixture-cli:compose:${env.HACK_HOME}`
      );
      expect(compose.stdout.toString()).toContain(
        "selectors:<absent>:<absent>:/foreign"
      );
      expect(
        Bun.spawnSync([launcher], {
          env: { ...env, HACK_RUNTIME_BACKEND: "unknown" },
          timeout: 30_000,
        }).exitCode
      ).toBe(1);
      const before = readFileSync(join(channel, ".selection.json"));
      const unsigned = archive("5.0.0-next.3", true);
      const unsignedResult = run([
        "upgrade",
        "--version",
        "5.0.0-next.3",
        "--archive",
        unsigned.target,
        "--sha256",
        unsigned.checksum,
      ]);
      expect(unsignedResult.stderr.toString()).toContain(
        "code signature failed"
      );
      expect(unsignedResult.exitCode).toBe(1);
      expect(readFileSync(join(channel, ".selection.json"))).toEqual(before);
      // Quiescence children receive only system variables, including this private HOME.
      const fixtureStatus = join(home, "fixture-status");
      for (const [status, message] of [
        ["error", "Candidate quiescence check failed"],
        ["active", "Candidate runtime is active or ambiguous"],
        ["malformed", "JSON Parse error"],
      ] as const) {
        writeFileSync(fixtureStatus, status, { mode: 0o600 });
        try {
          const rejected = run(["stable"]);
          expect(rejected.stderr.toString()).toContain(message);
          expect(rejected.exitCode).toBe(1);
          expect(readFileSync(join(channel, ".selection.json"))).toEqual(
            before
          );
        } finally {
          rmSync(fixtureStatus);
        }
      }
      const upgraded = manage([
        "upgrade",
        "--version",
        "5.0.0-next.2",
        "--archive",
        second.target,
        "--sha256",
        second.checksum,
      ]);
      expect(upgraded.stderr.toString()).toBe("");
      expect(upgraded.exitCode).toBe(0);
      expect(JSON.parse(manage(["status"]).stdout.toString())).toMatchObject({
        selected: "5.0.0-next.2",
        native_home: selectedHome,
      });
      // The old launcher above stays supported. The marked replacement
      // must go straight to the installed CLI, including explicit native
      // commands from a shell that normally uses Compose.
      const afterUpgrade = Bun.spawnSync(
        ["/bin/sh", "-c", 'exec "$0" native "$$" 9>"$TMPDIR/caller"', launcher],
        {
          env: {
            ...nativeEnv,
            HACK_NATIVE_HOME: selectedHome,
            HACK_RUNTIME_BACKEND: "compose",
          },
          timeout: 30_000,
        }
      );
      expect(afterUpgrade.exitCode).toBe(0);
      expect(afterUpgrade.stdout.toString()).toContain(
        `selectors:${channel}/versions/5.0.0-next.2/bundle/hack-native:${selectedHome}:<absent>`
      );
      expect(manage(["rollback"]).stdout.toString()).toContain(
        '"selected":"5.0.0-next.1"'
      );
      const status = Bun.spawnSync([launcher, "--manager", "status"], {
        env,
        timeout: 30_000,
      });
      expect(status.exitCode).toBe(0);
      expect(status.stdout.toString()).toContain('"selected":"5.0.0-next.1"');
      expect(manage(["stable"]).exitCode).toBe(0);
      expect(run(["run"]).stderr.toString()).toContain("No candidate selected");
      expect(
        Bun.spawnSync([join(path, "hack")], {
          env,
          timeout: 10_000,
        }).stdout.toString()
      ).toBe("stable-original\n");
      expect(readdirSync(join(channel, "versions"))).toHaveLength(2);
      // No shell profile, stable binary or global configuration was created.
      expect(readdirSync(home)).toEqual([".hack-next"]);
      // A changed installed executable must fail before launch and leave receipt untouched.
      const selection = readFileSync(join(channel, ".selection.json"));
      writeFileSync(
        join(channel, "versions/5.0.0-next.1/bundle/hack-cli"),
        "tampered"
      );
      expect(run(["status"]).stderr.toString()).toContain("checksum mismatch");
      expect(readFileSync(join(channel, ".selection.json"))).toEqual(selection);
      expect(existsSync(join(home, ".bashrc"))).toBe(false);
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  },
  120_000
);

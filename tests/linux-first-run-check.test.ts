import { expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";

import {
  countJsonValues,
  globalContainersVerdict,
  groupWritableAncestors,
  installedLauncher,
  noComposeDockerScript,
  noComposeInstallVerdict,
  parseCheckArgs,
  pathWithoutHack,
  renderStepTable,
  runProcess,
} from "../scripts/linux-first-run-check.ts";
import { spawnSyncBounded } from "./helpers/bounded-spawn-sync.ts";

const FIXTURE_SECRETS = [
  "fixture-env-value",
  "fixture-header-value",
  "fixture-bearer-value",
  "ghp_fixtureOnly",
  "gho_fixtureOnly",
  "github_pat_fixtureOnly",
  "sk-fixtureOnly",
  `AKIA${"1".repeat(16)}`,
  `ASIA${"2".repeat(16)}`,
  "fixture password with spaces",
  "fixture-assigned-token",
  "fixture-assigned-secret",
  "fixture-url-userinfo",
  "fixture-docker-auth",
] as const;

test.skipIf(process.platform !== "linux").each([
  ["initial install", false, 127],
  ["bind-address retry", true, 1],
] as const)(
  "reports a failed %s with redacted tails and the real error (HACK-2798)",
  async (_scenario, retry, doctorExit) => {
    const dir = await mkdtemp(join(tmpdir(), "first-run-failure-"));
    try {
      const bin = join(dir, "bin");
      const hack = join(dir, "hack-stub");
      const scratch = join(dir, "check");
      await mkdir(bin);
      await writeFile(
        join(bin, "docker"),
        '#!/bin/sh\ncase "$1" in info) echo fixture;; network) exit 1;; esac\n',
        { mode: 0o700 }
      );
      await writeFile(
        hack,
        `#!/bin/sh
case "$*" in
  --version) echo fixture;;
  doctor) exit ${doctorExit};;
  "global install --plan --json") echo '{}'; exit 3;;
  "global install")
    if ! docker compose version; then
      echo 'E_DOCKER_UNAVAILABLE: Docker Compose v2 plugin missing' >&2
      exit 1
    fi
    if [ -e "$HOME/bound" ]; then
      echo '{"error":{"code":"E_FIXTURE_RETRY","message":"failed again"}}'
      echo 'Error: later retry stderr' >&2
      exit 8
    fi
    echo 'gum not installed (optional)'
    i=1
    while [ "$i" -le 90 ]; do
      echo "stdout-line-$i"
      echo "stderr-line-$i" >&2
      i=$((i+1))
    done
    echo 'env value = ${FIXTURE_SECRETS[0]}'
    echo 'status code 1, keymap us, short=x7'
    echo 'https://${FIXTURE_SECRETS[12]}@registry.example/v2/'
    echo 'Authorization: token ${FIXTURE_SECRETS[1]}'
    echo 'Bearer ${FIXTURE_SECRETS[2]}'
    echo '${FIXTURE_SECRETS.slice(3, 9).join(" ")}' >&2
    echo 'password="${FIXTURE_SECRETS[9]}" token=${FIXTURE_SECRETS[10]} secret=${FIXTURE_SECRETS[11]}' >&2
    echo '{"auth":"${FIXTURE_SECRETS[13]}"}' >&2
    printf '\\033[31mError: proxy pull denied\\033[0m\\n' >&2
    echo 'optional check failed (optional)' >&2
    echo '⠹ checking after error' >&2
    echo '::error::fixture workflow command'
    ${retry ? "echo 'try proxy.bind_address for a port conflict' >&2" : ""}
    exit 7;;
  "config set --global proxy.bind_address 127.0.0.1") touch "$HOME/bound";;
  "daemon start") ${retry ? 'kill -TERM "$$"' : ":"};;
  "daemon status --json") printf '{}\\n{}\\n'; echo 'Error: old status message' >&2;;
  "update --check --json --observe") echo '{}';;
  "native setup --json") echo '{"error":{"code":"E_UNSUPPORTED_PLATFORM"}}'; exit 1;;
esac
`,
        { mode: 0o700 }
      );
      const result = spawnSyncBounded(
        [
          process.execPath,
          join(import.meta.dir, "../scripts/linux-first-run-check.ts"),
          "--hack",
          hack,
          "--scratch",
          scratch,
          "--reuse-global-stack",
        ],
        {
          env: {
            PATH: `${bin}:/usr/bin:/bin`,
            FIRST_RUN_TEST_TOKEN: FIXTURE_SECRETS[0],
            FIRST_RUN_SHORT_SECRET: "x7",
            KEYTIMEOUT: "1",
            KEYMAP: "us",
          },
          timeout: 10_000,
        }
      );
      const stdout = result.stdout.toString();
      const stderr = result.stderr.toString();
      const report = await Bun.file(join(scratch, "report.md")).text();
      expect(result.exitCode).toBe(1);
      const doctorResult = doctorExit === 127 ? "FAIL" : "INFO";
      expect(stderr).toContain(
        `${doctorResult} 2 doctor (fresh) (exit ${doctorExit},`
      );
      const installResult = retry ? "info" : "fail";
      expect(stderr).toContain(
        `${installResult.toUpperCase()} 2 global install (exit 7,`
      );
      expect(stdout).toContain(
        `| ${installResult} | Error: proxy pull denied |`
      );
      if (retry) {
        expect(stderr).toMatch(
          /FAIL 2 global install \(after bind_address\) \(exit 8, .*\) E_FIXTURE_RETRY/
        );
        expect(stdout).toContain("| fail | E_FIXTURE_RETRY |");
        expect(report).toContain("Exit code: 8 (reason: code)");
        expect(report).toContain("Error: later retry stderr");
        expect(report).toContain("Exit code: 143 (reason: signal SIGTERM)");
      } else {
        expect(report).not.toContain("after bind_address");
      }
      expect(report).toContain("<details>");
      expect(stdout).toContain("| 1 version |");
      expect(stdout).toMatch(
        /\| 6 daemon status --json \| .* \| 0 \| .* \| fail \| not one JSON value \|/
      );
      expect(stderr).toContain("Error: old status message");
      expect(stderr).toContain("\n| ::error::fixture workflow command\n");
      expect(stdout).not.toContain("stdout-line-90");
      for (const output of [stderr, report]) {
        expect(output).toContain("Exit code: 7 (reason: code)");
        expect(output).toContain("stdout:");
        expect(output).toContain("stderr:");
        expect(output).toContain("[earlier output omitted]");
        expect(output).not.toMatch(/(?:stdout|stderr)-line-1\b/);
        expect(output).toContain("stdout-line-90");
        expect(output).toContain("stderr-line-90");
        expect(output).toContain(
          "status code [REDACTED], keymap [REDACTED], short=[REDACTED]"
        );
        expect(output).toContain("[REDACTED]");
        expect(output).not.toContain(String.fromCharCode(27));
      }
      for (const value of FIXTURE_SECRETS) {
        expect(
          [stdout, stderr, report].every((output) => !output.includes(value))
        ).toBe(true);
      }
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  },
  15_000
);

test("distinguishes a process signal from its step limit", async () => {
  const run = (command: string, timeoutMs: number) =>
    runProcess({
      argv: ["/bin/sh", "-c", command],
      cwd: "/",
      env: { PATH: "/usr/bin:/bin" },
      timeoutMs,
    });
  const signaled = await run("kill -TERM $$", 1000);
  expect(signaled.signal).toBe("SIGTERM");
  expect(signaled.killedAtLimitMs).toBeNull();
  const limited = await run("echo waiting; exec sleep 20", 100);
  expect(limited.signal).toBe("SIGKILL");
  expect(limited.killedAtLimitMs).toBe(100);
  expect(limited.stdout).toBe("waiting\n");
});

test.skipIf(process.platform !== "linux")(
  "keeps a mismatched secret out of diagnostics and reports a failed PTY command",
  async () => {
    const unexpected = "fixture-unexpected-env-get-value";
    const dir = await mkdtemp(join(tmpdir(), "first-run-sensitive-"));
    try {
      const bin = join(dir, "bin");
      const hack = join(dir, "hack-stub");
      const scratch = join(dir, "check");
      await mkdir(bin);
      await writeFile(
        join(bin, "docker"),
        `#!/bin/sh
case "$1 $2" in
  "info --format") echo fixture;;
  "network inspect") exit 1;;
  "inspect hack-dev-proxy-caddy-1") echo 'hack-dev=172.30.0.2';;
esac
`,
        { mode: 0o700 }
      );
      await writeFile(
        join(bin, "curl"),
        '#!/bin/sh\nprintf \'{"greeting": "hello"}\\n200\\n\'\n',
        { mode: 0o700 }
      );
      await writeFile(
        join(bin, "script"),
        "#!/bin/sh\necho 'Error: foreground fixture failed token=pty-fixture-value'\nexit 9\n",
        { mode: 0o700 }
      );
      await writeFile(
        hack,
        `#!/bin/sh
case "$*" in
  "global install")
    docker compose version && exit 0
    echo 'E_DOCKER_UNAVAILABLE: Docker Compose v2 plugin missing' >&2
    exit 1;;
  "init "*) mkdir .hack;;
  "env get LQ_TOKEN") echo '${unexpected}';;
  "native setup --json") echo '{"error":{"code":"E_UNSUPPORTED_PLATFORM"}}'; exit 1;;
  *) echo '{}';;
esac
`,
        { mode: 0o700 }
      );
      const result = spawnSyncBounded(
        [
          process.execPath,
          join(import.meta.dir, "../scripts/linux-first-run-check.ts"),
          "--hack",
          hack,
          "--scratch",
          scratch,
          "--reuse-global-stack",
        ],
        { env: { PATH: `${bin}:/usr/bin:/bin` }, timeout: 12_000 }
      );
      expect(result.exitCode).toBe(1);
      const report = await Bun.file(join(scratch, "report.md")).text();
      const stdout = result.stdout.toString();
      const stderr = result.stderr.toString();
      expect(stdout).toContain("| fail | MISMATCH |");
      for (const output of [stderr, report]) {
        expect(output).toContain("(withheld: may contain a secret value)");
        expect(output).toContain("Exit code: 9 (reason: code)");
        expect(output).toContain(
          "Error: foreground fixture failed token=[REDACTED]"
        );
      }
      expect(
        [stdout, stderr, report].every(
          (output) =>
            !(
              output.includes(unexpected) ||
              output.includes("pty-fixture-value")
            )
        )
      ).toBe(true);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  },
  15_000
);

for (const [signal, code] of [
  ["SIGTERM", 143],
  ["SIGINT", 130],
] as const) {
  test.skipIf(process.platform !== "linux")(
    `terminating the check with ${signal} reaps its detached command`,
    async () => {
      const dir = await mkdtemp(join(tmpdir(), "first-run-interrupt-"));
      const hack = join(dir, "hack-stub");
      const scratch = join(dir, "check");
      const marker = join(scratch, "home", "child.pid");
      try {
        await writeFile(
          hack,
          '#!/bin/sh\ntrap "" INT TERM\necho "$$" > "$HOME/.child.pid"\nmv "$HOME/.child.pid" "$HOME/child.pid"\nexec sleep 5\n',
          { mode: 0o700 }
        );
        const check = Bun.spawn(
          [
            process.execPath,
            join(import.meta.dir, "../scripts/linux-first-run-check.ts"),
            "--hack",
            hack,
            "--scratch",
            scratch,
          ],
          {
            env: { PATH: "/usr/bin:/bin" },
            stdout: "ignore",
            stderr: "ignore",
            timeout: 4500,
          }
        );
        try {
          let pid = 0;
          for (let attempt = 0; attempt < 100 && !(pid > 1); attempt++) {
            pid = Number.parseInt(
              await readFile(marker, "utf8").catch(() => ""),
              10
            );
            if (!(pid > 1)) {
              await Bun.sleep(10);
            }
          }
          expect(pid).toBeGreaterThan(1);
          check.kill(signal);
          expect(await check.exited).toBe(code);
          expect(() => process.kill(pid, 0)).toThrow();
        } finally {
          if (check.exitCode === null && check.signalCode === null) {
            check.kill("SIGTERM");
            await check.exited;
          }
        }
      } finally {
        await rm(dir, { recursive: true, force: true });
      }
    },
    6000
  );
}

test("the no-Compose docker wrapper rejects only compose and runs the real CLI otherwise (HACK-2673)", async () => {
  const dir = await mkdtemp(join(tmpdir(), "first-run-no-compose-"));
  try {
    // A stand-in for the real docker, at a path that needs quoting.
    const real = join(dir, "real docker's bin");
    await writeFile(real, '#!/bin/sh\necho "real $*"\n', { mode: 0o700 });
    const wrapper = join(dir, "docker");
    await writeFile(wrapper, noComposeDockerScript(real), { mode: 0o700 });
    const run = (args: string[]) =>
      spawnSyncBounded([wrapper, ...args], { timeout: 10_000 });
    const compose = run(["compose", "version"]);
    expect(compose.exitCode).toBe(1);
    expect(compose.stderr.toString()).toContain(
      "'compose' is not a docker command"
    );
    const info = run(["info", "--format", "x y"]);
    expect(info.exitCode).toBe(0);
    expect(info.stdout.toString()).toBe("real info --format x y\n");
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
});

test("the no-Compose install passes only when it names the plugin and not the ports (HACK-2673)", () => {
  const refusal =
    "E_DOCKER_UNAVAILABLE: Docker is running, but `docker compose version` failed: Hack needs the Docker Compose v2 plugin.\n";
  expect(
    noComposeInstallVerdict({ exit: 1, stdout: "", stderr: refusal })
  ).toEqual({
    ok: true,
    note: "E_DOCKER_UNAVAILABLE names the Compose plugin",
  });
  expect(
    noComposeInstallVerdict({
      exit: 1,
      stdout: "",
      stderr: `${refusal}The proxy could not start on ports 80 and 443.\n`,
    })
  ).toEqual({ ok: false, note: "blamed ports 80/443" });
  // The listener-naming message and the setting count as blaming the ports.
  expect(
    noComposeInstallVerdict({
      exit: 1,
      stdout: "",
      stderr: `${refusal}The proxy cannot publish ports 80 and 443: 10.8.0.2:443 is already in use by vpn-client.\n`,
    })
  ).toEqual({ ok: false, note: "blamed ports 80/443" });
  expect(
    noComposeInstallVerdict({
      exit: 1,
      stdout: "",
      stderr: `${refusal}Set proxy.bind_address to publish on one address.\n`,
    })
  ).toEqual({ ok: false, note: "blamed ports 80/443" });
  expect(noComposeInstallVerdict({ exit: 0, stdout: "", stderr: "" }).ok).toBe(
    false
  );
  expect(
    noComposeInstallVerdict({ exit: 1, stdout: "", stderr: "boom\n" }).note
  ).toContain("did not name the plugin");
});

test("the no-Compose install runs after the real install, so that one starts from a fresh HOME (HACK-2673)", async () => {
  const source = await Bun.file(
    join(import.meta.dir, "..", "scripts", "linux-first-run-check.ts")
  ).text();
  const body = source.slice(source.indexOf("async function globalSetup("));
  const realInstall = body.indexOf('"2 global install",');
  const noCompose = body.indexOf("await composePluginMissingStep(run);");
  expect(realInstall).toBeGreaterThan(0);
  expect(noCompose).toBeGreaterThan(realInstall);
  // Called once, from globalSetup only.
  expect(source.split("await composePluginMissingStep(run);").length).toBe(2);
});

test("counts one document, line-delimited values, and refuses garbage", () => {
  expect(countJsonValues('{\n  "ok": true\n}\n')).toBe(1);
  expect(
    countJsonValues('{"type":"start"}\n{"type":"log"}\n{"type":"end"}\n')
  ).toBe(3);
  expect(countJsonValues("")).toBe(0);
  expect(countJsonValues('{"ok":true}\nSTEP: noise\n')).toBeNull();
});

test("requires absolute --hack and --scratch and a bounded one-shot", () => {
  expect(parseCheckArgs(["--hack", "/x/hack", "--scratch", "/tmp/s"])).toEqual({
    hack: "/x/hack",
    scratch: "/tmp/s",
    oneShotSeconds: 150,
    reuseGlobalStack: false,
    keep: false,
  });
  expect(() =>
    parseCheckArgs(["--hack", "hack", "--scratch", "/tmp/s"])
  ).toThrow("absolute");
  expect(() =>
    parseCheckArgs([
      "--hack",
      "/x",
      "--scratch",
      "/s",
      "--one-shot-seconds",
      "0",
    ])
  ).toThrow("1..1500");
  expect(() =>
    parseCheckArgs([
      "--hack",
      "/x",
      "--scratch",
      "/s",
      "--one-shot-seconds",
      "1501",
    ])
  ).toThrow("1..1500");
  expect(
    parseCheckArgs([
      "--hack",
      "/x",
      "--scratch",
      "/s",
      "--one-shot-seconds",
      "1500",
    ]).oneShotSeconds
  ).toBe(1500);
  expect(() => parseCheckArgs(["--sudo"])).toThrow("Unknown argument");
});

test("renders one Markdown row per step with pipes escaped", () => {
  const table = renderStepTable([
    {
      step: "3 ps --json",
      command: "hack ps --json",
      exit: 0,
      seconds: 0.42,
      result: "pass",
      note: "a | b",
    },
    {
      step: "0 preflight",
      command: "docker info",
      exit: null,
      seconds: 0,
      result: "fail",
      note: "refused",
    },
  ]);
  expect(table.split("\n")).toEqual([
    "| Step | Command | Exit | Seconds | Result | Note |",
    "| --- | --- | --- | --- | --- | --- |",
    "| 3 ps --json | `hack ps --json` | 0 | 0.4 | pass | a \\| b |",
    "| 0 preflight | `docker info` | - | 0.0 | fail | refused |",
  ]);
});

test("drops PATH entries that hold a hack so the CLI under test is the one re-invoked", () => {
  expect(
    pathWithoutHack(
      "/opt/hack/bin:/usr/bin::/opt/tools/.hack/bin",
      (file) =>
        file.endsWith("/opt/hack/bin/hack") || file.endsWith("/.hack/bin/hack")
    )
  ).toEqual({
    path: "/usr/bin",
    dropped: ["/opt/hack/bin", "/opt/tools/.hack/bin"],
  });
});

test("reports scratch ancestors other users can write, ignoring sticky ones", async () => {
  const { mkdtemp, mkdir, chmod, rm } = await import("node:fs/promises");
  const { tmpdir } = await import("node:os");
  const { join } = await import("node:path");
  const root = await mkdtemp(join(tmpdir(), "hack-frc-"));
  try {
    const shared = join(root, "shared");
    const sticky = join(shared, "sticky");
    await mkdir(join(sticky, "scratch"), { recursive: true });
    await chmod(root, 0o700);
    await chmod(shared, 0o775);
    await chmod(sticky, 0o1777);
    await chmod(join(sticky, "scratch"), 0o700);
    // Only paths at or below the test root are asserted: what lies above it
    // depends on the runner's TMPDIR.
    const found = groupWritableAncestors(join(sticky, "scratch", "new")).filter(
      (dir) => dir === root || dir.startsWith(`${root}/`)
    );
    expect(found).toEqual([shared]);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("installer mode installs under the check's HOME and validates its local inputs", () => {
  const digest = "a".repeat(64);
  // The installer's default root, in the HOME the check creates under scratch.
  const launcher = ["/tmp/s", "home", ".hack-next", "bin", "hack-next"].join(
    "/"
  );
  expect(installedLauncher("/tmp/s")).toBe(launcher);
  expect(
    parseCheckArgs(["--installer", "/x/install.sh", "--scratch", "/tmp/s"])
  ).toEqual({
    hack: launcher,
    scratch: "/tmp/s",
    oneShotSeconds: 150,
    reuseGlobalStack: false,
    keep: false,
    installer: { path: "/x/install.sh" },
  });
  expect(
    parseCheckArgs([
      "--scratch",
      "/tmp/s",
      "--installer",
      "/x/install.sh",
      "--archive",
      "/x/bundle.tar.gz",
      "--sha256",
      digest,
      "--manager",
      "/x/manager",
      "--reuse-global-stack",
    ]).installer
  ).toEqual({
    path: "/x/install.sh",
    archive: "/x/bundle.tar.gz",
    sha256: digest,
    manager: "/x/manager",
  });
  for (const [args, message] of [
    [["--installer", "/x/i.sh", "--hack", "/x/hack"], "not both"],
    [["--installer", "i.sh"], "--installer with an absolute path"],
    [
      ["--hack", "/x/hack", "--archive", "/x/a", "--sha256", digest],
      "need --installer",
    ],
    [["--installer", "/x/i.sh", "--archive", "/x/a"], "go together"],
    [["--installer", "/x/i.sh", "--sha256", digest], "go together"],
    [
      ["--installer", "/x/i.sh", "--archive", "a", "--sha256", digest],
      "absolute paths",
    ],
    [
      ["--installer", "/x/i.sh", "--archive", "/x/a", "--sha256", "ABC"],
      "lowercase SHA-256",
    ],
    [["--installer", "/x/i.sh", "--manager", "manager"], "absolute paths"],
  ] as const) {
    expect(() => parseCheckArgs([...args, "--scratch", "/tmp/s"])).toThrow(
      message
    );
  }
});

test("every global container the logging choice asks for must be running, and the note names the ones that are not (HACK-2381)", () => {
  const proxy = [
    "hack-dev-proxy hack-dev-proxy-caddy-1 running",
    "hack-dev-proxy hack-dev-proxy-coredns-1 running",
    "lq-abc123 lq-abc123-web-1 exited",
  ];
  const all = [
    ...proxy,
    "hack-logging hack-logging-loki-1 running",
    "hack-logging hack-logging-alloy-1 running",
    "hack-logging hack-logging-grafana-1 running",
  ];
  expect(globalContainersVerdict(all.join("\n"), { logging: "on" })).toEqual({
    ok: true,
    note: "all 5 global containers running, logging on",
  });
  // The state the release shipped in: Caddy and Alloy up, the three
  // non-root containers exited. The Caddy-only proxy step passed on it.
  const shipped = all
    .join("\n")
    .replace("coredns-1 running", "coredns-1 exited")
    .replace("loki-1 running", "loki-1 exited")
    .replace("grafana-1 running", "grafana-1 exited");
  expect(globalContainersVerdict(shipped, { logging: "on" })).toEqual({
    ok: false,
    note: "not as expected: hack-dev-proxy-coredns-1 exited, hack-logging-loki-1 exited, hack-logging-grafana-1 exited",
  });
  expect(
    globalContainersVerdict(all.slice(0, 5).join("\n"), { logging: "on" })
  ).toEqual({
    ok: false,
    note: "not as expected: hack-logging-grafana-1 missing",
  });
  expect(globalContainersVerdict("", { logging: "on" }).ok).toBe(false);
  // Logging is opt-in: the proxy alone is the default, stopped logging
  // containers may stay behind, and a running one is a failure.
  expect(globalContainersVerdict(proxy.join("\n"), { logging: "off" })).toEqual(
    { ok: true, note: "all 2 global containers running, logging off" }
  );
  expect(
    globalContainersVerdict(
      all.join("\n").replaceAll(/(hack-logging-\S+) running/g, "$1 exited"),
      { logging: "off" }
    ).ok
  ).toBe(true);
  expect(globalContainersVerdict(all.join("\n"), { logging: "off" })).toEqual({
    ok: false,
    note: "not as expected: hack-logging-loki-1 running with logging off, hack-logging-alloy-1 running with logging off, hack-logging-grafana-1 running with logging off",
  });
  expect(globalContainersVerdict(shipped, { logging: "off" }).note).toContain(
    "hack-dev-proxy-coredns-1 exited"
  );
});

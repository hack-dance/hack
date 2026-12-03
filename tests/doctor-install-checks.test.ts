import { afterEach, expect, test } from "bun:test";
import { chmod, mkdir, mkdtemp, readFile, rm, symlink } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import {
  capabilityCheck,
  daemonInstallChecks,
  globalStackCheck,
  homeVersionCheck,
  installPathCheck,
} from "../src/commands/doctor-install-checks.ts";
import { recordGlobalInstallVersion } from "../src/lib/global-install-version.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const roots: string[] = [];
async function fixture() {
  const root = await mkdtemp(join(tmpdir(), "hack-install-checks-"));
  roots.push(root);
  return root;
}
afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

test("PATH reports the shadowing install, collapses aliases and never runs either file", async () => {
  const home = await fixture();
  const brew = join(home, "brew");
  const release = join(home, ".hack/bin");
  const alias = join(home, "alias");
  for (const dir of [brew, release, alias]) {
    await mkdir(dir, { recursive: true });
  }
  for (const dir of [brew, release]) {
    const path = join(dir, "hack");
    await Bun.write(path, "#!/bin/sh\nexit 99\n");
    await chmod(path, 0o700);
  }
  await symlink(join(release, "hack"), join(alias, "hack"));
  const opts = { home, selected: join(release, "hack") };
  const shadow = await installPathCheck({
    ...opts,
    path: [brew, alias, release].join(":"),
  });
  expect(shadow.status).toBe("warn");
  expect(shadow.message).not.toContain(home);
  expect(shadow.message).toContain("PATH selects ~/brew/hack");
  expect(shadow.message).toContain("~/.hack/bin/hack");
  expect(shadow.message).toContain('export PATH="$HOME"/.hack/bin:"$PATH"');
  const expanded = shadow.message.replaceAll("~/", `${home}/`);
  expect(expanded).toContain(join(brew, "hack"));
  expect(expanded).toContain(opts.selected);
  expect(
    (
      await installPathCheck({
        ...opts,
        path: [alias, release, brew].join(":"),
      })
    ).status
  ).toBe("ok");
});

test("daemon version, shared home and leftovers are independent observations", () => {
  const opts = {
    home: "/state",
    cliVersion: "5.2.0",
    daemonVersion: "5.1.0",
    cliPath: "/release/hack",
    daemonPath: "/other/hack",
    live: true,
    stale: false,
  };
  const rows = (changes: Partial<typeof opts>) =>
    daemonInstallChecks({ ...opts, ...changes })
      .filter((row) => row.status === "warn")
      .map((row) => row.name);
  expect(rows({})).toEqual(["install-daemon-version", "install-shared-home"]);
  expect(rows({ daemonVersion: opts.cliVersion })).toEqual([
    "install-shared-home",
  ]);
  expect(rows({ daemonPath: opts.cliPath })).toEqual([
    "install-daemon-version",
  ]);
  expect(rows({ live: false, stale: true, daemonPath: opts.cliPath })).toEqual([
    "install-leftovers",
  ]);
});

test("the v4 proxy layout has its own global stack finding", async () => {
  const home = await fixture();
  expect((await globalStackCheck(home)).result.status).toBe("ok");
  const file = join(home, "caddy/docker-compose.yml");
  await Bun.write(
    file,
    "name: hack-dev-proxy\nservices:\n  caddy:\n    image: lucaslorentz/caddy-docker-proxy:2.10\n    labels:\n      caddy: schemas.hack\n"
  );
  expect((await globalStackCheck(home)).result.status).toBe("warn");
  await Bun.write(file, "name: custom\n");
  expect((await globalStackCheck(home)).result.status).toBe("ok");
});

test("the setup audit and stale repair preview are read-only; apply rechecks and can be retried", async () => {
  const root = await fixture();
  const home = join(root, "state");
  const pid = join(home, "daemon/hackd.pid");
  await Bun.write(pid, "2147483647");
  const cli = resolve(import.meta.dir, "../index.ts");
  const invoke = async (...args: string[]) => {
    const child = Bun.spawn(
      [process.execPath, "--no-env-file", cli, "doctor", ...args, "--json"],
      {
        cwd: root,
        env: privateCliEnv({
          root,
          env: {
            HACK_HOME: home,
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
            DOCKER_HOST: `unix://${root}/no-docker.sock`,
          },
        }),
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    expect(code, stderr).toBe(0);
    return JSON.parse(stdout).data.checks as {
      id: string;
      status: string;
      detail: string;
      fix: { args: string[] };
    }[];
  };
  const checks = await invoke("--install-checks");
  const stale = checks.find((row) => row.id === "install-leftovers");
  expect(stale?.status).toBe("warn");
  expect(stale?.fix.args).toEqual([
    "doctor",
    "--fix",
    "--only",
    "install-leftovers",
    "--json",
  ]);
  expect(
    checks.find((row) => row.id === "install-capabilities")?.detail
  ).toContain("--browser-url");
  const repair = ["--fix", "--only", "install-leftovers"];
  expect((await invoke(...repair))[0]?.detail).toContain("Preview");
  expect(await readFile(pid, "utf8")).toBe("2147483647");
  expect((await invoke(...repair, "--yes"))[0]?.status).toBe("ok");
  expect(await Bun.file(pid).exists()).toBe(false);
  expect((await invoke(...repair, "--yes"))[0]?.detail).toContain("No stale");
});

test("required desktop capabilities are exact options", () => {
  const flags = [{ long: "--browser-url" }, { long: "--install-checks" }];
  expect(
    capabilityCheck(
      [{ long: "--browser-url-extra" }, { long: "--install-checks" }],
      "5.0.0"
    ).status
  ).toBe("warn");
  expect(capabilityCheck(flags, "4.3.1").status).toBe("warn");
  expect(capabilityCheck(flags, "5.0.0").status).toBe("ok");
});

test("home provenance distinguishes unmarked, legacy, matching and malformed installs", async () => {
  const home = await fixture();
  expect((await homeVersionCheck(home, "5.0.0")).status).toBe("ok");
  expect((await homeVersionCheck(home, "5.0.0", true)).status).toBe("warn");
  await recordGlobalInstallVersion(home, "4.3.1");
  expect((await homeVersionCheck(home, "5.0.0")).message).toContain("4.3.1");
  expect((await homeVersionCheck(home, "5.0.0")).status).toBe("warn");
  await recordGlobalInstallVersion(home, "5.1.0");
  expect((await homeVersionCheck(home, "5.0.0", true)).status).toBe("ok");
  await Bun.write(join(home, ".global-install-version"), "broken");
  expect((await homeVersionCheck(home, "5.0.0")).message).toContain(
    "valid global setup version"
  );
});

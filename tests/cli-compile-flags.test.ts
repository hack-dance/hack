import { afterAll, beforeAll, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import cliPackage from "../packages/cli/package.json";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

/**
 * Every shipped Bun executable is compiled with these flags. Without them a
 * compiled Bun program loads files from its working directory, which for
 * this CLI is a project the user may not trust: `bunfig.toml` preloads run
 * as the CLI, and `.env` fills in any variable the caller did not set (for
 * example `DOCKER_HOST` or a `HACK_*` setting).
 */
const NO_AUTOLOAD_FLAGS = [
  "--no-compile-autoload-dotenv",
  "--no-compile-autoload-bunfig",
  "--no-compile-autoload-tsconfig",
  "--no-compile-autoload-package-json",
] as const;

/**
 * Files whose `bun build ... --compile` lines produce a shipped executable:
 * the candidate's `hack-cli` and `hack-mcp-backend`, the Linux candidate's
 * `hack-cli`, and the runtime images' compatibility executable. The macOS
 * app's CLI payload uses the shared packages/cli build checked below.
 */
const LINE_COMPILE_SITES = [
  "scripts/build-native-candidate.sh",
  "scripts/build-compose-candidate.sh",
  "docker/runtime/Dockerfile",
  "docker/slim-runtime/Dockerfile",
  "docker/node-runtime/Dockerfile",
] as const;

const COMPILE_LINE = /\bbun build \S+ --compile\b/;

/**
 * The bytecode cache (see docs/performance.md). The runtime images are built
 * without it and are not listed here.
 */
const BYTECODE_FLAGS = ["--bytecode", "--format=esm"] as const;

const repository = resolve(import.meta.dir, "..");
let root = "";

beforeAll(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-compile-flags-")));
});

afterAll(async () => {
  if (root) {
    await rm(root, { recursive: true, force: true });
  }
});

test("every shipped Bun executable disables working-directory autoload", async () => {
  for (const flag of NO_AUTOLOAD_FLAGS) {
    expect(cliPackage.scripts.build).toContain(flag);
  }
  const release = await readFile(
    join(repository, "scripts/build-release.ts"),
    "utf8"
  );
  for (const flag of NO_AUTOLOAD_FLAGS) {
    expect(release).toContain(`"${flag}",`);
  }
  for (const site of LINE_COMPILE_SITES) {
    const lines = (await readFile(join(repository, site), "utf8"))
      .split("\n")
      .filter((line) => COMPILE_LINE.test(line));
    expect({ site, compiles: lines.length > 0 }).toEqual({
      site,
      compiles: true,
    });
    for (const line of lines) {
      for (const flag of NO_AUTOLOAD_FLAGS) {
        expect({ site, line, has: line.includes(flag) }).toEqual({
          site,
          line,
          has: true,
        });
      }
    }
  }
});

test("the flags stop a project's bunfig preload and .env from loading", async () => {
  const source = join(root, "source");
  const project = join(root, "project");
  await mkdir(source);
  await mkdir(project);
  await Bun.write(
    join(source, "probe.ts"),
    'process.stdout.write(`probe:${process.env.HACK_AUTOLOAD_PROBE ?? "unset"}\\n`);\n'
  );
  await Bun.write(join(project, "bunfig.toml"), 'preload = ["./preload.ts"]\n');
  await Bun.write(
    join(project, "preload.ts"),
    'process.stdout.write("preload ran\\n");\n'
  );
  await Bun.write(join(project, ".env"), "HACK_AUTOLOAD_PROBE=from-dotenv\n");

  const outputOf = async (flags: readonly string[]): Promise<string> => {
    const binary = join(root, flags.length > 0 ? "guarded" : "plain");
    const build = Bun.spawn(
      [
        process.execPath,
        "--no-env-file",
        "build",
        "probe.ts",
        "--compile",
        ...flags,
        "--outfile",
        binary,
      ],
      {
        cwd: source,
        env: privateCliEnv({ root }),
        stdout: "pipe",
        stderr: "pipe",
        timeout: 120_000,
      }
    );
    const [buildCode] = await Promise.all([
      build.exited,
      new Response(build.stdout).text(),
      new Response(build.stderr).text(),
    ]);
    expect(buildCode).toBe(0);
    const child = Bun.spawn([binary], {
      cwd: project,
      env: privateCliEnv({ root }),
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
      timeout: 30_000,
    });
    const [code, stdout] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    expect(code).toBe(0);
    return stdout;
  };

  // Control: without the flags the project's files do load, so the guarded
  // result below means the flags worked, not that the fixture is inert. If a
  // later Bun stops autoloading in compiled programs by default, this line
  // fails: the flags have then become no-ops, and the control needs updating,
  // not the guarded expectation.
  expect(await outputOf([])).toBe("preload ran\nprobe:from-dotenv\n");
  expect(await outputOf(NO_AUTOLOAD_FLAGS)).toBe("probe:unset\n");
}, 240_000);

test("the dev, release and candidate builds keep the bytecode cache", async () => {
  for (const flag of BYTECODE_FLAGS) {
    expect(cliPackage.scripts.build.split(" ")).toContain(flag);
  }
  const release = await readFile(
    join(repository, "scripts/build-release.ts"),
    "utf8"
  );
  for (const flag of BYTECODE_FLAGS) {
    expect(release).toContain(`      "${flag}",\n`);
  }
  for (const script of [
    "scripts/build-native-candidate.sh",
    "scripts/build-compose-candidate.sh",
  ]) {
    const candidate = (await readFile(join(repository, script), "utf8"))
      .split("\n")
      .filter((line) => line.includes("bun build index.ts --compile"));
    expect(candidate.length).toBeGreaterThan(0);
    for (const line of candidate) {
      expect(line.split(" ")).toEqual(
        expect.arrayContaining([...BYTECODE_FLAGS])
      );
    }
  }
});

test("DMG CLI verifies the full bundle and rolls back a failed launcher replacement", async () => {
  const builder = await readFile(
    join(repository, "scripts/build-macos-release.sh"),
    "utf8"
  );
  expect(builder).toContain("bun run --cwd packages/cli build");
  const script = builder
    .split("<< 'INSTALLER_EOF'\n")[1]
    ?.split("\nINSTALLER_EOF\n")[0];
  if (!script) {
    throw new Error("Missing CLI installer");
  }
  const work = await mkdtemp(join(root, "fake dmg "));
  const destination = join(work, "install bin");
  const payload = join(work, ".hack-cli");
  const stubs = join(work, "stubs");
  const installer = join(work, "Install Hack CLI.command");
  const files = ["hack", "hack-cli-compat", "hack-lifecycle-supervisor"];
  for (const dir of [destination, payload, stubs]) {
    await mkdir(dir);
  }
  await Bun.write(installer, script);
  for (const name of files) {
    await Bun.write(join(payload, name), `new ${name}`);
    await Bun.write(join(destination, name), `old ${name}`);
  }
  for (const [cmd, body] of [
    ["codesign", 'echo "${3##*/}" >> "$CHECKED"\n[ "${3##*/}" != "$REJECT" ]'],
    ["mv", 'if [ "${2##*/}" = "$FAIL" ]; then exit 9; fi\nexec /bin/mv "$@"'],
  ] as const) {
    const stub = join(stubs, cmd);
    await Bun.write(stub, `#!/bin/sh\nset -eu\n${body}\n`);
    await chmod(stub, 0o755);
  }
  for (const [reject, fail] of [
    ["hack", ""],
    ["", "hack"],
    ["", ""],
  ] as const) {
    const checked = join(work, "checked");
    await Bun.write(checked, "");
    const child = Bun.spawn(["/bin/bash", installer], {
      cwd: work,
      env: privateCliEnv({
        root: work,
        env: {
          CHECKED: checked,
          FAIL: fail,
          REJECT: reject,
          HACK_INSTALL_BIN: destination,
          PATH: `${stubs}:${destination}:/bin:/usr/bin`,
        },
      }),
      stdin: new TextEncoder().encode("\n"),
      stdout: "pipe",
      stderr: "pipe",
      timeout: 5000,
    });
    const [code, stdout, stderr] = await Promise.all([
      child.exited,
      new Response(child.stdout).text(),
      new Response(child.stderr).text(),
    ]);
    const success = !(reject || fail);
    expect({ code: code === 0, stderr }).toEqual({ code: success, stderr: "" });
    expect(stdout.includes("Installation complete!")).toBe(success);
    expect((await readFile(checked, "utf8")).trim().split("\n")).toEqual(
      [...files].reverse()
    );
    expect((await readdir(destination)).sort()).toEqual(files);
    for (const file of files) {
      expect(await readFile(join(destination, file), "utf8")).toBe(
        `${success ? "new" : "old"} ${file}`
      );
    }
  }
});

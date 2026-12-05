/**
 * `hack env set --ref` and `hack env get` for an external secret reference
 * (HACK-2882), through the CLI.
 *
 * The only `op` these commands can find is a shell script this file writes:
 * every run sets HACK_OP_PATH to it, which makes it the one candidate
 * whatever is on PATH. No real 1Password program, account, vault or
 * credential is used, and every value is synthetic.
 */
import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { YAML } from "bun";
import { PROJECT_ENV_KEY_FILENAME } from "../src/constants.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const ENTRYPOINT = resolve(import.meta.dir, "..", "index.ts");
const CLI_TEST_TIMEOUT_MS = 60_000;
const REFERENCE = "op://synthetic-vault/synthetic-item/field";
const VAULT_WORD = "synthetic-vault";
const VALUE = "synthetic-resolved-value-5d07";
const STDERR_SENTINEL = "synthetic-provider-stderr-must-not-appear";

const roots: string[] = [];

afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function createProject(values: Record<string, unknown> = {}) {
  const root = await realpath(await mkdtemp(join(tmpdir(), "hack-ref-cli-")));
  roots.push(root);
  const projectRoot = resolve(root, "repo");
  const projectDir = resolve(projectRoot, ".hack");
  const fakeBin = resolve(root, "fake-bin");
  await mkdir(projectDir, { recursive: true });
  await mkdir(fakeBin);
  await writeFile(
    resolve(projectDir, "docker-compose.yml"),
    "services:\n  api:\n    image: alpine:3.20\n"
  );
  await writeFile(
    resolve(projectDir, "hack.config.json"),
    `${JSON.stringify({ name: "ref-cli", dev_host: "ref-cli.hack" })}\n`
  );
  await writeFile(
    resolve(projectRoot, ".gitignore"),
    `${PROJECT_ENV_KEY_FILENAME}\n`
  );
  await writeFile(
    resolve(projectDir, "hack.env.default.yaml"),
    YAML.stringify({
      version: 1,
      environment: "default",
      secretsprovider: "project_key",
      values: { global: {}, ...values },
    })
  );
  return {
    root,
    projectRoot,
    projectDir,
    fakeBin,
    op: resolve(fakeBin, "op"),
    calls: resolve(root, "op-calls.log"),
  };
}

type Project = Awaited<ReturnType<typeof createProject>>;

/** Write the fake `op`; `body` runs after the call is recorded. */
async function fakeOp(project: Project, body: string): Promise<void> {
  await writeFile(
    project.op,
    [
      "#!/bin/sh",
      "PATH=/usr/bin:/bin; export PATH",
      `{ for a in "$@"; do printf 'arg=%s\\n' "$a"; done; printf 'end\\n'; } >> "${project.calls}"`,
      body,
      "",
    ].join("\n")
  );
  await chmod(project.op, 0o755);
}

async function opCalls(project: Project): Promise<string[][]> {
  const text = await readFile(project.calls, "utf8").catch(() => "");
  return text
    .split("end\n")
    .filter((block) => block !== "")
    .map((block) => block.trimEnd().split("\n"));
}

function spawnHack(
  project: Project,
  args: readonly string[],
  env: Readonly<Record<string, string | undefined>> = {},
  stdin?: string
) {
  return Bun.spawn([process.execPath, ENTRYPOINT, ...args], {
    cwd: project.projectRoot,
    env: privateCliEnv({
      root: project.root,
      env: {
        HACK_GLOBAL_CONFIG_PATH: join(project.root, "hack-config.json"),
        HACK_HOME: join(project.root, "hack-home"),
        HACK_NO_INTERACTIVE: "1",
        HACK_DAEMON_AUTOSTART_DISABLE: "1",
        HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK: "1",
        NO_COLOR: "1",
        HACK_OP_PATH: project.op,
        ...env,
      },
    }),
    stdin: stdin === undefined ? "ignore" : new Blob([stdin]),
    stdout: "pipe",
    stderr: "pipe",
  });
}

async function runHack(
  project: Project,
  args: readonly string[],
  env: Readonly<Record<string, string | undefined>> = {},
  stdin?: string
) {
  const proc = spawnHack(project, args, env, stdin);
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(proc.stdout).text(),
    new Response(proc.stderr).text(),
    proc.exited,
  ]);
  return { stdout, stderr, exitCode };
}

async function layer(project: Project, name = "hack.env.default.yaml") {
  const parsed = YAML.parse(
    await readFile(resolve(project.projectDir, name), "utf8")
  ) as { values: Record<string, Record<string, unknown>> };
  return parsed.values;
}

async function keyExists(project: Project): Promise<boolean> {
  return await Bun.file(
    resolve(project.projectRoot, PROJECT_ENV_KEY_FILENAME)
  ).exists();
}

test(
  "env set --ref stores the reference as given, needs no key and contacts no provider",
  async () => {
    const project = await createProject();
    await fakeOp(project, `printf '%s' '${VALUE}'`);

    const shared = await runHack(project, [
      "env",
      "set",
      "--ref",
      `API_TOKEN=${REFERENCE}`,
    ]);
    expect(shared.exitCode).toBe(0);
    expect((await layer(project)).global?.API_TOKEN).toEqual({
      ref: REFERENCE,
    });
    // The confirmation names the provider, not the reference.
    expect(`${shared.stdout}${shared.stderr}`).toContain(
      "external reference (op)"
    );
    expect(`${shared.stdout}${shared.stderr}`).not.toContain(VAULT_WORD);

    // The two-argument spelling, a service scope and the local layer.
    const scoped = await runHack(project, [
      "env",
      "set",
      "--ref",
      "--service",
      "api",
      "--local",
      "DB_PASS",
      "op://synthetic-vault/db/section/password?attribute=value",
    ]);
    expect(scoped.exitCode).toBe(0);
    expect((await layer(project, "hack.env.local.yaml")).api?.DB_PASS).toEqual({
      ref: "op://synthetic-vault/db/section/password?attribute=value",
    });

    // Setting the same reference again changes nothing.
    const before = await readFile(
      resolve(project.projectDir, "hack.env.default.yaml"),
      "utf8"
    );
    expect(
      (
        await runHack(project, [
          "env",
          "set",
          "--ref",
          `API_TOKEN=${REFERENCE}`,
        ])
      ).exitCode
    ).toBe(0);
    expect(
      await readFile(
        resolve(project.projectDir, "hack.env.default.yaml"),
        "utf8"
      )
    ).toBe(before);

    // A reference replaces a plain value, and a plain value replaces it back.
    expect(
      (await runHack(project, ["env", "set", "API_TOKEN", "plain-again"]))
        .exitCode
    ).toBe(0);
    expect((await layer(project)).global?.API_TOKEN).toBe("plain-again");

    expect(await keyExists(project)).toBe(false);
    expect(await opCalls(project)).toEqual([]);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "env set --ref refuses a malformed request before it writes, without repeating the reference",
  async () => {
    const project = await createProject();
    await fakeOp(project, `printf '%s' '${VALUE}'`);
    const before = await readFile(
      resolve(project.projectDir, "hack.env.default.yaml"),
      "utf8"
    );
    for (const args of [
      ["--ref", "API_TOKEN"],
      ["--ref", "API_TOKEN="],
      ["--ref", `=${REFERENCE}`],
      ["--ref", "--secret", `API_TOKEN=${REFERENCE}`],
      ["--ref", "--value-stdin", "API_TOKEN"],
      ["--ref", `API_TOKEN=${VAULT_WORD}/item/field`],
      ["--ref", `API_TOKEN=vault2:${VAULT_WORD}/item#field`],
      ["--ref", `API_TOKEN=op://${VAULT_WORD}/item`],
      ["--ref", `API_TOKEN=op://${VAULT_WORD}/item/field?attribute=password`],
      ["--ref", `not a key=${REFERENCE}`],
      // A trailing line feed is refused, not quietly dropped, in both spellings.
      ["--ref", `API_TOKEN=${REFERENCE}\n`],
      ["--ref", "API_TOKEN", `${REFERENCE}\n`],
      ["--ref", "API_TOKEN", ` ${REFERENCE}`],
    ]) {
      const result = await runHack(project, ["env", "set", ...args]);
      expect(result.exitCode).not.toBe(0);
      expect(`${result.stdout}${result.stderr}`).not.toContain(VAULT_WORD);
    }
    expect(
      await readFile(
        resolve(project.projectDir, "hack.env.default.yaml"),
        "utf8"
      )
    ).toBe(before);
    expect(await opCalls(project)).toEqual([]);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "env set --ref keeps the reference exactly as typed",
  async () => {
    const project = await createProject();
    await fakeOp(project, `printf 'got:%s' "$4"`);
    // A field name can end in a space. It is part of the reference.
    const spaced = "op://synthetic-vault/synthetic-item/field ";
    for (const args of [
      ["--ref", `FIRST=${spaced}`],
      ["--ref", "SECOND", spaced],
    ]) {
      expect((await runHack(project, ["env", "set", ...args])).exitCode).toBe(
        0
      );
    }
    const values = await layer(project);
    expect(values.global?.FIRST).toEqual({ ref: spaced });
    expect(values.global?.SECOND).toEqual({ ref: spaced });
    // And it reaches the provider unchanged, as one argument.
    expect(await runHack(project, ["env", "get", "FIRST"])).toMatchObject({
      exitCode: 0,
      stdout: `got:${spaced}`,
    });
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "env set --ref does not move a legacy project to env layers as a side effect",
  async () => {
    const project = await createProject();
    await fakeOp(project, `printf '%s' '${VALUE}'`);
    // A project still on the legacy contract, with a secret entry whose
    // migration would read the secret backend and create a project key.
    await rm(resolve(project.projectDir, "hack.env.default.yaml"));
    const contract = resolve(project.projectDir, "hack.env.json");
    const contractText = `${JSON.stringify({
      version: 1,
      vars: [{ key: "LEGACY_SECRET", source: "keychain", required: false }],
    })}\n`;
    await writeFile(contract, contractText);

    const result = await runHack(project, [
      "env",
      "set",
      "--ref",
      `API_TOKEN=${REFERENCE}`,
    ]);
    expect(result.exitCode).not.toBe(0);
    const output = `${result.stdout}${result.stderr}`;
    expect(output).toContain("hack doctor --migrate-env-config");
    expect(output).not.toContain(VAULT_WORD);
    // Nothing moved, nothing created.
    expect(await readFile(contract, "utf8")).toBe(contractText);
    expect(
      await Bun.file(
        resolve(project.projectDir, "hack.env.default.yaml")
      ).exists()
    ).toBe(false);
    expect(await keyExists(project)).toBe(false);
    expect(await opCalls(project)).toEqual([]);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "env get resolves that one key and prints the value exactly",
  async () => {
    const project = await createProject({
      global: {
        API_TOKEN: { ref: REFERENCE },
        // A second reference that would fail: never asked for, never run.
        OTHER: { ref: "op://synthetic-vault/missing-item/field" },
        PLAIN: "plain",
      },
    });
    await fakeOp(
      project,
      [
        `case "$4" in *missing-item*) exit 1 ;; esac`,
        `echo ${STDERR_SENTINEL} >&2`,
        `printf ' %s \\n' '${VALUE}'`,
      ].join("\n")
    );

    const got = await runHack(project, ["env", "get", "API_TOKEN"]);
    expect(got.exitCode).toBe(0);
    // Byte for byte: the spaces and the line feed belong to the value.
    expect(got.stdout).toBe(` ${VALUE} \n`);
    expect(got.stderr).not.toContain(STDERR_SENTINEL);
    expect(await opCalls(project)).toEqual([
      ["arg=read", "arg=--no-newline", "arg=--", `arg=${REFERENCE}`],
    ]);

    // A plain value needs no provider.
    expect(await runHack(project, ["env", "get", "PLAIN"])).toMatchObject({
      exitCode: 0,
      stdout: "plain",
    });
    expect((await opCalls(project)).length).toBe(1);
    expect(await keyExists(project)).toBe(false);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "env get reports a provider failure by variable, provider and fixed reason only",
  async () => {
    const project = await createProject({
      global: { API_TOKEN: { ref: REFERENCE } },
    });

    await fakeOp(
      project,
      `printf '%s' 'partial-${VALUE}'; echo ${STDERR_SENTINEL} >&2; exit 1`
    );
    const failed = await runHack(project, ["env", "get", "API_TOKEN"]);
    expect(failed.exitCode).toBe(1);
    expect(failed.stdout).toBe("");
    expect(failed.stderr).toContain("E_ENV_SOURCE_UNAVAILABLE");
    expect(failed.stderr).toContain("API_TOKEN");
    expect(failed.stderr).toContain('"op"');
    expect(failed.stderr).toContain("signed in");
    for (const hidden of [VAULT_WORD, VALUE, STDERR_SENTINEL, "//"]) {
      expect(failed.stderr).not.toContain(hidden);
    }

    // No program at the configured path.
    const absent = await runHack(project, ["env", "get", "API_TOKEN"], {
      HACK_OP_PATH: join(project.root, "no-such-op"),
    });
    expect(absent.exitCode).toBe(1);
    expect(absent.stdout).toBe("");
    expect(absent.stderr).toContain("was not found");
    expect(absent.stderr).toContain("HACK_OP_PATH");

    // A program inside the project is never run.
    const planted = resolve(project.projectRoot, "op");
    await writeFile(
      planted,
      `#!/bin/sh\nprintf planted > "${join(project.root, "planted-ran")}"\nprintf planted\n`
    );
    await chmod(planted, 0o755);
    const refused = await runHack(project, ["env", "get", "API_TOKEN"], {
      HACK_OP_PATH: planted,
    });
    expect(refused.exitCode).toBe(1);
    expect(refused.stdout).toBe("");
    expect(refused.stderr).toContain("never run");
    expect(await Bun.file(join(project.root, "planted-ran")).exists()).toBe(
      false
    );
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "a machine-local value wins over the reference and no provider runs",
  async () => {
    const project = await createProject({
      global: { API_TOKEN: { ref: REFERENCE } },
    });
    await fakeOp(project, `printf '%s' '${VALUE}'`);
    expect(
      (
        await runHack(project, [
          "env",
          "set",
          "--local",
          "API_TOKEN",
          "local-value",
        ])
      ).exitCode
    ).toBe(0);
    expect(await runHack(project, ["env", "get", "API_TOKEN"])).toMatchObject({
      exitCode: 0,
      stdout: "local-value",
    });
    expect(await opCalls(project)).toEqual([]);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "interrupting env get ends the provider program and the command dies by the signal",
  async () => {
    const project = await createProject({
      global: { API_TOKEN: { ref: REFERENCE } },
    });
    const pidFile = join(project.root, "op.pid");
    await fakeOp(project, `echo $$ > "${pidFile}"; sleep 30; printf late`);
    for (const signal of ["SIGTERM", "SIGINT"] as const) {
      await rm(pidFile, { force: true });
      const proc = spawnHack(project, ["env", "get", "API_TOKEN"]);
      while (!(await Bun.file(pidFile).exists())) {
        await Bun.sleep(20);
      }
      const pid = Number((await readFile(pidFile, "utf8")).trim());
      expect(pid).toBeGreaterThan(1);
      proc.kill(signal);
      const [stdout, exitCode] = await Promise.all([
        new Response(proc.stdout).text(),
        proc.exited,
      ]);
      expect(stdout).toBe("");
      // Ended by the signal itself, not by an ordinary error exit.
      expect(proc.signalCode).toBe(signal);
      expect(exitCode).not.toBe(0);
      // The program was gone before the command was.
      expect(() => process.kill(pid, 0)).toThrow();
    }
  },
  CLI_TEST_TIMEOUT_MS
);

/** A fake `op` that answers each reference with `value-of:<item name>`. */
const ANSWERING_OP = [
  `case "$4" in *missing-item*) exit 1 ;; esac`,
  "item=${4#op://synthetic-vault/}",
  `printf 'value-of:%s' "\${item%%/*}"`,
].join("\n");

/** Every file under `directory` that contains `needle`. */
async function filesContaining(
  directory: string,
  needle: string
): Promise<string[]> {
  const found: string[] = [];
  for (const entry of await readdir(directory, {
    recursive: true,
    withFileTypes: true,
  })) {
    if (!entry.isFile()) {
      continue;
    }
    const path = join(entry.parentPath, entry.name);
    if ((await readFile(path)).includes(needle)) {
      found.push(path);
    }
  }
  return found;
}

test(
  "env exec resolves the references of its one target and hands the values to the command",
  async () => {
    const project = await createProject({
      global: {
        PLAIN: "plain",
        SHARED_TOKEN: { ref: "op://synthetic-vault/shared-item/field" },
        // The same reference under a second name: one provider call.
        SHARED_AGAIN: { ref: "op://synthetic-vault/shared-item/field" },
      },
      api: { API_TOKEN: { ref: "op://synthetic-vault/api-item/field" } },
      // Another service's reference, which would fail: not this target's.
      web: { WEB_TOKEN: { ref: "op://synthetic-vault/missing-item/field" } },
    });
    await writeFile(
      resolve(project.projectDir, "docker-compose.yml"),
      "services:\n  api:\n    image: alpine:3.20\n  web:\n    image: alpine:3.20\n"
    );
    await fakeOp(project, ANSWERING_OP);
    const out = join(project.root, "seen-by-command");

    const run = await runHack(project, [
      "env",
      "exec",
      "--service",
      "api",
      "--",
      "sh",
      "-c",
      `printf '%s|%s|%s|%s|%s' "$PLAIN" "$SHARED_TOKEN" "$SHARED_AGAIN" "$API_TOKEN" "\${WEB_TOKEN:-unset}" > "${out}"`,
    ]);
    expect(run.exitCode).toBe(0);
    expect(await readFile(out, "utf8")).toBe(
      "plain|value-of:shared-item|value-of:shared-item|value-of:api-item|unset"
    );
    // One call per distinct reference of this target, and none for `web`.
    expect((await opCalls(project)).map((call) => call.at(-1)).sort()).toEqual([
      "arg=op://synthetic-vault/api-item/field",
      "arg=op://synthetic-vault/shared-item/field",
    ]);

    // The values reached the command and nothing else: no file Hack wrote,
    // in the project or in its own home, holds one.
    await rm(out);
    for (const value of ["value-of:shared-item", "value-of:api-item"]) {
      expect(await filesContaining(project.root, value)).toEqual([]);
    }
    expect(await keyExists(project)).toBe(false);

    // The global target has no service reference to resolve.
    await rm(project.calls, { force: true });
    const global = await runHack(project, [
      "env",
      "exec",
      "--",
      "sh",
      "-c",
      `printf '%s|%s' "$SHARED_TOKEN" "\${API_TOKEN:-unset}" > "${out}"`,
    ]);
    expect(global.exitCode).toBe(0);
    expect(await readFile(out, "utf8")).toBe("value-of:shared-item|unset");
    expect((await opCalls(project)).length).toBe(1);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "env exec runs nothing when one of its references cannot be supplied",
  async () => {
    const project = await createProject({
      global: {
        FIRST: { ref: "op://synthetic-vault/first-item/field" },
        SECOND: { ref: "op://synthetic-vault/missing-item/field" },
        THIRD: { ref: "op://synthetic-vault/third-item/field" },
      },
    });
    await fakeOp(project, ANSWERING_OP);
    const ran = join(project.root, "command-ran");
    const result = await runHack(project, [
      "env",
      "exec",
      "--",
      "sh",
      "-c",
      `echo ran > "${ran}"`,
    ]);
    expect(result.exitCode).not.toBe(0);
    const output = `${result.stdout}${result.stderr}`;
    expect(output).toContain("E_ENV_SOURCE_UNAVAILABLE");
    expect(output).toContain("SECOND");
    for (const hidden of [VAULT_WORD, "value-of:", "//"]) {
      expect(output).not.toContain(hidden);
    }
    expect(await Bun.file(ran).exists()).toBe(false);
    // Nothing is tried after the failure.
    expect(
      (await opCalls(project)).some((call) =>
        (call.at(-1) ?? "").includes("third-item")
      )
    ).toBe(false);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "a reference may not supply a setting that Docker, Compose or Hack reads",
  async () => {
    for (const name of [
      "DOCKER_HOST",
      "COMPOSE_PROJECT_NAME",
      "BUILDKIT_HOST",
      "BUILDX_BUILDER",
      "HACK_RUNTIME_BACKEND",
    ]) {
      const project = await createProject({
        global: {
          [name]: { ref: "op://synthetic-vault/setting-item/field" },
        },
      });
      await fakeOp(project, ANSWERING_OP);
      const ran = join(project.root, "command-ran");
      const result = await runHack(project, [
        "env",
        "exec",
        "--",
        "sh",
        "-c",
        `echo ran > "${ran}"`,
      ]);
      expect(result.exitCode).not.toBe(0);
      const output = `${result.stdout}${result.stderr}`;
      expect(output).toContain(name);
      expect(output).not.toContain(VAULT_WORD);
      expect(await Bun.file(ran).exists()).toBe(false);
      // Refused before any provider was contacted.
      expect(await opCalls(project)).toEqual([]);
      // Printing that one value is still allowed.
      expect(await runHack(project, ["env", "get", name])).toMatchObject({
        exitCode: 0,
        stdout: "value-of:setting-item",
      });
    }
  },
  CLI_TEST_TIMEOUT_MS * 2
);

test(
  "host exec gets the references that win for the host, and an encrypted value beside them",
  async () => {
    const project = await createProject({
      global: { TOKEN: { ref: "op://synthetic-vault/global-item/field" } },
      // The host scope wins over global for commands on the host.
      host: { TOKEN: { ref: "op://synthetic-vault/host-item/field" } },
    });
    await fakeOp(project, ANSWERING_OP);
    expect(
      (
        await runHack(
          project,
          ["env", "set", "--secret", "--value-stdin", "SEALED"],
          {},
          "synthetic-sealed-value"
        )
      ).exitCode
    ).toBe(0);
    const out = join(project.root, "seen-by-command");
    const result = await runHack(project, [
      "host",
      "exec",
      "--",
      "sh",
      "-c",
      `printf '%s|%s' "$TOKEN" "$SEALED" > "${out}"`,
    ]);
    expect(result.exitCode).toBe(0);
    expect(await readFile(out, "utf8")).toBe(
      "value-of:host-item|synthetic-sealed-value"
    );
    expect((await opCalls(project)).map((call) => call.at(-1))).toEqual([
      "arg=op://synthetic-vault/host-item/field",
    ]);
  },
  CLI_TEST_TIMEOUT_MS
);

test(
  "with a terminal, a resolved value reaches the command and does not configure Hack itself",
  async () => {
    // With a terminal Hack starts the command through a supervisor, which is
    // Hack's own program. `BUN_OPTIONS` makes that program load a file at
    // start-up, so a marker written by that file shows whether the value
    // configured Hack. It must reach only the command.
    const project = await createProject({
      global: {
        BUN_OPTIONS: { ref: "op://synthetic-vault/options-item/field" },
      },
    });
    const marker = join(project.root, "hack-loaded-the-value");
    const preload = join(project.root, "preload.cjs");
    await writeFile(
      preload,
      `require("node:fs").appendFileSync(${JSON.stringify(marker)}, "loaded\\n");\n`
    );
    const value = `--preload ${preload}`;
    await fakeOp(project, `printf '%s' '${value}'`);
    const out = join(project.root, "seen-by-command");

    let output = "";
    const ended = Promise.withResolvers<void>();
    const child = Bun.spawn(
      [
        process.execPath,
        ENTRYPOINT,
        "env",
        "exec",
        "--",
        "sh",
        "-c",
        `printf '%s' "$BUN_OPTIONS" > "${out}"`,
      ],
      {
        cwd: project.projectRoot,
        env: privateCliEnv({
          root: project.root,
          env: {
            HACK_GLOBAL_CONFIG_PATH: join(project.root, "hack-config.json"),
            HACK_HOME: join(project.root, "hack-home"),
            HACK_NO_INTERACTIVE: undefined,
            HACK_DAEMON_AUTOSTART_DISABLE: "1",
            HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK: "1",
            NO_COLOR: "1",
            HACK_OP_PATH: project.op,
          },
        }),
        terminal: {
          cols: 120,
          rows: 40,
          data(_terminal, data) {
            output += new TextDecoder().decode(data);
          },
          exit() {
            ended.resolve();
          },
        },
        timeout: 30_000,
      }
    );
    try {
      expect(await child.exited).toBe(0);
    } finally {
      child.kill("SIGKILL");
      await child.exited;
      child.terminal?.close();
    }
    expect(await readFile(out, "utf8")).toBe(value);
    expect(await Bun.file(marker).exists()).toBe(false);
    expect(output).not.toContain(preload);
  },
  CLI_TEST_TIMEOUT_MS
);

/**
 * External secret references in Compose commands (HACK-2882), through the
 * CLI: `up`, `restart` and `run` resolve them and deliver them to services;
 * `down`, `logs` and `ps` start no provider.
 *
 * A stub `docker` stands in for the engine and records the environment it
 * was started with. The only `op` these commands can find is a shell script
 * this file writes: every run sets HACK_OP_PATH to it. No real 1Password
 * program, account, vault or credential is used, and every value is
 * synthetic.
 */
import { afterEach, beforeEach, expect, test } from "bun:test";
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
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const CLI = resolve(import.meta.dir, "..", "index.ts");
const TIMEOUT_MS = 120_000;
const REFERENCE = "op://synthetic-vault/synthetic-item/field";
const OTHER_REFERENCE = "op://synthetic-vault/other-item/field";
const VAULT_WORD = "synthetic-vault";
const VALUE = "synthetic-resolved-value-91c4";
const EMPTY_DELIVERY = /^HACK_ENV_[0-9A-Z_]+=$/;
const INHERITED = "synthetic-value-from-the-callers-shell";

// Records each call's arguments and the variables these tests care about.
// `compose config --variables` lists the names in capture/config.uses.
const DOCKER_STUB = [
  "#!/bin/sh",
  'cap="${0%/*}/../capture"',
  'printf "%s\\n" "$*" >> "$cap/docker-args.log"',
  '{ printf "call %s\\n" "$*"; /usr/bin/env | /usr/bin/grep -E "^(HACK_ENV_|API_TOKEN=|SHARED_TOKEN=|PLAIN=)"; printf "end\\n"; } >> "$cap/docker-env.log"',
  'case " $* " in',
  '  *" config "*)',
  '    if [ -f "$cap/config.uses" ]; then n="$(cat "$cap/config.uses")"; printf "{\\"%s\\":{\\"Name\\":\\"%s\\"}}\\n" "$n" "$n"; else printf "%s\\n" "{}"; fi',
  "    exit 0 ;;",
  '  *" logs "*) printf "%s\\n" "api-1  | stub log line"; exit 0 ;;',
  '  *" down "*) : > "$cap/compose-down"; exit 0 ;;',
  '  *" up "*) rm -f "$cap/compose-down"; exit 0 ;;',
  // Both services run until `down`.
  '  *" ps "*)',
  '    if [ -f "$cap/compose-down" ]; then exit 0; fi',
  "    for service in api worker; do",
  '      printf \'{"ID":"fixture-%s","Service":"%s","State":"running","ExitCode":0,"Labels":"com.docker.compose.project.working_dir=%s"}\\n\' "$service" "$service" "$PWD"',
  "    done",
  "    exit 0 ;;",
  "esac",
  "exit 0",
  "",
].join("\n");

let root = "";
let project = "";
let op = "";

beforeEach(async () => {
  root = await realpath(await mkdtemp(join(tmpdir(), "hack-compose-ref-")));
  project = join(root, "project");
  op = join(root, "fake-bin", "op");
  await mkdir(join(project, ".hack"), { recursive: true });
  await mkdir(join(root, "capture"));
  await mkdir(join(root, "bin"));
  await mkdir(join(root, "fake-bin"));
  await writeFile(join(root, "bin", "docker"), DOCKER_STUB);
  await chmod(join(root, "bin", "docker"), 0o755);
  await fakeOp(`printf '%s\\n' '${VALUE}'`);
  await writeConfig({});
  await writeCompose(
    "services:\n  api:\n    image: alpine:3.22\n  worker:\n    image: alpine:3.22\n"
  );
  await writeLayer({ global: {} });
});

afterEach(async () => {
  await rm(root, { recursive: true, force: true });
});

async function writeConfig(extra: Record<string, unknown>) {
  await writeFile(
    join(project, ".hack", "hack.config.json"),
    `${JSON.stringify({
      name: "composeref",
      internal: { dns: false, tls: false },
      ...extra,
    })}\n`
  );
}

async function writeCompose(text: string) {
  await writeFile(join(project, ".hack", "docker-compose.yml"), text);
}

async function writeLayer(values: Record<string, unknown>) {
  await writeFile(
    join(project, ".hack", "hack.env.default.yaml"),
    YAML.stringify({
      version: 1,
      environment: "default",
      secretsprovider: "project_key",
      values,
    })
  );
}

/** Write the fake `op`; `body` runs after the call is recorded. */
async function fakeOp(body: string) {
  await writeFile(
    op,
    [
      "#!/bin/sh",
      "PATH=/usr/bin:/bin; export PATH",
      `printf 'call\\n' >> "${join(root, "capture", "op-calls.log")}"`,
      body,
      "",
    ].join("\n")
  );
  await chmod(op, 0o755);
}

async function opCalls(): Promise<number> {
  const text = await readFile(
    join(root, "capture", "op-calls.log"),
    "utf8"
  ).catch(() => "");
  return text.split("\n").filter((line) => line === "call").length;
}

async function hack(
  args: readonly string[],
  extraEnv: Readonly<Record<string, string>> = {}
) {
  const child = Bun.spawn([process.execPath, CLI, ...args], {
    cwd: project,
    env: privateCliEnv({
      root,
      env: {
        PATH: `${join(root, "bin")}:/usr/bin:/bin`,
        HACK_GLOBAL_CONFIG_PATH: join(root, "hack-config.json"),
        HACK_HOME: join(root, "hack-home"),
        HACK_NO_INTERACTIVE: "1",
        HACK_SECRETS_DISABLE_KEYCHAIN_FALLBACK: "1",
        HACK_OP_PATH: op,
        NO_COLOR: "1",
        ...extraEnv,
      },
    }),
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [code, stdout, stderr] = await Promise.all([
    child.exited,
    new Response(child.stdout).text(),
    new Response(child.stderr).text(),
  ]);
  return { code, all: stdout + stderr };
}

/** The recorded variables of each `docker` call whose arguments hold `word`. */
async function dockerEnv(word: string): Promise<string[][]> {
  const text = await readFile(
    join(root, "capture", "docker-env.log"),
    "utf8"
  ).catch(() => "");
  return text
    .split("end\n")
    .filter((block) => block.split("\n")[0]?.includes(` ${word}`))
    .map((block) => block.trimEnd().split("\n").slice(1));
}

/** Every file under the project, as one string, to look for a value at rest. */
async function everythingAtRest(): Promise<string> {
  const parts: string[] = [];
  const walk = async (dir: string): Promise<void> => {
    for (const entry of await readdir(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name);
      if (entry.isDirectory()) {
        await walk(path);
      } else if (entry.isFile()) {
        parts.push(await readFile(path, "utf8").catch(() => ""));
      }
    }
  };
  await walk(project);
  await walk(join(root, "hack-home")).catch(() => undefined);
  return parts.join("\n");
}

/** The distinct `NAME=...` lines of `name` among recorded variables. */
function ownName(lines: readonly string[], name: string): string[] {
  return [...new Set(lines.filter((line) => line.startsWith(`${name}=`)))];
}

function delivered(calls: readonly string[][]): string[] {
  return calls
    .flat()
    .filter((line) => line.startsWith("HACK_ENV_") && line.endsWith(VALUE));
}

test(
  "run resolves a service's reference once and delivers it under a generated name only",
  async () => {
    await writeLayer({
      global: { PLAIN: "plain-value" },
      api: { API_TOKEN: { ref: REFERENCE } },
    });
    // The caller's shell has a variable of the same name.
    const run = await hack(["run", "api", "--", "true"], {
      API_TOKEN: INHERITED,
    });
    expect({ code: run.code, all: run.all }).toMatchObject({ code: 0 });
    expect(await opCalls()).toBe(1);
    const calls = await dockerEnv("run");
    expect(calls.length).toBeGreaterThan(0);
    expect(delivered(calls).length).toBeGreaterThan(0);
    // Under its own name, where the project's Compose files could
    // substitute it, the variable is empty on every Compose call: neither
    // the resolved value nor the shell's. An ordinary global value is there.
    const all = (await dockerEnv("compose")).flat();
    expect(ownName(all, "API_TOKEN")).toEqual(["API_TOKEN="]);
    expect(all).toContain("PLAIN=plain-value");
    expect(run.all).not.toContain(VALUE);
    expect(run.all).not.toContain(VAULT_WORD);
    expect(await everythingAtRest()).not.toContain(VALUE);
  },
  TIMEOUT_MS
);

test(
  "up resolves the whole graph, each distinct reference once, and later commands start no provider",
  async () => {
    await writeLayer({
      global: { SHARED_TOKEN: { ref: REFERENCE } },
      worker: { API_TOKEN: { ref: OTHER_REFERENCE } },
    });
    const up = await hack(["up", "--detach", "--json"]);
    expect({ code: up.code, all: up.all }).toMatchObject({ code: 0 });
    // Two services share one reference; a third variable has another.
    expect(await opCalls()).toBe(2);
    const calls = await dockerEnv("up");
    expect(calls.length).toBeGreaterThan(0);
    expect(delivered(calls).length).toBeGreaterThan(0);
    const all = (await dockerEnv("compose")).flat();
    expect(ownName(all, "SHARED_TOKEN")).toEqual(["SHARED_TOKEN="]);
    expect(ownName(all, "API_TOKEN")).toEqual(["API_TOKEN="]);
    expect(up.all).not.toContain(VALUE);
    expect(await everythingAtRest()).not.toContain(VALUE);

    for (const args of [
      ["logs", "--no-follow", "api"],
      ["ps", "--json"],
      ["down", "--json"],
    ]) {
      const result = await hack(args);
      expect({ args, code: result.code, all: result.all }).toMatchObject({
        code: 0,
      });
      expect(result.all).not.toContain("E_ENV_SOURCE_UNAVAILABLE");
    }
    expect(await opCalls()).toBe(2);
    expect(delivered(await dockerEnv("down"))).toEqual([]);
    expect(delivered(await dockerEnv("logs"))).toEqual([]);
  },
  TIMEOUT_MS
);

test(
  "exec starts no provider, and its stale-env warning follows the reference text",
  async () => {
    await writeLayer({ global: {}, api: { API_TOKEN: { ref: REFERENCE } } });
    const stale = "changed since it started";
    expect((await hack(["up", "--detach", "--json"])).code).toBe(0);
    expect(await opCalls()).toBe(1);

    // `up` recorded a digest of the reference text, not of the value: exec
    // has no value to hash, and still finds the env unchanged.
    const same = await hack(["exec", "api", "--", "true"]);
    expect({ code: same.code, all: same.all }).toMatchObject({ code: 0 });
    expect(same.all).not.toContain(stale);
    expect(delivered(await dockerEnv("exec"))).toEqual([]);
    // The delivery name is set, to nothing, so Compose reads the generated
    // file without an unset variable and no inherited value gets through.
    expect(
      (await dockerEnv("exec")).flat().some((line) => EMPTY_DELIVERY.test(line))
    ).toBe(true);

    await writeLayer({
      global: {},
      api: { API_TOKEN: { ref: OTHER_REFERENCE } },
    });
    const changed = await hack(["exec", "api", "--", "true"]);
    expect(changed.code).toBe(0);
    expect(changed.all).toContain(stale);
    expect(await opCalls()).toBe(1);

    // restart resolves again and records the new reference.
    const restart = await hack(["restart", "--json"]);
    expect({ code: restart.code, all: restart.all }).toMatchObject({
      code: 0,
    });
    expect(await opCalls()).toBe(2);
    const after = await hack(["exec", "api", "--", "true"]);
    expect(after.all).not.toContain(stale);
    expect(await opCalls()).toBe(2);
    expect(await everythingAtRest()).not.toContain(VALUE);
  },
  TIMEOUT_MS
);

test(
  "a provider failure starts nothing",
  async () => {
    await writeLayer({ global: {}, api: { API_TOKEN: { ref: REFERENCE } } });
    await fakeOp("exit 3");
    for (const args of [
      ["up", "--detach", "--json"],
      ["run", "api", "--", "true"],
      ["restart", "--json"],
    ]) {
      const result = await hack(args);
      expect(result.code).not.toBe(0);
      expect(result.all).toContain("E_ENV_SOURCE_UNAVAILABLE");
      expect(result.all).toContain("API_TOKEN");
      expect(result.all).not.toContain(VAULT_WORD);
    }
    for (const word of ["up", "run", "restart", "create", "start"]) {
      expect(await dockerEnv(word)).toEqual([]);
    }
    expect(await readdir(join(project, ".hack"))).not.toContain(".internal");
  },
  TIMEOUT_MS
);

test(
  "a reference the project's own Compose files use is refused before any provider runs",
  async () => {
    await writeLayer({ global: { API_TOKEN: { ref: REFERENCE } } });
    await writeCompose(
      'services:\n  api:\n    image: alpine:3.22\n    command: ["sh", "-c", "echo ${API_TOKEN}"]\n'
    );
    const up = await hack(["up", "--detach", "--json"]);
    expect(up.code).not.toBe(0);
    expect(up.all).toContain("Compose files use one of API_TOKEN");
    expect(await opCalls()).toBe(0);
    expect(await dockerEnv("up")).toEqual([]);

    // Compose's own variable list (files it extends) counts as well.
    await writeCompose("services:\n  api:\n    image: alpine:3.22\n");
    await writeFile(join(root, "capture", "config.uses"), "API_TOKEN");
    const run = await hack(["run", "api", "--", "true"]);
    expect(run.code).not.toBe(0);
    expect(run.all).toContain("Compose files use one of API_TOKEN");
    expect(await opCalls()).toBe(0);
    expect(await dockerEnv("run")).toEqual([]);
  },
  TIMEOUT_MS
);

test(
  "a Compose file that names a generated delivery variable is refused",
  async () => {
    await writeLayer({ global: {}, api: { API_TOKEN: { ref: REFERENCE } } });
    await writeCompose(
      "services:\n  api:\n    image: alpine:3.22\n    environment:\n      COPY: ${HACK_ENV_0123456789AB}\n"
    );
    const up = await hack(["up", "--detach", "--json"]);
    expect(up.code).not.toBe(0);
    expect(up.all).toContain("names a HACK_ENV_* variable");
    expect(await opCalls()).toBe(0);
  },
  TIMEOUT_MS
);

test.each(["DOCKER_HOST", "COMPOSE_PROJECT_NAME", "HTTPS_PROXY"])(
  "a reference named %s is refused on every Compose command, with no provider",
  async (name) => {
    await writeLayer({ global: { [name]: { ref: REFERENCE } } });
    for (const args of [
      ["up", "--detach", "--json"],
      ["run", "api", "--", "true"],
      ["down"],
      ["logs", "--no-follow", "api"],
    ]) {
      const result = await hack(args);
      expect({ args, code: result.code }).toMatchObject({ args, code: 1 });
      expect(result.all).toContain(`Refusing to use ${name}`);
    }
    expect(await opCalls()).toBe(0);
    expect(await dockerEnv("up")).toEqual([]);
    expect(await dockerEnv("down")).toEqual([]);
  },
  TIMEOUT_MS
);

test(
  "a delivery variable named in a file the Compose file extends is refused",
  async () => {
    await writeLayer({ global: {}, api: { API_TOKEN: { ref: REFERENCE } } });
    // Compose's variable list for the whole model names a generated name.
    await writeFile(
      join(root, "capture", "config.uses"),
      "HACK_ENV_0123456789AB_API_TOKEN"
    );
    const up = await hack(["up", "--detach", "--json"]);
    expect(up.code).not.toBe(0);
    expect(up.all).toContain("name a HACK_ENV_* variable");
    expect(await opCalls()).toBe(0);
    expect(await dockerEnv("up")).toEqual([]);
  },
  TIMEOUT_MS
);

test(
  "a reference of a scope the Compose file does not define is not dropped",
  async () => {
    // `worker` would come from an included file; Hack cannot see that file.
    await writeCompose(
      "include:\n  - other.yml\nservices:\n  api:\n    image: alpine:3.22\n"
    );
    await writeLayer({
      global: {},
      included: { API_TOKEN: { ref: REFERENCE } },
    });
    const up = await hack(["up", "--detach", "--json"]);
    expect(up.code).not.toBe(0);
    expect(up.all).toContain("could not confirm");
    expect(await opCalls()).toBe(0);
    expect(await dockerEnv("up")).toEqual([]);
  },
  TIMEOUT_MS
);

test(
  "a reference a shared host helper reads is refused before any provider runs",
  async () => {
    await writeLayer({ global: { UPSTREAM_URL: { ref: REFERENCE } } });
    await writeConfig({
      lifecycle: {
        sharedHelpers: [
          {
            name: "proxy",
            command: ["true"],
            port: 45_999,
            upstreamEnv: "UPSTREAM_URL",
          },
        ],
      },
    });
    const up = await hack(["up", "--detach", "--json"]);
    expect(up.code).not.toBe(0);
    expect(up.all).toContain("Refusing to use UPSTREAM_URL");
    expect(await opCalls()).toBe(0);
    expect(await dockerEnv("up")).toEqual([]);
  },
  TIMEOUT_MS
);

test(
  "env files that change while the provider answers stop the command",
  async () => {
    await writeLayer({ global: {}, api: { API_TOKEN: { ref: REFERENCE } } });
    // While the provider answers, the layer is replaced by one that also
    // holds an ordinary variable.
    const layer = join(project, ".hack", "hack.env.default.yaml");
    const next = join(root, "capture", "next-layer.yaml");
    await writeFile(
      next,
      YAML.stringify({
        version: 1,
        environment: "default",
        secretsprovider: "project_key",
        values: {
          global: { ADDED: "while-waiting" },
          api: { API_TOKEN: { ref: REFERENCE } },
        },
      })
    );
    await fakeOp(`cp "${next}" "${layer}"\nprintf '%s\\n' '${VALUE}'`);
    const up = await hack(["up", "--detach", "--json"]);
    expect(up.code).not.toBe(0);
    expect(up.all).toContain("changed while this command was running");
    expect(await opCalls()).toBe(1);
    expect(await dockerEnv("up")).toEqual([]);
    expect(await readdir(join(project, ".hack"))).not.toContain(".internal");
    expect(up.all).not.toContain(VALUE);
  },
  TIMEOUT_MS
);

test(
  "a Compose input that starts using a delivery variable stops the command",
  async () => {
    await writeLayer({ global: {}, api: { API_TOKEN: { ref: REFERENCE } } });
    const uses = join(root, "capture", "config.uses");
    const name = "HACK_ENV_0123456789AB_API_TOKEN";

    // While the provider answers: a file the Compose file extends changes,
    // which only Compose's own variable list shows.
    await fakeOp(
      `printf '%s' '${name}' > "${uses}"\nprintf '%s\\n' '${VALUE}'`
    );
    const during = await hack(["up", "--detach", "--json"]);
    expect(during.code).not.toBe(0);
    expect(during.all).toContain("changed while this command was running");
    expect(await dockerEnv("up")).toEqual([]);

    // After the values are resolved: a before hook does the same.
    await rm(uses);
    await fakeOp(`printf '%s\\n' '${VALUE}'`);
    await writeConfig({
      lifecycle: {
        up: {
          before: [
            { name: "rewrite", command: `printf '%s' '${name}' > "${uses}"` },
          ],
        },
      },
    });
    const after = await hack(["up", "--detach"]);
    expect(after.code).not.toBe(0);
    expect(after.all).toContain("changed while this command was running");
    expect(await dockerEnv("up")).toEqual([]);
    expect(`${during.all}${after.all}`).not.toContain(VALUE);
  },
  TIMEOUT_MS
);

test(
  "Hack's own rewrite of the Compose file does not count as a change",
  async () => {
    await writeLayer({ global: {}, api: { API_TOKEN: { ref: REFERENCE } } });
    // With OAuth aliases on, `up` adds an alias host to this caddy label
    // after the references were resolved.
    await writeConfig({ oauth: { enabled: true } });
    const compose = [
      "services:",
      "  api:",
      "    image: alpine:3.22",
      "    labels:",
      "      caddy: api.composeref.hack",
      "  worker:",
      "    image: alpine:3.22",
      "",
    ].join("\n");
    await writeCompose(compose);
    const up = await hack(["up", "--detach", "--json"]);
    expect({ code: up.code, all: up.all }).toMatchObject({ code: 0 });
    expect(
      await readFile(join(project, ".hack", "docker-compose.yml"), "utf8")
    ).not.toBe(compose);
    expect(await opCalls()).toBe(1);
    expect(delivered(await dockerEnv("up")).length).toBeGreaterThan(0);
  },
  TIMEOUT_MS
);

test(
  "a reference in the host scope is refused when the Compose file includes others",
  async () => {
    await writeCompose(
      "include:\n  - other.yml\nservices:\n  api:\n    image: alpine:3.22\n"
    );
    await writeLayer({ global: {}, host: { API_TOKEN: { ref: REFERENCE } } });
    const up = await hack(["up", "--detach", "--json"]);
    expect(up.code).not.toBe(0);
    expect(up.all).toContain("could define a service named host");
    expect(await opCalls()).toBe(0);
    expect(await dockerEnv("up")).toEqual([]);
  },
  TIMEOUT_MS
);

test(
  "an encrypted value that cannot be opened stops the command before it prepares",
  async () => {
    await writeLayer({
      global: {},
      api: {
        API_TOKEN: { ref: REFERENCE },
        BROKEN: { secure: "synthetic-not-a-ciphertext" },
      },
    });
    await writeFile(join(project, ".hack.secret.key"), "synthetic-key\n");
    const up = await hack(["up", "--detach", "--json"]);
    expect(up.code).not.toBe(0);
    expect(await opCalls()).toBe(0);
    expect(await dockerEnv("up")).toEqual([]);
    expect(await readdir(join(project, ".hack"))).not.toContain(".internal");
  },
  TIMEOUT_MS
);

test(
  "down hooks run without the reference, and down says so",
  async () => {
    await writeLayer({ global: { SHARED_TOKEN: { ref: REFERENCE } } });
    const seen = join(root, "capture", "down-hook-env.log");
    await writeConfig({
      lifecycle: {
        down: {
          before: [
            {
              name: "record",
              command: `printf '%s\\n' "token=[\${SHARED_TOKEN-unset}]" > "${seen}"`,
            },
          ],
        },
      },
    });
    const down = await hack(["down"], { SHARED_TOKEN: INHERITED });
    expect({ code: down.code, all: down.all }).toMatchObject({ code: 0 });
    expect(down.all).toContain("do not receive external secret references yet");
    // Set, to nothing: not the shell's value of the same name.
    expect(await readFile(seen, "utf8")).toBe("token=[]\n");
    expect(await opCalls()).toBe(0);
  },
  TIMEOUT_MS
);

test(
  "an unattended start starts no provider and no service",
  async () => {
    await writeLayer({ global: {}, api: { API_TOKEN: { ref: REFERENCE } } });
    const up = await hack(["up", "--detach", "--json"], {
      HACK_AUTOSTART_LOGIN: "1",
    });
    expect(up.code).not.toBe(0);
    expect(await opCalls()).toBe(0);
    expect(await dockerEnv("up")).toEqual([]);
    expect(up.all).not.toContain(VAULT_WORD);
  },
  TIMEOUT_MS
);

test(
  "lifecycle commands do not receive a reference, and the command says so",
  async () => {
    await writeLayer({ global: { SHARED_TOKEN: { ref: REFERENCE } } });
    const seen = join(root, "capture", "hook-env.log");
    await writeConfig({
      lifecycle: {
        up: {
          before: [
            {
              name: "record",
              command: `printf '%s\\n' "token=\${SHARED_TOKEN:-unset}" > "${seen}"`,
            },
          ],
        },
      },
    });
    const up = await hack(["up", "--detach"]);
    expect({ code: up.code, all: up.all }).toMatchObject({ code: 0 });
    expect(up.all).toContain("do not receive external secret references yet");
    expect(up.all).toContain("SHARED_TOKEN");
    expect(await readFile(seen, "utf8")).toBe("token=unset\n");
    expect(delivered(await dockerEnv("up")).length).toBeGreaterThan(0);
    expect(up.all).not.toContain(VALUE);
  },
  TIMEOUT_MS
);

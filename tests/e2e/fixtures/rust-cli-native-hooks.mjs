// Runs inside the isolated Docker fixture in rust-cli-native-start.sh.

import {
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  writeFileSync,
} from "node:fs";
import { isDeepStrictEqual } from "node:util";

const read = (p) => JSON.parse(readFileSync(p));
const store = `${process.cwd()}/.hack/.internal/native-compose`;
const slot = () =>
  `${store}/${readdirSync(store).find((v) => v.length === 64)}`;
const state = () => read(`${slot()}/receipt.json`);
const check = (condition, name) => {
  if (!condition) {
    throw new Error(name);
  }
};

const invokeAt = async (cwd, args, who) => {
  writeFileSync("/tmp/actions", "");
  const child = Bun.spawn([`/opt/${who}/hack`, ...args.split(" ")], {
    cwd,
    env: { ...process.env, HACK_RUNTIME_BACKEND: "compose" },
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
  });
  const [rc, out, err] = await Promise.all([
    child.exited,
    child.stdout.text(),
    child.stderr.text(),
  ]);
  check(rc !== 127 && !child.signalCode, `unexpected dispatch ${args}`);
  return {
    rc,
    out: out && args.endsWith("--json") ? JSON.parse(out) : out,
    err,
    probed: !!readFileSync("/tmp/actions", "utf8").trim(),
  };
};
const hook = (shell) => ({ name: "setup", command: { shell } });
let paired = 0;
async function compare(host, args, kind) {
  let expected;
  for (const who of ["ref", "rust"]) {
    const cwd = `/tmp/host-${who}-${paired}`;
    mkdirSync(`${cwd}/.hack`, { recursive: true });
    const doc = {
      schema_version: 1,
      name: "preview",
      services: { web: { image: "example/web:1" } },
      host,
    };
    writeFileSync(`${cwd}/.hack/hack.config.json`, JSON.stringify(doc));
    if (kind === "layers") {
      writeFileSync(
        `${cwd}/.hack/hack.env.default.yaml`,
        "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    SAMPLE: from-global\n  host:\n    SAMPLE: from-host\n  web:\n    SAMPLE: from-service\n",
        { mode: 0o600 }
      );
    }
    for (const n of ["stopped", "order"]) {
      writeFileSync(`/tmp/${n}`, "");
    }
    writeFileSync("/tmp/mode", "ok");
    const { rc, out, err, probed } = await invokeAt(cwd, args, who);
    const own = `${cwd}/.hack/.internal/native-compose`;
    const path = existsSync(own)
      ? `${own}/${readdirSync(own).find((s) => s.length === 64)}`
      : null;
    const receipt =
      path && existsSync(`${path}/receipt.json`)
        ? read(`${path}/receipt.json`)
        : null;
    const image = receipt?.current
      ? read(
          path +
            "/generations/" +
            receipt.current.generationId +
            "/compose.json"
        ).services.web.environment?.SAMPLE
      : null;
    const item = {
      rc,
      error: out?.error,
      err: rc ? err : "",
      probed,
      pending: !!receipt?.beforeHooks,
      order: readFileSync("/tmp/order", "utf8").trim(),
      image,
    };
    check(!item.pending, "completed hook intent");
    if (kind === "contract") {
      check(!item.order, "unexpected host action");
    }
    if (who === "ref") {
      expected = item;
    } else {
      check(isDeepStrictEqual(expected, item), `host case ${paired} ${args}`);
    }
  }
  ++paired;
  return expected;
}
const effect = hook("echo before >>/tmp/order; exit 7");
for (const host of [
  { up: { before: [effect] } },
  { up: { after: [effect] } },
  { processes: { watch: { command: { exec: ["true"] } } } },
  { down: { before: [effect] } },
  {},
  { up: { before: [] } },
  { up: { before: [hook("exit 80")] } },
]) {
  const startup =
    host.processes ||
    !Object.keys(host).length ||
    host.up?.before?.length === 0;
  for (const args of startup
    ? ["up -d --json", "up -d", "restart --json", "run web -- true"]
    : ["run web -- true"]) {
    await compare(host, args, "contract");
  }
}
for (const shell of [
  "echo private-test >&2; exit 80",
  "printf 'HACK_HINT: hello\\nordinal\\n' >&2;exit 80",
  "exit 124",
  "exit 130",
  "exit 1",
  "exit 0",
]) {
  for (const args of [
    "up -d --json",
    "up -d",
    "restart --path . --env qa --branch test",
  ]) {
    await compare({ up: { before: [hook(shell)] } }, args, "before");
  }
}
const docs = [
  'set -eu; echo once >> /tmp/order; test "$SAMPLE" = from-host; test "$LITERAL" = chosen; set +u; test -z "$HACK_ENV_SECRET_KEY"; set -u; sed -i \'s/from-service/updated/\' .hack/hack.env.default.yaml',
  'set -eu; echo once >> /tmp/order; sed -i \'s/"name":"preview"/"name":"changed"/\' .hack/hack.config.json',
  'set -eu; echo once >> /tmp/order; sed -i \'s/"name":"setup"/"name":"changed"/\' .hack/hack.config.json',
  'set -eu; echo once >> /tmp/order; test "$SAMPLE" = from-host; exit 23',
  'set -eu; echo once >> /tmp/order; test "$SAMPLE" = from-host; test "$COPY" = from-host; echo second >>/tmp/order',
];

for (const [i, shell] of docs.entries()) {
  for (const args of ["up -d --json", "restart --json"]) {
    const environment = {
      LITERAL: { literal: "chosen" },
      COPY: { env_ref: "SAMPLE" },
    };
    const result = await compare(
      {
        up: {
          before: [
            { ...hook(shell), environment },
            {
              name: "next",
              command: { exec: ["sh", "-ec", "echo next >>/tmp/order"] },
            },
          ],
        },
      },
      args,
      "layers"
    );
    check(result.rc === [0, 1, 1, 23, 0][i], `exit ${i}`);
    check(
      result.image === ["updated", null, null, null, "from-service"][i],
      `recompiled workload ${i}`
    );
    check(
      result.order ===
        [
          "once\nnext",
          "once\nnext",
          "once\nnext",
          "once",
          "once\nsecond\nnext",
        ][i],
      `hook order ${i}`
    );
    if (result.rc) {
      check(!result.probed, "no engine after failure");
    }
  }
}
check(paired === 44, "paired startup count");
{
  const cwd = process.cwd();
  const hook = {
    name: "prepare",
    command: { shell: "printf once >> /tmp/starts; exit 0" },
  };
  const doc = {
    schema_version: 1,
    name: "pre",
    services: { web: { image: "example/web:1" } },
    host: { up: { before: [hook] } },
  };
  writeFileSync(".hack/hack.config.json", JSON.stringify(doc));
  writeFileSync("/tmp/actions", "");
  writeFileSync("/tmp/stopped", "");
  writeFileSync("/tmp/mode", "ok");
  const invoke = (args, who = "ref") => invokeAt(cwd, args, who);
  check((await invoke("up -d --json")).rc === 0, "seed");
  let hookPairs = 0;
  const base = state();
  for (const cold of [false, true]) {
    const row = {
      ...base,
      beforeHooks: { token: "e".repeat(32), phase: "before" },
    };
    if (cold) {
      row.version = 1;
      row.current = null;
      row.stopped = true;
      row.engine = undefined;
      row.stateVersion = undefined;
      row.storage = undefined;
    }
    writeFileSync(`${slot()}/receipt.json`, JSON.stringify(row));
    doc.host = undefined;
    writeFileSync(".hack/hack.config.json", JSON.stringify(doc));
    for (const args of [
      "up -d --json",
      "restart --json",
      "run web -- true",
      "up -d",
      "up -d --path .",
      "restart",
      "exec web -- true",
      "ps --json",
    ]) {
      const a = await invoke(args),
        b = await invoke(args, "rust");
      check(isDeepStrictEqual(a, b), `uncertain hook ${args}`);
      check(readFileSync("/tmp/starts", "utf8") === "once", "no replay");
      ++hookPairs;
    }
  }
  check(hookPairs === 16, "interrupted case count");
}
console.log("44 hook comparisons and 16 interrupted state comparisons passed.");
// Hooks borrow the controlling terminal even in non-interactive mode.

for (let attempt = 0; attempt < 2; attempt++) {
  for (const who of ["ref", "rust"]) {
    const cwd = `/tmp/hook-tty-${who}-${attempt}`;
    mkdirSync(`${cwd}/.hack`, { recursive: true });
    const shell =
      "set -eu; test -t 0; stty -echo; printf 'listening\\n'; read -r line; test \"$line\" = ping; echo accepted > /tmp/ack-" +
      who +
      "-" +
      attempt +
      "; exit 7";
    const doc = {
      schema_version: 1,
      name: "preview",
      services: { web: { image: "example/web:1" } },
      host: { up: { before: [{ name: "ask", command: { shell } }] } },
    };
    writeFileSync(`${cwd}/.hack/hack.config.json`, JSON.stringify(doc));
    writeFileSync("/tmp/actions", "");
    const child = Bun.spawn(
      [
        "script",
        "-qefc",
        "s=$(stty -g); /opt/" +
          who +
          '/hack up -d; rc=$?; read -r p comm status ppid group session tty fg x </proc/$$/stat || exit 94; test "$group" -gt 1 && test "$fg" = "$group" || exit 93; test "$(stty -g)" = "$s" || exit 92; exit $rc',
        "/dev/null",
      ],
      {
        cwd,
        env: {
          ...process.env,
          HACK_COMPOSE_STARTUP_TIMEOUT_MS: "2200",
          HACK_RUNTIME_BACKEND: "compose",
        },
        stdin: "pipe",
        stdout: "pipe",
        stderr: "pipe",
      }
    );
    child.stdin.write("ping\n");
    await child.stdin.flush();
    const [rc, out, err] = await Promise.all([
      child.exited,
      child.stdout.text(),
      child.stderr.text(),
    ]);
    check(
      rc === 7 &&
        existsSync(`/tmp/ack-${who}-${attempt}`) &&
        out.includes("listening") &&
        !readFileSync("/tmp/actions", "utf8").trim() &&
        !err,
      `foreground hook and terminal restoration ${who}`
    );
  }
}

// Reject late changes, lost readiness and a failed after hook.
{
  let n = 0;
  for (const [k, act] of [
    "true",
    "exit 7",
    "printf 'HACK_HINT: finish\\n' >&2; exit 80",
    "sed -i 's/example\\/web:1/example\\/web:2/' .hack/hack.config.json",
    "sed -i s/from-service/changed/ .hack/hack.env.default.yaml",
    "touch /tmp/stopped; echo stopped >/tmp/stopped",
    "echo old > /tmp/mode",
    'sed -i \'s/"setup"/"changed"/\' .hack/hack.config.json; exit 7',
  ].entries()) {
    for (const args of [
      "up -d --json",
      "restart --json",
      "up -d --path . --branch test",
      "restart --env base",
    ]) {
      let expected;
      for (const who of ["ref", "rust"]) {
        const cwd = `/tmp/after-${who}-${n}`;
        mkdirSync(`${cwd}/.hack`, { recursive: true });
        writeFileSync("/tmp/mode", "ok");
        writeFileSync("/tmp/stopped", "");
        writeFileSync("/tmp/order", "");
        const shell =
          'set -eu; grep -q \'"phase":"after"\' .hack/.internal/native-compose/*/receipt.json; test "$SAMPLE" = from-host; printf x >> /tmp/order; ' +
          act;
        const host = {
          up: {
            before: [
              { name: "first", command: { shell: "printf b >>/tmp/order" } },
            ],
            after: [
              { name: "setup", command: { shell } },
              { name: "next", command: { shell: "printf y >> /tmp/order" } },
            ],
          },
        };
        writeFileSync(
          `${cwd}/.hack/hack.env.default.yaml`,
          "version: 1\nsecretsprovider: project_key\nvalues:\n  global:\n    SAMPLE: from-global\n  host:\n    SAMPLE: from-host\n  web:\n    SAMPLE: from-service\n",
          { mode: 0o600 }
        );
        writeFileSync(
          `${cwd}/.hack/hack.config.json`,
          JSON.stringify({
            schema_version: 1,
            name: "preview",
            services: { web: { image: "example/web:1" } },
            host,
          })
        );
        const { rc, out, err, probed } = await invokeAt(cwd, args, who);
        const dir = `${cwd}/.hack/.internal/native-compose`;
        const rec = read(
          dir +
            "/" +
            readdirSync(dir).find((s) => s.length === 64) +
            "/receipt.json"
        );
        const item = {
          rc,
          err: rc ? err : "",
          error: out?.error,
          probed,
          hook: rec.beforeHooks?.phase,
          order: readFileSync("/tmp/order", "utf8"),
          pending: rec.pending?.operation,
          current: !!rec.current,
        };
        if (who === "ref") {
          expected = item;
        } else {
          check(isDeepStrictEqual(expected, item), `after hook ${k} ${args}`);
          ++n;
        }
      }
    }
  }
  check(n === 32, "after hook count");
}
// An interrupted hook retains its phase and must not run again.
{
  const cwd = "/tmp/journal-check";
  mkdirSync(`${cwd}/.hack`, { recursive: true });
  const baseDir = `${cwd}/.hack/.internal/native-compose`;
  const owned = () =>
    `${baseDir}/${readdirSync(baseDir).find((v) => v.length === 64)}`;
  const saved = () => read(`${owned()}/receipt.json`);
  writeFileSync("/tmp/mode", "ok");
  writeFileSync("/tmp/stopped", "");
  const shell =
    'set -eu; grep -q \'"phase":"after"\' .hack/.internal/native-compose/*/receipt.json; printf x >> /tmp/order; exit 7';
  writeFileSync(
    `${cwd}/.hack/hack.config.json`,
    JSON.stringify({
      schema_version: 1,
      name: "preview",
      services: { web: { image: "example/web:1" } },
      host: { up: { after: [{ name: "setup", command: { shell } }] } },
    })
  );

  check((await invokeAt(cwd, "up -d --json", "ref")).rc === 7, "seed pending");
  const row = saved();
  let count = 0;
  for (const mode of [
    "pending",
    "marked",
    "before",
    "warm",
    "down.before",
    "down.after",
  ]) {
    const current = { ...row };
    const { operation, token, ...anchor } = row.pending;
    const marked = {
      phase: "after",
      token: "e".repeat(32),
      operation: "up",
      pendingToken: token,
      generationId: anchor.generationId,
    };
    if (mode === "before") {
      Object.assign(current, {
        current: anchor,
        pending: null,
        stopped: false,
        beforeHooks: { phase: "before", token: "e".repeat(32) },
      });
    } else if (mode === "marked") {
      current.beforeHooks = marked;
    } else if (mode === "warm") {
      Object.assign(current, {
        current: anchor,
        stopped: false,
        beforeHooks: marked,
      });
    } else if (mode.startsWith("down.")) {
      Object.assign(current, {
        current: anchor,
        stopped: false,
        pending: { ...row.pending, operation: "down" },
        beforeHooks: { ...marked, operation: "down", phase: mode },
      });
    }
    for (const args of [
      "up -d --json",
      "up -d",
      "restart --json",
      "exec web -- true",
      "ps --json",
      "ps",
      "down --json",
      "down --recover --json",
      "down --recover",
      "down --recover --remove-data --yes --json",
    ]) {
      let expected;
      for (const who of ["ref", "rust"]) {
        writeFileSync("/tmp/stopped", "");
        writeFileSync(`${owned()}/receipt.json`, JSON.stringify(current));
        const { rc, err, out, probed } = await invokeAt(cwd, args, who);
        const rec = saved();
        const item = {
          rc,
          err,
          out:
            typeof out === "string"
              ? out.replace(/[0-9][0-9.]*[ms]+/g, "@")
              : out,
          probed,
          marked: rec.beforeHooks?.phase,
          pending: rec.pending?.operation,
          recovery: !!rec.pending?.recoveryToken,
          stopped: rec.stopped,
        };
        if (who === "ref") {
          expected = item;
        } else {
          check(
            isDeepStrictEqual(expected, item),
            `pending hook ${mode} ${args}`
          );
          ++count;
        }
      }
    }
  }
  check(count === 60, "journal count");
}
// Reacquire the saved overlay and retain failed stops for explicit recovery.
{
  const cases = [
    "ok",
    "base",
    "qa",
    "recover",
    "remove",
    "early",
    "late",
    "late80",
    "edit",
    "save",
    "editEarly",
    "editLate",
    "repeat",
    "early80",
    "editEnv",
  ];
  let n = 0;
  for (const mode of cases) {
    for (const shape of ["json", "text"]) {
      let ref;
      for (const who of ["ref", "rust"]) {
        const cwd = `/tmp/stop-${mode}-${shape}-${who}`;
        mkdirSync(`${cwd}/.hack`, { recursive: true });
        for (const key of ["actions", "order", "stopped"]) {
          writeFileSync(`/tmp/${key}`, "");
        }
        writeFileSync("/tmp/mode", "ok");
        const first = (phase) =>
          'set -eu; grep -q \'"phase":"down.' +
          phase +
          '"\' .hack/.internal/native-compose/*/receipt.json; test "$SAMPLE" = from-host; ' +
          (phase === "before"
            ? "test ! -e /tmp/stopped; printf b >>/tmp/order; "
            : "test -f /tmp/stopped; printf a >>/tmp/order; ");
        const edit = "sed -i s/example-web/changed-web/ .hack/hack.config.json";
        const hook = (name, shell) => ({ name, command: { shell } });
        const before =
          first("before") +
          ({ early: "exit 7", early80: "exit 80", editEarly: edit }[mode] ??
            "true");
        const after =
          first("after") +
          ({ late: "exit 23", late80: "exit 80", editLate: edit }[mode] ??
            "true");
        const file = `${cwd}/.hack/hack.config.json`;
        const doc = {
          schema_version: 1,
          name: "preview",
          services: { web: { image: "example-web:1" } },
          host: {
            down: {
              before: [
                hook("pre", before),
                hook("tail1", "printf B >>/tmp/order"),
              ],
              after: [
                hook("post", after),
                hook("tail2", "printf A >>/tmp/order"),
              ],
            },
          },
        };
        writeFileSync(file, JSON.stringify(doc));
        const envFile = `${cwd}/.hack/hack.env.default.yaml`;
        writeFileSync(
          envFile,
          "version: 1\nsecretsprovider: project_key\nvalues:\n  host:\n    SAMPLE: from-host\n",
          { mode: 0o600 }
        );
        const startup =
          { base: "up -d --env base --json", qa: "restart --env qa --json" }[
            mode
          ] ?? "up -d --json";
        const start = await invokeAt(cwd, startup, who);
        check(start.rc === 0, `hook binding start ${mode}`);
        const own = `${cwd}/.hack/.internal/native-compose`;
        const dir = `${own}/${readdirSync(own).find((x) => x.length === 64)}`;
        const rec = () => read(`${dir}/receipt.json`);
        const bind = read(
          `${dir}/generations/${rec().current.generationId}/compose.json`
        )["x-hack-native-down-hooks"];
        bind.inputRevision = undefined;
        if (mode === "edit" || mode === "save") {
          writeFileSync(
            file,
            JSON.stringify(doc).replace("example-web", "changed-web")
          );
        }
        if (mode === "editEnv") {
          writeFileSync(
            envFile,
            readFileSync(envFile, "utf8").replace("from-host", "changed")
          );
        }
        const chosen =
          {
            recover: "down --recover --json",
            save: "down --recover --json",
            remove: "down --remove-data --yes --json",
          }[mode] ?? "down --json";
        const args = shape === "json" ? chosen : chosen.replace(" --json", "");
        let item;
        for (let it = 0; it < (mode === "repeat" ? 2 : 1); it++) {
          const { rc, out, err, probed } = await invokeAt(cwd, args, who);
          const row = rec();
          item = {
            rc,
            err,
            bind,
            error: out?.error,
            stopped: row.stopped,
            pending: row.pending?.operation,
            hook: row.beforeHooks?.phase,
            step: readFileSync("/tmp/order", "utf8"),
            down: readFileSync("/tmp/actions", "utf8").includes("compose down"),
            probed,
            skipped: out?.data?.hostHooksSkipped,
          };
        }
        if (who === "ref") {
          ref = item;
        } else {
          check(isDeepStrictEqual(item, ref), `down hook ${mode} ${shape}`);
          ++n;
        }
      }
    }
  }
  check(n === 30, "shutdown count");
}
console.log(
  "32 after-hook, 60 receipt and 30 shutdown comparisons plus host PTYs passed."
);

{
  const binding = {
    kind: "external",
    protocol: "https",
    hostname: "edge.example.invalid",
    port: 8443,
  };
  const first = "https://edge.example.invalid:8443";
  const changed = "https://edge.example.invalid:9999";
  const external = { endpoint: { kind: "host_binding", name: "external" } };
  const local = {
    endpoint: { kind: "service", name: "web", protocol: "http", port: 8080 },
  };
  const missing = { env_ref: "UNDEFINED_HERE" };
  const bad = { "bad/name~1": { literal: "should-not-appear" } };
  const entrypoint = { exec: ["tool"] };
  const override = (fields) => ({
    schema_version: 1,
    host_bindings: { external: { ...binding, port: 9999, ...fields } },
  });
  const edit = (content, path = "hack.config.json") =>
    `printf '%s' '${content}' > .hack/${path}`;
  const replace = (value) => edit(JSON.stringify(value), "hack.local.json");
  const invalidHost = { kind: "host", protocol: "http", port: 80 };
  const tcp = { ...binding, protocol: "tcp" };
  const unavailable = {
    networks: { inner: {}, outer: {} },
    services: {
      web: {
        image: "example/web:1",
        networks: { outer: {} },
        environment: { EDGE: { endpoint: { ...local.endpoint, name: "db" } } },
      },
      db: { image: "example/db:1", networks: { inner: {} } },
    },
  };
  // Successful service inputs, and the hook trace expected even on a refusal.
  const cases = [
    ["service", { env: { EDGE: local }, url: "http://web:8080" }],
    ["external", { url: first }],
    ["local override", { overlay: override(), url: changed }],
    ["unused", { env: {}, ok: true }],
    ["host endpoint", { binding: invalidHost }],
    [
      "tcp service",
      { env: { EDGE: { endpoint: { ...local.endpoint, protocol: "tcp" } } } },
    ],
    ["tcp external", { binding: tcp }],
    ["no common bridge", { extra: unavailable }],
    ["missing", { env: { EDGE: missing } }],
    ["invalid name", { env: bad }],
    ["missing image command", { web: { entrypoint } }],
    [
      "job entrypoint",
      { extra: { jobs: { task: { image: "example/job:1", entrypoint } } } },
    ],
    ["before", { phase: "before", url: first, trace: first }],
    ["after", { phase: "after", url: first, trace: first }],
    ["shutdown", { phase: "down", url: first }],
    ["guest url on host", { hookEnv: { EDGE: local } }],
    ["missing in hook", { hookEnv: { EDGE: missing } }],
    ["invalid name in hook", { hookEnv: bad }],
    ["tcp on host", { hookEnv: { EDGE: external }, binding: tcp, env: {} }],
    ["invalid before dispatch", { phase: "before", binding: tcp }],
    ["override from hook", { change: replace(override()), url: changed }],
    ["late tcp", { change: replace(override({ protocol: "tcp" })) }],
    [
      "late host",
      { change: replace(override({ ...invalidHost, hostname: undefined })) },
    ],
    ["lost schema", { change: edit("{}") }],
    ["invalid schema", { change: edit('{"schema_version":1}') }],
    ["conflict", { change: "touch .hack/docker-compose.yml" }],
    ["invalid json", { change: edit("{") }],
    ["invalid overlay", { change: edit("{", "hack.local.json") }],
    ["unknown field", { change: replace({ schema_version: 1, extra: true }) }],
    [
      "late bad name",
      { change: 'sed -i \'s/"EDGE":/"bad-name":/g\' .hack/hack.config.json' },
    ],
    [
      "late unknown input",
      {
        change: edit(
          JSON.stringify({
            schema_version: 1,
            name: "preview",
            services: {
              web: { image: "example/web:1", environment: { KEY: missing } },
            },
          })
        ),
      },
    ],
    [
      "late image command",
      {
        change:
          'sed -i \'s/"web":{/"web":{"entrypoint":{"exec":["echo"]},/\' .hack/hack.config.json',
      },
    ],
  ];
  const setup = (cwd, options) => {
    const dir = `${cwd}/.hack`;
    mkdirSync(dir, { recursive: true });
    const doc = {
      schema_version: 1,
      name: "preview",
      host_bindings: { external: options.binding ?? binding },
      services: {
        web: {
          image: "example/web:1",
          environment: options.env ?? { EDGE: external },
          ...options.web,
        },
      },
      ...options.extra,
    };
    if (options.phase || options.hookEnv || options.change) {
      const down = options.phase === "down";
      const phase = options.phase === "after" ? "after" : "before";
      const script = ["printf '%s' \"$EDGE\" >> /tmp/order", options.change]
        .filter(Boolean)
        .join("; ");
      const action = {
        ...hook(script),
        environment: options.hookEnv ?? { EDGE: external },
      };
      doc.host = { [down ? "down" : "up"]: { [phase]: [action] } };
    }
    if (options.overlay) {
      writeFileSync(`${dir}/hack.local.json`, JSON.stringify(options.overlay));
    }
    writeFileSync(`${dir}/hack.config.json`, JSON.stringify(doc));
    for (const key of ["actions", "order", "stopped"]) {
      writeFileSync(`/tmp/${key}`, "");
    }
    writeFileSync("/tmp/mode", "ok");
  };
  function rendered(cwd) {
    const dir = `${cwd}/.hack/.internal/native-compose`;
    if (!existsSync(dir)) {
      return;
    }
    const owner = `${dir}/${readdirSync(dir).find((s) => s.length === 64)}`;
    if (!existsSync(`${owner}/receipt.json`)) {
      return;
    }
    const rec = read(`${owner}/receipt.json`);
    if (!rec.current) {
      return;
    }
    return read(`${owner}/generations/${rec.current.generationId}/compose.json`)
      .services.web.environment?.EDGE;
  }
  let n = 0;
  for (const [name, options] of cases) {
    for (const args of [
      "up -d --json",
      "up -d",
      "restart --json",
      "run web -- true",
    ]) {
      let expected;
      for (const who of ["ref", "rust"]) {
        const label = `${who} ${name} ${args}`;
        const cwd = `/tmp/endpoint-${n}-${who}`;
        setup(cwd, options);
        const { rc, probed, out, err } = await invokeAt(cwd, args, who);
        const trace = readFileSync("/tmp/order", "utf8");
        const url = rendered(cwd);
        const item = {
          rc,
          probed,
          trace,
          url,
          error: out?.error,
          err: rc ? err : "",
        };
        check(
          !JSON.stringify([out, err]).includes("should-not-appear"),
          `private input ${label}`
        );
        if (args === "up -d --json") {
          const ok = Boolean(options.url || options.ok);
          check(rc === (ok ? 0 : 1) && probed === ok, `dispatch ${label}`);
          check(url === options.url, `rendered endpoint ${label}`);
          check(
            trace === (options.change ? first : (options.trace ?? "")),
            `hook replay ${label}`
          );
        }
        if (who === "ref") {
          expected = item;
        } else {
          check(isDeepStrictEqual(item, expected), `render refusal ${label}`);
          ++n;
        }
      }
    }
  }
  check(n === 128, "endpoint count");
  console.log(`${n} endpoint and render comparisons passed.`);
}

{
  // The provider stub is a tripwire. Native planning must never send it a
  // locator, even if the authored service overrides the managed variable.
  writeFileSync(
    `${process.env.HOME}/bin/op`,
    "#!/bin/sh\ntouch /tmp/provider-called\nexit 79\n",
    { mode: 0o700 }
  );
  const external = "{ref: op://fixture/alpha/text}";
  const hidden = `${external}\n  web:\n    DEMO: local`;
  const sealed = "{secure: SYNTHETIC}";
  const metadata = "E_CONFIG_INVALID";
  const unavailable = "E_ENV_SOURCE_UNAVAILABLE";
  const retained = "E_COMPOSE_FAILED";
  const cases = [
    ["global", external, metadata],
    ["workload", `ordinary\n  web:\n    OTHER: ${external}`, metadata],
    ["inactive", `ordinary\n  unused:\n    OTHER: ${external}`],
    ["override", external, metadata],
    ["hidden", hidden, unavailable],
    ["removed", `${external}\n  web:\n    DEMO: null`, unavailable],
    ["hidden override", hidden, unavailable],
    ["unused host", `ordinary\n  host:\n    OTHER: ${external}`],
    ["host", `ordinary\n  host:\n    OTHER: ${external}`, metadata],
    ["before", hidden, metadata],
    ["late", "ordinary", metadata],
    ["sealed", sealed, retained],
    ["sealed override", sealed, retained],
    ["sealed before", sealed, retained],
    ["both", `${external}\n  web:\n    OTHER: ${sealed}`, metadata],
    ["missing", external, metadata],
  ];
  const prepare = (cwd, name, entries) => {
    const dir = `${cwd}/.hack`;
    mkdirSync(dir, { recursive: true });
    const web = { image: "example/web:1" };
    const doc = { schema_version: 1, name: "preview", services: { web } };
    if (name.endsWith("override")) {
      web.environment = { DEMO: { literal: "fixed" } };
    }
    if (name === "missing") {
      web.environment = { CHECK: { env_ref: "ABSENT" } };
    }
    if (["host", "before", "late", "sealed before"].includes(name)) {
      if (name === "late") {
        writeFileSync(
          `${cwd}/generate`,
          `sed -i 's|ordinary|${external}|' .hack/hack.env.default.yaml\n`
        );
      }
      const change = name === "late" ? "; /bin/sh ./generate" : "";
      doc.host = {
        up: { before: [hook(`echo called >> /tmp/order${change}`)] },
      };
    }
    for (const file of ["actions", "stopped", "order"]) {
      writeFileSync(`/tmp/${file}`, "");
    }
    writeFileSync("/tmp/mode", "ok");
    writeFileSync(`${dir}/hack.config.json`, JSON.stringify(doc));
    writeFileSync(
      `${dir}/hack.env.default.yaml`,
      `version: 1\nenvironment: default\nsecretsprovider: project_key\nvalues:\n  global:\n    DEMO: ${entries}\n`,
      { mode: 0o600 }
    );
  };
  let total = 0;
  for (const [name, entries, failure] of cases) {
    for (const args of [
      "config plan --json",
      "config plan",
      "up -d --json",
      "up -d",
      "restart --json",
      "run web -- true",
    ]) {
      let expected;
      for (const who of ["ref", "rust"]) {
        const cwd = `/tmp/env-${total}-${who}`;
        prepare(cwd, name, entries);
        const { rc, out, err, probed } = await invokeAt(cwd, args, who);
        const trace = readFileSync("/tmp/order", "utf8");
        const item = {
          rc,
          error: out?.error,
          err: rc ? err : "",
          probed,
          trace,
        };
        const label = `${who} ${name} ${args}`;
        check(
          !existsSync("/tmp/provider-called"),
          `unexpected provider ${label}`
        );
        check(
          !JSON.stringify([out, err]).includes("op://"),
          `reference disclosed ${label}`
        );
        if (args === "up -d --json") {
          check(
            rc === (failure ? 1 : 0) && item.error?.code === failure,
            `environment result ${label}`
          );
          check(
            trace === (name === "late" ? "called\n" : ""),
            `host execution ${label}`
          );
          check(
            probed === (failure !== metadata && name !== "sealed before"),
            `Docker admission ${label}`
          );
        }
        if (who === "ref") {
          expected = item;
        } else {
          check(
            isDeepStrictEqual(item, expected),
            `managed difference ${label}`
          );
          ++total;
        }
      }
    }
  }
  check(total === 96, "managed count");
  console.log(`${total} authored managed environment comparisons passed.`);
}

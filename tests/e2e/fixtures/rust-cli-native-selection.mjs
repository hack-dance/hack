// Each comparison has a fresh checkout and private receipt. The test image
// has only a scripted Docker CLI. No daemon or host config is mounted.
import { spawnSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { isDeepStrictEqual } from "node:util";

const template = {
  schema_version: 1,
  name: "preview",
  services: { web: { image: "example/web:1", pull_policy: "never" } },
  worktree: { auto_branch: false },
};
const route = {
  domain: "dev.test",
  aliases: {},
  http: {
    app: { service: "web", port: 3000, protocol: "http", hostname: "project" },
  },
};
const cfg = { configs: { binary: { file: "binary" } } };
const files = {
  ...cfg,
  services: {
    web: {
      ...template.services.web,
      mounts: [
        { config: "binary", target: "/etc/binary", access: "read-only" },
      ],
    },
  },
};
const secrets = {
  secrets: { token: { env_ref: "TOKEN" } },
  services: {
    web: {
      ...template.services.web,
      mounts: [{ secret: "token", target: "/run/token", access: "read-only" }],
    },
  },
};
const open = { open: { prefer: "auto" } };
const hook = {
  host: {
    up: {
      before: [
        {
          name: "hook",
          command: { exec: ["/bin/sh", "-c", "echo BAD > /tmp/actionbad"] },
        },
      ],
    },
  },
};
const trials = {
  routes: { routes: route },
  files,
  secrets,
  cfg,
  built: {
    ...files,
    services: {
      web: { build: { context: "." }, mounts: files.services.web.mounts },
    },
  },
  routedfile: { ...files, routes: route },
  routedhook: { ...hook, routes: route },
  filehook: { ...hook, ...files },
  withMode: {
    ...cfg,
    services: {
      web: {
        ...template.services.web,
        mounts: [{ ...files.services.web.mounts[0], mode: "0400" }],
      },
    },
  },
  inactive: {
    ...files,
    profiles: ["hold"],
    jobs: { init: { build: { context: "." }, profiles: ["hold"] } },
  },
  open,
  empty: { configs: {} },
  dev: { open: { prefer: "dev" }, dev_host: "sample.hack.local" },
  oauth: { oauth: { enabled: true } },
  custom: { dev_host: "sample.hack", oauth: { enabled: true, tld: " ZZ " } },
  unmanaged: { dev_host: "override.test", oauth: { enabled: true } },
  pinned: { ...open, oauth: { enabled: true } },
};

const check = (condition, message) => {
  if (!condition) {
    throw new Error(message);
  }
};
const read = (path) => JSON.parse(readFileSync(path, "utf8"));
const work = "/tmp/selection";
const config = `${work}/.hack/hack.config.json`;
const journal = `${work}/.hack/.internal/native-compose`;
const one = [
  "run",
  "web",
  "--workdir",
  "/tmp",
  "--",
  "/bin/echo",
  "one arg",
  "-it",
];
const hasBranch = new Set(["dev", "oauth", "custom", "unmanaged", "pinned"]);
const startable = new Set(["open", "empty", ...hasBranch]);
const reset = () => {
  for (const name of [
    "container-ls",
    "container-inspect",
    "network-ls",
    "network-inspect",
    "stopped",
    "empty-net",
    "one",
  ]) {
    const p = `/tmp/${name}`;
    if (existsSync(p)) {
      unlinkSync(p);
    }
  }
};
let serial = 0;
function setup(input) {
  reset();
  // The instance name includes the checkout's device and inode. Preserve
  // the root and give each writer its own state and authored inputs.
  if (existsSync(`${work}/.hack`)) {
    renameSync(`${work}/.hack`, `${work}-${serial++}`);
  }
  mkdirSync(`${work}/.hack`, { recursive: true, mode: 0o700 });
  writeFileSync(config, JSON.stringify({ ...template, ...input }));
  writeFileSync(`${work}/binary`, "file fixture");
}
function saved() {
  const entries = readdirSync(journal).filter((s) => /^[0-9a-f]{64}$/.test(s));
  check(entries.length === 1, "one instance");
  const dir = join(journal, entries[0]);
  const receipt = read(join(dir, "receipt.json"));
  return { dir, receipt };
}

function request(who, args, mode = "ok") {
  writeFileSync("/tmp/actions", "");
  writeFileSync("/tmp/mode", mode);
  const result = spawnSync(`/opt/${who}/hack`, args, {
    cwd: work,
    encoding: "utf8",
    timeout: 22_000,
    env: { ...process.env, HACK_RUNTIME_BACKEND: "compose" },
  });
  check(
    !(result.error || result.signal || existsSync("/tmp/actionbad")),
    "unexpected effect"
  );
  const events = readFileSync("/tmp/actions", "utf8")
    .trim()
    .split("\n")
    .filter(Boolean);
  const output = (result.stderr || result.stdout).trim();
  check(
    !(result.stdout + result.stderr).includes("example-variable"),
    "private environment value"
  );
  const data = output.startsWith("{") ? JSON.parse(output) : undefined;
  return {
    rc: result.status,
    events,
    error: result.status === 0 ? undefined : output,
    status: data?.data?.status,
    code: data?.error?.code,
  };
}
function invoke(who, label, input) {
  setup(input);
  if (!startable.has(label)) {
    return [
      ["run", "web", "true"],
      ["run", "--branch", "dev", "web", "true"],
      ["run", "other", "true"],
    ].map((args) => {
      const result = request(who, args);
      check(
        result.rc === 1 &&
          result.events.length === 0 &&
          result.error.includes(
            label === "secrets"
              ? "E_CONFIG_INVALID"
              : "E_NATIVE_PROJECT_UNSUPPORTED"
          ),
        `${label} refusal`
      );
      return result;
    });
  }
  const commands = [
    ["up", "-d", "--json"],
    ["up", "-d"],
    ["ps", "--json"],
    ["restart", "--json"],
    one,
    ["down", "--json"],
  ];
  return commands.map((args) => {
    const selected = [...args];
    if (hasBranch.has(label)) {
      selected.splice(1, 0, "--branch", "demo");
    }
    const result = request(who, selected);
    check(result.rc === 0, `${label} ${args[0]}`);
    const { dir, receipt } = saved();
    check(!receipt.pending, "operation completed");
    if (args[0] === "up" || args[0] === "restart") {
      const file = join(
        dir,
        "generations",
        receipt.current.generationId,
        "compose.json"
      );
      const env = read(file).services.web.environment;
      const metadata = JSON.parse(env.HACK_RUNTIME_METADATA);
      check(
        metadata.hosts.dev === env.HACK_DEV_HOST &&
          metadata.hosts.alias === (env.HACK_ALIAS_HOST ?? null),
        `${label} host metadata`
      );
      check(
        env.HACK_BRANCH === (metadata.branch ?? ""),
        `${label} branch metadata`
      );
      return { ...result, env };
    }
    return result;
  });
}

function late(who, n) {
  setup(open);
  check(request(who, ["up", "-d", "--json"]).rc === 0, "late setup");
  const result = request(who, one, `late-${n}`);
  const stage = [
    "workload-execution",
    "guard-ownership",
    "effect-finalization",
  ][Math.floor((n - 1) / 2)];
  check(
    result.rc === 1 && result.error.includes(`${stage} (probe-unclassified)`),
    `late ${n}`
  );
  check(saved().receipt.pending?.operation === "run", "late receipt retained");
  for (const event of ["compose run", "container rm"]) {
    check(
      result.events.filter((x) => x === event).length === 1,
      `single ${event}`
    );
  }
  return result;
}
let count = 0;
for (const [label, input] of Object.entries(trials)) {
  const reference = invoke("ref", label, input);
  const rust = invoke("rust", label, input);
  check(
    isDeepStrictEqual(reference, rust),
    `${label} receipt or dispatch differs`
  );
  count += rust.length;
}
for (let n = 1; n <= 6; n++) {
  check(
    isDeepStrictEqual(late("ref", n), late("rust", n)),
    `late ${n} differs`
  );
}
reset();
console.log(
  `Matched ${count} selection and metadata cases and six post-removal failures.`
);

import { afterEach, expect, test } from "bun:test";
import {
  chmod,
  link,
  mkdir,
  mkdtemp,
  realpath,
  rm,
  symlink,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import pins from "../packages/runtime-core/provider-pins.json";
import { selectNativeEnvFile } from "../src/backends/native-project-selection.ts";
import {
  nativeAdaptationCandidates,
  nativeMachineSettingsDirectory,
  resolveNativeAdaptationSelection,
  resolveNativeHostSettings,
  resolveNativePoolStartSettings,
} from "../src/backends/native-project-settings.ts";
import { checkNativeSettings } from "../src/lib/doctor-native-settings.ts";
import { readComposeBackendFeatures } from "../src/lib/native-compose-backend-features.ts";
import { defaultProjectOwnership } from "../src/lib/project.ts";
import { expectCodedRefusal } from "./helpers/closed-refusal.ts";

/**
 * Native project settings: committed adaptation discovery, per-machine settings
 * outside the project share, and per-setting environment precedence. Every
 * fixture is synthetic and lives under a private temporary root; no test reads
 * the contributor's HOME (each passes HOME and XDG_CONFIG_HOME explicitly).
 */

const roots: string[] = [];
const SHA = "a".repeat(64);
const UID = typeof process.getuid === "function" ? process.getuid() : 0;

afterEach(async () => {
  for (const root of roots.splice(0)) {
    await rm(root, { recursive: true, force: true });
  }
});

async function fixture() {
  const root = await realpath(
    await mkdtemp(join(tmpdir(), "native-project-settings-"))
  );
  roots.push(root);
  const projectRoot = join(root, "project");
  const projectDir = join(projectRoot, ".hack");
  const nativeDir = join(projectDir, "native");
  const home = join(root, "home");
  await mkdir(projectDir, { recursive: true });
  await mkdir(home, { mode: 0o700 });
  const env = { HOME: home, XDG_CONFIG_HOME: join(home, ".config") };
  const machineDir = join(
    home,
    ".config",
    "hack",
    "native",
    "settings-fixture"
  );
  /** Writes a machine record, granted to this project root unless it says otherwise. */
  async function machine(value: unknown, mode = 0o600): Promise<string> {
    await mkdir(machineDir, { recursive: true, mode: 0o700 });
    await chmod(machineDir, 0o700);
    const file = join(machineDir, "settings.json");
    const bound =
      typeof value === "object" &&
      value !== null &&
      !Array.isArray(value) &&
      !Object.hasOwn(value, "projectRoots")
        ? { ...value, projectRoots: [projectRoot] }
        : value;
    await writeFile(file, JSON.stringify(bound), { mode });
    await chmod(file, mode);
    return file;
  }
  async function committed(name: string, value: unknown): Promise<string> {
    await mkdir(nativeDir, { recursive: true });
    const file = join(nativeDir, name);
    await writeFile(file, JSON.stringify(value));
    return file;
  }
  const host = (extra: Record<string, string | undefined> = {}) =>
    resolveNativeHostSettings({
      env: { ...env, ...extra },
      projectName: "settings-fixture",
      projectRoot,
      uid: UID,
    });
  const pool = (extra: Record<string, string | undefined> = {}) =>
    resolveNativePoolStartSettings({
      env: { ...env, ...extra },
      projectName: "settings-fixture",
      projectRoot,
      uid: UID,
    });
  return {
    root,
    projectRoot,
    projectDir,
    nativeDir,
    home,
    env,
    machineDir,
    machine,
    committed,
    host,
    pool,
  };
}

test("no committed files and no machine directory leave every setting unset", async () => {
  const f = await fixture();
  expect(
    await resolveNativeAdaptationSelection({
      env: f.env,
      projectDir: f.projectDir,
    })
  ).toEqual({ origin: "unset", fileByEnv: {} });
  const host = await f.host();
  expect(host).toEqual({
    sharedSource: false,
    dependencyFileByEnv: {},
    allowedHosts: [],
    origins: {
      sharedSource: "unset",
      dependencies: "unset",
      allowHosts: "unset",
      preparedBase: "unset",
      https: "unset",
      aws: "unset",
      gcloud: "unset",
    },
  });
});

test("committed adaptation and per-env files are discovered; other names are not", async () => {
  const f = await fixture();
  const base = await f.committed("adaptation.json", { version: 1 });
  const qa = await f.committed("adaptation.qa.json", { version: 1 });
  await f.committed("settings.json", { version: 1, sharedSource: true });
  await f.committed("adaptation.QA.json", { version: 1 });
  const selection = await resolveNativeAdaptationSelection({
    env: f.env,
    projectDir: f.projectDir,
  });
  expect(selection).toEqual({
    origin: "project",
    file: base,
    fileByEnv: { qa },
  });
  // The env-specific file replaces the base; other envs and no env use the base.
  expect(selectNativeEnvFile({ selection, envName: "qa" })).toBe(qa);
  expect(selectNativeEnvFile({ selection, envName: "staging" })).toBe(base);
  expect(selectNativeEnvFile({ selection, envName: null })).toBe(base);
  expect(
    nativeAdaptationCandidates({ selection, requestedEnvName: "qa" })
  ).toEqual([qa]);
  expect(
    nativeAdaptationCandidates({ selection, requestedEnvName: undefined })
  ).toEqual([base, qa]);
});

test("a per-env file without a base applies only to its env", async () => {
  const f = await fixture();
  const qa = await f.committed("adaptation.qa.json", { version: 1 });
  const selection = await resolveNativeAdaptationSelection({
    env: f.env,
    projectDir: f.projectDir,
  });
  expect(selectNativeEnvFile({ selection, envName: "qa" })).toBe(qa);
  expect(selectNativeEnvFile({ selection, envName: null })).toBeUndefined();
  expect(
    nativeAdaptationCandidates({ selection, requestedEnvName: undefined })
  ).toEqual([undefined, qa]);
});

test("HACK_NATIVE_ADAPTATION replaces the committed files whole", async () => {
  const f = await fixture();
  await f.committed("adaptation.json", { version: 1 });
  await f.committed("adaptation.qa.json", { version: 1 });
  const explicit = join(f.root, "explicit.json");
  expect(
    await resolveNativeAdaptationSelection({
      env: { ...f.env, HACK_NATIVE_ADAPTATION: explicit },
      projectDir: f.projectDir,
    })
  ).toEqual({ origin: "env", file: explicit, fileByEnv: {} });
  // A set but empty variable still selects (and native start refuses it), as before.
  expect(
    await resolveNativeAdaptationSelection({
      env: { ...f.env, HACK_NATIVE_ADAPTATION: "" },
      projectDir: f.projectDir,
    })
  ).toEqual({ origin: "env", file: "", fileByEnv: {} });
});

test("a .hack/native that is not a real directory refuses", async () => {
  const f = await fixture();
  const elsewhere = join(f.root, "elsewhere");
  await mkdir(elsewhere);
  await symlink(elsewhere, f.nativeDir);
  await expectCodedRefusal(
    resolveNativeAdaptationSelection({ env: f.env, projectDir: f.projectDir }),
    "E_CONFIG_INVALID",
    "Native project settings in .hack/native/ must be a real directory"
  );
  await rm(f.nativeDir);
  await writeFile(f.nativeDir, "{}");
  await expectCodedRefusal(
    resolveNativeAdaptationSelection({ env: f.env, projectDir: f.projectDir }),
    "E_CONFIG_INVALID",
    "Native project settings in .hack/native/ must be a real directory"
  );
});

test("the Compose-backend pre-check isolates a network only when every candidate does", async () => {
  const f = await fixture();
  const compose = join(f.projectDir, "docker-compose.yml");
  await writeFile(
    compose,
    JSON.stringify({
      services: { web: { image: "registry.example/app:1" } },
      networks: { shared: { external: true } },
    })
  );
  const isolating = await f.committed("adaptation.json", {
    version: 1,
    isolatedNetworks: ["shared"],
  });
  const other = await f.committed("adaptation.qa.json", { version: 1 });
  expect(
    await readComposeBackendFeatures(compose, {
      adaptationCandidates: [isolating],
    })
  ).toEqual([]);
  expect(
    await readComposeBackendFeatures(compose, {
      adaptationCandidates: [isolating, other],
    })
  ).toEqual(["external_network"]);
  expect(
    await readComposeBackendFeatures(compose, {
      adaptationCandidates: [isolating, undefined],
    })
  ).toEqual(["external_network"]);
  // A committed adaptation that is a symlink refuses as an explicit one does.
  const target = join(f.root, "target.json");
  await writeFile(
    target,
    JSON.stringify({ version: 1, isolatedNetworks: ["shared"] })
  );
  await rm(isolating);
  await symlink(target, isolating);
  await expectCodedRefusal(
    readComposeBackendFeatures(compose, { adaptationCandidates: [isolating] }),
    "E_CONFIG_INVALID",
    "Native selection requires a bounded, unchanged regular JSON file"
  );
});

test("the Compose-backend pre-check emulates a service only when every candidate does", async () => {
  const f = await fixture();
  const compose = join(f.projectDir, "docker-compose.yml");
  await writeFile(
    compose,
    JSON.stringify({
      services: {
        web: { image: "registry.example/app:1", platform: "linux/amd64" },
      },
    })
  );
  const emulating = await f.committed("adaptation.json", {
    version: 1,
    amd64Emulation: { services: { web: "prefer-native" } },
  });
  const other = await f.committed("adaptation.qa.json", { version: 1 });
  expect(
    await readComposeBackendFeatures(compose, {
      adaptationCandidates: [emulating],
    })
  ).toEqual([]);
  for (const candidates of [
    [emulating, other],
    [emulating, undefined],
  ]) {
    expect(
      await readComposeBackendFeatures(compose, {
        adaptationCandidates: candidates,
      })
    ).toEqual(["foreign_platform"]);
  }
});

test("machine settings supply every grant and host setting", async () => {
  const f = await fixture();
  const file = await f.machine({
    version: 1,
    sharedSource: true,
    dependencies: "dependencies.json",
    dependenciesByEnv: { qa: "dependencies.qa.json" },
    allowHosts: ["registry.example.com"],
    preparedBase: { mode: "prefer" },
    https: { caddyBinary: "/opt/caddy/bin/caddy", caddySha256: SHA, port: 443 },
    aws: { profile: "synthetic-profile", region: "eu-west-1" },
    gcloud: { mode: "file" },
  });
  const canonical = await realpath(f.machineDir);
  expect(await f.host()).toEqual({
    sharedSource: true,
    dependencyFile: join(canonical, "dependencies.json"),
    dependencyFileByEnv: { qa: join(canonical, "dependencies.qa.json") },
    allowedHosts: ["registry.example.com"],
    preparedBase: { mode: "prefer" },
    https: {
      caddyBinary: "/opt/caddy/bin/caddy",
      caddySha256: SHA,
      httpsPort: 443,
    },
    aws: { profile: "synthetic-profile", region: "eu-west-1" },
    gcloud: { mode: "file" },
    origins: {
      sharedSource: "machine",
      dependencies: "machine",
      allowHosts: "machine",
      preparedBase: "machine",
      https: "machine",
      aws: "machine",
      gcloud: "machine",
    },
    machineFile: join(canonical, "settings.json"),
  });
  expect(file).toBe(join(f.machineDir, "settings.json"));
});

test("a set variable wins its whole setting over the machine value", async () => {
  const f = await fixture();
  await f.machine({
    version: 1,
    sharedSource: true,
    dependencies: "dependencies.json",
    dependenciesByEnv: { qa: "dependencies.qa.json" },
    allowHosts: ["registry.example.com"],
    preparedBase: { mode: "require" },
    https: { caddyBinary: "/opt/caddy/bin/caddy", caddySha256: SHA, port: 443 },
    aws: { profile: "machine-profile", region: "eu-west-1" },
  });
  const explicit = join(f.root, "deps.json");
  const host = await f.host({
    HACK_NATIVE_SHARED_SOURCE: "0",
    HACK_NATIVE_DEPENDENCIES: explicit,
    HACK_NATIVE_ALLOW_HOSTS: "mirror.example.org",
    HACK_NATIVE_PREPARED_BASE: "off",
    HACK_NATIVE_CADDY_BINARY: "/usr/local/bin/caddy",
    HACK_NATIVE_CADDY_SHA256: SHA,
    HACK_NATIVE_HTTPS_PORT: "8443",
    HACK_NATIVE_AWS_PROFILE: "env-profile",
  });
  expect(host).toMatchObject({
    sharedSource: false,
    dependencyFile: explicit,
    dependencyFileByEnv: {},
    allowedHosts: ["mirror.example.org"],
    https: { caddyBinary: "/usr/local/bin/caddy", httpsPort: 8443 },
    aws: { profile: "env-profile", region: undefined },
    origins: {
      sharedSource: "env",
      dependencies: "env",
      allowHosts: "env",
      preparedBase: "env",
      https: "env",
      aws: "env",
    },
  });
  expect(host.preparedBase).toBeUndefined();
  // HACK_NATIVE_AWS_REGION alone does not select the AWS variables.
  expect((await f.host({ HACK_NATIVE_AWS_REGION: "us-west-2" })).aws).toEqual({
    profile: "machine-profile",
    region: "eu-west-1",
  });
});

test("HACK-3007: a native-format start reads the machine's choices for a VM it creates", async () => {
  const f = await fixture();
  // Nothing set: no share, plain internet access, no prepared base.
  expect(await f.pool()).toEqual({ sharedSource: false, allowedHosts: [] });
  await f.machine({
    version: 1,
    sharedSource: true,
    allowHosts: ["registry.example.com"],
    preparedBase: { mode: "prefer" },
    // Fields a native-format start does not use are not read here.
    dependencies: "../escape.json",
  });
  const machine = {
    sharedSource: true,
    allowedHosts: ["registry.example.com"],
    preparedBase: { mode: "prefer" as const },
  };
  expect(await f.pool()).toEqual(machine);
  // The same values a Compose-format start resolves from this file.
  await f.machine({
    version: 1,
    sharedSource: true,
    allowHosts: ["registry.example.com"],
    preparedBase: { mode: "prefer" },
  });
  const host = await f.host();
  expect(await f.pool()).toEqual({
    sharedSource: host.sharedSource,
    allowedHosts: host.allowedHosts,
    preparedBase: host.preparedBase,
  });
  // A set variable wins its whole setting.
  expect(
    await f.pool({
      HACK_NATIVE_SHARED_SOURCE: "0",
      HACK_NATIVE_ALLOW_HOSTS: "mirror.example.org",
      HACK_NATIVE_PREPARED_BASE: "off",
    })
  ).toEqual({ sharedSource: false, allowedHosts: ["mirror.example.org"] });
});

test("HACK-3007 review: the machine's choices are read from XDG_CONFIG_HOME, as for a Compose-format start", async () => {
  const f = await fixture();
  // The record is kept outside $HOME/.config: only XDG_CONFIG_HOME names it.
  const config = join(f.root, "elsewhere");
  const directory = join(config, "hack", "native", "settings-fixture");
  await mkdir(directory, { recursive: true, mode: 0o700 });
  await chmod(directory, 0o700);
  const file = join(directory, "settings.json");
  await writeFile(
    file,
    JSON.stringify({
      version: 1,
      projectRoots: [f.projectRoot],
      allowHosts: ["registry.example.com"],
    }),
    { mode: 0o600 }
  );
  await chmod(file, 0o600);
  const xdg = { XDG_CONFIG_HOME: config };
  expect(await f.pool(xdg)).toEqual({
    sharedSource: false,
    allowedHosts: ["registry.example.com"],
  });
  expect((await f.host(xdg)).allowedHosts).toEqual(["registry.example.com"]);
  // Without the variable both look under $HOME/.config and find no record.
  const home = { XDG_CONFIG_HOME: undefined };
  expect(await f.pool(home)).toEqual({ sharedSource: false, allowedHosts: [] });
  expect((await f.host(home)).allowedHosts).toEqual([]);
});

test("HACK-3007: a native-format start refuses machine choices it cannot use", async () => {
  const cases: readonly [unknown, string][] = [
    [{ version: 2 }, "Native machine settings require version 1"],
    [
      { version: 1, sharedSource: "1" },
      "Native machine settings field sharedSource is invalid; values omitted.",
    ],
    [
      { version: 1, allowHosts: ["*.example.com"] },
      "Native machine settings field allowHosts is invalid; values omitted.",
    ],
    [
      { version: 1, preparedBase: { mode: "sometimes" } },
      "Native machine settings field preparedBase is invalid; values omitted.",
    ],
  ];
  for (const [value, message] of cases) {
    const f = await fixture();
    await f.machine(value);
    await expectCodedRefusal(
      // An override does not hide a broken file.
      f.pool({
        HACK_NATIVE_SHARED_SOURCE: "1",
        HACK_NATIVE_ALLOW_HOSTS: "registry.example.com",
        HACK_NATIVE_PREPARED_BASE: "off",
      }),
      "E_CONFIG_INVALID",
      message
    );
  }
  const f = await fixture();
  await expect(
    f.pool({ HACK_NATIVE_ALLOW_HOSTS: "not a host" })
  ).rejects.toThrow();
});

test("an invalid machine value refuses even when a variable overrides it", async () => {
  const f = await fixture();
  await f.machine({ version: 1, allowHosts: ["*.example.com"] });
  await expectCodedRefusal(
    f.host({ HACK_NATIVE_ALLOW_HOSTS: "registry.example.com" }),
    "E_CONFIG_INVALID",
    "Native machine settings field allowHosts is invalid; values omitted."
  );
});

test("machine settings refuse unsupported fields, grants in other shapes and partial HTTPS", async () => {
  const cases: readonly [unknown, string][] = [
    [{ version: 2 }, "require version 1"],
    [{ version: 1, kube: { context: "dev" } }, "contain an unsupported field"],
    [
      { version: 1, isolatedNetworks: ["shared"] },
      "contain an unsupported field",
    ],
    [{ version: 1, sharedSource: "1" }, "field sharedSource is invalid"],
    [
      { version: 1, dependencies: "../escape.json" },
      "field dependencies is invalid",
    ],
    [
      { version: 1, dependencies: "/abs/deps.json" },
      "field dependencies is invalid",
    ],
    [
      { version: 1, dependencies: "settings.json" },
      "field dependencies is invalid",
    ],
    [
      { version: 1, dependenciesByEnv: { QA: "deps.json" } },
      "field dependenciesByEnv is invalid",
    ],
    [
      { version: 1, https: { caddyBinary: "/opt/caddy", port: 443 } },
      "field https is invalid",
    ],
    [
      { version: 1, preparedBase: { mode: "always" } },
      "field preparedBase is invalid",
    ],
    [{ version: 1, aws: { region: "eu-west-1" } }, "field aws is invalid"],
  ];
  for (const [value, text] of cases) {
    const f = await fixture();
    await f.machine(value);
    await expectCodedRefusal(f.host(), "E_CONFIG_INVALID", text);
  }
});

test("machine settings require a private directory and an owner-only regular file", async () => {
  const f = await fixture();
  await f.machine({ version: 1, sharedSource: true }, 0o644);
  await expectCodedRefusal(
    f.host(),
    "E_CONFIG_INVALID",
    "Native machine settings file must be a bounded owner-only (mode 0600) regular JSON file; values omitted."
  );
  await chmod(join(f.machineDir, "settings.json"), 0o600);
  await chmod(f.machineDir, 0o755);
  await expectCodedRefusal(
    f.host(),
    "E_CONFIG_INVALID",
    "Native machine settings directory must be a real directory owned by the current user with mode 0700; values omitted."
  );
  await chmod(f.machineDir, 0o700);
  // Another user's directory refuses (simulated with an injected uid).
  await expectCodedRefusal(
    resolveNativeHostSettings({
      env: f.env,
      projectName: "settings-fixture",
      projectRoot: f.projectRoot,
      uid: UID + 1,
    }),
    "E_CONFIG_INVALID",
    "owned by the current user"
  );
  // A hard link or symlink to the settings file refuses.
  const original = join(f.root, "settings-original.json");
  await writeFile(original, JSON.stringify({ version: 1 }), { mode: 0o600 });
  await rm(join(f.machineDir, "settings.json"));
  await link(original, join(f.machineDir, "settings.json"));
  await expectCodedRefusal(f.host(), "E_CONFIG_INVALID", "owner-only");
  await rm(join(f.machineDir, "settings.json"));
  await symlink(original, join(f.machineDir, "settings.json"));
  await expectCodedRefusal(f.host(), "E_CONFIG_INVALID", "owner-only");
});

test("machine settings inside the project root refuse, so no project share can reach them", async () => {
  const f = await fixture();
  const env = { HOME: f.home, XDG_CONFIG_HOME: join(f.projectRoot, "config") };
  const directory = nativeMachineSettingsDirectory({
    env,
    projectName: "settings-fixture",
  });
  expect(directory).toBe(
    join(f.projectRoot, "config", "hack", "native", "settings-fixture")
  );
  await mkdir(directory ?? "", { recursive: true, mode: 0o700 });
  await writeFile(
    join(directory ?? "", "settings.json"),
    JSON.stringify({ version: 1, sharedSource: true }),
    { mode: 0o600 }
  );
  await expectCodedRefusal(
    resolveNativeHostSettings({
      env,
      projectName: "settings-fixture",
      projectRoot: f.projectRoot,
      uid: UID,
    }),
    "E_CONFIG_INVALID",
    "Native machine settings directory must be outside the project root; values omitted."
  );
});

test("machine settings apply only to a canonical project root they list", async () => {
  const f = await fixture();
  // Another checkout that claims the same project name.
  const other = join(f.root, "other-checkout");
  await mkdir(join(other, ".hack"), { recursive: true });
  const linked = join(f.root, "linked-project");
  await symlink(f.projectRoot, linked);
  const hostAt = (projectRoot: string) =>
    resolveNativeHostSettings({
      env: f.env,
      projectName: "settings-fixture",
      projectRoot,
      uid: UID,
    });
  const notGranted =
    'Native machine settings do not grant this project root. To grant this checkout, add its absolute path to "projectRoots" in ${XDG_CONFIG_HOME:-$HOME/.config}/hack/native/<project>/settings.json; values omitted.';
  await f.machine({ version: 1, sharedSource: true });
  expect((await hostAt(f.projectRoot)).sharedSource).toBe(true);
  // A symbolic link to the granted root resolves to it.
  expect((await hostAt(linked)).sharedSource).toBe(true);
  await expectCodedRefusal(hostAt(other), "E_PERMISSION", notGranted);
  // A listed link is canonicalized too, and a listed root that is gone is skipped.
  await f.machine({
    version: 1,
    sharedSource: true,
    projectRoots: [join(f.root, "removed-worktree"), linked],
  });
  expect((await hostAt(f.projectRoot)).sharedSource).toBe(true);
  await expectCodedRefusal(hostAt(other), "E_PERMISSION", notGranted);
  // An explicitly listed second checkout is granted.
  await f.machine({
    version: 1,
    sharedSource: true,
    projectRoots: [f.projectRoot, other],
  });
  expect((await hostAt(other)).sharedSource).toBe(true);
  // A record without a binding grants nothing, even where variables override it.
  await f.machine({ version: 1, sharedSource: true, projectRoots: undefined });
  await expectCodedRefusal(
    hostAt(f.projectRoot),
    "E_PERMISSION",
    "Native machine settings are not bound to a project root."
  );
  await expectCodedRefusal(
    f.host({ HACK_NATIVE_SHARED_SOURCE: "1" }),
    "E_PERMISSION",
    "not bound to a project root"
  );
  for (const projectRoots of [[], ["relative/root"], "/not/a/list"]) {
    await f.machine({ version: 1, sharedSource: true, projectRoots });
    await expectCodedRefusal(
      f.host(),
      "E_CONFIG_INVALID",
      "Native machine settings field projectRoots is invalid; values omitted."
    );
  }
});

test("AWS selectors refuse at settings resolution as native AWS adaptation would", async () => {
  const f = await fixture();
  for (const aws of [
    { profile: "dev profile" },
    { profile: "dev", region: "invalid" },
    { profile: "dev", region: "" },
    { profile: "" },
  ]) {
    await f.machine({ version: 1, aws });
    await expectCodedRefusal(
      f.host(),
      "E_CONFIG_INVALID",
      "Native machine settings field aws is invalid; values omitted."
    );
    // A variable override does not excuse the invalid machine value.
    await expectCodedRefusal(
      f.host({ HACK_NATIVE_AWS_PROFILE: "env-profile" }),
      "E_CONFIG_INVALID",
      "field aws is invalid"
    );
  }
  await f.machine({ version: 1, aws: { profile: "dev", region: "eu-west-1" } });
  expect((await f.host()).aws).toEqual({ profile: "dev", region: "eu-west-1" });
  const envRefusal =
    "HACK_NATIVE_AWS_PROFILE or HACK_NATIVE_AWS_REGION is not a valid AWS selector; values omitted.";
  for (const env of [
    { HACK_NATIVE_AWS_PROFILE: "dev profile" },
    { HACK_NATIVE_AWS_PROFILE: "dev", HACK_NATIVE_AWS_REGION: "invalid" },
  ]) {
    await expectCodedRefusal(f.host(env), "E_CONFIG_INVALID", envRefusal);
  }
  expect(
    (
      await f.host({
        HACK_NATIVE_AWS_PROFILE: "env-profile",
        HACK_NATIVE_AWS_REGION: "us-west-2",
      })
    ).aws
  ).toEqual({ profile: "env-profile", region: "us-west-2" });
});

test("the machine directory follows XDG_CONFIG_HOME, then HOME, and a sanitized project name", () => {
  expect(
    nativeMachineSettingsDirectory({
      env: { HOME: "/home/dev", XDG_CONFIG_HOME: "/cfg" },
      projectName: "My App",
    })
  ).toBe("/cfg/hack/native/my-app");
  expect(
    nativeMachineSettingsDirectory({
      env: { HOME: "/home/dev", XDG_CONFIG_HOME: "relative" },
      projectName: "app",
    })
  ).toBe("/home/dev/.config/hack/native/app");
});

test("a machine preparedBase of off is a machine choice that selects nothing", async () => {
  const f = await fixture();
  await f.machine({ version: 1, preparedBase: { mode: "off" } });
  const host = await f.host();
  expect(host.preparedBase).toBeUndefined();
  expect(host.origins.preparedBase).toBe("machine");
});

test("doctor validates every adaptation as native up does before counting probes", async () => {
  const f = await fixture();
  const composeFile = join(f.projectDir, "docker-compose.yml");
  await writeFile(
    composeFile,
    JSON.stringify({
      services: {
        web: {
          image: `sha256:${SHA}`,
          labels: { caddy: "web.example.test" },
        },
      },
    })
  );
  await f.machine({ version: 1, sharedSource: true });
  const doctor = () =>
    checkNativeSettings({
      project: {
        projectRoot: f.projectRoot,
        projectDirName: ".hack",
        projectDir: f.projectDir,
        composeFile,
        envFile: join(f.projectDir, ".env"),
        configFile: join(f.projectDir, "hack.config.json"),
      },
      cfg: {
        name: "settings-fixture",
        internal: { dns: false, tls: false },
        ownership: defaultProjectOwnership(),
      },
      env: f.env,
      uid: UID,
    });
  const refusal =
    "E_CONFIG_INVALID: Native project adaptation is invalid or conflicts with declared configuration; values omitted.";
  await f.committed("adaptation.json", {
    version: 1,
    httpProbes: { web: { port: 3000, path: "/health" } },
  });
  expect(await doctor()).toMatchObject({ status: "ok" });
  expect((await doctor()).nativeSettings?.routesWithoutProbes).toBeUndefined();
  for (const invalid of [
    { version: 2, httpProbes: { web: { port: 3000, path: "/health" } } },
    { version: 1, httpProbes: { web: { port: 0, path: "/" } } },
    { version: 1, httpProbes: { missing: { port: 3000, path: "/health" } } },
  ]) {
    await f.committed("adaptation.json", invalid);
    expect(await doctor()).toEqual({
      name: "native settings",
      status: "error",
      message: refusal,
    });
  }
  // A per-env file is validated too, though only the default env's file is counted.
  await f.committed("adaptation.json", {
    version: 1,
    httpProbes: { web: { port: 3000, path: "/health" } },
  });
  await f.committed("adaptation.qa.json", {
    version: 1,
    httpProbes: { web: { port: 0, path: "/" } },
  });
  expect(await doctor()).toMatchObject({ status: "error", message: refusal });
  await rm(join(f.nativeDir, "adaptation.qa.json"));
  expect(await doctor()).toMatchObject({ status: "ok" });
  // Machine settings refusals are reported the same way.
  await f.machine({ version: 1, sharedSource: true, aws: { profile: "a b" } });
  expect(await doctor()).toMatchObject({
    status: "error",
    message:
      "E_CONFIG_INVALID: Native machine settings field aws is invalid; values omitted.",
  });
  await f.machine({ version: 1, sharedSource: true, projectRoots: ["/"] });
  expect(await doctor()).toMatchObject({
    status: "error",
    message: expect.stringMatching(
      /^E_PERMISSION: Native machine settings do not grant this project root\./
    ),
  });
});

test("doctor notes the host listener wait only when a selection and persistent hooks are configured", async () => {
  const f = await fixture();
  const composeFile = join(f.projectDir, "docker-compose.yml");
  await writeFile(
    composeFile,
    JSON.stringify({ services: { web: { image: `sha256:${SHA}` } } })
  );
  await f.machine({ version: 1, sharedSource: true });
  const doctor = (opts: {
    readonly selection: boolean;
    readonly persistent: boolean;
  }) =>
    checkNativeSettings({
      project: {
        projectRoot: f.projectRoot,
        projectDirName: ".hack",
        projectDir: f.projectDir,
        composeFile,
        envFile: join(f.projectDir, ".env"),
        configFile: join(f.projectDir, "hack.config.json"),
      },
      cfg: {
        name: "settings-fixture",
        internal: { dns: false, tls: false },
        ownership: defaultProjectOwnership(),
        lifecycle: {
          up: {
            before: [
              { command: "synthetic-tunnels", persistent: opts.persistent },
            ],
          },
        },
      },
      env: opts.selection
        ? { ...f.env, HACK_NATIVE_DEPENDENCIES: "/synthetic/selection.json" }
        : f.env,
      uid: UID,
    });
  const noted = await doctor({ selection: true, persistent: true });
  expect(noted.status).toBe("ok");
  expect(noted.nativeSettings?.dependencyWait).toEqual({
    persistentHooks: 1,
    defaultSeconds: 60,
    maxSeconds: 900,
  });
  expect(noted.message).toContain(
    "Host dependency listeners: 1 persistent hook(s) or process(es) may start them; native up waits for each discovered binding up to its host_wait_seconds (default 60 s, at most 900 s) after the up.before hooks."
  );
  // The selection path is never printed.
  expect(noted.message).not.toContain("/synthetic/selection.json");
  for (const unnoted of [
    { selection: false, persistent: true },
    { selection: true, persistent: false },
  ]) {
    const result = await doctor(unnoted);
    expect(result.nativeSettings?.dependencyWait).toBeUndefined();
    expect(result.message).not.toContain("host_wait_seconds");
  }
});

test("HACK-2324: the gcloud ADC consent is a machine setting or the variable, and only file mode", async () => {
  const f = await fixture();
  expect((await f.host()).origins.gcloud).toBe("unset");
  expect((await f.host({ HACK_NATIVE_GCLOUD_ADC: "file" })).gcloud).toEqual({
    mode: "file",
  });
  await f.machine({ version: 1, gcloud: { mode: "file" } });
  const machine = await f.host();
  expect(machine.gcloud).toEqual({ mode: "file" });
  expect(machine.origins.gcloud).toBe("machine");
  const withheld = await f.host({ HACK_NATIVE_GCLOUD_ADC: "" });
  expect(withheld.gcloud).toBeUndefined();
  expect(withheld.origins.gcloud).toBe("env");
  for (const gcloud of [
    { mode: "token" },
    { mode: "file", extra: 1 },
    "file",
  ]) {
    await f.machine({ version: 1, gcloud });
    await expect(f.host()).rejects.toMatchObject({ code: "E_CONFIG_INVALID" });
  }
});

test("HACK-2409: a mistyped HACK_NATIVE_HOT_RELOAD is refused with the other settings, before anything starts or stops", async () => {
  const f = await fixture();
  for (const value of ["ON", "true", "1", " off"]) {
    await expect(
      f.host({ HACK_NATIVE_HOT_RELOAD: value })
    ).rejects.toMatchObject({
      code: "E_CONFIG_INVALID",
      message: "HACK_NATIVE_HOT_RELOAD must be auto, on or off.",
    });
  }
  for (const value of ["auto", "on", "off", ""]) {
    await expect(
      f.host({ HACK_NATIVE_HOT_RELOAD: value })
    ).resolves.toBeDefined();
  }
});

test("a bad HACK_NATIVE_ADMISSION_REUSE_SECONDS is refused with the other settings, before anything starts or stops", async () => {
  const f = await fixture();
  for (const value of [
    "-1",
    "601",
    "1.5",
    "60s",
    " 60",
    "1000000",
    "\u0666\u0660",
  ]) {
    await expect(
      f.host({ HACK_NATIVE_ADMISSION_REUSE_SECONDS: value })
    ).rejects.toMatchObject({
      code: "E_CONFIG_INVALID",
      message:
        "HACK_NATIVE_ADMISSION_REUSE_SECONDS must be a whole number of seconds from 0 to 600; 0 turns reuse off. A larger value is refused, not reduced to 600.",
    });
  }
  for (const value of ["0", "60", "600", ""]) {
    await expect(
      f.host({ HACK_NATIVE_ADMISSION_REUSE_SECONDS: value })
    ).resolves.toBeDefined();
  }
});

test("setup Caddy is the HTTPS default and explicit machine and environment selections win", async () => {
  const f = await fixture();
  const runtimeHome = join(f.root, "runtime");
  const providers = join(runtimeHome, ".hack-local", "providers");
  await mkdir(providers, { recursive: true });
  const caddyBinary = join(providers, `caddy-${pins.caddy.version}`);
  const env = { HACK_NATIVE_HOME: runtimeHome };
  expect((await f.host(env)).https).toBeUndefined();
  await writeFile(caddyBinary, "synthetic", { mode: 0o700 });
  expect(await f.host(env)).toMatchObject({
    origins: { https: "setup" },
    https: {
      caddyBinary,
      caddySha256: pins.caddy.binary_sha256,
      httpsPort: 18_443,
    },
  });
  await f.machine({
    version: 1,
    https: { caddyBinary: "/opt/selected", caddySha256: SHA, port: 443 },
  });
  expect(await f.host(env)).toMatchObject({
    origins: { https: "machine" },
    https: { caddyBinary: "/opt/selected", httpsPort: 443 },
  });
  expect(
    await f.host({
      ...env,
      HACK_NATIVE_CADDY_BINARY: "/opt/override",
      HACK_NATIVE_CADDY_SHA256: SHA,
      HACK_NATIVE_HTTPS_PORT: "8443",
    })
  ).toMatchObject({
    origins: { https: "env" },
    https: { caddyBinary: "/opt/override", httpsPort: 8443 },
  });
});

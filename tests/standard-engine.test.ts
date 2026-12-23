import { expect, test } from "bun:test";
import { chmod, mkdir, mkdtemp, rename, rm, symlink } from "node:fs/promises";
import { join } from "node:path";
import { resolveNativeRuntimeSelection } from "../src/backends/native-runtime-client.ts";
import { standardInvocationMode } from "../src/cli/runtime-engine-selection.ts";
import {
  chooseStandardEngine,
  observeNativeState,
} from "../src/cli/standard-engine.ts";
import { archiveEntry } from "../src/lib/archive-entry.ts";
import { childEnvironment } from "../src/lib/child-environment.ts";
import {
  sendOwnerSelection,
  takeOwnerSelection,
} from "../src/lib/native-detached-up.ts";
import { inspectProjectInputsAtRoot } from "../src/lib/project-input-selection.ts";
import {
  bindStandardNative,
  runtimeEngineScope,
  selectRuntimeEngine,
  standardNativeBinding,
} from "../src/lib/runtime-engine.ts";
import {
  NATIVE_RELEASE_DATA,
  NATIVE_RELEASE_EXECUTABLES,
  releaseNativeIdentity,
  standardCapability,
} from "../src/lib/standard-native-bundle.ts";
import { privateCliEnv } from "./helpers/private-cli-env.ts";

const eligible = { kind: "eligible", binary: "/fixture/native" } as const;
const home = "/fixture/home";

test.each([
  ["dev", {}, "host"],
  ["projects", { observe: true, project: "legacy" }, "host"],
  ["projects", { observe: true }, "host"],
  ["projects", { observe: true, runtime: true, project: "app" }, "select"],
  ["doctor", { installChecks: true }, "host"],
  ["doctor", { nativePreflight: true }, "native"],
  ["doctor", { nativeCleanup: "inspect" }, "native"],
  ["doctor", { nativeRunMapping: "repair" }, "native"],
  ["doctor", {}, "select"],
] as const)("standard %s %j targets %s before discovery", (command, opts, mode) => {
  expect(standardInvocationMode(command, opts)).toBe(mode);
});

test("a native owner consumes its decision before hooks and nested commands", () => {
  for (const selection of [
    bindStandardNative(eligible.binary, home),
    selectRuntimeEngine({ project: "native" }),
    selectRuntimeEngine({ global: "native" }),
  ]) {
    const env: Record<string, string> = {};
    runtimeEngineScope.run(selection, () => sendOwnerSelection(env));
    const restored = takeOwnerSelection(env);
    expect(restored).toEqual(selection);
    runtimeEngineScope.run(restored, () => {
      expect(standardNativeBinding()).toEqual(
        selection.engine_reason ? { binary: eligible.binary, home } : undefined
      );
      const hook = childEnvironment(env);
      expect(Object.keys(hook)).toEqual([]);
      expect(
        selectRuntimeEngine({
          environment: hook.HACK_RUNTIME_BACKEND,
          project: "compose",
        }).engine
      ).toBe("compose");
    });
    expect(() => takeOwnerSelection(env)).toThrow(
      "Invalid native owner selection"
    );
  }
});

test("a detached owner preserves explicit caller overrides", () => {
  const env = { HACK_RUNTIME_BACKEND: "native", HACK_NATIVE_HOME: home };
  const selected = selectRuntimeEngine({
    environment: env.HACK_RUNTIME_BACKEND,
  });
  runtimeEngineScope.run(selected, () => sendOwnerSelection(env));
  expect(takeOwnerSelection(env)).toEqual(selected);
  expect(env).toEqual({
    HACK_RUNTIME_BACKEND: "native",
    HACK_NATIVE_HOME: home,
  });
});

test("a matching executor and home are private to one selection", async () => {
  const selection = await chooseStandardEngine({
    capability: eligible,
    home,
    starting: true,
    project: {
      native: async () => "clear",
      compose: async (mode) => {
        expect(mode).toBe("none");
        return "absent";
      },
    },
  });
  expect(JSON.stringify(selection)).not.toContain("/fixture");
  runtimeEngineScope.run(selection, () => {
    expect(
      resolveNativeRuntimeSelection({
        HACK_RUNTIME_BACKEND: "native",
        HACK_NATIVE_BINARY: "/another/executor",
        HACK_NATIVE_HOME: "/another/home",
      })
    ).toEqual({ binary: eligible.binary, home });
  });
  expect(standardNativeBinding()).toBeUndefined();
});

test.each([
  ["eligible", "clear", "present", "compose_data"],
  ["eligible", "project", "absent", "eligible"],
  ["eligible", "clear", "unknown", "refused"],
  ["eligible", "project", "present", "refused"],
  ["vm_unavailable", "clear", "absent", "vm_unavailable"],
  ["bundle_missing", "clear", "present", "compose_data"],
  ["vm_unverified", "clear", "unknown", "refused"],
  ["vm_unavailable", "home_only", "absent", "refused"],
  ["bundle_missing", "project", "absent", "refused"],
  ["eligible", "unknown", "absent", "refused"],
] as const)("host %s with native %s and Compose %s", async (kind, state, evidence, reason) => {
  const seen: string[] = [];
  const choice = chooseStandardEngine({
    capability: kind === "eligible" ? eligible : { kind },
    home,
    starting: true,
    project: {
      native: async () => state,
      compose: async (mode) => {
        seen.push(mode);
        return evidence;
      },
    },
  });
  if (reason === "refused") {
    await expect(choice).rejects.toThrow("No engine was started");
  } else {
    expect((await choice).engine_reason).toBe(reason);
  }
  const blocked =
    state === "unknown" || (kind !== "eligible" && state === "project");
  expect(seen).toEqual(blocked ? [] : [kind === "eligible" ? "none" : "start"]);
});

test("a moved home and retained run directories cannot prove absence", async () => {
  const projectRoot = await mkdtemp("/tmp/hse-");
  try {
    const dir = join(projectRoot, ".hack");
    await mkdir(dir);
    await Bun.write(join(dir, "hack.project.json"), '{"schema_version":1}');
    const selected = await inspectProjectInputsAtRoot({ projectRoot });
    const runtime = join(projectRoot, "runtime");
    expect(await observeNativeState(selected, runtime)).toBe("clear");
    await mkdir(join(dir, ".internal/native-authored-runs"), {
      recursive: true,
    });
    expect(await observeNativeState(selected, runtime)).toBe("unknown");
    await mkdir(runtime);
    expect(await observeNativeState(selected, runtime)).toBe("project");
    await symlink(runtime, join(projectRoot, "link"));
    expect(await observeNativeState(selected, join(projectRoot, "link"))).toBe(
      "unknown"
    );
  } finally {
    await rm(projectRoot, { recursive: true });
  }
});

test("an archive companion recognizes a missing Rust entry without mistaking another checksum for it", async () => {
  const root = await mkdtemp("/tmp/hac-");
  try {
    const executable = join(root, "hack");
    const entry = join(root, "hack-rust");
    const sums = join(root, "SHA256SUMS");
    const line = `${"a".repeat(64)}  hack-rust`;
    expect(archiveEntry(executable)).toBeUndefined();
    await Bun.write(sums, `${line}.bak\n`);
    expect(archiveEntry(executable)).toBeUndefined();
    await Bun.write(sums, `${line}\n`);
    expect(archiveEntry(executable)).toBe(entry);
    expect(archiveEntry(join(root, "hack-cli-compat"))).toBeUndefined();
    await rm(sums);
    await symlink("missing", sums);
    expect(archiveEntry(executable)).toBe(entry);
  } finally {
    await rm(root, { recursive: true });
  }
});

test("relocated bundle needs the release identity, complete payload and host support", async () => {
  const root = await mkdtemp("/tmp/heb-");
  try {
    const assets = join(root, "relocated");
    const dir = join(assets, "native");
    await mkdir(dir, { recursive: true });
    for (const name of [
      ...NATIVE_RELEASE_EXECUTABLES,
      ...NATIVE_RELEASE_DATA,
    ]) {
      await Bun.write(join(dir, name), name);
      await chmod(join(dir, name), 0o700);
    }
    await Bun.write(
      join(dir, "native-storage-tool.json"),
      JSON.stringify({
        version: 1,
        kind: "native-storage-root-witness",
        platform: "linux",
        architecture: "arm64",
        file: "hack-storage-root-witness",
        bytes: 64,
        sha256: "b".repeat(64),
        sourceRevision: "a".repeat(40),
      })
    );
    const identity = await releaseNativeIdentity(dir);
    const executable = join(root, "hack");
    await Bun.write(executable, "fixture");
    const installation = { assets, executable, identity };
    const yes = async () => "yes" as const;
    const sums = join(dir, "SHA256SUMS");
    expect((await standardCapability(installation, yes)).kind).toBe(
      "bundle_missing"
    );
    await Bun.write(
      sums,
      `${Bun.SHA256.hash("hack-vm-agent", "hex")}  hack-vm-agent\n`
    );
    expect((await standardCapability(installation, yes)).kind).toBe("eligible");
    // A split archive may itself be unpacked in a directory named bin.
    const bin = join(root, "bin");
    await mkdir(bin);
    const peer = join(bin, "hack");
    await Bun.write(peer, "companion");
    const entry = join(bin, "hack-rust");
    await Bun.write(entry, "entry");
    const link = join(root, "linked-cli");
    await symlink(entry, link);
    const adjacent = join(bin, "assets");
    await rename(assets, adjacent);
    for (const command of [peer, entry, link]) {
      expect(
        (await standardCapability({ executable: command, identity }, yes)).kind
      ).toBe("eligible");
    }
    await rename(adjacent, assets);
    expect(
      (await standardCapability(installation, async () => "no")).kind
    ).toBe("vm_unavailable");
    expect(
      (
        await standardCapability(installation, async () => {
          throw new Error("Hypervisor capability check failed");
        })
      ).kind
    ).toBe("vm_unverified");
    for (const change of [
      { identity: identity.replace(/^a/, "c") },
      { binaryOverride: join(root, "stale") },
      { assets: "relative" },
    ]) {
      expect(
        (await standardCapability({ ...installation, ...change }, yes)).kind
      ).toBe("bundle_missing");
    }
    await chmod(join(dir, "hack-vmm"), 0o600);
    expect((await standardCapability(installation, yes)).kind).toBe(
      "bundle_missing"
    );
  } finally {
    await rm(root, { recursive: true });
  }
});

test("Compose preflight uses the selected transport, never the project environment", async () => {
  const root = await mkdtemp("/tmp/hce-");
  try {
    const docker = join(root, "docker");
    await Bun.write(
      docker,
      `#!/bin/sh
test -z "$APP_VALUE" && test "$DOCKER_CONTEXT" = fixture || exit 98
echo "$*" >> "$HOME/calls"
case "$*" in
  "info --format {{.ID}}") echo fixture-id ;;
  "compose version --short") read answer < "$HOME/version"; echo "$answer" ;;
  *) exit 99 ;;
esac
`
    );
    await chmod(docker, 0o700);
    const path = join(
      import.meta.dir,
      "../src/cli/compose-project-evidence.ts"
    );
    const code = `
      import { reachableCompose } from ${JSON.stringify(path)};
      const ok = await reachableCompose(process.cwd(), {
        DOCKER_CONTEXT: "fixture", APP_VALUE: "project"
      });
      process.exit(ok ? 0 : 7);
    `;
    for (const version of ["1.29.0", "v2.28.1-desktop.1", "unknown"]) {
      await Bun.write(join(root, "version"), `${version}\n`);
      const child = Bun.spawn([process.execPath, "-e", code], {
        cwd: root,
        env: privateCliEnv({
          root,
          home: root,
          env: { PATH: root, APP_VALUE: "caller" },
        }),
        stdin: "ignore",
        stdout: "ignore",
        stderr: "pipe",
      });
      const [exit, error] = await Promise.all([
        child.exited,
        new Response(child.stderr).text(),
      ]);
      expect(error).toBe("");
      expect(exit).toBe(version.startsWith("v2") ? 0 : 7);
    }
    expect(await Bun.file(join(root, "calls")).text()).toBe(
      "info --format {{.ID}}\ncompose version --short\n".repeat(3)
    );
  } finally {
    await rm(root, { recursive: true });
  }
});

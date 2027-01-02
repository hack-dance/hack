import { afterEach, describe, expect, spyOn, test } from "bun:test";
import {
  chmodSync,
  existsSync,
  linkSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  symlinkSync,
  truncateSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gunzipSync, gzipSync } from "node:zlib";
import { extractArchive } from "../scripts/installer/bundle.ts";
import {
  Channel,
  launcherBytes,
  MOVED_ROOT_MESSAGE,
  rollbackUninstall,
} from "../scripts/installer/channel.ts";
import { download, secureUrl } from "../scripts/installer/download.ts";
import {
  archiveEntries,
  candidateVersion,
  compareCandidateVersions,
  digest,
  hash,
  jsonBytes,
  MAX_ARCHIVE,
  metadata,
  parseJson,
  SHA256,
} from "../scripts/installer/integrity.ts";
import {
  isFreshInitializerStage,
  publishDirectoryExclusive,
} from "../scripts/installer/publication.ts";
import {
  loadNativeProjectRun,
  saveNativeProjectRun,
} from "../src/backends/native-project-run.ts";
import { fixtureArchive } from "./helpers/candidate-archive.ts";

// Filesystem fixtures may span several bounded subprocesses; the suite default is only 5 s.
const fixtureTest = (name: string, run: () => void | Promise<void>) =>
  test(name, run, 30_000);
const roots: string[] = [];
afterEach(() => {
  for (const root of roots.splice(0)) {
    rmSync(root, { recursive: true, force: true });
  }
});
function scratch() {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "hack-python-free-")));
  roots.push(root);
  return root;
}
function fixture(
  hooks: ConstructorParameters<typeof Channel>[2] = {},
  channelName = "channel"
) {
  const root = scratch();
  const source = join(root, "source-manager");
  writeFileSync(source, "manager-one");
  const channel = new Channel(join(root, channelName), source, {
    signatures: () => {},
    quiescence: () => {},
    ...hooks,
  });
  channel.initialize();
  channel.validate();
  return { root, source, channel };
}
async function installed(channelName?: string) {
  const f = fixture({}, channelName);
  const input = fixtureArchive(f.root);
  await f.channel.install("5.0.0-next.1", input.archive, input.checksum);
  return f;
}

const volumeUuid = () => "ab".repeat(16);

fixtureTest(
  "a renumbered volume resumes publication and launches the shared home without rewriting receipts",
  async () => {
    const { channel, root, source } = fixture({
      volumeUuid,
      device: () => 41,
      checkpoint(point) {
        if (point === "version-published") {
          throw new Error("interrupted");
        }
      },
    });
    const first = "5.0.0-next.1";
    const input = fixtureArchive(root, first);
    await expect(
      channel.install(first, input.archive, input.checksum)
    ).rejects.toThrow("interrupted");
    const open = (device: number) =>
      new Channel(channel.root, source, {
        device: () => device,
        volumeUuid,
        signatures: () => {},
        quiescence: () => {},
      });
    const retry = open(53);
    retry.initialize();
    retry.validate();
    await retry.install(first, input.archive, input.checksum);
    const second = "5.0.0-next.2";
    const output = join(root, "launched");
    const upgrade = fixtureArchive(
      root,
      second,
      "fixture-native",
      `#!/bin/sh
printf '%s' "$HACK_NATIVE_HOME" > '${output}'
`
    );
    await retry.install(second, upgrade.archive, upgrade.checksum, true);
    const receipts = [
      ".channel.json",
      ".selection.json",
      ...[first, second].map((version) => `versions/${version}/.receipt.json`),
    ];
    const hashes = () =>
      receipts.map((name) => digest(join(channel.root, name)));
    const before = hashes();
    const launch = open(66);
    launch.initialize();
    const release = launch.lock(true);
    try {
      expect(launch.state.selected).toBe(second);
      expect(await launch.run(["native", "status"])).toBe(0);
      expect(readFileSync(output, "utf8")).toBe(
        join(channel.root, "versions", first, "native-home")
      );
    } finally {
      release();
    }
    expect(hashes()).toEqual(before);
  }
);

fixtureTest(
  "volume identity never substitutes for a matching home, receipt or bundle",
  async () => {
    const { channel, root, source } = fixture({ volumeUuid, device: () => 41 });
    const input = fixtureArchive(root);
    const version = "5.0.0-next.1";
    await channel.install(version, input.archive, input.checksum);
    const foreign = new Channel(channel.root, source, {
      volumeUuid: () => "cd".repeat(16),
      device: () => 41,
    });
    expect(() => foreign.initialize()).toThrow(MOVED_ROOT_MESSAGE);
    expect(() => foreign.lock(true)).toThrow(MOVED_ROOT_MESSAGE);
    expect(() =>
      new Channel(channel.root, source, {
        volumeUuid: () => "0".repeat(32),
      }).validate()
    ).toThrow("volume UUID");
    const mounted = new Channel(channel.root, source, {
      volumeUuid,
      device: (path) => (path.endsWith("cli-home") ? 91 : 52),
    });
    expect(() => mounted.validate()).toThrow("different volume");
    const reopened = new Channel(channel.root, source, {
      volumeUuid,
      device: () => 52,
    });
    const marker = join(channel.root, ".channel.json");
    const saved = readFileSync(marker);
    writeFileSync(marker, jsonBytes({ ...parseJson(saved), device: 52 }));
    expect(() => reopened.validate()).toThrow("Unexpected JSON fields");
    writeFileSync(marker, saved);
    const directory = join(channel.root, "versions", version);
    const receipt = join(directory, ".receipt.json");
    const original = readFileSync(receipt);
    writeFileSync(receipt, Buffer.concat([original, Buffer.from(" ")]));
    expect(() => reopened.validate()).toThrow("installation receipt changed");
    writeFileSync(receipt, original);
    reopened.validate();
    const cli = join(directory, "bundle/hack-cli");
    writeFileSync(cli, "changed");
    expect(() => reopened.validate()).toThrow(/checksum|digest/i);
    rmSync(cli);
    expect(() => reopened.validate()).toThrow("Incomplete candidate bundle.");
  }
);

fixtureTest(
  "a root copied to the same path (image layer, snapshot) is refused with its cause",
  async () => {
    const f = await installed();
    const root = f.channel.root;
    // Same path, same files and modes, new directory identity: what a
    // container image layer or a restored snapshot gives the channel.
    renameSync(root, `${root}.orig`);
    const copy = Bun.spawnSync(["cp", "-a", `${root}.orig`, root], {
      timeout: 10_000,
    });
    expect(copy.exitCode).toBe(0);
    expect(() => new Channel(root, f.source).validate()).toThrow(
      MOVED_ROOT_MESSAGE
    );
    // The bootstrap's reinstall path gives the same reason, not the generic one.
    expect(() => new Channel(root, f.source).initialize()).toThrow(
      MOVED_ROOT_MESSAGE
    );
    expect(MOVED_ROOT_MESSAGE).toContain("fresh --root");
    // A foreign marker (another path) keeps the generic refusal.
    const other = await installed("other");
    const marker = JSON.parse(
      readFileSync(join(other.channel.root, ".channel.json"), "utf8")
    ) as Record<string, unknown>;
    writeFileSync(
      join(other.channel.root, ".channel.json"),
      jsonBytes({ ...marker, root: "/elsewhere" }),
      { mode: 0o600 }
    );
    expect(() =>
      new Channel(other.channel.root, other.source).validate()
    ).toThrow("Foreign or malformed installation receipt");
  }
);

fixtureTest(
  "managed launches refuse a custom home instead of hiding it from quiescence",
  async () => {
    const f = await installed();
    const previous = process.env.HACK_NATIVE_HOME;
    try {
      process.env.HACK_NATIVE_HOME = join(f.root, "custom");
      await expect(f.channel.run(["up"])).rejects.toThrow(
        "receipt-owned native home"
      );
      // The refusal names the bundle's launcher by path; it is not on PATH.
      await expect(f.channel.run(["up"])).rejects.toThrow(
        join(f.channel.root, "versions/5.0.0-next.1/bundle/hack-v5")
      );
      // A root with a space is printed as one shell word (HACK-2251).
      const spaced = await installed("a channel");
      await expect(spaced.channel.run(["up"])).rejects.toThrow(
        `directly: '${join(spaced.channel.root, "versions/5.0.0-next.1/bundle/hack-v5")}'`
      );
      expect(() => f.channel.requireQuiescent("5.0.0-next.1")).not.toThrow();
      expect(f.channel.environment("5.0.0-next.1").HACK_NATIVE_HOME).toBe(
        join(f.channel.root, "versions/5.0.0-next.1/native-home")
      );
      // Compose retains its existing removal of native selectors.
      expect(
        f.channel.environment("5.0.0-next.1", "compose").HACK_NATIVE_HOME
      ).toBeUndefined();
    } finally {
      if (previous === undefined) {
        Reflect.deleteProperty(process.env, "HACK_NATIVE_HOME");
      } else {
        process.env.HACK_NATIVE_HOME = previous;
      }
    }
  }
);

fixtureTest(
  "uninitialized setup-only homes require the manager's quiescence inspection",
  async () => {
    const f = fixture({ quiescence: undefined });
    const calls = join(f.root, "native-calls");
    const native = `#!/bin/sh
if [ -n "$HACK_NATIVE_HOME" ]; then exit 90; fi
printf '%s\\n' "$*" >> '${calls}'
case "$4" in
  status|down) printf '%s\\n' '{"phase":"uninitialized","process_alive":false}' ;;
  setup)
    if [ "$7" != --quiescence ]; then exit 91; fi
    if [ -f "$2/.hack-local/run/smolvm/owner.json" ]; then ready=false; else ready=true; fi
    printf '{"protocol_version":1,"setup_only":%s}\\n' "$ready"
    ;;
  *) exit 92 ;;
esac
`;
    const input = fixtureArchive(f.root, "5.0.0-next.1", native);
    await f.channel.install("5.0.0-next.1", input.archive, input.checksum);
    const state = join(
      f.channel.root,
      "versions/5.0.0-next.1/native-home/.hack-local"
    );
    mkdirSync(join(state, "setup/downloads"), { recursive: true, mode: 0o700 });
    const previous = process.env.HACK_NATIVE_HOME;
    try {
      process.env.HACK_NATIVE_HOME = join(f.root, "ambient-custom-home");
      f.channel.requireQuiescent("5.0.0-next.1");
    } finally {
      if (previous === undefined) {
        Reflect.deleteProperty(process.env, "HACK_NATIVE_HOME");
      } else {
        process.env.HACK_NATIVE_HOME = previous;
      }
    }
    expect(readFileSync(calls, "utf8")).toContain(
      "runtime setup inspect --json --quiescence"
    );
    mkdirSync(join(state, "run/smolvm"), { recursive: true, mode: 0o700 });
    writeFileSync(join(state, "run/smolvm/owner.json"), "unknown", {
      mode: 0o600,
    });
    expect(() => f.channel.requireQuiescent("5.0.0-next.1")).toThrow(
      "runtime or unknown state"
    );
  }
);

fixtureTest(
  "a stopped Direct project can switch in both directions with a verified same-home inspector",
  async () => {
    const { root, channel } = fixture({ quiescence: undefined });
    const a = "5.0.0-next.41";
    const b = "5.0.0-next.42";
    const mode = join(root, "observation");
    const calls = join(root, "inspections");
    const native = (version: string) => `#!/bin/sh
set -eu
mode=$(cat '${mode}')
case "$3 $4" in
  "runtime status"|"runtime down")
    if [ "$mode" = pool ] && [ '${version}' = '${a}' ]; then
      echo '{"phase":"running","process_alive":true}'
    else
      echo '{"phase":"uninitialized","process_alive":false}'
    fi ;;
  "runtime setup")
    case "$mode" in
      error) exit 1 ;;
      malformed) echo '{}' ;;
      unsafe) echo '{"protocol_version":1,"direct_projects":true,"setup_only":false,"supported_host":true,"state":"unsafe_home"}' ;;
      *) echo '{"protocol_version":1,"direct_projects":true,"setup_only":false,"supported_host":true,"state":"ready"}' ;;
    esac ;;
  "direct-vmm inspect-idle")
    test '${version}' = '${b}' || exit 91
    cat > '${calls}'
    case "$mode" in
      closed) exit 1 ;;
      busy) echo '{"protocol_version":1,"direct_idle":false}' ;;
      unknown) echo 'null' ;;
      wrong) echo '{"protocol_version":1,"direct_idle":true,"home":"elsewhere"}' ;;
      invalid) printf '{"protocol_version":2,"direct_idle":true,"home":"%s"}\n' "$2" ;;
      *) printf '{"protocol_version":1,"home":"%s","direct_idle":true}\\n' "$2" ;;
    esac ;;
  *) exit 92 ;;
esac
`;
    writeFileSync(mode, "idle");
    // Keep the original pre-VMM installation as the home owner.
    const old = "5.0.0-next.1";
    for (const version of [old, a, b]) {
      const input = fixtureArchive(
        root,
        version,
        native(version),
        undefined,
        undefined,
        { vmm: version !== old }
      );
      await channel.install(
        version,
        input.archive,
        input.checksum,
        version !== old
      );
    }
    const original = channel.nativeHome(a);
    expect(channel.nativeHome(old)).toBe(original);
    expect(channel.nativeHome(b)).toBe(original);
    const projects = join(original, ".hack-local/direct/projects");
    const selection = join(channel.root, ".selection.json");
    mkdirSync(join(original, ".hack-local"), { mode: 0o700 });
    const before = readFileSync(selection);
    expect(() => channel.select(a)).toThrow("runtime or unknown state");
    mkdirSync(projects, { recursive: true, mode: 0o700 });
    writeFileSync(join(projects, "marker"), "retained");
    expect(() => channel.select(null)).toThrow("runtime or unknown state");
    expect(() => channel.uninstall(true)).toThrow("runtime or unknown state");
    expect(existsSync(calls)).toBe(false);
    for (const failure of [
      "error",
      "malformed",
      "closed",
      "busy",
      "unknown",
      "unsafe",
      "wrong",
      "invalid",
      "pool",
    ]) {
      writeFileSync(mode, failure);
      expect(() => channel.select(a)).toThrow();
      expect(readFileSync(selection)).toEqual(before);
    }
    writeFileSync(mode, "idle");
    channel.select(a);
    expect(channel.state.selected).toBe(a);
    expect(JSON.parse(readFileSync(calls, "utf8"))).toEqual(
      [b, a].map((name) =>
        join(channel.root, "versions", name, "bundle/hack-vmm")
      )
    );
    channel.select(b);
    expect(channel.state.selected).toBe(b);
    expect(readFileSync(join(projects, "marker"), "utf8")).toBe("retained");
    const after = readFileSync(selection);
    unlinkSync(join(channel.root, "versions", a, "bundle/hack-vmm"));
    expect(() => channel.select(a)).toThrow();
    expect(readFileSync(selection)).toEqual(after);
  }
);

fixtureTest(
  "explicit native setup selects the receipt home even when Compose is the ambient backend",
  async () => {
    const f = fixture();
    const selected = join(f.root, "selected-native-home");
    const launcher = `#!/bin/sh
printf '%s' "$HACK_NATIVE_HOME" > '${selected}'
exit 7
`;
    const input = fixtureArchive(
      f.root,
      "5.0.0-next.1",
      "fixture-native",
      launcher
    );
    await f.channel.install("5.0.0-next.1", input.archive, input.checksum);
    const previous = process.env.HACK_RUNTIME_BACKEND;
    try {
      process.env.HACK_RUNTIME_BACKEND = "compose";
      expect(await f.channel.run(["--no-interactive", "native", "setup"])).toBe(
        7
      );
      expect(readFileSync(selected, "utf8")).toBe(
        join(f.channel.root, "versions/5.0.0-next.1/native-home")
      );
    } finally {
      if (previous === undefined) {
        Reflect.deleteProperty(process.env, "HACK_RUNTIME_BACKEND");
      } else {
        process.env.HACK_RUNTIME_BACKEND = previous;
      }
    }
  }
);

fixtureTest(
  "consecutive managed upgrades and rollback read the original project mapping and CLI state",
  async () => {
    const { root, source, channel } = fixture();
    const projectRoot = join(root, "project");
    const projectDir = join(projectRoot, ".hack");
    mkdirSync(projectDir, { recursive: true, mode: 0o700 });
    const [first, second, third] = [
      "5.0.0-next.1",
      "5.0.0-next.2",
      "5.0.0-next.3",
    ] as const;
    const run = {
      run: "a".repeat(32),
      owner: "b".repeat(32),
      namespace: "c".repeat(64),
      planId: "d".repeat(64),
      effectiveEnvName: null,
      profiles: [],
      aws: null,
    };
    const scope = { projectRoot, projectDir, branch: null };
    const owner = join(channel.root, "versions", first);
    for (const version of [first, second, third]) {
      const input = fixtureArchive(
        root,
        version,
        `#!/bin/sh
test "$2" = '${owner}/native-home' || exit 9
echo '{"phase":"stopped","process_alive":false}'
`,
        `#!/bin/sh
test "$HACK_NATIVE_BINARY" = '${channel.root}/versions/${version}/bundle/hack-native' &&
test "$HACK_NATIVE_HOME" = '${owner}/native-home' &&
test "$(cat "$HACK_HOME/marker")" = original
`
      );
      await channel.install(
        version,
        input.archive,
        input.checksum,
        version !== first
      );
      const manager = new Channel(channel.root, source, {
        signatures: () => {},
      });
      manager.validate();
      if (version === first) {
        writeFileSync(join(owner, "cli-home/marker"), "original");
        await saveNativeProjectRun({
          ...scope,
          nativeHome: manager.nativeHome(first),
          run,
        });
      } else {
        expect(
          readdirSync(join(channel.root, "versions", version)).sort()
        ).toEqual([".receipt.json", "bundle"]);
      }
      expect(await manager.run(["native", "status"])).toBe(0);
      expect(
        await loadNativeProjectRun({
          ...scope,
          nativeHome: manager.nativeHome(version),
        })
      ).toEqual(run);
      manager.requireQuiescent(version);
    }
    for (const version of [second, first]) {
      channel.select(version);
      expect(
        await loadNativeProjectRun({
          ...scope,
          nativeHome: channel.nativeHome(version),
        })
      ).toEqual(run);
    }
  }
);

fixtureTest(
  "a missing upgraded bundle repairs against its original home; a missing data owner refuses",
  async () => {
    const { channel, root, source } = await installed();
    const second = "5.0.0-next.2";
    const input = fixtureArchive(root, second);
    await channel.install(second, input.archive, input.checksum, true);
    const third = "5.0.0-next.3";
    const replacement = fixtureArchive(root, third);
    await channel.install(
      third,
      replacement.archive,
      replacement.checksum,
      true
    );
    const original = channel.nativeHome(third);
    writeFileSync(join(original, "marker"), "retained");
    rmSync(join(channel.root, "versions", third), { recursive: true });
    const inspected: string[] = [];
    const repair = new Channel(
      channel.root,
      source,
      {
        signatures: () => {},
        quiescence: (directory, environment) => {
          expect(directory).toBe(join(channel.root, "versions", second));
          inspected.push(String(environment.HACK_NATIVE_HOME));
        },
      },
      undefined,
      { command: "install", version: third }
    );
    repair.validate();
    await repair.install(third, replacement.archive, replacement.checksum);
    repair.validate();
    expect(inspected).toEqual([]);
    expect(readFileSync(join(repair.nativeHome(third), "marker"), "utf8")).toBe(
      "retained"
    );
    renameSync(
      join(channel.root, "versions/5.0.0-next.1"),
      join(root, "detached-owner")
    );
    expect(() => repair.validate()).toThrow(
      "Restore its original version directory"
    );
  }
);

fixtureTest(
  "upgrading one independently populated legacy home preserves both selections",
  async () => {
    const { channel, root } = await installed();
    const a = "5.0.0-next.1";
    const b = "5.0.0-next.2";
    channel.select(null);
    const second = fixtureArchive(root, b);
    await channel.install(b, second.archive, second.checksum);
    channel.select(b);
    for (const version of [a, b]) {
      writeFileSync(join(channel.nativeHome(version), "owner"), version);
    }
    const c = "5.0.0-next.3";
    const third = fixtureArchive(root, c);
    await channel.install(c, third.archive, third.checksum, true);
    for (const [selected, expected] of [
      [c, b],
      [a, a],
      [b, b],
      [c, b],
    ] as const) {
      channel.select(selected);
      expect(
        readFileSync(join(channel.nativeHome(selected), "owner"), "utf8")
      ).toBe(expected);
    }
    channel.select(a);
    channel.select(c);
    rmSync(join(channel.root, "versions", c), { recursive: true });
    const rollback = new Channel(
      channel.root,
      channel.source,
      {
        signatures: () => {},
        quiescence: (_directory, environment) => {
          if (environment.HACK_NATIVE_HOME === channel.nativeHome(b)) {
            throw new Error("shared home busy");
          }
        },
      },
      undefined,
      { command: "rollback" }
    );
    rollback.validate();
    expect(() => rollback.select(a)).toThrow("shared home busy");
    expect(rollback.state.selected).toBe(c);
  }
);

describe("standalone manager ownership and atomic state", () => {
  fixtureTest(
    "installs, upgrades, rolls back and deselects without touching stable bytes",
    async () => {
      const { root, channel } = fixture();
      const stable = join(root, "hack");
      writeFileSync(stable, "custom stable command");
      const a = fixtureArchive(root);
      const b = fixtureArchive(root, "5.0.0-next.2");
      await channel.install("5.0.0-next.1", a.archive, a.checksum);
      const originalHome = join(
        channel.root,
        "versions/5.0.0-next.1/native-home"
      );
      writeFileSync(join(originalHome, "retained-user-state"), "keep");
      await channel.install("5.0.0-next.2", b.archive, b.checksum);
      expect(channel.state.selected).toBe("5.0.0-next.1");
      await channel.install("5.0.0-next.2", b.archive, b.checksum, true);
      expect(channel.state.previous).toBe("5.0.0-next.1");
      channel.select("5.0.0-next.1");
      expect(channel.state.previous).toBe("5.0.0-next.2");
      channel.select(null);
      expect(channel.state.selected).toBeNull();
      expect(
        readFileSync(join(originalHome, "retained-user-state"), "utf8")
      ).toBe("keep");
      expect(readFileSync(stable, "utf8")).toBe("custom stable command");
      expect(readFileSync(join(channel.root, "bin/hack-next"))).toEqual(
        launcherBytes()
      );
      expect(readdirSync(join(channel.root, "versions"))).toHaveLength(2);
    }
  );
  test("candidate versions follow semver precedence across lines", () => {
    expect(candidateVersion("5.0.0-next.12")).toEqual([0n, 0n, 12n]);
    expect(candidateVersion("5.1.0-next.1")).toEqual([1n, 0n, 1n]);
    const ordered = [
      "5.0.0-next.2",
      "5.0.0-next.10",
      "5.0.0-next.13",
      "5.0.1-next.1",
      "5.1.0-next.1",
      "5.1.0-next.2",
      "5.10.0-next.1",
    ];
    expect(
      [...ordered].reverse().sort((a, b) => compareCandidateVersions(a, b))
    ).toEqual(ordered);
    expect(compareCandidateVersions("5.1.0-next.1", "5.1.0-next.1")).toBe(0);
    for (const value of [
      "5.0.0",
      "5.01.0-next.1",
      "5.0.00-next.1",
      "5.0.0-next.0",
      "6.0.0-next.1",
      "4.2.1-next.1",
      "v5.1.0-next.1",
      "5.1.0-next.1\n",
      `5.0.0-next.${"9".repeat(80)}`,
      12,
    ]) {
      expect(() => candidateVersion(value)).toThrow("5.MINOR.PATCH-next.N");
    }
  });
  fixtureTest(
    "upgrades from a 5.0.0 candidate to the next line and refuses moving back",
    async () => {
      const { root, channel } = fixture();
      const current = fixtureArchive(root, "5.0.0-next.13");
      const nextLine = fixtureArchive(root, "5.1.0-next.1");
      const older = fixtureArchive(root, "5.0.0-next.14");
      await channel.install("5.0.0-next.13", current.archive, current.checksum);
      await channel.install(
        "5.1.0-next.1",
        nextLine.archive,
        nextLine.checksum,
        true
      );
      expect(channel.state.selected).toBe("5.1.0-next.1");
      await expect(
        channel.install("5.0.0-next.14", older.archive, older.checksum, true)
      ).rejects.toThrow("must increase");
      channel.validate();
      expect(Object.keys(channel.state.installed).sort()).toEqual([
        "5.0.0-next.13",
        "5.1.0-next.1",
      ]);
      channel.select("5.0.0-next.13");
      expect(channel.state.previous).toBe("5.1.0-next.1");
    }
  );
  fixtureTest(
    "bad hashes, failed executor checks and changed bytes preserve selection",
    async () => {
      const { root, source, channel } = await installed();
      const before = readFileSync(join(channel.root, ".selection.json"));
      const b = fixtureArchive(root, "5.0.0-next.2");
      await expect(
        channel.install("5.0.0-next.2", b.archive, "0".repeat(64), true)
      ).rejects.toThrow("checksum");
      const fail = new Channel(channel.root, source, {
        signatures: () => {},
        quiescence: () => {
          throw new Error("executor unavailable");
        },
      });
      fail.validate();
      expect(() => fail.select(null)).toThrow("executor unavailable");
      expect(readFileSync(join(channel.root, ".selection.json"))).toEqual(
        before
      );
      writeFileSync(
        join(channel.root, "versions/5.0.0-next.1/bundle/hack-cli"),
        "changed"
      );
      expect(() => channel.validate()).toThrow("checksum mismatch");
      expect(readFileSync(join(channel.root, ".selection.json"))).toEqual(
        before
      );
    }
  );
  fixtureTest(
    "kernel shared launch locks exclude selection and exclusive locks exclude launch",
    () => {
      const { source, channel } = fixture();
      const second = new Channel(channel.root, source);
      const release = channel.lock(true);
      const releaseSecond = second.lock(true);
      expect(() => second.lock()).toThrow("active");
      releaseSecond();
      release();
      const exclusive = channel.lock();
      expect(() => second.lock(true)).toThrow("active");
      exclusive();
      second.lock()();
    }
  );
  fixtureTest(
    "refuses Python layouts, nonempty roots, symlink roots and hardlinked managers intact",
    () => {
      const root = scratch();
      const source = join(root, "manager");
      writeFileSync(source, "new");
      const legacy = join(root, "legacy");
      mkdirSync(legacy, { mode: 0o700 });
      writeFileSync(join(legacy, "manager.py"), "original python manager", {
        mode: 0o600,
      });
      const before = readFileSync(join(legacy, "manager.py"));
      const legacyChannel = new Channel(legacy, source);
      expect(() => legacyChannel.initialize()).toThrow("separate --root");
      writeFileSync(
        join(legacy, ".channel.json"),
        jsonBytes({ schema: "hack.prerelease-install/v1" }),
        { mode: 0o600 }
      );
      expect(() => legacyChannel.validate()).toThrow();
      expect(readFileSync(join(legacy, "manager.py"))).toEqual(before);
      symlinkSync(legacy, join(root, "alias"));
      expect(() => new Channel(join(root, "alias"), source)).toThrow(
        "symlinks"
      );
      const f = fixture();
      linkSync(join(f.channel.root, "manager"), join(f.root, "hardlink"));
      expect(() => f.channel.validate()).toThrow("Hard-linked");
    }
  );
  fixtureTest(
    "an interrupted first install resumes only from the verified original archive",
    async () => {
      const { root, channel, source } = fixture({
        checkpoint: (point) => {
          if (point === "version-published") {
            throw new Error("fixture interruption");
          }
        },
      });
      const input = fixtureArchive(root);
      await expect(
        channel.install("5.0.0-next.1", input.archive, input.checksum)
      ).rejects.toThrow("interruption");
      const recovered = new Channel(channel.root, source, {
        signatures: () => {},
        quiescence: () => {},
      });
      recovered.validate();
      expect(recovered.state.selected).toBeNull();
      expect(
        existsSync(join(channel.root, "versions/5.0.0-next.1/.receipt.json"))
      ).toBe(true);
      const version = "5.0.0-next.1";
      const path = join(channel.root, "versions", version);
      const before = lstatSync(path);
      const home = join(path, "native-home");
      const receipt = digest(join(path, ".receipt.json"));
      const originalHome = lstatSync(home).ino;
      const other = fixtureArchive(scratch(), version, "different native");
      await expect(
        recovered.install(version, other.archive, other.checksum)
      ).rejects.toThrow("retained");
      // Even a self-consistent retained bundle cannot vouch for which
      // archive it came from. Compare the actual payload against the stage.
      const receiptPath = join(path, ".receipt.json");
      const original = readFileSync(receiptPath);
      writeFileSync(
        receiptPath,
        jsonBytes({ ...parseJson(original), archive_sha256: other.checksum })
      );
      await expect(
        recovered.install(version, other.archive, other.checksum)
      ).rejects.toThrow("retained");
      writeFileSync(receiptPath, original);
      recovered.validate();
      expect(recovered.state.selected).toBeNull();
      expect(recovered.state.installed).toEqual({});
      await recovered.install(version, input.archive, input.checksum);
      recovered.validate();
      expect(recovered.state.selected).toBe(version);
      expect(recovered.state.previous).toBeNull();
      expect(recovered.state.installed[version]).toBe(receipt);
      expect(lstatSync(path).ino).toBe(before.ino);
      expect(lstatSync(home).ino).toBe(originalHome);
      expect(
        readdirSync(channel.root).some((name) => name.startsWith(".stage-"))
      ).toBe(false);
    }
  );
  fixtureTest(
    "retry keeps an independent populated home, rechecks signatures and finishes the directory sync",
    async () => {
      const version = "5.0.0-next.1";
      let failSync = true;
      let rejectRetained = false;
      const { root, channel } = fixture({
        signatures: (bundle) => {
          if (
            rejectRetained &&
            bundle.endsWith(`/versions/${version}/bundle`)
          ) {
            throw new Error("retained signature refused");
          }
        },
        checkpoint: (point) => {
          if (failSync && point === "sync:version") {
            throw new Error("sync failed");
          }
        },
      });
      const input = fixtureArchive(root, version);
      const install = () =>
        channel.install(version, input.archive, input.checksum);
      await expect(install()).rejects.toThrow("durability is uncertain");
      const marker = join(
        channel.root,
        "versions",
        version,
        "cli-home",
        "marker"
      );
      writeFileSync(marker, "fixture data");
      await expect(install()).rejects.toThrow("populated unregistered");
      expect(readFileSync(marker, "utf8")).toBe("fixture data");
      renameSync(marker, join(root, "saved"));
      rejectRetained = true;
      await expect(install()).rejects.toThrow("retained signature refused");
      rejectRetained = false;
      await expect(install()).rejects.toThrow("durability is uncertain");
      channel.validate();
      expect(channel.state.selected).toBeNull();
      expect(channel.state.installed).toEqual({});
      failSync = false;
      await install();
      channel.validate();
      expect(channel.state.selected).toBe(version);
    }
  );
  fixtureTest(
    "an interrupted forward upgrade must retain the same home and rollback target",
    async () => {
      const { root, channel, source } = await installed();
      const prior = "5.0.0-next.1";
      const version = "5.0.0-next.2";
      const input = fixtureArchive(root, version);
      const marker = join(channel.nativeHome(prior), "marker");
      writeFileSync(marker, "retained");
      const interrupted = new Channel(channel.root, source, {
        signatures: () => {},
        checkpoint: (point) => {
          if (point === "version-published") {
            throw new Error("fixture interruption");
          }
        },
      });
      interrupted.validate();
      await expect(
        interrupted.install(version, input.archive, input.checksum, true)
      ).rejects.toThrow("fixture interruption");
      channel.validate();
      expect(channel.state.selected).toBe(prior);
      const destination = join(channel.root, "versions", version);
      const inode = lstatSync(destination).ino;
      channel.select(null);
      await expect(
        channel.install(version, input.archive, input.checksum)
      ).rejects.toThrow("home owner");
      channel.validate();
      expect(channel.state.selected).toBeNull();
      channel.select(prior);
      await channel.install(version, input.archive, input.checksum, true);
      channel.validate();
      expect(channel.state.selected).toBe(version);
      expect(channel.state.previous).toBe(prior);
      expect(channel.nativeHome(version)).toBe(channel.nativeHome(prior));
      expect(lstatSync(destination).ino).toBe(inode);
      channel.select(prior);
      expect(readFileSync(marker, "utf8")).toBe("retained");
    }
  );
  for (const point of [
    "upgrade-journal",
    "upgrade-manager",
    "upgrade-receipt",
  ]) {
    fixtureTest(
      `manager upgrade resumes ${point} with originals and selection intact`,
      () => {
        const { root, channel } = fixture();
        const original = readFileSync(join(channel.root, "manager"));
        const selection = readFileSync(join(channel.root, ".selection.json"));
        const target = join(root, "new-manager");
        writeFileSync(target, "manager-two");
        const hooks = {
          predecessors: [hash(original)],
          checkpoint: (at: string) => {
            if (at === point) {
              throw new Error("fixture interruption");
            }
          },
        };
        const upgrade = new Channel(channel.root, target, hooks);
        expect(() => upgrade.upgradeManager()).toThrow("interruption");
        expect(() => channel.validate()).toThrow("pending");
        const recover = new Channel(channel.root, target, {
          predecessors: [hash(original)],
        });
        const release = recover.lock(false, true);
        try {
          recover.upgradeManager();
        } finally {
          release();
        }
        recover.validate();
        expect(readFileSync(join(channel.root, "manager"), "utf8")).toBe(
          "manager-two"
        );
        expect(readFileSync(join(channel.root, ".selection.json"))).toEqual(
          selection
        );
        const stage = readdirSync(channel.root).find((name) =>
          name.startsWith(".stage-")
        ) as string;
        expect(
          readFileSync(join(channel.root, stage, "manager-before"))
        ).toEqual(original);
      }
    );
  }
  fixtureTest(
    "unknown manager and changed recovery selection refuse without overwriting originals",
    () => {
      const { root, channel } = fixture();
      const target = join(root, "new");
      writeFileSync(target, "new manager");
      const original = readFileSync(join(channel.root, "manager"));
      expect(() => new Channel(channel.root, target).upgradeManager()).toThrow(
        "reviewed predecessors"
      );
      const upgrade = new Channel(channel.root, target, {
        predecessors: [hash(original)],
        checkpoint: (point) => {
          if (point === "upgrade-journal") {
            throw new Error("interrupted");
          }
        },
      });
      expect(() => upgrade.upgradeManager()).toThrow("interrupted");
      writeFileSync(join(channel.root, ".selection.json"), "{}\n", {
        mode: 0o600,
      });
      expect(() =>
        new Channel(channel.root, target, {
          predecessors: [hash(original)],
        }).upgradeManager()
      ).toThrow("Selection changed");
      expect(readFileSync(join(channel.root, "manager"))).toEqual(original);
    }
  );
});

function changedHeader(archive: string, change: (header: Buffer) => void) {
  const tar = gunzipSync(readFileSync(archive));
  const header = tar.subarray(0, 512);
  change(header);
  header.fill(32, 148, 156);
  const sum = header
    .reduce((a, b) => a + b, 0)
    .toString(8)
    .padStart(6, "0");
  header.write(`${sum}\0 `, 148, "ascii");
  return gzipSync(tar);
}
describe("bounded input boundaries", () => {
  fixtureTest(
    "independent system ustar fixture accepted; links, traversal, extensions, size and corruption rejected before extraction",
    () => {
      const root = scratch();
      const { archive, checksum } = fixtureArchive(root);
      expect(archiveEntries(readFileSync(archive)).size).toBe(8);
      const tar = gunzipSync(readFileSync(archive));
      const corruptPayload = Buffer.from(tar);
      corruptPayload[512] = (corruptPayload[512] ?? 0) ^ 1;
      const variants = [
        gzipSync(Buffer.concat([tar.subarray(0, 1024), tar])),
        gzipSync(corruptPayload),
        changedHeader(archive, (h) => {
          h.fill(0, 0, 100);
          h.write("../escape", 0);
        }),
        ...["1", "2", "5", "x", "g", "S"].map((type) =>
          changedHeader(archive, (h) => {
            h.write(type, 156);
          })
        ),
        changedHeader(archive, (h) => {
          h.write("77777777777\0", 124);
        }),
        gzipSync(gunzipSync(readFileSync(archive)).subarray(0, 700)),
        Buffer.from("not gzip"),
      ];
      for (const [index, bytes] of variants.entries()) {
        const path = join(root, `bad-${index}`);
        writeFileSync(path, bytes);
        const destination = join(root, `out-${index}`);
        expect(() =>
          extractArchive({
            archive: path,
            checksum: hash(bytes),
            destination,
            version: "5.0.0-next.1",
            signatures: () => {},
          })
        ).toThrow();
        expect(existsSync(destination)).toBe(false);
      }
      expect(() =>
        extractArchive({
          archive,
          checksum: "0".repeat(64),
          destination: join(root, "out"),
          version: "5.0.0-next.1",
        })
      ).toThrow("checksum");
      expect(digest(archive)).toBe(checksum);
    }
  );
  fixtureTest(
    "duplicate escaped JSON fields, malformed identity and foreign downloads refuse",
    async () => {
      expect(() => candidateVersion("5.0.0-next.1\n")).toThrow();
      expect(SHA256.test(`${"a".repeat(64)}\n`)).toBe(false);
      expect(() => parseJson('{"a":1,"\\u0061":2}')).toThrow("Duplicate");
      expect(() => parseJson('{"x":{"a":1,"a":2}}')).toThrow("Duplicate");
      expect(() => metadata(jsonBytes({}), "5.0.0-next.1")).toThrow();
      for (const url of [
        "http://github.com/a",
        "https://github.com.evil.test/a",
        "https://user@github.com/a",
        "https://github.com:444/a",
        "https://github.com/a#x",
        "file:///tmp/a",
      ]) {
        expect(() => secureUrl(url)).toThrow();
      }
      expect(secureUrl("https://github.com/hack-dance/hack").hostname).toBe(
        "github.com"
      );
      const root = scratch();
      await expect(
        download("http://example.invalid", join(root, "never"), 10)
      ).rejects.toThrow("non-HTTPS");
      expect(existsSync(join(root, "never"))).toBe(false);
    }
  );
  fixtureTest(
    "foreign home identity and unsafe receipt modes are rejected",
    async () => {
      const { channel } = await installed();
      const receipt = join(channel.root, ".selection.json");
      chmodSync(receipt, 0o644);
      expect(() => channel.validate()).toThrow("Unsafe mode");
      chmodSync(receipt, 0o600);
      const home = join(channel.root, "versions/5.0.0-next.1/native-home");
      renameSync(home, join(channel.root, "../original-home"));
      mkdirSync(home, { mode: 0o700 });
      expect(() => channel.validate()).toThrow(
        "Candidate home identity changed"
      );
    }
  );
});

describe("reviewed initialization and durability boundaries", () => {
  fixtureTest(
    "first initialization retries every publication boundary without adopting or removing interrupted stages",
    () => {
      for (const point of [
        "init-stage",
        "init-manager",
        "init-launcher",
        "init-channel",
        "init-selection",
        "init-lock",
        "init-ready",
        "init-published",
      ]) {
        const root = scratch();
        const source = join(root, "source");
        writeFileSync(source, "fixture-manager");
        const target = join(root, "channel");
        const interrupted = new Channel(target, source, {
          checkpoint: (at) => {
            if (at === point) {
              throw new Error("fixture first-init interruption");
            }
          },
        });
        expect(() => interrupted.initialize()).toThrow(
          point === "init-published"
            ? "durability is uncertain"
            : "first-init interruption"
        );
        expect(existsSync(target)).toBe(point === "init-published");
        const retained = readdirSync(root).filter((name) =>
          name.includes(".init-")
        );
        const retry = new Channel(target, source);
        retry.initialize();
        retry.validate();
        expect(retry.state.selected).toBeNull();
        expect(readdirSync(target).sort()).toEqual(
          [
            ".channel.json",
            ".selection.json",
            ".manager.lock",
            "manager",
            "bin",
            "versions",
          ].sort()
        );
        for (const stage of retained) {
          expect(existsSync(join(root, stage))).toBe(true);
        }
      }
    }
  );
  fixtureTest(
    "concurrent initializers publish exactly one complete root and remove only their fresh losing stage",
    async () => {
      const root = scratch();
      const source = join(root, "source");
      writeFileSync(source, "fixture-manager");
      const target = join(root, "channel");
      const module = new URL("../scripts/installer/channel.ts", import.meta.url)
        .pathname;
      const code = `import {Channel} from ${JSON.stringify(module)}; import {readSync} from "node:fs"; new Channel(${JSON.stringify(target)},${JSON.stringify(source)},{checkpoint(point){if(point==="init-ready"){process.stdout.write("ready\\n");readSync(0,Buffer.alloc(1),0,1,null);}}}).initialize();`;
      const children = [0, 1].map(() =>
        Bun.spawn([process.execPath, "-e", code], {
          stdin: "pipe",
          stdout: "pipe",
          stderr: "pipe",
          timeout: 10_000,
        })
      );
      try {
        for (const child of children) {
          const reader = child.stdout.getReader();
          const ready = await reader.read();
          reader.releaseLock();
          expect(new TextDecoder().decode(ready.value)).toContain("ready");
        }
        for (const child of children) {
          child.stdin.write("x");
          child.stdin.end();
        }
        for (const child of children) {
          expect(await new Response(child.stderr).text()).toBe("");
          expect(await child.exited).toBe(0);
        }
        const result = new Channel(target, source);
        result.validate();
        expect(
          readdirSync(root).filter((name) => name.includes(".init-"))
        ).toHaveLength(0);
      } finally {
        for (const child of children) {
          if (child.exitCode === null) {
            child.kill();
            await child.exited;
          }
        }
      }
    }
  );
  fixtureTest(
    "no-replace publication refuses even an existing empty destination",
    () => {
      const root = scratch();
      const source = join(root, "source");
      writeFileSync(source, "fixture-manager");
      const target = join(root, "empty");
      mkdirSync(target, { mode: 0o700 });
      expect(() => new Channel(target, source).initialize()).toThrow(
        "existing installation root"
      );
      expect(readdirSync(target)).toEqual([]);
    }
  );
  fixtureTest(
    "selection sync failure reports uncertainty and on-disk readback is authoritative",
    async () => {
      const { channel, source } = await installed();
      const fail = new Channel(channel.root, source, {
        signatures: () => {},
        quiescence: () => {},
        checkpoint: (point) => {
          if (point === "sync:.selection.json") {
            throw new Error("fixture directory sync failure");
          }
        },
      });
      fail.validate();
      expect(() => fail.select(null)).toThrow("durability is uncertain");
      const readback = new Channel(channel.root, source);
      readback.validate();
      expect(readback.state.selected).toBeNull();
      expect(readback.state.previous).toBe("5.0.0-next.1");
      expect(
        existsSync(join(channel.root, "versions/5.0.0-next.1/native-home"))
      ).toBe(true);
    }
  );
  fixtureTest(
    "version rename sync failure retains published version without claiming its selection committed",
    async () => {
      const { root, channel, source } = await installed();
      const second = fixtureArchive(root, "5.0.0-next.2");
      const fail = new Channel(channel.root, source, {
        signatures: () => {},
        quiescence: () => {},
        checkpoint: (point) => {
          if (point === "sync:version") {
            throw new Error("fixture directory sync failure");
          }
        },
      });
      fail.validate();
      await expect(
        fail.install("5.0.0-next.2", second.archive, second.checksum, true)
      ).rejects.toThrow("durability is uncertain");
      const readback = new Channel(channel.root, source);
      readback.validate();
      expect(readback.state.selected).toBe("5.0.0-next.1");
      expect(readback.state.installed["5.0.0-next.2"]).toBeUndefined();
      expect(
        existsSync(join(channel.root, "versions/5.0.0-next.2/.receipt.json"))
      ).toBe(true);
    }
  );
  for (const point of [
    "sync:journal",
    "sync:manager",
    "sync:.channel.json",
    "sync:journal-removed",
  ]) {
    fixtureTest(
      `manager sync failure ${point} preserves recoverable authoritative state and originals`,
      () => {
        const { root, channel } = fixture();
        const original = readFileSync(join(channel.root, "manager"));
        const selection = readFileSync(join(channel.root, ".selection.json"));
        const source = join(root, "new-manager");
        writeFileSync(source, "fixture-new-manager");
        const fail = new Channel(channel.root, source, {
          predecessors: [hash(original)],
          checkpoint: (at) => {
            if (at === point) {
              throw new Error("fixture directory sync failure");
            }
          },
        });
        expect(() => fail.upgradeManager()).toThrow("durability is uncertain");
        const pending = existsSync(join(channel.root, ".manager-upgrade.json"));
        expect(pending).toBe(point !== "sync:journal-removed");
        const recover = new Channel(channel.root, source, {
          predecessors: [hash(original)],
        });
        const release = recover.lock(false, true);
        try {
          recover.upgradeManager();
        } finally {
          release();
        }
        recover.validate();
        expect(readFileSync(join(channel.root, "manager"), "utf8")).toBe(
          "fixture-new-manager"
        );
        expect(readFileSync(join(channel.root, ".selection.json"))).toEqual(
          selection
        );
        const stage = readdirSync(channel.root).find((name) =>
          name.startsWith(".stage-")
        ) as string;
        expect(
          readFileSync(join(channel.root, stage, "manager-before"))
        ).toEqual(original);
      }
    );
  }
  fixtureTest(
    "digest binds its size and bytes to the opened descriptor when the pathname changes",
    () => {
      const root = scratch();
      const path = join(root, "data");
      writeFileSync(path, "opened bytes");
      const result = digest(path, () => {
        renameSync(path, join(root, "original"));
        writeFileSync(path, "replacement");
      });
      expect(result).toBe(hash(Buffer.from("opened bytes")));
      expect(readFileSync(path, "utf8")).toBe("replacement");
    }
  );
});
fixtureTest(
  "actual Python channel with an interrupted old manager journal refuses unchanged before recovery advice",
  () => {
    const root = scratch();
    const target = join(root, "python-channel");
    const code = `import importlib.util, pathlib, sys
def load(name, path):
 spec=importlib.util.spec_from_file_location(name,path)
 module=importlib.util.module_from_spec(spec)
 spec.loader.exec_module(module)
 return module
old=load('old_manager',sys.argv[2])
old.Channel(pathlib.Path(sys.argv[1])).initialize()
current=load('current_manager',sys.argv[3])
def interrupted(*args):
 raise RuntimeError('fixture interrupted old upgrade')
current.atomic_file=interrupted
channel=current.Channel(pathlib.Path(sys.argv[1]))
with channel.lock(manager_upgrade=True):
 try:
  channel.upgrade_manager()
 except RuntimeError as error:
  assert str(error)=='fixture interrupted old upgrade'
assert (pathlib.Path(sys.argv[1])/'.manager-upgrade.json').is_file()
`;
    const python = Bun.spawnSync(
      [
        "python3",
        "-I",
        "-B",
        "-c",
        code,
        target,
        new URL("./fixtures/prerelease-manager-storage-v5.py", import.meta.url)
          .pathname,
        new URL("../scripts/install-prerelease.py", import.meta.url).pathname,
      ],
      { stdout: "pipe", stderr: "pipe", timeout: 10_000 }
    );
    expect(python.stderr.toString()).toBe("");
    expect(python.exitCode).toBe(0);
    const inventory = (directory: string): Record<string, string> => {
      const result: Record<string, string> = {};
      for (const name of readdirSync(directory)) {
        const path = join(directory, name);
        const info = lstatSync(path);
        result[name] = info.isDirectory()
          ? JSON.stringify(inventory(path))
          : `${info.mode}:${digest(path)}`;
      }
      return result;
    };
    const before = inventory(target);
    const source = join(root, "new-compiled-fixture");
    writeFileSync(source, "fixture");
    const channel = new Channel(target, source);
    for (const operation of [
      () => channel.initialize(),
      () => channel.validate(),
      () => channel.lock(),
      () => channel.lock(false, true),
    ]) {
      expect(operation).toThrow(
        "cannot migrate or recover a Python manager journal"
      );
    }
    expect(inventory(target)).toEqual(before);
  }
);
fixtureTest(
  "a mismatched external manager refuses before fetching a complete archive",
  async () => {
    const { root, channel } = fixture();
    const source = join(root, "different-manager");
    writeFileSync(source, "unreviewed manager");
    const external = new Channel(channel.root, source);
    external.validate();
    const mock = spyOn(globalThis, "fetch").mockRejectedValue(
      new Error("unexpected download")
    );
    try {
      // The refusal names the takeover step instead of a missing allowlist.
      await expect(external.install("5.0.0-next.2")).rejects.toThrow(
        "upgrade-manager"
      );
      expect(mock).not.toHaveBeenCalled();
    } finally {
      mock.mockRestore();
    }
  }
);
fixtureTest(
  "an oversized opened descriptor cannot evade the bound by swapping in a small pathname",
  () => {
    const root = scratch();
    const path = join(root, "oversized");
    writeFileSync(path, "");
    truncateSync(path, MAX_ARCHIVE + 1);
    expect(() =>
      digest(path, () => {
        renameSync(path, join(root, "retained-oversized"));
        writeFileSync(path, "small");
      })
    ).toThrow("Oversized");
    expect(readFileSync(path, "utf8")).toBe("small");
  }
);
fixtureTest(
  "OS no-replace rename preserves an existing empty target and the complete source",
  () => {
    const root = scratch();
    const source = join(root, "stage");
    const target = join(root, "existing");
    mkdirSync(source, { mode: 0o700 });
    mkdirSync(target, { mode: 0o700 });
    writeFileSync(join(source, "keep"), "original");
    const before = lstatSync(target);
    expect(publishDirectoryExclusive(source, target)).toBe(false);
    expect(lstatSync(target).ino).toBe(before.ino);
    expect(readdirSync(target)).toEqual([]);
    expect(readFileSync(join(source, "keep"), "utf8")).toBe("original");
  }
);
fixtureTest(
  "outer archive checksum pins precisely the opened bytes parsed, even when the pathname is replaced",
  () => {
    const root = scratch();
    const first = fixtureArchive(root);
    const second = fixtureArchive(root, "5.0.0-next.2");
    const replacement = readFileSync(second.archive);
    const destination = join(root, "accepted");
    const result = extractArchive({
      archive: first.archive,
      checksum: first.checksum,
      destination,
      version: "5.0.0-next.1",
      signatures: () => {},
      afterArchiveOpen: () => {
        renameSync(first.archive, join(root, "retained-original.gz"));
        writeFileSync(first.archive, replacement);
      },
    });
    expect(result.identity.version).toBe("5.0.0-next.1");
    expect(digest(first.archive)).toBe(second.checksum);
    const source = join(root, "negative.gz");
    const original = readFileSync(join(root, "retained-original.gz"));
    writeFileSync(source, original);
    const corrupted = Buffer.from(original);
    corrupted[0] = (corrupted[0] ?? 0) ^ 1;
    expect(() =>
      extractArchive({
        archive: source,
        checksum: first.checksum,
        destination: join(root, "never-written"),
        version: "5.0.0-next.1",
        signatures: () => {},
        afterArchiveOpen: () => {
          writeFileSync(source, corrupted);
          renameSync(source, join(root, "retained-corrupt.gz"));
          writeFileSync(source, original);
        },
      })
    ).toThrow("Archive checksum");
    expect(existsSync(join(root, "never-written"))).toBe(false);
    expect(digest(source)).toBe(first.checksum);
  }
);
fixtureTest(
  "existing-root preflight does not validate unlocked; kernel admission still refuses a changed manager",
  () => {
    const { channel, source } = fixture();
    const existing = new Channel(channel.root, source);
    const full = spyOn(existing, "validate");
    const release = channel.lock();
    try {
      chmodSync(join(channel.root, "manager"), 0o700);
      writeFileSync(
        join(channel.root, "manager"),
        "temporarily changed by the lock owner"
      );
      chmodSync(join(channel.root, "manager"), 0o500);
      existing.initialize();
      expect(full).not.toHaveBeenCalled();
      expect(() => existing.lock()).toThrow("active");
      expect(full).not.toHaveBeenCalled();
    } finally {
      release();
    }
    expect(() => existing.lock()).toThrow("manager or launcher changed");
    expect(full).toHaveBeenCalledTimes(1);
    full.mockRestore();
  }
);
fixtureTest(
  "confirmed loser removes only its recorded fresh stage and validates the winner only under lock",
  () => {
    const root = scratch();
    const source = join(root, "source");
    writeFileSync(source, "fixture-manager");
    const target = join(root, "channel");
    const historical = join(root, `.channel.init-${"a".repeat(32)}`);
    mkdirSync(historical, { mode: 0o700 });
    writeFileSync(join(historical, "keep"), "historical original");
    let fresh = "";
    const first = new Channel(target, source, {
      checkpoint(point) {
        if (point === "init-ready") {
          fresh = join(
            root,
            readdirSync(root).find(
              (name) =>
                name.startsWith(".channel.init-") &&
                join(root, name) !== historical
            ) as string
          );
          new Channel(target, source).initialize();
        }
      },
    });
    const full = spyOn(first, "validate");
    first.initialize();
    expect(full).not.toHaveBeenCalled();
    expect(existsSync(fresh)).toBe(false);
    expect(readFileSync(join(historical, "keep"), "utf8")).toBe(
      "historical original"
    );
    const release = first.lock();
    release();
    expect(full).toHaveBeenCalledTimes(1);
    full.mockRestore();
  }
);
for (const replacement of ["directory", "file", "symlink"] as const) {
  fixtureTest(
    `loser cleanup preserves a ${replacement} replacement and the original staged bytes`,
    () => {
      const root = scratch();
      const source = join(root, "source");
      writeFileSync(source, "fixture-manager");
      const target = join(root, "channel");
      const external = join(root, "unowned-by-initializer");
      mkdirSync(external, { mode: 0o700 });
      writeFileSync(join(external, "keep"), "replacement original");
      let fresh = "";
      const saved = join(root, "original-stage-preserved");
      const first = new Channel(target, source, {
        checkpoint(point) {
          if (point === "init-ready") {
            fresh = join(
              root,
              readdirSync(root).find((name) =>
                name.startsWith(".channel.init-")
              ) as string
            );
            new Channel(target, source).initialize();
          }
          if (point === "init-loser") {
            renameSync(fresh, saved);
            if (replacement === "directory") {
              mkdirSync(fresh, { mode: 0o700 });
              writeFileSync(join(fresh, "keep"), "foreign replacement");
            } else if (replacement === "file") {
              writeFileSync(fresh, "foreign replacement");
            } else {
              symlinkSync(external, fresh);
            }
          }
        },
      });
      expect(() => first.initialize()).toThrow(
        "retained because its type, ownership, mode or identity changed"
      );
      expect(existsSync(fresh)).toBe(true);
      expect(readFileSync(join(saved, "manager"), "utf8")).toBe(
        "fixture-manager"
      );
      expect(readFileSync(join(external, "keep"), "utf8")).toBe(
        "replacement original"
      );
      if (replacement === "directory") {
        expect(readFileSync(join(fresh, "keep"), "utf8")).toBe(
          "foreign replacement"
        );
      }
      if (replacement === "file") {
        expect(readFileSync(fresh, "utf8")).toBe("foreign replacement");
      }
      const winner = new Channel(target, source);
      const release = winner.lock();
      release();
    }
  );
}
fixtureTest(
  "fresh-stage identity gate rejects a foreign UID without changing filesystem ownership",
  () => {
    const root = scratch();
    const observed = lstatSync(root);
    const uid = process.getuid?.();
    expect(isFreshInitializerStage(observed, observed, uid)).toBe(true);
    expect(
      isFreshInitializerStage(
        observed,
        { ...observed, isDirectory: () => true, uid: observed.uid + 1 },
        uid
      )
    ).toBe(false);
    expect(
      isFreshInitializerStage(
        { ...observed, isDirectory: () => true, uid: observed.uid + 1 },
        observed,
        uid
      )
    ).toBe(false);
  }
);

fixtureTest(
  "uninstall previews read-only, retains complete homes on apply and rolls back without replacing an occupied root",
  async () => {
    const f = await installed();
    const home = join(f.channel.root, "versions/5.0.0-next.1/native-home");
    const sentinel = "synthetic-retained-home-value";
    writeFileSync(join(home, "user-state"), sentinel);
    const before = readdirSync(f.root).sort();
    const preview = f.channel.uninstall();
    expect(preview.applied).toBe(false);
    expect(readdirSync(f.root).sort()).toEqual(before);
    expect(existsSync(preview.manifest)).toBe(false);
    const result = f.channel.uninstall(true);
    expect(result.applied).toBe(true);
    expect(existsSync(f.channel.root)).toBe(false);
    expect(
      readFileSync(
        join(result.to, "versions/5.0.0-next.1/native-home/user-state"),
        "utf8"
      )
    ).toBe(sentinel);
    expect(readFileSync(result.manifest, "utf8").includes(sentinel)).toBe(
      false
    );
    mkdirSync(f.channel.root, { mode: 0o700 });
    expect(() =>
      rollbackUninstall(f.channel.root, result.manifest, f.source)
    ).toThrow("occupied");
    rmSync(f.channel.root, { recursive: true });
    rollbackUninstall(f.channel.root, result.manifest, f.source);
    f.channel.validate();
    expect(readFileSync(join(home, "user-state"), "utf8")).toBe(sentinel);
  }
);
fixtureTest(
  "uninstall refuses a busy candidate without moving it or writing a manifest",
  async () => {
    let busy = false;
    const f = fixture({
      quiescence: () => {
        if (busy) {
          throw new Error("fixture active candidate");
        }
      },
    });
    const input = fixtureArchive(f.root);
    await f.channel.install("5.0.0-next.1", input.archive, input.checksum);
    busy = true;
    const before = readdirSync(f.root).sort();
    expect(() => f.channel.uninstall(true)).toThrow("active candidate");
    expect(readdirSync(f.root).sort()).toEqual(before);
    f.channel.validate();
  }
);
fixtureTest(
  "fresh install reclaims only recognized private abandoned stages",
  async () => {
    const f = fixture();
    const stage = join(f.channel.root, `.stage-${"a".repeat(32)}`);
    mkdirSync(stage, { mode: 0o700 });
    writeFileSync(join(stage, "partial-download"), "partial bytes");
    const input = fixtureArchive(f.root);
    await f.channel.install("5.0.0-next.1", input.archive, input.checksum);
    expect(existsSync(stage)).toBe(false);
    f.channel.validate();
  }
);
fixtureTest(
  "unsafe abandoned stage refuses without deleting its contents",
  async () => {
    const f = fixture();
    const stage = join(f.channel.root, `.stage-${"b".repeat(32)}`);
    mkdirSync(stage, { mode: 0o700 });
    chmodSync(stage, 0o755);
    writeFileSync(join(stage, "keep"), "unrecognized ownership boundary");
    const input = fixtureArchive(f.root);
    await expect(
      f.channel.install("5.0.0-next.1", input.archive, input.checksum)
    ).rejects.toThrow("mode");
    expect(readFileSync(join(stage, "keep"), "utf8")).toBe(
      "unrecognized ownership boundary"
    );
  }
);

fixtureTest(
  "failed uninstall publication removes only its orphan manifest and preserves the channel",
  async () => {
    let outer = "";
    const f = fixture({
      checkpoint: (phase) => {
        if (phase !== "uninstall-manifest") {
          return;
        }
        const manifest = readdirSync(outer).find(
          (name) => name.endsWith(".json") && name.includes(".uninstalled-")
        );
        if (!manifest) {
          throw new Error("Missing fixture uninstall manifest");
        }
        mkdirSync(join(outer, manifest.slice(0, -5)), { mode: 0o700 });
      },
    });
    outer = f.root;
    expect(() => f.channel.uninstall(true)).toThrow("destination exists");
    expect(
      readdirSync(f.root).some(
        (name) => name.endsWith(".json") && name.includes(".uninstalled-")
      )
    ).toBe(false);
    f.channel.validate();
  }
);
